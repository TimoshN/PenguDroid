//! Qt imports the native handle directly. A socket travels with each frame:
//! an 'I' commits the import, EOF releases the BufferQueue slot. No timeout
//! can make a paused image writable while the scene graph still samples it.
use super::{producer_crop, Blast, BufferCrop, Gui, VideoLayer};
use crate::gralloc_buffer::{self, GrallocView};
use pengudroid_proto::Message;
use pengudroid_socket::Connection;
use std::ffi::c_void;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::net::UnixStream;

struct Frame {
    handle: *const c_void,
    view: GrallocView,
    crop: BufferCrop,
    surface_id: u32,
}

impl Frame {
    fn send(&self, conn: &Connection) -> Result<UnixStream, String> {
        // SAFETY: this consumer holds the acquired item through release.
        let (alloc_id, width, mut fds, ints) =
            unsafe { gralloc_buffer::export(self.handle) }.ok_or("unregistered YV12 buffer")?;
        let (guest, host) = UnixStream::pair().map_err(|e| e.to_string())?;
        guest.set_nonblocking(true).map_err(|e| e.to_string())?;
        fds.push(host.as_raw_fd());
        let msg = Message::PresentYv12 {
            surface_id: self.surface_id,
            width,
            height: self.view.height,
            stride: self.view.stride,
            usage: self.view.usage,
            alloc_id,
            crop: self.crop,
            ints,
        };
        submit(conn, &msg, &fds)?;
        Ok(guest)
    }

    /// The driver rejected this import. Snapshot the still-acquired frame
    /// via its actual gralloc mapping, never a guessed native handle fd.
    fn snapshot(&self, conn: &Connection) -> Result<(), String> {
        let fd = unsafe { libc::memfd_create(c"pengudroid-yv12".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error().to_string());
        }
        let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
        let mapped = gralloc_buffer::lock(self.handle, 3).ok_or("cannot map YV12")?;
        let len = mapped.stride * mapped.height * 3 / 2;
        let result = file.write_all(unsafe { std::slice::from_raw_parts(mapped.y, len) });
        gralloc_buffer::unlock(self.handle);
        result.map_err(|e| e.to_string())?;
        submit(
            conn,
            &Message::PresentShm {
                surface_id: self.surface_id,
                width: self.view.width,
                height: self.view.height,
                stride: self.view.stride,
                format: self.view.format as u32,
                native_window: 0,
                alloc_id: 0,
                presenter_serial: 0,
                crop: self.crop,
            },
            &[file.as_raw_fd()],
        )
    }
}

fn submit(conn: &Connection, msg: &Message, fds: &[i32]) -> Result<(), String> {
    conn.send_message(msg, fds).map_err(|e| e.to_string())?;
    match conn.recv_message().map_err(|e| e.to_string())?.0 {
        Message::Ack => Ok(()),
        Message::Error { message, .. } => Err(message),
        other => Err(format!("unexpected YV12 reply: {other:?}")),
    }
}

struct Lease {
    frame: Frame,
    socket: UnixStream,
    accepted: bool,
    item: Vec<u64>,
}

#[derive(Default)]
pub(super) struct Queue {
    held: Vec<Lease>,
    spare: Option<Vec<u64>>,
    rejected: bool,
    imported: u64,
}

impl Queue {
    /// Returns true if the acquired item was moved into a lease.
    pub(super) fn present(
        &mut self,
        gui: &Gui,
        item: &mut Vec<u64>,
        conn: &Connection,
        layer: &VideoLayer,
        handle: *const c_void,
        crop: BufferCrop,
    ) -> Result<bool, String> {
        let view = gralloc_buffer::find(handle).ok_or("unknown gralloc allocation")?;
        let crop = producer_crop(crop, view.width, view.height);
        crop.dimensions(view.width, view.height)?;
        let frame = Frame {
            handle,
            view,
            crop,
            surface_id: layer.id,
        };
        if !self.rejected {
            match frame.send(conn) {
                Ok(socket) => {
                    let free = self.spare.take().unwrap_or_else(|| super::new_item(gui));
                    self.held.push(Lease {
                        frame,
                        socket,
                        accepted: false,
                        item: std::mem::replace(item, free),
                    });
                    return Ok(true);
                }
                Err(e) => {
                    eprintln!("[blast] YV12 transport unavailable: {e}; using SHM");
                    self.rejected = true;
                }
            }
        }
        frame.snapshot(conn)?;
        Ok(false)
    }

    /// Poll without holding a graphics lock. Keep geometry updates running
    /// even while a hidden Qt window has not synchronized the pending image.
    pub(super) fn ready(&mut self, gui: &Gui, blast: &Blast, conn: &Connection) -> bool {
        let mut i = 0;
        while i < self.held.len() {
            let lease = &mut self.held[i];
            let mut byte = [0];
            match lease.socket.read(&mut byte) {
                Ok(1) if byte[0] == b'I' => {
                    lease.accepted = true;
                    self.imported += 1;
                    if self.imported == 1 || std::env::var_os("PENGUDROID_TRACE_VIDEO").is_some() {
                        eprintln!(
                            "[blast] YV12 direct import #{} surface={} crop={:?}",
                            self.imported, lease.frame.surface_id, lease.frame.crop
                        );
                    }
                    continue;
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    i += 1;
                    continue;
                }
                _ => {}
            }
            let mut lease = self.held.remove(i);
            if !lease.accepted {
                self.rejected = true;
                eprintln!("[blast] YV12 import rejected; switching to SHM");
                if let Err(e) = lease.frame.snapshot(conn) {
                    eprintln!("[blast] YV12 fallback failed: {e}");
                }
            }
            super::release_item(gui, blast, &mut lease.item);
            if let Some(mut old) = self.spare.replace(lease.item) {
                unsafe { (gui.item_dtor)(old.as_mut_ptr().cast()) };
            }
        }
        self.held.len() < 2 && self.held.iter().all(|l| l.accepted)
    }

    pub(super) fn finish(self, gui: &Gui, blast: &Blast) {
        // The retiring queue disconnects its producer. Qt owns independent
        // imported handles until the scene graph removes the layer.
        for mut lease in self.held {
            super::release_item(gui, blast, &mut lease.item);
            unsafe { (gui.item_dtor)(lease.item.as_mut_ptr().cast()) };
        }
        if let Some(mut spare) = self.spare {
            unsafe { (gui.item_dtor)(spare.as_mut_ptr().cast()) };
        }
    }
}
