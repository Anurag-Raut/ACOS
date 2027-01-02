//! # raydo-mcp
//!
//! An MCP (Model Context Protocol) stdio server that exposes the Raydo agent
//! API ([`docs/AGENT_API.md`](../../../docs/AGENT_API.md)) to AI coding agents.
//!
//! The server speaks newline-delimited JSON-RPC 2.0 on stdin/stdout (the MCP
//! stdio transport). stdout carries protocol frames only; every diagnostic goes
//! to stderr. Tools are the descriptors in [`raydo_protocol::mcp_tools`], one per
//! Raydo command, plus two server tools: `raydo_capabilities` and `raydo_help`.
//!
//! The runtime is behind the [`backend::Backend`] trait. [`backend::CliBackend`]
//! executes the `raydo` binary as a subprocess for the commands that binary
//! implements. [`session_backend::SessionBackend`] (installed by default) wraps
//! it with an in-process map of [`raydo_runtime::session::AgentSession`]s so that
//! `raydo_run`/`raydo_launch`, `raydo_observe`, `raydo_action`/`raydo_tap`/`raydo_key`/
//! `raydo_swipe`, `raydo_logs`, `raydo_status`, `raydo_reset` and `raydo_destroy`
//! hold their state across tool calls. As runtime capabilities land in
//! `raydo-cli`, they become available tools with no server changes.

#![deny(unsafe_op_in_unsafe_fn)]
// One controlled `libc::kill` call (see `process::kill_tree`) is the only unsafe
// code in this crate; everything else is safe Rust.

pub mod args;
pub mod backend;
pub mod base64;
pub mod bound;
pub mod daemon;
pub mod descriptors;
pub mod flutter_backend;
pub mod gate;
pub mod help;
pub mod identity;
pub mod jsonrpc;
pub mod paths;
pub mod preview;
pub mod private_daemon;
pub mod process;
pub mod rn_backend;
pub mod safety;
pub mod server;
pub mod session;
pub mod session_backend;
pub mod signals;
pub mod transport;

pub use backend::{Backend, BackendConfig, BackendInfo, CallContext, Capabilities, CliBackend};
pub use descriptors::{
    LATEST_PROTOCOL_VERSION, SERVER_NAME, SERVER_VERSION, SUPPORTED_PROTOCOL_VERSIONS,
};
pub use process::CancelToken;
pub use server::{Server, ServerConfig};
pub use session_backend::{ArtDaemonHandle, SessionBackend};
