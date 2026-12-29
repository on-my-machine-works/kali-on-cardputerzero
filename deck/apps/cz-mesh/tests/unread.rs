//! What `cz-mesh` leaves for czctl and `cz-mesh-pipe` while it listens, against a service of the
//! test. In a file of its own: it changes the environment.

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

use cz_cap::mesh::link::{self, HeardText, LinkStatus};
use cz_cap::mesh::proto::sample::{from_radio_text, text_in_packet};
use cz_kit::keys::DeckKey;
use cz_kit::shot;
use cz_mesh::state::View;
use slint::ComponentHandle;

const LONG: Duration = Duration::from_secs(5);
const OTHER: u32 = 0x1122_3344;

fn read_frame(conn: &mut TcpStream) -> Vec<u8> {
    let mut frame = vec![0u8; 4];
    conn.read_exact(&mut frame).unwrap();
    frame.resize(4 + usize::from(u16::from_be_bytes([frame[2], frame[3]])), 0);
    conn.read_exact(&mut frame[4..]).unwrap();
    frame
}

#[test]
fn a_text_is_unread_until_the_chat_is_seen() {
    let _g = shot::install();
    let dir = std::env::temp_dir().join(format!("cz-mesh-unread-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let (app_dir, shared) = (dir.join("app"), dir.join("shared"));
    fs::create_dir_all(&app_dir).unwrap();
    fs::create_dir_all(&shared).unwrap();
    let service = TcpListener::bind("127.0.0.1:0").unwrap();
    for (key, value) in [
        ("FLIPCTL_HOSTED", "1".into()),
        ("XDG_RUNTIME_DIR", app_dir.clone()),
        ("CZ_RUNTIME_DIR", shared.clone()),
        ("CZ_HUB_PATH", dir.join("hub.json")),
        ("CZ_CAPTURES_DIR", dir.join("captures")),
        ("CZ_LOOT_TMPFS_DIR", dir.join("tmpfs")),
        ("CZ_MOCK_VAULT", "off".into()),
        ("CZ_STEALTH", "off".into()),
        ("CZ_MOCK_PREFLIGHT", "ready".into()),
    ] {
        std::env::set_var(key, value);
    }
    std::env::set_var("CZ_MESH_ADDR", service.local_addr().unwrap().to_string());
    std::env::remove_var("CZ_FIXTURE_DIR");
    let pid = std::process::id();
    let (hidden, active) = (
        app_dir.join(format!("hidden-{pid}")),
        app_dir.join(format!("active-{pid}")),
    );

    // The pipe heard two texts while the app was not there.
    for id in [1, 2] {
        let text = HeardText {
            id,
            from: OTHER,
            body: format!("kept {id}"),
            epoch_s: 1_798_000_000,
            snr: None,
            hops: None,
        };
        link::keep_for_app(&shared, &text).unwrap();
        LinkStatus::update(&shared, |s| s.count(id)).unwrap();
    }
    let status = || LinkStatus::read(&shared);
    assert_eq!(status().unread, 2);

    let app = cz_mesh::App::new().unwrap();
    app.ui.show().unwrap();
    let w = app.ui.window();
    let (mut conn, _) = service.accept().unwrap();
    conn.set_read_timeout(Some(LONG)).unwrap();
    read_frame(&mut conn);
    let bodies = || app.inspect(|m| m.messages.iter().map(|t| t.body.clone()).collect::<Vec<_>>());
    let wait = |what: &dyn Fn() -> bool| assert!(shot::pump_until(what, LONG), "{:?}", status());
    let mut hear = |id: u32| {
        conn.write_all(&from_radio_text(OTHER, id, 1_798_000_000 + id, &format!("text {id}")))
            .unwrap();
        let body = format!("text {id}");
        wait(&|| bodies().unwrap().contains(&body));
    };

    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Chat);
    assert_eq!(bodies().unwrap().len(), 2, "the kept texts are in the chat");
    assert_eq!((status().unread, status().holder_pid), (0, pid));
    assert!(active.exists(), "czctl does not freeze it");
    hear(3);
    assert_eq!((status().unread, status().last_id), (0, 2), "read as it came, so not counted");

    shot::press(w, DeckKey::Right);
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Nodes);
    hear(4);
    assert_eq!((status().unread, status().last_id), (1, 4));
    shot::press(w, DeckKey::Left);
    assert_eq!(status().unread, 0, "back in the chat");

    fs::write(&hidden, "").unwrap();
    shot::pump_for(Duration::from_millis(100));
    hear(5);
    hear(6);
    hear(6);
    assert_eq!((status().unread, status().last_id), (2, 6), "a text counts once");
    assert!(active.exists());

    // An alert goes out on the same connection, also from the background.
    assert_eq!(link::send_through_app(&shared, 9, "alert", LONG), Some(Ok(())));
    assert_eq!(text_in_packet(&read_frame(&mut conn)), Some((9, "alert".into())));
    service.set_nonblocking(true).unwrap();
    assert!(service.accept().is_err(), "one connection for all");

    fs::remove_file(&hidden).unwrap();
    wait(&|| status().unread == 0);

    shot::press(w, DeckKey::Soft(3));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Advanced);
    std::env::set_var("CZ_MOCK_PREFLIGHT", "service-stopped");
    shot::press(w, DeckKey::Soft(2));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Preflight);
    assert!(!active.exists() && !shared.join(link::STATUS).exists());
    wait(&|| !shared.join(link::OUTBOX).exists());

    drop(app);
    let _ = fs::remove_dir_all(&dir);
}
