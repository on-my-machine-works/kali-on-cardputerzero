fn main() -> Result<(), slint::PlatformError> {
    if std::env::args().nth(1).as_deref() == Some("--camera-player") {
        cz_camera::jack::player();
        return Ok(());
    }
    cz_camera::run()
}
