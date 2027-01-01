#[cfg(feature = "gui")]
use std::cell::RefCell;
#[cfg(feature = "gui")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(feature = "gui")]
use std::thread;
#[cfg(feature = "gui")]
use std::time::Duration;

#[cfg(feature = "gui")]
use cz_cap::{
    app_hidden, check_preflight, check_preflight_until, emulate, loot,
    mfc_keyring::{LoadedKeyring, MfcKeyStore},
    passive_preflight, set_app_background_active, BackgroundWork, ExpectedHardware, StorageMode,
    Worker, EXIT_WAIT,
};
use cz_cap::{exit_code_for_msg, passive_enabled};
#[cfg(feature = "gui")]
use cz_hub::Hub;
#[cfg(feature = "gui")]
use cz_kit::keys::{self, KeyCtx};
use serde::Serialize;
#[cfg(feature = "gui")]
use slint::ComponentHandle;

pub mod an10833;
pub mod flipper_nfc;
pub mod mfc_diff;
#[cfg(feature = "gui")]
pub mod mfc_inspect;
#[cfg(feature = "gui")]
pub mod mfc_write_ui;
pub mod st25;
#[cfg(feature = "gui")]
pub mod state;

use an10833::{parse_ndef_from_pages, NfcProtocol, NfcTag};
#[cfg(feature = "gui")]
use flipper_nfc::{build_pt_f_memory, load_saved_tags, save_tag};
use st25::open_st25_session;
#[cfg(feature = "gui")]
use state::{Effect, Model, TITLE};

pub const APP: &str = "cz-nfc";

#[cfg(feature = "gui")]
pub use cz_kit::window::*;

#[derive(Serialize)]
pub struct NfcProbeReport {
    pub ok: bool,
    pub mock: bool,
    pub identity: Option<u8>,
    pub field_ok: bool,
    pub message: String,
}

#[derive(Serialize)]
pub struct NfcPollReport {
    pub ok: bool,
    pub mock: bool,
    pub tags: Vec<NfcTag>,
    pub message: String,
}

pub fn mock_enabled() -> bool {
    if std::env::var("CZ_MOCK_HW").is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    }) {
        return true;
    }
    if std::env::var("CZ_MOCK_CAP").is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "cc1101" | "cc1101-nfc" | "nfc" | "1"
        )
    }) {
        return true;
    }
    #[cfg(feature = "gui")]
    if cz_runner::fixture_mode() {
        return true;
    }
    false
}

pub fn mock_tags() -> Vec<NfcTag> {
    let mut pages = vec![
        [0x04, 0xA1, 0xB2, 0x55],
        [0xC3, 0xD4, 0xE5, 0xF6],
        [0x00, 0x00, 0x00, 0x00],
        [0xE1, 0x10, 0x3E, 0x00],
    ];
    let mut user = vec![0x03, 0x0D, 0xD1, 0x01, 0x09, b'U', 0x04];
    user.extend_from_slice(b"kali.org");
    user.push(0xFE);
    while !user.len().is_multiple_of(4) {
        user.push(0x00);
    }
    for &c in user.as_chunks::<4>().0 {
        pages.push(c);
    }
    let ndef = parse_ndef_from_pages(&pages);
    pages.resize(135, [0; 4]);

    let mut mfc_blocks = vec![cz_cap::st25::MfcBlock::known([0u8; 16]); 64];
    mfc_blocks[0] = cz_cap::st25::MfcBlock::known([
        0xDE, 0xAD, 0xBE, 0xEF, 0x22, 0x08, 0x04, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ]);
    mfc_blocks[4] = cz_cap::st25::MfcBlock::known(cz_cap::mfc_codec::encode_mfc_value_block(250, 4));
    for s in 0..16 {
        mfc_blocks[s * 4 + 3] = cz_cap::st25::MfcBlock::known([
            0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x07, 0x80, 0x69, 0xFF, 0xFF, 0xFF, 0xFF,
            0xFF, 0xFF,
        ]);
    }

    vec![
        NfcTag {
            protocol: NfcProtocol::NfcA,
            card_type: "NTAG215".into(),
            uid: vec![0x04, 0xA1, 0xB2, 0xC3, 0xD4, 0xE5, 0xF6],
            atqa: Some([0x44, 0x00]),
            sak: Some(0x00),
            pages,
            pages_total: 135,
            ndef,
            security: Some("Open".into()),
            ..Default::default()
        },
        NfcTag {
            protocol: NfcProtocol::NfcA,
            card_type: "MIFARE Classic 1K".into(),
            uid: vec![0xDE, 0xAD, 0xBE, 0xEF],
            atqa: Some([0x04, 0x00]),
            sak: Some(0x08),
            security: Some("16/16 sectors (open)".into()),
            mfc_blocks,
            sectors_read: 16,
            sectors_total: 16,
            ..Default::default()
        },
        NfcTag {
            protocol: NfcProtocol::NfcF,
            card_type: "FeliCa".into(),
            uid: vec![0x01, 0x2E, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF],
            idm: Some([0x01, 0x2E, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF]),
            pmm: Some([0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77]),
            ..Default::default()
        },
    ]
}

