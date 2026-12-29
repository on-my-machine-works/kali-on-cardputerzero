//! What the window shows for a [`Model`], as plain data.

use cz_kit::audio::AudioOutput;
use cz_kit::{fit_px, fit_title_px, Tone};

use crate::state::{Camera, Memo, Model, Phase, Storage, View, TARGET_ROWS};
use crate::store::{Category, Tag};
use crate::voice::{self, MAX_SECONDS};

const RAIL_PX: u32 = 53;
const STRIP_PX: u32 = 176;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Field {
    pub heading: &'static str,
    pub hint: &'static str,
    pub value: String,
    pub detail: String,
    pub tone: Tone,
}

impl Field {
    fn empty(heading: &'static str) -> Self {
        Self {
            tone: Tone::Dim,
            ..Self::new(heading, "None")
        }
    }

    fn new(heading: &'static str, value: impl AsRef<str>) -> Self {
        Self {
            heading,
            value: fit_px(value.as_ref(), RAIL_PX),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Screen {
    pub left: [Field; 3],
    pub right: [Field; 3],
    pub pan: bool,
    pub show_rails: bool,
    pub strip: String,
    pub banner: String,
    pub hint: String,
    pub focus: Option<(f32, f32)>,
    pub note: Option<Note>,
    pub voice: Option<Voice>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Note {
    pub title: String,
    pub category: usize,
    pub slug: String,
    pub link: String,
    pub rows: Vec<(String, String, bool)>,
    pub row: usize,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Voice {
    pub title: String,
    pub state: String,
    pub recording: bool,
    pub time: String,
    pub progress: f32,
    pub level: f32,
}

fn clock(seconds: f32) -> String {
    format!("{:02}:{:02}", seconds as u32 / 60, seconds as u32 % 60)
}

fn voice(m: &Memo) -> Voice {
    let cap = MAX_SECONDS as f32;
    let (state, at, all, level) = match &m.phase {
        Phase::Loading => ("", 0.0, cap, 0.0),
        Phase::Idle => (
            if m.seconds.is_some() {
                "Memo"
            } else {
                "No memo"
            },
            0.0,
            m.seconds.unwrap_or(cap),
            0.0,
        ),
        Phase::Recording(take) => ("Recording", voice::length(take.pcm.len()), cap, take.level),
        Phase::Full(take) if take.pcm.len() >= voice::MAX_SAMPLES => {
            ("20 s is the limit: save or drop", cap, cap, 0.0)
        }
        Phase::Full(take) => (
            "Stopped: save or drop",
            voice::length(take.pcm.len()),
            cap,
            0.0,
        ),
        Phase::Saving(take) => ("Saving...", voice::length(take.pcm.len()), cap, 0.0),
        Phase::Playing { pcm, heard } => {
            let all = voice::length(pcm.len());
            let ticks = heard.map_or(0, |(_, ticks)| ticks);
            let at = (ticks as f32 * crate::state::TICK_MS as f32 / 1000.0).min(all);
            let from = (at * voice::RATE as f32) as usize;
            let to = (from + voice::RATE as usize / 10).min(pcm.len());
            (
                match heard {
                    None => "Playing",
                    Some((AudioOutput::Headphones, _)) => "Playing to headphones",
                    Some((AudioOutput::Speaker, _)) => "Playing on the speaker",
                },
                at,
                all,
                voice::level(&pcm[from.min(to)..to]),
            )
        }
    };
    Voice {
        title: fit_px(&m.photo, 300),
        state: fit_title_px(if m.says.is_empty() { state } else { &m.says }, 185),
        recording: matches!(m.phase, Phase::Recording(_)),
        time: format!("{} / {}", clock(at), clock(all)),
        progress: if all > 0.0 { (at / all).min(1.0) } else { 0.0 },
        level,
    }
}

impl Model {
    fn context_rail(&self, tag: Option<&Tag>) -> [Field; 3] {
        let mut storage = if self.storage == Storage::Vault {
            Field {
                tone: Tone::Ok,
                ..Field::new("Storage", "Vault")
            }
        } else {
            Field::new("Storage", "Local")
        };
        let saving = self.saving();
        if saving > 0 {
            storage.detail = format!("Saving {saving}");
        }

        let mut tag_field = match tag {
            Some(t) if t.category != Category::None => Field {
                detail: fit_px(&t.slug, RAIL_PX),
                ..Field::new("Tag", t.category.label())
            },
            Some(t) if !t.slug.is_empty() => Field::new("Tag", &t.slug),
            _ => Field::empty("Tag"),
        };
        let linked = tag.is_some_and(|t| t.target.is_some());
        let bottom = if self.view == View::Live {
            if linked {
                tag_field.hint = "Linked";
            }
            Field {
                hint: "[0]",
                ..Field::new("Screen", if self.dim { "Dim" } else { "Normal" })
            }
        } else if linked {
            Field::new("Target", "Linked")
        } else {
            Field::empty("Target")
        };
        [storage, tag_field, bottom]
    }

    pub fn screen(&self) -> Screen {
        let mut s = Screen::default();
        if let Some(why) = self.blocked() {
            s.banner = why.into();
            return s;
        }
        match self.view {
            View::Live => {
                s.show_rails = matches!(self.camera, Camera::Ready | Camera::Starting);
                s.right = self.context_rail(Some(&self.tag));
                s.left[0] = Field::new("Zoom", format!("{}X", self.zoom));
                if !self.full {
                    s.left[0].detail = "2 MP".into();
                    s.left[0].tone = Tone::Warn;
                }
                let ev = if self.ev == 0 {
                    "0".into()
                } else {
                    format!("{:+.1}", f64::from(self.ev) / 2.0)
                };
                s.left[1] = Field::new("EV", ev);
                s.left[2] = Field::new("Focus", "");
                s.focus = Some((self.focus, self.focus_peak));
                let (banner, hint) = match self.camera {
                    Camera::Ready => ("", ""),
                    Camera::Starting => ("Starting...", ""),
                    Camera::Busy => ("Camera busy", "Close the other camera app"),
                    Camera::Missing => ("No camera found", ""),
                    Camera::Failed => ("Camera failed", "Close this app and open it again"),
                };
                (s.banner, s.hint) = (banner.into(), hint.into());
            }
            View::Review => {
                s.right = self.context_rail(self.review.details.as_ref().map(|d| &d.side.tag));
                s.show_rails = !self.review.bad;
                s.pan = self.review.actual;
                let at = self.review.at + 1;
                let count = self.photos.len();
                let mut position = format!("{at} / {count}");
                if cz_kit::row_px(&position) > RAIL_PX {
                    position = format!("{at}/{count}");
                }
                s.left[0] = Field::new(if s.pan { "Pan 1:1" } else { "Photo" }, position);
                s.left[1] = if let Some(code) = self.barcode() {
                    if !s.pan {
                        let start: String = code.text.trim().chars().take(80).collect();
                        s.strip = fit_px(&start, STRIP_PX);
                    }
                    Field::new("Code", &code.symbology)
                } else {
                    Field::empty("Code")
                };
                s.left[2] = match self.review.details.as_ref().and_then(|d| d.voice) {
                    Some(seconds) => Field::new("Voice", format!("{seconds:.0} s")),
                    None => Field::empty("Voice"),
                };
                if self.review.bad {
                    s.banner = "Cannot open this photo".into();
                } else if self.review.size.is_none() {
                    s.banner = "Opening...".into();
                }
            }
            View::Note => {
                let n = &self.note;
                let from = n
                    .row
                    .saturating_sub(TARGET_ROWS - 1)
                    .min(n.targets.len().saturating_sub(TARGET_ROWS));
                let linked = |t: &cz_hub::Target| {
                    n.tag
                        .target
                        .as_ref()
                        .is_some_and(|l| l.kind == t.kind.wire_name() && l.value == t.value)
                };
                s.note = Some(Note {
                    title: match &n.photo {
                        Some(photo) => fit_px(photo, 250),
                        None => "Next photos".into(),
                    },
                    category: n.tag.category as usize,
                    slug: fit_px(&n.tag.slug.chars().rev().collect::<String>(), 93)
                        .chars()
                        .rev()
                        .collect(),
                    link: n
                        .tag
                        .target
                        .as_ref()
                        .map(|l| fit_px(&l.value, 150))
                        .unwrap_or_default(),
                    rows: n
                        .targets
                        .iter()
                        .skip(from)
                        .take(TARGET_ROWS)
                        .map(|t| {
                            (
                                t.kind.wire_name().to_string(),
                                fit_px(&t.value, 225),
                                linked(t),
                            )
                        })
                        .collect(),
                    row: n.row - from,
                });
            }
            View::Voice => s.voice = Some(voice(&self.memo)),
        }
        if self.confirming() {
            s.strip = if self.view == View::Voice {
                "Delete memo?"
            } else {
                "Delete photo and notes?"
            }
            .into();
        } else if !self.toast().is_empty() {
            s.strip = fit_px(self.toast(), STRIP_PX);
        }
        s
    }
}
