//! Opt-in condition-variable telemetry for selected native threads. The observer
//! writes a bounded snapshot without taking a guest mutex or the stdio lock.
//!
//! The shim's mutex table also publishes its holder so that a suspended
//! thread inside the critical section can be identified after the fact.

use std::cell::Cell;
use std::fmt::{self, Write};
use std::fs::File;
use std::io::Read;
use std::os::{fd::AsRawFd, unix::fs::FileExt};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::LazyLock;

const MAX_SLOTS: usize = 16;
static NAMES: LazyLock<Vec<String>> = LazyLock::new(|| {
    std::env::var("PENGUDROID_TRACE_WAIT_THREADS")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty() && name.len() <= 15)
        .take(MAX_SLOTS)
        .map(str::to_owned)
        .collect()
});
static STARTED: AtomicBool = AtomicBool::new(false);
static SLOTS: [Wait; MAX_SLOTS] = [const { Wait::new() }; MAX_SLOTS];
static GATE: LazyLock<Option<(String, usize)>> = LazyLock::new(|| {
    let setting = std::env::var("PENGUDROID_TRACE_WAIT_GATE").ok()?;
    let (library, offset) = setting.rsplit_once('+')?;
    Some((library.to_owned(), proc_number(offset)?))
});
static GATE_THREADS: LazyLock<Vec<String>> = LazyLock::new(|| {
    std::env::var("PENGUDROID_TRACE_GATE_THREADS")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty() && name.len() <= 15)
        .take(8)
        .map(str::to_owned)
        .collect()
});
static SIGNAL_SENT: AtomicU32 = AtomicU32::new(0);
static SIGNAL_RETURNED: AtomicU32 = AtomicU32::new(0);
static SIGNAL_ERRORS: AtomicU32 = AtomicU32::new(0);
static SIGNAL_SENDER: AtomicU32 = AtomicU32::new(0);
static SIGNAL_TIME: AtomicI64 = AtomicI64::new(0);
static TABLE_OWNER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
#[repr(u32)]
pub(super) enum TableStep {
    Lookup = 1,
    Init,
    Destroy,
    Materialize,
}

pub(super) fn track_table_owner() -> bool {
    static ENABLED: LazyLock<bool> = LazyLock::new(|| {
        GATE.is_some() && std::env::var_os("PENGUDROID_TRACE_WAIT_TABLE").is_some()
    });
    *ENABLED
}

/// Publish only while holding the table lock. A single atomic snapshot pairs
/// the operation with the TID. If stopped at the edges of the critical section
/// (before publication or after clearing), report no owner instead of a stale one.
pub(super) fn table_enter(tid: u32, step: TableStep) {
    TABLE_OWNER.store((u64::from(tid) << 32) | step as u64, Ordering::Release);
}

pub(super) fn table_leave() {
    TABLE_OWNER.store(0, Ordering::Release);
}

pub(crate) fn signal_begin() -> bool {
    if GATE.is_none() {
        return false;
    }
    SIGNAL_SENDER.store(unsafe { libc::gettid() } as u32, RELAXED);
    SIGNAL_TIME.store(now(libc::CLOCK_MONOTONIC), RELAXED);
    SIGNAL_SENT.fetch_add(1, Ordering::Release);
    true
}

pub(crate) fn signal_end(rc: libc::c_int) {
    SIGNAL_RETURNED.fetch_add(1, Ordering::Release);
    if rc != 0 {
        SIGNAL_ERRORS.fetch_add(1, RELAXED);
    }
}
thread_local! {
    // Retry an unselected thread once it has had time to set its name.
    static SLOT: Cell<(Option<usize>, i64)> = const { Cell::new((None, 0)) };
}

struct Wait {
    tid: AtomicU32,
    cond: AtomicUsize,
    mutex: AtomicUsize,
    host_mutex: AtomicUsize,
    host: AtomicUsize,
    clock: AtomicU32,
    enter_ms: AtomicI64,
    deadline_ms: AtomicI64,
    mono_delta_ms: AtomicI64,
    real_delta_ms: AtomicI64,
    enters: AtomicU32,
    returns: AtomicU32,
    timeouts: AtomicU32,
    rc: AtomicU32,
    signals: AtomicU32,
    signaller: AtomicU32,
    signal_ms: AtomicI64,
}

