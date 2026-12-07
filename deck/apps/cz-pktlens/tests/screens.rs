//! Headless 320x170 renders of every cz-pktlens lens over recorded tshark EK.
use std::time::Duration;

use cz_kit::keys::DeckKey;
use cz_kit::shot;
use cz_pktlens::state::Lens;
use slint::ComponentHandle;

#[test]
fn every_lens_renders_inside_chrome() {
    let _g = shot::install();
    let dir = std::env::temp_dir().join(format!("cz-pktlens-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_var("CZ_HUB_PATH", dir.join("cz-targets.json"));
    std::env::set_var("CZ_CAPTURES_DIR", dir.join("captures"));
    std::env::set_var("CZ_PKTLENS_DIR", dir.join("ring"));
    std::env::set_var("CZ_PKTLENS_IFACE", "eth0");
    std::env::set_var("CZ_REMOTE", "on");
    assert!(cz_runner::fixture_mode());

    let app = cz_pktlens::App::new().unwrap();
    app.ui.show().unwrap();
    let w = app.ui.window();
    let save = |name: &str| {
        let f = shot::capture();
        f.assert_chrome();
        f.save_png(shot::shot_dir().join(format!("cz-pktlens_{name}.png")));
    };
    save("idle");
    app.start();
    // A remote viewer is on: the default BPF keeps SSH/KVM out of the tables.
    assert_eq!(app.inspect(|m| m.bpf_label()).unwrap(), "No-SSH/KVM");
    assert!(shot::pump_until(|| app.inspect(|m| m.total_pkts() == 147 && !m.running).unwrap(), Duration::from_secs(10)));
    assert!(app.inspect(|m| m.error.clone()).unwrap().is_none());
    for (lens, name) in [(Lens::Talkers, "talkers"), (Lens::Names, "names"), (Lens::Hosts, "hosts"), (Lens::Anomalies, "arp")] {
        assert_eq!(app.inspect(|m| m.lens).unwrap(), lens);
        let s = app.inspect(|m| m.render()).unwrap();
        assert!(!s.table().unwrap().rows.is_empty(), "{name}: {}", s.text());
        save(name);
        shot::press(w, DeckKey::Soft(2));
    }

    // Enter on an ARP/DHCP event shares its IP on the hub.
    shot::press(w, DeckKey::Left);
    shot::press(w, DeckKey::Enter);
    let hub = cz_hub::Hub::open().read();
    assert_eq!(hub.recent_targets[0].source, "cz-pktlens", "{hub:?}");

    // Freeze copies the ring to ~/captures/pcap.
    std::fs::write(dir.join("ring/ring_00001_20261204012000.pcapng"), b"\x0a\x0d\x0d\x0a").unwrap();
    shot::press(w, DeckKey::Soft(4));
    assert_eq!(std::fs::read_dir(dir.join("captures/pcap")).unwrap().count(), 1);
    assert_eq!(app.inspect(|m| m.toast.clone()).unwrap(), "Froze 1 file(s)");

    shot::press(w, DeckKey::Esc);
    assert!(shot::quit_requested());
    assert!(cz_runner::running_pgids().is_empty());
    // Shutdown removes the ring directory.
    cz_runner::shutdown();
    assert!(!dir.join("ring").exists());
    let _ = std::fs::remove_dir_all(&dir);
}
