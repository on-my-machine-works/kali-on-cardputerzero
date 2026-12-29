use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use cz_cap::pn532::{
    encode_pn532_frame, BridgeTelemetry, MockNfcBackend, MockTargetChannel, Pn532Engine, Pn532Pty,
    VirtualMfcCard, PN532_ACK, PN532_ERROR_FRAME,
};
use cz_cap::st25::{
    air_pack_bits, air_unpack_bits, crc_a, isodep_exchange, odd_parity_bit, IsoDepState,
    Pn532Status, SelectedNfcA, SelectedNfcB, TargetEvent,
};

static POSTURE_TEST_LOCK: Mutex<()> = Mutex::new(());

struct PtyClient {
    file: File,
    buf: Vec<u8>,
}

impl PtyClient {
    fn connect(path: &Path) -> Self {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();
        // Put slave descriptor in non-blocking raw mode just like libnfc uart_open.
        unsafe {
            let fd = file.as_raw_fd();
            let fl = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
            let mut tio: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(fd, &mut tio) == 0 {
                libc::cfmakeraw(&mut tio);
                let _ = libc::tcsetattr(fd, libc::TCSANOW, &tio);
            }
        }
        let mut c = Self {
            file,
            buf: Vec::new(),
        };
        c.file.write_all(&[0x55, 0x55, 0x00, 0x00, 0x00]).unwrap();
        c
    }

    fn pump(&mut self, wait_ms: i32) {
        let mut p = libc::pollfd {
            fd: self.file.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut p, 1, wait_ms) };
        if rc > 0 && (p.revents & libc::POLLIN) != 0 {
            let mut tmp = [0u8; 512];
            while let Ok(n) = self.file.read(&mut tmp) {
                if n == 0 {
                    break;
                }
                self.buf.extend_from_slice(&tmp[..n]);
            }
        }
    }

    fn read_exact_within(&mut self, n: usize, timeout: Duration) -> Vec<u8> {
        let t0 = Instant::now();
        while self.buf.len() < n {
            assert!(
                t0.elapsed() < timeout,
                "timed out waiting for {n} bytes (have {}: {:02X?})",
                self.buf.len(),
                self.buf
            );
            self.pump(10);
        }
        self.buf.drain(..n).collect()
    }

    fn send_cmd(&mut self, cmd: u8, args: &[u8]) {
        let mut payload = Vec::with_capacity(2 + args.len());
        payload.push(0xD4);
        payload.push(cmd);
        payload.extend_from_slice(args);
        let frame = encode_pn532_frame(&payload);
        self.file.write_all(&frame).unwrap();
        let ack = self.read_exact_within(6, Duration::from_secs(2));
        assert_eq!(ack, PN532_ACK);
    }

    fn recv_reply(&mut self, timeout: Duration) -> Result<Vec<u8>, ()> {
        let hdr = self.read_exact_within(5, timeout);
        assert_eq!(&hdr[..3], &[0x00, 0x00, 0xFF]);
        let len = usize::from(hdr[3]);
        let lcs = hdr[4];
        assert_eq!(hdr[3].wrapping_add(lcs), 0);
        let tail = self.read_exact_within(len + 2, timeout);
        let data = &tail[..len];
        let dcs = tail[len];
        let sum = data.iter().fold(0u8, |a, &b| a.wrapping_add(b));
        assert_eq!(sum.wrapping_add(dcs), 0);
        assert_eq!(tail[len + 1], 0x00);
        if data == [0x7F] {
            let mut raw = hdr;
            raw.extend_from_slice(&tail);
            assert_eq!(raw, PN532_ERROR_FRAME);
            Err(())
        } else {
            Ok(data.to_vec())
        }
    }

    fn xfer(&mut self, cmd: u8, args: &[u8]) -> Result<Vec<u8>, ()> {
        self.send_cmd(cmd, args);
        self.recv_reply(Duration::from_secs(2))
    }

    fn send_abort_ack(&mut self) {
        self.file.write_all(&PN532_ACK).unwrap();
    }
}

fn temp_test_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cz-pn532-it-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn build_tg_init_args(mode: u8, atqa: [u8; 2], nfcid1t: [u8; 3], sak: u8, tk: &[u8]) -> Vec<u8> {
    let mut args = Vec::with_capacity(38 + tk.len());
    args.push(mode);
    args.extend_from_slice(&atqa);
    args.extend_from_slice(&nfcid1t);
    args.push(sak);
    args.extend_from_slice(&[0u8; 18]);
    args.extend_from_slice(&[0u8; 10]);
    args.push(0x00);
    args.push(tk.len() as u8);
    args.extend_from_slice(tk);
    args
}