pub fn probe_hardware(mock: bool) -> NfcProbeReport {
    if mock {
        return NfcProbeReport {
            ok: true,
            mock: true,
            identity: Some(0x2A),
            field_ok: true,
            message: "ST25R3916 id=0x2a field_ok=true (mock)".into(),
        };
    }
    if passive_enabled() {
        return NfcProbeReport {
            ok: false,
            mock: false,
            identity: None,
            field_ok: false,
            message: "TX blocked: Passive is on".into(),
        };
    }
    match open_st25_session(APP) {
        Ok((mut session, mut st25)) => {
            let id = st25.identity;
            let field_ok = st25.field_on();
            st25.field_off();
            drop(st25);
            session.restore();
            NfcProbeReport {
                ok: true,
                mock: false,
                identity: Some(id),
                field_ok,
                message: format!("ST25R3916 id=0x{id:02x} field_ok={field_ok}"),
            }
        }
        Err(e) => NfcProbeReport {
            ok: false,
            mock: false,
            identity: None,
            field_ok: false,
            message: e,
        },
    }
}

pub fn poll_once(mock: bool) -> NfcPollReport {
    if mock {
        let tags = mock_tags();
        return NfcPollReport {
            ok: true,
            mock: true,
            message: format!("{} mock tag(s)", tags.len()),
            tags,
        };
    }
    if passive_enabled() {
        return NfcPollReport {
            ok: false,
            mock: false,
            tags: Vec::new(),
            message: "TX blocked: Passive is on".into(),
        };
    }
    match open_st25_session(APP) {
        Ok((mut session, mut st25)) => {
            let tags = st25.poll_all();
            let count = tags.len();
            drop(st25);
            session.restore();
            NfcPollReport {
                ok: true,
                mock: false,
                tags,
                message: format!("{count} tag(s) detected"),
            }
        }
        Err(e) => NfcPollReport {
            ok: false,
            mock: false,
            tags: Vec::new(),
            message: e,
        },
    }
}

pub fn cli(args: &[String]) -> Option<i32> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!(
            "Usage:\n  cz-deck --nfc [--mock]\n  cz-deck --nfc --probe [--json] [--mock]\n  cz-deck --nfc --poll-once [--json] [--mock]"
        );
        return Some(0);
    }
    let mock = args.iter().any(|a| a == "--mock") || mock_enabled();
    let as_json = args.iter().any(|a| a == "--json");
    if args.iter().any(|a| a == "--probe") {
        let rep = probe_hardware(mock);
        if as_json {
            println!("{}", serde_json::to_string_pretty(&rep).unwrap());
        } else {
            println!("{}", rep.message);
        }
        return Some(if rep.ok {
            0
        } else {
            exit_code_for_msg(&rep.message)
        });
    }
    if args.iter().any(|a| a == "--poll-once") {
        let rep = poll_once(mock);
        if as_json {
            println!("{}", serde_json::to_string_pretty(&rep).unwrap());
        } else {
            println!("{}", rep.message);
            for t in &rep.tags {
                let uid = t
                    .uid
                    .iter()
                    .map(|b| format!("{b:02X}"))
                    .collect::<Vec<_>>()
                    .join(":");
                println!("  {} {} {uid}", t.protocol.label(), t.card_type);
            }
        }
        return Some(if rep.ok {
            0
        } else {
            exit_code_for_msg(&rep.message)
        });
    }
    None
}

#[cfg(feature = "gui")]
mod gui {
    use super::*;

