//! Field Camera as a state machine: keys and events go in, [`Effect`]s come out, and
//! nothing here touches a device or a file.

use std::collections::BTreeMap;

use cz_hub::{Kind, Target};
use cz_kit::Softkey;

use crate::engine::{Event, VIEW_H, VIEW_W};
use cz_kit::audio::{AudioOutput, Outcome, PLUG_IN, SPEAKER_BLOCKED, UNPLUGGED};
use crate::store::{
    base_name, slug_char, Barcode, Category, Change, Details, Link, Sidecar, Tag, SLUG_MAX,
};
use crate::voice::Take;

pub const TITLE: &str = "Field Camera";
pub const SOURCE: &str = "cz-camera";
pub const TICK_MS: u64 = 100;

const TOAST: u32 = 20;
const CONFIRM: u32 = 30;
/// How long a photo stays in view before it is searched for a barcode.
const DWELL: u32 = 4;
/// How long leaving waits for photos still being written.
const LINGER: u32 = 50;
/// How long the microphone may send nothing at all.
const SILENT: u32 = 20;
const EV_STEPS: i32 = 4;
pub const TARGET_ROWS: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Backspace,
    Esc,
    Soft(u8),
    Char(char),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Std,
    Doc,
    Burst,
}

impl Mode {
    pub fn label(self) -> &'static str {
        ["STD", "DOC", "BST"][self as usize]
    }

    fn verb(self) -> &'static str {
        ["std", "doc", "bst"][self as usize]
    }

    fn next(self) -> Self {
        [Self::Doc, Self::Burst, Self::Std][self as usize]
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Storage {
    Local,
    Vault,
    Blocked(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Camera {
    #[default]
    Starting,
    Ready,
    Busy,
    Missing,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Live,
    Review,
    Note,
    Voice,
}

/// Work on files. Jobs run one at a time, in order.
#[derive(Debug)]
pub enum Job {
    Publish {
        id: u32,
        base: String,
        side: Sidecar,
    },
    Change {
        base: String,
        change: Change,
    },
    Load {
        base: String,
    },
    Delete {
        base: String,
    },
    List,
    SaveVoice {
        base: String,
        pcm: Vec<i16>,
        replace: bool,
    },
    LoadVoice {
        base: String,
    },
    DeleteVoice {
        base: String,
    },
}

#[derive(Debug)]
pub enum Effect {
    Engine(String),
    Snap { id: u32, verb: &'static str },
    Open { id: u32, base: String },
    Disk(Job),
    Record(bool),
    Play(Vec<i16>),
    StopPlaying,
    Dim(bool),
    Restart,
    ReadTargets,
    Push(Target),
    Quit,
}

#[derive(Debug)]
pub enum Msg {
    Engine(Event),
    /// The photo `id` has the name `base`, and whether its tag was saved too.
    Published {
        id: u32,
        done: Result<(String, Result<(), String>), String>,
    },
    Changed {
        base: String,
        done: Result<Sidecar, String>,
    },
    Loaded {
        base: String,
        details: Details,
    },
    Deleted {
        base: String,
        done: Result<(), String>,
    },
    Listed(Vec<String>),
    VoiceSaved {
        base: String,
        done: Result<f32, String>,
    },
    VoiceLoaded {
        base: String,
        done: Result<Vec<i16>, String>,
    },
    VoiceDeleted {
        base: String,
        done: Result<(), String>,
    },
    /// Sound from the microphone, or `None` when the recorder ended by itself.
    Sound(Option<Vec<i16>>),
    Playing(AudioOutput),
    Played(Outcome),
    Targets(Vec<Target>),
    Pushed(Result<(), String>),
    Storage(Storage),
    /// Another screen is in front, or the panel is dark.
    Hidden(bool),
}

#[derive(Debug)]
struct Shot {
    base: String,
    tag: Tag,
    /// `DOC` sends the barcode after the file.
    code_due: bool,
    code: Option<Barcode>,
    published: Option<String>,
}

#[derive(Debug, Default)]
pub struct Review {
    pub at: usize,
    /// Which opening the engine's answers are about.
    id: u32,
    pub details: Option<Details>,
    pub size: Option<(i32, i32)>,
    pub bad: bool,
    pub actual: bool,
    centre: (i32, i32),
    dwell: u32,
    scan: Scan,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Scan {
    #[default]
    Due,
    Running,
    Done,
}

#[derive(Debug, Default)]
pub struct Note {
    /// The photo it is about, or `None` for the photos still to come.
    pub photo: Option<String>,
    pub tag: Tag,
    pub targets: Vec<Target>,
    pub row: usize,
    /// The photo's own tag is not read yet.
    due: bool,
    edited: Edited,
    pick: Pick,
}

/// What of the tag the user changed. The rest comes from the photo when it is read.
#[derive(Clone, Copy, Debug, Default)]
struct Edited {
    category: bool,
    slug: bool,
    target: bool,
}

/// What `Enter` does with the target in the frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Pick {
    /// Nothing was touched yet: link it, but never in place of another one.
    #[default]
    IfNone,
    /// The user went to it.
    Link,
    /// The user went on to another field.
    Leave,
}

#[derive(Debug, Default)]
pub enum Phase {
    #[default]
    Loading,
    /// There is a memo, or the last try to play or save one ended.
    Idle,
    Recording(Take),
    /// Recorded, not saved yet: the cap was reached, or the app was hidden.
    Full(Take),
    Saving(Take),
    Playing {
        pcm: Vec<i16>,
        /// From the first sound on.
        heard: Option<(AudioOutput, u32)>,
    },
}

#[derive(Debug, Default)]
pub struct Memo {
    pub photo: String,
    pub seconds: Option<f32>,
    pub phase: Phase,
    pub says: String,
    silent: u32,
}

pub struct Model {
    pub storage: Storage,
    pub camera: Camera,
    pub view: View,
    pub zoom: u32,
    /// Exposure compensation in half stops.
    pub ev: i32,
    pub mode: Mode,
    pub dim: bool,
    pub tag: Tag,
    pub full: bool,
    pub focus: f32,
    pub focus_peak: f32,
    pub photos: Vec<String>,
    pub review: Review,
    pub note: Note,
    pub memo: Memo,
    note_from: View,
    shots: BTreeMap<u32, Shot>,
    last_id: u32,
    last_open: u32,
    toast: String,
    toast_left: u32,
    confirm_left: u32,
    hidden: bool,
    leaving: Option<u32>,
    told: String,
    /// The engine came up and worked since it was last started.
    worked: bool,
    clock: fn() -> String,
}

/// What a barcode is on the target bus. A lone word is a label, not a host name.
/// `None` for text with line breaks: pasting them would run them in a shell.
pub fn target_of(text: &str) -> Option<Target> {
    let text = text.trim();
    if text.is_empty() || text.contains(char::is_control) {
        return None;
    }
    let kind = match cz_hub::classify(text) {
        _ if text.contains("://") && !text.contains(char::is_whitespace) => Kind::Uri,
        Some(Kind::Fqdn) if !cz_hub::target::is_hostname(text, true) => Kind::Text,
        Some(kind) => kind,
        None => Kind::Text,
    };
    Some(Target::new(kind, text, SOURCE, "Barcode"))
}

impl Model {
    pub fn new(storage: Storage, clock: fn() -> String) -> Self {
        Self {
            storage,
            camera: Camera::Starting,
            view: View::Live,
            zoom: 1,
            ev: 0,
            mode: Mode::Std,
            dim: false,
            tag: Tag::default(),
            full: true,
            focus: 0.0,
            focus_peak: 0.0,
            photos: Vec::new(),
            review: Review::default(),
            note: Note::default(),
            memo: Memo::default(),
            note_from: View::Live,
            shots: BTreeMap::new(),
            last_id: 0,
            last_open: 0,
            toast: String::new(),
            toast_left: 0,
            confirm_left: 0,
            hidden: false,
            leaving: None,
            told: String::new(),
            worked: false,
            clock,
        }
    }

    pub fn blocked(&self) -> Option<&str> {
        match &self.storage {
            Storage::Blocked(why) => Some(why),
            _ => None,
        }
    }

    pub fn start(&mut self, out: &mut Vec<Effect>) {
        if self.blocked().is_none() {
            out.push(Effect::Disk(Job::List));
        }
        self.settle(out);
    }

    pub fn toast(&self) -> &str {
        &self.toast
    }

    fn say(&mut self, text: impl Into<String>) {
        self.toast = text.into();
        self.toast_left = TOAST;
    }

    pub fn photo(&self) -> Option<&String> {
        self.photos.get(self.review.at)
    }

    pub fn saving(&self) -> usize {
        self.shots
            .values()
            .filter(|s| s.published.is_none())
            .count()
    }

    pub fn taken(&self) -> u32 {
        self.last_id
    }

    fn settle(&mut self, out: &mut Vec<Effect>) {
        let live = self.view == View::Live
            && !self.hidden
            && self.blocked().is_none()
            && self.leaving.is_none();
        let want = if live {
            let spot = self.zoom > 1 || self.mode == Mode::Doc;
            format!(
                "live {} {:.1} {}",
                self.zoom,
                f64::from(self.ev) / 2.0,
                u8::from(spot)
            )
        } else {
            "pause".to_string()
        };
        if want != self.told {
            if live && !self.told.starts_with(&format!("live {} ", self.zoom)) {
                self.camera = Camera::Starting;
                (self.focus, self.focus_peak) = (0.0, 0.0);
            }
            // The engine starts with the camera off.
            if live || !self.told.is_empty() {
                out.push(Effect::Engine(want.clone()));
            }
            self.told = want;
        }
    }

    pub fn confirming(&self) -> bool {
        self.confirm_left != 0
    }

    pub fn softkeys(&self) -> [Softkey; 5] {
        let key = Softkey::new;
        let when = |on: bool, label: &str| {
            if on {
                Softkey::new(label)
            } else {
                Softkey::none()
            }
        };
        if self.confirming() {
            return [
                key("Cancel"),
                key("Delete"),
                Softkey::none(),
                Softkey::none(),
                Softkey::none(),
            ];
        }
        if self.blocked().is_some() {
            return [
                key("Close"),
                Softkey::none(),
                Softkey::none(),
                Softkey::none(),
                Softkey::none(),
            ];
        }
        match self.view {
            View::Live => [
                key("Close"),
                key(self.mode.label()),
                key("Note"),
                when(!self.photos.is_empty(), "Review"),
                when(self.camera == Camera::Ready, "Snap"),
            ],
            View::Review => [
                key("Back"),
                when(
                    self.review.size.is_some(),
                    if self.review.actual { "Fit" } else { "1:1" },
                ),
                key("Del"),
                key("Note"),
                when(self.barcode().is_some(), "→Tgt"),
            ],
            View::Note => [
                key("Back"),
                key("Clear"),
                when(self.memo_photo().is_some(), "Mic"),
                when(
                    !self.note.targets.is_empty(),
                    if self.is_linked() { "-Tgt" } else { "+Tgt" },
                ),
                key("Apply"),
            ],
            View::Voice => match &self.memo.phase {
                Phase::Recording(_) | Phase::Full(_) => [
                    key("Drop"),
                    Softkey::none(),
                    Softkey::none(),
                    Softkey::none(),
                    key("Save"),
                ],
                Phase::Playing { .. } => [
                    key("Back"),
                    key("Stop"),
                    Softkey::none(),
                    Softkey::none(),
                    Softkey::none(),
                ],
                Phase::Idle => [
                    key("Back"),
                    when(self.memo.seconds.is_some(), "Play"),
                    if self.memo.seconds.is_some() {
                        key("Del")
                    } else {
                        Softkey::none()
                    },
                    Softkey::none(),
                    key("Rec"),
                ],
                Phase::Loading | Phase::Saving(_) => [
                    key("Back"),
                    Softkey::none(),
                    Softkey::none(),
                    Softkey::none(),
                    Softkey::none(),
                ],
            },
        }
    }

    pub fn barcode(&self) -> Option<&Barcode> {
        self.review.details.as_ref()?.side.barcode.as_ref()
    }

    /// Never a photo from before: its memo would be replaced.
    fn memo_photo(&self) -> Option<&String> {
        self.note.photo.as_ref()
    }

    fn highlighted(&self) -> Option<Link> {
        self.note.targets.get(self.note.row).map(|t| Link {
            kind: t.kind.wire_name().into(),
            value: t.value.clone(),
        })
    }

    pub fn is_linked(&self) -> bool {
        self.note.tag.target.is_some() && self.note.tag.target == self.highlighted()
    }

    pub fn key(&mut self, key: Key, out: &mut Vec<Effect>) {
        if self.confirming() {
            self.confirm_left = 0;
            if key == Key::Soft(1) {
                if self.view == View::Voice {
                    out.push(Effect::Disk(Job::DeleteVoice {
                        base: self.memo.photo.clone(),
                    }));
                } else if let Some(base) = self.photo().cloned() {
                    out.push(Effect::Disk(Job::Delete { base }));
                }
            }
            return;
        }
        if let Key::Soft(slot) = key {
            if self
                .softkeys()
                .get(usize::from(slot))
                .is_none_or(|k| k.label.is_empty())
            {
                return;
            }
        }
        if self.blocked().is_some() {
            if matches!(Self::steer(key), Key::Esc | Key::Backspace | Key::Soft(0)) {
                out.push(Effect::Quit);
            }
            return;
        }
        match self.view {
            View::Live => self.live_key(key, out),
            View::Review => self.review_key(key, out),
            View::Note => self.note_key(key, out),
            View::Voice => self.voice_key(key, out),
        }
        self.settle(out);
    }

    fn in_review(&self) -> bool {
        self.view == View::Review || (self.view != View::Live && self.note_from == View::Review)
    }

    fn steer(key: Key) -> Key {
        match key {
            Key::Char('f' | 'F' | 'w' | 'W' | 'k' | 'K') => Key::Up,
            Key::Char('x' | 'X' | 's' | 'S' | 'j' | 'J') => Key::Down,
            Key::Char('z' | 'Z' | 'a' | 'A' | 'h' | 'H') => Key::Left,
            Key::Char('c' | 'C' | 'd' | 'D' | 'l' | 'L') => Key::Right,
            Key::Char('q' | 'Q') => Key::Backspace,
            Key::Char(' ') => Key::Enter,
            key => key,
        }
    }

    fn live_key(&mut self, key: Key, out: &mut Vec<Effect>) {
        let dim = self.dim;
        match Self::steer(key) {
            Key::Esc | Key::Backspace | Key::Soft(0) => {
                if self.saving() > 0 {
                    self.leaving = Some(LINGER);
                    self.say("Saving...");
                } else {
                    out.push(Effect::Quit);
                }
            }
            Key::Up => self.zoom = (self.zoom * 2).min(4),
            Key::Down => self.zoom = (self.zoom / 2).max(1),
            Key::Left => self.ev = (self.ev - 1).max(-EV_STEPS),
            Key::Right => self.ev = (self.ev + 1).min(EV_STEPS),
            Key::Char('0') => self.dim = !self.dim,
            Key::Soft(1) => self.mode = self.mode.next(),
            Key::Soft(2) => self.open_note(None, out),
            Key::Soft(3) => {
                self.view = View::Review;
                self.review = Review::default();
                self.open_photo(out);
            }
            Key::Soft(4) | Key::Enter if self.camera == Camera::Ready => self.snap(out),
            _ => {}
        }
        if dim != self.dim {
            out.push(Effect::Dim(self.dim));
        }
    }

    fn snap(&mut self, out: &mut Vec<Effect>) {
        // The engine keeps this many at most. More would only be refused there.
        if self.saving() >= 5 {
            return self.say("Wait...");
        }
        self.last_id += 1;
        let id = self.last_id;
        let base = base_name(&(self.clock)(), &self.tag);
        let code_due = self.mode == Mode::Doc;
        self.shots.insert(
            id,
            Shot {
                base,
                tag: self.tag.clone(),
                code_due,
                code: None,
                published: None,
            },
        );
        out.push(Effect::Snap {
            id,
            verb: self.mode.verb(),
        });
    }

    fn open_photo(&mut self, out: &mut Vec<Effect>) {
        let at = self.review.at;
        self.last_open = (self.last_open + 1) % REVIEW_SCAN;
        let id = self.last_open;
        self.review = Review {
            at,
            id,
            ..Review::default()
        };
        let Some(base) = self.photo().cloned() else {
            self.view = View::Live;
            out.push(Effect::Engine("close".into()));
            return;
        };
        out.push(Effect::Disk(Job::Load { base: base.clone() }));
        out.push(Effect::Open { id, base });
    }

    fn review_key(&mut self, key: Key, out: &mut Vec<Effect>) {
        let (w, h) = (VIEW_W as i32, VIEW_H as i32);
        match Self::steer(key) {
            Key::Esc | Key::Backspace | Key::Soft(0) => {
                self.view = View::Live;
                out.push(Effect::Engine("close".into()));
            }
            step @ (Key::Up | Key::Down | Key::Left | Key::Right) if self.review.actual => {
                let (dx, dy) = match step {
                    Key::Up => (0, -h / 3),
                    Key::Down => (0, h / 3),
                    Key::Left => (-w / 3, 0),
                    _ => (w / 3, 0),
                };
                let Some((iw, ih)) = self.review.size else {
                    return;
                };
                let held = |at: i32, view: i32, all: i32| {
                    at.clamp((view / 2).min(all / 2), (all - (view + 1) / 2).max(all / 2))
                };
                self.review.centre = (
                    held(self.review.centre.0 + dx, w, iw),
                    held(self.review.centre.1 + dy, h, ih),
                );
                self.show(out);
            }
            Key::Left if self.review.at > 0 => {
                self.review.at -= 1;
                self.open_photo(out);
            }
            Key::Right if self.review.at + 1 < self.photos.len() => {
                self.review.at += 1;
                self.open_photo(out);
            }
            Key::Soft(1) => {
                self.review.actual = !self.review.actual;
                self.show(out);
            }
            Key::Soft(2) => self.confirm_left = CONFIRM,
            Key::Soft(3) => {
                let photo = self.photo().cloned();
                self.open_note(photo, out);
            }
            Key::Soft(4) => match self.barcode().map(|code| target_of(&code.text)) {
                Some(Some(target)) => out.push(Effect::Push(target)),
                Some(None) => self.say("Not sent: line breaks"),
                None => {}
            },
            _ => {}
        }
    }

    fn show(&mut self, out: &mut Vec<Effect>) {
        let (x, y) = self.review.centre;
        out.push(Effect::Engine(if self.review.actual {
            format!("view 1 {x} {y}")
        } else {
            "view fit".into()
        }));
    }

    fn open_note(&mut self, photo: Option<String>, out: &mut Vec<Effect>) {
        self.note_from = self.view;
        self.view = View::Note;
        let known = match &photo {
            Some(_) => self.review.details.as_ref().map(|d| d.side.tag.clone()),
            None => Some(self.tag.clone()),
        };
        self.note = Note {
            photo,
            due: known.is_none(),
            tag: known.unwrap_or_default(),
            ..Note::default()
        };
        out.push(Effect::ReadTargets);
    }

    fn note_key(&mut self, key: Key, out: &mut Vec<Effect>) {
        self.note.pick = match key {
            Key::Up | Key::Down | Key::PageUp | Key::PageDown | Key::Home | Key::End => Pick::Link,
            Key::Enter | Key::Soft(2) => self.note.pick,
            _ => Pick::Leave,
        };
        let before = self.note.tag.clone();
        self.edit_note(key, out);
        let (note, all) = (&mut self.note, key == Key::Soft(1));
        note.edited.category |= all || note.tag.category != before.category;
        note.edited.slug |= all || note.tag.slug != before.slug;
        note.edited.target |= all || note.tag.target != before.target;
    }

    fn edit_note(&mut self, key: Key, out: &mut Vec<Effect>) {
        // Letters are text here, so only the real arrows steer.
        match key {
            Key::Esc | Key::Soft(0) => self.close_note(),
            Key::Left | Key::Right => {
                let (n, at) = (Category::ALL.len(), self.note.tag.category as usize);
                let step = if key == Key::Right { 1 } else { n - 1 };
                self.note.tag.category = Category::ALL[(at + step) % n];
            }
            Key::Up => self.note.row = self.note.row.saturating_sub(1),
            Key::Down if self.note.row + 1 < self.note.targets.len() => self.note.row += 1,
            Key::PageUp => self.note.row = self.note.row.saturating_sub(TARGET_ROWS),
            Key::PageDown => {
                let last = self.note.targets.len().saturating_sub(1);
                self.note.row = (self.note.row + TARGET_ROWS).min(last);
            }
            Key::Home => self.note.row = 0,
            Key::End => self.note.row = self.note.targets.len().saturating_sub(1),
            Key::Backspace => {
                self.note.tag.slug.pop();
            }
            Key::Char(c) => {
                if let Some(c) = slug_char(c).filter(|_| self.note.tag.slug.len() < SLUG_MAX) {
                    self.note.tag.slug.push(c);
                }
            }
            Key::Soft(1) => self.note.tag = Tag::default(),
            Key::Soft(2) => {
                if let Some(photo) = self.memo_photo().cloned() {
                    self.view = View::Voice;
                    self.memo = Memo {
                        photo: photo.clone(),
                        ..Memo::default()
                    };
                    out.push(Effect::Disk(Job::Load { base: photo }));
                }
            }
            Key::Soft(3) => {
                self.note.tag.target = if self.is_linked() {
                    None
                } else {
                    self.highlighted()
                };
            }
            // It would write the fields that are not read yet as empty.
            Key::Soft(4) | Key::Enter if self.note.due => self.say("Loading the tag..."),
            Key::Soft(4) | Key::Enter => {
                let link = key == Key::Enter
                    && match self.note.pick {
                        Pick::IfNone => self.note.tag.target.is_none(),
                        pick => pick == Pick::Link,
                    };
                let mut tag = std::mem::take(&mut self.note.tag);
                match self.highlighted() {
                    Some(target) if link => {
                        self.say(format!("Linked {}", target.value));
                        tag.target = Some(target);
                    }
                    _ if self.note.photo.is_some() => {}
                    _ => self.say(if tag.is_empty() {
                        "Tag cleared"
                    } else {
                        "Tag set"
                    }),
                }
                match self.note.photo.clone() {
                    None => self.tag = tag,
                    Some(base) => out.push(Effect::Disk(Job::Change {
                        base,
                        change: Change::Tag(tag),
                    })),
                }
                self.close_note();
            }
            _ => {}
        }
    }

    fn close_note(&mut self) {
        self.view = self.note_from;
    }

    fn record(&mut self, out: &mut Vec<Effect>) {
        self.memo.says.clear();
        self.memo.silent = 0;
        self.memo.phase = Phase::Recording(Take::default());
        out.push(Effect::Record(true));
    }

    fn voice_key(&mut self, key: Key, out: &mut Vec<Effect>) {
        let phase = std::mem::take(&mut self.memo.phase);
        match (Self::steer(key), phase) {
            (Key::Esc | Key::Backspace | Key::Soft(0), phase) => {
                match phase {
                    Phase::Recording(_) => out.push(Effect::Record(false)),
                    Phase::Playing { .. } => out.push(Effect::StopPlaying),
                    _ => {}
                }
                self.view = View::Note;
            }
            (Key::Soft(4) | Key::Enter, Phase::Recording(take) | Phase::Full(take))
                if !take.pcm.is_empty() =>
            {
                out.push(Effect::Record(false));
                let job = Job::SaveVoice {
                    base: self.memo.photo.clone(),
                    pcm: take.pcm.clone(),
                    replace: self.memo.seconds.is_some(),
                };
                out.push(Effect::Disk(job));
                self.memo.phase = Phase::Saving(take);
            }
            (Key::Soft(4), Phase::Idle) => self.record(out),
            (Key::Soft(1) | Key::Enter, Phase::Idle) if self.memo.seconds.is_some() => {
                self.memo.says.clear();
                self.memo.phase = Phase::Idle;
                out.push(Effect::Disk(Job::LoadVoice {
                    base: self.memo.photo.clone(),
                }));
            }
            (Key::Soft(1) | Key::Enter, Phase::Playing { .. }) => {
                out.push(Effect::StopPlaying);
                self.memo.phase = Phase::Idle;
            }
            (Key::Soft(2), Phase::Idle) => {
                self.memo.phase = Phase::Idle;
                self.confirm_left = CONFIRM;
            }
            (_, phase) => self.memo.phase = phase,
        }
    }

    pub fn apply(&mut self, msg: Msg, out: &mut Vec<Effect>) {
        match msg {
            Msg::Engine(event) => self.engine(event, out),
            Msg::Published { id, done } => self.published(id, done, out),
            Msg::Changed { base, done } => match done {
                Ok(side) => {
                    if self.photo() == Some(&base) {
                        if let Some(d) = self.review.details.as_mut() {
                            d.side = side;
                        }
                    }
                }
                Err(e) => self.fail("Not saved", &e),
            },
            Msg::Loaded { base, details } => self.loaded(&base, details, out),
            Msg::Deleted { base, done } => match done {
                Ok(()) => {
                    self.photos.retain(|p| *p != base);
                    self.review.at = self.review.at.min(self.photos.len().saturating_sub(1));
                    if self.view == View::Review {
                        self.say("Deleted");
                        self.open_photo(out);
                    }
                }
                Err(e) => self.fail("Not deleted", &e),
            },
            Msg::Listed(photos) => self.photos = photos,
            Msg::VoiceSaved { base, done } => self.voice_saved(&base, done),
            Msg::VoiceLoaded { base, done } => {
                if !self.hidden
                    && self.view == View::Voice
                    && self.memo.photo == base
                    && matches!(self.memo.phase, Phase::Idle)
                {
                    match done {
                        Ok(pcm) => {
                            out.push(Effect::Play(pcm.clone()));
                            self.memo.phase = Phase::Playing { pcm, heard: None };
                        }
                        Err(e) => self.memo.says = e,
                    }
                }
            }
            Msg::VoiceDeleted { base, done } => match done {
                Ok(()) => {
                    self.set_voice(&base, None);
                    if self.view == View::Voice && self.memo.photo == base {
                        self.view = View::Note;
                        self.say("Memo deleted");
                    }
                }
                Err(e) => self.fail("Not deleted", &e),
            },
            Msg::Sound(sound) => self.sound(sound, out),
            Msg::Playing(to) => {
                if let Phase::Playing { heard, .. } = &mut self.memo.phase {
                    *heard = Some((to, 0));
                }
            }
            Msg::Played(outcome) => {
                if matches!(self.memo.phase, Phase::Playing { .. }) {
                    self.memo.phase = Phase::Idle;
                    self.memo.says = match outcome {
                        Outcome::Refused => PLUG_IN.into(),
                        Outcome::Blocked => SPEAKER_BLOCKED.into(),
                        Outcome::Unplugged => UNPLUGGED.into(),
                        Outcome::Failed => "Playback failed".into(),
                        Outcome::Done | Outcome::Stopped => String::new(),
                    };
                }
            }
            Msg::Targets(targets) => {
                self.note.row = self.note.row.min(targets.len().saturating_sub(1));
                self.note.targets = targets;
            }
            Msg::Pushed(done) => match done {
                Ok(()) => self.say("Sent to hub"),
                Err(e) => self.fail("Not sent", &e),
            },
            Msg::Storage(storage) => self.set_storage(storage, out),
            Msg::Hidden(hidden) => {
                self.hidden = hidden;
                if hidden {
                    self.quiet(out);
                }
            }
        }
        if self.leaving.is_some() && self.shots.is_empty() {
            out.push(Effect::Quit);
        }
        self.settle(out);
    }

    fn quiet(&mut self, out: &mut Vec<Effect>) {
        self.confirm_left = 0;
        if std::mem::take(&mut self.dim) {
            out.push(Effect::Dim(false));
        }
        match std::mem::take(&mut self.memo.phase) {
            Phase::Recording(take) => {
                out.push(Effect::Record(false));
                self.memo.phase = Phase::Full(take);
            }
            Phase::Playing { .. } => {
                out.push(Effect::StopPlaying);
                self.memo.phase = Phase::Idle;
            }
            phase => self.memo.phase = phase,
        }
    }

    fn fail(&mut self, what: &str, why: &str) {
        self.say(cz_kit::system::save_error(what, why, 34));
    }

    fn set_storage(&mut self, storage: Storage, out: &mut Vec<Effect>) {
        if storage == self.storage {
            return;
        }
        let was_blocked = self.blocked().is_some();
        self.storage = storage;
        if self.blocked().is_some() {
            self.quiet(out);
            self.memo = Memo::default();
            self.review = Review::default();
            self.photos.clear();
            self.view = View::Live;
            out.push(Effect::Engine("close".into()));
        } else if was_blocked {
            out.push(Effect::Disk(Job::List));
        }
    }

    fn engine(&mut self, event: Event, out: &mut Vec<Effect>) {
        match event {
            Event::Ready { full } => {
                if !full && self.full {
                    self.say("Low memory: 2 MP photos");
                }
                self.full = full;
                self.worked = true;
                self.camera = Camera::Ready;
            }
            Event::Busy => self.camera = Camera::Busy,
            Event::NoCamera => self.camera = Camera::Missing,
            Event::Failed => self.camera = Camera::Failed,
            Event::Frame(score) => {
                let now = ((f32::from(score.min(65_535) as u16) + 1.0).log2() / 12.0).min(1.0);
                // Smooth enough to read, and the mark falls back when the scene changes.
                self.focus += (now - self.focus) * 0.5;
                self.focus_peak = (self.focus_peak - 0.002).max(self.focus);
            }
            Event::Saved { id } => {
                if let Some(shot) = self.shots.get(&id) {
                    let side = Sidecar {
                        tag: shot.tag.clone(),
                        barcode: None,
                    };
                    out.push(Effect::Disk(Job::Publish {
                        id,
                        base: shot.base.clone(),
                        side,
                    }));
                }
            }
            Event::Lost { id, why } => {
                if self.shots.remove(&id).is_some() {
                    match why.as_str() {
                        "wait" => self.say("Wait..."),
                        "camera" => self.say("Camera stopped"),
                        why => self.fail("Not saved", why),
                    }
                }
            }
            Event::Code {
                id,
                symbology,
                text,
            } => self.code(id, Some(Barcode { symbology, text }), out),
            Event::NoCode { id } => self.code(id, None, out),
            Event::Image { id, w, h } => {
                if id == self.review.id {
                    self.review.size = Some((w, h));
                    self.review.centre = (w / 2, h / 2);
                }
            }
            Event::Bad { id } => self.review.bad |= id == self.review.id,
            Event::Shown { .. } => {}
            Event::Gone => {
                self.camera = Camera::Failed;
                if !std::mem::take(&mut self.shots).is_empty() {
                    self.say("Camera stopped");
                }
                if std::mem::take(&mut self.worked) {
                    self.told.clear();
                    out.push(Effect::Restart);
                    if self.view == View::Review {
                        self.open_photo(out);
                    }
                }
            }
        }
    }

    fn code(&mut self, id: u32, code: Option<Barcode>, out: &mut Vec<Effect>) {
        if id & REVIEW_SCAN != 0 {
            if id & !REVIEW_SCAN != self.review.id || self.review.scan != Scan::Running {
                return;
            }
            self.review.scan = Scan::Done;
            if let (Some(code), Some(base)) = (code, self.photo().cloned()) {
                if let Some(d) = self.review.details.as_mut() {
                    d.side.barcode = Some(code.clone());
                }
                out.push(Effect::Disk(Job::Change {
                    base,
                    change: Change::Barcode(code),
                }));
            }
            return;
        }
        if let Some(shot) = self.shots.get_mut(&id) {
            shot.code_due = false;
            shot.code = code;
            self.finish(id, out);
        }
    }

    fn published(
        &mut self,
        id: u32,
        done: Result<(String, Result<(), String>), String>,
        out: &mut Vec<Effect>,
    ) {
        match done {
            Ok((base, noted)) => {
                self.photos.insert(0, base.clone());
                if self.in_review() {
                    self.review.at += 1; // the same photo stays in view
                }
                if let Some(shot) = self.shots.get_mut(&id) {
                    shot.published = Some(base);
                }
                self.say(format!("#{id:02} Saved"));
                if let Err(e) = noted {
                    self.fail("Tag not saved", &e);
                }
                self.finish(id, out);
            }
            Err(e) => {
                self.shots.remove(&id);
                self.fail("Not saved", &e);
            }
        }
    }

    fn finish(&mut self, id: u32, out: &mut Vec<Effect>) {
        if self
            .shots
            .get(&id)
            .is_none_or(|s| s.code_due || s.published.is_none())
        {
            return;
        }
        let Some(Shot {
            published: Some(base),
            code: Some(code),
            ..
        }) = self.shots.remove(&id)
        else {
            return;
        };
        self.say(format!("#{id:02} Saved  Code"));
        out.push(Effect::Disk(Job::Change {
            base,
            change: Change::Barcode(code),
        }));
    }

    fn loaded(&mut self, base: &str, details: Details, out: &mut Vec<Effect>) {
        if self.view == View::Voice
            && self.memo.photo == base
            && matches!(self.memo.phase, Phase::Idle | Phase::Loading)
        {
            self.memo.seconds = details.voice;
            match details.voice {
                Some(_) => self.memo.phase = Phase::Idle,
                None if !self.hidden && self.memo.says.is_empty() => self.record(out),
                None => self.memo.phase = Phase::Idle,
            }
        }
        if self.in_review() && self.photo().is_some_and(|p| p == base) {
            if details.side.barcode.is_some() {
                self.review.scan = Scan::Done;
            }
            let note = &mut self.note;
            if note.photo.as_deref() == Some(base) && std::mem::take(&mut note.due) {
                let tag = details.side.tag.clone();
                if !note.edited.category {
                    note.tag.category = tag.category;
                }
                if !note.edited.slug {
                    note.tag.slug = tag.slug;
                }
                if !note.edited.target {
                    note.tag.target = tag.target;
                }
            }
            self.review.details = Some(details);
        }
    }

    fn set_voice(&mut self, base: &str, seconds: Option<f32>) {
        if self.memo.photo == base {
            self.memo.seconds = seconds;
        }
        if self.photo().is_some_and(|p| p == base) {
            if let Some(d) = self.review.details.as_mut() {
                d.voice = seconds;
            }
        }
    }

    fn voice_saved(&mut self, base: &str, done: Result<f32, String>) {
        let here = self.view == View::Voice && self.memo.photo == base;
        match done {
            Ok(seconds) => {
                self.set_voice(base, Some(seconds));
                self.say(format!("Voice {seconds:.0} s"));
                if here {
                    self.view = View::Note;
                    self.memo.phase = Phase::Idle;
                }
            }
            Err(e) => match std::mem::take(&mut self.memo.phase) {
                Phase::Saving(take) if here => {
                    self.memo.phase = Phase::Full(take); // try again, or drop it
                    self.memo.says = cz_kit::system::save_error("Not saved", &e, 40);
                }
                phase => {
                    self.memo.phase = phase;
                    self.fail("Memo not saved", &e);
                }
            },
        }
    }

    fn sound(&mut self, sound: Option<Vec<i16>>, out: &mut Vec<Effect>) {
        let Phase::Recording(take) = &mut self.memo.phase else {
            return;
        };
        self.memo.silent = 0;
        let more = match &sound {
            Some(chunk) => take.add(chunk),
            None => false,
        };
        if more {
            return;
        }
        let take = std::mem::take(take);
        out.push(Effect::Record(false));
        if take.pcm.is_empty() {
            self.memo.says = "No microphone".into();
            self.memo.phase = Phase::Idle;
        } else {
            self.memo.phase = Phase::Full(take);
        }
    }

    /// Every [`TICK_MS`]. True when the screen changed.
    pub fn tick(&mut self, out: &mut Vec<Effect>) -> bool {
        let mut changed = false;
        if matches!(self.memo.phase, Phase::Recording(_)) {
            self.memo.silent += 1;
            if self.memo.silent > SILENT {
                self.sound(None, out);
                changed = true;
            }
        }
        let mut count = |left: &mut u32| {
            if *left > 0 {
                *left -= 1;
                changed |= *left == 0;
            }
        };
        count(&mut self.toast_left);
        count(&mut self.confirm_left);
        if self.toast_left == 0 {
            self.toast.clear();
        }
        if let Some(left) = self.leaving.as_mut() {
            *left = left.saturating_sub(1);
            if *left == 0 {
                out.push(Effect::Quit);
            }
        }
        if let Phase::Playing {
            heard: Some((_, ticks)),
            ..
        } = &mut self.memo.phase
        {
            *ticks += 1;
            changed = true;
        }
        let r = &mut self.review;
        if self.view == View::Review
            && !self.hidden
            && r.scan == Scan::Due
            && r.size.is_some()
            && r.details.is_some()
        {
            r.dwell += 1;
            if r.dwell >= DWELL {
                r.scan = Scan::Running;
                out.push(Effect::Engine(format!("scan {}", REVIEW_SCAN | r.id)));
            }
        }
        changed
    }
}

/// Set in the id of a `scan`, to tell it from a new photo's.
const REVIEW_SCAN: u32 = 1 << 30;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::voice;

    const STAMP: &str = "20261221-101500";

    struct Rig {
        m: Model,
        out: Vec<Effect>,
    }

    impl Rig {
        fn new(storage: Storage) -> Self {
            let mut r = Self {
                m: Model::new(storage, || STAMP.into()),
                out: Vec::new(),
            };
            r.m.start(&mut r.out);
            r
        }

        fn ready() -> Self {
            let mut r = Self::new(Storage::Local);
            r.event(Event::Ready { full: true });
            r
        }

        fn reviewing(details: Details) -> Self {
            let mut r = Self::ready();
            r.send(Msg::Listed(vec!["b".into(), "a".into()]));
            r.key(Key::Soft(3));
            r.opened(details);
            r
        }

        fn opened(&mut self, details: Details) {
            let base = self.m.photo().unwrap().clone();
            let id = self.m.last_open;
            self.send(Msg::Loaded { base, details });
            self.event(Event::Image {
                id,
                w: 3280,
                h: 2464,
            });
        }

        fn key(&mut self, key: Key) -> String {
            self.out.clear();
            self.m.key(key, &mut self.out);
            format!("{:?}", self.out)
        }

        fn send(&mut self, msg: Msg) -> String {
            self.out.clear();
            self.m.apply(msg, &mut self.out);
            format!("{:?}", self.out)
        }

        fn event(&mut self, event: Event) -> String {
            self.send(Msg::Engine(event))
        }

        fn ticks(&mut self, n: u32) -> String {
            self.out.clear();
            for _ in 0..n {
                self.m.tick(&mut self.out);
            }
            format!("{:?}", self.out)
        }

        fn labels(&self) -> String {
            self.m
                .softkeys()
                .iter()
                .map(|k| k.label.clone())
                .collect::<Vec<_>>()
                .join("|")
        }

        fn shoot(&mut self, base: &str) {
            self.event(Event::Ready { full: true });
            assert!(self.key(Key::Soft(4)).contains("Snap"));
            let id = self.m.taken();
            assert!(self.event(Event::Saved { id }).contains("Publish"));
            self.send(Msg::Published {
                id,
                done: Ok((base.into(), Ok(()))),
            });
        }
    }

    fn voice(seconds: f32) -> Details {
        Details {
            voice: Some(seconds),
            ..Details::default()
        }
    }

    fn code(text: &str) -> Barcode {
        Barcode {
            symbology: "QR-Code".into(),
            text: text.into(),
        }
    }

    #[test]
    fn a_locked_vault_stops_everything() {
        let mut r = Rig::new(Storage::Blocked(cz_hub::vault::LOCKED.into()));
        assert!(r.out.is_empty(), "no camera, no list: {:?}", r.out);
        assert_eq!(r.labels(), "Close||||");
        assert_eq!(r.m.screen().banner, "Unlock Storage Vault first");
        for key in [
            Key::Enter,
            Key::Soft(1),
            Key::Soft(2),
            Key::Soft(3),
            Key::Soft(4),
            Key::Char(' '),
            Key::Char('0'),
        ] {
            assert_eq!(r.key(key), "[]", "{key:?}");
        }
        let got = r.send(Msg::Storage(Storage::Vault));
        assert!(
            got.contains("List") && got.contains("live 1 0.0 0"),
            "{got}"
        );
        assert!(r.key(Key::Esc).contains("Quit"));
    }

    #[test]
    fn locking_in_the_middle_of_a_memo_drops_it() {
        let mut r = Rig::reviewing(Details::default());
        r.key(Key::Soft(3));
        r.key(Key::Soft(2));
        r.send(Msg::Loaded {
            base: "b".into(),
            details: Details::default(),
        });
        r.send(Msg::Sound(Some(vec![9; 1600])));
        let got = r.send(Msg::Storage(Storage::Blocked(cz_hub::vault::LOCKED.into())));
        assert!(
            got.contains("Record(false)") && got.contains("close"),
            "{got}"
        );
        assert!(matches!(r.m.memo.phase, Phase::Loading));
        assert!(r.m.photos.is_empty());
        assert_eq!(r.labels(), "Close||||");
    }

    #[test]
    fn soft_keys_keep_their_places() {
        let mut r = Rig::new(Storage::Local);
        assert_eq!(
            r.labels(),
            "Close|STD|Note||",
            "no photo to review, no camera yet"
        );
        assert_eq!(r.key(Key::Soft(3)), "[]");
        r.event(Event::Ready { full: true });
        assert_eq!(r.labels(), "Close|STD|Note||Snap");
        r.key(Key::Soft(2));
        assert_eq!(
            r.labels(),
            "Back|Clear|||Apply",
            "no photo for a memo, no target"
        );
        r.key(Key::Esc);
        r.shoot("x");
        assert_eq!(r.labels(), "Close|STD|Note|Review|Snap");
        r.key(Key::Soft(3));
        r.opened(Details::default());
        assert_eq!(r.labels(), "Back|1:1|Del|Note|");
        r.key(Key::Soft(3));
        assert_eq!(r.labels(), "Back|Clear|Mic||Apply");
    }

    #[test]
    fn zoom_and_exposure_stop_at_their_ends() {
        let mut r = Rig::ready();
        assert!(
            r.key(Key::Up).contains("live 2 0.0 1"),
            "zoomed in, it meters the middle"
        );
        r.event(Event::Ready { full: true });
        assert!(r.key(Key::Char('f')).contains("live 4 0.0 1"));
        assert_eq!(r.key(Key::Up), "[]");
        r.key(Key::Down);
        assert!(r.key(Key::Down).contains("live 1 0.0 0"));
        for _ in 0..9 {
            r.key(Key::Right);
        }
        assert_eq!(r.m.told, "live 1 2.0 0");
        for _ in 0..20 {
            r.key(Key::Char('z'));
        }
        assert_eq!(r.m.told, "live 1 -2.0 0");
        r.key(Key::Soft(1));
        assert_eq!(
            (r.labels().as_str(), r.m.told.as_str()),
            ("Close|DOC|Note||", "live 1 -2.0 1")
        );
    }

    #[test]
    fn a_photo_keeps_the_tag_it_was_taken_with() {
        let mut r = Rig::ready();
        r.key(Key::Soft(2));
        r.key(Key::Right);
        for c in "2F-/i8".chars() {
            r.key(Key::Char(c));
        }
        r.key(Key::Enter);
        assert_eq!(
            (r.m.view, r.m.tag.slug.as_str(), r.m.tag.category),
            (View::Live, "2f-i8", Category::Port)
        );
        assert_eq!(r.key(Key::Soft(4)), "[]", "the camera is not back yet");
        r.event(Event::Ready { full: true });
        r.key(Key::Soft(4));
        r.key(Key::Soft(2));
        r.key(Key::Soft(1));
        r.key(Key::Soft(4));
        assert!(r.m.tag.is_empty());
        let got = r.event(Event::Saved { id: 1 });
        assert!(
            got.contains("20261221-101500_port_2f-i8") && got.contains("category: Port"),
            "{got}"
        );
    }

    #[test]
    fn leaving_a_note_keeps_the_old_tag() {
        let mut r = Rig::ready();
        r.key(Key::Soft(2));
        r.key(Key::Right);
        r.key(Key::Char('a'));
        r.key(Key::Backspace);
        assert_eq!(r.m.view, View::Note, "Backspace edits");
        r.key(Key::Soft(0));
        assert!(r.m.tag.is_empty());
    }

    #[test]
    fn a_document_barcode_goes_in_whichever_comes_first() {
        for code_first in [true, false] {
            let mut r = Rig::ready();
            r.key(Key::Soft(1));
            assert!(r.key(Key::Soft(4)).contains("doc"));
            r.event(Event::Saved { id: 1 });
            let code = Event::Code {
                id: 1,
                symbology: "QR-Code".into(),
                text: "SN-1".into(),
            };
            let published = Msg::Published {
                id: 1,
                done: Ok(("x".into(), Ok(()))),
            };
            let got = if code_first {
                r.event(code);
                r.send(published)
            } else {
                r.send(published);
                assert_eq!(r.m.toast(), "#01 Saved");
                r.event(code)
            };
            assert!(got.contains("Barcode(") && got.contains("SN-1"), "{got}");
            assert_eq!(r.m.toast(), "#01 Saved  Code");
            assert!(r.m.shots.is_empty());
        }
    }

    #[test]
    fn leaving_waits_for_photos_but_not_for_ever() {
        let mut r = Rig::ready();
        r.key(Key::Soft(4));
        assert!(!r.key(Key::Esc).contains("Quit"));
        assert_eq!(r.m.toast(), "Saving...");
        r.event(Event::Saved { id: 1 });
        assert!(r
            .send(Msg::Published {
                id: 1,
                done: Ok(("x".into(), Ok(())))
            })
            .contains("Quit"));
        let mut r = Rig::ready();
        r.key(Key::Soft(4));
        r.key(Key::Esc);
        assert!(!r.ticks(LINGER - 1).contains("Quit"));
        assert!(r.ticks(1).contains("Quit"));
    }

    #[test]
    fn deleting_requires_a_different_second_key() {
        let mut r = Rig::reviewing(Details::default());
        assert_eq!(r.key(Key::Soft(2)), "[]");
        assert_eq!(r.labels(), "Cancel|Delete|||");
        r.ticks(CONFIRM);
        assert!(r.labels().contains("|Del|"));
        r.key(Key::Soft(2));
        assert_eq!(r.key(Key::Soft(2)), "[]", "repeat cancels");
        r.key(Key::Right);
        assert!(r.labels().contains("|Del|"), "another photo");
        r.key(Key::Soft(2));
        assert!(r.key(Key::Soft(1)).contains("Delete { base: \"a\" }"));
        r.send(Msg::Deleted {
            base: "a".into(),
            done: Ok(()),
        });
        assert_eq!(
            (r.m.photo().unwrap().as_str(), r.m.view),
            ("b", View::Review)
        );
        r.send(Msg::Deleted {
            base: "b".into(),
            done: Ok(()),
        });
        assert_eq!(r.m.view, View::Live, "nothing left to see");
    }

    #[test]
    fn review_looks_for_a_barcode_once_and_late_answers_are_ignored() {
        let mut r = Rig::reviewing(Details::default());
        let got = r.ticks(20);
        assert_eq!(got.matches("scan").count(), 1, "{got}");
        let id = REVIEW_SCAN | r.m.last_open;
        r.key(Key::Right);
        assert_eq!(
            r.event(Event::Code {
                id,
                symbology: "X".into(),
                text: "old".into()
            }),
            "[]"
        );
        r.opened(Details::default());
        r.ticks(DWELL);
        let id = REVIEW_SCAN | r.m.last_open;
        let got = r.event(Event::Code {
            id,
            symbology: "EAN-13".into(),
            text: "4006381333931".into(),
        });
        assert!(
            got.contains("base: \"a\"") && got.contains("4006381333931"),
            "{got}"
        );
        assert!(r.labels().ends_with("→Tgt"));
        assert!(r.key(Key::Soft(4)).contains("Push"));
        let side = Sidecar {
            barcode: Some(code("known")),
            ..Sidecar::default()
        };
        let mut r = Rig::reviewing(Details { side, voice: None });
        assert_eq!(r.ticks(50), "[]", "already decoded");
    }

    #[test]
    fn actual_size_pans_inside_the_photo() {
        let mut r = Rig::reviewing(Details::default());
        assert!(r.key(Key::Soft(1)).contains("view 1 1640 1232"));
        for _ in 0..60 {
            r.key(Key::Left);
            r.key(Key::Up);
        }
        assert_eq!(r.m.review.centre, (94, 70));
        assert_eq!(r.m.review.at, 0, "panning does not change the photo");
        assert!(r.key(Key::Soft(1)).contains("view fit"));
        r.key(Key::Right);
        assert_eq!(r.m.review.at, 1);
    }

    #[test]
    fn a_barcode_keeps_its_kind_on_the_bus() {
        for (text, kind) in [
            ("https://10.0.0.1/x?a=1", "uri"),
            ("10.0.0.1", "host"),
            ("10.0.0.0/24\n", "cidr"),
            ("00-1A-2B-3C-4D-5E", "mac"),
            ("sw1.example.com", "host"),
            ("SN12345", "text"),
            ("two words://x", "text"),
        ] {
            let t = target_of(text).unwrap();
            assert_eq!(
                (t.kind.wire_name(), t.source.as_str()),
                (kind, SOURCE),
                "{text}"
            );
        }
        for bad in ["", " \n", "a\nrm -rf /", "a\x1b[0m"] {
            assert!(target_of(bad).is_none(), "{bad:?}");
        }
    }

    fn memo(details: Details) -> Rig {
        let mut r = Rig::reviewing(details.clone());
        r.key(Key::Soft(3));
        r.key(Key::Soft(2));
        assert_eq!(r.m.memo.photo, "b");
        r.send(Msg::Loaded {
            base: "b".into(),
            details,
        });
        r
    }

    #[test]
    fn a_memo_records_at_once_and_stops_at_twenty_seconds() {
        let mut r = memo(Details::default());
        assert!(format!("{:?}", r.out).contains("Record(true)"));
        assert_eq!(r.labels(), "Drop||||Save");
        for _ in 0..199 {
            assert_eq!(r.send(Msg::Sound(Some(vec![100; 1600]))), "[]");
        }
        assert!(r
            .send(Msg::Sound(Some(vec![100; 1600])))
            .contains("Record(false)"));
        assert_eq!(
            r.send(Msg::Sound(Some(vec![100; 1600]))),
            "[]",
            "sound still on its way"
        );
        assert_eq!(
            (
                r.labels().as_str(),
                r.m.screen().voice.unwrap().time.as_str()
            ),
            ("Drop||||Save", "00:20 / 00:20")
        );
        assert!(matches!(&r.m.memo.phase, Phase::Full(t) if t.pcm.len() == voice::MAX_SAMPLES));
        assert!(r.key(Key::Soft(4)).contains("SaveVoice"));
        r.send(Msg::VoiceSaved {
            base: "b".into(),
            done: Ok(20.0),
        });
        assert_eq!((r.m.view, r.m.toast()), (View::Note, "Voice 20 s"));
        assert_eq!(r.m.review.details.as_ref().unwrap().voice, Some(20.0));
    }

    #[test]
    fn a_memo_delete_is_cancelled_by_escape_and_key_repeat() {
        let mut r = memo(voice(2.0));
        for key in [Key::Esc, Key::Soft(2), Key::Soft(4)] {
            r.key(Key::Soft(2));
            assert_eq!(r.m.screen().strip, "Delete memo?");
            assert_eq!(r.key(key), "[]");
            assert_eq!(r.labels(), "Back|Play|Del||Rec");
        }
        r.key(Key::Soft(2));
        assert!(r.key(Key::Soft(1)).contains("DeleteVoice"));
    }

    #[test]
    fn a_hidden_window_cannot_start_late_audio() {
        let mut r = Rig::reviewing(Details::default());
        r.key(Key::Soft(3));
        r.key(Key::Soft(2));
        r.send(Msg::Hidden(true));
        assert_eq!(
            r.send(Msg::Loaded {
                base: "b".into(),
                details: Details::default()
            }),
            "[]"
        );
        assert_eq!(
            r.send(Msg::VoiceLoaded {
                base: "b".into(),
                done: Ok(vec![0; 100])
            }),
            "[]"
        );
    }

    #[test]
    fn a_dropped_memo_touches_no_file() {
        let mut r = memo(Details::default());
        r.send(Msg::Sound(Some(vec![100; 1600])));
        let got = r.key(Key::Soft(0));
        assert_eq!(got, "[Record(false)]");
        assert!(matches!(r.m.memo.phase, Phase::Loading));
        assert_eq!(r.m.view, View::Note);
    }

    #[test]
    fn a_memo_that_cannot_be_saved_can_be_tried_again() {
        let mut r = memo(Details::default());
        r.send(Msg::Sound(Some(vec![100; 1600])));
        r.key(Key::Enter);
        r.send(Msg::VoiceSaved {
            base: "b".into(),
            done: Err("No space left on device".into()),
        });
        assert_eq!(r.labels(), "Drop||||Save");
        assert!(r.key(Key::Soft(4)).contains("SaveVoice"));
    }

    #[test]
    fn a_silent_microphone_is_reported() {
        let mut r = memo(Details::default());
        assert!(r.ticks(SILENT + 1).contains("Record(false)"));
        assert_eq!(r.m.screen().voice.unwrap().state, "No microphone");
        assert_eq!(r.labels(), "Back||||Rec");
    }

    #[test]
    fn a_memo_that_does_not_play_says_why() {
        let mut r = memo(voice(5.2));
        assert_eq!(r.labels(), "Back|Play|Del||Rec");
        assert!(r.key(Key::Soft(1)).contains("LoadVoice"));
        assert!(r
            .send(Msg::VoiceLoaded {
                base: "b".into(),
                done: Ok(vec![5; 16_000])
            })
            .contains("Play("));
        assert_eq!(r.labels(), "Back|Stop|||");
        for (to, says) in [
            (AudioOutput::Headphones, "Playing to headphones"),
            (AudioOutput::Speaker, "Playing on the speaker"),
        ] {
            r.send(Msg::Playing(to));
            assert_eq!(r.m.screen().voice.unwrap().state, says);
        }
        for (outcome, says) in [
            (Outcome::Refused, "Plug in headphones (speaker off)"),
            (Outcome::Blocked, "Stealth/Passive: headphones only"),
            (Outcome::Unplugged, "Headphones came out"),
            (Outcome::Failed, "Playback failed"),
            (Outcome::Done, "Memo"),
        ] {
            r.m.memo.phase = Phase::Playing {
                pcm: vec![5; 16_000],
                heard: Some((AudioOutput::Headphones, 3)),
            };
            r.send(Msg::Played(outcome));
            assert_eq!(r.m.screen().voice.unwrap().state, says);
            assert_eq!(r.labels(), "Back|Play|Del||Rec");
        }
    }

    #[test]
    fn hiding_stops_the_camera_the_microphone_and_the_sound() {
        let mut r = Rig::ready();
        assert!(r.send(Msg::Hidden(true)).contains("pause"));
        assert!(r.send(Msg::Hidden(false)).contains("live 1"));
        let mut r = memo(Details::default());
        r.send(Msg::Sound(Some(vec![100; 1600])));
        assert!(r.send(Msg::Hidden(true)).contains("Record(false)"));
        assert_eq!(r.labels(), "Drop||||Save", "what was said is kept");
        let mut r = memo(voice(5.0));
        r.m.memo.phase = Phase::Playing {
            pcm: vec![5; 16_000],
            heard: Some((AudioOutput::Speaker, 3)),
        };
        assert!(r.send(Msg::Hidden(true)).contains("StopPlaying"));
    }

    #[test]
    fn a_dead_engine_is_started_again_once() {
        let mut r = Rig::ready();
        r.key(Key::Soft(4));
        let got = r.event(Event::Gone);
        assert!(got.contains("Restart") && got.contains("live 1"), "{got}");
        assert_eq!((r.m.toast(), r.m.saving()), ("Camera stopped", 0));
        assert_eq!(r.event(Event::Gone), "[]", "it does not even start");
        assert_eq!(r.m.screen().banner, "Camera failed");
    }

    #[test]
    fn a_target_is_linked_and_unlinked() {
        let mut r = Rig::ready();
        assert!(r.key(Key::Soft(2)).contains("ReadTargets"));
        let targets = ["10.0.0.1", "sw1.example.com"]
            .iter()
            .map(|t| Target::parse(t, "t", "").unwrap())
            .collect();
        r.send(Msg::Targets(targets));
        assert_eq!(r.labels(), "Back|Clear||+Tgt|Apply");
        for (key, row) in [
            (Key::PageDown, 1),
            (Key::PageUp, 0),
            (Key::End, 1),
            (Key::Home, 0),
        ] {
            r.key(key);
            assert_eq!(r.m.note.row, row);
        }
        r.key(Key::Down);
        r.key(Key::Down);
        r.key(Key::Soft(3));
        assert_eq!(
            r.m.note.tag.target,
            Some(Link {
                kind: "host".into(),
                value: "sw1.example.com".into()
            })
        );
        assert_eq!(r.labels(), "Back|Clear||-Tgt|Apply");
        assert_eq!(
            r.m.screen().note.unwrap().rows[1],
            ("host".into(), "sw1.example.com".into(), true)
        );
        r.key(Key::Soft(3));
        assert!(r.m.note.tag.target.is_none());
    }

    fn hub(r: &mut Rig) {
        let targets = ["10.0.0.1", "10.0.0.2"]
            .iter()
            .map(|t| Target::parse(t, "t", "").unwrap())
            .collect();
        r.send(Msg::Targets(targets));
    }

    fn host(value: &str) -> Option<Link> {
        Some(Link {
            kind: "host".into(),
            value: value.into(),
        })
    }

    fn port_tag(target: Option<Link>) -> Details {
        let tag = Tag {
            category: Category::Port,
            slug: "sw1".into(),
            target,
        };
        Details {
            side: Sidecar { tag, barcode: None },
            voice: None,
        }
    }

    fn written(r: &Rig) -> &Tag {
        match &r.out[..] {
            [Effect::Disk(Job::Change {
                change: Change::Tag(tag),
                ..
            }), ..] => tag,
            out => panic!("{out:?}"),
        }
    }

    #[test]
    fn a_tag_for_the_next_photos_has_no_memo() {
        let mut r = Rig::ready();
        r.shoot("old");
        r.key(Key::Soft(2));
        assert_eq!(r.m.memo_photo(), None);
        assert_eq!(r.labels(), "Back|Clear|||Apply");
        assert_eq!(r.key(Key::Soft(2)), "[]");
        assert_eq!(r.m.view, View::Note);
        assert_eq!(r.m.screen().note.unwrap().title, "Next photos");
    }

    /// `Note` is open before the disk has answered.
    fn early_note() -> Rig {
        let mut r = Rig::ready();
        r.send(Msg::Listed(vec!["b".into(), "a".into()]));
        r.key(Key::Soft(3));
        r.key(Key::Soft(3));
        assert_eq!(r.m.view, View::Note);
        r
    }

    fn arrives(r: &mut Rig, base: &str, details: Details) {
        r.send(Msg::Loaded {
            base: base.into(),
            details,
        });
    }

    #[test]
    fn a_note_that_opens_early_keeps_the_tag_of_the_photo() {
        let mut r = early_note();
        assert!(r.m.note.tag.is_empty());
        for key in [Key::Enter, Key::Soft(4)] {
            assert_eq!(r.key(key), "[]", "nothing is written yet");
            assert_eq!((r.m.view, r.m.toast()), (View::Note, "Loading the tag..."));
        }
        arrives(&mut r, "a", port_tag(None));
        assert!(r.m.note.tag.is_empty(), "another photo");
        arrives(&mut r, "b", port_tag(host("10.0.0.1")));
        assert_eq!(r.m.note.tag, port_tag(host("10.0.0.1")).side.tag);
        assert!(r.m.review.details.is_some());
        r.key(Key::Soft(4));
        assert_eq!(*written(&r), port_tag(host("10.0.0.1")).side.tag);
        assert_eq!(r.m.view, View::Review);
    }

    #[test]
    fn what_was_edited_before_the_tag_came_stays() {
        let mut r = early_note();
        for c in "ab".chars() {
            r.key(Key::Char(c));
        }
        arrives(&mut r, "b", port_tag(host("10.0.0.1")));
        r.key(Key::Enter);
        let tag = written(&r);
        assert_eq!((tag.category, tag.slug.as_str()), (Category::Port, "ab"));
        assert_eq!(tag.target, host("10.0.0.1"));

        // Clear is an edit of every field.
        let mut r = early_note();
        r.key(Key::Soft(1));
        arrives(&mut r, "b", port_tag(host("10.0.0.1")));
        r.key(Key::Soft(4));
        assert!(written(&r).is_empty());

        // The memo reads the photo again, which changes nothing in the note.
        let mut r = early_note();
        arrives(&mut r, "b", port_tag(None));
        r.key(Key::Backspace);
        r.key(Key::Soft(2));
        arrives(&mut r, "b", port_tag(None));
        assert_eq!((r.m.view, r.m.note.tag.slug.as_str()), (View::Voice, "sw"));
    }

    #[test]
    fn enter_links_the_target_in_the_frame() {
        let mut r = Rig::reviewing(port_tag(None));
        r.key(Key::Soft(3));
        hub(&mut r);
        r.key(Key::Enter);
        assert_eq!(written(&r).target, host("10.0.0.1"));
        assert_eq!(written(&r).slug, "sw1");
        assert_eq!((r.m.view, r.m.toast()), (View::Review, "Linked 10.0.0.1"));

        // Another one is linked: only a target that the user went to replaces it.
        for (keys, target) in [
            (vec![], "10.0.0.9"),
            (vec![Key::Down], "10.0.0.2"),
            (vec![Key::Down, Key::Char('x')], "10.0.0.9"),
            (vec![Key::Char('x'), Key::Down], "10.0.0.2"),
        ] {
            let mut r = Rig::reviewing(port_tag(host("10.0.0.9")));
            r.key(Key::Soft(3));
            hub(&mut r);
            for key in &keys {
                r.key(*key);
            }
            r.key(Key::Enter);
            assert_eq!(written(&r).target, host(target), "{keys:?}");
        }

        // A typed name, an unlinked target and the Apply key say what they mean.
        for keys in [
            vec![Key::Char('a'), Key::Enter],
            vec![Key::Soft(3), Key::Soft(3), Key::Enter],
            vec![Key::Down, Key::Soft(4)],
        ] {
            let mut r = Rig::ready();
            r.key(Key::Soft(2));
            hub(&mut r);
            for key in &keys {
                r.key(*key);
            }
            assert_eq!((r.m.view, &r.m.tag.target), (View::Live, &None), "{keys:?}");
        }
    }

    #[test]
    fn q_goes_back_but_is_a_letter_in_a_name() {
        let mut r = Rig::new(Storage::Blocked(cz_hub::vault::LOCKED.into()));
        assert!(r.key(Key::Char('q')).contains("Quit"));
        let mut r = Rig::reviewing(Details::default());
        r.key(Key::Soft(3));
        r.key(Key::Char('q'));
        assert_eq!((r.m.view, r.m.note.tag.slug.as_str()), (View::Note, "q"));
        r.key(Key::Soft(2));
        r.key(Key::Char('Q'));
        assert_eq!(r.m.view, View::Note);
        r.key(Key::Esc);
        r.key(Key::Char('q'));
        assert_eq!(r.m.view, View::Live);
        assert!(r.key(Key::Char('Q')).contains("Quit"));
    }

    #[test]
    fn dim_is_switched_and_shown() {
        let mut r = Rig::ready();
        assert_eq!(r.key(Key::Char('0')), "[Dim(true)]");
        assert_eq!(r.m.screen().right[2].value, "Dim");
        assert_eq!(r.key(Key::Char('0')), "[Dim(false)]");
    }

    #[test]
    fn low_memory_is_said_once() {
        let mut r = Rig::new(Storage::Local);
        r.event(Event::Ready { full: false });
        assert_eq!(r.m.toast(), "Low memory: 2 MP photos");
        r.ticks(TOAST);
        assert_eq!(r.m.toast(), "");
        r.event(Event::Ready { full: false });
        assert_eq!(r.m.toast(), "");
        for (event, banner) in [
            (Event::Busy, "Camera busy"),
            (Event::NoCamera, "No camera found"),
        ] {
            r.event(event);
            assert_eq!(r.m.screen().banner, banner);
            assert!(r.labels().ends_with('|'), "no Snap");
        }
    }
}
