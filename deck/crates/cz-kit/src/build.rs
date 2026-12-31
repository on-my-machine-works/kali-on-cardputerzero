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
//! This is flipctl-app's own `build::compile` with `@cz-kit` added beside
//! `@theme`, `@flipctl` and `@app`. It is a copy rather than a call so that
//! flipctl-app, which is the shell's and synced from upstream, stays as upstream
//! has it: keep the two in step when a sync changes upstream's. The tokens become
//! the `FlipperTheme` global, and the panel's pixel fonts are pre-rasterised for
//! the software renderer at 16px, the one size they are exact at. That drops the
//! runtime font engine and fontconfig scan, which is a large part of staying
//! under the 18 MiB budget.
//!
//! cz-kit's own build script compiles the shared window and test gallery with this same file.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// The shell's crates, by this repo's layout: where `deck/Cargo.toml` points its
/// `flipctl-app` dependency.
const SHELL_CRATES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../shell/crates");

/// The shell's widget library (`@flipctl`), the tokens it is themed from, and
/// flipctl-app's own pages (`@app`): what flipctl-app's build script records.
fn shell_paths() -> (PathBuf, PathBuf, PathBuf) {
    let crates = Path::new(SHELL_CRATES);
    let ui = crates.join("flipper-ui");
    (ui.join("ui"), ui.join("tokens.toml"), crates.join("flipctl-app").join("ui"))
}

/// Compile `path` (relative to the app's manifest dir) for `slint::include_modules!()`.
pub fn compile(path: impl AsRef<Path>) {
    println!("cargo:rerun-if-changed=ui");
    let entry = path.as_ref().to_str().expect("utf-8 .slint path");
    compile_with_kit(entry, Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/ui")));
}

/// Compile `entry` with `kit_ui` as `@cz-kit`.
pub(crate) fn compile_with_kit(entry: &str, kit_ui: &Path) {
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let (ui, tokens, app) = shell_paths();
    for dir in [&tokens, &ui, &app, &kit_ui.to_path_buf()] {
        println!("cargo:rerun-if-changed={}", dir.display());
    }
    println!("cargo:rerun-if-changed={entry}");

    let doc = flipper_tokens::parse(&std::fs::read_to_string(&tokens).expect("tokens.toml"));
    let theme = out.join("theme.slint");
    flipper_tokens::write_if_changed(&theme, &flipper_tokens::slint_theme(&doc));

    // Pinned at 16, and it must stay there: the panel's fonts are pixel fonts
    // that rasterise with zero partial coverage at 16px and antialias at any
    // other size.
    std::env::set_var("SLINT_FONT_SIZES", "16");

    let libs = HashMap::from([
        ("theme".to_string(), theme),
        ("flipctl".to_string(), ui),
        ("app".to_string(), app),
        ("cz-kit".to_string(), kit_ui.to_path_buf()),
    ]);
    let config = slint_build::CompilerConfiguration::new()
        .embed_resources(slint_build::EmbedResourcesKind::EmbedForSoftwareRenderer)
        .with_library_paths(libs);
    slint_build::compile_with_config(entry, config)
        .unwrap_or_else(|e| panic!("compile {entry}: {e}"));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The layout this copies flipctl-app's build from: moving the shell breaks
    /// this test rather than every app's build.
    #[test]
    fn the_shell_is_where_the_workspace_says() {
        let (ui, tokens, app) = shell_paths();
        assert!(ui.join("frame.slint").is_file(), "{}", ui.display());
        assert!(tokens.is_file(), "{}", tokens.display());
        assert!(app.join("pages.slint").is_file(), "{}", app.display());
    }
}
