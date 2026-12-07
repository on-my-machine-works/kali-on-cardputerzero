//! Build-script half: compile an app's `.slint` against cz-kit's components,
//! which are themselves built on the shell's widget library.
//!
//! ```ignore
//! // apps/cz-foo/build.rs
//! fn main() {
//!     cz_kit::build::compile("ui/app.slint");
//! }
//! ```
//!
//! and in the `.slint`: `import { DeckScaffold, DeckBody } from "@cz-kit/kit.slint";`
//!
//! This is flipctl-app's own build step with `@cz-kit` added beside `@theme`,
//! `@flipctl` and `@app`: the tokens become the `FlipperTheme` global, and the
//! panel's pixel fonts are pre-rasterised for the software renderer at 16px,
//! the one size they are exact at. That drops the runtime font engine and
//! fontconfig scan, which is a large part of staying under the 18 MiB budget.

use std::path::{Path, PathBuf};

/// Compile `path` (relative to the app's manifest dir) for `slint::include_modules!()`.
pub fn compile(path: impl AsRef<Path>) {
    println!("cargo:rerun-if-changed=ui");
    let entry = path.as_ref().to_str().expect("utf-8 .slint path");
    flipctl_app::build::compile_with(entry, &[("cz-kit", PathBuf::from(crate::UI_DIR))]);
}
