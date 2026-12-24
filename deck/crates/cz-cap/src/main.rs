use std::env;
use std::process;
use std::thread;
use std::time::Duration;

use cz_cap::io::release_as_input;
use cz_cap::pins::GPIO_CC1101_POWER_EN;
use cz_cap::{
    collect_setup_check, collect_status, exit_code_for_msg, lock_status, lora_power_on,
    mock_from_env, parse_mock_value, read_rails, reset_lcd_panel, run_probe, setup_meshtastic_root,
    spidev_nfc_present, write_ext_5v, CapKind, LockStatus, MockCap, ProbeOptions, ProbeReport,
};
use serde::Serialize;

#[derive(Serialize)]
struct ProbeOkJson {
    ok: bool,
    #[serde(flatten)]
    report: ProbeReport,
}

#[derive(Serialize)]
struct ProbeErrJson {
    ok: bool,
    error: String,
    lock: LockStatus,
}

#[derive(Serialize)]
struct ReleaseJson {
    ok: bool,
    released: bool,
    ext_5v_out: Option<bool>,
    lock: LockStatus,
    message: String,
}

#[derive(Serialize)]
struct ResetLcdJson {
    ok: bool,
    ext_5v_out: Option<bool>,
    message: String,
}

fn usage() {
    eprintln!(
        "Usage:
  cz-cap status        [--json] [--mock[=lora1262|lora868|cc1101-nfc|none]]
  cz-cap probe         [--json] [--mock[=lora1262|lora868|cc1101-nfc|none]] [--hold-ms N] [--verify-lna]
  cz-cap setup         --check [--json]
  cz-cap setup         meshtastic
  cz-cap lora-power-on [--json]
  cz-cap release       [--force] [--json]
  cz-cap reset-lcd     [--json]
  cz-cap gpspipe       [-w | -r | -R] [-n count] [-x sec] [-o file] [server[:port[:device]]]"
    );
}

fn opt_label(v: Option<bool>) -> &'static str {
    match v {
        Some(true) => "on",
        Some(false) => "off",
        None => "n/a",
    }
}

