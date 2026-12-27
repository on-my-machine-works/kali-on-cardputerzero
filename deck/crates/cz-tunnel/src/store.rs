//! `state.json` and the saved profiles.

use std::fs;
use std::path::PathBuf;

use super::device::Device;
use super::error::{refused, Result};
use super::files::{make_dir, names_in, read_file};
use super::json::{parse, Map, Value};
use super::profile::{checked_name, from_sing_box, from_text, Profile};
use super::state::State;
use super::text::{is_name, quoted};
use super::uri::redact;

pub const EPHEMERAL: &str = "ephemeral";
pub const PERSISTENT: &str = "persistent";
/// A folder can hold more than one kind for a name. The first one counts.
const KINDS: [&str; 4] = ["json", "conf", "yaml", "yml"];

impl Device {
    pub fn has_state(&self) -> bool {
        self.run_file("state.json").is_file()
    }

    pub fn state(&self) -> State {
        let text = fs::read_to_string(self.run_file("state.json"));
        text.map_or_else(|_| State::default(), |text| State::from_text(&text))
    }

    pub fn save(&self, state: &mut State) -> Result<()> {
        self.write(&self.run_file("state.json"), &state.stamped_text(), 0o644)
    }

    pub fn save_anyway(&self, state: &mut State) -> Result<()> {
        self.write_anyway(&self.run_file("state.json"), &state.stamped_text(), 0o644)
    }

    /// Profiles in `/run` come first.
    fn profile_dirs(&self) -> [(&'static str, PathBuf); 2] {
        [
            (EPHEMERAL, self.run_file("profiles")),
            (PERSISTENT, self.etc_dir.join("profiles")),
        ]
    }

    pub fn save_profile(&self, profile: &Profile, storage: &str) -> Result<PathBuf> {
        let mut dirs = self.profile_dirs().into_iter();
        let (_, folder) = dirs.find(|(name, _)| *name == storage).unwrap_or_default();
        make_dir(&folder, 0o700)?;
        let mut path = folder.clone();
        for (name, content) in profile.files() {
            path = folder.join(name);
            self.write(&path, &content, 0o600)?;
        }
        Ok(path)
    }

    pub fn profile(&self, name: &str) -> Result<Profile> {
        checked_name(name)?;
        let dirs = self.profile_dirs();
        for (_, folder) in &dirs {
            for kind in KINDS {
                let path = folder.join(format!("{name}.{kind}"));
                let Some(text) = read_file(&path)? else {
                    continue;
                };
                if kind != "json" {
                    return Profile::checked(&from_text(&text, Some(name))?);
                }
                return match parse(&text) {
                    Ok(Value::Map(fields)) => Profile::checked(&own_or_sing_box(fields, name)?),
                    Ok(_) => refused(format!("Profile {} must be a JSON object", path.display())),
                    Err(e) => refused(format!("Corrupt profile {}: {e}", path.display())),
                };
            }
        }
        refused(format!(
            "Profile {} not found in {} or {}",
            quoted(&redact(name)),
            dirs[0].1.display(),
            dirs[1].1.display()
        ))
    }

    /// Without the ones that cannot be read.
    pub fn profiles(&self) -> Vec<Map> {
        let mut found: Vec<(String, Map)> = Vec::new();
        for (storage, folder) in self.profile_dirs() {
            for path in names_in(&folder) {
                let kind = path.extension().and_then(|kind| kind.to_str());
                let name = path.file_stem().and_then(|name| name.to_str());
                let (Some(kind), Some(name)) = (kind, name) else {
                    continue;
                };
                let is_new = is_name(name) && !found.iter().any(|(seen, _)| seen == name);
                if KINDS.contains(&kind) && is_new {
                    let profile = self.profile(name);
                    found.extend(profile.map(|p| (name.to_string(), p.summary(storage))));
                }
            }
        }
        found.into_iter().map(|(_, summary)| summary).collect()
    }
}

/// The name of the file counts, not the one inside.
fn own_or_sing_box(mut fields: Map, name: &str) -> Result<Map> {
    if fields.get("outbounds").is_some() && fields.get("engine").is_none() {
        return from_sing_box(&fields, name);
    }
    fields.set("name", name);
    Ok(fields)
}
