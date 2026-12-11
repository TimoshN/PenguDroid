//! Connection-local hardware decoding. Native driver objects never leave the
//! serving thread; only exported descriptors and release flags cross into graphics.
use super::{Daemon, Message};
use pengudroid_hostgpu::video::{streamcamera, Decoder, HardwareFrame, ReceiveStatus, SendStatus};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;
use std::{collections::BTreeMap, os::fd::OwnedFd};

const MAX_HELD: usize = 4;

struct HeldFrame {
    frame: HardwareFrame,
    released: Option<Arc<AtomicBool>>,
}
struct Session {
    decoder: Decoder,
    held: Vec<HeldFrame>,
    surface: u32,
    decoded: u64,
    presented: u64,
    last_pts_us: Option<i64>,
    eos_sent: bool,
    eos_received: bool,
}
/// Decoded frames the guest has not shown (yet). Its Codec2 pipeline holds at
/// most output delay + rendering depth + smoothness buffers, about sixteen.
const MAX_HELD_UNSHOWN: usize = 24;
/// Shown frames kept until the compositor releases their buffer. It never
/// holds more than three per surface; the margin covers a replaced layer.
const MAX_HELD_SHOWN: usize = 8;

struct HeldEntry {
    id: u64,
    frame: HardwareFrame,
    announced: bool,
    /// Set once shown; true after `wl_buffer.release`.
    released: Option<Arc<AtomicBool>>,
}
/// A decoder whose frames wait for the guest to name them (`VideoHeldPresent`).
struct HeldSession {
    decoder: Decoder,
    frames: std::collections::VecDeque<HeldEntry>,
    next_id: u64,
    eos_sent: bool,
    eos_received: bool,
}
#[derive(Default)]
pub(super) struct VideoConnection {
    session: Option<Session>,
    held: Option<HeldSession>,
    streamcamera: Option<streamcamera::Decoder>,
    native: Option<NativeSession>,
}

/// The decoder stops before the exported-frame references drop (field order).
struct NativeSession {
    decoder: streamcamera::Decoder,
    frames: BTreeMap<u64, streamcamera::NativeFrame>,
    next_id: u64,
    source_probe: Option<streamcamera::SourceProbe>,
    previous_source_pts: Option<u64>,
}

impl NativeSession {
    fn decode(
        &mut self,
        pts: u64,
        keyframe: bool,
        eos: bool,
        data: &[u8],
    ) -> Result<(Message, Vec<OwnedFd>), String> {
        if self.frames.len() >= 2 {
            return Err("release a StreamCamera native frame before decoding more".into());
        }
        if eos && !data.is_empty() {
            return Err("StreamCamera EOS must not carry input".into());
        }
        if eos {
            self.decoder.end_of_stream()?;
        } else if !data.is_empty() {
            self.decoder.send(data, pts, keyframe)?;
        }
        let timeout = if data.is_empty() {
            Duration::from_secs(2)
        } else if keyframe {
            Duration::from_millis(150)
        } else {
            Duration::from_millis(8)
        };
        let (frame, fds) = if let Some(frame) = self.decoder.receive_native(timeout)? {
            let id = self.next_id;
            self.next_id = id.checked_add(1).ok_or("native frame ID overflow")?;
            if let Some(probe) = &self.source_probe {
                let repeated_pts = self
                    .previous_source_pts
                    .replace(frame.pts_us)
                    .is_some_and(|previous| frame.pts_us <= previous);
                match probe.observe(&frame, id, repeated_pts) {
                    Ok(observation) => {
                        crate::info!(
                            "StreamCamera source before export: id={id} pts={} marker={:?} callback_age_us={}",
                            frame.pts_us, observation.initial, observation.callback_age_us
                        );
                        if !observation.descriptors_before.is_empty() {
                            crate::info!(
                                "StreamCamera retained descriptors: id={id} before={:?} after={:?}",
                                observation.descriptors_before,
                                observation.descriptors_after
                            );
                        }
                        if !observation.retries.is_empty() {
                            crate::info!(
                                "StreamCamera retained samples: id={id} pts={} again_us={:?}",
                                frame.pts_us,
                                observation.retries
                            );
                        }
                    }
                    Err(err) => crate::info!(
                        "StreamCamera source before export: id={id} pts={} probe error: {err}",
                        frame.pts_us
                    ),
                }
            }
            let fds = frame.dup_fds().map_err(|e| e.to_string())?;
            let mut descriptor = Vec::with_capacity(24 + frame.ints.len() * 4);
            for field in [
                i32::from(frame.width),
                i32::from(frame.height),
                frame.stride,
                frame.format,
            ] {
                descriptor.extend(field.to_le_bytes());
            }
            descriptor.extend(frame.usage.to_le_bytes());
            for word in &frame.ints {
                descriptor.extend(word.to_le_bytes());
            }
            let pts = frame.pts_us;
            self.frames.insert(id, frame);
            (Some((id, pts, descriptor)), fds)
        } else {
            (None, vec![])
        };
        Ok((
            Message::StreamCameraNativeFrame {
                drained: self.decoder.is_drained(),
                frame,
            },
            fds,
        ))
    }
}

