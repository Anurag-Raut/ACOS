//! The relay's **control surface**: the supervisor's wire protocol, the client
//! that speaks it, and the `raydo_net` verb's action table.
//!
//! These lived inside `raydo-netd` (the supervisor binary) until NET5. They are
//! the *module's* control path — `network`'s [`Module::control`] ops are exactly
//! the `raydo_net` actions — so the module framework has to be able to use them.
//! The dependency has to point `raydo-services` → this crate and
//! `raydo-netd` → `raydo-services`, so the control surface is its own leaf crate:
//! it needs `libc` for `SCM_RIGHTS`, `setsid` and `kill`, and
//! `raydo-services` is `#![forbid(unsafe_code)]`.
//!
//! * [`proto`] — one JSON object per line over the control socket.
//! * [`client`] — find (or start) the host's supervisor, then speak that
//!   protocol: `status`, `spawn`, `detach`, `offline`, `delay`, `speed`,
//!   `host_port`.
//! * [`net_ctl`] — the `raydo_net` action names, their closed JSON Schema and the
//!   parser; `raydo-mcp` advertises the schema verbatim and both surfaces read it.
//! * [`pasta`] — where the pinned static `pasta` binary is, in one place: the
//!   `raydo doctor` check, the relay supervisor, the `needs_env: [pasta]`
//!   resolution and `tools/release/install.sh` all read this rule.
//!
//! [`Module::control`]: https://docs.rs/raydo-services

pub mod client;
pub mod net_ctl;
pub mod pasta;
pub mod proto;

/// The name of the supervisor's control socket inside its state directory.
pub const NETD_SOCK: &str = "netd.sock";