impl Wait {
    const fn new() -> Self {
        Self {
            tid: AtomicU32::new(0),
            cond: AtomicUsize::new(0),
            mutex: AtomicUsize::new(0),
            host_mutex: AtomicUsize::new(0),
            host: AtomicUsize::new(0),
            clock: AtomicU32::new(0),
            enter_ms: AtomicI64::new(0),
            deadline_ms: AtomicI64::new(0),
            mono_delta_ms: AtomicI64::new(0),
            real_delta_ms: AtomicI64::new(0),
            enters: AtomicU32::new(0),
            returns: AtomicU32::new(0),
            timeouts: AtomicU32::new(0),
            rc: AtomicU32::new(0),
            signals: AtomicU32::new(0),
            signaller: AtomicU32::new(0),
            signal_ms: AtomicI64::new(0),
        }
    }
}

const RELAXED: Ordering = Ordering::Relaxed;

fn millis(ts: libc::timespec) -> i64 {
    (ts.tv_sec as i64)
        .saturating_mul(1000)
        .saturating_add(ts.tv_nsec as i64 / 1_000_000)
}

fn now(clock: libc::clockid_t) -> i64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { libc::clock_gettime(clock, &mut ts) };
    millis(ts)
}

pub(super) fn selected() -> Option<usize> {
    if NAMES.is_empty() {
        return None;
    }
    SLOT.try_with(|local| {
        let cached = local.get();
        if cached.0.is_some() {
            return cached.0;
        }
        let mono = now(libc::CLOCK_MONOTONIC);
        if mono < cached.1 {
            return None;
        }
        let mut name = [0 as libc::c_char; 16];
        let selected = unsafe {
            libc::prctl(libc::PR_GET_NAME, name.as_mut_ptr()) == 0
                && NAMES.iter().any(|wanted| {
                    std::ffi::CStr::from_ptr(name.as_ptr()).to_bytes() == wanted.as_bytes()
                })
        };
        let slot = if selected {
            let tid = unsafe { libc::gettid() } as u32;
            SLOTS
                .iter()
                .position(|wait| wait.tid.compare_exchange(0, tid, RELAXED, RELAXED).is_ok())
        } else {
            None
        };
        local.set((slot, mono.saturating_add(1000)));
        if slot.is_some() && !STARTED.swap(true, RELAXED) {
            let _ = std::thread::Builder::new()
                .name("pd-cond-watch".into())
                .spawn(observe);
        }
        slot
    })
    .ok()
    .flatten()
}

pub(super) unsafe fn enter(
    slot: usize,
    cond: usize,
    mutex: usize,
    host: usize,
    host_mutex: usize,
    clock: libc::clockid_t,
    timeout: *const libc::timespec,
) {
    let wait = &SLOTS[slot];
    let mono = now(libc::CLOCK_MONOTONIC);
    let deadline = if timeout.is_null() {
        0
    } else {
        millis(unsafe { *timeout })
    };
    if wait.cond.swap(cond, RELAXED) != cond {
        wait.signals.store(0, RELAXED);
        wait.signaller.store(0, RELAXED);
        wait.signal_ms.store(0, RELAXED);
    }
    wait.mutex.store(mutex, RELAXED);
    wait.host_mutex.store(host_mutex, RELAXED);
    wait.host.store(host, RELAXED);
    wait.clock.store(clock as u32, RELAXED);
    wait.deadline_ms.store(deadline, RELAXED);
    wait.mono_delta_ms
        .store(deadline.saturating_sub(mono), RELAXED);
    wait.real_delta_ms
        .store(deadline.saturating_sub(now(libc::CLOCK_REALTIME)), RELAXED);
    wait.enter_ms.store(mono, RELAXED);
    wait.enters.fetch_add(1, Ordering::Release);
}

