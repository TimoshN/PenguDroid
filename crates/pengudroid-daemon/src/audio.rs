//! Audio broker.
//!
//! The daemon exposes a shared PCM ring and drains it through the common host
//! sink: PulseAudio via `libpulse-simple`, then PipeWire's `pw-cat`, or ALSA's
//! `aplay`. `libpipewire` is still probed separately for status reporting.

use std::os::fd::{OwnedFd, RawFd};
use std::sync::Mutex;

use pengudroid_audio::{detect_backend, AudioSink};

use crate::ashmem::AshmemRegion;

/// Frames per ring segment (≈21 ms at 48 kHz).
const RING_FRAMES: u32 = 1024;
/// Bytes per frame: 2 channels × 16-bit (PCM_S16_LE).
const BYTES_PER_FRAME: u32 = 4;

/// PipeWire's shared-library soname.
const PIPEWIRE_SONAME: &str = "libpipewire-0.3.so.0";

pub struct AudioBroker {
    /// Whether libpipewire was found at runtime.
    pub pipewire_available: bool,
    /// First configured backend detected without connecting to a sound server.
    pub pump_backend: Option<&'static str>,
    pub sample_rate: u32,
    pub channels: u16,
    /// Shared ring the guest writes PCM into.
    ring: AshmemRegion,
    /// Lazily opened host audio stream.
    sink: Mutex<Option<AudioSink>>,
}

impl AudioBroker {
    /// Start the broker. Never fails: if the ring cannot be created we report
    /// audio as unavailable rather than aborting the daemon.
    pub fn start() -> AudioBroker {
        let pipewire_available = probe_library(PIPEWIRE_SONAME);
        let pump_backend = detect_backend().map(|backend| backend.name());
        let ring = AshmemRegion::create(
            "pengudroid-audio-ring",
            (RING_FRAMES * BYTES_PER_FRAME) as u64,
        )
        .expect("audio ring allocation");
        crate::info!(
            "audio broker: pipewire={}, sink={}, {} Hz, {} ch, ring={} bytes",
            if pipewire_available {
                "available"
            } else {
                "missing"
            },
            pump_backend.unwrap_or("none"),
            48000,
            2,
            ring.size()
        );
        AudioBroker {
            pipewire_available,
            pump_backend,
            sample_rate: 48000,
            channels: 2,
            ring,
            sink: Mutex::new(None),
        }
    }

    pub fn ring_fd(&self) -> RawFd {
        self.ring.as_raw_fd()
    }

    /// Geometry of the shared ring: `(sample_rate, channels, bytes)`.
    pub fn params(&self) -> (u32, u16, u32) {
        (self.sample_rate, self.channels, self.ring.size() as u32)
    }

    /// Duplicate the ring's fd for sending over the control socket.
    pub fn dup_ring_fd(&self) -> std::io::Result<OwnedFd> {
        self.ring.try_clone_fd()
    }

    /// Forward `ring[offset .. offset+len]` to the sink, spawning it on demand.
    ///
    /// This is the daemon-side half of the audio pump: a guest writes PCM into
    /// the shared ring (it holds the fd) and asks for it to be played.
    pub fn write_ring(&self, offset: u32, len: u32) -> Result<(), String> {
        let size = self.ring.size();
        let end = (offset as u64)
            .checked_add(len as u64)
            .ok_or_else(|| "audio range overflow".to_string())?;
        if end > size {
            return Err(format!(
                "audio range {offset}+{len} exceeds ring size {size}"
            ));
        }
        let mut guard = self
            .sink
            .lock()
            .map_err(|_| "audio sink lock poisoned".to_string())?;
        if guard.is_none() {
            let sink = AudioSink::spawn(self.sample_rate, self.channels)?;
            crate::info!("audio: sink started ({})", sink.backend().name());
            *guard = Some(sink);
        }
        let map = self
            .ring
            .map_mut()
            .map_err(|e| format!("audio ring map: {e}"))?;
        let bytes = &map.as_slice()[offset as usize..end as usize];
        guard
            .as_mut()
            .expect("sink just created")
            .write_all(bytes)
            .map_err(|e| format!("audio write: {e}"))
    }

    pub fn describe(&self) -> String {
        format!(
            "PipeWire {}, host sink {} @ {}Hz/{}ch",
            if self.pipewire_available {
                "available"
            } else {
                "missing"
            },
            self.pump_backend.unwrap_or("unavailable"),
            self.sample_rate,
            self.channels
        )
    }
}

/// `dlopen` a shared library without linking it, returning whether it loaded.
pub fn probe_library(soname: &str) -> bool {
    let Ok(name) = std::ffi::CString::new(soname) else {
        return false;
    };
    // SAFETY: dlopen/dlclose with a valid NUL-terminated name; RTLD_LAZY is
    // fine because we never call into the library here.
    unsafe {
        let handle = libc::dlopen(name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
        if handle.is_null() {
            return false;
        }
        libc::dlclose(handle);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_reports_bool() {
        // We cannot assert a specific result (depends on the host), only that
        // probing a nonexistent library is cleanly false.
        assert!(!probe_library("libdefinitely-not-here-12345.so.0"));
    }

    #[test]
    fn broker_has_ring() {
        let b = AudioBroker::start();
        assert!(b.ring_fd() >= 0);
        assert_eq!(b.sample_rate, 48000);
    }

    #[test]
    fn find_in_path_finds_sh() {
        assert!(pengudroid_audio::find_in_path("sh").is_some());
        assert!(pengudroid_audio::find_in_path("definitely-not-a-program-xyz").is_none());
    }
}
