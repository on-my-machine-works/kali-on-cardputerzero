//! DRM master detach/reclaim and `/dev/fb_lcd` browser mirroring for direct
//! framebuffer apps (`cz-term`, `camera_app`, `M5CardputerZero-*`, `APPLaunch`).

pub enum PanelOut {
    Kms(Box<flipper_ui::kms::KmsSink>),
    #[cfg(feature = "wayland")]
    Wl(Box<flipper_ui::wl_sink::WlSink>),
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
/// `M5CardputerZero-*`, or `M5 APPLaunch`) with `czctl`'s native `app_starting`
/// wash + animated spinner, clean DRM master handover, live `:8899` RGB565
/// `/dev/fb_lcd` browser mirroring, and a hold-`ESC` rescue shortcut.
#[allow(clippy::too_many_arguments)]
pub fn run_fb_app(
    label: &str,
    prog: &str,
    args: &[&str],
    work_dir: Option<&std::path::Path>,
    screen: &flipper_ui::ui::Root,
    window: &std::rc::Rc<slint::platform::software_renderer::MinimalSoftwareWindow>,
    frame: &mut Vec<flipper_ui::pixel::Gray8>,
    sink: &mut Option<PanelOut>,
    input: &mut Option<flipper_ui::evdev::EvdevSource>,
    uinput: &mut Option<flipper_ui::uinput::UinputInjector>,
    #[cfg(feature = "remote")] web: &mut Option<flipper_ui::remote::RemoteView>,
) -> Result<Ran, String> {
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::{Command, Stdio};

    // Sealed, nothing may read the keyboard or draw on the panel but the lock.
    if super::lock::sealed() {
        return Err(super::lock::SEALED_REFUSAL.into());
    }
    // A terminal hidden behind the switcher comes back as it was, rather than a
    // second one starting beside it.
    if let Some(child) = take_hidden(label) {
        eprintln!("fb-app         {label} back from the switcher");
        if let Some(s) = sink.as_mut() {
            if let Err(e) = s.detach() {
                eprintln!("fb-app         DRM detach warning: {e}");
            }
        }
        if let Some(inp) = input.as_mut() {
            inp.clear_queues();
            inp.take_alt_tab();
        }
        if let Some(ui) = uinput.as_mut() {
            ui.release_all();
        }
        // SAFETY: a signal to our own child. Only to cz-term itself: its shell is in
        // a session of its own, and SIGUSR2 would end it.
        unsafe { libc::kill(child.id() as i32, libc::SIGUSR2) };
        return watch(
            label,
            child,
            true,
            false,
            None,
            screen,
            window,
            frame,
            sink,
            input,
            uinput,
            #[cfg(feature = "remote")]
            web,
        );
    }

    if !Path::new(prog).exists() {
        return Err(format!("{prog} is not installed"));
    }
    if let Some(&target) = args.last() {
        if target.starts_with('/') && !Path::new(target).exists() {
            return Err(format!("{target} is not installed"));
        }
    }

    eprintln!("fb-app         launching {label}: {prog} {args:?}");

    // Paint the same translucent wash + spinner overlay used by Wayland launches
    // onto our KMS dumb buffer right before detaching, so the user gets immediate
    // visual feedback (<10ms) and `KmsSink::detach()` seeds that loading frame
    // seamlessly into `/dev/fb_lcd` and `fbdev`'s GEM DMA buffer.
    let mut loading_bytes: Option<Vec<u8>> = None;
    screen.set_app_spin(0);
    screen.set_app_starting(true);
    window.request_redraw();
    slint::platform::update_timers_and_animations();
    if flipper_ui::slint_render::render_into(window, frame).is_some() {
        let all = flipper_ui::Rect::new(0, 0, flipper_ui::PANEL_W, flipper_ui::PANEL_H);
        let composed = flipper_ui::Frame::new(frame, flipper_ui::PANEL_W, flipper_ui::PANEL_H);
        if let Some(s) = sink.as_mut() {
            let _ = s.commit(composed, all);
        }
        #[cfg(feature = "remote")]
        if let Some(view) = web.as_mut() {
            use flipper_ui::FrameSink;
            let _ = view.commit(composed, all);
        }
        loading_bytes = Some(flipper_ui::pixel::as_bytes(frame).to_vec());
    }

    let clear_loading_overlay =
        |screen: &flipper_ui::ui::Root,
         window: &std::rc::Rc<slint::platform::software_renderer::MinimalSoftwareWindow>| {
            screen.set_app_starting(false);
            screen.set_app_spin(0);
            window.request_redraw();
            slint::platform::update_timers_and_animations();
        };

    if let Some(s) = sink.as_mut() {
        if let Err(e) = s.detach() {
            eprintln!("fb-app         DRM detach warning: {e}");
        }
    }
    if let Some(inp) = input.as_mut() {
        inp.clear_queues();
        inp.take_alt_tab();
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

    let is_term = prog.ends_with("cz-term") || prog.ends_with("cz-flipper-term");
    let m5_ui =
        prog.ends_with("M5CardputerZero-APPLaunch") || prog.ends_with("M5CardputerZero-AppStore");
    if m5_ui {
        flipper_ui::leds::cz::save_current_backlight();
    }
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            clear_loading_overlay(screen, window);
            if let Some(s) = sink.as_mut() {
                let _ = s.attach();
            }
            return Err(format!("could not spawn {label}: {e}"));
        }
    };
    watch(
        label,
        child,
        is_term,
        m5_ui,
        loading_bytes,
        screen,
        window,
        frame,
        sink,
        input,
        uinput,
        #[cfg(feature = "remote")]
        web,
    )
}

