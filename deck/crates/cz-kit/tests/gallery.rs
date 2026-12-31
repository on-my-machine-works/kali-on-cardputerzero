//! Headless geometry + keyboard tests for the shared chrome.
use std::cell::RefCell;
use std::rc::Rc;

use cz_kit::keys::{self, DeckKey, KeyCtx};
use cz_kit::shot;
use cz_kit::{Chip, Kv, Row, Softkey, Tone};
use slint::ComponentHandle;

include!(concat!(env!("OUT_DIR"), "/gallery.rs"));

fn gallery() -> Gallery {
    let ui = Gallery::new().unwrap();
    let _panel = cz_kit::attach_panel!(&ui, PanelStatus, FlipperTheme);
    cz_kit::apply_theme!(ui, FlipperTheme, cz_kit::ThemeChoice::KaliDark);
    let chrome = ui.global::<DeckChrome>();
    chrome.set_app_title("Looking Glass".into());
    chrome.set_iface_label(cz_kit::model::iface_label("eth0", Some("10.0.1.42")).into());
    chrome.set_chips(cz_kit::slint_chips!(DeckChip, &[Chip::new("[PASSIVE]", Tone::Ok)]));
    chrome.set_softkeys(cz_kit::slint_softkeys!(
        DeckSoftkey,
        &[
            Softkey::new("Query"),
            Softkey::new("Rslvr"),
            Softkey::new("View").active(true),
            Softkey::probe("Pivot", true),
            Softkey::new("Save")
        ]
    ));
    ui.set_columns(cz_kit::slint_cols!(
        DeckCol,
        &[("Name", 6, 128, false), ("Type", 140, 36, false), ("Value", 182, 88, false), ("TTL", 274, 34, true)]
    ));
    let rows: Vec<Row> = vec![
        Row::new(["1. api.example.com", "A", "93.184.215.14", "300"]),
        Row::new(["2. api.example.com", "AAAA", "2606:2800:21f::", "300"]).sub("resolver 1.1.1.1  12ms"),
        Row::new(["3. mail.example.com", "MX 10", "198.51.100.24", "3600"]).badge("[+NEW]", Tone::Ok),
        Row::new(["4. _dmarc.example.com", "TXT", "v=DMARC1; p=reject", "3600"]).bars(0.4, 0.9),
    ];
    ui.set_rows(cz_kit::slint_rows!(DeckRow, &rows));
    ui.set_selected(0);
    ui.set_total(12);
    ui.set_top(0);
    ui.show().unwrap();
    ui
}

