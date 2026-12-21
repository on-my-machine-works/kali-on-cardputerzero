fn main() {
    if std::env::var_os("CARGO_FEATURE_GUI").is_some() {
        cz_kit::build::compile("ui/app.slint");
    }
}
