//! DRM master detach/reclaim and `/dev/fb_lcd` browser mirroring for direct
//! framebuffer apps (`cz-term`, `cz-term80`, `camera_app`, `M5CardputerZero-*`, `APPLaunch`).

pub enum PanelOut {
    Kms(flipper_ui::kms::KmsSink),
    #[cfg(feature = "wayland")]
    Wl(flipper_ui::wl_sink::WlSink),
}

impl PanelOut {
    pub fn commit(
        &mut self,
        frame: flipper_ui::Frame<'_>,
        damage: flipper_ui::pixel::Rect,
    ) -> std::io::Result<()> {
        use flipper_ui::FrameSink;
        match self {
            Self::Kms(s) => s.commit(frame, damage),
            #[cfg(feature = "wayland")]
            Self::Wl(s) => s.commit(frame, damage),
        }
    }

    pub fn detach(&mut self) -> std::io::Result<()> {
        match self {
            Self::Kms(s) => s.detach(),
            #[cfg(feature = "wayland")]
            Self::Wl(_) => Ok(()),
        }
    }

    pub fn attach(&mut self) -> std::io::Result<()> {
        match self {
            Self::Kms(s) => s.attach(),
            #[cfg(feature = "wayland")]
            Self::Wl(_) => Ok(()),
        }
    }

    /// Keys, for the sink that also carries them. The KMS path reads evdev itself.
    pub fn poll_key(&mut self) -> Option<flipper_ui::KeyEvent> {
        match self {
            Self::Kms(_) => None,
            #[cfg(feature = "wayland")]
            Self::Wl(s) => {
                use flipper_ui::InputSource;
                s.poll()
            }
        }
    }

    pub fn flush_path(&self) -> String {
        match self {
            Self::Kms(s) => s.flush_path().to_string(),
            #[cfg(feature = "wayland")]
            Self::Wl(_) => "compositor".to_string(),
        }
    }

    pub fn format(&self) -> String {
        match self {
            Self::Kms(s) => s.format().to_string(),
            #[cfg(feature = "wayland")]
            Self::Wl(_) => "XRGB8888 via wl_shm".to_string(),
        }
    }
}

