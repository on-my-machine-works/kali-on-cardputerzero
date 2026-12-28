//! The signed releases on GitHub. Each release has an archive and a small manifest about it.

use std::collections::BTreeSet;
use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::Duration;

use cz_os::{child, files, out, run, users};
use serde_json::{Map, Value};

use crate::{at, Result, Stop, Updater};

const USER_AGENT: &str = "cz-ota/1.0 (CardputerZero)";
/// How many requests and checks run at the same time.
const AT_ONCE: usize = 4;
const INDEX: &str = "assets.json";

pub struct Offer {
    pub build: i64,
    pub manifest: Value,
}

impl Offer {
    fn read(path: &Path) -> Option<Offer> {
        let manifest: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        let build = number(&manifest, "build_num")?;
        Some(Offer { build, manifest })
    }

    pub fn text(&self, key: &str) -> &str {
        self.manifest[key].as_str().unwrap_or_default()
    }

    pub fn size(&self) -> u64 {
        let size = number(&self.manifest, "size_bytes");
        size.and_then(|size| size.try_into().ok()).unwrap_or(0)
    }

    pub fn branch(&self) -> &str {
        match (self.text("branch"), self.text("channel")) {
            ("", "nightly") => "dev",
            ("", _) => "release",
            (branch, _) => branch,
        }
    }
}

pub fn number(manifest: &Value, key: &str) -> Option<i64> {
    let value = &manifest[key];
    value
        .as_i64()
        .or_else(|| value.as_str()?.trim().parse().ok())
}

struct Source {
    url: String,
    signature: Option<String>,
    /// Names the uploaded files, so a file that is uploaded again gets a new one. `None` when the
    /// server did not say.
    key: Option<String>,
}

fn check(ota: &Updater, manifest: &Path, signature: &Path) -> Option<Child> {
    let mut openssl = run::command(&["openssl", "pkeyutl", "-verify", "-pubin", "-rawin"]);
    openssl.arg("-inkey").arg(ota.public_key());
    openssl
        .arg("-sigfile")
        .arg(signature)
        .arg("-in")
        .arg(manifest);
    openssl
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()
}

fn has_passed(check: Option<Child>) -> bool {
    check.is_some_and(|mut openssl| openssl.wait().is_ok_and(|code| code.success()))
}

/// Reads the manifests that may be used, and keeps their numbers. The cache is only where they
/// come from, so each one is checked every time.
fn verified(ota: &Updater, manifests: Vec<(usize, PathBuf)>) -> Vec<(usize, PathBuf, Offer)> {
    let mut offers = Vec::new();
    for some in manifests.chunks(AT_ONCE) {
        let checks = some.iter().map(|(_, path)| {
            let signature = signature_of(path);
            let is_there = fs::metadata(&signature).is_ok_and(|meta| meta.len() > 0);
            is_there.then(|| check(ota, path, &signature))
        });
        let checks: Vec<_> = checks.collect();
        for ((n, path), check) in some.iter().zip(checks) {
            let is_allowed = check.map_or(ota.allows_unsigned(), has_passed);
            if let Some(offer) = is_allowed.then(|| Offer::read(path)).flatten() {
                offers.push((*n, path.clone(), offer));
            }
        }
    }
    offers
}

pub fn signature_of(manifest: &Path) -> PathBuf {
    let mut name = manifest.as_os_str().to_owned();
    name.push(".sig");
    name.into()
}

pub fn check_signature(ota: &Updater, manifest: &Path, signature: &Path, unsigned: bool) -> Result {
    let shown = manifest.display();
    if !fs::metadata(signature).is_ok_and(|meta| meta.is_file() && meta.len() > 0) {
        return match unsigned || ota.allows_unsigned() {
            true => Ok(()),
            false => Err(Stop(
                1,
                format!("Missing Ed25519 signature (.sig) for {shown}"),
            )),
        };
    }
    let key = ota.public_key();
    if !key.is_file() {
        return Err(Stop(
            1,
            format!("OTA public key missing at {}", key.display()),
        ));
    }
    match has_passed(check(ota, manifest, signature)) {
        true => Ok(()),
        false => Err(Stop(
            1,
            format!("Ed25519 signature verification FAILED for {shown}"),
        )),
    }
}