/// How an app left the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ran {
    Exited,
    /// A terminal hidden behind the switcher with `Alt+Tab`: still running, and kept
    /// in the hidden list until it is picked again or killed.
    Hidden,
}

/// A terminal behind the switcher, with its last frame for its card.
struct Hidden {
    label: String,
    child: std::process::Child,
}

thread_local! {
    static HIDDEN: std::cell::RefCell<Vec<Hidden>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The terminal that was just hidden and its last frame: the switcher opens on it.
    static ASKED: std::cell::RefCell<Option<(String, Vec<u8>)>> = const { std::cell::RefCell::new(None) };
}

fn take_hidden(label: &str) -> Option<std::process::Child> {
    HIDDEN.with(|h| {
        let mut h = h.borrow_mut();
        let at = h.iter().position(|e| e.label == label)?;
        Some(h.remove(at).child)
    })
}

/// Whether `label` is a terminal behind the switcher.
pub fn is_hidden(label: &str) -> bool {
    HIDDEN.with(|h| h.borrow().iter().any(|e| e.label == label))
}

/// The terminal that was just hidden, for the switcher to open on: its name and
/// its last frame (RGB565, the panel's size).
pub fn take_switch_ask() -> Option<(String, Vec<u8>)> {
    ASKED.with(|a| a.borrow_mut().take())
}

/// Whether a terminal was just hidden and the switcher has yet to open on it, so the
/// loop does not sleep first.
pub fn switch_asked() -> bool {
    ASKED.with(|a| a.borrow().is_some())
}

/// Stops a hidden terminal and the programs in it. False when `label` is not one.
pub fn kill_hidden(label: &str) -> bool {
    let Some(mut child) = take_hidden(label) else { return false };
    flipper_ui::app::stop_group(child.id());
    let _ = child.kill();
    let _ = child.wait();
    eprintln!("fb-app         {label} killed from the switcher");
    true
}

/// The hidden terminals that have exited on their own since the last look.
pub fn reap_hidden() -> Vec<String> {
    HIDDEN.with(|h| {
        let mut gone = Vec::new();
        h.borrow_mut().retain_mut(|e| match e.child.try_wait() {
            Ok(None) => true,
            _ => {
                gone.push(e.label.clone());
                false
            }
        });
        gone
    })
}

