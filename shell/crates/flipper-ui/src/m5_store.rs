//! The apps in the official CardputerZero AppStore, read from its registry.
//!
//! The AppStore program has commands for this, but they do not suit a page that is
//! waiting: a summary takes most of a minute on the device, and an install only knows
//! the apps from the last time the AppStore itself was opened. So the registry is read
//! here, and a package goes in through apt, as the rest of the shell does it. The
//! AppStore asks dpkg what is installed, so the two agree.

use crate::admin::Action;
use crate::catalogue::Unavailable;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The two places the registry is published, with the same apps in both. The first is
/// where `cardputerzero.github.io/generated/registry.json` redirects to. That redirect
/// goes through plain HTTP, and this file holds the checksums of packages that are
/// installed as root, so it is asked for by its HTTPS address.
const GLOBAL: &str = "https://cardputer.cc/generated/registry.json";
const CHINA: &str =
    "https://cardputer-zero-repo.oss-cn-shenzhen.aliyuncs.com/packages/cn/registry.json";

/// How long a list is good for. Opening the page again, or installing from it, then
/// costs no second download of half a megabyte.
const FRESH: Duration = Duration::from_secs(600);

static LIST: Mutex<Option<(Instant, Vec<Offer>)>> = Mutex::new(None);

/// One app in the registry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Offer {
    package: String,
    title: String,
    summary: String,
    author: String,
    version: String,
    code: String,
    categories: Vec<String>,
    /// What the author says it uses, such as `network` or `background_service`.
    uses: Vec<String>,
    icon: String,
    source: String,
    url: String,
    sha256: String,
    size: u64,
}

/// A web address the page may link to or load, or nothing.
fn https(v: &Value) -> String {
    v.as_str().filter(|s| s.starts_with("https://")).unwrap_or_default().to_string()
}

/// One entry, or nothing when it cannot be installed safely: a package name that is
/// not one, no HTTPS download, or no checksum to hold the download to.
fn offer(app: &Value) -> Option<Offer> {
    let text = |v: &Value| v.as_str().unwrap_or_default().trim().to_string();
    let download = &app["download"];
    let package = text(&download["package"]);
    let sha256 = text(&download["sha256"]);
    let url = https(&download["url"]);
    let sound = crate::app::valid_deb_name(&package)
        && sha256.len() == 64
        && sha256.bytes().all(|b| b.is_ascii_hexdigit())
        && !url.is_empty()
        && download["type"] == "deb"
        && app["review"]["status"] == "approved";
    // This installs Kali Cyberdeck on the stock system. It is of no use here.
    if !sound || package == "kali-cyberdeck-installer" {
        return None;
    }
    let title = text(&app["title"]);
    Some(Offer {
        title: if title.is_empty() { package.clone() } else { title },
        package,
        summary: text(&app["summary"]),
        author: text(&app["author"]["display_name"]),
        version: text(&app["version"]),
        code: text(&app["share_code"]),
        categories: app["categories"].as_array().into_iter().flatten().map(text).collect(),
        uses: app["permissions"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, on)| **on == Value::Bool(true))
            .map(|(name, _)| match name.as_str() {
                "imu" => "motion sensor".to_string(),
                name => name.replace('_', " "),
            })
            .collect(),
        icon: https(&app["icon"]),
        source: https(&app["source_repo"]),
        url,
        sha256,
        size: download["size"].as_u64().unwrap_or(0),
    })
}

fn parse(src: &str) -> Vec<Offer> {
    let Ok(registry) = serde_json::from_str::<Value>(src) else { return Vec::new() };
    let mut apps: Vec<Offer> =
        registry["apps"].as_array().into_iter().flatten().filter_map(offer).collect();
    apps.sort_by_key(|a| a.title.to_lowercase());
    apps
}

/// The registries in the order to try them, by the AppStore's own rule: what was
/// chosen in its settings, or else the mirror in China for a Chinese time zone.
fn mirrors(settings: &str, zone: &str) -> [&'static str; 2] {
    let region = serde_json::from_str::<Value>(settings)
        .ok()
        .and_then(|v| v["region"].as_str().map(str::to_ascii_lowercase))
        .unwrap_or_default();
    let china = match region.as_str() {
        "cn" => true,
        "default" => false,
        _ => matches!(
            zone,
            "Asia/Shanghai"
                | "Asia/Chongqing"
                | "Asia/Harbin"
                | "Asia/Urumqi"
                | "Asia/Kashgar"
                | "Asia/Hong_Kong"
                | "Asia/Macau"
                | "PRC"
        ),
    };
    if china {
        [CHINA, GLOBAL]
    } else {
        [GLOBAL, CHINA]
    }
}

