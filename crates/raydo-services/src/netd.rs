//! The relay's control surface, as the module framework sees it.
//!
//! The code lives in `raydo-netd-ctl` (it needs `libc`, and this crate is
//! `#![forbid(unsafe_code)]`); this module is the one path `raydo-services` code
//! uses, so the module's control ops and `raydo_net` cannot drift apart.
//!
//! * [`client`] — the relay supervisor's client (`status`, `offline`, `delay`,
//!   `host_port`, …).
//! * [`net_ctl`] — the `raydo_net` action names, schema and parser.
//! * [`proto`] — the line protocol and its structured error codes.

pub use raydo_netd_ctl::{client, net_ctl, proto, NETD_SOCK};
