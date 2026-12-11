//! Compiles the widget gallery for cz-kit's own headless tests, with the same
//! build step the apps use.

#[allow(dead_code)]
#[path = "src/build.rs"]
mod build;

fn main() {
    println!("cargo:rerun-if-changed=ui");
    let ui = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
    build::compile_with_kit("ui/gallery.slint", &ui);
}