    static WORKER: Worker = Worker::new();

    struct Inner {
        ui: slint::Weak<AppWindow>,
        model: Model,
        hub: Hub,
        keystore: MfcKeyStore,
        toast_timer: slint::Timer,
        mock_timer: slint::Timer,
        bridge_timer: slint::Timer,
        shown_toast: String,
        tick: slint::Timer,
        /// Counts the workers, so that a late result of an earlier one is not taken for the new.
        work_no: u32,
        checking: bool,
    }

    thread_local! {
        static INNER: RefCell<Option<Inner>> = const { RefCell::new(None) };
    }

    fn with<R>(f: impl FnOnce(&mut Inner) -> R) -> Option<R> {
        INNER.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
    }

    fn saved_tags(dir: &loot::LootDir) -> Vec<NfcTag> {
        let shared = loot::outside_session(APP, dir);
        let dirs: Vec<_> = [Some(dir.path.as_path()), shared.as_deref()]
            .into_iter()
            .flatten()
            .collect();
        load_saved_tags(&dirs)
    }

    fn post(f: impl FnOnce(&mut Inner) + Send + 'static) {
        let _ = slint::invoke_from_event_loop(move || {
            with(|i| {
                f(i);
                i.render();
            });
        });
    }

    /// `post` for a result of worker `no`, unless another worker took its place.
    fn post_for(no: u32, f: impl FnOnce(&mut Inner) + Send + 'static) {
        post(move |i| {
            if i.work_no == no {
                f(i);
            }
        });
    }

    impl Inner {
        fn render(&mut self) {
            let Some(ui) = self.ui.upgrade() else {
                return;
            };
            let screen = self.model.render();
            ui.apply_screen(&screen);
            if !screen.toast.is_empty() && screen.toast != self.shown_toast {
                self.toast_timer.start(
                    slint::TimerMode::SingleShot,
                    Duration::from_secs(2),
                    || {
                        with(|i| {
                            i.model.toast.clear();
                            i.render();
                        });
                    },
                );
            }
            self.shown_toast = screen.toast;
        }

        fn check_passive(&mut self) {
            let on = cz_kit::system::passive_enabled();
            let mut changed = false;
            if on != self.model.passive {
                let eff = self.model.set_passive(on);
                self.run_effects(eff);
                changed = true;
            }
            let mode = loot::current_mode();
            if self.model.loot.as_ref().map(|l| l.mode) != Some(mode) {
                self.reload_vault();
                self.reload_keyring();
                changed = true;
            }
            if changed {
                self.render();
            }
        }

        /// Does not wait: the Cap is free when the worker has seen its flag.
        fn stop_worker(&mut self) {
            self.work_no = self.work_no.wrapping_add(1);
            self.checking = false;
            self.mock_timer.stop();
            self.bridge_timer.stop();
            WORKER.stop();
        }

        fn check_cap(&mut self) {
            self.model.toast = "Checking Cap..".into();
            if self.checking {
                return;
            }
            self.stop_worker();
            self.checking = true;
            let no = self.work_no;
            WORKER.start(move |stop| {
                let chk = check_preflight_until(ExpectedHardware::Cc1101Nfc, false, Some(stop));
                post_for(no, move |i| {
                    i.checking = false;
                    i.model.set_preflight(chk);
                });
            });
        }

