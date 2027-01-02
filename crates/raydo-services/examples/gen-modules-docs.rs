//! Print `docs/MODULES.md` from the module registry (ADR-0029 item 6).
//!
//! ```text
//! cargo run -p raydo-services --example gen-modules-docs > docs/MODULES.md
//! ```
//!
//! `crates/raydo-services/tests/modules_doc.rs` fails when the checked-in copy
//! differs, so this is the one way to change the document.

use raydo_services::module::ModuleRegistry;

fn main() {
    println!("<!-- RAYDO_MODULES_BEGIN -->");
    print!("{}", ModuleRegistry::standard().modules_markdown());
    println!("<!-- RAYDO_MODULES_END -->");
}
