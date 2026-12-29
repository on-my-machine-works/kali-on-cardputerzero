//! What still uses power behind the idle screen, as short badges under the readouts. All of it
//! is read from files: this runs every few seconds.

use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use flipper_ui::leds::cz::ShareState;
use serde_json::Value;
use slint::{Model, ModelRc, SharedString, VecModel};

/// Reads the badges again and says whether that opened, closed or changed the strip.
pub fn refresh(screen: &flipper_ui::ui::Root) -> bool {
    let found = read();
    let shown = screen.get_idle_badges();
    if shown.iter().eq(found.iter().map(String::as_str)) {
        return false;
    }
    let found: Vec<SharedString> = found.iter().map(SharedString::from).collect();
    screen.set_idle_badges(ModelRc::new(VecModel::from(found)));
    true
}

fn read() -> Vec<String> {
    if super::render_demo::on() {
        return super::render_demo::idle_badges();
    }
    let dirs = Dirs { run: Path::new("/run"), proc: Path::new("/proc") };
    // SAFETY: `geteuid` has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let cap_owner = || flipper_ui::cap_lock::owner().map(|o| o.app);
    dirs.find(uid, cap_owner, flipper_ui::desktop::socket_live)
}

struct Dirs<'a> {
    run: &'a Path,
    proc: &'a Path,
}