        fn run_effects(&mut self, effects: Vec<Effect>) {
            for eff in effects {
                match eff {
                    Effect::Quit => {
                        self.stop_worker();
                        cz_kit::shutdown::quit();
                    }
                    Effect::RetryPreflight => {
                        let demo = mock_enabled();
                        if demo || std::env::var_os("CZ_MOCK_PREFLIGHT").is_some() {
                            let chk = check_preflight(ExpectedHardware::Cc1101Nfc, demo);
                            self.model.set_preflight(chk);
                        } else {
                            self.check_cap();
                        }
                    }
                    Effect::EnterDemo => {
                        self.model.demo = true;
                        let tags = mock_tags();
                        if self.model.vault_tags.is_empty() {
                            self.model.set_vault_tags(tags.clone());
                        }
                        self.model.selected_tag = tags.first().cloned();
                    }
                    Effect::StartPoll => self.start_poll(),
                    Effect::StopPoll
                    | Effect::StopEmulate
                    | Effect::StopBridge
                    | Effect::StopWrite => self.stop_worker(),
                    Effect::SaveTag(tag) => self.save_tag(&tag),
                    Effect::ReloadVault => self.reload_vault(),
                    Effect::ReloadKeyring => self.reload_keyring(),
                    Effect::AddUserKey(key) => self.add_user_key(key),
                    Effect::DeleteUserKey(idx) => self.delete_user_key(idx),
                    Effect::ClearUserKeys => self.clear_user_keys(),
                    Effect::OpenInput {
                        title,
                        prompt,
                        initial,
                    } => self.open_input(title, prompt, initial),
                    Effect::FocusInlineInput { prompt, initial } => {
                        if let Some(ui) = self.ui.upgrade() {
                            let c = ui.global::<DeckChrome>();
                            c.set_input_prompt(prompt.into());
                            c.set_input_text(initial.into());
                            c.set_input_active(true);
                        }
                    }
                    Effect::StartWrite(job) => self.start_write(job),
                    Effect::StartEmulate(tag) => self.start_emulate(tag),
                    Effect::StartBridge => self.start_bridge(),
                    Effect::PushHub(target) => match self.hub.push(target) {
                        Ok(_) => self.model.push_log("pushed to Hub"),
                        Err(e) => self.model.toast = cz_kit::fit(&format!("Hub: {e}"), 24),
                    },
                }
            }
        }

        /// Says why the Cap did not open. The full check powers and probes it, so it runs only
        /// after a failure.
        fn explain_failure(no: u32, stop: &AtomicBool, e: String) {
            let check = check_preflight_until(ExpectedHardware::Cc1101Nfc, false, Some(stop));
            post_for(no, move |i| {
                i.bridge_timer.stop();
                i.model.polling = false;
                i.model.reading = None;
                i.model.emulating = false;
                i.model.bridging = false;
                i.model.writing = false;
                i.model.bridge_state.rf_state = cz_cap::pn532::BridgeRfState::Stopped;
                i.model.bridge_state.client_connected = false;
                i.model.bridge_state.active_target = None;
                i.model.toast = "Cap unavailable".into();
                i.model.push_log(e);
                i.model.set_preflight(check);
            });
        }

        fn start_write(&mut self, job: crate::mfc_write_ui::MfcWriteJob) {
            use crate::mfc_write_ui::MfcWriteJob;
            use cz_cap::mfc_write::{
                format_mfc_ndef_on, write_mfc_data_block_on, MfcWriteError,
            };

            self.stop_worker();
            if let Err(msg) = job.validate() {
                self.model
                    .on_write_finished(Err(MfcWriteError::InvalidNdef(msg)));
                return;
            }
            let no = self.work_no;
            let user_keys = self.model.keyring.all_user_keys();
            let demo = self.model.demo;
            WORKER.start(move |stop| {
                let abort = || stop.load(Ordering::Relaxed);
                let mut last_post = std::time::Instant::now();
                let mut on_prog = |prog: cz_cap::mfc_write::MfcWriteProgress| {
                    let immediate = prog.done_blocks == 0
                        || (prog.total_blocks > 0 && prog.done_blocks >= prog.total_blocks)
                        || last_post.elapsed() >= Duration::from_millis(60);
                    if immediate {
                        last_post = std::time::Instant::now();
                        post_for(no, move |i| i.model.on_write_progress(prog));
                    }
                };

                if demo {
                    let mut mock = cz_cap::pn532::MockNfcBackend::classic_1k();
                    let res = match &job {
                        MfcWriteJob::FormatNdef {
                            expected_uid,
                            ndef_msg,
                            ..
                        } => format_mfc_ndef_on(
                            &mut mock,
                            expected_uid.as_deref(),
                            ndef_msg,
                            &user_keys,
                            &abort,
                            &mut on_prog,
                        ),
                        MfcWriteJob::WriteDataBlock {
                            expected_uid,
                            block,
                            data,
                            ..
                        } => write_mfc_data_block_on(
                            &mut mock,
                            expected_uid.as_deref(),
                            *block,
                            *data,
                            &user_keys,
                            &abort,
                            &mut on_prog,
                        ),
                    };
                    if !stop.load(Ordering::Relaxed) {
                        post_for(no, move |i| i.model.on_write_finished(res));
                    }
                    return;
                }

                let (mut session, mut st25) = match open_st25_session(APP) {
                    Ok(pair) => pair,
                    Err(e) => return Self::explain_failure(no, stop, e),
                };
                let mut final_res = Err(MfcWriteError::NoTagInField);
                for attempt in 0..30 {
                    if stop.load(Ordering::Relaxed) {
                        final_res = Err(MfcWriteError::Aborted);
                        break;
                    }
                    if passive_enabled() {
                        final_res = Err(MfcWriteError::PassiveBlocked);
                        break;
                    }
                    let res = match &job {
                        MfcWriteJob::FormatNdef {
                            expected_uid,
                            ndef_msg,
                            ..
                        } => format_mfc_ndef_on(
                            &mut st25,
                            expected_uid.as_deref(),
                            ndef_msg,
                            &user_keys,
                            &abort,
                            &mut on_prog,
                        ),
                        MfcWriteJob::WriteDataBlock {
                            expected_uid,
                            block,
                            data,
                            ..
                        } => write_mfc_data_block_on(
                            &mut st25,
                            expected_uid.as_deref(),
                            *block,
                            *data,
                            &user_keys,
                            &abort,
                            &mut on_prog,
                        ),
                    };
                    match res {
                        Err(MfcWriteError::NoTagInField) if attempt < 29 => {
                            for _ in 0..3 {
                                if stop.load(Ordering::Relaxed) || passive_enabled() {
                                    break;
                                }
                                thread::sleep(Duration::from_millis(40));
                            }
                        }
                        other => {
                            final_res = other;
                            break;
                        }
                    }
                }
                drop(st25);
                session.restore();
                if !stop.load(Ordering::Relaxed) {
                    post_for(no, move |i| i.model.on_write_finished(final_res));
                }
            });
        }