/// Fetch a registry over HTTPS only, redirects included.
fn get(url: &str) -> Option<String> {
    let out = Command::new("curl")
        .args(["-fsSL", "--compressed", "--proto", "=https", "--connect-timeout", "8"])
        .args(["--max-time", "40", "--max-filesize", "33554432", "--", url])
        .output()
        .ok()?;
    out.status.success().then(|| String::from_utf8(out.stdout).ok())?
}

fn offers() -> Result<Vec<Offer>, Unavailable> {
    let mut list = LIST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, apps)) = list.as_ref() {
        if at.elapsed() < FRESH {
            return Ok(apps.clone());
        }
    }
    let settings = crate::app::xdg_home("XDG_DATA_HOME", ".local/share")
        .join("cardputerzero-appstore/registries.json");
    let settings = std::fs::read_to_string(settings).unwrap_or_default();
    let zone = std::fs::read_link("/etc/localtime").unwrap_or_default();
    let zone = zone.to_string_lossy();
    let zone = zone.split_once("zoneinfo/").map_or("", |(_, name)| name);
    for url in mirrors(&settings, zone) {
        let apps = get(url).map(|src| parse(&src)).unwrap_or_default();
        if !apps.is_empty() {
            // Reading two megabytes of JSON leaves many small free blocks. Give them back.
            unsafe { libc::malloc_trim(0) };
            *list = Some((Instant::now(), apps.clone()));
            return Ok(apps);
        }
    }
    Err(crate::catalogue::unreachable_why())
}