#[test]
fn nfc_emulate_trace_refuses_what_it_cannot_play() {
    let dir = std::env::temp_dir().join(format!("cz-cap-trace-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("tag.nfc");
    let write = |kind: &str, uid: &str| {
        let text = format!("Filetype: Flipper NFC device\nVersion: 4\nDevice type: {kind}\n");
        std::fs::write(&file, format!("{text}UID: {uid}\n")).unwrap();
    };
    let file = file.to_str().unwrap();
    let run = |args: &[&str], posture: &str| {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_cz-cap"))
            .arg("nfc-emulate-trace")
            .args(args)
            .env("CZ_STEALTH", posture)
            .output()
            .unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    for args in [&[][..], &["--seconds", "0", file], &[file, "--seconds"], &[file, file]] {
        assert_eq!(run(args, "off").0, Some(2), "{args:?}");
    }
    assert!(run(&["/nonexistent.nfc"], "off").1.contains("/nonexistent.nfc"));
    write("ISO15693-3", "E0 04 01 02 03 04 05 06");
    let (code, text) = run(&[file], "off");
    assert!(code != Some(0) && text.contains("cannot emulate this tag"), "{text}");
    write("NTAG/Ultralight", "04 01 02 03 04 05 06");
    let (code, text) = run(&[file, "--seconds=1"], "passive");
    assert!(code != Some(0) && text.contains("Passive"), "{text}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn pty_serves_raw_short_frames_raw_parity_error_frames_and_poll_fixes() {
    let _guard = POSTURE_TEST_LOCK.lock().unwrap();
    let dir = temp_test_dir("raw");
    let link = dir.join("pn532");
    let mut pty = Pn532Pty::bind(&link).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let telem = BridgeTelemetry::new(&link);

    let handle = thread::spawn(move || {
        let backend = MockNfcBackend {
            random_uid: true,
            nfc_b: Some(SelectedNfcB {
                atqb: [0x50, 0xA1, 0xB2, 0xC3, 0xD4, 0, 0, 0, 0, 0x80, 0x81, 0x71],
                attrib_res: vec![0x01],
                isodep: IsoDepState {
                    cid: 1,
                    ..Default::default()
                },
            }),
            ..Default::default()
        };
        let mut eng = Pn532Engine::new(backend);
        pty.serve_loop(&mut eng, &telem, &stop_bg, None, None)
            .unwrap();
    });

    {
        let mut cli = PtyClient::connect(&link);
        assert_eq!(
            cli.xfer(0x02, &[]),
            Ok(vec![0xD5, 0x03, 0x32, 0x01, 0x06, 0x07])
        );
        // SetSerialBaudRate (0x10) stub for nfcpy
        assert_eq!(cli.xfer(0x10, &[0x04]), Ok(vec![0xD5, 0x11, 0x00]));

        // 8-byte Error Frame on no-status rejected commands vs status byte on status-bearing commands
        cli.xfer(0x12, &[0x14]).unwrap();
        let tag2_args = build_tg_init_args(0x01, [0x44, 0x00], [0x01, 0x02, 0x03], 0x00, &[]);
        assert_eq!(cli.xfer(0x8C, &tag2_args), Err(()));
        assert_eq!(cli.xfer(0x58, &[0x00]), Err(()));
        assert_eq!(cli.xfer(0x06, &[0x63]), Err(()));
        assert_eq!(
            cli.xfer(0x56, &[0x00, 0x01, 0x00]),
            Ok(vec![0xD5, 0x57, Pn532Status::InvalidCmd as u8])
        );

        // Random-UID single wakeup: first poll wakes tag; after InDeselect, second REQA poll gets 0 tags
        cli.xfer(0x32, &[0x05, 0x00, 0x01, 0x00]).unwrap();
        let list1 = cli.xfer(0x4A, &[0x01, 0x00]).unwrap();
        assert_eq!(list1[2], 0x01);
        cli.xfer(0x44, &[0x00]).unwrap();
        let list2 = cli.xfer(0x4A, &[0x01, 0x00]).unwrap();
        assert_eq!(list2, vec![0xD5, 0x4B, 0x00]);

        // Type-B CID=1 selection and presence check ([0xBA, 0x01])
        let list_b = cli.xfer(0x4A, &[0x01, 0x03, 0x00]).unwrap();
        assert_eq!(list_b[2], 0x01);
        assert_eq!(cli.xfer(0x42, &[0xBA, 0x01]).unwrap()[2], 0x00);

        // Re-select Type-A and exercise 7-bit magic unlock (0x40) + 4-bit ACK + 9-bit raw parity
        cli.xfer(0x32, &[0x01, 0x00]).unwrap();
        assert_eq!(cli.xfer(0x4A, &[0x01, 0x00]).unwrap()[2], 0x01);
        cli.xfer(
            0x08,
            &[0x63, 0x02, 0x00, 0x63, 0x03, 0x00, 0x63, 0x3D, 0x07],
        )
        .unwrap();
        assert_eq!(cli.xfer(0x42, &[0x40]), Ok(vec![0xD5, 0x43, 0x00, 0x0A]));
        assert_eq!(cli.xfer(0x06, &[0x63, 0x3C]), Ok(vec![0xD5, 0x07, 0x14]));

        let crc = crc_a(&[0x60]);
        let raw_cmd = [0x60, crc[0], crc[1]];
        let raw_par = raw_cmd.map(odd_parity_bit);
        let (air_tx, air_bits) = air_pack_bits(&raw_cmd, 24, &raw_par);
        cli.xfer(0x08, &[0x63, 0x0D, 0x10, 0x63, 0x3D, (air_bits % 8) as u8])
            .unwrap();
        let air_rx = cli.xfer(0x42, &air_tx).unwrap();
        assert_eq!(&air_rx[..3], &[0xD5, 0x43, 0x00]);
        let rx_last = cli.xfer(0x06, &[0x63, 0x3C]).unwrap()[2] & 0x07;
        let rx_bits = (air_rx[3..].len() - usize::from(rx_last != 0)) * 8 + usize::from(rx_last);
        let (plain, plain_bits, _) = air_unpack_bits(&air_rx[3..], rx_bits);
        assert_eq!(plain_bits, 80);
        assert_eq!(
            &plain[..8],
            &[0x00, 0x04, 0x04, 0x02, 0x01, 0x00, 0x11, 0x03]
        );
    }

    stop.store(true, Ordering::Release);
    handle.join().unwrap();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pty_serves_known_key_mifare_classic_over_real_pty() {
    let _guard = POSTURE_TEST_LOCK.lock().unwrap();
    let dir = temp_test_dir("mfc");
    let link = dir.join("pn532");
    let mut pty = Pn532Pty::bind(&link).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let telem = BridgeTelemetry::new(&link);

    let uid = [0xC2, 0xA8, 0x2D, 0xF4];
    let key0 = [0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5];
    let key1 = [0xD3, 0xF7, 0xD3, 0xF7, 0xD3, 0xF7];

    let handle = thread::spawn(move || {
        let mut vcard = VirtualMfcCard::new_1k(&uid);
        vcard.set_sector_keys(0, key0, [0xFF; 6]);
        vcard.set_sector_keys(1, key1, [0xFF; 6]);
        vcard.blocks[4] = VirtualMfcCard::format_value_block(500, 4);
        let backend = MockNfcBackend {
            nfc_a: Some(SelectedNfcA {
                atqa: [0x04, 0x00],
                sak: 0x08,
                uid: uid.to_vec(),
            }),
            mfc: Some(vcard),
            ..Default::default()
        };
        let mut eng = Pn532Engine::new(backend);
        pty.serve_loop(&mut eng, &telem, &stop_bg, None, None)
            .unwrap();
    });

    {
        let mut cli = PtyClient::connect(&link);
        assert_eq!(cli.xfer(0x4A, &[0x01, 0x00]).unwrap()[2], 0x01);

        // Wrong key returns 0x14, then re-select and authenticate Sector 0 with A0..A5
        let mut bad = vec![0x01, 0x60, 0x01];
        bad.extend_from_slice(&[0x00; 6]);
        bad.extend_from_slice(&uid);
        assert_eq!(
            cli.xfer(0x40, &bad),
            Ok(vec![0xD5, 0x41, Pn532Status::MfAuth as u8])
        );

        assert_eq!(cli.xfer(0x4A, &[0x01, 0x00]).unwrap()[2], 0x01);
        let mut auth0 = vec![0x01, 0x60, 0x01];
        auth0.extend_from_slice(&key0);
        auth0.extend_from_slice(&uid);
        assert_eq!(cli.xfer(0x40, &auth0), Ok(vec![0xD5, 0x41, 0x00]));

        let mut wr1 = vec![0x01, 0xA0, 0x01];
        wr1.extend_from_slice(b"PTY-CLASSIC-DATA");
        assert_eq!(cli.xfer(0x40, &wr1), Ok(vec![0xD5, 0x41, 0x00]));
        let rd1 = cli.xfer(0x40, &[0x01, 0x30, 0x01]).unwrap();
        assert_eq!(&rd1[3..], b"PTY-CLASSIC-DATA");

        // Nested re-auth into Sector 1 (D3 F7..) + value block increment (+50 -> 550)
        let mut auth1 = vec![0x01, 0x60, 0x04];
        auth1.extend_from_slice(&key1);
        auth1.extend_from_slice(&uid);
        assert_eq!(cli.xfer(0x40, &auth1), Ok(vec![0xD5, 0x41, 0x00]));

        let mut inc = vec![0x01, 0xC1, 0x04];
        inc.extend_from_slice(&50i32.to_le_bytes());
        assert_eq!(cli.xfer(0x40, &inc), Ok(vec![0xD5, 0x41, 0x00]));
        assert_eq!(
            cli.xfer(0x40, &[0x01, 0xB0, 0x04]),
            Ok(vec![0xD5, 0x41, 0x00])
        );
        let blk4: [u8; 16] = cli.xfer(0x40, &[0x01, 0x30, 0x04]).unwrap()[3..]
            .try_into()
            .unwrap();
        assert_eq!(VirtualMfcCard::decode_value_block(&blk4), Some((550, 4)));
    }

    stop.store(true, Ordering::Release);
    handle.join().unwrap();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pty_serves_picc_type4a_autonomous_wtx_ack_abort_and_passive_cutoff() {
    let _guard = POSTURE_TEST_LOCK.lock().unwrap();
    let dir = temp_test_dir("picc");
    let posture_file = dir.join("cz-stealth");
    fs::write(&posture_file, "STEALTH_MODE=off\nPASSIVE_MODE=off\n").unwrap();
    // SAFETY: serialized via `POSTURE_TEST_LOCK` within this integration test binary.
    unsafe {
        std::env::set_var("CZ_STEALTH_FILE", &posture_file);
    }

    let link = dir.join("pn532");
    let mut pty = Pn532Pty::bind(&link).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let telem = BridgeTelemetry::new(&link);
    let target_chan = MockTargetChannel::new(true);
    let reader_chan = target_chan.clone();

    let handle = thread::spawn(move || {
        let mut eng = Pn532Engine::new(MockNfcBackend {
            target: target_chan,
            ..Default::default()
        });
        pty.serve_loop(&mut eng, &telem, &stop_bg, None, None)
            .unwrap();
    });

    {
        let mut cli = PtyClient::connect(&link);
        cli.xfer(0x12, &[0x34]).unwrap();
        let tag4_args = build_tg_init_args(0x05, [0x04, 0x00], [0xAA, 0xBB, 0xCC], 0x20, &[0x80]);

        // Spawn virtual external ISO 14443-4A reader with FSD=32 bytes (FSDI=2) and CID=1,
        // forcing multi-block chaining in both directions while tracking autonomous S(WTX).
        let saw_wtx = Arc::new(AtomicBool::new(false));
        let saw_wtx_reader = Arc::clone(&saw_wtx);
        let chan_bg = reader_chan.clone();
        let reader_thread = thread::spawn(move || {
            let t0 = Instant::now();
            while !chan_bg.is_listening() && t0.elapsed() < Duration::from_secs(2) {
                thread::sleep(Duration::from_millis(2));
            }
            assert!(chan_bg.is_listening());

            chan_bg.push_event(TargetEvent::Activated);
            chan_bg.push_event(TargetEvent::RxFrame(vec![0xE0, 0x21]));
            let ats = chan_bg.wait_tx(Duration::from_secs(1)).unwrap();
            assert_eq!(ats, vec![0x06, 0x78, 0x80, 0x81, 0x02, 0x80]);

            // Optional 106 kbps PPS
            chan_bg.push_event(TargetEvent::RxFrame(vec![0xD1, 0x11, 0x00]));
            assert_eq!(chan_bg.wait_tx(Duration::from_secs(1)), Some(vec![0xD1]));

            let mut iso = IsoDepState {
                block_num: 0,
                fsc: 32,
                fwt_us: 77_300,
                cid: 1,
            };
            let cmd_apdu: Vec<u8> = (0u8..45).collect();
            let resp = isodep_exchange(&mut iso, &cmd_apdu, |frame, _timeout_us| {
                chan_bg.push_event(TargetEvent::RxFrame(frame.to_vec()));
                let rx = chan_bg
                    .wait_tx(Duration::from_secs(1))
                    .ok_or(Pn532Status::Timeout)?;
                if !rx.is_empty() && (rx[0] & 0xF7) == 0xF2 {
                    saw_wtx_reader.store(true, Ordering::Release);
                }
                Ok(rx)
            })
            .unwrap();

            // Send S(DESELECT) with CID=1
            chan_bg.push_event(TargetEvent::RxFrame(vec![0xCA, 0x01]));
            assert_eq!(
                chan_bg.wait_tx(Duration::from_secs(1)),
                Some(vec![0xCA, 0x01])
            );
            resp
        });

        let init_res = cli.xfer(0x8C, &tag4_args).unwrap();
        assert_eq!(init_res, vec![0xD5, 0x8D, 0x08, 0xE0, 0x21]);

        let got_apdu = cli.xfer(0x86, &[]).unwrap();
        let expected_cmd: Vec<u8> = (0u8..45).collect();
        assert_eq!(&got_apdu[..3], &[0xD5, 0x87, 0x00]);
        assert_eq!(&got_apdu[3..], expected_cmd.as_slice());

        // Sleep 85 ms in user-space before sending TgSetData (0x8E): serve_loop must emit S(WTX)!
        thread::sleep(Duration::from_millis(85));

        let reply_apdu: Vec<u8> = (100u8..152).collect();
        assert_eq!(cli.xfer(0x8E, &reply_apdu), Ok(vec![0xD5, 0x8F, 0x00]));
        assert_eq!(
            cli.xfer(0x86, &[]),
            Ok(vec![0xD5, 0x87, Pn532Status::TargetReleased as u8])
        );

        let reader_got = reader_thread.join().unwrap();
        assert_eq!(reader_got, reply_apdu);
        assert!(
            saw_wtx.load(Ordering::Acquire),
            "autonomous S(WTX) keep-alive must fire during >45 ms host response delay"
        );

        // Start a blocking TgInitAsTarget wait, then abort mid-wait with PN532_ACK (Ctrl+C flow).
        cli.send_cmd(0x8C, &tag4_args);
        let t0 = Instant::now();
        while !reader_chan.is_listening() && t0.elapsed() < Duration::from_secs(1) {
            thread::sleep(Duration::from_millis(2));
        }
        assert!(reader_chan.is_listening());
        cli.send_abort_ack();
        let t1 = Instant::now();
        while reader_chan.is_listening() && t1.elapsed() < Duration::from_secs(1) {
            thread::sleep(Duration::from_millis(2));
        }
        assert!(!reader_chan.is_listening());
        cli.pump(30);
        assert!(
            cli.buf.is_empty(),
            "PN532_ACK abort must not emit a stale 0xD5 frame: {:02X?}",
            cli.buf
        );
        // PTY remains synchronized for immediate subsequent command
        assert_eq!(
            cli.xfer(0x02, &[]),
            Ok(vec![0xD5, 0x03, 0x32, 0x01, 0x06, 0x07])
        );

        // Passive posture immediate cutoff: start listening, switch to Passive mid-wait, and
        // confirm target listening shuts down immediately and emits the 8-byte Error Frame.
        cli.send_cmd(0x8C, &tag4_args);
        let t2 = Instant::now();
        while !reader_chan.is_listening() && t2.elapsed() < Duration::from_secs(1) {
            thread::sleep(Duration::from_millis(2));
        }
        assert!(reader_chan.is_listening());
        fs::write(&posture_file, "STEALTH_MODE=on\nPASSIVE_MODE=on\n").unwrap();
        assert_eq!(cli.recv_reply(Duration::from_secs(1)), Err(()));
        assert!(!reader_chan.is_listening());
        // Subsequent TgInitAsTarget while Passive is active also rejects immediately.
        assert_eq!(cli.xfer(0x8C, &tag4_args), Err(()));
        assert!(!reader_chan.is_listening());
    }

    unsafe {
        std::env::remove_var("CZ_STEALTH_FILE");
    }
    stop.store(true, Ordering::Release);
    handle.join().unwrap();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn mock_cli_enforces_privilege_path_and_isolation_guards() {
    let _guard = POSTURE_TEST_LOCK.lock().unwrap();
    let dir = temp_test_dir("cli-guards");
    let cz_cap_bin = env!("CARGO_BIN_EXE_cz-cap");
    let pty = dir.join("valid.pty");

    // 1. Pn532Pty::bind never clobbers an existing regular file.
    let keep = dir.join("keep.txt");
    fs::write(&keep, "do-not-clobber").unwrap();
    let err = match Pn532Pty::bind(&keep) {
        Ok(_) => panic!("Pn532Pty::bind must refuse overwriting a regular file"),
        Err(e) => e,
    };
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read_to_string(&keep).unwrap(), "do-not-clobber");

    // 2. Unknown --mock=<profile> values (including --mock=none) exit with code 2.
    for bad in ["typo", "none", "0", "false"] {
        let out = Command::new(cz_cap_bin)
            .args([
                "nfc-exec",
                "--pty",
                pty.to_str().unwrap(),
                &format!("--mock={bad}"),
                "--",
                "/bin/true",
            ])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "profile {bad} must fail");
    }

    // 3. --mock without explicit --pty (or relying on CZ_NFC_PTY_PATH, or targeting /run/cz-nfc,
    //    or pointing at an existing regular file) is refused with code 2.
    let no_pty = Command::new(cz_cap_bin)
        .args(["nfc-exec", "--mock", "--", "/bin/true"])
        .env("CZ_NFC_PTY_PATH", &pty)
        .output()
        .unwrap();
    assert_eq!(no_pty.status.code(), Some(2));

    let bridge_no_pty = Command::new(cz_cap_bin)
        .args(["nfc-bridge", "--mock"])
        .output()
        .unwrap();
    assert_eq!(bridge_no_pty.status.code(), Some(2));

    let regular_target = Command::new(cz_cap_bin)
        .args([
            "nfc-exec",
            "--mock",
            "--pty",
            keep.to_str().unwrap(),
            "--",
            "/bin/true",
        ])
        .output()
        .unwrap();
    assert_eq!(regular_target.status.code(), Some(2));
    assert_eq!(fs::read_to_string(&keep).unwrap(), "do-not-clobber");

    if Path::new("/run/cz-nfc").exists() {
        let prod_target = Command::new(cz_cap_bin)
            .args([
                "nfc-exec",
                "--mock",
                "--pty",
                "/run/cz-nfc/pn532",
                "--",
                "/bin/true",
            ])
            .output()
            .unwrap();
        assert_eq!(prod_target.status.code(), Some(2));
    }

    // 4. Leftover CZ_MOCK_HW / CZ_MOCK_CAP environment variables must NOT silently activate
    //    mock mode in production nfc-exec / cz-nfc-cli calls.
    let posture_file = dir.join("cz-stealth");
    fs::write(&posture_file, "STEALTH_MODE=on\nPASSIVE_MODE=on\n").unwrap();
    let env_leak = Command::new(cz_cap_bin)
        .args([
            "nfc-exec",
            "--pty",
            pty.to_str().unwrap(),
            "--",
            "/bin/true",
        ])
        .env("CZ_MOCK_HW", "1")
        .env("CZ_MOCK_CAP", "cc1101-nfc")
        .env("CZ_STEALTH_FILE", &posture_file)
        .output()
        .unwrap();
    assert_eq!(env_leak.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&env_leak.stderr).contains("Passive is on"),
        "expected production Passive block, got: {}",
        String::from_utf8_lossy(&env_leak.stderr)
    );

    // 5. Explicit unprivileged --mock with a valid user-owned temp --pty succeeds cleanly.
    if unsafe { libc::geteuid() } != 0 && unsafe { libc::getuid() } != 0 {
        let ok = Command::new(cz_cap_bin)
            .args([
                "nfc-exec",
                "--mock=ntag",
                "--pty",
                pty.to_str().unwrap(),
                "--",
                "/bin/true",
            ])
            .output()
            .unwrap();
        assert!(
            ok.status.success(),
            "valid mock run failed: {}",
            String::from_utf8_lossy(&ok.stderr)
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pty_interoperates_with_installed_libnfc_c_binaries() {
    if !Path::new("/usr/bin/nfc-list").exists()
        || unsafe { libc::geteuid() } == 0
        || unsafe { libc::getuid() } == 0
    {
        return;
    }
    let _guard = POSTURE_TEST_LOCK.lock().unwrap();
    let dir = temp_test_dir("clibnfc");
    let cz_cap_bin = env!("CARGO_BIN_EXE_cz-cap");

    let run_mock = |profile: &str, name: &str, bin: &str, extra: &[&str]| {
        let pty = dir.join(format!("{name}.pty"));
        let mut cmd = Command::new(cz_cap_bin);
        cmd.args([
            "nfc-exec",
            "--pty",
            pty.to_str().unwrap(),
            &format!("--mock={profile}"),
            "--",
            bin,
        ]);
        cmd.args(extra);
        cmd.output().unwrap()
    };

    let out_list = run_mock("ntag", "list", "/usr/bin/nfc-list", &[]);
    assert!(
        out_list.status.success(),
        "nfc-list failed: {}",
        String::from_utf8_lossy(&out_list.stderr)
    );
    let stdout_list = String::from_utf8_lossy(&out_list.stdout);
    assert!(
        stdout_list.contains("04  a1  b2  c3  d4  e5  f6"),
        "{stdout_list}"
    );

    if Path::new("/usr/bin/nfc-anticol").exists() {
        let out = run_mock("ntag", "anticol", "/usr/bin/nfc-anticol", &[]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    if Path::new("/usr/bin/nfc-mfsetuid").exists() {
        let out = run_mock("classic", "setuid", "/usr/bin/nfc-mfsetuid", &["01234567"]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    if Path::new("/usr/bin/nfc-mfclassic").exists() {
        let dump = dir.join("classic.mfd");
        let out = run_mock(
            "classic",
            "mfclassic",
            "/usr/bin/nfc-mfclassic",
            &["r", "a", "u", dump.to_str().unwrap()],
        );
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(fs::metadata(&dump).unwrap().len(), 1024);
    }

    if Path::new("/usr/bin/nfc-emulate-forum-tag4").exists() {
        let in_ndef = dir.join("in.ndef");
        let out_ndef = dir.join("out.ndef");
        fs::write(&in_ndef, b"\xd1\x01\x09U\x04kali.org").unwrap();
        let out = run_mock(
            "tag4-reader",
            "tag4",
            "/usr/bin/nfc-emulate-forum-tag4",
            &[in_ndef.to_str().unwrap(), out_ndef.to_str().unwrap()],
        );
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            combined.contains("d2  76  00  00  85  01  01") && combined.contains("6b  61  6c  69"),
            "unexpected tag4 output: {combined}"
        );
    }

    if Path::new("/usr/bin/nfc-emulate-forum-tag2").exists() {
        let out = run_mock("ntag", "tag2", "/usr/bin/nfc-emulate-forum-tag2", &[]);
        assert!(!out.status.success());
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_nfc_convert_round_trips_ndef_nfc_and_mfd_with_0600_modes() {
    use std::os::unix::fs::PermissionsExt;

    let bin = env!("CARGO_BIN_EXE_cz-cap");
    let dir = std::env::temp_dir().join(format!("cz-cap-conv-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let ndef_in = dir.join("in.ndef");
    let nfc_mid = dir.join("mid.nfc");
    let mfd_mid = dir.join("mid.mfd");
    let ndef_out = dir.join("out.ndef");
    let raw_ndef = b"\xD1\x01\x09U\x04kali.org";
    fs::write(&ndef_in, raw_ndef).unwrap();

    for (src, dst) in [(&ndef_in, &nfc_mid), (&nfc_mid, &mfd_mid), (&mfd_mid, &ndef_out)] {
        let st = Command::new(bin)
            .args(["nfc-convert", src.to_str().unwrap(), "-o", dst.to_str().unwrap()])
            .status()
            .unwrap();
        assert!(st.success(), "failed converting {} -> {}", src.display(), dst.display());
        assert_eq!(fs::metadata(dst).unwrap().permissions().mode() & 0o777, 0o600);
    }
    assert_eq!(fs::read(&ndef_out).unwrap(), raw_ndef);

    let bad = dir.join("bad.mfd");
    fs::write(&bad, [0u8; 77]).unwrap();
    let st = Command::new(bin)
        .args(["nfc-convert", bad.to_str().unwrap(), "-o", dir.join("bad.nfc").to_str().unwrap()])
        .status()
        .unwrap();
    assert!(!st.success());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pty_telemetry_tracks_counters_clears_target_immediately_and_reports_notices() {
    use cz_cap::pn532::{BridgeNotice, BridgeRfState, BridgeTargetKind};

    let _guard = POSTURE_TEST_LOCK.lock().unwrap();
    let dir = temp_test_dir("telem");
    let link = dir.join("pn532");
    let mut pty = Pn532Pty::bind(&link).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let telem = BridgeTelemetry::new_with_events(&link);
    let telem_bg = telem.clone();

    let uid = [0xC2, 0xA8, 0x2D, 0xF4];
    let handle = thread::spawn(move || {
        let mut eng = Pn532Engine::new(MockNfcBackend::classic_1k());
        pty.serve_loop(&mut eng, &telem_bg, &stop_bg, None, None)
            .unwrap();
    });

    {
        let mut cli = PtyClient::connect(&link);
        assert_eq!(
            cli.xfer(0x02, &[]),
            Ok(vec![0xD5, 0x03, 0x32, 0x01, 0x06, 0x07])
        );
        let st0 = telem.state();
        assert!(st0.client_connected);
        assert_eq!(st0.rf_state, BridgeRfState::Idle);
        assert_eq!(st0.active_target, None);
        assert_eq!((st0.host_rx, st0.host_tx, st0.rf_frames), (1, 1, 0));
        assert_eq!((st0.last_opcode, st0.last_status), (Some(0x02), Pn532Status::Ok));

        assert_eq!(cli.xfer(0x4A, &[0x01, 0x00]).unwrap()[2], 0x01);
        let st_sel = telem.state();
        assert_eq!(st_sel.rf_state, BridgeRfState::Active);
        let tgt = st_sel.active_target.expect("target must be active");
        assert_eq!(tgt.kind, BridgeTargetKind::MifareClassic1K);
        assert_eq!(tgt.uid_slice(), &uid);
        assert_eq!((tgt.atqa, tgt.sak), (Some([0x04, 0x00]), Some(0x08)));
        assert_eq!((st_sel.host_rx, st_sel.host_tx, st_sel.rf_frames), (2, 2, 1));

        // InDeselect
        assert_eq!(cli.xfer(0x44, &[0x00]), Ok(vec![0xD5, 0x45, 0x00]));
        assert_eq!(telem.state().active_target, None);

        // InRelease, after WUPA for the card that sleeps
        assert_eq!(
            cli.xfer(0x4A, &[0x01, 0x00, uid[0], uid[1], uid[2], uid[3]])
                .unwrap()[2],
            0x01
        );
        assert!(telem.state().active_target.is_some());
        assert_eq!(cli.xfer(0x52, &[0x00]), Ok(vec![0xD5, 0x53, 0x00]));
        assert_eq!(telem.state().active_target, None);
        assert_eq!(telem.state().rf_state, BridgeRfState::Idle);

        // RFConfiguration: field off
        assert_eq!(cli.xfer(0x4A, &[0x01, 0x00]).unwrap()[2], 0x01);
        assert!(telem.state().active_target.is_some());
        assert_eq!(cli.xfer(0x32, &[0x01, 0x00]), Ok(vec![0xD5, 0x33]));
        assert_eq!(telem.state().active_target, None);
        assert_eq!(telem.state().rf_state, BridgeRfState::Idle);

        // PowerDown
        assert_eq!(cli.xfer(0x4A, &[0x01, 0x00]).unwrap()[2], 0x01);
        assert!(telem.state().active_target.is_some());
        assert_eq!(cli.xfer(0x16, &[0x20]), Ok(vec![0xD5, 0x17, 0x00]));
        assert_eq!(telem.state().active_target, None);
        assert_eq!(telem.state().rf_state, BridgeRfState::Idle);

        // Logins that fail again and again
        let mut bad_auth = vec![0x01, 0x60, 0x00];
        bad_auth.extend_from_slice(&[0x11; 6]);
        bad_auth.extend_from_slice(&uid);
        assert_eq!(cli.xfer(0x4A, &[0x01, 0x00]).unwrap()[2], 0x01);
        assert_eq!(
            cli.xfer(0x40, &bad_auth),
            Ok(vec![0xD5, 0x41, Pn532Status::MfAuth as u8])
        );
        assert_eq!(telem.state().unsupported_notice, None);
        assert_eq!(cli.xfer(0x4A, &[0x01, 0x00]).unwrap()[2], 0x01);
        assert_eq!(
            cli.xfer(0x40, &bad_auth),
            Ok(vec![0xD5, 0x41, Pn532Status::MfAuth as u8])
        );
        assert_eq!(
            telem.state().unsupported_notice,
            Some(BridgeNotice::MfocPrngUnsupported)
        );
        assert_eq!(
            BridgeNotice::MfocPrngUnsupported.message(),
            "Auth failed; mfoc/mfcuk PRNG timing unsupported on ST25R3916"
        );
        assert_eq!(cli.xfer(0x4A, &[0x01, 0x00]).unwrap()[2], 0x01);
        assert_eq!(
            telem.state().unsupported_notice,
            Some(BridgeNotice::MfocPrngUnsupported)
        );
        // A login that works takes the notice away, and a frame with wrong parity brings it back.
        let mut good_auth = vec![0x01, 0x60, 0x00];
        good_auth.extend_from_slice(&[0xFF; 6]);
        good_auth.extend_from_slice(&uid);
        assert_eq!(cli.xfer(0x40, &good_auth), Ok(vec![0xD5, 0x41, 0x00]));
        assert_eq!(telem.state().unsupported_notice, None);
        cli.xfer(0x52, &[0x00]).unwrap();
        cli.xfer(0x4A, &[0x01, 0x00]).unwrap();
        cli.xfer(0x08, &[0x63, 0x0D, 0x10, 0x63, 0x3D, 0x04]).unwrap();
        let _ = cli.xfer(0x42, &[0x60, 0x00, 0x00]);
        assert_eq!(
            telem.state().unsupported_notice,
            Some(BridgeNotice::MfocPrngUnsupported)
        );

        // A Layer 3 target
        cli.xfer(0x12, &[0x14]).unwrap();
        let tag2_args = build_tg_init_args(0x01, [0x44, 0x00], [0x01, 0x02, 0x03], 0x00, &[]);
        assert_eq!(cli.xfer(0x8C, &tag2_args), Err(()));
        assert_eq!(
            telem.state().unsupported_notice,
            Some(BridgeNotice::Layer3EmulationUnsupported)
        );
        assert_eq!(
            BridgeNotice::Layer3EmulationUnsupported.message(),
            "Layer-3 UID/Tag2 emulation unsupported (Type 4A only)"
        );

        // NFC-DEP
        assert_eq!(
            cli.xfer(0x56, &[0x00, 0x01, 0x00]),
            Ok(vec![0xD5, 0x57, Pn532Status::InvalidCmd as u8])
        );
        assert_eq!(
            telem.state().unsupported_notice,
            Some(BridgeNotice::NfcDepUnsupported)
        );
        assert_eq!(
            BridgeNotice::NfcDepUnsupported.message(),
            "NFC-DEP P2P unsupported"
        );

        // The program closes the port.
        assert_eq!(cli.xfer(0x4A, &[0x01, 0x00]).unwrap()[2], 0x01);
        assert!(telem.state().client_connected && telem.state().active_target.is_some());
    }

    let t0 = Instant::now();
    while (telem.state().client_connected || telem.state().active_target.is_some())
        && t0.elapsed() < Duration::from_secs(1)
    {
        thread::sleep(Duration::from_millis(5));
    }
    let after_hup = telem.state();
    assert!(!after_hup.client_connected);
    assert_eq!(after_hup.active_target, None);
    assert_eq!(after_hup.rf_state, BridgeRfState::Idle);

    stop.store(true, Ordering::Release);
    handle.join().unwrap();
    assert_eq!(telem.state().rf_state, BridgeRfState::Stopped);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_nfc_bridge_preserves_startup_line_and_logs_transitions_and_notices() {
    if unsafe { libc::geteuid() } == 0 || unsafe { libc::getuid() } == 0 {
        return;
    }
    let _guard = POSTURE_TEST_LOCK.lock().unwrap();
    let dir = temp_test_dir("bridge-cli");
    let pty = dir.join("bridge.pty");
    let bin = env!("CARGO_BIN_EXE_cz-cap");

    let child = Command::new(bin)
        .args([
            "nfc-bridge",
            "--mock=ntag",
            "--pty",
            pty.to_str().unwrap(),
            "--idle-timeout",
            "1",
        ])
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    let t0 = Instant::now();
    while !pty.exists() && t0.elapsed() < Duration::from_secs(2) {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(pty.exists(), "mock bridge did not bind PTY symlink");

    {
        let mut cli = PtyClient::connect(&pty);
        assert_eq!(cli.xfer(0x4A, &[0x01, 0x00]).unwrap()[2], 0x01);
        assert_eq!(cli.xfer(0x40, &[0x01, 0x60]).unwrap()[2], 0x00);
        cli.xfer(0x12, &[0x14]).unwrap();
        let tag2 = build_tg_init_args(0x01, [0x44, 0x00], [1, 2, 3], 0x00, &[]);
        assert_eq!(cli.xfer(0x8C, &tag2), Err(()));
        assert_eq!(cli.xfer(0x52, &[0x00]), Ok(vec![0xD5, 0x53, 0x00]));
    }

    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    let mut lines = stderr.lines();
    let first = lines.next().unwrap_or("");
    assert!(
        first.starts_with("cz-cap: PN532 mock bridge ready at "),
        "startup line broken: {stderr}"
    );
    assert!(stderr.contains("client connected"), "{stderr}");
    assert!(stderr.contains("NTAG215 04:A1:B2:C3:D4:E5:F6"), "{stderr}");
    assert!(
        stderr.contains("notice: Layer-3 UID/Tag2 emulation unsupported (Type 4A only)"),
        "{stderr}"
    );
    assert!(stderr.contains("client disconnected"), "{stderr}");

    let _ = fs::remove_dir_all(&dir);
}