        fn start_poll(&mut self) {
            self.stop_worker();
            if self.model.demo {
                let tag = mock_tags()[0].clone();
                self.mock_timer.start(
                    slint::TimerMode::SingleShot,
                    Duration::from_millis(120),
                    move || {
                        let t = tag.clone();
                        with(move |i| {
                            i.model.record_tag(t);
                            i.render();
                        });
                    },
                );
                return;
            }
            let no = self.work_no;
            let user_keys = self.model.keyring.all_user_keys();
            WORKER.start(move |stop| {
                let (mut session, mut st25) = match open_st25_session(APP) {
                    Ok(pair) => pair,
                    Err(e) => return Self::explain_failure(no, stop, e),
                };
                // The UI also stops this worker in Passive, but the field must not wait for it.
                while !stop.load(Ordering::Relaxed) && !passive_enabled() {
                    let mut saw_progress = false;
                    let mut saw_lost = false;
                    let mut last_post = std::time::Instant::now();
                    let abort = || stop.load(Ordering::Relaxed);
                    let found =
                        st25.poll_first_with_keys(&user_keys, &abort, &mut |ev| match ev {
                        cz_cap::nfc_deep::ReadEvent::Progress(prog) => {
                            let immediate = !saw_progress
                                || (prog.total > 0 && prog.done >= prog.total)
                                || last_post.elapsed() >= Duration::from_millis(80);
                            saw_progress = true;
                            if immediate {
                                last_post = std::time::Instant::now();
                                post_for(no, move |i| {
                                    i.model.set_reading(Some(prog));
                                });
                            }
                        }
                        cz_cap::nfc_deep::ReadEvent::CardLost => {
                            saw_lost = true;
                        }
                    });
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    if let Some(first) = found {
                        post_for(no, move |i| {
                            i.model.record_tag(first);
                        });
                        break;
                    }
                    if saw_lost {
                        post_for(no, |i| i.model.note_card_lost());
                    } else if saw_progress {
                        post_for(no, |i| i.model.set_reading(None));
                    }
                    for _ in 0..5 {
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        thread::sleep(Duration::from_millis(40));
                    }
                }
                drop(st25);
                session.restore();
            });
        }

