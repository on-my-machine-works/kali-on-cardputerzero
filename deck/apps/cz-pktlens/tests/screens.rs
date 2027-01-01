//! Headless 320x170 renders of every cz-pktlens lens over recorded tshark EK.
use std::time::Duration;

use cz_kit::keys::DeckKey;
use cz_kit::shot;
use cz_pktlens::state::Lens;
use slint::{ComponentHandle, Model};

#[test]
fn every_lens_renders_inside_chrome() {
    let _g = shot::install();
    let dir = std::env::temp_dir().join(format!("cz-pktlens-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_var("CZ_HUB_PATH", dir.join("cz-targets.json"));
    std::env::set_var("CZ_CAPTURES_DIR", dir.join("captures"));
    std::env::set_var("CZ_PKTLENS_DIR", dir.join("ring"));
    std::env::set_var("CZ_PKTLENS_IFACE", "lan0");
    std::env::set_var("CZ_REMOTE", "on");
    assert!(cz_runner::fixture_mode());
    // The shared fixtures, plus this app's own tcpdump lines.
    let fixtures = dir.join("fixtures/pktlens");
    std::fs::create_dir_all(&fixtures).unwrap();
    for f in ["tshark_ek_fields_ext.jsonl", "dumpcap_ring.txt"] {
        std::fs::write(fixtures.join(f), cz_runner::fixture::read_fixture(&format!("pktlens/{f}")).unwrap()).unwrap();
    }
    std::fs::write(fixtures.join("tcpdump_raw.txt"), include_str!("data/tcpdump_raw.txt")).unwrap();
    std::env::set_var("CZ_FIXTURE_DIR", dir.join("fixtures"));

    let app = cz_pktlens::App::new().unwrap();
    assert!(!dir.join("ring").exists(), "no file work before the first frame");
    app.ui.show().unwrap();
    let w = app.ui.window();
    let save = |name: &str| {
        let f = shot::capture();
        f.assert_chrome();
        f.save_png(shot::shot_dir().join(format!("cz-pktlens_{name}.png")));
    };
    save("idle");
    app.start();
    assert_eq!(app.inspect(|m| m.lens).unwrap(), Lens::Raw);
    assert!(shot::pump_until(|| app.inspect(|m| !m.running).unwrap(), Duration::from_secs(10)));
    assert!(app.inspect(|m| m.render().text().contains("EAPOL start")).unwrap());
    assert!(!dir.join("ring").exists(), "the raw view keeps no ring buffer");
    save("raw");
    shot::press(w, DeckKey::Up);
    shot::press(w, DeckKey::Enter);
    assert_eq!(cz_hub::Hub::open().read().recent_targets[0].value, "2001:db8::1");
    shot::press(w, DeckKey::Soft(3));
    save("raw_recording");
    assert!(shot::pump_until(|| app.inspect(|m| !m.recording).unwrap(), Duration::from_secs(5)));
    assert!(dir.join("captures/pktlens").is_dir());
    save("raw_saved");

    shot::press(w, DeckKey::Right);
    // A remote viewer is on: the default BPF keeps SSH/KVM out of the tables.
    assert_eq!(app.inspect(|m| m.bpf_label().to_string()).unwrap(), "No-SSH/KVM");
    assert!(shot::pump_until(|| app.inspect(|m| m.total_pkts() == 147 && !m.running).unwrap(), Duration::from_secs(10)));
    assert!(app.inspect(|m| m.error.clone()).unwrap().is_none());
    for (lens, name) in [(Lens::Talkers, "talkers"), (Lens::Names, "names"), (Lens::Hosts, "hosts"), (Lens::Anomalies, "arp")] {
        assert_eq!(app.inspect(|m| m.lens).unwrap(), lens);
        let s = app.inspect(|m| m.render()).unwrap();
        assert!(!s.table().unwrap().rows.is_empty(), "{name}: {}", s.text());
        save(name);
        shot::press(w, DeckKey::Right);
    }

    // Enter on an ARP/DHCP event shares its IP on the hub.
    shot::press(w, DeckKey::Left);
    shot::press(w, DeckKey::Enter);
    let hub = cz_hub::Hub::open().read();
    assert_eq!(hub.recent_targets[0].source, "cz-pktlens", "{hub:?}");

    // Freeze copies the ring to ~/captures/pcap.
    std::fs::write(dir.join("ring/ring_00001_20261204012000.pcapng"), b"\x0a\x0d\x0d\x0a").unwrap();
    shot::press(w, DeckKey::Soft(3));
    assert_eq!(std::fs::read_dir(dir.join("captures/pcap")).unwrap().count(), 1);
    assert_eq!(app.inspect(|m| m.toast.clone()).unwrap(), "Froze 1 file(s)");

    // Fn+V arrives as Ctrl+Shift+V.
    let hub_file = dir.join("cz-targets.json");
    std::fs::write(&hub_file, b"{broken json").unwrap();
    let shift: slint::SharedString = char::from(slint::platform::Key::Shift).to_string().into();
    w.dispatch_event(slint::platform::WindowEvent::KeyPressed { text: shift.clone() });
    shot::press_ctrl(w, 'V');
    w.dispatch_event(slint::platform::WindowEvent::KeyReleased { text: shift.clone() });
    let chrome = app.ui.global::<cz_pktlens::DeckChrome>();
    assert!(chrome.get_input_active());
    assert_eq!(chrome.get_input_prompt(), "BPF>");
    assert_eq!(chrome.get_recent_filter(), "all");
    assert_eq!(chrome.get_recent_rows().row_count(), 0);
    shot::press(w, DeckKey::Esc);
    assert_eq!(chrome.get_recent_filter(), "");
    shot::press(w, DeckKey::Esc);
    assert!(!chrome.get_input_active());

    let _ = std::fs::remove_file(&hub_file);
    cz_hub::Hub::open().push(cz_hub::Target::new(cz_hub::Kind::Ip, "10.0.20.77", "cz-netmap", "printer")).unwrap();
    let t0 = std::time::Instant::now();
    w.dispatch_event(slint::platform::WindowEvent::KeyPressed { text: shift.clone() });
    shot::press_ctrl(w, 'V');
    w.dispatch_event(slint::platform::WindowEvent::KeyReleased { text: shift });
    assert!(t0.elapsed() < Duration::from_millis(50));
    assert!(chrome.get_input_active());
    assert_eq!(chrome.get_recent_filter(), "all");
    shot::capture().save_png(shot::shot_dir().join("cz-pktlens_recent.png"));
    shot::press(w, DeckKey::Enter);
    assert_eq!(chrome.get_recent_filter(), "");
    assert_eq!(chrome.get_input_text(), "10.0.20.77");
    shot::press(w, DeckKey::Enter);
    assert!(!chrome.get_input_active());
    assert_eq!(app.inspect(|m| m.bpf_label().to_string()).unwrap(), "host 10.0.20.77");
    assert!(shot::pump_until(|| app.inspect(|m| !m.running).unwrap(), Duration::from_secs(10)));

    shot::press(w, DeckKey::Esc);
    assert!(shot::quit_requested());
    assert!(cz_runner::running_pgids().is_empty());
    // Shutdown removes the ring directory.
    cz_runner::shutdown();
    assert!(!dir.join("ring").exists());
    let _ = std::fs::remove_dir_all(&dir);
}