impl Dirs<'_> {
    /// `cap_owner` is asked only with a bridge there: to ask is to take the lock for a
    /// moment, and an app that starts then would find the Cap in use.
    fn find(
        &self,
        uid: u32,
        cap_owner: impl FnOnce() -> Option<String>,
        desktop: impl FnOnce() -> bool,
    ) -> Vec<String> {
        let mut found = Vec::new();
        if self.unit_runs("meshtasticd") {
            found.push(match self.unread_texts(uid) {
                0 => "MESH".into(),
                n @ 1..=99 => format!("MESH: {n}"),
                _ => "MESH: 99+".into(),
            });
        }
        let mut add = |on: bool, name: &str| {
            if on {
                found.push(name.into());
            }
        };
        let sharing = fs::read_to_string(self.run.join("cz-share/state"));
        add(sharing.is_ok_and(|s| ShareState::parse(&s).active().is_some()), "SHARE");
        // The app, or `cz-cap nfc-bridge` in a terminal.
        let serves = |app: String| matches!(app.as_str(), "cz-nfc" | "cz-cap");
        add(exists(&self.run.join("cz-nfc/pn532")) && cap_owner().is_some_and(serves), "NFC");
        add(self.monitor_runs(), "MON");
        add(self.port_listens(1234), "SDR");
        let vnc = self.unit_runs("cz-desktop-vnc");
        add(vnc, "VNC");
        add(!vnc && desktop(), "DESK");
        found
    }

    /// systemd keeps this link for as long as the service runs.
    fn unit_runs(&self, name: &str) -> bool {
        exists(&self.run.join(format!("systemd/units/invocation:{name}.service")))
    }

    fn unread_texts(&self, uid: u32) -> u64 {
        let dir = self.run.join(format!("user/{uid}"));
        if !fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir() && m.uid() == uid) {
            return 0;
        }
        read_json(&dir.join("cz-mesh-status.json"))
            .and_then(|status| status["unread"].as_u64())
            .unwrap_or(0)
    }

    fn monitor_runs(&self) -> bool {
        let Ok(files) = fs::read_dir(self.run.join("cz-wardrive-mon")) else { return false };
        files.flatten().filter(|f| f.path().extension().is_some_and(|e| e == "json")).any(|f| {
            // The file outlives a capture that was killed, and its pid is given again.
            read_json(&f.path()).and_then(|state| state["hcx_pid"].as_u64()).is_some_and(|pid| {
                fs::read_to_string(self.proc.join(format!("{pid}/comm")))
                    .is_ok_and(|name| name.trim_end() == "hcxdumptool")
            })
        })
    }

    fn port_listens(&self, port: u16) -> bool {
        let port = format!(":{port:04X}");
        ["net/tcp", "net/tcp6"].iter().any(|table| {
            fs::read_to_string(self.proc.join(table)).is_ok_and(|table| {
                table.lines().skip(1).any(|line| {
                    let mut words = line.split_whitespace().skip(1);
                    let local = words.next();
                    // 0A is LISTEN, after the address of the other side.
                    local.is_some_and(|l| l.ends_with(&port)) && words.nth(1) == Some("0A")
                })
            })
        })
    }
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn read_json(path: &Path) -> Option<Value> {
    const LIMIT: u64 = 1024;
    let nofollow = libc::O_NOFOLLOW | libc::O_NONBLOCK;
    let file: File = OpenOptions::new().read(true).custom_flags(nofollow).open(path).ok()?;
    let mut raw = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut raw).ok()?;
    if raw.len() as u64 > LIMIT {
        return None;
    }
    serde_json::from_slice(&raw).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;

    struct Root(PathBuf);

    impl Root {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("cz-badges-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn put(&self, path: &str, text: &str) {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn unit(&self, name: &str) {
            let path = self.0.join(format!("run/systemd/units/invocation:{name}.service"));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            symlink("0123456789abcdef", path).unwrap();
        }

        fn remove(&self, path: &str) {
            fs::remove_file(self.0.join(path)).unwrap();
        }

        fn find_as(&self, uid: u32, cap_owner: Option<&str>, desktop: bool) -> String {
            let (run, proc) = (self.0.join("run"), self.0.join("proc"));
            Dirs { run: &run, proc: &proc }
                .find(uid, || cap_owner.map(String::from), || desktop)
                .join(" ")
        }

        fn find(&self) -> String {
            self.find_as(uid(), None, false)
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn uid() -> u32 {
        // SAFETY: `geteuid` has no preconditions.
        unsafe { libc::geteuid() }
    }

    #[test]
    fn mesh_shows_while_the_service_runs_with_the_unread_texts() {
        let r = Root::new("mesh");
        let status = format!("run/user/{}/cz-mesh-status.json", uid());
        r.put(&status, r#"{"unread":3,"last_id":9,"holder_pid":0,"updated_s":1}"#);
        assert_eq!(r.find(), "", "a stopped service has no badge, whatever the file says");
        r.unit("meshtasticd");
        assert_eq!(r.find(), "MESH: 3");
        for (text, badge) in [
            (r#"{"unread":0}"#, "MESH"),
            (r#"{"unread":99}"#, "MESH: 99"),
            (r#"{"unread":100}"#, "MESH: 99+"),
            (r#"{"unread":4294967295}"#, "MESH: 99+"),
            (r#"{"unread":-1}"#, "MESH"),
            ("[]", "MESH"),
            ("{", "MESH"),
        ] {
            r.put(&status, text);
            assert_eq!(r.find(), badge, "{text}");
        }
        r.put(&status, &format!("{}{:1024}", r#"{"unread":5}"#, ""));
        assert_eq!(r.find(), "MESH", "too long");
        r.put("elsewhere", r#"{"unread":5}"#);
        r.remove(&status);
        assert_eq!(r.find(), "MESH", "no file");
        symlink(r.0.join("elsewhere"), r.0.join(&status)).unwrap();
        assert_eq!(r.find(), "MESH", "a link");
        r.put(&format!("run/user/{}/cz-mesh-status.json", uid() + 1), r#"{"unread":5}"#);
        assert_eq!(r.find_as(uid() + 1, None, false), "MESH", "the directory of another user");
    }

    #[test]
    fn a_capture_counts_only_while_its_own_process_lives() {
        let r = Root::new("mon");
        assert_eq!(r.find(), "");
        r.put("run/cz-wardrive-mon/wlan1.json", r#"{"iface":"wlan1","hcx_pid":77}"#);
        assert_eq!(r.find(), "", "it ended");
        r.put("proc/77/comm", "bash\n");
        assert_eq!(r.find(), "", "its pid was given again");
        r.put("proc/77/comm", "hcxdumptool\n");
        assert_eq!(r.find(), "MON");
        r.put("run/cz-wardrive-mon/wlan1.json", r#"{"iface":"wlan1","hcx_pid":null}"#);
        assert_eq!(r.find(), "");
        r.put("run/cz-wardrive-mon/wlan2.json.tmp", r#"{"hcx_pid":77}"#);
        assert_eq!(r.find(), "");
    }

    #[test]
    fn the_radio_server_counts_only_while_it_listens() {
        let r = Root::new("sdr");
        let table = |local: &str, state: &str| {
            format!(
                "  sl  local_address rem_address   st tx_queue rx_queue\n   \
                 0: {local} 00000000:04D2 {state} 00000000:00000000 00:00000000 00000000\n"
            )
        };
        r.put("proc/net/tcp", &table("0100007F:04D2", "01"));
        assert_eq!(r.find(), "", "a connection that is open, but nobody listens");
        r.put("proc/net/tcp", &table("0100007F:14D2", "0A"));
        assert_eq!(r.find(), "", "another port");
        r.put("proc/net/tcp", &table("00000000:04D2", "0A"));
        assert_eq!(r.find(), "SDR");
        r.remove("proc/net/tcp");
        r.put("proc/net/tcp6", &table("00000000000000000000000000000000:04D2", "0A"));
        assert_eq!(r.find(), "SDR");
    }

    #[test]
    fn sharing_the_bridge_and_the_desktop_each_have_a_badge() {
        let r = Root::new("rest");
        for (state, badge) in [
            ("MODE=hotspot\n", "SHARE"),
            ("MODE=lan\n", "SHARE"),
            ("MODE=starting-hotspot\n", ""),
            ("MODE=off\nREASON=unplugged\n", ""),
        ] {
            r.put("run/cz-share/state", state);
            assert_eq!(r.find(), badge, "{state}");
        }

        assert_eq!(r.find_as(uid(), Some("cz-nfc"), false), "", "the app does something else");
        r.put("run/cz-nfc/keep", "");
        symlink("/dev/pts/9", r.0.join("run/cz-nfc/pn532")).unwrap();
        for (owner, badge) in [
            (Some("cz-nfc"), "NFC"),
            (Some("cz-cap"), "NFC"),
            // Left by a bridge that was killed.
            (Some("cz-subghz"), ""),
            (None, ""),
        ] {
            assert_eq!(r.find_as(uid(), owner, false), badge, "{owner:?}");
        }
        r.remove("run/cz-nfc/pn532");

        assert_eq!(r.find_as(uid(), None, true), "DESK");
        r.unit("cz-desktop-vnc");
        assert_eq!(r.find_as(uid(), None, true), "VNC");
    }

    #[cfg(feature = "slint")]
    #[test]
    fn the_strip_opens_with_the_first_badge_and_holds_all_of_them() {
        use flipper_ui::slint_render::{render_frame, FlipperSlintPlatform};
        use slint::ComponentHandle;

        let window = FlipperSlintPlatform::install();
        let screen = crate::menus::build();
        screen.show().unwrap();
        crate::apply_idle(&screen, &Default::default(), 0);
        let room = screen.get_links_h();
        let inked = |badges: &[&str]| {
            let badges: Vec<SharedString> = badges.iter().map(|b| (*b).into()).collect();
            screen.set_idle_badges(ModelRc::new(VecModel::from(badges)));
            window.request_redraw();
            let frame = render_frame(&window).unwrap();
            let width = usize::from(flipper_ui::PANEL_W);
            let top = flipper_ui::theme::metric::STATUS_BAR_H as usize + 36;
            // The columns with ink between the two rules.
            let ink: Vec<usize> = (0..width)
                .filter(|x| (top..top + 11).any(|y| frame[y * width + x] != frame[top * width]))
                .collect();
            (screen.get_links_h(), ink.first().copied(), ink.last().copied())
        };
        let all = ["MESH: 99+", "SHARE", "NFC", "MON", "SDR", "DESK"];
        let (one, left, right) = inked(&all[..1]);
        assert_eq!(room - one, 14.0);
        let (left, right) = (left.unwrap(), right.unwrap());
        assert!(left.abs_diff(319 - right) <= 1, "in the middle: {left} to {right}");
        let (_, left, right) = inked(&all);
        assert!(left.unwrap() >= 4 && right.unwrap() <= 315, "{left:?} to {right:?}");
        assert_eq!(inked(&[]).0, room);
    }
}
