//! `adb forward tcp:N tcp:M`: a Host connection reaches a guest ServerSocket.
//!
//! The guest's loopback lives in the session netns. The network relay
//! supervisor runs a small forwarder inside that netns that listens on a Host
//! Unix socket (in its 0700 state directory) and dials `127.0.0.1:M`; this
//! module asks for it and bridges the adb stream to that socket. The adb server
//! owns the Host TCP listener and `--list`/`--remove`/`--remove-all`; the
//! device side never dials any address other than the guest's loopback, and the
//! forwarder dies with the session.

use std::io;
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use super::wire::Stream;
use super::Device;
use crate::engine::serve::ServeEngine;

/// Bridge one `tcp:<port>` adb stream to the running guest's `127.0.0.1:<port>`.
pub(super) fn tcp(port: u16, device: &Arc<Device>, stream: &mut Stream) -> io::Result<()> {
    match connect(device, port) {
        Ok(fd) => super::wire::bridge_fd(stream, fd),
        Err(error) => {
            let message = format!("acos: adb forward tcp:{port}: {error}\n");
            stream.write_raw(message.as_bytes())
        }
    }
}

fn connect(device: &Device, port: u16) -> Result<OwnedFd, String> {
    let engine = device.engine()?;
    let id = device.session_id();
    if engine.guest_view(&id).is_none() {
        return Err("no app is running in this ACOS session".to_string());
    }
    let session = acos_services::network::relay_session_name(&id);
    let mut client = acos_netd::client::Client::connect().map_err(|error| {
        format!(
            "the guest has no network session (`{session}`): {}",
            error.message
        )
    })?;
    let socket = client.guest_port(&session, port).map_err(|error| error.message)?;
    let unix = UnixStream::connect(&socket)
        .map_err(|error| format!("connect guest port {port}: {error}"))?;
    Ok(unsafe { OwnedFd::from_raw_fd(unix.into_raw_fd()) })
}
