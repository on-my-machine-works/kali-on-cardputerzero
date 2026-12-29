//! The nodes and messages that the app remembers from one start to the next.
//!
//! They are in one file. While the vault is locked it is in RAM, so nothing goes to the SD card
//! in the clear. `cz-vault` moves that file into the vault when it opens, under another name when
//! there is one already, so the app reads all of them and makes them one again.

use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use cz_cap::mesh::link::HeardText;
use cz_cap::{atomic_write_private, loot, StorageMode};
use serde::{Deserialize, Serialize};

use crate::state::APP;

pub const MAX_NODES: usize = 128;
pub const MAX_MESSAGES: usize = 64;
const MAX_FILE: usize = 64 * 1024;
const FILE: &str = "mesh_history.jsonl";
/// Longer than the texts of the protocol, for a file that somebody else wrote.
const MAX_BODY: usize = 240;
const MAX_NAME: usize = 40;

pub fn epoch_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn age_label(epoch_s: u64, now_s: u64) -> String {
    if epoch_s == 0 {
        return "?".into();
    }
    match now_s.saturating_sub(epoch_s) {
        0..=59 => "now".into(),
        s @ 60..=3_599 => format!("{}m", s / 60),
        s @ 3_600..=86_399 => format!("{}h", s / 3_600),
        s => format!("{}d", s / 86_400),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatMessage {
    pub id: u32,
    pub from: u32,
    /// The last known name of the sender. Empty when it did not say one.
    pub sender: String,
    pub body: String,
    pub epoch_s: u64,
    pub snr: Option<f32>,
    pub hops: Option<u8>,
    pub mine: bool,
}

impl ChatMessage {
    pub fn is_same(&self, other: &Self) -> bool {
        (self.id, self.epoch_s, self.from) == (other.id, other.epoch_s, other.from)
            && self.body == other.body
    }

    pub fn sender_label(&self) -> String {
        if self.mine {
            "You".into()
        } else if self.sender.is_empty() {
            format!("!{:08x}", self.from)
        } else {
            self.sender.clone()
        }
    }
}

impl From<HeardText> for ChatMessage {
    fn from(heard: HeardText) -> Self {
        Self {
            id: heard.id,
            from: heard.from,
            sender: String::new(),
            body: heard.body,
            epoch_s: heard.epoch_s,
            snr: heard.snr,
            hops: heard.hops,
            mine: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MeshNode {
    pub num: u32,
    pub short_name: String,
    pub long_name: String,
    pub snr: f32,
    pub rssi: i32,
    pub hops: u8,
    /// In seconds of the epoch. 0 when nobody knows.
    pub last_heard: u64,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Record {
    Chat(ChatMessage),
    Node(MeshNode),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct History {
    /// The newest first.
    pub messages: Vec<ChatMessage>,
    pub nodes: Vec<MeshNode>,
}

fn clip(text: &mut String, max: usize) {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
}

impl History {
    pub fn merge(&mut self, other: Self) {
        for msg in other.messages {
            if !self.messages.iter().any(|m| m.is_same(&msg)) {
                self.messages.push(msg);
            }
        }
        self.messages.sort_by_key(|m| std::cmp::Reverse(m.epoch_s));
        self.messages.truncate(MAX_MESSAGES);

        for node in other.nodes {
            match self.nodes.iter_mut().find(|n| n.num == node.num) {
                Some(known) if known.last_heard >= node.last_heard => {}
                Some(known) => *known = node,
                None => self.nodes.push(node),
            }
        }
        limit_nodes(&mut self.nodes);
    }

    /// `cz-mesh-pipe` keeps the oldest text first.
    pub fn from_kept_texts(jsonl: &str) -> Self {
        let mut kept = Self::from_jsonl(jsonl);
        kept.messages.reverse();
        kept
    }

    fn without(&self, known: &Self) -> Self {
        Self {
            messages: self
                .messages
                .iter()
                .filter(|m| !known.messages.iter().any(|k| k.is_same(m)))
                .cloned()
                .collect(),
            nodes: self
                .nodes
                .iter()
                .filter(|n| !known.nodes.contains(n))
                .cloned()
                .collect(),
        }
    }

    fn is_empty(&self) -> bool {
        self.messages.is_empty() && self.nodes.is_empty()
    }

    fn to_jsonl(&self) -> String {
        let mut nodes = self.nodes.clone();
        nodes.sort_by_key(|n| n.num);
        let chats = self.messages.iter().cloned().map(Record::Chat);
        let mut out = String::new();
        for record in chats.chain(nodes.into_iter().map(Record::Node)) {
            let Ok(line) = serde_json::to_string(&record) else {
                continue;
            };
            if out.len() + line.len() + 1 > MAX_FILE {
                break;
            }
            out.push_str(&line);
            out.push('\n');
        }
        out
    }

    /// Takes the lines that are whole and leaves out the others.
    pub fn from_jsonl(text: &str) -> Self {
        let mut out = Self::default();
        for line in text.lines() {
            match serde_json::from_str(line) {
                Ok(Record::Chat(mut m)) if !m.body.is_empty() => {
                    clip(&mut m.sender, MAX_NAME);
                    clip(&mut m.body, MAX_BODY);
                    out.messages.push(m);
                }
                Ok(Record::Node(mut n)) if n.num != 0 => {
                    clip(&mut n.short_name, MAX_NAME);
                    clip(&mut n.long_name, MAX_NAME);
                    out.nodes.push(n);
                }
                _ => {}
            }
        }
        out
    }
}

/// Forgets the nodes that were silent for the longest time.
pub fn limit_nodes(nodes: &mut Vec<MeshNode>) {
    while nodes.len() > MAX_NODES {
        let oldest = (0..nodes.len()).min_by_key(|&i| nodes[i].last_heard);
        nodes.remove(oldest.unwrap_or(0));
    }
}

/// At most `MAX_FILE` bytes of a plain file. A link is not followed.
fn read_bounded(path: &Path) -> Option<String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE as u64).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// `mesh_history-2.jsonl`, the name that a second file gets in the vault.
fn is_adopted_copy(name: &str) -> bool {
    name.strip_prefix("mesh_history-")
        .and_then(|n| n.strip_suffix(".jsonl"))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Where the files are. The kept one is beside the sessions and not in one, because the history
/// goes on from session to session and is not a result of any.
#[derive(Clone, Debug)]
pub struct Store {
    kept: PathBuf,
    ram: PathBuf,
}

impl Store {
    pub fn new() -> Self {
        Self {
            kept: loot::captures_base().join(APP),
            ram: loot::tmpfs_base().join(APP),
        }
    }

    /// Writes `now` together with what the files have, and returns all of it. `in_vault` is what
    /// the vault has for sure: while it is locked, this does not go to RAM in the clear.
    pub fn sync(
        &self,
        mode: StorageMode,
        now: &History,
        in_vault: Option<&History>,
    ) -> io::Result<History> {
        let mode = if loot::is_vault_locked() { StorageMode::TmpfsFallback } else { mode };
        let mut all = now.clone();
        if mode == StorageMode::TmpfsFallback {
            let path = self.ram.join(FILE);
            let before = read_bounded(&path).unwrap_or_default();
            all.merge(History::from_jsonl(&before));
            let open = in_vault.map_or_else(|| all.clone(), |known| all.without(known));
            write_changed(&self.ram, &before, &open)?;
            return Ok(all);
        }

        let mut copies = vec![self.ram.join(FILE)];
        for entry in fs::read_dir(&self.kept).into_iter().flatten().flatten() {
            if entry.file_name().to_str().is_some_and(is_adopted_copy) {
                copies.push(entry.path());
            }
        }
        let before = read_bounded(&self.kept.join(FILE)).unwrap_or_default();
        all.merge(History::from_jsonl(&before));
        copies.retain(|path| match read_bounded(path) {
            Some(text) => {
                all.merge(History::from_jsonl(&text));
                true
            }
            None => false,
        });
        write_changed(&self.kept, &before, &all)?;
        for path in copies {
            let _ = fs::remove_file(path);
        }
        Ok(all)
    }
}

impl Default for Store {
    fn default() -> Self {
        Self::new()
    }
}

fn write_changed(dir: &Path, before: &str, history: &History) -> io::Result<()> {
    let text = history.to_jsonl();
    if history.is_empty() || text == before {
        return Ok(());
    }
    atomic_write_private(dir, FILE, text.as_bytes()).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn msg(id: u32, epoch_s: u64, body: &str) -> ChatMessage {
        ChatMessage {
            id,
            from: 0x1122_3344,
            sender: "KALI".into(),
            body: body.into(),
            epoch_s,
            snr: Some(-3.25),
            hops: Some(1),
            mine: false,
        }
    }

    fn node(num: u32, last_heard: u64) -> MeshNode {
        MeshNode {
            num,
            short_name: format!("N{num}"),
            long_name: "Node".into(),
            last_heard,
            lat: Some(37.5),
            ..MeshNode::default()
        }
    }

    #[test]
    fn a_text_that_the_pipe_kept_is_a_line_of_the_history() {
        let heard = HeardText {
            id: 9,
            from: 0x1122_3344,
            body: "on my way".into(),
            epoch_s: 1_798_000_000,
            snr: Some(6.5),
            hops: Some(1),
        };
        let line = serde_json::to_string(&heard).unwrap();
        let next = HeardText {
            id: 10,
            body: "in the same second".into(),
            ..heard.clone()
        };
        let both = format!("{line}\n{}\n", serde_json::to_string(&next).unwrap());
        let mut history = history(&[msg(1, 100, "old")], &[]);
        history.merge(History::from_kept_texts(&both));
        assert_eq!(history.messages, [next.into(), heard.into(), msg(1, 100, "old")]);
    }

    fn history(messages: &[ChatMessage], nodes: &[MeshNode]) -> History {
        History {
            messages: messages.to_vec(),
            nodes: nodes.to_vec(),
        }
    }

    struct Dirs(PathBuf, Store);

    impl Dirs {
        fn new(name: &str) -> Self {
            let base = std::env::temp_dir().join(format!("cz-mesh-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&base);
            let store = Store {
                kept: base.join("captures/cz-mesh"),
                ram: base.join("run/cz-mesh"),
            };
            Self(base, store)
        }

        fn kept(&self, name: &str) -> PathBuf {
            self.1.kept.join(name)
        }

        fn ram(&self) -> PathBuf {
            self.1.ram.join(FILE)
        }

        fn sync(&self, mode: StorageMode, now: &History) -> History {
            self.1.sync(mode, now, None).unwrap()
        }
    }

    impl Drop for Dirs {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const LOCKED: StorageMode = StorageMode::TmpfsFallback;
    const OPEN: StorageMode = StorageMode::Vault;

    #[test]
    fn a_locked_vault_keeps_the_history_in_ram_over_restarts() {
        let d = Dirs::new("locked");
        let first = history(&[msg(1, 100, "one")], &[node(7, 100)]);
        d.sync(LOCKED, &first);
        assert!(!d.1.kept.exists(), "nothing on the SD card");
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&d.1.ram), mode(&d.ram())), (0o700, 0o600));

        assert_eq!(d.sync(LOCKED, &History::default()), first);
        let both = d.sync(LOCKED, &history(&[msg(2, 200, "two")], &[]));
        let bodies: Vec<_> = both.messages.iter().map(|m| m.body.as_str()).collect();
        assert_eq!(bodies, ["two", "one"]);
    }

    #[test]
    fn an_open_vault_makes_one_file_of_all_copies() {
        let d = Dirs::new("adopt");
        d.sync(OPEN, &history(&[msg(1, 100, "old")], &[node(7, 100)]));
        // Two times locked: the vault took the first file, and the second is still in RAM.
        d.sync(LOCKED, &history(&[msg(2, 200, "adopted")], &[node(7, 300)]));
        fs::rename(d.ram(), d.kept("mesh_history-1.jsonl")).unwrap();
        d.sync(LOCKED, &history(&[msg(3, 300, "ram")], &[node(8, 50)]));
        fs::write(d.kept("mesh_history-notes.jsonl"), "mine").unwrap();
        fs::write(d.kept("mesh_101010Z.jsonl"), "snapshot").unwrap();

        let all = d.sync(OPEN, &history(&[msg(4, 400, "live"), msg(1, 100, "old")], &[]));
        let bodies: Vec<_> = all.messages.iter().map(|m| m.body.as_str()).collect();
        assert_eq!(bodies, ["live", "ram", "adopted", "old"]);
        let heard: Vec<_> = all.nodes.iter().map(|n| (n.num, n.last_heard)).collect();
        assert_eq!(heard, [(7, 300), (8, 50)]);

        assert!(!d.ram().exists() && !d.kept("mesh_history-1.jsonl").exists());
        for other in ["mesh_history-notes.jsonl", "mesh_101010Z.jsonl"] {
            assert!(d.kept(other).exists(), "{other} is not ours");
        }
        assert_eq!(d.sync(OPEN, &History::default()), all, "one file has it all");
    }

    #[test]
    fn what_the_vault_has_does_not_go_to_ram() {
        let d = Dirs::new("secret");
        let mut now = history(&[msg(1, 100, "secret")], &[node(7, 100)]);
        let kept = d.sync(OPEN, &now);
        now.merge(history(&[msg(2, 200, "after")], &[node(8, 200)]));
        d.1.sync(LOCKED, &now, Some(&kept)).unwrap();
        let ram = fs::read_to_string(d.ram()).unwrap();
        assert!(ram.contains("after") && ram.contains("N8"), "{ram}");
        assert!(!ram.contains("secret") && !ram.contains("N7"), "{ram}");
    }

    #[test]
    fn a_failed_write_loses_no_copy() {
        let d = Dirs::new("failed");
        d.sync(LOCKED, &history(&[msg(1, 100, "one")], &[]));
        fs::create_dir_all(d.0.join("captures")).unwrap();
        fs::write(&d.1.kept, "in the way").unwrap();
        assert!(d.1.sync(OPEN, &History::default(), None).is_err());
        assert!(d.ram().exists());
    }

    #[test]
    fn links_damage_and_size_are_no_problem() {
        let d = Dirs::new("odd");
        fs::create_dir_all(&d.1.kept).unwrap();
        let victim = d.0.join("victim");
        fs::write(&victim, format!("{}\n", serde_json::json!({"type": "chat", "body": "no"})))
            .unwrap();
        symlink(&victim, d.kept("mesh_history-1.jsonl")).unwrap();
        fs::write(
            d.kept("mesh_history-2.jsonl"),
            "junk\n{\"type\":\"chat\",\"id\":5,\"body\":\"whole\"}\n{\"type\":\"node\"}\n{\"type\":\"ch",
        )
        .unwrap();
        let all = d.sync(OPEN, &History::default());
        assert_eq!(all.messages.len(), 1);
        assert_eq!((all.messages[0].body.as_str(), all.nodes.len()), ("whole", 0));
        assert!(victim.exists());

        // More than the limits, with texts that grow in JSON.
        let mut big = History::default();
        big.merge(History {
            messages: (0..90).map(|i| msg(i, u64::from(i), &"\u{1}".repeat(230))).collect(),
            nodes: (1..200).map(|i| node(i, u64::from(i))).collect(),
        });
        assert_eq!((big.messages.len(), big.nodes.len()), (MAX_MESSAGES, MAX_NODES));
        assert_eq!(big.messages[0].id, 89, "the newest stay");
        assert!(big.nodes.iter().all(|n| n.num > 71));
        d.sync(OPEN, &big);
        let text = fs::read_to_string(d.kept(FILE)).unwrap();
        assert!(text.len() <= MAX_FILE && text.ends_with('\n'));
        assert!(!History::from_jsonl(&text).messages.is_empty());
    }

    #[test]
    fn ages_are_short() {
        let now = 1_000_000;
        for (ago, label) in [(0, "now"), (59, "now"), (125, "2m"), (3_700, "1h"), (200_000, "2d")] {
            assert_eq!(age_label(now - ago, now), label);
        }
        assert_eq!(age_label(now + 500, now), "now", "a node with a fast clock");
        assert_eq!(age_label(0, now), "?");
    }
}
