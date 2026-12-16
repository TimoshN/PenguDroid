//! Qt DMA-heap SurfaceViews only. A surface has at most one immutable
//! snapshot in transit. Waiting at the *next* swap lets the producer work
//! on its next frame without exposing incomplete pixels to Qt.

use super::heap::SnapshotTiming;
use crate::{
    lock_state, notify_frame_presented_vsync, EGLDisplay, EGLSync, EglClientWaitSync,
    EglDestroySync, Host, HostCallGuard, EGL_CONDITION_SATISFIED_KHR,
};
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::Instant;

struct Fence {
    // The host display is process-lifetime. An EGL sync, unlike the rendering
    // context, may be waited on and destroyed from a different thread.
    display: usize,
    sync: usize,
    wait: EglClientWaitSync,
    destroy: EglDestroySync,
}

impl Fence {
    unsafe fn create(host: &Host, display: EGLDisplay) -> Option<Self> {
        let create = host.create_sync?;
        let wait = host.client_wait_sync?;
        let destroy = host.destroy_sync?;
        let flush = host.gl_flush?;
        let sync = create(display, 0x30F9, std::ptr::null()); // EGL_SYNC_FENCE_KHR
        if sync.is_null() {
            return None;
        }
        flush(); // The waiter has no current context and cannot flush ours.
        Some(Self {
            display: display as usize,
            sync: sync as usize,
            wait,
            destroy,
        })
    }

    fn signalled(&self) -> bool {
        let _host = HostCallGuard::enter();
        let status = unsafe {
            (self.wait)(
                self.display as EGLDisplay,
                self.sync as EGLSync,
                0,
                1_000_000_000,
            )
        };
        status == EGL_CONDITION_SATISFIED_KHR
    }
}

impl Drop for Fence {
    fn drop(&mut self) {
        let _host = HostCallGuard::enter();
        unsafe { (self.destroy)(self.display as EGLDisplay, self.sync as EGLSync) };
    }
}

struct Job {
    fence: Fence,
    fd: OwnedFd,
    frame: super::DmabufExport,
    timing: Option<SnapshotTiming>,
}

impl Job {
    fn present(self, surface_id: u32) -> Result<(), String> {
        let start = Instant::now();
        if !self.fence.signalled() {
            return Err("GPU fence timed out or failed".into());
        }
        let ready = Instant::now();
        drop(self.fence);
        super::present_frame(&mut lock_state(), surface_id, &self.frame, true)?;
        drop(self.fd);
        if let Some(t) = self.timing {
            eprintln!(
                "[gleshim:heap-async] surface={surface_id} alloc_us={} setup_us={} wait_us={} ipc_us={}",
                t.alloc_us, t.setup_us, (ready - start).as_micros(), ready.elapsed().as_micros()
            );
        }
        notify_frame_presented_vsync();
        Ok(())
    }
}

pub(crate) struct Presenter {
    tx: SyncSender<Job>,
    done: Receiver<bool>,
    pending: bool,
    enabled: bool,
}

impl Presenter {
    pub fn start(surface_id: u32) -> Option<Self> {
        let (tx, rx) = mpsc::sync_channel::<Job>(1);
        let (ack, done) = mpsc::channel();
        std::thread::Builder::new()
            .name("pd-heap-present".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    let result = job.present(surface_id);
                    if let Err(e) = &result {
                        eprintln!("[gleshim:heap-async] surface={surface_id} disabling: {e}");
                    }
                    if ack.send(result.is_ok()).is_err() || result.is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self {
            tx,
            done,
            pending: false,
            enabled: true,
        })
    }

    /// Drain before changing transport or destroying the daemon ID. Never
    /// call under lock_state(): the worker needs it for the present/ACK.
    pub fn drain(&mut self) {
        if self.pending {
            self.enabled = self.done.recv().unwrap_or(false);
            self.pending = false;
        }
    }

    /// # Safety
    /// The caller has the producer context current on this host display.
    pub unsafe fn submit(
        &mut self,
        host: &Host,
        display: EGLDisplay,
        fd: &OwnedFd,
        frame: super::DmabufExport,
        timing: Option<SnapshotTiming>,
    ) -> bool {
        if !self.enabled || self.pending {
            return false;
        }
        let Ok(fd) = fd.try_clone() else { return false };
        let Some(fence) = Fence::create(host, display) else {
            self.enabled = false;
            return false;
        };
        // The producer closes the original descriptor on return from snapshot.
        // Keep even the metadata's descriptor tied to the worker's own copy.
        let frame = super::DmabufExport {
            fd: fd.as_raw_fd(),
            ..frame
        };
        self.pending = self
            .tx
            .send(Job {
                fence,
                fd,
                frame,
                timing,
            })
            .is_ok();
        self.enabled = self.pending;
        self.pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static DESTROYED: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn timeout(_: EGLDisplay, _: EGLSync, _: i32, _: u64) -> i32 {
        0x30F5 // EGL_TIMEOUT_EXPIRED_KHR
    }

    unsafe extern "C" fn destroy(_: EGLDisplay, _: EGLSync) -> u32 {
        DESTROYED.fetch_add(1, Ordering::SeqCst);
        1
    }

    #[test]
    fn timeout_drops_incomplete_frame_and_disables_worker() {
        let mut presenter = Presenter::start(1).unwrap();
        let (writer, mut peer) = UnixStream::pair().unwrap();
        peer.set_nonblocking(true).unwrap();
        let job = Job {
            fence: Fence {
                display: 1,
                sync: 2,
                wait: timeout,
                destroy,
            },
            frame: super::super::DmabufExport {
                fd: writer.as_raw_fd(),
                width: 1,
                height: 1,
                stride: 4,
                fourcc: 0,
                modifier: 0,
                offset: 0,
            },
            fd: writer.into(),
            timing: None,
        };
        presenter.tx.send(job).unwrap();
        presenter.pending = true;
        presenter.drain();
        assert!(!presenter.enabled);
        assert!(!presenter.pending);
        assert_eq!(DESTROYED.load(Ordering::SeqCst), 1);
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
        presenter.drain(); // destruction after a failed frame must not wait twice
    }
}
