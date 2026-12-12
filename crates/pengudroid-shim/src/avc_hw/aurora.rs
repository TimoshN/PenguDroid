//! Feed Aurora's daemon decoder from Android's stock AVC Codec2 component.
//! Copy I420 into the component's real graphic block (not a Wayland frame
//! tag), so the Android buffer queue and Qt presentation retain ownership.
use super::*;
use std::cell::Cell;
use std::collections::VecDeque;
use std::time::Duration;

// API 37 arm64 APEX, including the prepared Aurora copy in the RPM. The
// offsets and ABI are only active for this exact Build ID and prologues.
#[cfg(target_arch = "aarch64")]
const BUILD: [u8; 16] = [
    0xf2, 0xa6, 0xee, 0xcb, 0xf4, 0x47, 0x75, 0x3f, 0x9d, 0xfc, 0x6e, 0xf1, 0xea, 0x71, 0x74, 0x38,
];
#[cfg(target_arch = "aarch64")]
const DECODER: usize = 0x48494;
#[cfg(target_arch = "aarch64")]
const PROCESS: usize = 0x31cfc;
#[cfg(target_arch = "aarch64")]
const CFI_SLOT: usize = 0x85ac8;
#[cfg(target_arch = "aarch64")]
const DECODER_PROLOGUE: [u32; 4] = [0xd503233f, 0xd10143ff, 0xa9027bfd, 0xa90357f6];
#[cfg(target_arch = "aarch64")]
const PROCESS_PROLOGUE: [u32; 4] = [0xd503233f, 0xfc180fea, 0x6d0123e9, 0xa9027bfd];
#[cfg(target_arch = "aarch64")]
const WORK_PTS: usize = 24;
#[cfg(target_arch = "aarch64")]
const WORK_INDEX: usize = 32;
const CTL_STRIDE: usize = 16;
// Keep vendor timestamps near zero without losing negative B-frame offsets
// or the original Codec2 frame ordinal. Media3 may start at 10^12 µs.
const VENDOR_PTS_ORIGIN: u64 = 10_000_000;
// The vendor pipeline needs more queued pictures than libavc's SPS-derived
// reordering depth. If Codec2 allocates only that many work slots it can stop
// submitting input before StreamCamera produces the first picture.
const MIN_OUTPUT_DELAY: u32 = 12;
#[cfg(target_arch = "aarch64")]
static PROCESS_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
thread_local! {
    static WORK: Cell<Option<(u32, i64)>> = const { Cell::new(None) };
}

pub(super) unsafe fn advertise_delay(op: *mut c_void) {
    if read_u32(op, 0) as usize >= OP_MIN_SIZE {
        let old = read_u32(op, OP_REORDER_DEPTH) as i32;
        let delay = (old.max(0) as u32).max(MIN_OUTPUT_DELAY);
        write_u32(op, OP_REORDER_DEPTH, delay);
        if trace() {
            eprintln!("[avc-streamcamera] Codec2 output delay {old} -> {delay}");
        }
    }
}

pub(super) fn requested() -> bool {
    static REQUESTED: OnceLock<bool> = OnceLock::new();
    *REQUESTED.get_or_init(|| {
        #[cfg(target_arch = "arm")]
        if !crate::codec2_arm32::enabled() {
            return false;
        }
        std::env::var("PENGUDROID_STREAMCAMERA").as_deref() == Ok("1")
    })
}

pub(super) fn installed() -> bool {
    #[cfg(target_arch = "aarch64")]
    let source_ready = PROCESS_ORIGINAL.load(Ordering::Acquire) != 0;
    #[cfg(target_arch = "arm")]
    let source_ready = true;
    ORIGINAL.load(Ordering::Acquire) != 0 && source_ready
}

/// The ARMv7 component hands us the real libavc entry point and the work
/// ordinal it read through C++ headers. No instruction or work-offset patch.
#[cfg(target_arch = "arm")]
#[repr(C)]
struct WorkOrdinal {
    pts_us: i64,
    index: u32,
}

#[cfg(target_arch = "arm")]
#[no_mangle]
unsafe extern "C" fn __pengudroid_avc_armv7_call(
    real: ApiFn,
    handle: *mut c_void,
    ip: *mut c_void,
    op: *mut c_void,
    ordinal: *const WorkOrdinal,
) -> c_int {
    if !requested() {
        return real(handle, ip, op);
    }
    let addr = real as usize;
    match ORIGINAL.compare_exchange(0, addr, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => eprintln!("[avc-streamcamera] ARMv7 source bridge active"),
        Err(existing) if existing == addr => {}
        Err(_) => return real(handle, ip, op),
    }
    let ordinal = ordinal.as_ref().map(|work| (work.index, work.pts_us));
    let saved = WORK.with(|value| value.replace(ordinal));
    let result = hook(handle, ip, op);
    WORK.with(|value| value.set(saved));
    result
}