#[test]
fn chrome_geometry_and_keys() {
    let _g = shot::install();
    let ui = gallery();

    // ---- table page ----
    let f = shot::capture();
    f.assert_chrome();
    f.save_png(shot::shot_dir().join("cz-kit_table.png"));
    // The breadcrumb names the app on the left; the interface and chips sit at the right.
    let ground = f.at(160, 27);
    assert!(f.any_not(ground, 4, 100, 16, 28), "breadcrumb missing");
    assert!(f.any_not(ground, 220, 316, 16, 28), "iface label / chips missing");
    // Five soft tabs over keys 4..8.
    for (i, centre) in [48u32, 104, 160, 216, 272].into_iter().enumerate() {
        assert!(f.any_not(ground, centre - 20, centre + 20, 157, cz_kit::geometry::HEIGHT), "soft tab {i} missing");
    }

    // ---- detail page ----
    let items: Vec<Kv> = vec![
        Kv::new("Status", "301 → 200").tone(Tone::Ok),
        Kv::new("Server", "ECAcc (nyd/D184)"),
        Kv::new("TLS", "TLSv1.3 TLS_AES_256_GCM_SHA384"),
        Kv::new("Expires", "in 41 days").tone(Tone::Warn),
        Kv::new("SAN", "www.example.org, example.com, example.edu, example.net"),
    ];
    ui.set_items(cz_kit::slint_kvs!(DeckKv, &items));
    ui.set_page(1);
    let f = shot::capture();
    f.assert_chrome();
    f.save_png(shot::shot_dir().join("cz-kit_detail.png"));

    // ---- tabs/spark/banner page ----
    let spark: Vec<f32> = (0..cz_kit::geometry::WIDTH).map(|i| ((i as f32) / 17.0).sin().abs()).collect();
    // Glyphs that only ever arrive at runtime must still be embedded: draw
    // each one alone in the first detail value cell and expect ink.
    ui.set_page(1);
    for ch in ['Δ', '→', '…', '×', '\u{2014}', '\u{2013}', 'é', 'ü', '°', '`'] {
        ui.set_items(cz_kit::slint_kvs!(DeckKv, &[Kv::new("g", ch.to_string())]));
        let f = shot::capture();
        let bg = f.at(300, 100);
        assert!(f.any_not(bg, 84, 98, 42, 57), "glyph {ch:?} rendered blank (not embedded)");
    }

    ui.set_spark(cz_kit::model::floats(&spark));
    ui.set_tabs(cz_kit::model::strings(&["DNS", "MTR", "TLS"]));
    ui.set_page(2);
    let f = shot::capture();
    f.assert_chrome();
    f.save_png(shot::shot_dir().join("cz-kit_misc.png"));

    // ---- DeckBody driven by a Screen ----
    use cz_kit::screen::{Body, Screen, Table};
    let mut nav = cz_kit::ListNav::compact_table();
    nav.set_len(30);
    nav.select(12);
    let screen = Screen {
        title: "MTR kali.org".into(),
        chips: vec![Chip::new("[ACTIVE]", Tone::Warn)],
        softkeys: vec![
            Softkey::new("Query"),
            Softkey::new("Rslvr"),
            Softkey::new("View"),
            Softkey::none(),
            Softkey::new("Export"),
        ],
        busy: true,
        progress: "3/5".into(),
        body: Body::Table(
            Table::windowed(&[("#", 6, 18, true), ("Host", 30, 160, false), ("Avg", 196, 48, true)], &nav, |i| {
                Row::new([(i + 1).to_string(), format!("hop-{i}.example.org"), format!("{}.4ms", i * 3)]).bars(0.35, 0.75)
            })
            .bar(254, 48),
        ),
        ..Default::default()
    };
    cz_kit::apply_screen!(ui, &screen);
    ui.set_page(3);
    let v = ui.global::<DeckView>();
    assert_eq!((v.get_selected(), v.get_top(), v.get_total()), (4, 8, 30));
    assert_eq!(chrome_title(&ui), "MTR kali.org");
    let f = shot::capture();
    f.assert_chrome();
    f.save_png(shot::shot_dir().join("cz-kit_body.png"));

    // ---- every theme renders the chrome ----
    for t in cz_kit::ThemeChoice::ALL {
        cz_kit::apply_theme!(ui, FlipperTheme, t);
        ui.set_page(0);
        let f = shot::capture();
        f.assert_chrome();
        f.save_png(shot::shot_dir().join(format!("cz-kit_table_{}.png", t.slug())));
    }

    // ---- the inspect window over a view, in every theme ----
    use cz_kit::screen::InspectPopup;
    let data: Vec<u8> = (0..=255u8).collect();
    let mut known = [true; 32];
    known[17..23].fill(false);
    let text = "Alert path: /run/user/1000/cz-wardrive-alerts.jsonl, and a long line that wraps";
    let popup = InspectPopup::text("Raw bytes", text).and_bytes(&data, &known);
    // The spinner turns with the time.
    let screen = Screen { busy: false, ..screen };
    cz_kit::apply_screen!(ui, &screen);
    cz_kit::apply_theme!(ui, FlipperTheme, cz_kit::ThemeChoice::KaliDark);
    ui.set_page(3);
    let below = shot::capture();
    for t in cz_kit::ThemeChoice::ALL {
        cz_kit::apply_theme!(ui, FlipperTheme, t);
        cz_kit::apply_screen!(ui, &screen.clone().with_popup(&Some(popup.clone())));
        let f = shot::capture();
        f.assert_chrome();
        f.save_png(shot::shot_dir().join(format!("cz-kit_popup_{}.png", t.slug())));
        // The frame is a pixel away from the edges of the body, and its text stays inside.
        let ink = f.at(160, 31);
        assert_eq!((f.at(8, 90), f.at(311, 90), f.at(160, 152)), (ink, ink, ink), "{}", t.slug());
        assert_ne!(f.at(8, 31), ink, "the corner is cut");
        let ground = f.at(12, 140);
        assert!(!f.any_not(ground, 10, 16, 50, 146), "text left of its column");
        assert!(!f.any_not(ground, 298, 302, 50, 146), "text under the scrollbar");
        assert!(f.any_not(ground, 303, 306, 50, 146), "scrollbar missing");
    }
    cz_kit::apply_theme!(ui, FlipperTheme, cz_kit::ThemeChoice::KaliDark);
    cz_kit::apply_screen!(ui, &screen);
    assert!(shot::capture().pixels == below.pixels, "the view is back as it was");

    // ---- keyboard contract through the real FocusScope ----
    let got: Rc<RefCell<Vec<DeckKey>>> = Rc::default();
    let weak = ui.as_weak();
    let sink = got.clone();
    let chrome = ui.global::<DeckChrome>();
    chrome.on_deck_key(move |text, ctrl, _shift, input_focused| {
        let search_view = weak.unwrap().global::<DeckChrome>().get_search_view();
        let ctx = KeyCtx { input_focused, search_view };
        let Some(k) = keys::map(&text, ctrl, ctx) else { return false };
        sink.borrow_mut().push(k);
        if k == DeckKey::Search {
            let ui = weak.unwrap();
            ui.global::<DeckChrome>().set_input_active(true);
        }
        true
    });
    let w2 = ui.as_weak();
    chrome.on_input_cancelled(move || {
        let ui = w2.unwrap();
        ui.global::<DeckChrome>().set_input_active(false);
    });
    let edited: Rc<RefCell<Vec<String>>> = Rc::default();
    let ed = edited.clone();
    chrome.on_input_edited(move |t| ed.borrow_mut().push(t.to_string()));
    let accepted: Rc<RefCell<String>> = Rc::default();
    let acc = accepted.clone();
    chrome.on_input_accepted(move |t| *acc.borrow_mut() = t.to_string());

    for k in [DeckKey::Down, DeckKey::Up, DeckKey::Left, DeckKey::Right, DeckKey::Enter, DeckKey::Back] {
        shot::press(ui.window(), k);
    }
    // The panel as czctl forwards it: F/X/Z/C come as arrows (above), the
    // soft keys 4..8 as z x c v b. A desktop keyboard's letters and digits too.
    shot::type_text(ui.window(), "fshdzxcvb45678");
    // A soft key shows its press on the tab, then the flash clears; a key
    // whose slot is empty (only two labels are set here) draws nothing.
    assert!(shot::pump_until(|| chrome.get_pressed_slot() == -1, std::time::Duration::from_secs(2)));
    shot::type_text(ui.window(), "7");
    assert_eq!(chrome.get_pressed_slot(), -1);
    got.borrow_mut().pop();
    shot::type_text(ui.window(), "x");
    assert_eq!(chrome.get_pressed_slot(), 1, "the hosted soft key 5 (x) flashes its tab");
    assert!(shot::pump_until(|| chrome.get_pressed_slot() == -1, std::time::Duration::from_secs(2)));
    got.borrow_mut().pop();
    assert_eq!(
        got.borrow().as_slice(),
        &[
            DeckKey::Down,
            DeckKey::Up,
            DeckKey::Left,
            DeckKey::Right,
            DeckKey::Enter,
            DeckKey::Back,
            DeckKey::Up,
            DeckKey::Down,
            DeckKey::Left,
            DeckKey::Right,
            DeckKey::Soft(0),
            DeckKey::Soft(1),
            DeckKey::Soft(2),
            DeckKey::Soft(3),
            DeckKey::Soft(4),
            DeckKey::Soft(0),
            DeckKey::Soft(1),
            DeckKey::Soft(2),
            DeckKey::Soft(3),
            DeckKey::Soft(4),
        ]
    );
    got.borrow_mut().clear();

    // On a search view a typed digit starts the input bar, so no tab flashes.
    chrome.set_search_view(true);
    chrome.set_letters_are_text(true);
    shot::type_text(ui.window(), "4ax");
    assert_eq!(chrome.get_pressed_slot(), -1);
    assert_eq!(
        got.borrow().as_slice(),
        &[DeckKey::TypeChar('4'), DeckKey::TypeChar('a'), DeckKey::TypeChar('x')]
    );
    got.borrow_mut().clear();
    shot::press(ui.window(), DeckKey::Soft(0));
    assert_eq!(got.borrow().as_slice(), &[DeckKey::Soft(0)]);
    chrome.set_search_view(false);
    got.borrow_mut().clear();

    // Ctrl+K focuses the input bar; letters become text, arrows still navigate.
    shot::press_ctrl(ui.window(), 'k');
    assert_eq!(got.borrow().as_slice(), &[DeckKey::Search]);
    assert!(chrome.get_input_active());
    assert!(chrome.get_input_has_focus(), "input bar should own focus after Ctrl+K");
    shot::type_text(ui.window(), "fx45.lan");
    assert_eq!(chrome.get_input_text().as_str(), "fx45.lan");
    shot::press(ui.window(), DeckKey::Down);
    assert_eq!(got.borrow().last(), Some(&DeckKey::Down));
    let f = shot::capture();
    f.assert_chrome();
    f.save_png(shot::shot_dir().join("cz-kit_input.png"));
    shot::press(ui.window(), DeckKey::Enter);
    assert_eq!(accepted.borrow().as_str(), "fx45.lan");

    // While typing, the soft keys end or clear the entry, and none of them reaches the app.
    got.borrow_mut().clear();
    accepted.borrow_mut().clear();
    assert!(shot::pump_until(|| chrome.get_pressed_slot() == -1, std::time::Duration::from_secs(2)));
    for idle in [DeckKey::Soft(1), DeckKey::Soft(2)] {
        shot::press(ui.window(), idle);
        assert_eq!(chrome.get_pressed_slot(), -1);
    }
    shot::press(ui.window(), DeckKey::Soft(4));
    assert_eq!(accepted.borrow().as_str(), "fx45.lan");
    assert_eq!(chrome.get_pressed_slot(), 4);
    shot::press(ui.window(), DeckKey::Soft(3));
    assert_eq!((chrome.get_input_text().as_str(), edited.borrow().last().map(String::as_str)), ("", Some("")));
    shot::type_text(ui.window(), "gw");
    assert_eq!(chrome.get_input_text().as_str(), "gw");
    shot::press(ui.window(), DeckKey::Soft(0));
    assert!(!chrome.get_input_active() && !chrome.get_input_has_focus());
    assert!(got.borrow().is_empty(), "{:?}", got.borrow());
    assert!(shot::pump_until(|| chrome.get_pressed_slot() == -1, std::time::Duration::from_secs(2)));

    // An app that gets the soft keys as letters has none while typing, so none is drawn.
    shot::press_ctrl(ui.window(), 'k');
    let drawn = |f: &shot::Frame| [48u32, 104, 160, 216, 272].map(|c| f.any_not(f.at(2, 169), c - 20, c + 20, 157, cz_kit::geometry::HEIGHT));
    assert_eq!(drawn(&shot::capture()), [true, false, false, true, true]);
    chrome.set_letters_are_text(false);
    assert_eq!(drawn(&shot::capture()), [false; 5]);
    shot::press(ui.window(), DeckKey::Soft(0));
    assert!(chrome.get_input_active());
    chrome.set_letters_are_text(true);
    got.borrow_mut().clear();

    // First Esc only unfocuses the input bar.
    shot::press(ui.window(), DeckKey::Esc);
    assert!(!chrome.get_input_active());
    assert!(!chrome.get_input_has_focus());
    assert!(got.borrow().is_empty(), "first Esc must not reach the app");
    // Second Esc reaches the app (which would exit at root depth).
    shot::press(ui.window(), DeckKey::Esc);
    assert_eq!(got.borrow().as_slice(), &[DeckKey::Esc]);
}

fn chrome_title(ui: &Gallery) -> String {
    ui.global::<DeckChrome>().get_view_title().to_string()
}