pub(super) fn leave(slot: usize, rc: libc::c_int) {
    let wait = &SLOTS[slot];
    if rc == libc::ETIMEDOUT {
        wait.timeouts.fetch_add(1, RELAXED);
    }
    wait.rc.store(rc as u32, RELAXED);
    wait.returns.fetch_add(1, Ordering::Release);
}

pub(super) fn notify(cond: usize) {
    if NAMES.is_empty() || cond == 0 {
        return;
    }
    for wait in &SLOTS {
        if wait.cond.load(RELAXED) != cond {
            continue;
        }
        wait.signaller
            .store(unsafe { libc::gettid() } as u32, RELAXED);
        wait.signal_ms.store(now(libc::CLOCK_MONOTONIC), RELAXED);
        wait.signals.fetch_add(1, Ordering::Release);
    }
}

struct Line {
    buf: [u8; 640],
    used: usize,
}
impl Line {
    fn new() -> Self {
        Self {
            buf: [0; 640],
            used: 0,
        }
    }

    fn emit(&self) {
        unsafe { libc::write(libc::STDERR_FILENO, self.buf.as_ptr().cast(), self.used) };
    }
}

impl Write for Line {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        let count = value.len().min(self.buf.len() - self.used);
        self.buf[self.used..self.used + count].copy_from_slice(&value.as_bytes()[..count]);
        self.used += count;
        Ok(())
    }
}

fn proc_number(value: &str) -> Option<usize> {
    if let Some(hex) = value.strip_prefix("0x") {
        usize::from_str_radix(hex, 16).ok()
    } else {
        value.parse().ok()
    }
}

fn read_task<'a>(tid: u32, entry: &str, data: &'a mut [u8]) -> Option<&'a str> {
    let mut path = Line::new();
    write!(path, "/proc/self/task/{tid}/{entry}").ok()?;
    let path = std::str::from_utf8(&path.buf[..path.used]).ok()?;
    let len = File::open(path).ok()?.read(data).ok()?;
    std::str::from_utf8(&data[..len]).ok()
}

#[derive(Clone, Copy)]
struct KernelWait {
    addr: usize,
    op: usize,
    expected: usize,
    pc: usize,
}

/// Linux permits reading the syscall of a sibling thread in this process.
/// Only decode futex metadata; no application buffers are read.
fn kernel_wait(tid: u32) -> Option<KernelWait> {
    let mut data = [0; 240];
    let mut fields = read_task(tid, "syscall", &mut data)?.split_whitespace();
    if proc_number(fields.next()?)? != libc::SYS_futex as usize {
        return None;
    }
    Some(KernelWait {
        addr: proc_number(fields.next()?)?,
        op: proc_number(fields.next()?)?,
        expected: proc_number(fields.next()?)?,
        pc: proc_number(fields.nth(4)?)?,
    })
}

/// Iterate a fixed-size procfs buffer rather than calling opendir (which can
/// allocate and block if the game paused a thread holding an allocator lock).
fn each_task(mut visit: impl FnMut(u32)) {
    let Ok(dir) = File::open("/proc/self/task") else {
        return;
    };
    let mut bytes = [0u8; 8192];
    loop {
        let len = unsafe {
            libc::syscall(
                libc::SYS_getdents64,
                dir.as_raw_fd(),
                bytes.as_mut_ptr(),
                bytes.len(),
            )
        };
        if len <= 0 {
            return;
        }
        let mut records = &bytes[..len as usize];
        while records.len() >= 20 {
            let size = u16::from_ne_bytes([records[16], records[17]]) as usize;
            if size < 20 || size > records.len() {
                return;
            }
            let name = &records[19..size];
            if let Some(end) = name.iter().position(|byte| *byte == 0) {
                if let Some(tid) = std::str::from_utf8(&name[..end])
                    .ok()
                    .and_then(|text| text.parse().ok())
                {
                    visit(tid);
                }
            }
            records = &records[size..];
        }
    }
}

