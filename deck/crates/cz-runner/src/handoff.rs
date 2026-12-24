//! Runs a program in cz-term from an app.
//!
//! The panel has one owner, so the app asks `czctl` over `$FLIPCTL_SOCKET` to open a small
//! `.fap.sh` that names cz-term and the program. `czctl` runs what that file says, so the file
//! goes in a folder that only the user can write to.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

/// A program to show in cz-term.
#[derive(Copy, Clone, Debug)]
pub struct TermJob<'a> {
    /// The folder of the app under `/run/user/<uid>`.
    pub app: &'a str,
    /// The name of the `.fap.sh`, without the suffix.
    pub file: &'a str,
    /// What the app switcher shows.
    pub title: &'a str,
    pub argv: &'a [&'a str],
}

/// The program that `env_override` names, else the first candidate, else `name` in `$PATH`.
/// `none` in the variable means that it is not installed.
pub fn find_executable(env_override: &str, candidates: &[&str], name: &str) -> Option<PathBuf> {
    if let Ok(raw) = std::env::var(env_override) {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "none" {
            return None;
        }
        let p = PathBuf::from(trimmed);
        return p.is_file().then_some(p);
    }
    for cand in candidates {
        let p = PathBuf::from(cand);
        if p.is_file() {
            return Some(p);
        }
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

/// `czctl` reads the arguments from a list of plain strings: it knows no escapes, and the first
/// bracket ends the list.
fn is_plain(arg: &str) -> bool {
    !arg.is_empty()
        && arg.len() <= 512 // not-a-panel-dimension
        && !arg
            .chars()
            .any(|c| c.is_control() || matches!(c, '"' | '\'' | '\\' | '[' | ']'))
}

/// An absolute path that a `.fap.sh` can name.
pub fn is_safe_exec_path(path: &Path) -> bool {
    path.is_absolute() && path.to_str().is_some_and(is_plain)
}

/// The `.fap.sh` that `czctl` opens to show `job` in cz-term.
pub fn launcher_script(term: &Path, job: &TermJob) -> Result<String, String> {
    if !is_safe_exec_path(term) || !is_plain(job.title) || !job.argv.iter().all(|a| is_plain(a)) {
        return Err("invalid launcher arguments".into());
    }
    let term = term.display();
    let args: String = job.argv.iter().map(|a| format!(", \"{a}\"")).collect();
    let words: String = job.argv.iter().map(|a| format!(" '{a}'")).collect();
    Ok(format!(
        "#!/bin/sh\n\
# /// flipctl\n\
# name = \"{}\"\n\
# runtime = \"\"\n\
# fbdev = \"{term}\"\n\
# fbdev_args = [\"--\"{args}]\n\
# ///\n\
exec '{term}' --{words}\n",
        job.title
    ))
}

fn verify_private_dir(path: &Path, expected_uid: u32) -> Result<(), String> {
    let meta =
        fs::symlink_metadata(path).map_err(|e| format!("handoff stat {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err("handoff runtime path is not a directory".into());
    }
    if meta.uid() != expected_uid {
        return Err("handoff runtime dir owner mismatch".into());
    }
    if (meta.mode() & 0o077) != 0 {
        return Err("handoff runtime dir must be mode 0700".into());
    }
    Ok(())
}

/// Writes the script of `job` under `runtime_root`, which must be the user's own and private.
pub fn write_script_in(
    runtime_root: &Path,
    expected_uid: u32,
    term: &Path,
    job: &TermJob,
) -> Result<PathBuf, String> {
    if !runtime_root.is_absolute()
        || runtime_root == Path::new("/tmp")
        || runtime_root.starts_with("/var/tmp")
    {
        return Err("refusing unprotected handoff runtime path".into());
    }
    let content = launcher_script(term, job)?;
    verify_private_dir(runtime_root, expected_uid)?;

    let dir = runtime_root.join(job.app);
    if !dir.exists() {
        DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(|e| format!("handoff dir: {e}"))?;
    }
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("handoff dir chmod: {e}"))?;
    verify_private_dir(&dir, expected_uid)?;

    let tmp_path = dir.join(format!(".{}.{}.fap.sh", job.file, std::process::id()));
    let _ = fs::remove_file(&tmp_path);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&tmp_path)
        .map_err(|e| format!("handoff script open: {e}"))?;
    let written = file
        .write_all(content.as_bytes())
        .and_then(|()| file.set_permissions(fs::Permissions::from_mode(0o700)));
    drop(file);
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("handoff script write: {e}"));
    }

    let script_path = dir.join(format!("{}.fap.sh", job.file));
    if fs::symlink_metadata(&script_path).is_ok_and(|m| m.file_type().is_symlink()) {
        let _ = fs::remove_file(&tmp_path);
        return Err("refusing symlinked handoff script".into());
    }
    fs::rename(&tmp_path, &script_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("handoff script commit: {e}")
    })?;
    Ok(script_path)
}

