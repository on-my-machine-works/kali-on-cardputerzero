//! The name in the first word of the command line chooses the tool, and nothing else does.

use std::os::unix::fs::{symlink, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Output};

const PROGRAM: &str = env!("CARGO_BIN_EXE_cz-sys");
const USAGE: &str = "Usage: cz-sys vault ...";
const VAULT: &str = "cz-vault - Keep ~/captures";
const TUNNEL: &str = "cz-tunnel - Scenes for proxies";

fn links(test: &str) -> PathBuf {
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let folder = folder.join(format!("names-{test}-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    for name in ["cz-vault", "cz-tunnel", "cz-other"] {
        symlink(PROGRAM, folder.join(name)).unwrap();
    }
    folder
}

fn run(cmd: &mut Command) -> (i32, String, String) {
    let Output {
        status,
        stdout,
        stderr,
    } = cmd.output().unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (status.code().unwrap(), text(stdout), text(stderr))
}

#[test]
fn a_link_starts_its_own_tool() {
    let folder = links("start");
    for (name, want) in [("cz-vault", VAULT), ("cz-tunnel", TUNNEL)] {
        let (code, out, err) = run(Command::new(folder.join(name)).arg("--help"));
        assert!(
            code == 0 && out.starts_with(want) && err.is_empty(),
            "{name}: {out}{err}"
        );
        // `sudo` allows some arguments for each name, so an argument must not change the tool.
        for argument in ["vault", "tunnel"] {
            let (code, out, err) = run(Command::new(folder.join(name)).args([argument, "--help"]));
            let own = err.starts_with(&format!("{name}: ")) || err.contains(want);
            assert!(
                code != 0 && out.is_empty() && own,
                "{name} {argument}: {out}{err}"
            );
        }
    }
    let (code, out, err) = run(Command::new(folder.join("cz-other")).arg("--json"));
    assert!((code, out.as_str()) == (2, "") && err.starts_with(USAGE));
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn cz_sys_takes_the_tool_from_its_first_argument() {
    let run = |args: &[&str]| run(Command::new(PROGRAM).args(args));
    assert!(run(&["vault", "--help"]).1.starts_with(VAULT));
    assert!(run(&["tunnel", "--help"]).1.starts_with(TUNNEL));
    assert!(run(&["--help"]).1.starts_with(USAGE));
    for args in [&[][..], &["cz-vault", "--help"], &["lock", "--force"]] {
        let (code, out, err) = run(args);
        assert!(
            (code, out.as_str()) == (2, "") && err.starts_with(USAGE),
            "{args:?}: {code} {out}{err}"
        );
    }
}

#[test]
fn a_start_without_a_name_changes_nothing() {
    let (code, out, err) = run(Command::new(PROGRAM).arg0(""));
    assert!((code, out.as_str()) == (2, "") && err.starts_with(USAGE));
}

/// `sudo` has a rule for `/usr/bin/cz-tunnel` and none for `cz-sys`, which is the file that runs.
#[test]
fn cz_tunnel_asks_sudo_for_its_own_path() {
    // SAFETY: `geteuid` has no arguments and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let folder = links("sudo");
    let sudo = folder.join("sudo");
    std::fs::write(&sudo, "#!/bin/sh\necho \"$@\"\n").unwrap();
    std::fs::set_permissions(&sudo, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut cmd = Command::new(folder.join("cz-tunnel"));
    cmd.env_clear().env("PATH", &folder);
    let (code, out, err) = run(cmd.args(["down", "--keep-killswitch"]));
    let want = "/usr/bin/cz-tunnel down --keep-killswitch\n";
    assert_eq!((code, out.as_str(), err.as_str()), (0, want, ""));
    std::fs::remove_dir_all(folder).unwrap();
}