/// Read the first three glibc mutex fields through our own procfs memory fd.
/// A released object or inaccessible mapping results in a failed read, not a
/// raw dereference in the observer.
fn mutex_state(mem: Option<&File>, host_mutex: usize) -> Option<(i32, i32)> {
    let mut words = [0u8; 12];
    mem?.read_exact_at(&mut words, host_mutex as u64).ok()?;
    let lock = i32::from_ne_bytes(words[..4].try_into().ok()?);
    let owner = i32::from_ne_bytes(words[8..].try_into().ok()?);
    Some((lock, owner))
}

fn executable_map() -> Vec<(usize, usize, usize, String)> {
    let Ok(data) = std::fs::read_to_string("/proc/self/maps") else {
        return Vec::new();
    };
    data.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let (start, end) = fields.next()?.split_once('-')?;
            if !fields.next()?.contains('x') {
                return None;
            }
            let offset = usize::from_str_radix(fields.next()?, 16).ok()?;
            let path = fields.nth(2).unwrap_or("[anon]");
            Some((
                usize::from_str_radix(start, 16).ok()?,
                usize::from_str_radix(end, 16).ok()?,
                offset,
                path.rsplit('/').next()?.to_owned(),
            ))
        })
        .collect()
}

type Mapping = (usize, usize, usize, String);

fn sample_gate_thread(tid: u32, maps: &[Mapping]) {
    let mut native = crate::ThreadSample {
        tid: 0,
        pc: 0,
        sp: 0,
        frames: [0; 24],
    };
    let rc = unsafe { crate::__pengudroid_sample_thread(tid as libc::pid_t, &mut native, 20_000) };
    let mut line = Line::new();
    if rc != 0 || native.tid != tid as libc::pid_t {
        let _ = writeln!(line, "[gate-watch] no stack for tid={tid} ({rc})");
    } else {
        let mut name = [0; 32];
        let name = read_task(tid, "comm", &mut name).unwrap_or("?").trim();
        let _ = write!(line, "[gate-watch] stack tid={tid} name={name}:");
        let lr = crate::SAMPLE_LINK.load(RELAXED);
        for (index, pc) in std::iter::once(native.pc)
            .chain(std::iter::once(lr))
            .chain(native.frames.into_iter().take_while(|pc| *pc != 0))
            .enumerate()
        {
            let pc = pc as usize;
            let tag = if index == 1 { " lr=" } else { " | " };
            if let Some((start, _, off, name)) = maps
                .iter()
                .find(|(start, end, _, _)| (*start..*end).contains(&pc))
            {
                let _ = write!(line, "{tag}{name}+{:#x}", pc - start + off);
            } else {
                let _ = write!(line, "{tag}{pc:#x}");
            }
        }
        let _ = writeln!(line);
    }
    line.emit();
}

