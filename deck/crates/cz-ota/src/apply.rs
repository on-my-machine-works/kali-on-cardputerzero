//! Installs an update from an archive, and goes back to the release before it.
//!
//! The work is done in a unit of systemd, because the shell that asked for the update restarts in
//! the middle of it. The unit starts this program again, and the result is in `/run`.

use std::collections::BTreeSet;
use std::fs::{self, File, Permissions};
use std::io;
use std::os::unix::fs::{fchown, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use cz_os::{boot, conf, files, out, run, users};
use run::{output, quiet};

use crate::plan::{self, Plan, BUNDLE_HASHES, BUNDLE_LIST, PLAN_FILE};
use crate::release::{self, Release};
use crate::tree::{
    self, link, ADDED, CHANGED_PATHS, MASKED_UNITS, NEW_DEFAULTS, OLD_RECORD, PRESENT,
};
use crate::{at, configs, pending, remote, Result, Stop, Updater, PROGRAM};

const STATUS: &str = "run/cz-ota-commit.status";
/// Written last, for the shell.
const DONE: &str = "run/cz-ota-commit.done";
const MIN_FREE_MB: u64 = 150;
const SHELL: &str = "czctl.service";
const UNITS: &str = "/etc/systemd/system";
const BACKLIGHT: &str = "sys/class/backlight/backlight";
const RELOAD_NOTES: &str = "postinstall.reloads";
const POWERFAIL_DIR: &str = "powerfail";
const POWERFAIL_MANIFEST: &str = "powerfail/manifest.tsv";
const POWERFAIL_HEADER: &str = "# cz-ota-powerfail v1";
pub const SETUP_FAILED: &str = "postinstall.failed";

#[derive(Clone, Copy)]
pub enum Work {
    Commit,
    Rollback,
}

#[derive(Clone, Copy)]
pub struct Report {
    /// `@` lines for the panel, or text for a terminal.
    pub is_for_panel: bool,
    /// The panel ends with the shell, so it does not wait for the unit in the same way.
    pub is_from_panel: bool,
}

impl Report {
    /// `step` counts from 1 in the steps that `start` names.
    fn step(self, percent: u32, step: u32, text: &str, detail: &str) {
        if self.is_for_panel {
            out::line(format!("@step {step}\n@progress {percent} {detail}"));
        } else {
            out::line(format!("[{percent}%] {text}"));
        }
    }

    pub fn start(self, text: &str) {
        if self.is_for_panel {
            out::line("@steps Download|Verify|Unpack|Back up|Install\n@step 1\n@progress 5");
        } else {
            out::line(text);
        }
    }
}

fn emit_timing(stage: &str, started: Instant) {
    out::error(format!(
        "[timing] {stage} {} ms",
        started.elapsed().as_millis()
    ));
}

pub fn check_free_space(ota: &Updater) -> Result {
    let state = ota.state("");
    for folder in [ota.at("var/cache/cz-ota"), state.clone()] {
        files::make_dir(&folder, 0o755).map_err(at(&folder))?;
    }
    let free = files::free_space(&state)
        .map_err(at(&state))?
        .div_ceil(1 << 20);
    if free < MIN_FREE_MB {
        let why =
            format!("Insufficient disk space in /var ({free} MB free, need >= {MIN_FREE_MB} MB)");
        return Err(Stop(1, why));
    }
    Ok(())
}

pub struct Bundle<'a> {
    pub archive: &'a Path,
    /// The manifest and its signature.
    pub manifest: Option<(PathBuf, PathBuf)>,
    pub allow_unsigned: bool,
}

pub fn install(ota: &Updater, bundle: &Bundle, report: Report) -> Result {
    wait_for_units();
    let before = release::installed(ota);
    report.step(68, 2, "Verifying Ed25519 signature & SHA-256", "");
    let t_verify = Instant::now();
    verify(ota, bundle, &before)?;
    emit_timing("verify", t_verify);

    report.step(76, 3, "Extracting & checking binary ABI", "");
    let staging = ota.state("staging");
    let made = unpack(ota, bundle.archive, &staging, report).and_then(|plan| {
        report.step(86, 4, "Saving rollback backup", "");
        let t_backup = Instant::now();
        back_up(ota, &staging, &plan).map(|()| {
            emit_timing("backup", t_backup);
            plan
        })
    });
    let plan = made.inspect_err(|_| {
        let _ = fs::remove_dir_all(&staging);
    })?;
    // This file is only staged when it changed.
    let text = match files::text(staging.join(release::FILE)) {
        text if text.is_empty() => files::text(ota.at(release::FILE)),
        text => text,
    };
    let after = conf::get(&text, "CZ_VERSION").unwrap_or("updated");

    let files = format!("{} files", plan.changed.len());
    report.step(95, 5, "Installing & restarting shell", &files);
    let status = run_unit(ota, Work::Commit, report)?;
    let before = &before.version;
    let why = match status.as_str() {
        "ok" => {
            finish(ota, before, after, report);
            return Ok(());
        }
        "rolled_back setup" => format!(
            "Update setup failed and rolled back to {before}. See: journalctl -u cz-ota-commit"
        ),
        "rolled_back health" => {
            format!("Update failed health check and rolled back to {before}")
        }
        _ => "The update did not finish. See: journalctl -u cz-ota-commit".into(),
    };
    Err(Stop(1, why))
}

