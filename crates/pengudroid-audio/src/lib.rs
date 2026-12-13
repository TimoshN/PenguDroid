//! Host PCM output shared by the Android shim, daemon, and CLI.
//!
//! PulseAudio is accessed through `libpulse-simple.so.0`, loaded at runtime so
//! neither development headers nor a PulseAudio link-time dependency are
//! required. PipeWire's PulseAudio-compatible server therefore works too.
//! `pw-cat` and `aplay` remain fallbacks for systems without a usable
//! PulseAudio server. All streams carry interleaved signed 16-bit LE PCM.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::io;
use std::io::Write as _;
use std::os::fd::AsRawFd as _;
use std::process::{Child, ChildStdin, Command, Stdio};

mod capture;
pub use capture::{Capture, CaptureFormat};

/// Environment variable selecting the host output backend.
pub const BACKEND_ENV: &str = "PENGUDROID_AUDIO_BACKEND";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Backend {
    PulseAudio,
    PipeWire,
    Alsa,
}

impl Backend {
    pub const fn name(self) -> &'static str {
        match self {
            Self::PulseAudio => "pulseaudio",
            Self::PipeWire => "pipewire",
            Self::Alsa => "alsa",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::PulseAudio => "PulseAudio (libpulse-simple)",
            Self::PipeWire => "PipeWire (pw-cat)",
            Self::Alsa => "ALSA (aplay)",
        }
    }

    const fn program(self) -> Option<&'static str> {
        match self {
            Self::PulseAudio => None,
            Self::PipeWire => Some("pw-cat"),
            Self::Alsa => Some("aplay"),
        }
    }
}

fn parse_backend(value: &str) -> Result<Vec<Backend>, String> {
    let normalized = value.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "" | "auto" => Ok(vec![Backend::PulseAudio, Backend::PipeWire, Backend::Alsa]),
        "pulse" | "pulseaudio" | "libpulse" => Ok(vec![Backend::PulseAudio]),
        "pipewire" | "pw-cat" => Ok(vec![Backend::PipeWire]),
        "alsa" | "aplay" => Ok(vec![Backend::Alsa]),
        _ => Err(format!(
            "unknown {BACKEND_ENV}={value:?}; expected auto, pulseaudio, pipewire, or alsa"
        )),
    }
}

/// Return the configured fallback order without opening an audio stream.
pub fn configured_backends() -> Result<Vec<Backend>, String> {
    match std::env::var(BACKEND_ENV) {
        Ok(value) => parse_backend(&value),
        Err(std::env::VarError::NotPresent) => parse_backend("auto"),
        Err(std::env::VarError::NotUnicode(_)) => Err(format!("{BACKEND_ENV} must contain UTF-8")),
    }
}