fn gate_snapshot(mem: Option<&File>, address: usize, maps: &[Mapping]) -> bool {
    let Some((library, offset)) = GATE.as_ref() else {
        return false;
    };
    let Some((base, _, _, _)) = maps
        .iter()
        .find(|(_, _, off, name)| *off == 0 && name == library)
    else {
        return false;
    };
    if address.checked_sub(*base) != Some(*offset) {
        return false;
    }
    let mut raw = [0; 20];
    let words = mem
        .and_then(|m| m.read_exact_at(&mut raw, (address - 16) as u64).ok())
        .map(|()| {
            std::array::from_fn::<_, 5, _>(|i| {
                i32::from_ne_bytes(raw[i * 4..i * 4 + 4].try_into().unwrap())
            })
        });
    let sent = SIGNAL_SENT.load(Ordering::Acquire);
    let done = SIGNAL_RETURNED.load(Ordering::Acquire);
    let sender = SIGNAL_SENDER.load(RELAXED);
    let mut line = Line::new();
    let _ = writeln!(line, "[gate-watch] {library}+{offset:#x} addr={address:#x} words={words:?} send={sent} returned={done} errors={} sender={sender} send_ms={}",
        SIGNAL_ERRORS.load(RELAXED), SIGNAL_TIME.load(RELAXED));
    line.emit();
    let owner = TABLE_OWNER.load(Ordering::Acquire);
    let owner_tid = (owner >> 32) as u32;
    let table = super::mutex_table_range();
    if owner != 0 {
        let mut name = [0; 32];
        let name = read_task(owner_tid, "comm", &mut name)
            .unwrap_or("?")
            .trim();
        let owner_wait = kernel_wait(owner_tid);
        let owner_parked = owner_wait.is_some_and(|wait| wait.addr == address);
        let step = match owner as u32 {
            n if n == TableStep::Lookup as u32 => "lookup",
            n if n == TableStep::Init as u32 => "init",
            n if n == TableStep::Destroy as u32 => "destroy",
            n if n == TableStep::Materialize as u32 => "materialize",
            _ => "?",
        };
        let mut line = Line::new();
        let _ = writeln!(line,
            "[gate-watch] mutex-table={:#x}..{:#x} owner={owner_tid} name={name} step={step} parked_on_game_gate={owner_parked} owner_futex={:#x}",
            table.start, table.end, owner_wait.map_or(0, |w| w.addr));
        line.emit();
    }
    let mut parked = 0;
    let mut sampled = 0;
    each_task(|tid| {
        let wait = kernel_wait(tid);
        if wait.is_some_and(|wait| wait.addr == address) {
            parked += 1;
            if tid != sender && tid != owner_tid {
                return;
            }
        }
        let near = wait.is_some_and(|wait| wait.addr.abs_diff(address) <= 64);
        let mut status = [0; 2048];
        let pending = read_task(tid, "status", &mut status)
            .and_then(|status| {
                status.lines().find_map(|line| {
                    line.strip_prefix("SigPnd:")
                        .and_then(|value| u64::from_str_radix(value.trim(), 16).ok())
                })
            })
            .is_some_and(|mask| mask & (1 << (libc::SIGPWR - 1)) != 0);
        let mut name = [0; 32];
        let name = read_task(tid, "comm", &mut name).unwrap_or("?").trim();
        let targeted = GATE_THREADS.iter().any(|wanted| wanted == name);
        let table_waiter = wait.is_some_and(|wait| table.contains(&wait.addr));
        if !near && tid != sender && tid != owner_tid && !pending && !targeted && !table_waiter {
            return;
        }
        let mut wchan = [0; 48];
        let wchan = read_task(tid, "wchan", &mut wchan).unwrap_or("?").trim();
        let mut line = Line::new();
        let _ = write!(
            line,
            "[gate-watch] thread tid={tid} name={name} wchan={wchan} pending_pwr={pending} waits_for_mutex_table={table_waiter}"
        );
        if let Some(wait) = wait {
            let _ = write!(
                line,
                " futex={:#x} op={:#x} expected={:#x} pc={:#x}",
                wait.addr, wait.op, wait.expected, wait.pc
            );
        }
        let _ = writeln!(line);
        line.emit();
        if (wchan.starts_with("futex") || wchan == "0")
            && (targeted || tid == sender || tid == owner_tid || sampled < 5)
        {
            sample_gate_thread(tid, maps);
            sampled += 1;
        }
    });
    let mut line = Line::new();
    let _ = writeln!(line, "[gate-watch] parked={parked}");
    line.emit();
    true
}