fn main() {
    let mut args = env::args().skip(1);
    let Some(cmd) = args.next() else {
        usage();
        process::exit(2);
    };
    if cmd == "-h" || cmd == "--help" {
        usage();
        return;
    }
    if cmd == "gpspipe" {
        process::exit(cz_cap::gpspipe::run(&args.collect::<Vec<_>>()));
    }

    let mut as_json = false;
    let mut mock = mock_from_env();
    let mut hold_ms: u64 = 0;
    let mut verify_lna = false;
    let mut force = false;
    let mut check_only = false;
    let mut setup_target: Option<String> = None;

    while let Some(arg) = args.next() {
        if arg == "--json" {
            as_json = true;
        } else if arg == "--check" {
            check_only = true;
        } else if arg == "--verify-lna" {
            verify_lna = true;
        } else if arg == "--force" {
            force = true;
        } else if cmd == "setup" && !arg.starts_with('-') && setup_target.is_none() {
            setup_target = Some(arg);
        } else if arg == "--mock" {
            mock = Some(MockCap::Lora1262);
        } else if let Some(val) = arg.strip_prefix("--mock=") {
            match parse_mock_value(val) {
                Some(m) => mock = Some(m),
                None => {
                    eprintln!("cz-cap: unknown mock cap '{val}'");
                    process::exit(2);
                }
            }
        } else if arg == "--hold-ms" {
            let Some(val) = args.next() else {
                eprintln!("cz-cap: --hold-ms requires a number");
                process::exit(2);
            };
            match val.parse::<u64>() {
                Ok(n) => hold_ms = n,
                Err(_) => {
                    eprintln!("cz-cap: invalid --hold-ms '{val}'");
                    process::exit(2);
                }
            }
        } else if arg == "-h" || arg == "--help" {
            usage();
            return;
        } else {
            eprintln!("cz-cap: unknown flag '{arg}'");
            usage();
            process::exit(2);
        }
    }

    match cmd.as_str() {
        "status" => {
            let st = collect_status(mock);
            if as_json {
                println!("{}", serde_json::to_string_pretty(&st).unwrap());
                return;
            }
            println!(
                "Rails : ext_5v={} usb_mux={} grove_5v={} grove_fun={}",
                opt_label(st.rails.ext_5v_out),
                if st.rails.ext_usb_gpio_fun == Some(true) {
                    "OTG"
                } else if st.rails.ext_usb_gpio_fun == Some(false) {
                    "Host"
                } else {
                    "n/a"
                },
                opt_label(st.rails.grove_5v_out),
                if st.rails.grove_fun == Some(true) {
                    "I2C"
                } else if st.rails.grove_fun == Some(false) {
                    "UART"
                } else {
                    "n/a"
                },
            );
            println!(
                "UART  : configured={} live={} reboot_pending={}",
                st.uart.configured, st.uart.live, st.uart.reboot_pending
            );
            println!(
                "Lock  : {} ({})",
                if st.lock.locked {
                    st.lock.holder.as_deref().unwrap_or("locked")
                } else {
                    "free"
                },
                st.lock.path.display()
            );
            println!(
                "Nodes : spidev0.1={} spidev0.2={} i2c-1={} ttyS0={} gpiochip0={}",
                st.nodes.spidev0_1,
                st.nodes.spidev0_2,
                st.nodes.i2c_1,
                st.nodes.tty_s0,
                st.nodes.gpiochip0
            );
            println!(
                "Vault : {}{}",
                st.vault_state,
                st.loot_banner
                    .as_deref()
                    .map(|b| format!(" {b}"))
                    .unwrap_or_default()
            );
        }
        "probe" => {
            let report = match run_probe(ProbeOptions {
                mock,
                hold_ms,
                verify_lna,
                skip_nmea: false,
                fast_classify: false,
            }) {
                Ok(r) => r,
                Err(e) => {
                    let code = exit_code_for_msg(&e);
                    if as_json {
                        let out = ProbeErrJson {
                            ok: false,
                            error: e.to_string(),
                            lock: lock_status(),
                        };
                        println!("{}", serde_json::to_string_pretty(&out).unwrap());
                    } else {
                        eprintln!("cz-cap: {e}");
                    }
                    process::exit(code);
                }
            };
            if as_json {
                let out = ProbeOkJson { ok: true, report };
                println!("{}", serde_json::to_string_pretty(&out).unwrap());
                return;
            }
            match &report.detected {
                CapKind::Lora1262 {
                    pi4ioe_chip_id,
                    pi4ioe_io_dir,
                    pi4ioe_out_state,
                    pi4ioe_out_hiz,
                    sx1262_status,
                    uart_live,
                    nmea_seen,
                    nmea_sample,
                    lna_check,
                } => {
                    println!(
                        "Cap   : LoRa-1262 (PI4IOE 0x43 id=0x{pi4ioe_chip_id:02x} dir=0x{pi4ioe_io_dir:02x} out=0x{pi4ioe_out_state:02x} hiz=0x{pi4ioe_out_hiz:02x})"
                    );
                    println!(
                        "SX1262: {}",
                        sx1262_status
                            .map(|s| format!("status=0x{s:02x}"))
                            .unwrap_or_else(|| "no response".into())
                    );
                    println!("GNSS  : uart_live={uart_live} nmea_seen={nmea_seen}");
                    if let Some(s) = nmea_sample {
                        println!("NMEA  : {s}");
                    }
                    if let Some(c) = lna_check {
                        println!("LNA   : p0_only_preserved={}", c.p0_only_preserved);
                    }
                }
                CapKind::Lora868Legacy {
                    uart_live,
                    nmea_seen,
                    nmea_sample,
                } => {
                    println!(
                        "Cap   : Cap LoRa868 (legacy board without 0x43 expander) uart_live={uart_live} nmea_seen={nmea_seen}"
                    );
                    if let Some(s) = nmea_sample {
                        println!("NMEA  : {s}");
                    }
                }
                CapKind::Cc1101Nfc {
                    cc1101_version,
                    st25_identity,
                    nfc_spidev_ready,
                    uart_conflict,
                } => {
                    println!(
                        "Cap   : CC1101 & NFC (CC1101 ver=0x{cc1101_version:02x}, ST25={}, spidev0.2={nfc_spidev_ready}, uart_conflict={uart_conflict})",
                        st25_identity
                            .map(|id| format!("0x{id:02x}"))
                            .unwrap_or_else(|| "none".into())
                    );
                }
                CapKind::None => {
                    println!("Cap   : none detected");
                }
            }
            for w in &report.warnings {
                println!("WARN  : {w}");
            }
        }
        "release" => {
            let lock = lock_status();
            if lock.locked {
                let who = lock
                    .holder
                    .clone()
                    .unwrap_or_else(|| "another process".into());
                let msg = format!("refused: cz-cap.lock held by {who}");
                if as_json {
                    let out = ReleaseJson {
                        ok: false,
                        released: false,
                        ext_5v_out: read_rails().ext_5v_out,
                        lock,
                        message: msg,
                    };
                    println!("{}", serde_json::to_string_pretty(&out).unwrap());
                } else {
                    eprintln!("cz-cap: {msg}");
                }
                process::exit(3);
            }
            let rails = read_rails();
            let nfc_active = spidev_nfc_present();
            if nfc_active && !force {
                let msg = "refused: spidev0.2 active on shared LCD SPI0 bus (pass --force to release GPIO26 and reset LCD)".to_string();
                if as_json {
                    let out = ReleaseJson {
                        ok: false,
                        released: false,
                        ext_5v_out: rails.ext_5v_out,
                        lock,
                        message: msg,
                    };
                    println!("{}", serde_json::to_string_pretty(&out).unwrap());
                } else {
                    eprintln!("cz-cap: {msg}");
                }
                process::exit(1);
            }
            if nfc_active && force {
                release_as_input(GPIO_CC1101_POWER_EN);
            }
            if rails.ext_5v_out.is_some() {
                if let Err(e) = write_ext_5v(false) {
                    if as_json {
                        let out = ReleaseJson {
                            ok: false,
                            released: false,
                            ext_5v_out: rails.ext_5v_out,
                            lock,
                            message: format!("failed to turn off ext_5v_out: {e}"),
                        };
                        println!("{}", serde_json::to_string_pretty(&out).unwrap());
                    } else {
                        eprintln!("cz-cap: failed to turn off ext_5v_out: {e}");
                    }
                    process::exit(1);
                }
            }
            if nfc_active && force {
                thread::sleep(Duration::from_millis(25));
                let _ = reset_lcd_panel();
            }
            let after = read_rails();
            if as_json {
                let out = ReleaseJson {
                    ok: true,
                    released: true,
                    ext_5v_out: after.ext_5v_out,
                    lock,
                    message: "ext_5v_out released (0)".into(),
                };
                println!("{}", serde_json::to_string_pretty(&out).unwrap());
            } else {
                println!("Rails : ext_5v={} (released)", opt_label(after.ext_5v_out));
            }
        }
        "setup" => {
            if check_only || setup_target.is_none() {
                if let Some(t) = setup_target.as_deref() {
                    if t != "check" {
                        eprintln!("cz-cap: cannot combine --check with target '{t}'");
                        process::exit(2);
                    }
                }
                let rep = collect_setup_check();
                if as_json {
                    println!("{}", serde_json::to_string_pretty(&rep).unwrap());
                } else {
                    println!(
                        "Network     : online={} passive={} ready_to_install={}",
                        rep.network_online, rep.passive, rep.ready_to_install
                    );
                    println!(
                        "meshtasticd : installed={} active={} enabled={} config={} dropin={}",
                        rep.packages.meshtasticd.installed,
                        rep.packages.meshtasticd.service_active,
                        rep.packages.meshtasticd.service_enabled,
                        rep.packages.meshtasticd.config_present,
                        rep.packages.meshtasticd.dropin_present
                    );
                    println!(
                        "gpsd        : installed={} active={}",
                        rep.packages.gpsd.installed, rep.packages.gpsd.service_active
                    );
                    println!(
                        "hcxdumptool : installed={}",
                        rep.packages.hcxdumptool.installed
                    );
                    if !rep.usb_serial_nodes.is_empty() {
                        println!("USB Nodes   : {}", rep.usb_serial_nodes.join(", "));
                    }
                }
                return;
            }
            match setup_target.as_deref() {
                Some("meshtastic" | "meshtasticd") => {
                    if let Err(e) = setup_meshtastic_root() {
                        eprintln!("cz-cap setup meshtastic: {e}");
                        process::exit(1);
                    }
                }
                Some(other) => {
                    eprintln!("cz-cap: unknown setup target '{other}' (expected 'meshtastic' or '--check')");
                    process::exit(2);
                }
                None => unreachable!(),
            }
        }
        "lora-power-on" => match lora_power_on() {
            Ok(rep) => {
                if as_json {
                    println!("{}", serde_json::to_string_pretty(&rep).unwrap());
                } else {
                    println!("LoRa  : {}", rep.message);
                }
                if !rep.ok {
                    process::exit(1);
                }
            }
            Err(e) => {
                let code = exit_code_for_msg(&e);
                if as_json {
                    let out = ProbeErrJson {
                        ok: false,
                        error: e,
                        lock: lock_status(),
                    };
                    println!("{}", serde_json::to_string_pretty(&out).unwrap());
                } else {
                    eprintln!("cz-cap lora-power-on: {e}");
                }
                process::exit(code);
            }
        },
        "reset-lcd" => {
            if spidev_nfc_present() && read_rails().ext_5v_out == Some(false) {
                let _ = write_ext_5v(true);
                thread::sleep(Duration::from_millis(35));
            }
            match reset_lcd_panel() {
                Ok(()) => {
                    let after = read_rails();
                    if as_json {
                        let out = ResetLcdJson {
                            ok: true,
                            ext_5v_out: after.ext_5v_out,
                            message: "ST7789 LCD panel reset pulsed".into(),
                        };
                        println!("{}", serde_json::to_string_pretty(&out).unwrap());
                    } else {
                        println!(
                            "LCD   : panel reset pulsed (ext_5v={})",
                            opt_label(after.ext_5v_out)
                        );
                    }
                }
                Err(e) => {
                    let after = read_rails();
                    if as_json {
                        let out = ResetLcdJson {
                            ok: false,
                            ext_5v_out: after.ext_5v_out,
                            message: format!("LCD reset failed: {e}"),
                        };
                        println!("{}", serde_json::to_string_pretty(&out).unwrap());
                    } else {
                        eprintln!("cz-cap: LCD reset failed: {e}");
                    }
                    process::exit(1);
                }
            }
        }
        _ => {
            eprintln!("cz-cap: unknown command '{cmd}'");
            usage();
            process::exit(2);
        }
    }
}