fn finish(ota: &Updater, before: &str, after: &str, report: Report) {
    let kept = plan::read_list(&ota.state(NEW_DEFAULTS)).len();
    if report.is_for_panel {
        let detail = match kept {
            0 => String::new(),
            _ => format!(" {kept} .cz-new config(s)"),
        };
        out::line(format!("@progress 100{detail}"));
        return;
    }
    out::line(format!(
        "[OK] Updated Kali Cyberdeck Edition: {before} -> {after}"
    ));
    if kept > 0 {
        out::line(format!(
            "[i] Preserved {kept} customized config(s); new defaults written to *.cz-new"
        ));
    }
    if pending::is_restart_needed(ota) {
        out::line("[i] Restart the device to finish the update.");
    }
}

fn verify(ota: &Updater, bundle: &Bundle, now: &Release) -> Result {
    let Some((manifest, signature)) = &bundle.manifest else {
        return match bundle.allow_unsigned || ota.allows_unsigned() {
            true => Ok(()),
            false => Err(Stop(
                1,
                "Refusing unsigned bundle without manifest/.sig (pass --allow-unsigned in dev shell)"
                    .into(),
            )),
        };
    };
    remote::check_signature(ota, manifest, signature, bundle.allow_unsigned)?;
    let text = fs::read(manifest).map_err(at(manifest))?;
    let manifest: serde_json::Value = serde_json::from_slice(&text).unwrap_or_default();
    let want = manifest["sha256"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let got = configs::hash_file(bundle.archive).map_err(at(bundle.archive))?;
    if got != want {
        let archive = bundle.archive.display();
        return Err(Stop(
            1,
            format!("SHA-256 mismatch for {archive} ({got} != {want})"),
        ));
    }
    let needed = remote::number(&manifest, "min_image_epoch").unwrap_or(1);
    let epoch = now.image_epoch();
    if needed > epoch {
        let why = format!(
            "This update requires image epoch >= {needed} (current: {epoch}); full SD re-flash required."
        );
        return Err(Stop(1, why));
    }
    Ok(())
}

/// The program that writes the tar archive to its output, or `None` for a plain one.
fn unpacker(archive: &Path) -> Option<Command> {
    let name = archive.file_name().unwrap_or_default().to_string_lossy();
    let is = |ends: [&str; 2]| ends.iter().any(|end| name.ends_with(end));
    let program = if is([".tar.xz", ".txz"]) {
        "xz"
    } else if is([".tar.gz", ".tgz"]) {
        "gzip"
    } else if is([".tar.zst", ".tzst"]) {
        "zstd"
    } else {
        return None;
    };
    let mut command = run::command(&[program, "-dc"]);
    command.arg(archive);
    Some(command)
}

fn extract(archive: &Path, to: &Path, args: &[&str]) -> io::Result<bool> {
    let mut tar = run::command(&["tar", "-xf"]);
    let mut unpacker = unpacker(archive);
    match unpacker {
        Some(_) => tar.arg("-"),
        None => tar.arg(archive),
    };
    tar.arg("-C").arg(to).args(args);
    match &mut unpacker {
        Some(unpacker) => pipe(unpacker, &mut tar),
        None => Ok(tar.status()?.success()),
    }
}

/// `from | to`, and both must work.
fn pipe(from: &mut Command, to: &mut Command) -> io::Result<bool> {
    let mut from = from.stdout(Stdio::piped()).spawn()?;
    let input = from.stdout.take().map_or_else(Stdio::null, Stdio::from);
    let ended = to.stdin(input).status();
    // `to` holds the other end of the pipe until then.
    to.stdin(Stdio::null());
    let is_good = from.wait()?.success();
    Ok(ended?.success() && is_good)
}

fn broken(what: &str) -> Stop {
    Stop(1, format!("Cannot unpack the update: {what}"))
}

fn unpack(ota: &Updater, archive: &Path, staging: &Path, report: Report) -> Result<Plan> {
    let t_plan = Instant::now();
    if staging.exists() {
        fs::remove_dir_all(staging).map_err(at(staging))?;
    }
    files::make_dir(staging, 0o755).map_err(at(staging))?;
    // The two lists come first in the archive, so this does not read all of it.
    let lists = [BUNDLE_HASHES, BUNDLE_LIST].map(|name| format!("./{name}"));
    let mut tar = run::command(&["tar", "-xf", "-", "--occurrence=1", "-C"]);
    tar.arg(staging).args(&lists).stderr(Stdio::null());
    let mut unpacker = unpacker(archive).unwrap_or_else(|| {
        let mut cat = run::command(&["cat"]);
        cat.arg(archive);
        cat
    });
    // An old update does not have both.
    let _ = pipe(unpacker.stderr(Stdio::null()), &mut tar);
    if !staging.join(BUNDLE_LIST).is_file() {
        return Err(Stop(1, "Invalid OTA bundle: missing FILELIST.txt".into()));
    }

    let plan = Plan::make(ota, staging)?;
    emit_timing("plan", t_plan);
    let (writing, total) = (plan.changed.len(), plan.total);
    if report.is_for_panel {
        out::line(format!("@progress 80 {writing} of {total} files"));
    } else {
        out::line(format!("[i] {writing} of {total} files changed"));
    }

    let t_extract = Instant::now();
    let names = ota.state("extract.list");
    let is_unpacked = match plan.members() {
        None => extract(archive, staging, &[]),
        Some(members) => {
            fs::write(&names, members).map_err(at(&names))?;
            let list = names.to_string_lossy();
            extract(archive, staging, &["--verbatim-files-from", "-T", &list])
        }
    };
    let _ = fs::remove_file(&names);
    if !is_unpacked.map_err(|e| broken(&cz_os::plain(&e)))? {
        return Err(broken("the archive is damaged, or the disk is full"));
    }

    // Write the authoritative plan after extraction so archive contents cannot spoof it.
    let plan_file = staging.join(PLAN_FILE);
    files::rewrite(&plan_file, plan.serialize().as_bytes(), 0o600).map_err(at(&plan_file))?;

    for name in ["usr/bin/czctl", "usr/lib/cz-kali/libcz_fb_lcd.so"] {
        let path = staging.join(name);
        let Some(path) = path.is_file().then(|| path.to_string_lossy()) else {
            continue;
        };
        let libraries = output(&["ldd", &path]).unwrap_or_default();
        if libraries.contains("not found") {
            out::error(&libraries);
            let name = name.rsplit('/').next().unwrap_or(name);
            let why = format!("ABI pre-flight failed: missing shared library for {name}");
            return Err(Stop(1, why));
        }
    }
    emit_timing("extract", t_extract);
    Ok(plan)
}

fn sync_file_path(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

fn detect_bundle_kver(ota: &Updater, staging: &Path, plan: &Plan) -> Option<String> {
    let staged_rel = files::text(staging.join(release::FILE));
    if let Some(kver) = conf::get(&staged_rel, "CZ_KERNEL_ABI").filter(|k| !k.is_empty()) {
        return Some(kver.to_string());
    }
    for rel in &plan.bundle_list {
        if let Some(rest) = rel.strip_prefix("usr/share/czctl/ota-tools/kmod/") {
            if let Some(kver) = rest.strip_suffix("/powerfail_suo.ko") {
                if !kver.is_empty() {
                    return Some(kver.to_string());
                }
            }
        }
    }
    let live_rel = files::text(ota.at(release::FILE));
    conf::get(&live_rel, "CZ_KERNEL_ABI")
        .filter(|k| !k.is_empty())
        .map(str::to_string)
}

fn bundle_manages_powerfail(plan: &Plan) -> bool {
    plan.bundle_list.iter().any(|rel| {
        rel == "usr/share/czctl/ota-tools/powerfail_suo.c"
            || rel == "usr/share/czctl/ota-tools/update-powerfail-kmod.sh"
            || rel.starts_with("usr/share/czctl/ota-tools/kmod/")
    })
}

fn snapshot_powerfail(ota: &Updater, staging: &Path, plan: &Plan, stage_dir: &Path) -> Result {
    if !bundle_manages_powerfail(plan) {
        return Ok(());
    }
    let running_kver = ota.running_kernel();
    let bundle_kver = detect_bundle_kver(ota, staging, plan);
    let same_abi = !running_kver.is_empty()
        && bundle_kver
            .as_deref()
            .is_none_or(|bk| bk == running_kver.as_str());

    let mut targets = Vec::new();
    let tracked_abi = if same_abi {
        targets.push(format!(
            "usr/lib/modules/{running_kver}/extra/powerfail_suo.ko"
        ));
        targets.push("var/lib/cz-ota/powerfail_suo.sha256".to_string());
        Some(running_kver)
    } else if let Some(bk) = bundle_kver {
        // Cross-ABI updates never touch running_kver's powerfail_suo.ko; track the target ABI slot
        // in case postinstall stages prebuilt kmod/<bk>/powerfail_suo.ko for the next reboot.
        targets.push(format!("usr/lib/modules/{bk}/extra/powerfail_suo.ko"));
        Some(bk)
    } else {
        None
    };

    targets.push("usr/src/m5stack-linux-dtoverlays/modules/CardputerZero/powerfail_suo.c".into());
    targets.push(
        "usr/src/m5stack-linux-dtoverlays/modules/CardputerZero/cardputerzero-v5-overlay.dts"
            .into(),
    );
    if let Ok(layout) = boot::resolve(&ota.root) {
        if let Ok(overlays_rel) = layout.overlays_dir.strip_prefix(&ota.root) {
            let rel = overlays_rel.join("cardputerzero-v5-overlay.dtbo");
            let rel = rel.to_string_lossy().trim_start_matches('/').to_string();
            if !rel.is_empty() {
                targets.push(rel);
            }
        }
    }

    let pf_dir = stage_dir.join(POWERFAIL_DIR);
    files::make_dir(&pf_dir, 0o755).map_err(at(&pf_dir))?;
    let mut manifest = format!("{POWERFAIL_HEADER}\n");
    if let Some(abi) = tracked_abi {
        manifest += &format!("abi\t{abi}\n");
    }
    for (idx, rel) in targets.iter().enumerate() {
        let src = ota.at(rel);
        match fs::symlink_metadata(&src) {
            Ok(meta) if meta.is_file() => {
                let slot = format!("slot-{idx}");
                let dst = pf_dir.join(&slot);
                let data = fs::read(&src).map_err(at(&src))?;
                let mode = meta.mode() & 0o7777;
                files::rewrite(&dst, &data, mode).map_err(at(&dst))?;
                manifest += &format!("present\t{mode:04o}\t{slot}\t{rel}\n");
            }
            _ => {
                manifest += &format!("absent\t0000\t-\t{rel}\n");
            }
        }
    }
    let manifest_path = stage_dir.join(POWERFAIL_MANIFEST);
    files::rewrite(&manifest_path, manifest.as_bytes(), 0o644).map_err(at(&manifest_path))?;
    files::sync_dir_checked(&pf_dir).map_err(at(&pf_dir))
}

fn back_up(ota: &Updater, staging: &Path, plan: &Plan) -> Result {
    let lists = ota.state("rollback-lists");
    let _ = fs::remove_dir_all(&lists);
    fs::create_dir(&lists).map_err(at(&lists))?;

    let stage_dir = ota.state("rollback.stage");
    let _ = fs::remove_dir_all(&stage_dir);
    files::make_dir(&stage_dir, 0o755).map_err(at(&stage_dir))?;

    let build_stage = || -> Result {
        let text = |list: &[String]| {
            list.iter()
                .map(|rel| format!("{rel}\n"))
                .collect::<String>()
        };
        let added_text = text(&plan.added);
        fs::write(lists.join(PRESENT), text(&plan.present)).map_err(at(&lists))?;
        fs::write(lists.join(ADDED), &added_text).map_err(at(&lists))?;
        fs::write(lists.join(tree::STOCK), &plan.added_hashes).map_err(at(&lists))?;

        let mut tar = run::command(&["tar", "-cf", "-", "-C"]);
        tar.arg(&lists).args([PRESENT, ADDED, tree::STOCK]);
        let record = ota.state(plan::RECORD);
        if record.is_file() {
            fs::copy(&record, lists.join(OLD_RECORD)).map_err(at(&lists))?;
            tar.arg(OLD_RECORD);
        }
        tar.arg("-C").arg(ota.at(""));
        tar.args(["--no-recursion", "--verbatim-files-from", "-T"])
            .arg(lists.join(PRESENT));

        let archive_path = stage_dir.join("prev.tar.gz");
        let file = File::create(&archive_path).map_err(at(&archive_path))?;
        let mut gzip = run::command(&["gzip", "-1"]);
        let is_packed = pipe(&mut tar, gzip.stdout(file));
        let _ = fs::remove_dir_all(&lists);
        if !is_packed.map_err(at(&archive_path))? {
            return Err(Stop(1, "Cannot save the rollback backup".into()));
        }
        sync_file_path(&archive_path).map_err(at(&archive_path))?;

        let list = files::text(ota.state(plan::LIST));
        if !list.is_empty() {
            let kept_list = stage_dir.join("prev.installed.list");
            files::rewrite(&kept_list, list.as_bytes(), 0o644).map_err(at(&kept_list))?;
        }

        let release = release::text(ota);
        let kept_release = stage_dir.join("prev.cz-release");
        files::rewrite(&kept_release, release.as_bytes(), 0o644).map_err(at(&kept_release))?;

        let plan_path = stage_dir.join(PLAN_FILE);
        files::rewrite(&plan_path, plan.serialize().as_bytes(), 0o600).map_err(at(&plan_path))?;

        let added_sidecar = stage_dir.join(ADDED);
        files::rewrite(&added_sidecar, added_text.as_bytes(), 0o644).map_err(at(&added_sidecar))?;

        let masked_sidecar = stage_dir.join(MASKED_UNITS);
        files::rewrite(&masked_sidecar, text(&plan.masked_units).as_bytes(), 0o644)
            .map_err(at(&masked_sidecar))?;

        let changed_sidecar = stage_dir.join(CHANGED_PATHS);
        files::rewrite(
            &changed_sidecar,
            text(&plan.mutated_paths()).as_bytes(),
            0o644,
        )
        .map_err(at(&changed_sidecar))?;

        snapshot_powerfail(ota, staging, plan, &stage_dir)?;
        tree::sync_checked(&stage_dir)?;

        let target = ota.state("rollback");
        files::publish_dir_atomic(&stage_dir, &target).map_err(at(&target))
    };

    let res = build_stage();
    let _ = fs::remove_dir_all(&lists);
    if res.is_err() {
        let _ = fs::remove_dir_all(&stage_dir);
    }
    res
}

/// Another update or its health check can still run.
fn wait_for_units() {
    for _ in 0..120 {
        let is_active = |unit| quiet(&["systemctl", "is-active", "--quiet", unit]);
        if !is_active("cz-ota-commit.service") && !is_active("cz-ota-rollback.service") {
            break;
        }
        sleep(Duration::from_millis(500));
    }
    let units = ["cz-ota-commit.service", "cz-ota-rollback.service"];
    quiet(&["systemctl", "reset-failed", units[0], units[1]]);
}

/// Runs the work in its unit. The result is what the unit says about it, or nothing when it
/// ended too early.
fn run_unit(ota: &Updater, work: Work, report: Report) -> Result<String> {
    let (unit, command) = match work {
        Work::Commit => ("cz-ota-commit", "_commit-staged"),
        Work::Rollback => ("cz-ota-rollback", "_rollback-now"),
    };
    for file in [STATUS, DONE].map(|file| ota.at(file)) {
        files::remove(&file).map_err(at(&file))?;
    }
    let restart = format!(
        "CZ_OTA_NO_RESTART={}",
        u8::from(ota.is_set("CZ_OTA_NO_RESTART"))
    );
    let how = match report.is_from_panel {
        true => "--no-block",
        false => "--wait",
    };
    let unit_option = format!("--unit={unit}");
    let setenv = format!("--setenv={restart}");
    let argv = [
        "systemd-run",
        how,
        "--collect",
        &unit_option,
        &setenv,
        PROGRAM,
        command,
    ];
    let mut start = run::command(&argv);
    if report.is_from_panel {
        start.stdout(Stdio::null());
    }
    let is_started = start.status().is_ok_and(|code| code.success());
    if report.is_from_panel {
        if !is_started {
            return Err(Stop(1, format!("Cannot start {unit}.service")));
        }
        for tick in 0..240 {
            let is_over = || !quiet(&["systemctl", "is-active", "--quiet", unit]);
            if ota.at(DONE).exists() || tick >= 4 && is_over() {
                break;
            }
            sleep(Duration::from_millis(500));
        }
    }
    Ok(files::text(ota.at(STATUS)).trim().to_string())
}

pub fn roll_back(ota: &Updater, report: Report) -> Result {
    wait_for_units();
    match run_unit(ota, Work::Rollback, report)?.as_str() {
        "ok" => Ok(()),
        _ => Err(Stop(
            1,
            "Rollback failed. See: journalctl -u cz-ota-rollback".into(),
        )),
    }
}

/// The part of an update or of a rollback that runs in the unit.
pub fn work(ota: &Updater, work: Work) -> Result {
    let (status, done) = (ota.at(STATUS), ota.at(DONE));
    for file in [&status, &done] {
        files::remove(file).map_err(at(file))?;
    }
    let is_shell_on = quiet(&["systemctl", "is-active", "--quiet", SHELL]);
    let (said, result) = match work {
        Work::Commit => commit(ota, is_shell_on),
        Work::Rollback => match restore(ota) {
            Ok(()) => {
                restart_shell(ota, is_shell_on);
                ("ok", Ok(()))
            }
            failed => ("failed", failed),
        },
    };
    fs::write(&status, format!("{said}\n")).map_err(at(&status))?;
    fs::write(&done, "").map_err(at(&done))?;
    result
}

/// The first part of the result is for the program that waits.
fn commit(ota: &Updater, is_shell_on: bool) -> (&'static str, Result) {
    let staging = ota.state("staging");
    if !staging.join(BUNDLE_LIST).is_file() {
        return ("failed", Err(Stop(1, "There is no unpacked update".into())));
    }
    let restarts = !ota.is_set("CZ_OTA_NO_RESTART");
    let mut said = "rolled_back setup";
    let done = install_staged(ota, &staging).and_then(|mutated_paths| {
        let t_reload = Instant::now();
        set_up_system(ota, &mutated_paths);
        emit_timing("reload", t_reload);
        let _ = fs::remove_dir_all(&staging);

        let t_health = Instant::now();
        if !is_shell_on && restarts {
            quiet(&[&ota.at("usr/bin/cz-ui-mode").to_string_lossy(), "ensure"]);
        }
        restart_shell(ota, is_shell_on);
        said = "rolled_back health";
        let healthy = !(is_shell_on && restarts) || is_shell_healthy(ota);
        emit_timing("health", t_health);
        match healthy {
            true => Ok(()),
            false => Err(Stop(1, "Updated czctl.service failed health check".into())),
        }
    });
    let Err(Stop(_, why)) = &done else {
        return ("ok", done);
    };
    out::error(format!("ERROR: {why}; auto-rolling back!"));
    if let Err(Stop(_, why)) = restore(ota) {
        out::error(why);
    }
    let _ = fs::remove_dir_all(&staging);
    if is_shell_on && restarts {
        quiet(&["systemctl", "restart", SHELL]);
    }
    (said, done)
}

fn mutated_paths_for_staging(staging: &Path) -> Vec<String> {
    let plan_path = staging.join(PLAN_FILE);
    if let Ok(mutations) = plan::parse_mutations(&files::text(&plan_path)) {
        let mut set = BTreeSet::new();
        for m in mutations {
            if m.action != plan::ActionKind::Keep {
                set.insert(m.dest);
                set.insert(m.rel);
            }
        }
        return set.into_iter().collect();
    }
    plan::read_list(&staging.join(BUNDLE_LIST))
}

fn install_staged(ota: &Updater, staging: &Path) -> Result<Vec<String>> {
    let mutated_paths = mutated_paths_for_staging(staging);
    let t_install = Instant::now();
    tree::install(ota, staging)?;
    let list = files::text(staging.join(BUNDLE_LIST));
    let path = ota.state(plan::LIST);
    files::rewrite(&path, list.as_bytes(), 0o644).map_err(at(&path))?;
    plan::write_record(ota, staging)?;
    let _ = files::remove(&ota.state(RELOAD_NOTES));
    tree::sync_checked(&ota.state(""))?;
    emit_timing("install", t_install);

    // This step comes with the update, so it also knows what an old release needs.
    let t_postinstall = Instant::now();
    let setup = ota.at("usr/share/czctl/ota-tools/postinstall.sh");
    if files::is_program(&setup) {
        let mut cmd = run::command(&[&setup.to_string_lossy()]);
        cmd.env("CZ_OTA_MANAGED_RELOADS", "1");
        if !cmd.status()?.success() {
            return Err(Stop(1, "The setup step of the update failed".into()));
        }
    }
    emit_timing("postinstall", t_postinstall);
    Ok(mutated_paths)
}

#[derive(Default)]
struct PostinstallReloads {
    units_changed: bool,
    daemon_reloaded: bool,
    udev_changed: bool,
    depmod_abis: BTreeSet<String>,
}

fn take_postinstall_reloads(ota: &Updater) -> PostinstallReloads {
    let path = ota.state(RELOAD_NOTES);
    let text = files::text(&path);
    let _ = files::remove(&path);
    let mut notes = PostinstallReloads::default();
    for line in text.lines() {
        if let Some((k, v)) = line.trim().split_once('=') {
            match (k, v) {
                ("UNITS_CHANGED", "1") => notes.units_changed = true,
                ("DAEMON_RELOADED", "1") => notes.daemon_reloaded = true,
                ("UDEV_CHANGED", "1") => notes.udev_changed = true,
                ("DEPMOD_ABI", abi) if !abi.is_empty() => {
                    notes.depmod_abis.insert(abi.to_string());
                }
                _ => {}
            }
        }
    }
    notes
}

fn ensure_link(target: &str, path: &Path) -> bool {
    if fs::read_link(path).is_ok_and(|cur| cur == Path::new(target)) {
        return false;
    }
    link(target, path).is_ok()
}

/// An error here does not make the update bad.
fn set_up_system(ota: &Updater, mutated_paths: &[String]) {
    if users::user_in(&ota.at("etc/passwd"), "kali").is_some() {
        add_payloads(ota);
    }

    let notes = take_postinstall_reloads(ota);
    let mut units_touched = false;

    let units_folder = ota.at(UNITS);
    if units_folder.join(SHELL).is_file()
        && ensure_link(
            &format!("{UNITS}/{SHELL}"),
            &units_folder.join("flipctl.service"),
        )
    {
        units_touched = true;
    }
    for (unit, target) in [
        ("cz-stealth.service", "multi-user.target.wants"),
        ("cz-ui-ensure.service", "multi-user.target.wants"),
        ("cz-vault-shutdown.service", "shutdown.target.wants"),
    ] {
        if units_folder.join(unit).is_file() {
            let target_dir = units_folder.join(target);
            let _ = files::make_dir(&target_dir, 0o755);
            if ensure_link(&format!("{UNITS}/{unit}"), &target_dir.join(unit)) {
                units_touched = true;
            }
        }
    }

    for abi in plan::touched_kmod_abis(mutated_paths) {
        if !notes.depmod_abis.contains(&abi) && ota.at(&format!("usr/lib/modules/{abi}")).is_dir() {
            quiet(&["depmod", "-a", &abi]);
        }
    }

    if plan::touches_udev(mutated_paths) || notes.udev_changed {
        quiet(&["udevadm", "control", "--reload-rules"]);
        quiet(&[
            "udevadm",
            "trigger",
            "--subsystem-match=backlight",
            "--subsystem-match=leds",
            "--subsystem-match=gpio",
            "--subsystem-match=misc",
        ]);
    }

    if ota.at("etc/tmpfiles.d/cz-tunnel.conf").is_file()
        && (mutated_paths
            .iter()
            .any(|p| p == "etc/tmpfiles.d/cz-tunnel.conf" || p == "etc/cz-tunnel/share-uplink")
            || !ota.at("run/cz-tunnel").is_dir()
            || !ota.at("run/cz-share/uplink").is_file())
    {
        quiet(&[
            "systemd-tmpfiles",
            "--create",
            "/etc/tmpfiles.d/cz-tunnel.conf",
        ]);
    }
    if ota.at("etc/tmpfiles.d/cz-nfc.conf").is_file()
        && (mutated_paths
            .iter()
            .any(|p| p == "etc/tmpfiles.d/cz-nfc.conf")
            || !ota.at("run/cz-nfc").is_dir())
    {
        quiet(&[
            "systemd-tmpfiles",
            "--create",
            "/etc/tmpfiles.d/cz-nfc.conf",
        ]);
    }

    let need_daemon_reload = if notes.daemon_reloaded {
        units_touched
    } else {
        plan::touches_units(mutated_paths) || notes.units_changed || units_touched
    };
    if need_daemon_reload {
        quiet(&["systemctl", "daemon-reload"]);
    }

    let serial_getty = units_folder.join("serial-getty@ttyS0.service");
    if !fs::read_link(&serial_getty).is_ok_and(|to| to == Path::new("/dev/null")) {
        quiet(&["systemctl", "mask", "serial-getty@ttyS0.service"]);
    }
    if quiet(&[
        "systemctl",
        "is-active",
        "--quiet",
        "serial-getty@ttyS0.service",
    ]) {
        quiet(&["systemctl", "stop", "serial-getty@ttyS0.service"]);
    }

    let has_gpsd_socket = ota.at("lib/systemd/system/gpsd.socket").is_file()
        || ota.at("usr/lib/systemd/system/gpsd.socket").is_file();
    if has_gpsd_socket {
        if units_folder
            .join("multi-user.target.wants/gpsd.service")
            .symlink_metadata()
            .is_ok()
        {
            quiet(&["systemctl", "disable", "gpsd.service"]);
        }
        if units_folder
            .join("sockets.target.wants/gpsd.socket")
            .symlink_metadata()
            .is_err()
        {
            quiet(&["systemctl", "enable", "gpsd.socket"]);
        }
        if quiet(&["systemctl", "is-active", "--quiet", "gpsd.service"]) {
            quiet(&["systemctl", "stop", "gpsd.service"]);
        }
        if !quiet(&["systemctl", "is-active", "--quiet", "gpsd.socket"]) {
            quiet(&["systemctl", "start", "gpsd.socket"]);
        }
    }

    let stealth = ota.at("usr/bin/cz-stealth");
    if files::is_program(&stealth) {
        quiet(&[&stealth.to_string_lossy(), "apply"]);
    }
}

/// Example files for a user who does not have them yet. The user makes them, because root would
/// follow a link in the home folder to any other place.
fn add_payloads(ota: &Updater) {
    let home = ota.at("home/kali");
    let install = |args: &[&str], paths: &[PathBuf]| {
        let mut command = run::command(&["runuser", "-u", "kali", "--", "install", "-m"]);
        let _ = command.args(args).args(paths).status();
    };
    let mut folders = ["Apps", "isos", "payloads", "ir", "Recordings", "captures"].to_vec();
    folders.retain(|name| !home.join(name).is_dir());
    if !folders.is_empty() {
        let folders: Vec<_> = folders.iter().map(|name| home.join(name)).collect();
        install(&["755", "-d"], &folders);
    }
    for from in files::names_in(&ota.at("usr/share/czctl/payloads")) {
        let folder = match from.extension().and_then(|end| end.to_str()) {
            Some("duck") => "payloads",
            Some("ir") => "ir",
            _ => continue,
        };
        let to = home.join(folder).join(from.file_name().unwrap_or_default());
        if from.is_file() && !to.exists() {
            install(&["644"], &[from, to]);
        }
    }
}

fn restart_shell(ota: &Updater, is_shell_on: bool) {
    if !is_shell_on || ota.is_set("CZ_OTA_NO_RESTART") {
        return;
    }
    ota.pause(1);
    quiet(&["systemctl", "restart", SHELL]);
    // The old shell can end with the screen off.
    let backlight = ota.at(BACKLIGHT);
    let level = backlight.join("brightness");
    if backlight.is_dir() {
        let _ = fs::write(backlight.join("bl_power"), "0");
        if files::text(&level).trim() == "0" {
            let _ = fs::write(level, "60");
        }
    }
}

fn is_shell_healthy(ota: &Updater) -> bool {
    [3, 5].iter().all(|&seconds| {
        ota.pause(seconds);
        quiet(&["systemctl", "is-active", "--quiet", SHELL])
    })
}

fn restore_powerfail_snapshot(
    ota: &Updater,
    folder: &Path,
    changed_paths: &mut Vec<String>,
) -> Result {
    let manifest_path = folder.join(POWERFAIL_MANIFEST);
    if !manifest_path.is_file() {
        return Ok(());
    }
    let text = files::text(&manifest_path);
    let pf_dir = folder.join(POWERFAIL_DIR);
    let (uid, gid) = ota.expected_owner();
    let mut tracked_abi = None;

    for (idx, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<_> = line.split('\t').collect();
        if cols.len() == 2 && cols[0] == "abi" {
            tracked_abi = Some(cols[1].to_string());
            continue;
        }
        if cols.len() != 4 {
            return Err(Stop(
                1,
                format!("Corrupt powerfail rollback manifest at line {}", idx + 1),
            ));
        }
        let (state, mode_str, slot, rel) = (cols[0], cols[1], cols[2], cols[3]);
        if rel.is_empty() || rel.starts_with('/') || rel.split('/').any(|p| p == "..") {
            return Err(Stop(
                1,
                format!("Invalid path in powerfail rollback manifest: {rel}"),
            ));
        }
        let dest = ota.at(rel);
        match state {
            "present" => {
                let mode = u32::from_str_radix(mode_str, 8).map_err(|_| {
                    Stop(
                        1,
                        format!("Invalid mode in powerfail rollback manifest: {mode_str}"),
                    )
                })?;
                let src = pf_dir.join(slot);
                let data = fs::read(&src).map_err(at(&src))?;
                if let Some(parent) = dest.parent() {
                    files::make_dir(parent, 0o755).map_err(at(parent))?;
                }
                files::replace(&dest, &data, |file| {
                    let _ = fchown(file, Some(uid), Some(gid));
                    file.set_permissions(Permissions::from_mode(mode))
                })
                .map_err(at(&dest))?;
                changed_paths.push(rel.to_string());
            }
            "absent" => {
                if dest.symlink_metadata().is_ok() {
                    files::remove(&dest).map_err(at(&dest))?;
                    changed_paths.push(rel.to_string());
                }
            }
            _ => {
                return Err(Stop(
                    1,
                    format!("Unknown powerfail rollback state: {state}"),
                ));
            }
        }
    }

    if let Some(abi) = tracked_abi {
        let ko_rel = format!("usr/lib/modules/{abi}/extra/powerfail_suo.ko");
        if changed_paths.iter().any(|p| p == &ko_rel) && !ota.is_test && abi == ota.running_kernel()
        {
            quiet(&["modprobe", "-r", "powerfail_suo"]);
            if ota.at(&ko_rel).is_file() {
                quiet(&["modprobe", "powerfail_suo"]);
            }
        }
    }
    Ok(())
}

fn restore(ota: &Updater) -> Result {
    let Some(folder) = release::rollback_folder(ota) else {
        return Err(Stop(1, "No rollback archive found".into()));
    };
    let archive = folder.join("prev.tar.gz");
    let backup = ota.state("rollback-unpack");
    let _ = fs::remove_dir_all(&backup);
    fs::create_dir(&backup).map_err(at(&backup))?;
    if !extract(&archive, &backup, &[]).map_err(at(&archive))? {
        let _ = fs::remove_dir_all(&backup);
        return Err(Stop(1, format!("Cannot unpack {}", archive.display())));
    }

    if quiet(&[
        "systemctl",
        "is-active",
        "--quiet",
        "cz-powerfail-kmod.service",
    ]) {
        quiet(&["systemctl", "stop", "cz-powerfail-kmod.service"]);
        quiet(&["systemctl", "reset-failed", "cz-powerfail-kmod.service"]);
    }

    let is_new = |unit: &str| {
        let added = plan::read_list(&backup.join(ADDED));
        added.contains(&format!("etc/systemd/system/{unit}"))
    };
    if is_new("cz-desktop.service") {
        let units = [
            "cz-desktop-vnc.service",
            "cz-desktop.service",
            "cz-desktop-deps.service",
        ];
        quiet(&["systemctl", "stop", units[0], units[1], units[2]]);
    }
    let listener = "cz-mesh-listen.service";
    if is_new(listener)
        && quiet(&["systemctl", "is-active", "--quiet", listener])
        && !quiet(&["systemctl", "stop", listener])
    {
        return Err(Stop(1, "Cannot stop the Mesh listener".into()));
    }

    let persisted_plan = {
        let plan_path = folder.join(PLAN_FILE);
        match plan_path.is_file() {
            true => Some(plan::parse_mutations(&files::text(&plan_path))?),
            false => None,
        }
    };

    let mut changes = tree::restore(ota, &backup, persisted_plan.as_deref())?;
    restore_powerfail_snapshot(ota, &folder, &mut changes.paths)?;
    put_back_backlight_init(ota)?;

    let put_back = |name: &str, to: PathBuf| {
        let text = files::text(folder.join(name));
        match text.is_empty() {
            true => Ok(()),
            false => files::rewrite(&to, text.as_bytes(), 0o644).map_err(at(&to)),
        }
    };
    let release = put_back("prev.cz-release", ota.at(release::FILE));
    let list = put_back("prev.installed.list", ota.state(plan::LIST));
    // What the other migrations did is still in place, so they stay done. This one is needed
    // again, because the updater up to v0.13 replaces the edited files.
    let updater = ota.at("usr/bin/cz-ota");
    if !updater.is_symlink() && !files::text(&updater).contains("\nconffile_policy_py()") {
        let _ = fs::remove_file(ota.state("migrations/v014-conffile-rescue.done"));
    }
    let _ = fs::remove_file(ota.state(SETUP_FAILED));
    let _ = fs::remove_file(ota.state(RELOAD_NOTES));
    let done = release.and(list);
    if done.is_ok() {
        let _ = fs::remove_dir_all(&backup);
        let _ = fs::remove_dir_all(folder.join(POWERFAIL_DIR));
        for name in [
            "prev.tar.gz",
            "prev.cz-release",
            "prev.installed.list",
            PLAN_FILE,
            ADDED,
            MASKED_UNITS,
            CHANGED_PATHS,
        ] {
            let _ = fs::remove_file(folder.join(name));
        }
    }
    tree::sync_checked(&folder)?;
    reload_system(ota, &changes.paths);
    done
}

/// Our update replaced two files of the installer that start Python with one start of `cz-sys`.
/// A release without `cz-sys` needs them again.
fn put_back_backlight_init(ota: &Updater) -> Result {
    let saved = ota.state("migrations/backlight-init");
    if !saved.is_dir() || ota.at("usr/bin/cz-sys").exists() {
        return Ok(());
    }
    for (name, folder) in [
        (
            "10-m5ioe1-backlight.conf",
            "etc/systemd/system/czctl.service.d",
        ),
        ("m5ioe1-bl-init.py", "usr/lib/czctl"),
    ] {
        let from = saved.join(name);
        let to = ota.at(folder).join(name);
        let contents = fs::read(&from).map_err(at(&from))?;
        files::rewrite(&to, &contents, 0o644).map_err(at(&to))?;
    }
    fs::remove_dir_all(&saved).map_err(at(&saved))
}

fn reload_system(ota: &Updater, changed_paths: &[String]) {
    for abi in plan::touched_kmod_abis(changed_paths) {
        if ota.at(&format!("usr/lib/modules/{abi}")).is_dir() {
            quiet(&["depmod", "-a", &abi]);
        }
    }
    if plan::touches_udev(changed_paths) {
        quiet(&["udevadm", "control", "--reload-rules"]);
    }
    let units = ota.at(UNITS);
    let unit = |name: &str| units.join(name);
    let mut units_changed = plan::touches_units(changed_paths);
    // An old unit cannot start this early.
    let early = unit("sysinit.target.wants/czctl.service");
    let text = files::text(unit(SHELL));
    if early.is_symlink() && !text.lines().any(|line| line == "DefaultDependencies=no") {
        let _ = fs::remove_file(early);
        units_changed = true;
    }
    if units_changed {
        quiet(&["systemctl", "daemon-reload"]);
    }
    // The desktop of a release before Sway.
    let lightdm = "/lib/systemd/system/lightdm.service";
    if !unit("cz-desktop.service").is_file()
        && unit("lightdm.service.d/hdmi-on-demand.conf").is_file()
        && ota.at(lightdm).is_file()
    {
        let _ = link(lightdm, &unit("display-manager.service"));
        quiet(&["systemctl", "enable", "lightdm.service"]);
    }

    // The scripts of older releases use iptables. They would leave the nftables rules on.
    let stealth = ota.at("usr/bin/cz-stealth");
    let uses_iptables = !stealth.is_symlink();
    let has_sharing = || quiet(&["nft", "list", "table", "inet", "cz_share"]);
    if uses_iptables && has_sharing() {
        quiet(&[&ota.at("usr/bin/cz-share").to_string_lossy(), "off"]);
        quiet(&["nft", "delete", "table", "inet", "cz_share"]);
    }
    let stealth = match files::is_program(&stealth) {
        true => stealth,
        false => ota.at("usr/local/bin/cz-stealth"),
    };
    if files::is_program(&stealth) {
        quiet(&[&stealth.to_string_lossy(), "apply"]);
    }
    if uses_iptables {
        quiet(&["nft", "delete", "table", "inet", "cz_stealth"]);
    }
}
