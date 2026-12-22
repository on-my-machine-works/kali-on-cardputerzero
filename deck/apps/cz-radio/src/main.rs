fn main() -> Result<(), slint::PlatformError> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = cz_radio::cli(&args) {
        std::process::exit(code);
    }
    cz_radio::run()
}