/// Run a foreground `/dev/fb_lcd` CardputerZero / Kali utility (`cz-*`, `camera_app`,
/// `M5CardputerZero-*`, or `M5 APPLaunch`) with clean DRM master handover, live `:8899`
/// RGB565 `/dev/fb_lcd` browser mirroring, and a 2.8s hold-`ESC` rescue shortcut.
#[allow(clippy::too_many_arguments)]
pub fn run_fb_app(
    label: &str,
    prog: &str,
    args: &[&str],
    work_dir: Option<&std::path::Path>,
    sink: &mut Option<PanelOut>,
    input: &mut Option<flipper_ui::evdev::EvdevSource>,
    uinput: &mut Option<flipper_ui::uinput::UinputInjector>,
    #[cfg(feature = "remote")] web: &mut Option<flipper_ui::remote::RemoteView>,
) -> Result<(), String> {
    use std::io::{Read, Seek, SeekFrom};
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    if !Path::new(prog).exists() {
        return Err(format!("{prog} is not installed"));
    }
    if let Some(&target) = args.last() {
        if target.starts_with('/') && !Path::new(target).exists() {
            return Err(format!("{target} is not installed"));
        }
    }

    eprintln!("fb-app         launching {label}: {prog} {args:?}");
    if let Some(s) = sink.as_mut() {
        if let Err(e) = s.detach() {
            eprintln!("fb-app         DRM detach warning: {e}");
        }
    }
    if let Some(inp) = input.as_mut() {
        inp.clear_queues();
    }
    if let Some(ui) = uinput.as_mut() {
        ui.release_all();
    }

    let preload_shim = "/usr/lib/cz-kali/libcz_fb_lcd.so";
    let has_preload = Path::new(preload_shim).exists();
    let mut cmd = Command::new(prog);
    if prog == "/usr/bin/sudo" {
        let split_at = args
            .iter()
            .position(|&a| a == "--")
            .map(|i| i + 1)
            .unwrap_or_else(|| args.iter().take_while(|a| a.starts_with('-')).count());
        cmd.args(&args[..split_at]);
        cmd.arg("/usr/bin/env");
        cmd.arg("LV_LINUX_FBDEV_DEVICE=/dev/fb_lcd");
        cmd.arg("APPLAUNCH_LINUX_FBDEV_DEVICE=/dev/fb_lcd");
        cmd.arg("CZ_FORCE_FB_LCD=1");
        if has_preload {
            cmd.arg(format!("LD_PRELOAD={preload_shim}"));
        }
        cmd.args(&args[split_at..]);
    } else {
        cmd.args(args);
        if has_preload {
            cmd.env("CZ_FORCE_FB_LCD", "1").env("LD_PRELOAD", preload_shim);
        }
    }
    cmd.env("LV_LINUX_FBDEV_DEVICE", "/dev/fb_lcd")
        .env("APPLAUNCH_LINUX_FBDEV_DEVICE", "/dev/fb_lcd")
        .stdin(Stdio::null())
        .process_group(0);
    let needs_applaunch_cwd = prog.starts_with("/usr/share/APPLaunch")
        || args.iter().any(|a| a.starts_with("/usr/share/APPLaunch"));
    if let Some(dir) = work_dir.filter(|p| p.is_dir()) {
        cmd.current_dir(dir);
    } else if needs_applaunch_cwd && Path::new("/usr/share/APPLaunch").is_dir() {
        cmd.current_dir("/usr/share/APPLaunch");
    } else if let Some(home) = Some(flipper_ui::xdg::user_home()).filter(|p| p.is_dir()) {
        cmd.current_dir(home);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            if let Some(s) = sink.as_mut() {
                let _ = s.attach();
            }
            return Err(format!("could not spawn {label}: {e}"));
        }
    };

    #[cfg(feature = "remote")]
    let mut fb_file: Option<std::fs::File> = None;
    #[cfg(feature = "remote")]
    let mut fb_bytes =
        vec![0u8; usize::from(flipper_ui::PANEL_W) * usize::from(flipper_ui::PANEL_H) * 2];

    #[cfg(feature = "remote")]
    let mut remote_esc_since: Option<std::time::Instant> = None;

    let is_term = prog.ends_with("cz-term")
        || prog.ends_with("cz-flipper-term")
        || prog.ends_with("cz-term80");
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {}
            Err(_) => break,
        }

        if !is_term {
            let phys_held = input
                .as_mut()
                .is_some_and(|inp| inp.poll_esc_held(Duration::from_millis(2800)));
            #[cfg(feature = "remote")]
            let rem_held =
                remote_esc_since.is_some_and(|t| t.elapsed() >= Duration::from_millis(2800));
            #[cfg(not(feature = "remote"))]
            let rem_held = false;
            if phys_held || rem_held {
                eprintln!("fb-app         ESC held, terminating {label}");
                flipper_ui::app::stop_group(child.id());
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        } else if let Some(inp) = input.as_mut() {
            inp.clear_queues();
        }

        #[cfg(feature = "remote")]
        if let Some(view) = web.as_mut() {
            use flipper_ui::{FrameSink, InputSource};
            while let Some(ev) = view.poll() {
                if ev.key == flipper_ui::FlipperKey::Back {
                    remote_esc_since = ev.down.then(std::time::Instant::now);
                }
                if let Some(ui) = uinput.as_mut() {
                    ui.send_flipper_key(ev.key, ev.down);
                }
            }
            while let Some(raw) = view.poll_raw() {
                if raw.evdev == flipper_ui::key::code::KEY_ESC {
                    remote_esc_since = raw.down.then(std::time::Instant::now);
                }
                if let Some(ui) = uinput.as_mut() {
                    ui.send_code(raw.evdev, raw.down);
                }
            }
            if view.viewers() > 0 || view.take_new_viewer() {
                if fb_file.is_none() {
                    fb_file = std::fs::File::open("/dev/fb_lcd").ok();
                }
                if let Some(f) = fb_file.as_mut() {
                    if f.seek(SeekFrom::Start(0)).is_ok() && f.read_exact(&mut fb_bytes).is_ok() {
                        let px = flipper_ui::pixel::from_bytes(&fb_bytes);
                        let all =
                            flipper_ui::Rect::new(0, 0, flipper_ui::PANEL_W, flipper_ui::PANEL_H);
                        let _ = view.commit(
                            flipper_ui::Frame::new(px, flipper_ui::PANEL_W, flipper_ui::PANEL_H),
                            all,
                        );
                    }
                }
            } else {
                fb_file = None;
            }
        }

        std::thread::sleep(Duration::from_millis(35));
    }

    #[cfg(feature = "remote")]
    drop(fb_file);
    flipper_ui::app::stop_group(child.id());
    if prog.ends_with("M5CardputerZero-APPLaunch") || prog.ends_with("M5CardputerZero-AppStore") {
        let ui_mode = flipper_ui::xdg::cz_bin_str("cz-ui-mode");
        let _ = Command::new("sudo").args(["-n", &ui_mode, "sanitize"]).status();
    }
    if let Some(ui) = uinput.as_mut() {
        ui.release_all();
    }

    std::thread::sleep(Duration::from_millis(40));
    if let Some(inp) = input.as_mut() {
        inp.clear_queues();
    }
    if let Some(s) = sink.as_mut() {
        if let Err(e) = s.attach() {
            eprintln!("fb-app         DRM attach warning: {e}");
        }
    }
    eprintln!("fb-app         {label} exited, flipctl reclaimed LCD");
    Ok(())
}
