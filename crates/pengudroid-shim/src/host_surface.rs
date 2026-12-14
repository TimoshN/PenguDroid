//! Guest requests to the daemon for host services associated with a surface.

use std::time::Duration;

use pengudroid_proto::{Message, Role, PROTO_VERSION};
use pengudroid_socket::Connection;

pub(crate) fn surface_id() -> Result<u32, String> {
    ["PENGUDROID_LAST_SURFACE_ID", "PENGUDROID_SURFACE_ID"]
        .iter()
        .find_map(|name| std::env::var(name).ok()?.trim().parse::<u32>().ok())
        .filter(|id| *id != 0)
        .ok_or_else(|| "guest has no host surface".to_string())
}

fn receive(conn: &Connection) -> Result<Message, String> {
    let (message, fds) = conn.recv_message().map_err(|e| e.to_string())?;
    if !fds.is_empty() {
        for fd in fds {
            unsafe { libc::close(fd) };
        }
        return Err("unexpected descriptors in host service reply".into());
    }
    match message {
        Message::Error { message, .. } => Err(message),
        other => Ok(other),
    }
}

pub(crate) fn request(message: Message, timeout: Option<Duration>) -> Result<Message, String> {
    let conn = Connection::connect_endpoint(&pengudroid_proto::default_socket_path())
        .map_err(|e| e.to_string())?;
    if timeout.is_some() {
        conn.set_read_timeout(timeout).map_err(|e| e.to_string())?;
        conn.set_write_timeout(timeout).map_err(|e| e.to_string())?;
    }
    conn.send_message(
        &Message::Hello {
            version: PROTO_VERSION,
            role: Role::Shim,
            pid: std::process::id() as i32,
        },
        &[],
    )
    .map_err(|e| e.to_string())?;
    if !matches!(receive(&conn)?, Message::Welcome { version: PROTO_VERSION, .. }) {
        return Err("unexpected host service handshake reply".into());
    }
    conn.send_message(&message, &[]).map_err(|e| e.to_string())?;
    receive(&conn)
}

pub(crate) fn open_web_url(url: &str) -> Result<(), String> {
    let message = Message::OpenWebUrl {
        surface_id: surface_id()?,
        url: url.into(),
    };
    match request(message, Some(Duration::from_millis(500)))? {
        Message::Ack => Ok(()),
        _ => Err("unexpected web link reply".into()),
    }
}