/// Look up an executable on `PATH`.
pub fn find_in_path(name: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// Probe the first configured backend without connecting to its sound server.
pub fn detect_backend() -> Option<Backend> {
    configured_backends()
        .ok()?
        .into_iter()
        .find(|backend| match backend {
            Backend::PulseAudio => pulse_library_available(),
            Backend::PipeWire | Backend::Alsa => backend.program().and_then(find_in_path).is_some(),
        })
}

fn pulse_library_available() -> bool {
    let Ok(name) = CString::new(PULSE_SIMPLE_SONAME) else {
        return false;
    };
    // SAFETY: a valid NUL-terminated soname; the handle is closed immediately.
    unsafe {
        let handle = libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if handle.is_null() {
            return false;
        }
        libc::dlclose(handle);
    }
    true
}

/// A running host playback stream.
pub struct AudioSink {
    inner: Option<Inner>,
    backend: Backend,
    pub rate: u32,
    pub channels: u16,
}

enum Inner {
    Pulse(PulseConnection),
    Process(ProcessSink),
}

impl AudioSink {
    /// Open a stream using `PENGUDROID_AUDIO_BACKEND`, or the automatic order
    /// PulseAudio → PipeWire (`pw-cat`) → ALSA (`aplay`).
    pub fn spawn(rate: u32, channels: u16) -> Result<Self, String> {
        Self::spawn_with_backends(rate, channels, &configured_backends()?)
    }

    /// Open a host sink from the Bionic-preloaded guest. Prefer PulseAudio's
    /// native dependency scope over the guest's global libc interpositions.
    pub fn spawn_for_preloaded_guest(rate: u32, channels: u16) -> Result<Self, String> {
        Self::spawn_with_pulse_scope(rate, channels, &configured_backends()?, true)
    }

    /// Open a stream with an explicit fallback order. Primarily useful for
    /// diagnostics; an empty order is rejected.
    pub fn spawn_with_backends(
        rate: u32,
        channels: u16,
        backends: &[Backend],
    ) -> Result<Self, String> {
        Self::spawn_with_pulse_scope(rate, channels, backends, false)
    }

    fn spawn_with_pulse_scope(
        rate: u32,
        channels: u16,
        backends: &[Backend],
        prefer_native: bool,
    ) -> Result<Self, String> {
        if rate == 0 || channels == 0 {
            return Err("audio sample rate and channel count must be nonzero".into());
        }
        if backends.is_empty() {
            return Err("no audio backend selected".into());
        }

        let mut errors = Vec::new();
        for &backend in backends {
            let opened = match backend {
                Backend::PulseAudio => PulseConnection::new(rate, channels, prefer_native)
                    .map(Inner::Pulse),
                Backend::PipeWire | Backend::Alsa => {
                    ProcessSink::spawn(backend, rate, channels).map(Inner::Process)
                }
            };
            match opened {
                Ok(inner) => {
                    return Ok(Self {
                        inner: Some(inner),
                        backend,
                        rate,
                        channels,
                    });
                }
                Err(error) => errors.push(format!("{}: {error}", backend.name())),
            }
        }
        Err(format!("cannot open an audio sink ({})", errors.join("; ")))
    }

    pub const fn backend(&self) -> Backend {
        self.backend
    }

    /// Prepare the sink for the AudioTrack pump. Process pipes are made
    /// nonblocking. `pa_simple` is blocking by API design and runs only on the
    /// dedicated pump thread, so it needs no pipe configuration.
    pub fn prepare_streaming(&self) -> bool {
        match self.inner.as_ref() {
            Some(Inner::Pulse(_)) => true,
            Some(Inner::Process(process)) => process.set_nonblocking(),
            None => false,
        }
    }

    /// Whether the backend still appears usable. PulseAudio server failures
    /// are detected by the next write because `pa_simple` has no `try_wait`.
    pub fn is_alive(&mut self) -> bool {
        match self.inner.as_mut() {
            Some(Inner::Pulse(pulse)) => pulse.alive,
            Some(Inner::Process(process)) => {
                matches!(process.child.try_wait(), Ok(None))
            }
            None => false,
        }
    }

    /// Write some or all PCM bytes. PulseAudio writes the complete buffer;
    /// nonblocking process pipes may perform a partial write.
    pub fn write(&mut self, pcm: &[u8]) -> io::Result<usize> {
        match self.inner.as_mut() {
            Some(Inner::Pulse(pulse)) => pulse.write(pcm),
            Some(Inner::Process(process)) => match process.stdin.as_mut() {
                Some(stdin) => stdin.write(pcm),
                None => Err(broken_pipe()),
            },
            None => Err(broken_pipe()),
        }
    }

    /// Write the complete PCM buffer.
    pub fn write_all(&mut self, mut pcm: &[u8]) -> io::Result<()> {
        while !pcm.is_empty() {
            match self.write(pcm) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "audio sink wrote zero bytes",
                    ))
                }
                Ok(written) => pcm = &pcm[written..],
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// Drain and close a stream, reporting process/server failures to the CLI.
    /// Ordinary shim drops intentionally do not wait for a stalled sound server.
    pub fn finish(mut self) -> Result<(), String> {
        match self.inner.take() {
            Some(Inner::Pulse(pulse)) => pulse.drain(),
            Some(Inner::Process(mut process)) => {
                drop(process.stdin.take());
                let status = process
                    .child
                    .wait()
                    .map_err(|error| format!("waiting for the audio sink failed: {error}"))?;
                if status.success() {
                    Ok(())
                } else {
                    Err(format!("audio backend exited with {status}"))
                }
            }
            None => Ok(()),
        }
    }

    /// Construct a process-backed sink for deterministic shim regression tests.
    /// Production callers should use [`AudioSink::spawn`].
    #[doc(hidden)]
    pub fn from_process_for_test(mut child: Child) -> Self {
        let stdin = child.stdin.take();
        Self::from_process_parts_for_test(child, stdin)
    }

    /// Variant retaining an already detached stdin, including a dead process.
    #[doc(hidden)]
    pub fn from_process_parts_for_test(child: Child, stdin: Option<ChildStdin>) -> Self {
        Self {
            inner: Some(Inner::Process(ProcessSink { child, stdin })),
            backend: Backend::PipeWire,
            rate: 48_000,
            channels: 2,
        }
    }
}

