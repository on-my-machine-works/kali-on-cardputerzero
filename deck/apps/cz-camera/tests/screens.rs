//! The whole app at 320x170 with the real engine, which draws its frames itself:
//! `src/cz-camera-engine.cpp` built with `CZ_CAMERA_FAKE`.
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use cz_camera::state::{Camera, Phase, View};
use cz_camera::{App, FlipperTheme};
use cz_kit::keys::DeckKey;
use cz_kit::shot;
use slint::platform::Key;
use slint::ComponentHandle;

const SRC: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../src");
const LABEL: &str = "4006381333931";
const W: usize = 3280;
const H: usize = 2464;

/// The bars of an EAN-13 number, dark is true.
fn ean13(digits: &str) -> Vec<bool> {
    const L: [u8; 10] = [0x0d, 0x19, 0x13, 0x3d, 0x23, 0x31, 0x2f, 0x3b, 0x37, 0x0b];
    const PARITY: [u8; 10] = [0x00, 0x0b, 0x0d, 0x0e, 0x13, 0x19, 0x1c, 0x15, 0x16, 0x1a];
    let d: Vec<usize> = digits.bytes().map(|b| usize::from(b - b'0')).collect();
    let mut bars = vec![true, false, true];
    let mut add = |code: u8| bars.extend((0..7).rev().map(|i| code >> i & 1 == 1));
    for i in 1..7 {
        let left = L[d[i]];
        let g = PARITY[d[0]] >> (6 - i) & 1 == 1;
        add(if g {
            (!left & 0x7f).reverse_bits() >> 1
        } else {
            left
        });
    }
    bars.extend([false, true, false, true, false]);
    for &n in &d[7..] {
        bars.extend((0..7).rev().map(|i| !L[n] >> i & 1 == 1));
    }
    bars.extend([true, false, true]);
    bars
}

/// A label on a grey cabinet, with a shape in one corner to tell which way is up.
fn scene(path: &Path) {
    let mut luma = vec![90u8; W * H];
    let mut fill = |x0: usize, y0: usize, w: usize, h: usize, v: u8| {
        for y in y0..y0 + h {
            luma[y * W + x0..y * W + x0 + w].fill(v);
        }
    };
    fill(200, 200, 500, 300, 220);
    fill(1240, 1000, 800, 460, 235);
    let bars = ean13(LABEL);
    for (i, _) in bars.iter().enumerate().filter(|(_, dark)| **dark) {
        fill(1640 - bars.len() * 3 + i * 6, 1080, 6, 300, 25);
    }
    std::fs::write(path, luma).unwrap();
}

fn engine(dir: &Path) -> Option<PathBuf> {
    let exe = dir.join("engine");
    let built = Command::new("c++")
        .args(["-std=c++20", "-O2", "-DCZ_CAMERA_FAKE"])
        .arg(format!("{SRC}/cz-camera-engine.cpp"))
        .args(["-ldl", "-pthread", "-o"])
        .arg(&exe)
        .status()
        .ok()?;
    assert!(built.success(), "the engine does not compile");
    Some(exe)
}

fn library(name: &std::ffi::CStr) -> bool {
    // SAFETY: loading a system library, which stays loaded.
    !unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_LAZY) }.is_null()
}

fn files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn check_arrows(f: &shot::Frame, up: (u32, u32), left: (u32, u32)) {
    let bg = f.at(0, 20);
    let ink = f.at(up.0 + 3, up.1);
    assert_ne!(ink, bg);
    for y in 0..7 {
        for x in 0u32..7 {
            let pixel = if x == 3 || y == x.abs_diff(3) {
                ink
            } else {
                bg
            };
            assert_eq!(f.at(up.0 + x, up.1 + y), pixel, "up");
            assert_eq!(f.at(up.0 + 10 + x, up.1 + 6 - y), pixel, "down");
            assert_eq!(f.at(left.0 + y, left.1 + x), pixel, "left");
            assert_eq!(f.at(left.0 + 16 - y, left.1 + x), pixel, "right");
        }
    }
}

#[test]
fn busy_viewfinder_keeps_the_same_three_fields_on_each_side() {
    use cz_camera::state::{Key, Model, Storage};
    use cz_camera::store::{Category, Link};
    let mut m = Model::new(Storage::Vault, || "20261221-101500".into());
    m.camera = Camera::Ready;
    m.full = false;
    m.tag.category = Category::Rack;
    m.tag.slug = "wwww-wwww-wwww".into();
    m.tag.target = Some(Link {
        kind: "ip".into(),
        value: "192.0.2.1".into(),
    });
    let mut out = Vec::new();
    for k in [Key::Soft(4), Key::Char('0'), Key::Up, Key::Left] {
        m.key(k, &mut out);
    }
    let s = m.screen();
    assert!(s.show_rails, "zoom changes keep the controls visible");
    assert_eq!(s.left[0].detail, "2 MP");
    assert_eq!(s.right[0].detail, "Saving 1");
    assert_eq!(s.right[1].hint, "Linked");
    assert!(cz_kit::row_px(&s.right[1].detail) <= 53);
    assert_eq!(s.left.map(|f| f.value), ["2X", "-0.5", ""]);
    assert_eq!(s.right.map(|f| f.value), ["Vault", "Rack", "Dim"]);
}