        fn start_emulate(&mut self, tag: NfcTag) {
            self.stop_worker();
            if self.model.demo {
                return;
            }
            let no = self.work_no;
            let card = match tag.protocol {
                NfcProtocol::NfcA => emulate::Card::new(&tag),
                _ => None,
            };
            if tag.protocol == NfcProtocol::NfcA && card.is_none() {
                self.model.emulating = false;
                self.model.toast = "Need 4/7B UID".into();
                return;
            }
            WORKER.start(move |stop| {
                let (mut session, mut st25) = match open_st25_session(APP) {
                    Ok(pair) => pair,
                    Err(e) => return Self::explain_failure(no, stop, e),
                };
                if let Some(card) = card {
                    card.run(
                        &mut st25,
                        || !stop.load(Ordering::Relaxed),
                        |stats| post_for(no, move |i| i.model.set_card_stats(stats)),
                    );
                    drop(st25);
                    session.restore();
                    return;
                }
                let initial = match tag.protocol {
                    NfcProtocol::NfcF => {
                        let Some(idm) = tag.idm else {
                            drop(st25);
                            session.restore();
                            post_for(no, |i| {
                                i.model.emulating = false;
                                i.model.toast = "Missing FeliCa ID".into();
                            });
                            return;
                        };
                        let pmm = tag.pmm.unwrap_or([0u8; 8]);
                        st25.listen_start_f(&build_pt_f_memory(&idm, &pmm))
                    }
                    _ => {
                        drop(st25);
                        session.restore();
                        post_for(no, |i| {
                            i.model.emulating = false;
                            i.model.toast = "NFC-A/F only".into();
                        });
                        return;
                    }
                };
                post_for(no, move |i| i.model.reader_field = initial);
                while !stop.load(Ordering::Relaxed) && !passive_enabled() {
                    let st = st25.poll_listen_status();
                    if st.field_changed || st.activated {
                        post_for(no, move |i| {
                            i.model.reader_field = st.field_present;
                            if st.activated {
                                i.model.activations += 1;
                            }
                        });
                    }
                    thread::sleep(Duration::from_millis(60));
                }
                st25.listen_stop();
                drop(st25);
                session.restore();
            });
        }

        fn start_bridge(&mut self) {
            self.stop_worker();
            let pty_path = cz_cap::pn532::default_pty_path();
            self.model.bridge_pty = pty_path.display().to_string();
            if self.model.demo {
                return;
            }
            let telem = cz_cap::pn532::BridgeTelemetry::new(&pty_path);
            let telem_ui = telem.clone();
            self.bridge_timer.start(
                slint::TimerMode::Repeated,
                Duration::from_millis(250),
                move || {
                    if app_hidden() {
                        return;
                    }
                    let next = telem_ui.state();
                    with(|i| {
                        if i.model.bridging && i.model.bridge_state != next {
                            i.model.set_bridge_state(next);
                            i.render();
                        }
                    });
                },
            );
            let no = self.work_no;
            WORKER.start(move |stop| {
                // The tools run in another app. This is the last value to go: czctl must not
                // freeze the app before the Cap is off and its lock is free.
                let _live = BackgroundWork::start();
                let (mut session, st25) = match open_st25_session(APP) {
                    Ok(pair) => pair,
                    Err(e) => return Self::explain_failure(no, stop, e),
                };
                let mut engine = cz_cap::pn532::Pn532Engine::new(st25);
                let mut pty = match cz_cap::pn532::Pn532Pty::bind(&pty_path) {
                    Ok(p) => p,
                    Err(e) => {
                        drop(engine);
                        session.restore();
                        post_for(no, move |i| {
                            i.bridge_timer.stop();
                            i.model.bridging = false;
                            i.model.bridge_state.rf_state = cz_cap::pn532::BridgeRfState::Stopped;
                            i.model.toast = "PTY bind failed".into();
                            i.model.push_log(format!("bridge pty: {e}"));
                        });
                        return;
                    }
                };
                let end = pty.serve_loop(&mut engine, &telem, stop, None, None);
                drop(pty);
                drop(engine);
                session.restore();
                drop(session);
                if let Err(e) = end {
                    Self::explain_failure(no, stop, format!("bridge: {e}"));
                }
            });
        }