fn observe() {
    let mem = File::open("/proc/self/mem").ok();
    let maps = if GATE.is_some() {
        // Prepare the sampler, names and mappings while the app can still allocate.
        LazyLock::force(&GATE_THREADS);
        // Initialize the LazyLock before possibly observing a stalled owner.
        let _ = super::mutex_table_range();
        unsafe { crate::__pengudroid_sample_thread(0, std::ptr::null_mut(), 0) };
        executable_map()
    } else {
        Vec::new()
    };
    let mut gate_snapshots = 0;
    for _ in 0..96 {
        std::thread::sleep(std::time::Duration::from_secs(5));
        let now = now(libc::CLOCK_MONOTONIC);
        let mut gate_candidate = None;
        for wait in &SLOTS {
            let entered = wait.enters.load(Ordering::Acquire);
            if entered == 0 {
                continue;
            }
            let returned = wait.returns.load(Ordering::Acquire);
            let start = wait.enter_ms.load(RELAXED);
            if entered == returned && now.saturating_sub(start) > 10_000 {
                continue;
            }
            let mut line = Line {
                buf: [0; 640],
                used: 0,
            };
            let _ = writeln!(line,
                "[cond-watch] ts={now} tid={} cond={:#x} mutex={:#x} host_cond={:#x} host_mutex={:#x} clock={} deadline_ms={} entry_ms={start} age_ms={} delta_mono_ms={} delta_real_ms={} enter={entered} return={returned} timeouts={} rc={} notifications={} from_tid={} notify_ms={}",
                wait.tid.load(RELAXED), wait.cond.load(RELAXED), wait.mutex.load(RELAXED),
                wait.host.load(RELAXED), wait.host_mutex.load(RELAXED), wait.clock.load(RELAXED), wait.deadline_ms.load(RELAXED),
                now.saturating_sub(start), wait.mono_delta_ms.load(RELAXED), wait.real_delta_ms.load(RELAXED),
                wait.timeouts.load(RELAXED), wait.rc.load(RELAXED), wait.signals.load(Ordering::Acquire),
                wait.signaller.load(RELAXED), wait.signal_ms.load(RELAXED),
            );
            if entered != returned {
                let tid = wait.tid.load(RELAXED);
                let clock = wait.clock.load(RELAXED);
                let deadline = wait.deadline_ms.load(RELAXED);
                let clock_now = if clock == libc::CLOCK_MONOTONIC as u32 {
                    now
                } else {
                    self::now(libc::CLOCK_REALTIME)
                };
                if clock_now.saturating_sub(deadline) >= 100 && deadline > 0 {
                    let host_mutex = wait.host_mutex.load(RELAXED);
                    let host_cond = wait.host.load(RELAXED);
                    let (addr, op) = kernel_wait(tid).map_or((0, 0), |wait| (wait.addr, wait.op));
                    let target = if addr == 0 {
                        "unknown"
                    } else if addr == host_mutex {
                        "mutex"
                    } else if addr >= host_cond
                        && addr - host_cond < std::mem::size_of::<libc::pthread_cond_t>()
                    {
                        "cond"
                    } else {
                        "other"
                    };
                    if target == "other"
                        && op == libc::FUTEX_PRIVATE_FLAG as usize
                        && gate_snapshots < 3
                    {
                        gate_candidate = Some(addr);
                    }
                    let owner = mutex_state(mem.as_ref(), host_mutex);
                    let _ = writeln!(line,
                        "[cond-watch] overdue tid={tid} futex={addr:#x} op={op:#x} target={target} mutex_state={owner:?}",
                    );
                }
            }
            unsafe { libc::write(libc::STDERR_FILENO, line.buf.as_ptr().cast(), line.used) };
        }
        if gate_candidate.is_some_and(|address| gate_snapshot(mem.as_ref(), address, &maps)) {
            gate_snapshots += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutex_table_owner_read_does_not_need_the_held_lock() {
        use crate::pthread_sync::{MutexTableGuard, SideTableGuard, HOST_MUTEXES};

        let tid = unsafe { libc::gettid() as u32 };
        let guard = MutexTableGuard {
            inner: SideTableGuard::acquire(&HOST_MUTEXES),
            owner: tid,
        };
        guard.set_step(TableStep::Lookup);
        let owner = std::thread::spawn(|| {
            assert!(HOST_MUTEXES.try_lock().is_err());
            TABLE_OWNER.load(Ordering::Acquire)
        })
        .join()
        .unwrap();
        assert_eq!((owner >> 32) as u32, tid);
        assert_eq!(owner as u32, TableStep::Lookup as u32);
        // Clear it while no other thread can acquire the lock, so the
        // assertion does not depend on concurrent tests' scheduling.
        table_leave();
        assert_eq!(TABLE_OWNER.load(Ordering::Acquire), 0);
    }
}