#[test]
fn photos_notes_and_memos_from_end_to_end() {
    let _g = shot::install();
    let dir = std::env::temp_dir().join(format!("cz-camera-app-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    if !library(c"libturbojpeg.so.0") || !library(c"libsndfile.so.1") {
        return eprintln!("[SKIP] no libturbojpeg or libsndfile");
    }
    let Some(engine) = engine(&dir) else {
        return eprintln!("[SKIP] no C++ compiler");
    };
    let reads_codes = library(c"libzbar.so.0");
    scene(&dir.join("scene"));
    let runtime = dir.join("runtime");
    std::fs::create_dir(&runtime).unwrap();
    // A microphone that says a steady tone, faster than time.
    let mic = dir.join("mic");
    std::fs::write(
        &mic,
        "#!/bin/sh\nwhile printf '\\000\\020\\000\\360\\000\\020\\000\\360'; do :; done\n",
    )
    .unwrap();
    std::fs::set_permissions(&mic, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("CZ_CAMERA_ENGINE", &engine);
    std::env::set_var("CZ_CAMERA_MIC", &mic);
    std::env::set_var("CZ_CAMERA_FAKE", dir.join("scene"));
    std::env::set_var("CZ_CAPTURES_DIR", dir.join("captures"));
    std::env::set_var("CZ_HUB_PATH", dir.join("cz-targets.json"));
    std::env::set_var("FLIPCTL_HOSTED", "1");
    std::env::set_var("XDG_RUNTIME_DIR", &runtime);
    std::env::set_var("CZ_THEME", "og-flipper");
    std::fs::create_dir(dir.join("captures")).unwrap();
    let photos = dir.join("captures/photos");
    let note = |name: &str| runtime.join(format!("{name}-{}", std::process::id()));

    let app = App::new().unwrap();
    app.ui.show().unwrap();
    App::start();
    let w = app.ui.window();
    let is = |what: &str, cond: &dyn Fn(&cz_camera::state::Model) -> bool| {
        assert!(
            shot::pump_until(
                || app.inspect(|m| cond(m)).unwrap(),
                Duration::from_secs(20)
            ),
            "never: {what}"
        );
    };
    let save = |name: &str| {
        let f = shot::capture();
        f.save_png(shot::shot_dir().join(format!("cz-camera_{name}.png")));
        f
    };
    let key = |k| shot::press(w, k);
    // The camera takes F4..F8 or the digits, not the F1..F5 of the other apps.
    let soft = |slot: u8| shot::type_text(w, &(4 + slot).to_string());
    let function = |k: Key| shot::type_text(w, &char::from(k).to_string());

    is("live", &|m| m.camera == Camera::Ready && m.focus_peak > 0.3);
    for theme in cz_kit::ThemeChoice::ALL {
        cz_kit::apply_theme!(app.ui, FlipperTheme, theme);
        let f = save(theme.slug());
        check_arrows(&f, (42, 19), (42, 67));
        for y in [60, 108] {
            let rule = f.at(6, y);
            assert_ne!(rule, f.at(0, y));
            for x in [6, 261] {
                assert!(!f.any_not(rule, x, x + 53, y, y + 1));
            }
        }
    }
    cz_kit::apply_theme!(app.ui, FlipperTheme);
    let f = save("live");
    let ground = f.at(68, 16);
    assert_eq!(ground, (90, 90, 90), "picture below the status bar");
    assert_eq!(
        f.at(66 + 20, 34),
        (220, 220, 220),
        "the corner mark is top left"
    );
    assert_eq!(f.at(68, 154), ground, "and ends at the soft keys");

    shot::type_text(w, "0");
    assert!(note("dim").exists());
    save("live_dim");
    shot::type_text(w, "0");
    assert!(!note("dim").exists());

    // A tag for the photos to come, typed on the panel's letters and digits.
    soft(2);
    shot::type_text(w, "48");
    function(Key::F5);
    assert!(app.inspect(|m| m.note.tag.is_empty()).unwrap());
    shot::type_text(w, "4f-idf5678");
    key(DeckKey::Right);
    let f = save("note_live");
    let ground = f.at(2, 160);
    let hint = |f: &shot::Frame| f.any_not(ground, 3, 20, 154, 168);
    assert!(hint(&f), "the soft keys need Fn here");
    function(Key::F8);
    is("live again", &|m| m.camera == Camera::Ready);
    for _ in 0..2 {
        soft(1);
        soft(4);
        is("saved", &|m| m.saving() == 0);
    }
    is("two photos", &|m| m.photos.len() == 2);
    assert!(!hint(&save("live_saved")), "and not here");
    let names = files(&photos);
    let jpegs: Vec<_> = names.iter().filter(|n| n.ends_with(".jpg")).collect();
    assert_eq!(jpegs.len(), 2, "{names:?}");
    assert!(
        jpegs.iter().all(|n| n.contains("_port_4f-idf5678")),
        "{names:?}"
    );
    for n in &names {
        assert_eq!(
            std::fs::metadata(photos.join(n))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600,
            "{n}"
        );
        assert!(!n.starts_with(".tmp"), "{n}");
    }
    let newest = std::fs::read(photos.join(jpegs[1])).unwrap();
    assert!(!newest.windows(4).any(|w| w == b"Exif"));

    // Review, the lazy barcode, and the target bus.
    soft(3);
    is("opened", &|m| {
        m.view == View::Review && m.review.size.is_some()
    });
    if reads_codes {
        is("decoded", &|m| m.barcode().is_some_and(|c| c.text == LABEL));
        is("toast gone", &|m| m.toast().is_empty());
        assert_eq!(app.inspect(|m| m.screen().strip).unwrap(), LABEL);
        soft(4);
        shot::pump();
        let hub = cz_hub::Hub::open().read();
        assert_eq!(
            (
                hub.recent_targets[0].value.as_str(),
                hub.recent_targets[0].source.as_str()
            ),
            (LABEL, "cz-camera")
        );
        is("in the sidecar", &|_| {
            files(&photos).iter().any(|n| {
                n.ends_with(".json")
                    && std::fs::read_to_string(photos.join(n))
                        .unwrap()
                        .contains(LABEL)
            })
        });
    } else {
        eprintln!("[SKIP] no libzbar: barcodes are not checked");
    }
    assert_eq!(save("review").at(66 + 20, 34).0 / 8, 220 / 8);
    soft(1);
    shot::pump_for(Duration::from_millis(400));
    is("clear pan view", &|m| m.toast().is_empty());
    let f = save("review_actual");
    check_arrows(&f, (28, 46), (6, 46));
    assert!(app.inspect(|m| m.screen().strip.is_empty()).unwrap());
    assert!(
        f.distinct_in(66, 254, 60, 90) > 2,
        "the bars at their own size"
    );

    // A memo: one dropped, one kept, up to the cap.
    let photo = app.inspect(|m| m.photo().unwrap().clone()).unwrap();
    soft(3);
    shot::type_text(w, "$%^&*");
    assert!(app
        .inspect(|m| m.view == View::Note && m.note.tag.slug == "4f-idf5678")
        .unwrap());
    if reads_codes {
        is("recent target", &|m| !m.note.targets.is_empty());
        function(Key::F7);
        assert!(app.inspect(|m| m.note.tag.target.is_some()).unwrap());
        function(Key::F7);
        assert!(app.inspect(|m| m.note.tag.target.is_none()).unwrap());
    }
    function(Key::F6);
    is(
        "recording",
        &|m| matches!(&m.memo.phase, Phase::Recording(t) if !t.pcm.is_empty()),
    );
    save("memo_recording");
    let before = files(&photos);
    soft(0);
    assert_eq!(files(&photos), before, "a dropped memo leaves nothing");
    function(Key::F6);
    is("full", &|m| matches!(m.memo.phase, Phase::Full(_)));
    save("memo_full");
    soft(4);
    is("memo saved", &|m| m.view == View::Note);
    assert!(photos.join(format!("{photo}.opus")).exists());
    function(Key::F6);
    is("memo found", &|m| {
        matches!(m.memo.phase, Phase::Idle)
            && m.memo.seconds.is_some_and(|s| (s - 20.0).abs() < 0.1)
    });
    save("memo_idle");
    soft(0);
    save("note_review");
    function(Key::F4);
    assert_eq!(app.inspect(|m| m.view), Some(View::Review));

    // Delete the photo with all that belongs to it.
    soft(2);
    save("review_sure");
    soft(1);
    is("deleted", &|m| m.photos.len() == 1);
    assert!(
        files(&photos)
            .iter()
            .all(|n| !n.starts_with(&format!("{photo}."))),
        "{:?}",
        files(&photos)
    );
    soft(0);
    is("live after review", &|m| m.camera == Camera::Ready);

    // Another app is in front: the engine lets go of the camera.
    std::fs::write(note("hidden"), "").unwrap();
    shot::pump_for(Duration::from_millis(300));
    std::fs::remove_file(note("hidden")).unwrap();
    is("back", &|m| m.camera == Camera::Ready);

    key(DeckKey::Esc);
    assert!(shot::quit_requested());
    drop(app);
    assert!(files(&photos).iter().all(|n| !n.starts_with(".tmp")));
    let _ = std::fs::remove_dir_all(&dir);
}