        fn save_tag(&mut self, tag: &NfcTag) {
            match loot::resolve(APP) {
                Ok(dir) => {
                    self.model.loot = Some(dir.clone());
                    let stamp = cz_kit::system::stamp_now();
                    match save_tag(&dir.path, tag, &stamp) {
                        Ok(path) => {
                            self.model.toast = dir.mode.saved().into();
                            if dir.mode == StorageMode::TmpfsFallback {
                                self.model.push_log(
                                    "Vault locked: saved in temporary RAM (clears on power-off)",
                                );
                            }
                            self.model.push_log(format!("wrote {}", path.display()));
                            self.reload_vault();
                        }
                        Err(e) => {
                            self.model.toast = "Save failed".into();
                            self.model.push_log(format!("save err: {e}"));
                        }
                    }
                }
                Err(e) => {
                    self.model.toast = "Storage error".into();
                    self.model.push_log(format!("loot err: {e}"));
                }
            }
        }

        fn reload_vault(&mut self) {
            if let Ok(dir) = loot::resolve(APP) {
                let tags = saved_tags(&dir);
                self.model.loot = Some(dir);
                if tags.is_empty() && self.model.demo {
                    self.model.set_vault_tags(mock_tags());
                } else {
                    self.model.set_vault_tags(tags);
                }
            }
        }

        fn reload_keyring(&mut self) {
            let mode = loot::current_mode();
            match self.keystore.load(mode) {
                Ok(kr) => self.model.set_keyring(kr),
                Err(_) => {
                    self.model.set_keyring(LoadedKeyring {
                        mode: Some(mode),
                        ..Default::default()
                    });
                }
            }
        }

        fn persist_managed_keys(&mut self, next: Vec<[u8; 6]>, action_note: &'static str) {
            let mode = loot::current_mode();
            match self.keystore.save_managed(mode, &next) {
                Ok(_) => {
                    self.reload_keyring();
                    self.model.toast = if mode == StorageMode::TmpfsFallback {
                        "Key staged in RAM".into()
                    } else {
                        action_note.into()
                    };
                    self.model.push_log(action_note);
                }
                Err(_) => {
                    self.model.toast = "Keyring save error".into();
                    self.model.push_log("keyring write failed");
                }
            }
        }

        fn add_user_key(&mut self, key: [u8; 6]) {
            self.reload_keyring();
            let mut next = self.model.keyring.managed_keys.clone();
            if !next.contains(&key) {
                next.push(key);
            }
            self.persist_managed_keys(next, "Saved user M1 key");
        }

        fn delete_user_key(&mut self, idx: usize) {
            let mut next = self.model.keyring.managed_keys.clone();
            if idx < next.len() {
                next.remove(idx);
                self.persist_managed_keys(next, "Removed user M1 key");
            }
        }

        fn clear_user_keys(&mut self) {
            if !self.model.keyring.managed_keys.is_empty() {
                self.persist_managed_keys(Vec::new(), "Cleared user M1 keys");
            }
        }

        fn open_input(&mut self, title: String, prompt: String, initial: String) {
            if cz_kit::system::has_host_keyboard() {
                let prompt_fb = prompt.clone();
                let init_fb = initial.clone();
                let _ = thread::Builder::new().name("cz-nfc-kbd".into()).spawn(move || {
                    let res = cz_kit::system::request_host_keyboard(&title, &initial);
                    let _ = slint::invoke_from_event_loop(move || {
                        with(|i| {
                            match res {
                                Ok(Some(text)) => {
                                    let eff = i.model.on_input_accepted(text);
                                    i.run_effects(eff);
                                }
                                Ok(None) => {
                                    i.model.on_input_cancelled();
                                }
                                Err(_) => {
                                    if let Some(ui) = i.ui.upgrade() {
                                        let c = ui.global::<DeckChrome>();
                                        c.set_input_prompt(prompt_fb.into());
                                        c.set_input_text(init_fb.into());
                                        c.set_input_active(true);
                                    }
                                }
                            }
                            i.render();
                        });
                    });
                });
            } else if let Some(ui) = self.ui.upgrade() {
                let c = ui.global::<DeckChrome>();
                c.set_input_prompt(prompt.into());
                c.set_input_text(initial.into());
                c.set_input_active(true);
            }
        }
    }

    pub struct App {
        pub ui: AppWindow,
        _panel: slint::Timer,
    }

