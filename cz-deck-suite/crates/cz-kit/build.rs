//! Compiles the widget gallery for cz-kit's own headless tests.
fn main() {
    println!("cargo:rerun-if-changed=ui");
    let ui = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
    flipctl_app::build::compile_with("ui/gallery.slint", &[("cz-kit", ui)]);
}