/// Shows `job` in cz-term. `true` when `czctl` opens it on the panel, `false` when no `czctl`
/// runs and cz-term was started directly.
pub fn open_in_term(term: &Path, job: &TermJob) -> Result<bool, String> {
    let Some(sock_path) = std::env::var_os("FLIPCTL_SOCKET").filter(|s| !s.is_empty()) else {
        launcher_script(term, job)?;
        Command::new(term)
            .arg("--")
            .args(job.argv)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("cz-term launch: {e}"))?;
        return Ok(false);
    };
    // SAFETY: `getuid` has no preconditions.
    let uid = unsafe { libc::getuid() };
    let runtime_root = PathBuf::from(format!("/run/user/{uid}"));
    let script_path = write_script_in(&runtime_root, uid, term, job)?;
    crate::register_temp(script_path.clone());

    let mut stream = UnixStream::connect(&sock_path).map_err(|e| format!("czctl sock: {e}"))?;
    stream
        .write_all(format!("open {}\n", script_path.display()).as_bytes())
        .map_err(|e| format!("czctl send: {e}"))?;
    // Not on the UI thread: czctl answers only after the app ends.
    thread::spawn(move || {
        let mut reply = [0u8; 128];
        let _ = stream.read(&mut reply);
    });
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TERM: &str = "/usr/bin/cz-term";

    fn job<'a>(argv: &'a [&'a str]) -> TermJob<'a> {
        TermJob {
            app: "cz-test",
            file: "job",
            title: "A job",
            argv,
        }
    }

    #[test]
    fn the_script_names_the_terminal_and_the_program() {
        let script =
            launcher_script(Path::new(TERM), &job(&["/bin/sh", "-c", "id; read -r _"])).unwrap();
        assert!(
            script.contains("# fbdev = \"/usr/bin/cz-term\"\n"),
            "{script}"
        );
        assert!(
            script.contains("# fbdev_args = [\"--\", \"/bin/sh\", \"-c\", \"id; read -r _\"]\n"),
            "{script}"
        );
        assert!(
            script.ends_with("exec '/usr/bin/cz-term' -- '/bin/sh' '-c' 'id; read -r _'\n"),
            "{script}"
        );
    }

    #[test]
    fn text_that_could_leave_its_quotes_is_refused() {
        for bad in ["", "a\"b", "a'b", "a\\b", "a]b", "[a", "a\nb"] {
            assert!(
                launcher_script(Path::new(TERM), &job(&["/bin/sh", bad])).is_err(),
                "{bad:?}"
            );
        }
        assert!(launcher_script(Path::new("cz-term"), &job(&["/bin/sh"])).is_err());
    }

    #[test]
    fn the_script_goes_only_in_a_private_folder() {
        // SAFETY: `getuid` has no preconditions.
        let uid = unsafe { libc::getuid() };
        let term = Path::new(TERM);
        let job = job(&["/bin/true"]);
        for bad in ["/tmp", "/var/tmp", "/var/tmp/x", "run"] {
            assert!(
                write_script_in(Path::new(bad), uid, term, &job).is_err(),
                "{bad}"
            );
        }

        let base = std::env::temp_dir().join(format!("cz-handoff-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        fs::set_permissions(&base, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            write_script_in(&base, uid, term, &job).is_err(),
            "others can read it"
        );

        fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            write_script_in(&base, uid + 1, term, &job).is_err(),
            "someone else's"
        );
        let script = write_script_in(&base, uid, term, &job).unwrap();
        assert_eq!(script, base.join("cz-test/job.fap.sh"));
        let mode = |p: &Path| fs::symlink_metadata(p).unwrap().mode() & 0o777;
        assert_eq!((mode(&base.join("cz-test")), mode(&script)), (0o700, 0o700));

        fs::remove_file(&script).unwrap();
        std::os::unix::fs::symlink("/dev/null", &script).unwrap();
        assert!(write_script_in(&base, uid, term, &job).is_err(), "a link");
        let _ = fs::remove_dir_all(&base);
    }
}