    impl App {
        pub fn new() -> Result<Self, slint::PlatformError> {
            let ui = AppWindow::new()?;
            let panel = cz_kit::attach_panel!(&ui, PanelStatus, FlipperTheme, wait: || {
                emulate::reader_is_here()
            });
            let chrome = ui.global::<DeckChrome>();
            chrome.set_app_title(TITLE.into());

            let demo = mock_enabled();
            let sync_preflight = demo || std::env::var_os("CZ_MOCK_PREFLIGHT").is_some();
            // Nothing powers the Cap until the first read or emulation.
            let preflight = if sync_preflight {
                check_preflight(ExpectedHardware::Cc1101Nfc, demo)
            } else {
                cz_cap::PreflightCheck::ok(ExpectedHardware::Cc1101Nfc)
            };
            let loot = loot::resolve(APP).ok();
            let keystore = MfcKeyStore::for_app(APP);
            let mut model = Model::new(demo, preflight, loot.clone());
            model.passive = cz_kit::system::passive_enabled();
            if let Ok(kr) = keystore.load(loot::current_mode()) {
                model.set_keyring(kr);
            }
            if let Some(dir) = &loot {
                let tags = saved_tags(dir);
                if tags.is_empty() && demo {
                    model.set_vault_tags(mock_tags());
                } else {
                    model.set_vault_tags(tags);
                }
            } else if demo {
                model.set_vault_tags(mock_tags());
            }

            INNER.with(|c| {
                *c.borrow_mut() = Some(Inner {
                    ui: ui.as_weak(),
                    model,
                    hub: Hub::open(),
                    keystore,
                    toast_timer: slint::Timer::default(),
                    mock_timer: slint::Timer::default(),
                    bridge_timer: slint::Timer::default(),
                    shown_toast: String::new(),
                    tick: slint::Timer::default(),
                    work_no: 0,
                    checking: false,
                });
            });

            cz_kit::attach_recent!(ui, DeckChrome, || {
                with(|i| i.model.pending_input_accepts_recent()).unwrap_or(false)
            });
            chrome.on_input_accepted(|text| {
                with(|i| {
                    if let Some(ui) = i.ui.upgrade() {
                        ui.global::<DeckChrome>().set_input_active(false);
                    }
                    let eff = i.model.on_input_accepted(text.to_string());
                    i.run_effects(eff);
                    i.render();
                });
            });
            chrome.on_input_cancelled(|| {
                with(|i| {
                    if let Some(ui) = i.ui.upgrade() {
                        ui.global::<DeckChrome>().set_input_active(false);
                    }
                    i.model.on_input_cancelled();
                    i.render();
                });
            });

            ui.global::<DeckChrome>()
                .on_deck_key(|text, ctrl, _shift, input_focused| {
                    let ctx = KeyCtx {
                        input_focused,
                        search_view: false,
                    };
                    let Some(key) = keys::map(&text, ctrl, ctx) else {
                        return false;
                    };
                    with(|i| {
                        i.check_passive();
                        let eff = i.model.on_key(key);
                        i.run_effects(eff);
                        i.render();
                        true
                    })
                    .unwrap_or(false)
                });

            with(|i| {
                if !sync_preflight {
                    thread::spawn(|| {
                        if let Some(blocked) = passive_preflight(ExpectedHardware::Cc1101Nfc) {
                            post(move |i| i.model.set_preflight(blocked));
                        }
                    });
                }
                i.tick
                    .start(slint::TimerMode::Repeated, Duration::from_secs(1), || {
                        with(Inner::check_passive);
                    });
                i.render();
            });
            Ok(Self { ui, _panel: panel })
        }

        pub fn inspect<R>(&self, f: impl FnOnce(&Model) -> R) -> Option<R> {
            with(|i| f(&i.model))
        }
    }

    impl Drop for App {
        fn drop(&mut self) {
            with(Inner::stop_worker);
            WORKER.finish(EXIT_WAIT);
            INNER.with(|c| {
                if let Ok(mut g) = c.try_borrow_mut() {
                    *g = None;
                }
            });
        }
    }

    pub fn run() -> Result<(), slint::PlatformError> {
        cz_kit::init_backend_env();
        cz_kit::shutdown::install();
        cz_kit::shutdown::on_exit(|| {
            WORKER.finish(EXIT_WAIT);
            cz_cap::emergency_teardown();
            set_app_background_active(false);
        });
        let app = App::new()?;
        app.ui.run()?;
        cz_kit::shutdown::cleanup();
        Ok(())
    }
}

#[cfg(feature = "gui")]
pub use gui::{run, App};