pub(super) fn is_request(message: &Message) -> bool {
    matches!(
        message,
        Message::VideoDecoderOpen { .. }
            | Message::VideoPacket { .. }
            | Message::VideoDecoderFlush
            | Message::VideoDecoderClose
            | Message::VideoDecoderPoll
            | Message::VideoHeldOpen { .. }
            | Message::VideoHeldDecode { .. }
            | Message::VideoHeldPresent { .. }
            | Message::StreamCameraOpen { .. }
            | Message::StreamCameraDecode { .. }
            | Message::StreamCameraNativeOpen { .. }
            | Message::StreamCameraRelease { .. }
    )
}
impl VideoConnection {
    pub(super) fn handle(
        &mut self,
        daemon: &Daemon,
        pid: i32,
        message: Message,
    ) -> (Message, Vec<OwnedFd>) {
        let result = if self.native.is_some()
            || matches!(
                message,
                Message::StreamCameraNativeOpen { .. } | Message::StreamCameraRelease { .. }
            ) {
            self.request_native(pid, message)
        } else {
            self.request(daemon, pid, message)
                .map(|reply| (reply, vec![]))
        };
        result.unwrap_or_else(|message| (Message::Error { code: -22, message }, vec![]))
    }

    fn request_native(
        &mut self,
        pid: i32,
        message: Message,
    ) -> Result<(Message, Vec<OwnedFd>), String> {
        if let Message::StreamCameraNativeOpen {
            width,
            height,
            fps,
            extra,
            sample_source,
        } = message
        {
            if self.native.is_some()
                || self.streamcamera.is_some()
                || self.session.is_some()
                || self.held.is_some()
            {
                return Err("close the existing hardware decoder first".into());
            }
            let decoder = streamcamera::Decoder::open_native(
                streamcamera::Codec::H264,
                width,
                height,
                fps,
                &extra,
            )?;
            let source_probe = if sample_source {
                if (width, height) != (320, 192) {
                    return Err("source probe requires the stamped 320x192 fixture".into());
                }
                Some(streamcamera::SourceProbe::open()?)
            } else {
                None
            };
            self.native = Some(NativeSession {
                decoder,
                frames: BTreeMap::new(),
                next_id: 1,
                source_probe,
                previous_source_pts: None,
            });
            crate::info!("StreamCamera native AVC decoder opened for pid {pid} ({width}x{height})");
            return Ok((Message::VideoDecoderReady, vec![]));
        }
        let session = self
            .native
            .as_mut()
            .ok_or("no native StreamCamera decoder on this connection")?;
        match message {
            Message::StreamCameraDecode {
                pts_us,
                keyframe,
                eos,
                data,
            } => session.decode(pts_us, keyframe, eos, &data),
            Message::StreamCameraRelease { id } => {
                session
                    .frames
                    .remove(&id)
                    .ok_or("unknown native StreamCamera frame ID")?;
                Ok((Message::Ack, vec![]))
            }
            Message::VideoDecoderClose if session.frames.is_empty() => {
                self.native = None;
                Ok((Message::Ack, vec![]))
            }
            _ => Err("invalid request for an active native StreamCamera decoder".into()),
        }
    }

