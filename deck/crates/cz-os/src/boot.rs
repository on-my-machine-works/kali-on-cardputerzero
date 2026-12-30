//! Authoritative Kali `/boot/firmware` layout resolver for standalone and dual-boot cards.
//!
//! Standalone images place Kali's boot files in `/boot/firmware`. Dual-boot cards share the FAT
//! partition with Stock OS and isolate Kali under `/boot/firmware/kali/` via `os_prefix=kali/` in
//! `/boot/firmware/config.kali.txt` (copied to `/boot/firmware/config.txt` only while Kali owns
//! the active boot selector). Partial or contradictory markers fail closed so Stock files are
//! never touched by mistake.

use std::fs;
use std::path::{Path, PathBuf};

use crate::{conf, files};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BootMode {
    Standalone,
    DualBoot,
}

impl BootMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standalone => "standalone",
            Self::DualBoot => "dualboot",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ActiveOs {
    Kali,
    Stock,
}

impl ActiveOs {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Kali => "kali",
            Self::Stock => "stock",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BootLayout {
    pub mode: BootMode,
    pub active_os: ActiveOs,
    pub boot_dir: PathBuf,
    pub primary_config: PathBuf,
    pub sync_configs: Vec<PathBuf>,
    pub cmdline: PathBuf,
    pub overlays_dir: PathBuf,
}

fn check_not_symlink(path: &Path) -> Result<Option<fs::Metadata>, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err(format!("Refusing symlink in boot tree: {}", path.display()))
        }
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {}", path.display(), crate::plain(&e))),
    }
}

fn require_regular_if_present(path: &Path) -> Result<bool, String> {
    match check_not_symlink(path)? {
        None => Ok(false),
        Some(meta) if meta.is_file() => Ok(true),
        Some(_) => Err(format!(
            "Ambiguous boot layout: {} is not a regular file",
            path.display()
        )),
    }
}

fn require_dir_if_present(path: &Path) -> Result<bool, String> {
    match check_not_symlink(path)? {
        None => Ok(false),
        Some(meta) if meta.is_dir() => Ok(true),
        Some(_) => Err(format!(
            "Ambiguous boot layout: {} is not a directory",
            path.display()
        )),
    }
}

fn section_applies(section: &str) -> bool {
    matches!(section, "all" | "cm0")
}

fn parse_section(line: &str) -> Option<String> {
    let (name, _) = line.trim().strip_prefix('[')?.split_once(']')?;
    Some(name.trim().to_ascii_lowercase())
}

pub fn effective_os_prefix(text: &str) -> Option<String> {
    let mut active = true;
    let mut found = None;
    for raw in text.lines() {
        let line = raw.trim_end_matches('\r').trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(sec) = parse_section(line) {
            active = section_applies(&sec);
            continue;
        }
        if !active {
            continue;
        }
        let Some(rest) = line.strip_prefix("os_prefix") else {
            continue;
        };
        let Some(rest) = rest.trim_start().strip_prefix('=') else {
            continue;
        };
        let value = rest.split('#').next().unwrap_or_default().trim();
        found = Some(value.to_string());
    }
    found
}

pub fn has_kali_os_prefix(text: &str) -> bool {
    matches!(effective_os_prefix(text).as_deref(), Some("kali/" | "kali"))
}

