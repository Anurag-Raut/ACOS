//! `adb reverse tcp:P tcp:P`: the guest's `localhost:P` reaches the Host's.
//!
//! The Session network's `hostport` control opens a Host loopback port under its
//! own number, so both ports must be equal. `adb forward` has no counterpart: no
//! path leads from the Host into a Session's network.

use std::io;
use std::sync::Arc;

use serde_json::json;

use super::wire::Stream;
use super::Device;
use crate::engine::serve::ServeEngine;

/// Open Host port `port` to the running guest of session `id`.
pub(super) fn open(engine: &ServeEngine, id: &str, port: u16) -> Result<(), String> {
    set(engine, id, port, true)
}

fn set(engine: &ServeEngine, id: &str, port: u16, on: bool) -> Result<(), String> {
    engine
        .with_guest(id, |session| {
            session.service_op(json!({
                "op": "ctl", "id": acos_services::modules::network::MODULE_ID,
                "ctl_op": "hostport", "args": {"port": port, "on": on},
            }))
        })
        .map(|_| ())
}

fn tcp_port(spec: &str) -> Result<u16, String> {
    spec.strip_prefix("tcp:")
        .and_then(|port| port.parse().ok())
        .filter(|port| *port > 0)
        .ok_or_else(|| format!("ACOS reverses only tcp:<port>, not '{spec}'"))
}

/// Answer one `reverse:<request>` stream in adb's `OKAY`/`FAIL` form.
pub(super) fn handle(request: &str, device: &Arc<Device>, stream: &mut Stream) -> io::Result<()> {
    let answer = match run(request, device) {
        Ok(None) => "OKAY".to_string(),
        Ok(Some(text)) => format!("{:04x}{text}", text.len()),
        Err(error) => format!("FAIL{:04x}{error}", error.len()),
    };
    stream.write_raw(answer.as_bytes())
}

fn run(request: &str, device: &Device) -> Result<Option<String>, String> {
    let engine = device.engine()?;
    let id = device.session_id();
    let live = engine.guest_view(&id).is_some();
    if request == "list-forward" {
        let ports = device.state().reverse.clone();
        return Ok(Some(ports.iter().map(|p| format!("acos tcp:{p} tcp:{p}\n")).collect()));
    }
    if request == "killforward-all" {
        for port in std::mem::take(&mut device.state().reverse) {
            if live {
                set(&engine, &id, port, false)?;
            }
        }
        return Ok(None);
    }
    if let Some(spec) = request.strip_prefix("killforward:") {
        let port = tcp_port(spec)?;
        if !device.state().reverse.contains(&port) {
            return Err(format!("listener '{spec}' not found"));
        }
        if live {
            set(&engine, &id, port, false)?;
        }
        device.state().reverse.retain(|open| *open != port);
        return Ok(None);
    }
    let Some(specs) = request.strip_prefix("forward:") else {
        return Err(format!("ACOS does not support 'reverse:{request}'"));
    };
    let specs = specs.strip_prefix("norebind:").unwrap_or(specs);
    let (remote, local) = specs.split_once(';').ok_or("bad forward request")?;
    let (remote, local) = (tcp_port(remote)?, tcp_port(local)?);
    if remote != local {
        return Err(format!(
            "ACOS reverses a port only to the same Host port (tcp:{remote} to tcp:{remote})"
        ));
    }
    if live {
        open(&engine, &id, remote)?;
    }
    let mut state = device.state();
    if !state.reverse.contains(&remote) {
        state.reverse.push(remote);
    }
    Ok(None)
}