fn broken_pipe() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "audio stream closed")
}

struct ProcessSink {
    child: Child,
    stdin: Option<ChildStdin>,
}

impl ProcessSink {
    fn spawn(backend: Backend, rate: u32, channels: u16) -> Result<Self, String> {
        let rate = rate.to_string();
        let channels = channels.to_string();
        let program = backend.program().expect("process backend has a program");
        let mut command = host_command(program);
        match backend {
            Backend::PipeWire => {
                command.args([
                    "-p",
                    "-a",
                    "--rate",
                    &rate,
                    "--channels",
                    &channels,
                    "--format",
                    "s16",
                    "-",
                ]);
            }
            Backend::Alsa => {
                command.args([
                    "-q", "-t", "raw", "-f", "S16_LE", "-r", &rate, "-c", &channels, "-",
                ]);
            }
            Backend::PulseAudio => unreachable!(),
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|error| format!("cannot start {program}: {error}"))?;
        let stdin = child.stdin.take();
        Ok(Self { child, stdin })
    }

    fn set_nonblocking(&self) -> bool {
        let Some(stdin) = self.stdin.as_ref() else {
            return false;
        };
        // SAFETY: fcntl only changes status flags on the still-open pipe fd.
        unsafe {
            let flags = libc::fcntl(stdin.as_raw_fd(), libc::F_GETFL);
            flags >= 0
                && libc::fcntl(stdin.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) == 0
        }
    }
}