pub fn resolve(root: &Path) -> Result<BootLayout, String> {
    let root = if root.as_os_str().is_empty() {
        Path::new("/")
    } else {
        root
    };
    let boot_root = root.join("boot");
    let _ = require_dir_if_present(&boot_root)?;
    let fw = boot_root.join("firmware");
    let has_fw_dir = require_dir_if_present(&fw)?;

    let kali_dir = fw.join("kali");
    let cfg_active = fw.join("config.txt");
    let cfg_kali = fw.join("config.kali.txt");
    let cfg_stock = fw.join("config.stock.txt");
    let state_file = fw.join("kali-dualboot.state");

    let has_kali_dir = require_dir_if_present(&kali_dir)?;
    let has_active_cfg = require_regular_if_present(&cfg_active)?;
    let has_kali_cfg = require_regular_if_present(&cfg_kali)?;
    let has_stock_cfg = require_regular_if_present(&cfg_stock)?;
    let has_state = require_regular_if_present(&state_file)?;

    for extra in [
        fw.join("cmdline.txt"),
        fw.join("cmdline.stock.txt"),
        fw.join("splash.bmp"),
        kali_dir.join("config.txt"),
        kali_dir.join("cmdline.txt"),
        kali_dir.join("splash.bmp"),
    ] {
        let _ = require_regular_if_present(&extra)?;
    }
    let _ = require_dir_if_present(&fw.join("overlays"))?;
    let _ = require_dir_if_present(&kali_dir.join("overlays"))?;

    let active_text = if has_active_cfg {
        files::text(&cfg_active)
    } else {
        String::new()
    };
    let active_prefix = effective_os_prefix(&active_text);
    let active_is_kali_prefix = matches!(active_prefix.as_deref(), Some("kali/" | "kali"));
    let active_has_other_prefix = active_prefix.is_some() && !active_is_kali_prefix;

    let any_dual_marker = has_kali_dir
        || has_kali_cfg
        || has_stock_cfg
        || has_state
        || active_is_kali_prefix
        || active_has_other_prefix;

    if !any_dual_marker {
        let legacy_cfg = boot_root.join("config.txt");
        if !has_active_cfg
            && (!has_fw_dir || !fw.exists())
            && require_regular_if_present(&legacy_cfg)?
        {
            let _ = require_regular_if_present(&boot_root.join("cmdline.txt"))?;
            let _ = require_dir_if_present(&boot_root.join("overlays"))?;
            if has_kali_os_prefix(&files::text(&legacy_cfg)) {
                return Err(format!(
                    "Ambiguous dual-boot layout: {} sets os_prefix=kali/ outside /boot/firmware",
                    legacy_cfg.display()
                ));
            }
            return Ok(BootLayout {
                mode: BootMode::Standalone,
                active_os: ActiveOs::Kali,
                boot_dir: boot_root.clone(),
                primary_config: legacy_cfg.clone(),
                sync_configs: vec![legacy_cfg],
                cmdline: boot_root.join("cmdline.txt"),
                overlays_dir: boot_root.join("overlays"),
            });
        }

        let sync_configs = if has_active_cfg {
            vec![cfg_active.clone()]
        } else {
            Vec::new()
        };
        return Ok(BootLayout {
            mode: BootMode::Standalone,
            active_os: ActiveOs::Kali,
            boot_dir: fw.clone(),
            primary_config: cfg_active,
            sync_configs,
            cmdline: fw.join("cmdline.txt"),
            overlays_dir: fw.join("overlays"),
        });
    }

    if active_has_other_prefix {
        return Err(format!(
            "Ambiguous boot layout: {} sets unexpected os_prefix={}",
            cfg_active.display(),
            active_prefix.unwrap_or_default()
        ));
    }
    if !has_kali_dir {
        return Err(format!(
            "Ambiguous dual-boot layout: missing directory {}",
            kali_dir.display()
        ));
    }
    if !has_kali_cfg {
        return Err(format!(
            "Ambiguous dual-boot layout: missing {}",
            cfg_kali.display()
        ));
    }
    let kali_cfg_text = files::text(&cfg_kali);
    if !has_kali_os_prefix(&kali_cfg_text) {
        return Err(format!(
            "Ambiguous dual-boot layout: {} lacks active os_prefix=kali/",
            cfg_kali.display()
        ));
    }
    if !has_active_cfg {
        return Err(format!(
            "Ambiguous dual-boot layout: missing active selector {}",
            cfg_active.display()
        ));
    }
    if has_stock_cfg && has_kali_os_prefix(&files::text(&cfg_stock)) {
        return Err(format!(
            "Corrupt dual-boot layout: {} unexpectedly sets os_prefix=kali/",
            cfg_stock.display()
        ));
    }
    if has_state {
        let state_text = files::text(&state_file);
        if conf::get(&state_text, "DUALBOOT") != Some("1") {
            return Err(format!(
                "Corrupt dual-boot layout: {} missing DUALBOOT=1",
                state_file.display()
            ));
        }
    }

    let active_os = if active_is_kali_prefix {
        ActiveOs::Kali
    } else {
        ActiveOs::Stock
    };

    let mut sync_configs = vec![cfg_kali.clone()];
    if active_os == ActiveOs::Kali {
        sync_configs.push(cfg_active);
    }
    let inner_cfg = kali_dir.join("config.txt");
    if require_regular_if_present(&inner_cfg)? {
        sync_configs.push(inner_cfg);
    }

    Ok(BootLayout {
        mode: BootMode::DualBoot,
        active_os,
        boot_dir: kali_dir.clone(),
        primary_config: cfg_kali,
        sync_configs,
        cmdline: kali_dir.join("cmdline.txt"),
        overlays_dir: kali_dir.join("overlays"),
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cz-os-boot-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("boot/firmware/overlays")).unwrap();
        dir
    }

    #[test]
    fn resolves_standalone_and_dualboot_and_rejects_partial_markers() {
        let root = temp_root("matrix");
        let fw = root.join("boot/firmware");
        fs::write(fw.join("config.txt"), "[all]\narm_64bit=1\n").unwrap();

        let standalone = resolve(&root).unwrap();
        assert_eq!(standalone.mode, BootMode::Standalone);
        assert_eq!(standalone.active_os, ActiveOs::Kali);
        assert_eq!(standalone.boot_dir, fw);
        assert_eq!(standalone.primary_config, fw.join("config.txt"));
        assert_eq!(standalone.sync_configs, vec![fw.join("config.txt")]);
        assert_eq!(standalone.overlays_dir, fw.join("overlays"));

        fs::write(fw.join("kali-dualboot.state"), "DUALBOOT=1\n").unwrap();
        assert!(resolve(&root).is_err());

        fs::create_dir_all(fw.join("kali/overlays")).unwrap();
        assert!(resolve(&root).is_err(), "still missing config.kali.txt");

        fs::write(fw.join("config.kali.txt"), "[all]\narm_64bit=1\n").unwrap();
        assert!(
            resolve(&root).is_err(),
            "config.kali.txt lacks os_prefix=kali/"
        );

        fs::write(
            fw.join("config.kali.txt"),
            "[all]\narm_64bit=1\nos_prefix=kali/\n",
        )
        .unwrap();
        fs::write(fw.join("config.stock.txt"), "[all]\narm_64bit=1\n").unwrap();

        let dual_stock = resolve(&root).unwrap();
        assert_eq!(dual_stock.mode, BootMode::DualBoot);
        assert_eq!(dual_stock.active_os, ActiveOs::Stock);
        assert_eq!(dual_stock.boot_dir, fw.join("kali"));
        assert_eq!(dual_stock.primary_config, fw.join("config.kali.txt"));
        assert_eq!(dual_stock.sync_configs, vec![fw.join("config.kali.txt")]);
        assert_eq!(dual_stock.cmdline, fw.join("kali/cmdline.txt"));
        assert_eq!(dual_stock.overlays_dir, fw.join("kali/overlays"));

        fs::write(
            fw.join("config.txt"),
            "[all]\narm_64bit=1\nos_prefix=kali/\r\n",
        )
        .unwrap();
        let dual_kali = resolve(&root).unwrap();
        assert_eq!(dual_kali.active_os, ActiveOs::Kali);
        assert_eq!(
            dual_kali.sync_configs,
            vec![fw.join("config.kali.txt"), fw.join("config.txt")]
        );

        fs::write(fw.join("kali-dualboot.state"), "DUALBOOT=0\n").unwrap();
        assert!(resolve(&root).is_err());
        fs::write(fw.join("kali-dualboot.state"), "DUALBOOT=1\n").unwrap();

        fs::remove_file(fw.join("config.kali.txt")).unwrap();
        symlink("config.stock.txt", fw.join("config.kali.txt")).unwrap();
        assert!(resolve(&root).is_err());

        fs::remove_dir_all(&root).unwrap();
    }
}