#[cfg(target_arch = "aarch64")]
unsafe extern "C" fn process(this: *mut c_void, work: *const *const u8, pool: *const c_void) {
    let original: unsafe extern "C" fn(*mut c_void, *const *const u8, *const c_void) =
        std::mem::transmute(PROCESS_ORIGINAL.load(Ordering::Acquire));
    let ordinal = work.as_ref().and_then(|p| {
        (!p.is_null()).then(|| {
            let ts = p.add(WORK_PTS).cast::<i64>().read_unaligned();
            (read_u32((*p).cast(), WORK_INDEX), ts)
        })
    });
    let saved = WORK.with(|value| value.replace(ordinal));
    original(this, work, pool);
    WORK.with(|value| value.set(saved));
}

#[derive(Default)]
pub(super) struct State {
    conn: Option<Connection>,
    stride: usize,
    pending: VecDeque<(u64, u32)>,
    pts_origin: Option<i64>,
    emitted_pts: VecDeque<u64>,
    draining: bool,
}

impl State {
    fn reset(&mut self) {
        self.conn = None;
        self.pending.clear();
        self.pts_origin = None;
        self.emitted_pts.clear();
        self.draining = false;
    }

    pub(super) unsafe fn control(&mut self, command: u32, ip: *const c_void) {
        match command {
            CTL_SETPARAMS if read_u32(ip, 0) >= 20 => {
                self.stride = read_u32(ip, CTL_STRIDE) as usize
            }
            CTL_RESET => self.reset(),
            _ => {}
        }
    }

    fn open(&mut self, width: u32, height: u32, extra: &[u8]) -> Result<(), String> {
        let conn =
            Connection::connect_endpoint(&default_socket_path()).map_err(|e| e.to_string())?;
        conn.set_read_timeout(Some(Duration::from_secs(5)))
            .map_err(|e| e.to_string())?;
        match exchange(
            &conn,
            &Message::Hello {
                version: PROTO_VERSION,
                role: Role::Guest,
                pid: std::process::id() as i32,
            },
        )? {
            Message::Welcome { version, .. } if version == PROTO_VERSION => {}
            reply => return Err(format!("StreamCamera daemon handshake: {reply:?}")),
        }
        let width = u16::try_from(width).map_err(|_| "invalid AVC width")?;
        let height = u16::try_from(height).map_err(|_| "invalid AVC height")?;
        match exchange(
            &conn,
            &Message::StreamCameraOpen {
                width,
                height,
                extra: extra.to_vec(),
            },
        )? {
            Message::VideoDecoderReady => self.conn = Some(conn),
            reply => return Err(format!("StreamCamera open: unexpected {:?}", reply.kind())),
        }
        eprintln!("[avc-streamcamera] decoder opened ({width}x{height})");
        Ok(())
    }

    fn submit(
        &mut self,
        data: &[u8],
        index: u32,
        pts: i64,
        keyframe: bool,
    ) -> Result<Option<Frame>, String> {
        let origin = *self.pts_origin.get_or_insert(pts);
        let pts = pts
            .checked_sub(origin)
            .and_then(|offset| VENDOR_PTS_ORIGIN.checked_add_signed(offset))
            .ok_or("invalid AVC timestamp")?;
        if self.pending.len() >= 32 {
            return Err("StreamCamera has too many delayed frames".into());
        }
        self.pending.push_back((pts, index));
        self.request(Message::StreamCameraDecode {
            pts_us: pts,
            keyframe,
            eos: false,
            data: data.to_vec(),
        })
        .map(|(frame, _)| frame)
    }

    fn request(&mut self, message: Message) -> Result<(Option<Frame>, bool), String> {
        match exchange(
            self.conn.as_ref().ok_or("StreamCamera is not open")?,
            &message,
        )? {
            Message::StreamCameraFrame { frame, drained } => {
                let frame = frame
                    .map(|(pts, width, height, pixels)| {
                        let pos = output_position(&self.pending, pts, &self.emitted_pts).ok_or_else(|| {
                            format!("unexpected StreamCamera output timestamp {pts} (previous: {:?}, pending: {:?})", self.emitted_pts, self.pending)
                        })?;
                        let (expected, index) = self.pending.remove(pos).unwrap();
                        if trace() && expected != pts {
                            eprintln!("[avc-streamcamera] mapped vendor timestamp {pts} to {expected}");
                        }
                        if self.emitted_pts.len() == 16 {
                            self.emitted_pts.pop_front();
                        }
                        self.emitted_pts.push_back(expected);
                        Ok::<_, String>(Frame {
                            index,
                            width: width.into(),
                            height: height.into(),
                            pixels,
                        })
                    })
                    .transpose()?;
                Ok((frame, drained))
            }
            reply => Err(format!(
                "StreamCamera decode: unexpected {:?}",
                reply.kind()
            )),
        }
    }
}