impl Drop for ProcessSink {
    fn drop(&mut self) {
        // Close the input, then guarantee reaping even if a player ignores EOF
        // because its own sound server has stalled.
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn host_command(program: &str) -> Command {
    let mut command = Command::new(program);
    // Host audio helpers and their plugins must not inherit the guest's Bionic
    // interpositions or library search path. XDG_RUNTIME_DIR is deliberately
    // retained so PulseAudio/PipeWire can find the user's session socket.
    command
        .env_remove("LD_PRELOAD")
        .env_remove("LD_LIBRARY_PATH");
    command
}

const PULSE_SIMPLE_SONAME: &str = "libpulse-simple.so.0";
const PA_STREAM_PLAYBACK: c_int = 1;
const PA_SAMPLE_S16LE: c_int = 3;

#[repr(C)]
struct PaSampleSpec {
    format: c_int,
    rate: u32,
    channels: u8,
    // repr(C) adds trailing padding to the C struct's four-byte alignment.
}

type PaSimpleNew = unsafe extern "C" fn(
    *const c_char,
    *const c_char,
    c_int,
    *const c_char,
    *const c_char,
    *const PaSampleSpec,
    *const c_void,
    *const c_void,
    *mut c_int,
) -> *mut c_void;
type PaSimpleWrite = unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut c_int) -> c_int;
type PaSimpleDrain = unsafe extern "C" fn(*mut c_void, *mut c_int) -> c_int;
type PaSimpleFree = unsafe extern "C" fn(*mut c_void);
type PaStrerror = unsafe extern "C" fn(c_int) -> *const c_char;

struct PulseApi {
    handle: *mut c_void,
    new: PaSimpleNew,
    write: PaSimpleWrite,
    drain: PaSimpleDrain,
    free: PaSimpleFree,
    strerror: PaStrerror,
}

impl PulseApi {
    fn load(prefer_native: bool) -> Result<Self, String> {
        let name = CString::new(PULSE_SIMPLE_SONAME).unwrap();
        let flags = libc::RTLD_NOW | libc::RTLD_LOCAL;
        // Pulse's host pthread_mutex_init must see glibc's attributes and
        // priority-inheritance protocol, not the preloaded Bionic shim.
        // Keep ordinary daemon/CLI loads unchanged. No Pulse object or
        // allocation is handed back to the guest libc interpositions.
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        let flags = flags | if prefer_native { libc::RTLD_DEEPBIND } else { 0 };
        #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
        let _ = prefer_native;
        // SAFETY: dlopen returns an owned handle valid until dlclose below.
        let handle = unsafe { libc::dlopen(name.as_ptr(), flags) };
        if handle.is_null() {
            return Err(dl_error());
        }
        // SAFETY: every requested symbol has its documented libpulse signature;
        // POSIX guarantees conversion between dlsym and function pointers.
        let loaded = unsafe {
            (|| {
                Ok(Self {
                    handle,
                    new: load_symbol(handle, "pa_simple_new")?,
                    write: load_symbol(handle, "pa_simple_write")?,
                    drain: load_symbol(handle, "pa_simple_drain")?,
                    free: load_symbol(handle, "pa_simple_free")?,
                    strerror: load_symbol(handle, "pa_strerror")?,
                })
            })()
        };
        if loaded.is_err() {
            // SAFETY: no stream was created and no function pointer escaped.
            unsafe { libc::dlclose(handle) };
        }
        loaded
    }

    fn error(&self, code: c_int) -> String {
        // SAFETY: pa_strerror returns a process-owned NUL-terminated string.
        let text = unsafe { (self.strerror)(code) };
        if text.is_null() {
            return format!("PulseAudio error {code}");
        }
        // SAFETY: non-null pa_strerror results are valid C strings.
        unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .into_owned()
    }
}

/// Convert a `dlsym` result to one concrete function-pointer type.
///
/// # Safety
/// `T` must be the exact signature of the named exported C function.
unsafe fn load_symbol<T>(handle: *mut c_void, name: &str) -> Result<T, String> {
    assert_eq!(std::mem::size_of::<T>(), std::mem::size_of::<*mut c_void>());
    let name = CString::new(name).unwrap();
    // SAFETY: handle is live and name is NUL-terminated.
    let pointer = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if pointer.is_null() {
        return Err(format!(
            "missing PulseAudio symbol: {}",
            name.to_string_lossy()
        ));
    }
    // SAFETY: guaranteed by the caller; size equality was asserted above.
    Ok(unsafe { std::mem::transmute_copy(&pointer) })
}

fn dl_error() -> String {
    // SAFETY: dlerror returns either null or a thread-owned C error string.
    let error = unsafe { libc::dlerror() };
    if error.is_null() {
        return "dlopen failed".into();
    }
    // SAFETY: non-null dlerror results are valid C strings.
    unsafe { CStr::from_ptr(error) }
        .to_string_lossy()
        .into_owned()
}

struct PulseConnection {
    api: PulseApi,
    stream: *mut c_void,
    alive: bool,
}

// `pa_simple` objects are not concurrently accessed. Each connection is moved
// to one owner/pump thread and all subsequent calls, including free, occur there.
unsafe impl Send for PulseConnection {}

impl PulseConnection {
    fn new(rate: u32, channels: u16, prefer_native: bool) -> Result<Self, String> {
        let api = PulseApi::load(prefer_native)?;
        let application = c"PenguDroid";
        let stream_name = c"Android PCM output";
        let spec = PaSampleSpec {
            format: PA_SAMPLE_S16LE,
            rate,
            channels: channels as u8,
        };
        let mut error = 0;
        // SAFETY: null server/device select defaults; all other pointers are
        // valid for the call and the sample spec matches pa_sample_spec's ABI.
        let stream = unsafe {
            (api.new)(
                std::ptr::null(),
                application.as_ptr(),
                PA_STREAM_PLAYBACK,
                std::ptr::null(),
                stream_name.as_ptr(),
                &spec,
                std::ptr::null(),
                std::ptr::null(),
                &mut error,
            )
        };
        if stream.is_null() {
            let message = api.error(error);
            // SAFETY: no stream exists, so only the library handle is released.
            unsafe { libc::dlclose(api.handle) };
            return Err(message);
        }
        Ok(Self {
            api,
            stream,
            alive: true,
        })
    }