    fn request(&mut self, daemon: &Daemon, pid: i32, message: Message) -> Result<Message, String> {
        if let Message::StreamCameraOpen {
            width,
            height,
            extra,
        } = &message
        {
            if self.session.is_some() || self.held.is_some() || self.streamcamera.is_some() {
                return Err("close the existing hardware decoder first".into());
            }
            let decoder =
                streamcamera::Decoder::open(streamcamera::Codec::H264, *width, *height, 30, extra)?;
            crate::info!("StreamCamera AVC decoder opened for pid {pid} ({width}x{height})");
            self.streamcamera = Some(decoder);
            return Ok(Message::VideoDecoderReady);
        }
        if let Some(decoder) = &mut self.streamcamera {
            return match message {
                Message::StreamCameraDecode {
                    pts_us,
                    keyframe,
                    eos,
                    data,
                } => {
                    if eos && !data.is_empty() {
                        return Err("StreamCamera EOS must not carry input".into());
                    }
                    if eos {
                        decoder.end_of_stream()?;
                    } else if !data.is_empty() {
                        decoder.send(&data, pts_us, keyframe)?;
                    }
                    let timeout = if data.is_empty() {
                        Duration::from_secs(2)
                    } else if keyframe {
                        // The first IDR also starts the vendor codec. Allow
                        // it to deliver an already decodable first frame
                        // before a player waits for output to preroll.
                        Duration::from_millis(150)
                    } else {
                        Duration::from_millis(8)
                    };
                    let frame = decoder
                        .receive(timeout)?
                        .map(|f| (f.pts_us, f.width as u16, f.height as u16, f.i420));
                    Ok(Message::StreamCameraFrame {
                        drained: decoder.is_drained(),
                        frame,
                    })
                }
                Message::VideoDecoderClose => {
                    self.streamcamera = None;
                    Ok(Message::Ack)
                }
                _ => Err("this connection has a StreamCamera decoder".into()),
            };
        }
        if matches!(message, Message::StreamCameraDecode { .. }) {
            return Err("no StreamCamera decoder on this connection".into());
        }
        if let Message::VideoHeldOpen {
            codec,
            device,
            extra,
        } = message
        {
            if self.session.is_some() || self.held.is_some() {
                return Err("close the existing hardware decoder first".into());
            }
            let decoder = Decoder::open(&codec, std::path::Path::new(&device), &extra)?;
            self.held = Some(HeldSession {
                decoder,
                frames: Default::default(),
                next_id: 1,
                eos_sent: false,
                eos_received: false,
            });
            return Ok(Message::VideoDecoderReady);
        }
        if let Some(held) = self.held.as_mut() {
            return match message {
                Message::VideoHeldDecode {
                    pts_us,
                    data,
                    end_of_stream,
                } => held.decode(daemon, pts_us, &data, end_of_stream),
                Message::VideoHeldPresent {
                    frame_id,
                    surface_id,
                } => held.present(daemon, pid, frame_id, surface_id),
                Message::VideoDecoderFlush => {
                    held.decoder.flush();
                    // The guest discards its undisplayed buffers on a flush, so
                    // nothing can name these frames any more. Shown ones stay
                    // until the compositor lets go of them.
                    held.frames.retain(|entry| entry.released.is_some());
                    held.eos_sent = false;
                    held.eos_received = false;
                    Ok(Message::Ack)
                }
                Message::VideoDecoderClose => {
                    self.held = None;
                    Ok(Message::Ack)
                }
                _ => Err("this connection has a held hardware decoder".into()),
            };
        }
        if matches!(
            message,
            Message::VideoHeldDecode { .. } | Message::VideoHeldPresent { .. }
        ) {
            return Err("no held hardware decoder on this connection".into());
        }
        if let Message::VideoDecoderOpen {
            surface_id,
            codec,
            device,
            extra,
        } = message
        {
            if self.session.is_some() {
                return Err("close the existing hardware decoder first".into());
            }
            {
                let graphics = daemon.graphics.lock().unwrap();
                let graphics = graphics.as_ref().ok_or("graphics unavailable")?;
                if !graphics.contains_surface(surface_id)
                    || daemon.surface_owner.lock().unwrap().get(&surface_id) != Some(&pid)
                {
                    return Err(
                        "hardware decoder surface is unavailable or belongs to another process"
                            .into(),
                    );
                }
            }
            let decoder = Decoder::open(&codec, std::path::Path::new(&device), &extra)?;
            self.session = Some(Session {
                decoder,
                held: Vec::new(),
                surface: surface_id,
                decoded: 0,
                presented: 0,
                last_pts_us: None,
                eos_sent: false,
                eos_received: false,
            });
            return Ok(Message::VideoDecoderReady);
        }
        if message == Message::VideoDecoderClose {
            if let Some(session) = self.session.take() {
                // Detach the import. Closing the decoder stops pool reuse, and
                // exported DMA-BUF references keep compositor storage alive.
                if let Some(graphics) = daemon.graphics.lock().unwrap().as_mut() {
                    graphics.present(session.surface);
                }
                drop(session);
            }
            return Ok(Message::Ack);
        }
        let session = self
            .session
            .as_mut()
            .ok_or("no hardware decoder on this connection")?;
        match message {
            Message::VideoDecoderFlush => {
                session.decoder.flush();
                // Submitted frames stay retained until actual release. Pending
                // frames from the previous stream generation can be discarded.
                session.held.retain(|frame| frame.released.is_some());
                session.decoded = 0;
                session.presented = 0;
                session.last_pts_us = None;
                session.eos_sent = false;
                session.eos_received = false;
                Ok(session.status(false))
            }
            Message::VideoPacket {
                pts_us,
                data,
                end_of_stream,
            } => {
                if (end_of_stream && !data.is_empty()) || (!end_of_stream && data.is_empty()) {
                    return Err(
                        "send one nonempty access unit or an empty EOS; use Poll to drain".into(),
                    );
                }
                if session.eos_sent {
                    return Err("decoder is draining; flush before sending another packet".into());
                }
                session.pump(daemon, pid)?;
                if session.blocked() {
                    return Ok(session.status(false));
                }
                let accepted = if end_of_stream {
                    session.decoder.end_of_stream()? == SendStatus::Accepted
                } else {
                    session.decoder.send(&data, pts_us)? == SendStatus::Accepted
                };
                if accepted && end_of_stream {
                    session.eos_sent = true;
                }
                session.drain(daemon, pid)?;
                Ok(session.status(accepted))
            }
            Message::VideoDecoderPoll => {
                session.drain(daemon, pid)?;
                Ok(session.status(false))
            }
            _ => Err("unexpected hardware decoder command".into()),
        }
    }
}
impl Session {
    fn blocked(&self) -> bool {
        self.held.len() >= MAX_HELD || self.held.iter().any(|frame| frame.released.is_none())
    }
    fn status(&self, input_accepted: bool) -> Message {
        Message::VideoDecodeStatus {
            input_accepted,
            decoded: self.decoded,
            presented: self.presented,
            end_of_stream: self.eos_received,
            blocked: self.blocked(),
            last_pts_us: self.last_pts_us,
        }
    }
    fn pump(&mut self, daemon: &Daemon, pid: i32) -> Result<(), String> {
        // Read releases before pruning. Only graphics holds the Wayland queue.
        let mut guard = daemon.graphics.lock().unwrap();
        let graphics = guard.as_mut().ok_or("graphics unavailable")?;
        graphics.poll();
        if !graphics.contains_surface(self.surface)
            || daemon.surface_owner.lock().unwrap().get(&self.surface) != Some(&pid)
        {
            return Err("hardware decoder surface was retired".into());
        }
        self.held.retain(|frame| {
            !frame
                .released
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Acquire))
        });
        for held in &mut self.held {
            if held.released.is_some() {
                continue;
            }
            let export = held.frame.export()?;
            let Some(released) = graphics.present_video_dmabuf(self.surface, export)? else {
                break;
            };
            held.released = Some(released);
            self.presented += 1;
            self.last_pts_us = Some(held.frame.pts_us());
        }
        Ok(())
    }
    fn drain(&mut self, daemon: &Daemon, pid: i32) -> Result<(), String> {
        self.pump(daemon, pid)?;
        while !self.blocked() && !self.eos_received {
            match self.decoder.receive()? {
                ReceiveStatus::Frame(frame) => {
                    self.decoded += 1;
                    self.held.push(HeldFrame {
                        frame,
                        released: None,
                    });
                    self.pump(daemon, pid)?;
                }
                ReceiveStatus::NeedsInput => break,
                ReceiveStatus::EndOfStream => self.eos_received = true,
                ReceiveStatus::FramesHeld => break,
            }
        }
        Ok(())
    }
}
impl HeldSession {
    fn decode(
        &mut self,
        daemon: &Daemon,
        pts_us: i64,
        data: &[u8],
        end_of_stream: bool,
    ) -> Result<Message, String> {
        if end_of_stream && !data.is_empty() {
            return Err("an EOS packet carries no data".into());
        }
        self.prune(daemon);
        let mut accepted = false;
        if !data.is_empty() {
            if self.eos_sent {
                return Err("decoder is draining; flush before sending another packet".into());
            }
            loop {
                if self.decoder.send(data, pts_us)? == SendStatus::Accepted {
                    break;
                }
                // The decoder wants its output taken first. If it then has none
                // to give, retrying would spin forever.
                if self.receive()? == 0 {
                    return Err("hardware decoder accepts no input and yields no frame".into());
                }
            }
            accepted = true;
        } else if end_of_stream && !self.eos_sent {
            self.eos_sent = self.decoder.end_of_stream()? == SendStatus::Accepted;
            accepted = self.eos_sent;
        }
        self.receive()?;
        let frame = self
            .frames
            .iter_mut()
            .find(|entry| !entry.announced)
            .map(|entry| {
                entry.announced = true;
                (
                    entry.id,
                    entry.frame.pts_us(),
                    entry.frame.width(),
                    entry.frame.height(),
                )
            });
        let drained = frame.is_none() && self.eos_received;
        Ok(Message::VideoHeldFrame {
            accepted,
            frame,
            drained,
        })
    }
    /// Take every frame the decoder has ready; returns how many.
    fn receive(&mut self) -> Result<usize, String> {
        let mut taken = 0;
        while !self.eos_received {
            match self.decoder.receive()? {
                ReceiveStatus::Frame(frame) => {
                    let id = self.next_id;
                    self.next_id += 1;
                    self.frames.push_back(HeldEntry {
                        id,
                        frame,
                        announced: false,
                        released: None,
                    });
                    taken += 1;
                    self.evict()?;
                }
                ReceiveStatus::EndOfStream => self.eos_received = true,
                ReceiveStatus::NeedsInput => break,
                ReceiveStatus::FramesHeld => {
                    // The plugin's own cap; eviction below it should prevent this.
                    return Err("hardware decoder is out of frame slots".into());
                }
            }
        }
        Ok(taken)
    }
    /// Bound what an unresponsive or buggy guest can make the GPU keep.
    fn evict(&mut self) -> Result<(), String> {
        while self
            .frames
            .iter()
            .filter(|entry| entry.released.is_none())
            .count()
            > MAX_HELD_UNSHOWN
        {
            // Only a frame the guest already knows about may go: an unannounced
            // one is a picture its pipeline is still waiting for.
            let Some(index) = self
                .frames
                .iter()
                .position(|entry| entry.released.is_none() && entry.announced)
            else {
                return Err("guest is not collecting decoded frames".into());
            };
            self.frames.remove(index);
        }
        while self
            .frames
            .iter()
            .filter(|entry| entry.released.is_some())
            .count()
            > MAX_HELD_SHOWN
        {
            let index = self
                .frames
                .iter()
                .position(|entry| entry.released.is_some())
                .unwrap();
            self.frames.remove(index);
        }
        Ok(())
    }
    /// Forget shown frames whose buffer the compositor has released.
    fn prune(&mut self, daemon: &Daemon) {
        if let Some(graphics) = daemon.graphics.lock().unwrap().as_mut() {
            graphics.poll();
        }
        self.frames.retain(|entry| {
            !entry
                .released
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Acquire))
        });
    }
    fn present(
        &mut self,
        daemon: &Daemon,
        pid: i32,
        frame_id: u64,
        surface: u32,
    ) -> Result<Message, String> {
        self.prune(daemon);
        let entry = self
            .frames
            .iter_mut()
            .find(|entry| entry.id == frame_id)
            .ok_or("held frame is gone (evicted or flushed)")?;
        if entry.released.is_some() {
            return Ok(Message::Ack);
        } // shown already
        let mut guard = daemon.graphics.lock().unwrap();
        let graphics = guard.as_mut().ok_or("graphics unavailable")?;
        if !graphics.contains_surface(surface)
            || daemon.surface_owner.lock().unwrap().get(&surface) != Some(&pid)
        {
            return Err("video surface is unavailable or belongs to another process".into());
        }
        // None: the surface already has three buffers the compositor has not
        // released, so this picture is skipped, as the software path does.
        if let Some(released) = graphics.present_video_dmabuf(surface, entry.frame.export()?)? {
            entry.released = Some(released);
        }
        self.evict()?;
        Ok(Message::Ack)
    }
}
