//! Print the generated `docs/MCP.md` tool table.
//!
//! Usage:
//!   cargo run -p raydo-mcp --example gen-tools-docs
//!
//! The output is the exact block that `tools/docs.rs` checks between the
//! `RAYDO_TOOLS_BEGIN` / `RAYDO_TOOLS_END` markers.

fn main() {
    print!("{}", raydo_mcp::descriptors::tools_markdown());
}