    fn write(&mut self, pcm: &[u8]) -> io::Result<usize> {
        if !self.alive {
            return Err(broken_pipe());
        }
        if pcm.is_empty() {
            return Ok(0);
        }
        let mut error = 0;
        // SAFETY: stream is live and pcm remains readable for this blocking call.
        let result =
            unsafe { (self.api.write)(self.stream, pcm.as_ptr().cast(), pcm.len(), &mut error) };
        if result == 0 {
            Ok(pcm.len())
        } else {
            self.alive = false;
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                self.api.error(error),
            ))
        }
    }

    fn drain(mut self) -> Result<(), String> {
        if !self.alive {
            return Err("PulseAudio stream is disconnected".into());
        }
        let mut error = 0;
        // SAFETY: stream is live and remains owned by self until Drop below.
        let result = unsafe { (self.api.drain)(self.stream, &mut error) };
        if result == 0 {
            Ok(())
        } else {
            self.alive = false;
            Err(self.api.error(error))
        }
    }
}

impl Drop for PulseConnection {
    fn drop(&mut self) {
        // SAFETY: this owner uniquely destroys the stream before unloading the
        // library. Each dlopen has a matching dlclose.
        unsafe {
            (self.api.free)(self.stream);
            libc::dlclose(self.api.handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_selection_supports_explicit_and_automatic_modes() {
        assert_eq!(
            parse_backend("auto").unwrap(),
            vec![Backend::PulseAudio, Backend::PipeWire, Backend::Alsa]
        );
        assert_eq!(
            parse_backend("PulseAudio").unwrap(),
            vec![Backend::PulseAudio]
        );
        assert_eq!(parse_backend("pw-cat").unwrap(), vec![Backend::PipeWire]);
        assert_eq!(parse_backend("aplay").unwrap(), vec![Backend::Alsa]);
        assert!(parse_backend("not-a-backend").is_err());
    }

    #[test]
    fn pa_sample_spec_matches_the_c_abi() {
        assert_eq!(std::mem::size_of::<PaSampleSpec>(), 12);
        assert_eq!(std::mem::align_of::<PaSampleSpec>(), 4);
        assert_eq!(std::mem::offset_of!(PaSampleSpec, rate), 4);
        assert_eq!(std::mem::offset_of!(PaSampleSpec, channels), 8);
    }

    #[test]
    fn host_audio_helpers_do_not_inherit_the_guest_loader() {
        let command = host_command("pw-cat");
        for name in ["LD_PRELOAD", "LD_LIBRARY_PATH"] {
            let entry = command
                .get_envs()
                .find(|(key, _)| *key == std::ffi::OsStr::new(name));
            assert_eq!(entry.map(|(_, value)| value), Some(None));
        }
        assert!(!command
            .get_envs()
            .any(|(key, _)| key == std::ffi::OsStr::new("XDG_RUNTIME_DIR")));
    }

    #[test]
    fn invalid_geometry_is_rejected_before_opening_a_server() {
        assert!(AudioSink::spawn_with_backends(0, 2, &[Backend::Alsa]).is_err());
        assert!(AudioSink::spawn_with_backends(48_000, 0, &[Backend::Alsa]).is_err());
        assert!(AudioSink::spawn_with_backends(48_000, 2, &[]).is_err());
    }
}