pub fn cache(ota: &Updater) -> PathBuf {
    let folder = ota.at("var/cache/cz-ota");
    if users::euid() == 0 || is_writable(&folder) {
        return folder.join("manifests");
    }
    let given = |key| std::env::var_os(key).filter(|value| !value.is_empty());
    let home = || PathBuf::from(given("HOME").unwrap_or("/tmp".into())).join(".cache");
    let cache = given("XDG_CACHE_HOME").map_or_else(home, PathBuf::from);
    cache.join("cz-ota/manifests")
}

fn is_writable(folder: &Path) -> bool {
    let path = CString::new(folder.as_os_str().as_bytes()).unwrap_or_default();
    // SAFETY: a string that ends with NUL.
    unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 }
}

fn curl() -> std::process::Command {
    let mut curl = run::command(&["curl", "-fsSL", "--globoff", "-A", USER_AGENT]);
    curl.args([
        "--connect-timeout",
        "12",
        "--speed-limit",
        "1",
        "--speed-time",
        "12",
    ]);
    curl.stderr(Stdio::piped());
    curl
}

fn reason(errors: &[u8]) -> String {
    let text = String::from_utf8_lossy(errors);
    let last = text.lines().rev().find(|line| !line.trim().is_empty());
    last.unwrap_or("curl does not work").trim().to_string()
}

/// The newest releases, or only the latest one when the list cannot be read. The number of
/// requests to the list is limited.
fn sources(repo: &str) -> Vec<Source> {
    let list = format!("https://api.github.com/repos/{repo}/releases?per_page=10");
    let mut curl = curl();
    curl.args(["-H", "Accept: application/vnd.github+json", "--url", &list]);
    let answer = curl.output().ok().filter(|done| done.status.success());
    let releases = answer.and_then(|done| serde_json::from_slice::<Value>(&done.stdout).ok());
    let Some(Value::Array(releases)) = releases else {
        let url = format!("https://github.com/{repo}/releases/latest/download/ota-manifest.json");
        return vec![Source {
            signature: Some(format!("{url}.sig")),
            url,
            key: None,
        }];
    };
    let releases = releases.iter().filter(|release| release["draft"] != true);
    releases
        .filter_map(|release| source(&release["assets"]))
        .collect()
}

fn source(assets: &Value) -> Option<Source> {
    let asset = |name: &str| {
        let mut all = assets.as_array()?.iter();
        all.find(|asset| asset["name"] == name)
    };
    let url = |asset: &Value| Some(asset["browser_download_url"].as_str()?.to_string());
    let key = |asset: &Value| format!("{}@{}", asset["id"], asset["updated_at"]).replace('"', "");
    let manifest = asset("ota-manifest.json")?;
    let signature = asset("ota-manifest.json.sig");
    let keys: Vec<_> = [Some(manifest), signature]
        .into_iter()
        .flatten()
        .map(key)
        .collect();
    Some(Source {
        url: url(manifest)?,
        signature: signature.and_then(url),
        key: Some(keys.join("-")),
    })
}

/// The newest one is the first.
pub fn offers(ota: &Updater) -> Result<Vec<Offer>> {
    let cache = cache(ota);
    files::make_dir(&cache, 0o755).map_err(at(&cache))?;
    let fresh = cache.join(format!(".new.{}", std::process::id()));
    let _ = fs::remove_dir_all(&fresh);
    fs::create_dir(&fresh).map_err(at(&fresh))?;
    let found = collect(ota, &cache, &fresh);
    let _ = fs::remove_dir_all(&fresh);
    let mut offers = found?;
    offers.sort_by_key(|offer| -offer.build);
    Ok(offers)
}