/// Every installed package and its version.
fn installed() -> HashMap<String, String> {
    let out = Command::new("dpkg-query")
        .args(["-W", "-f", "${db:Status-Status} ${Package} ${Version}\n"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    out.lines()
        .filter_map(|l| l.strip_prefix("installed ")?.split_once(' '))
        .map(|(name, version)| (name.to_string(), version.to_string()))
        .collect()
}

/// Whether `new` is a later version than `old`, as dpkg orders them.
fn newer(new: &str, old: &str) -> bool {
    new != old
        && Command::new("dpkg")
            .args(["--compare-versions", new, "gt", old])
            .status()
            .is_ok_and(|s| s.success())
}

/// The list for the page. What is installed is asked every time.
pub fn json() -> String {
    let apps = match offers() {
        Ok(apps) => apps,
        Err(why) => return json!({ "apps": [], "error": why.long() }).to_string(),
    };
    let have = installed();
    let apps: Vec<Value> = apps
        .iter()
        .map(|a| {
            let old = have.get(&a.package);
            json!({
                "package": a.package,
                "name": a.title,
                "summary": a.summary,
                "author": a.author,
                "version": a.version,
                "code": a.code,
                "folder": a.categories.first().map_or("Other", String::as_str),
                "categories": a.categories,
                "uses": a.uses,
                "icon": a.icon,
                "source": a.source,
                "size": crate::app::human_size(a.size),
                "installed": old.is_some(),
                "update": old.is_some_and(|old| newer(&a.version, old)),
            })
        })
        .collect();
    json!({ "apps": apps }).to_string()
}

/// Install or update one app, and answer with what to say about it.
///
/// `secure` is a page that can show sudo's question; another one gets a refusal when
/// sudo wants a password. `running` says whether the app with an id is open.
pub fn install(
    package: &str,
    secure: bool,
    running: impl Fn(&str) -> bool,
) -> Result<String, String> {
    let apps = offers()?;
    let app = apps
        .iter()
        .find(|a| a.package == package)
        .ok_or_else(|| "the M5 Store does not offer that".to_string())?;
    let open = crate::m5::discover_system()
        .into_iter()
        .any(|a| a.deb_pkg.as_ref().is_some_and(|d| d.name == app.package) && running(&a.app_id()));
    if open {
        return Err(format!("{} is running: close it first", app.title));
    }

    let cache = crate::app::xdg_home("XDG_CACHE_HOME", ".cache").join("flipctl/m5-store");
    let deb = cache.join(format!("{}.deb", app.package));
    let mut failed = None;
    crate::fetch::download(&app.url, app.size, &app.sha256, &deb, |p| {
        if let crate::fetch::Progress::Failed(why) = p {
            failed = Some(why);
        }
    });
    if let Some(why) = failed {
        return Err(why);
    }
    // An old package list can name dependencies that the server no longer has, so it is
    // refreshed when the first try fails. Nothing that is installed may be removed.
    let path = deb.to_string_lossy();
    let args = [
        "/bin/sh",
        "-c",
        r#"export DEBIAN_FRONTEND=noninteractive
add() { /usr/bin/apt-get install -y --no-remove --no-install-recommends -- "$1"; }
add "$1" || { /usr/bin/apt-get update && add "$1"; }"#,
        "cz-install",
        &path,
    ];
    let done = crate::admin::run_from_page(
        Action::Install,
        &args,
        secure,
        "Install this app in the M5 Store on the device.",
    );
    let _ = std::fs::remove_file(&deb);
    done?;
    remember(app);
    Ok(format!("{} installed", app.title))
}

/// Keep the app's categories, which decide its folder in Apps. The AppStore keeps the
/// same for the apps that it installs.
fn remember(app: &Offer) {
    let file = crate::m5::web_categories();
    let mut kept: Vec<Value> = std::fs::read_to_string(&file)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    kept.retain(|v| v["package"] != app.package.as_str());
    kept.push(json!({ "package": app.package, "categories": app.categories }));
    let _ = std::fs::write(file, Value::from(kept).to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> Value {
        json!({
            "title": "Pocket Notes", "summary": "A tiny notepad.", "version": "1.0.0",
            "share_code": "NOTE", "author": { "display_name": "Someone" },
            "categories": ["Creative & Office", "Other"],
            "review": { "status": "approved" },
            "permissions": { "network": false, "background_service": true, "imu": true },
            "icon": "https://example/icon.png", "source_repo": "javascript:alert(1)",
            "download": {
                "type": "deb", "package": "pocket-notes", "size": 11272,
                "url": "https://example/pocket-notes_1.0.0_all.deb", "sha256": "ab".repeat(32),
            },
        })
    }

    #[test]
    fn an_entry_becomes_an_offer() {
        let app = offer(&entry()).unwrap();
        assert_eq!((app.package.as_str(), app.title.as_str()), ("pocket-notes", "Pocket Notes"));
        assert_eq!(app.uses, ["background service", "motion sensor"]);
        assert_eq!(app.categories[0], "Creative & Office");
        assert_eq!(app.source, "", "only a web address becomes a link");
        assert_eq!(parse(&json!({ "apps": [entry(), {}, 7] }).to_string()).len(), 1);
        assert!(parse("<html>").is_empty());
    }

    #[test]
    fn an_entry_that_cannot_be_checked_is_not_offered() {
        for (at, bad) in [
            ("/download/package", "-o=x"),
            ("/download/package", "../x"),
            ("/download/package", "kali-cyberdeck-installer"),
            ("/download/url", "http://example/a.deb"),
            ("/download/url", "--output=/etc/x"),
            ("/download/sha256", ""),
            ("/download/sha256", "zz"),
            ("/download/type", "zip"),
            ("/review/status", "pending"),
        ] {
            let mut app = entry();
            *app.pointer_mut(at).unwrap() = json!(bad);
            assert_eq!(offer(&app), None, "{at} = {bad}");
        }
    }

    #[test]
    fn the_mirror_follows_the_appstore_setting_then_the_time_zone() {
        assert_eq!(mirrors("", "Etc/UTC")[0], GLOBAL);
        assert_eq!(mirrors("", "Asia/Shanghai")[0], CHINA);
        assert_eq!(mirrors(r#"{"region":"auto"}"#, "Asia/Shanghai")[0], CHINA);
        assert_eq!(mirrors(r#"{"region":"default"}"#, "Asia/Shanghai")[0], GLOBAL);
        assert_eq!(mirrors(r#"{"region":"CN"}"#, "Etc/UTC"), [CHINA, GLOBAL]);
    }
}
