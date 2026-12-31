#[allow(dead_code)]
#[path = "src/build.rs"]
mod build;

fn main() {
    println!("cargo:rerun-if-changed=ui");
    let ui = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
    if cfg!(feature = "gallery") {
        build::compile_with_kit("ui/gallery.slint", &ui);
    }
    if cfg!(feature = "window") {
        build::compile_with_kit("ui/app.slint", &ui);
    }
}