fn collect(ota: &Updater, cache: &Path, fresh: &Path) -> Result<Vec<Offer>> {
    let given = ota.setting("CZ_OTA_MANIFEST_URL").unwrap_or_default();
    let given: Vec<_> = given
        .split(',')
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .collect();
    let sources: Vec<_> = match given.is_empty() {
        true => sources(&ota.repo()),
        false => given
            .iter()
            .map(|url| Source {
                url: url.to_string(),
                signature: Some(format!("{url}.sig")),
                key: None,
            })
            .collect(),
    };

    let mut index: Map<String, Value> =
        serde_json::from_str(&files::text(cache.join(INDEX))).unwrap_or_default();
    let mut offers: Vec<Option<Offer>> = Vec::new();
    offers.resize_with(sources.len(), || None);
    let cached = sources.iter().enumerate().filter_map(|(n, source)| {
        let name = index.get(source.key.as_ref()?)?.as_str()?;
        Some((n, cache.join(Path::new(name).file_name()?)))
    });
    for (n, _, offer) in verified(ota, cached.collect()) {
        offers[n] = Some(offer);
    }

    let missing = (0..sources.len()).filter(|&n| offers[n].is_none());
    let missing: Vec<_> = missing
        .map(|n| (n, fresh.join(format!("{n}.json"))))
        .collect();
    if !missing.is_empty() {
        let mut curl = curl();
        curl.args(["--remove-on-error", "--parallel", "--parallel-max", "6"]);
        for (n, path) in &missing {
            curl.arg("--output")
                .arg(path)
                .args(["--url", &sources[*n].url]);
            if let Some(url) = &sources[*n].signature {
                curl.arg("--output")
                    .arg(signature_of(path))
                    .args(["--url", url]);
            }
        }
        let errors = curl.output().map(|done| done.stderr).unwrap_or_default();
        if !given.is_empty() && !missing.iter().all(|(_, path)| path.is_file()) {
            return Err(Stop(
                1,
                format!("Failed to query update server: {}", reason(&errors)),
            ));
        }
    }
    for (n, path, offer) in verified(ota, missing) {
        let name = format!("{}.json", offer.build);
        let to = cache.join(&name);
        fs::rename(&path, &to).map_err(at(&to))?;
        if fs::rename(signature_of(&path), signature_of(&to)).is_err() {
            files::remove(&signature_of(&to))?;
        }
        if let Some(key) = &sources[n].key {
            index.insert(key.clone(), Value::from(name));
        }
        offers[n] = Some(offer);
    }
    let offers: Vec<_> = offers.into_iter().flatten().collect();
    if given.is_empty() {
        tidy(cache, &sources, &mut index, &offers);
    }
    Ok(offers)
}

/// A list names every release that there is, so what it does not name is gone from the server.
/// Without a list there is only the latest release.
fn tidy(cache: &Path, sources: &[Source], index: &mut Map<String, Value>, offers: &[Offer]) {
    let keys: Option<BTreeSet<_>> = sources.iter().map(|source| source.key.as_ref()).collect();
    if let Some(keys) = keys.filter(|keys| !keys.is_empty()) {
        index.retain(|key, _| keys.contains(key));
        let used = |name: &str| {
            let build = name
                .strip_suffix(".json")
                .and_then(|build| build.parse().ok());
            name == INDEX
                || index.values().any(|value| value == name)
                || offers.iter().any(|offer| Some(offer.build) == build)
        };
        for path in files::names_in(cache) {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let name = name.strip_suffix(".sig").unwrap_or(&name);
            if name.ends_with(".json") && !used(name) {
                let _ = fs::remove_file(&path);
            }
        }
    }
    let index = Value::Object(std::mem::take(index)).to_string();
    let _ = files::rewrite(&cache.join(INDEX), index.as_bytes(), 0o644);
}

pub enum Choice<'a> {
    Install(&'a Offer),
    UpToDate,
    NotFound,
}

/// `wanted` is a version or a build number. Without it, the newest one is taken.
pub fn choose<'a>(
    offers: &'a [Offer],
    wanted: &str,
    installed: i64,
    is_forced: bool,
) -> Choice<'a> {
    let is_wanted = |offer: &&Offer| {
        wanted.is_empty() || offer.build.to_string() == wanted || offer.text("version") == wanted
    };
    match offers.iter().find(is_wanted) {
        None => Choice::NotFound,
        Some(offer) if !is_forced && offer.build <= installed => Choice::UpToDate,
        Some(offer) => Choice::Install(offer),
    }
}

