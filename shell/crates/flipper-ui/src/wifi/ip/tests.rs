use super::super::trial::Event;
use super::super::{detail_layout, parse_details};
use super::*;
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn draft(version: Version) -> Editor {
    let details =
        parse_details("Home", "ipv4.method:auto\nipv6.method:auto\nIP4.ADDRESS[1]:10.0.0.208/24");
    Editor::open(&details, version, true).unwrap()
}

#[test]
fn mask_must_be_contiguous_and_fit_the_family() {
    use Version::*;
    assert_eq!(prefix(V4, "255.255.254.0"), Some(23));
    assert_eq!(prefix(V4, "255.0.255.0"), None);
    assert_eq!(prefix(V4, "0.0.0.0"), None);
    assert_eq!(prefix(V4, "32"), Some(32));
    assert_eq!(prefix(V4, "33"), None);
    assert_eq!(prefix(V6, "128"), Some(128));
    assert_eq!(prefix(V6, "129"), None);
    assert_eq!(prefix(V6, "255.255.255.0"), None);
}

#[test]
fn auto_dns_does_not_pin_the_lease() {
    let mut e = draft(Version::V4);
    assert_eq!(e.fields[0], "");
    e.set(Input::Ip(Field::Dns2, Version::V4), "192.0.2.2".into());
    assert!(e.settings().is_err());
    e.set(Input::Ip(Field::Dns1, Version::V4), "192.0.2.1".into());
    assert_eq!(
        e.settings().unwrap(),
        ["ipv4.method", "auto", "ipv4.dns", "192.0.2.1,192.0.2.2", "ipv4.ignore-auto-dns", "yes"]
    );
    e.key(Key::Right);
    assert_eq!(e.method, Method::Manual);
    assert!(e.settings().is_err());
    e.key(Key::Right);
    assert_eq!(e.method, Method::Disabled);
    assert!(!e.settings().unwrap().iter().any(|a| a.contains("192.0.")));
    assert!(matches!(e.key(Key::Back), Action::Cancel));
    assert!(e.trial.pending.is_none());
}

#[test]
fn manual_fields_use_the_correct_family_and_fit_the_screen() {
    let mut e = draft(Version::V4);
    e.key(Key::Ok);
    let view = e.view();
    assert_eq!(view.rows.len(), 6);
    assert!(view.content_h <= detail_layout(view.content_h).inner_h);
    e.key(Key::Down);
    assert!(matches!(e.key(Key::Ok), Action::Type(Input::Ip(Field::Address, Version::V4), _)));
    e.set(Input::Ip(Field::Address, Version::V4), "192.0.2.9".into());
    e.set(Input::Ip(Field::Gateway, Version::V4), "2001:db8::1".into());
    assert!(e.settings().is_err());
    e.set(Input::Ip(Field::Gateway, Version::V4), "192.0.2.1".into());
    e.set(Input::Ip(Field::Prefix, Version::V4), "255.255.255.128".into());
    assert_eq!(
        e.settings().unwrap(),
        [
            "ipv4.method",
            "manual",
            "ipv4.addresses",
            "192.0.2.9/25",
            "ipv4.gateway",
            "192.0.2.1",
            "ipv4.dns",
            "",
            "ipv4.ignore-auto-dns",
            "no"
        ]
    );
}

#[test]
fn saved_ipv6_and_link_local() {
    let details = parse_details(
        "Home",
        r"ipv4.method:disabled
ipv6.method:manual
ipv6.addresses:2001\:db8\:\:11/56
ipv6.gateway:fe80\:\:1
IP6.ADDRESS[1]:fe80::10/64",
    );
    let mut e = Editor::open(&details, Version::V6, false).unwrap();
    assert_eq!(
        e.settings().unwrap(),
        ["ipv6.method", "manual", "ipv6.addresses", "2001:db8::11/56", "ipv6.gateway", "fe80::1"]
    );
    e.key(Key::Right);
    assert_eq!(e.method, Method::LinkLocal);
    assert_eq!(e.rows().len(), 1);
    assert!(!e.settings().unwrap().iter().any(|a| a.contains("2001:")));
    e.key(Key::Right);
    assert!(e.settings().is_err());
}

#[test]
fn complex_profiles_are_preserved() {
    for data in [
        "ipv4.method:manual\nipv4.addresses:192.0.2.1/24,192.0.2.2/24",
        "ipv4.method:auto\nipv4.dns:192.0.2.1,192.0.2.2,192.0.2.3",
        "ipv4.method:shared",
    ] {
        assert!(Editor::open(&parse_details("Home", data), Version::V4, true).is_err());
    }
}

#[test]
fn confirm_defaults_to_rollback_and_rejects_late_keep() {
    for (key, expired, keep) in [
        (Key::Ok, false, false),
        (Key::Escape, false, false),
        (Key::Run, false, true),
        (Key::Run, true, false),
    ] {
        let mut e = draft(Version::V4);
        let (tx, rx) = mpsc::channel();
        let (reply, answer) = mpsc::channel();
        e.trial.pending = Some(rx);
        let deadline = Instant::now() + Duration::from_secs(if expired { 0 } else { 30 });
        tx.send(Event::Confirm(deadline, reply)).unwrap();
        let mut dirty = false;
        assert!(e.trial.poll(&mut dirty).is_none());
        assert!(dirty && !e.trial.busy());
        e.key(key);
        assert_eq!(answer.try_recv().unwrap(), keep);
        assert!(e.trial.busy());
    }
}

#[test]
fn cancel_field_keeps_the_form_and_its_selection() {
    let mut e = draft(Version::V4);
    e.key(Key::Down);
    let Action::Type(input @ Input::Ip(field, _), value) = e.key(Key::Ok) else {
        panic!("expected DNS prompt")
    };
    let mut typing = crate::keyboard::TextInput::draft(input.label(), &value);
    typing.type_char('4');
    assert!(matches!(typing.key(Key::Back, false), Some(crate::keyboard::Exit::Cancel)));
    assert_eq!(e.selected(), 1);
    assert!(e.fields[field as usize].is_empty());
    assert_eq!(e.view().rows.len(), 3);
    e.key(Key::Up);
    e.key(Key::Up);
    assert_eq!(e.selected(), 2);
}

#[test]
fn confirm_arrows_choose_a_button_without_moving_the_form() {
    let mut e = draft(Version::V6);
    e.key(Key::Down);
    let (tx, rx) = mpsc::channel();
    let (reply, answer) = mpsc::channel();
    e.trial.pending = Some(rx);
    tx.send(Event::Confirm(Instant::now() + Duration::from_secs(30), reply)).unwrap();
    e.trial.poll(&mut false);
    assert_eq!(e.trial.confirmation(), Some((30, false)));
    e.key(Key::Right);
    assert_eq!(e.trial.confirmation(), Some((30, true)));
    assert_eq!(e.selected(), 1);
    e.key(Key::Ok);
    assert!(answer.try_recv().unwrap());
    assert_eq!(e.trial.confirmation(), None);
}

#[test]
fn input_examples_are_valid_and_do_not_fill_empty_fields() {
    for version in [Version::V4, Version::V6] {
        for field in [Field::Address, Field::Prefix, Field::Gateway, Field::Dns1, Field::Dns2] {
            let example = field.example(version);
            assert!(!example.is_empty());
            assert_eq!(field.warning(version, example), "");
            let input = crate::keyboard::TextInput::draft(field.label(version), "");
            assert!(input.text.is_empty());
            assert_eq!(
                field.warning(version, &input.text).is_empty(),
                !matches!(field, Field::Address | Field::Prefix)
            );
        }
    }
}