/// Runs the panel for `child` until it exits, or until a terminal is hidden.
#[allow(clippy::too_many_arguments)]
fn watch(
    label: &str,
    mut child: std::process::Child,
    is_term: bool,
    m5_ui: bool,
    mut loading_bytes: Option<Vec<u8>>,
    screen: &flipper_ui::ui::Root,
    window: &std::rc::Rc<slint::platform::software_renderer::MinimalSoftwareWindow>,
    frame: &mut Vec<flipper_ui::pixel::Gray8>,
    sink: &mut Option<PanelOut>,
    input: &mut Option<flipper_ui::evdev::EvdevSource>,
    uinput: &mut Option<flipper_ui::uinput::UinputInjector>,
    #[cfg(feature = "remote")] web: &mut Option<flipper_ui::remote::RemoteView>,
) -> Result<Ran, String> {
    use super::backlight::{Backlight, Lcd};
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::os::fd::AsRawFd;
    use std::process::Command;
    use std::time::{Duration, Instant};

    let spin_started = Instant::now();
    let mut last_spin_step: i32 = 0;
    let clear_loading_overlay =
        |screen: &flipper_ui::ui::Root,
         window: &std::rc::Rc<slint::platform::software_renderer::MinimalSoftwareWindow>| {
            screen.set_app_starting(false);
            screen.set_app_spin(0);
            window.request_redraw();
            slint::platform::update_timers_and_animations();
        };

    let mut spin_probe_buf =
        vec![0u8; usize::from(flipper_ui::PANEL_W) * usize::from(flipper_ui::PANEL_H) * 2];

    #[cfg(feature = "remote")]
    let mut fb_file: Option<std::fs::File> = None;
    #[cfg(feature = "remote")]
    let mut fb_bytes =
        vec![0u8; usize::from(flipper_ui::PANEL_W) * usize::from(flipper_ui::PANEL_H) * 2];

    #[cfg(feature = "remote")]
    let mut remote_esc_since: Option<Instant> = None;
    let esc_limit = super::esc_hold::limit();
    // For a terminal. `cz-term` lights a dark panel itself, as it has to keep the key that
    // did it from the program, so a key only starts this again.
    let lit = || Backlight::new(Lcd, Instant::now());
    let mut light = lit();
    #[cfg(feature = "remote")]
    let mut remote_alt = false;
    // Alt+Tab in a terminal: hide it and open the switcher.
    let mut hide = false;

    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {}
            Err(_) => break,
        }

        // Turn the loading spinner on `/dev/fb_lcd` until the child either takes
        // the shared `flock` (`cz-term`) or paints its first non-spinner pixels.
        if loading_bytes.is_some() && spin_started.elapsed() < Duration::from_millis(2500) {
            let spin_ms = flipper_ui::theme::timing::SPIN_FRAME_MS.max(1) as u128;
            let n_frames = flipper_ui::theme::metric::SPIN_FRAMES.max(1) as u128;
            let step = ((spin_started.elapsed().as_millis() / spin_ms) % n_frames) as i32;
            if step != last_spin_step {
                if let Ok(mut f) =
                    std::fs::OpenOptions::new().read(true).write(true).open("/dev/fb_lcd")
                {
                    let locked =
                        unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 };
                    if !locked {
                        loading_bytes = None;
                    } else {
                        let untouched = f.read_exact(&mut spin_probe_buf).is_ok()
                            && Some(spin_probe_buf.as_slice()) == loading_bytes.as_deref();
                        if !untouched {
                            loading_bytes = None;
                        } else {
                            last_spin_step = step;
                            screen.set_app_spin(step);
                            window.request_redraw();
                            slint::platform::update_timers_and_animations();
                            if flipper_ui::slint_render::render_into(window, frame).is_some() {
                                let raw = flipper_ui::pixel::as_bytes(frame);
                                if f.seek(SeekFrom::Start(0)).is_ok() && f.write_all(raw).is_ok() {
                                    loading_bytes = Some(raw.to_vec());
                                }
                            }
                        }
                        unsafe {
                            let _ = libc::flock(f.as_raw_fd(), libc::LOCK_UN);
                        }
                    }
                } else {
                    loading_bytes = None;
                }
            }
        } else {
            loading_bytes = None;
        }

        if !is_term {
            let phys_held = input.as_mut().is_some_and(|inp| inp.poll_esc_held(esc_limit));
            #[cfg(feature = "remote")]
            let rem_held = remote_esc_since.is_some_and(|t| t.elapsed() >= esc_limit);
            #[cfg(not(feature = "remote"))]
            let rem_held = false;
            if phys_held || rem_held {
                eprintln!("fb-app         ESC held, terminating {label}");
                // SAFETY: a signal to the group our own child leads.
                unsafe { libc::kill(-(child.id() as i32), libc::SIGTERM) };
                let until = Instant::now() + Duration::from_millis(200);
                while matches!(child.try_wait(), Ok(None)) && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(10));
                }
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        } else if let Some(inp) = input.as_mut() {
            hide |= inp.take_alt_tab();
            if inp.take_key_activity() {
                super::lock::note_local_input(Instant::now());
                light = lit();
            }
            inp.clear_queues();
        }
        if is_term {
            if let Some(secs) = light.idle_due(Instant::now(), false, false) {
                light.sleep();
                eprintln!("display        LCD idle timeout ({secs}s) -> backlight off");
                #[cfg(feature = "remote")]
                if let Some(view) = web.as_ref() {
                    view.set_dark(true);
                }
            }
        }
        // A terminal left alone goes behind the switcher, as Alt+Tab puts it, for the
        // shell to lock. Other apps cannot be put away, so they lock when they end.
        if is_term && super::lock::auto_lock_due(Instant::now()) {
            eprintln!("fb-app         idle: {label} put away to lock");
            super::lock::ask();
            hide = true;
        }

        #[cfg(feature = "remote")]
        if let Some(view) = web.as_mut() {
            use flipper_ui::{FrameSink, InputSource};
            // Only a terminal spends a key on waking the panel.
            if view.dark() && !(is_term && flipper_ui::leds::cz::backlight_is_off()) {
                view.set_dark(false);
            }
            while let Some(ev) = view.poll() {
                if ev.key == flipper_ui::FlipperKey::Back {
                    remote_esc_since = ev.down.then(Instant::now);
                }
                light = lit();
                if let Some(ui) = uinput.as_mut() {
                    ui.send_flipper_key(ev.key, ev.down);
                }
            }
            while let Some(raw) = view.poll_raw() {
                if raw.evdev == flipper_ui::key::code::KEY_ESC {
                    remote_esc_since = raw.down.then(Instant::now);
                }
                light = lit();
                // KEY_LEFTALT and KEY_RIGHTALT.
                if matches!(raw.evdev, 56 | 100) {
                    remote_alt = raw.down;
                }
                if is_term && remote_alt && raw.down && raw.evdev == flipper_ui::key::code::KEY_TAB
                {
                    hide = true;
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

        if hide {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    #[cfg(feature = "remote")]
    drop(fb_file);
    clear_loading_overlay(screen, window);
    if hide {
        // SAFETY: a signal to our own child, cz-term itself and not its group.
        unsafe { libc::kill(child.id() as i32, libc::SIGUSR1) };
        // It looks at its signals at least every 40 ms. Its last frame is taken once
        // it has stopped drawing, and the panel is taken back after that.
        std::thread::sleep(Duration::from_millis(80));
        let mut last =
            vec![0u8; usize::from(flipper_ui::PANEL_W) * usize::from(flipper_ui::PANEL_H) * 2];
        let got =
            std::fs::File::open("/dev/fb_lcd").and_then(|mut f| f.read_exact(&mut last)).is_ok();
        if let Some(ui) = uinput.as_mut() {
            ui.release_all();
        }
        if let Some(inp) = input.as_mut() {
            inp.clear_queues();
        }
        if let Some(s) = sink.as_mut() {
            if let Err(e) = s.attach() {
                eprintln!("fb-app         DRM attach warning: {e}");
            }
        }
        HIDDEN.with(|h| h.borrow_mut().push(Hidden { label: label.to_string(), child }));
        ASKED.with(|a| {
            *a.borrow_mut() = Some((label.to_string(), if got { last } else { Vec::new() }))
        });
        eprintln!("fb-app         {label} hidden behind the switcher");
        return Ok(Ran::Hidden);
    }
    flipper_ui::app::stop_group(child.id());
    if m5_ui {
        // It takes most of a second, so the panel does not wait for it.
        std::thread::spawn(|| {
            flipper_ui::leds::cz::save_current_backlight();
            let ui_mode = flipper_ui::xdg::cz_bin_str("cz-ui-mode");
            let _ = Command::new("sudo").args(["-n", &ui_mode, "sanitize"]).status();
        });
    }
    if let Some(ui) = uinput.as_mut() {
        ui.release_all();
    }

    if let Some(inp) = input.as_mut() {
        inp.clear_queues();
    }
    if let Some(s) = sink.as_mut() {
        if let Err(e) = s.attach() {
            eprintln!("fb-app         DRM attach warning: {e}");
        }
    }
    eprintln!("fb-app         {label} exited, czctl reclaimed LCD");
    Ok(Ran::Exited)
}

/// The terminal a `Terminal=true` app runs in.
pub const TERMINAL: &str = "/usr/bin/cz-flipper-term";

/// The program and arguments for a framebuffer app: inside [`TERMINAL`] when its
/// `.desktop` file asks for a terminal and there is one, as itself otherwise.
pub fn command(fb: &flipper_ui::app::FbdevExec, terminal_exists: bool) -> (String, Vec<String>) {
    if fb.terminal && terminal_exists {
        let args = std::iter::once(fb.prog.clone()).chain(fb.args.iter().cloned()).collect();
        (TERMINAL.into(), args)
    } else if fb.prog == "/usr/bin/cz-term"
        && !std::path::Path::new("/usr/bin/cz-term").exists()
        && terminal_exists
    {
        (TERMINAL.into(), fb.args.clone())
    } else {
        (fb.prog.clone(), fb.args.clone())
    }
}

/// Whether the app reads the LoRa Cap's GPS, which is on the 14-pin Cap UART: the
/// port has to be switched on, and that takes a reboot.
pub fn needs_cap_uart(fb: &flipper_ui::app::FbdevExec) -> bool {
    const GPS: &str = "Cap-LoRa-1262-GPS";
    fb.prog.contains(GPS) || fb.args.iter().any(|a| a.contains(GPS))
}

/// Whether the app drives a Cap on the 14-pin header itself. M5's apps know nothing of
/// `cz-cap.lock`, so the shell looks at it for them.
pub fn uses_cap(fb: &flipper_ui::app::FbdevExec) -> bool {
    const CAPS: [&str; 2] = ["Cap-LoRa-1262", "Cap-CC1101-NFC"];
    std::iter::once(&fb.prog).chain(&fb.args).any(|part| CAPS.iter().any(|cap| part.contains(cap)))
}

/// What to say when an app cannot have the Cap because `owner` is using it.
pub fn cap_busy(owner: &flipper_ui::cap_lock::Owner) -> String {
    format!("{} is using the Cap. Close it and try again.", owner.name())
}

/// How long the notice from [`cap_busy`] stays.
pub const CAP_BUSY_FOR: std::time::Duration = std::time::Duration::from_secs(3);

/// Stop gpsd, so an M5 app is the only reader of `/dev/ttyS0`. Its socket stays enabled
/// and starts it again for the next app that asks. Best effort: without gpsd or without
/// sudo the app starts as before, and one that hangs is not waited for.
pub fn stop_gpsd() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let child = Command::new("sudo")
        .args(["-n", "/usr/bin/systemctl", "stop", "gpsd.service"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else { return };
    let until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < until {
        match child.try_wait() {
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Ok(Some(st)) if st.success() => return,
            _ => break,
        }
    }
    eprintln!("fb-app         gpsd was not stopped");
    // Reaped off this thread, so a slow stop leaves no zombie.
    std::thread::spawn(move || child.wait());
}

/// What the dialog says when the Cap UART is not up: switched on but waiting for the
/// reboot, or off.
pub fn cap_uart_lines(configured: bool) -> Vec<String> {
    let state =
        if configured { "14P Cap UART awaits reboot" } else { "14P Cap UART (/dev/ttyS0) is OFF" };
    vec![state.into(), "Enable 14P Cap UART & reboot?".into()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use flipper_ui::app::FbdevExec;

    fn fb(prog: &str, args: &[&str], terminal: bool) -> FbdevExec {
        FbdevExec {
            prog: prog.into(),
            args: args.iter().map(|a| a.to_string()).collect(),
            terminal,
            work_dir: None,
        }
    }

    #[test]
    fn a_terminal_app_runs_inside_the_terminal() {
        let app = fb("/usr/bin/htop", &["-d", "10"], true);
        assert_eq!(
            command(&app, true),
            (TERMINAL.into(), vec!["/usr/bin/htop".into(), "-d".into(), "10".into()])
        );
    }

    #[test]
    fn without_a_terminal_an_app_runs_as_itself() {
        let app = fb("/usr/bin/htop", &["-d"], true);
        assert_eq!(command(&app, false), ("/usr/bin/htop".into(), vec!["-d".into()]));
        let plain = fb("/usr/bin/camera_app", &[], false);
        assert_eq!(command(&plain, true), ("/usr/bin/camera_app".into(), vec![]));
    }

    #[test]
    fn the_gps_app_needs_the_cap_uart() {
        assert!(needs_cap_uart(&fb("/opt/m5/M5CardputerZero-Cap-LoRa-1262-GPS", &[], false)));
        assert!(needs_cap_uart(&fb("/usr/bin/sudo", &["/opt/m5/Cap-LoRa-1262-GPS"], false)));
        assert!(!needs_cap_uart(&fb("/usr/bin/camera_app", &["--gps"], false)));
    }

    #[test]
    fn m5_apps_that_drive_a_cap_are_known_by_their_program() {
        for prog in [
            "/usr/share/APPLaunch/bin/M5CardputerZero-Cap-LoRa-1262",
            "/usr/share/APPLaunch/bin/M5CardputerZero-Cap-LoRa-1262-GPS",
            "/usr/share/APPLaunch/bin/M5CardputerZero-Cap-CC1101-NFC",
        ] {
            assert!(uses_cap(&fb(prog, &[], false)), "{prog}");
            assert!(uses_cap(&fb("/usr/bin/sudo", &["-n", prog], false)), "sudo {prog}");
        }
        assert!(!uses_cap(&fb("/usr/bin/camera_app", &["--cap"], false)));
        let owner = flipper_ui::cap_lock::Owner { app: "cz-wardrive".into(), pid: Some(1) };
        assert_eq!(cap_busy(&owner), "cz-wardrive is using the Cap. Close it and try again.");
    }

    #[test]
    fn the_cap_uart_dialog_says_whether_a_reboot_is_all_that_is_left() {
        assert_eq!(cap_uart_lines(true)[0], "14P Cap UART awaits reboot");
        assert_eq!(cap_uart_lines(false)[0], "14P Cap UART (/dev/ttyS0) is OFF");
        assert_eq!(cap_uart_lines(false)[1], "Enable 14P Cap UART & reboot?");
    }
}