/// `tell` gets the percent of the whole update, and the megabytes.
pub fn download(url: &str, size: u64, to: &Path, tell: impl Fn(u64, &str)) -> Result {
    const MB: u64 = 1 << 20;
    let mut part = to.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    files::remove(&part).map_err(at(&part))?;
    let mut curl = run::command(&["curl", "-fsSL", "--globoff", "--connect-timeout", "15"]);
    // A server that stops in the middle must not block the updates for ever.
    curl.args(["--speed-limit", "1", "--speed-time", "60"]);
    curl.arg("--output").arg(&part).args(["--url", url]);
    let failed = || Stop(1, format!("Download failed from {url}"));
    let mut running = curl.spawn().map_err(|_| failed())?;
    let code = loop {
        let every = Some(Duration::from_millis(300));
        let code = child::wait(&mut running, &mut Default::default(), every);
        if let Some(code) = code.map_err(|_| failed())? {
            break code;
        }
        if let (Ok(now), true) = (fs::metadata(&part), size > 0) {
            let percent = (10 + now.len() * 55 / size).min(65);
            tell(
                percent,
                &format!("{} / {} MB", now.len() / MB, size.div_ceil(MB)),
            );
        }
    };
    if code != 0 {
        let _ = fs::remove_file(&part);
        return Err(failed());
    }
    fs::rename(&part, to).map_err(at(to))
}

pub fn tell_panel(offers: &[Offer], installed: i64, with_old: bool) {
    for offer in offers {
        let build = offer.build;
        if !with_old && build <= installed {
            continue;
        }
        let version = match offer.text("version") {
            "" => build.to_string(),
            version => version.to_string(),
        };
        let commit = match crate::release::short(offer.text("commit")) {
            "" => String::new(),
            commit => format!(" ({commit})"),
        };
        let (branch, size) = (offer.branch(), offer.size());
        out::line(format!(
            "build {build} {branch} {size} Kali {version}{commit}"
        ));
        for note in crate::notes::of(offer)
            .take(12)
            .map(crate::notes::for_panel)
        {
            if !note.is_empty() {
                out::line(format!("note {build} {note}"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn offer(manifest: Value) -> Offer {
        let build = number(&manifest, "build_num").unwrap();
        Offer { build, manifest }
    }

    #[test]
    fn an_older_release_needs_force() {
        let offers =
            [30, 20, 10].map(|n| offer(json!({"build_num": n, "version": format!("v{n}")})));
        let chosen =
            |wanted, installed, is_forced| match choose(&offers, wanted, installed, is_forced) {
                Choice::Install(offer) => offer.build,
                Choice::UpToDate => 0,
                Choice::NotFound => -1,
            };
        assert_eq!(
            [
                chosen("", 20, false),
                chosen("", 30, false),
                chosen("", 30, true)
            ],
            [30, 0, 30]
        );
        assert_eq!(
            [chosen("v20", 10, false), chosen("20", 10, false)],
            [20, 20]
        );
        assert_eq!([chosen("v10", 20, false), chosen("v10", 20, true)], [0, 10]);
        assert_eq!([chosen("v4", 1, true), chosen("--x", 1, true)], [-1, -1]);
        assert!(matches!(choose(&[], "", 1, true), Choice::NotFound));
    }

    #[test]
    fn a_key_changes_with_each_upload() {
        let asset = |name: &str, id: u32| {
            json!({"name": name, "id": id, "updated_at": "2026-12-01T00:00:00Z",
                "browser_download_url": format!("https://h/{name}")})
        };
        let found = source(&json!([
            asset("other", 1),
            asset("ota-manifest.json", 2),
            asset("ota-manifest.json.sig", 3)
        ]));
        let found = found.unwrap();
        assert_eq!(found.url, "https://h/ota-manifest.json");
        assert_eq!(found.signature.unwrap(), "https://h/ota-manifest.json.sig");
        assert_eq!(
            found.key.unwrap(),
            "2@2026-12-01T00:00:00Z-3@2026-12-01T00:00:00Z"
        );
        let found = source(&json!([asset("ota-manifest.json", 2)])).unwrap();
        assert!(found.signature.is_none());
        assert_eq!(found.key.unwrap(), "2@2026-12-01T00:00:00Z");
        assert!(source(&json!([asset("other", 1)])).is_none() && source(&json!(null)).is_none());
    }

    #[test]
    fn a_manifest_without_a_branch_has_the_one_of_its_channel() {
        let branch = |manifest| offer(manifest).branch().to_string();
        assert_eq!(branch(json!({"build_num": "7", "branch": "x"})), "x");
        assert_eq!(branch(json!({"build_num": 7, "channel": "nightly"})), "dev");
        assert_eq!(branch(json!({"build_num": 7, "size_bytes": -1})), "release");
        assert_eq!(offer(json!({"build_num": 7, "size_bytes": -1})).size(), 0);
    }
}