fn output_position(
    pending: &VecDeque<(u64, u32)>,
    pts: u64,
    emitted: &VecDeque<u64>,
) -> Option<usize> {
    if let Some(pos) = pending.iter().position(|(time, _)| *time == pts) {
        return Some(pos);
    }
    let (pos, _) = pending
        .iter()
        .enumerate()
        .min_by_key(|(_, (time, _))| time.abs_diff(pts))?;
    if pending[pos].0.abs_diff(pts) <= 1_000 {
        return Some(pos);
    }
    // Some vendor decoders repeat a recently emitted presentation timestamp
    // on reordered output. Recover only the next near-term display ordinal;
    // an unrelated timestamp or discontinuity must still fail closed.
    let last = *emitted.back()?;
    if !emitted.iter().any(|time| time.abs_diff(pts) <= 1_000) {
        return None;
    }
    pending
        .iter()
        .enumerate()
        .filter(|(_, (time, _))| *time > last && *time - last <= 100_000)
        .min_by_key(|(_, (time, _))| *time)
        .map(|(pos, _)| pos)
}

struct Frame {
    index: u32,
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

/// The stock component has already mapped its writable Y/U/V graphic view.
/// Its decoder display stride comes from SETPARAMS, not the visible width.
unsafe fn copy_frame(
    frame: &Frame,
    stride: usize,
    width: usize,
    height: usize,
    ip: *mut c_void,
) -> Result<(), String> {
    if !(1..=8192).contains(&frame.width)
        || !(1..=8192).contains(&frame.height)
        || width == 0
        || height == 0
        || width > frame.width
        || height > frame.height
        || stride < width
        || stride > 32768
        || stride % 2 != 0
        || read_u32(ip, 0) < (IP_MIN_SIZE0 + 12) as u32
        || read_u32(ip, IP_NUM_BUFS) < 3
    {
        return Err("invalid Codec2 AVC image layout".into());
    }
    let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
    let (src_cw, src_ch) = (frame.width.div_ceil(2), frame.height.div_ceil(2));
    if frame.pixels.len() != frame.width * frame.height + 2 * src_cw * src_ch {
        return Err("invalid StreamCamera I420 length".into());
    }
    let mut offset = 0;
    for (plane, (w, h, source_stride, source_rows, stride)) in [
        (width, height, frame.width, frame.height, stride),
        (cw, ch, src_cw, src_ch, stride / 2),
        (cw, ch, src_cw, src_ch, stride / 2),
    ]
    .into_iter()
    .enumerate()
    {
        let ptr = (ip.cast::<u8>())
            .add(IP_BUF0 + plane * std::mem::size_of::<usize>())
            .cast::<*mut u8>()
            .read_unaligned();
        let capacity = read_u32(ip, IP_MIN_SIZE0 + plane * 4) as usize;
        if ptr.is_null() || stride < w || capacity < (h - 1) * stride + w {
            return Err("Codec2 AVC output plane is too small".into());
        }
        for row in 0..h {
            std::ptr::copy_nonoverlapping(
                frame.pixels.as_ptr().add(offset + row * source_stride),
                ptr.add(row * stride),
                w,
            );
        }
        offset += source_stride * source_rows;
    }
    Ok(())
}

unsafe fn write_frame(
    state: &Instance,
    frame: Frame,
    ip: *mut c_void,
    op: *mut c_void,
) -> Result<(), String> {
    let (width, height) = (state.width as usize, state.height as usize);
    // MTK can report coded dimensions (e.g. 432×192 for 426×180). Clip
    // right/bottom macroblock padding only, not an arbitrary size change.
    let matches = |coded, visible: usize| {
        coded == visible || (cfg!(target_arch = "arm") && coded == visible.next_multiple_of(16))
    };
    if !matches(frame.width, width) || !matches(frame.height, height) {
        return Err(format!(
            "unexpected StreamCamera frame size {}x{} for {}x{}",
            frame.width, frame.height, state.width, state.height
        ));
    }
    copy_frame(&frame, state.aurora.stride, width, height, ip)?;
    write_u32(op, OP_OUTPUT_PRESENT, 1);
    write_u32(op, OP_TS, frame.index);
    Ok(())
}

unsafe fn fatal(op: *mut c_void, message: &str) -> c_int {
    eprintln!("[avc-streamcamera] {message}");
    if clear_output(op) {
        write_u32(op, OP_ERROR, ERROR_FATAL);
    }
    1
}

pub(super) unsafe fn decode(
    state: &mut Instance,
    handle: *mut c_void,
    ip: *mut c_void,
    op: *mut c_void,
    data: &[u8],
) -> c_int {
    if data.is_empty() {
        if state.aurora.conn.is_none() {
            return original(handle, ip, op);
        }
        // Some ARMv7 MTK sessions deliver every frame but never call the EOS
        // listener. Once every submitted PTS has been returned, closing the
        // connection is sufficient; do not make Codec2 wait for that callback.
        #[cfg(target_arch = "arm")]
        if state.aurora.pending.is_empty() {
            state.aurora.reset();
            state.sent = 0;
            return original(handle, ip, op);
        }
        let eos = !state.aurora.draining;
        state.aurora.draining = true;
        if eos && trace() {
            eprintln!(
                "[avc-streamcamera] drain {handle:p} {}x{} pending={}",
                state.width, state.height, state.aurora.pending.len()
            );
        }
        match state.aurora.request(Message::StreamCameraDecode {
            pts_us: 0,
            keyframe: false,
            eos,
            data: vec![],
        }) {
            Ok((Some(frame), _)) => {
                if !clear_output(op) {
                    return 1;
                }
                if trace() {
                    eprintln!(
                        "[avc-streamcamera] drain {handle:p} output index={} pending={}",
                        frame.index, state.aurora.pending.len()
                    );
                }
                return match write_frame(state, frame, ip, op) {
                    Ok(()) => 0,
                    Err(error) => fatal(op, &error),
                };
            }
            Ok((None, true)) => state.aurora.reset(),
            Ok((None, false)) => return fatal(op, "timed out draining StreamCamera"),
            Err(error) => return fatal(op, &error),
        }
        state.sent = 0;
        return original(handle, ip, op);
    }

    if !has_picture(data) {
        let result = original(handle, ip, op);
        state.remember_parameter_sets(data);
        if read_u32(op, OP_CONSUMED) == 0 {
            write_u32(op, OP_CONSUMED, data.len() as u32);
        }
        return result;
    }
    let sps = sequence_parameter_set(data);
    if sps.is_some_and(|sps| state.sent != 0 && !state.last_sps.is_empty() && state.last_sps != sps)
    {
        if !clear_output(op) {
            return 1;
        }
        if trace() {
            eprintln!(
                "[avc-streamcamera] SPS change {handle:p} {}x{} input index={} pending={}",
                state.width, state.height, read_u32(ip, IP_TS), state.aurora.pending.len()
            );
        }
        write_u32(op, OP_ERROR, ERROR_RES_CHANGED);
        return 0;
    }
    let keyframe = nal_units(data).iter().any(|(kind, _)| *kind == 5);
    let first = state.aurora.conn.is_none();
    // `pictures` is lifetime-scoped for fallback safety, but `sent` resets
    // when the vendor session changes. Record the start of *every* session.
    let log_input = trace() && state.sent < 16;
    let result = (|| {
        let index = read_u32(ip, IP_TS);
        let pts = WORK
            .with(Cell::get)
            .filter(|(work_index, _)| *work_index == index)
            .ok_or("missing Codec2 input timestamp")?
            .1;
        if first {
            if !keyframe {
                return Err("first AVC picture is not an IDR".into());
            }
            state.remember_parameter_sets(data);
            state
                .aurora
                .open(state.width, state.height, &state.prefix)?;
        }
        if log_input {
            let nals: Vec<_> = nal_units(data).iter().map(|(kind, _)| *kind).collect();
            eprintln!(
                "[avc-streamcamera] input {handle:p} {}x{} index={index} pts={pts} nals={nals:?} bytes={}",
                state.width, state.height, data.len()
            );
        }
        state.aurora.submit(data, index, pts, keyframe)
    })();
    let frame = match result {
        Ok(frame) => frame,
        Err(error) if state.pictures == 0 => {
            eprintln!("[avc-streamcamera] falling back to software: {error}");
            state.aurora.reset();
            state.software = true;
            return original(handle, ip, op);
        }
        Err(error) => return fatal(op, &error),
    };
    if let Some(sps) = sps {
        state.last_sps = sps.to_vec();
    }
    state.sent += 1;
    state.pictures += 1;
    if !clear_output(op) {
        return 1;
    }
    write_u32(op, OP_CONSUMED, data.len() as u32);
    write_u32(op, OP_PIC_WD, state.width);
    write_u32(op, OP_PIC_HT, state.height);
    write_u32(op, OP_FRAME_DECODED, 1);
    let output_index = frame.as_ref().map(|frame| frame.index);
    if let Some(frame) = frame {
        if let Err(error) = write_frame(state, frame, ip, op) {
            return fatal(op, &error);
        }
    }
    if log_input || (trace() && state.sent % 120 == 0) {
        eprintln!(
            "[avc-streamcamera] {} submitted, {} pending, returned pixels={} {handle:p} {}x{} output index={output_index:?}",
            state.sent, state.aurora.pending.len(), output_index.is_some(), state.width, state.height
        );
    }
    0
}

// Relocate four position-independent instructions; the originals sign LR
// with the entry SP and keep the standard AArch64 call ABI. The decoder's
// exact binary and both prologues are verified before any patching.
#[cfg(target_arch = "aarch64")]
pub(super) unsafe fn install(base: usize, build: Option<&[u8]>) -> Result<(), String> {
    if build != Some(&BUILD) {
        return Err(format!("unsupported ARM64 AVC build {build:02x?}"));
    }
    let cfi = (base + CFI_SLOT) as *const u32;
    if cfi.read() != 0xd503245f || cfi.add(1).read() != 0x17ff0a72 {
        return Err("unexpected AVC CFI slot".into());
    }
    let decoder_entry = (base + DECODER) as *mut u8;
    let process_entry = (base + PROCESS) as *mut u8;
    verify(decoder_entry, &DECODER_PROLOGUE)?;
    verify(process_entry, &PROCESS_PROLOGUE)?;
    patch(
        process_entry,
        process as *const () as usize,
        &PROCESS_ORIGINAL,
    )?;
    patch(decoder_entry, hook as *const () as usize, &ORIGINAL)
}

#[cfg(target_arch = "aarch64")]
unsafe fn verify(entry: *mut u8, expected: &[u32; 4]) -> Result<(), String> {
    let words = std::slice::from_raw_parts(entry.cast::<u32>(), 4);
    if words != expected {
        return Err("unexpected AVC ARM64 prologue".into());
    }
    Ok(())
}

#[cfg(target_arch = "aarch64")]
unsafe extern "C" {
    fn __clear_cache(begin: *mut u8, end: *mut u8);
}

#[cfg(target_arch = "aarch64")]
unsafe fn patch(entry: *mut u8, target: usize, original: &AtomicUsize) -> Result<(), String> {
    let page = libc::sysconf(libc::_SC_PAGESIZE) as usize;
    let trampoline = libc::mmap(
        std::ptr::null_mut(),
        page,
        libc::PROT_READ | libc::PROT_WRITE,
        libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
        -1,
        0,
    );
    if trampoline == libc::MAP_FAILED {
        return Err("cannot allocate AVC trampoline".into());
    }
    let code = trampoline.cast::<u8>();
    std::ptr::copy_nonoverlapping(entry, code, 16);
    jump(code.add(16), entry.add(16) as usize);
    __clear_cache(code, code.add(32));
    if libc::mprotect(trampoline, page, libc::PROT_READ | libc::PROT_EXEC) != 0 {
        libc::munmap(trampoline, page);
        return Err("cannot execute AVC trampoline".into());
    }
    let first = entry as usize & !(page - 1);
    let span = (entry as usize + 16).next_multiple_of(page) - first;
    if libc::mprotect(
        first as *mut c_void,
        span,
        libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
    ) != 0
    {
        libc::munmap(trampoline, page);
        return Err("cannot patch AVC entrypoint".into());
    }
    original.store(code as usize, Ordering::Release);
    jump(entry, target);
    __clear_cache(entry, entry.add(16));
    libc::mprotect(
        first as *mut c_void,
        span,
        libc::PROT_READ | libc::PROT_EXEC,
    );
    Ok(())
}

#[cfg(target_arch = "aarch64")]
unsafe fn jump(code: *mut u8, target: usize) {
    code.cast::<u32>().write_unaligned(0x58000050); // ldr x16, .+8
    code.add(4).cast::<u32>().write_unaligned(0xd61f0200); // br x16
    code.add(8).cast::<u64>().write_unaligned(target as u64);
}
