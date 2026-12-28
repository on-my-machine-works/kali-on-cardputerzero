use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
pub const MAX_NODES: usize = 128;
pub const MAX_MESSAGES: usize = 64;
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

/// Forgets the nodes that were silent for the longest time.
pub fn limit_nodes(nodes: &mut Vec<MeshNode>) {
    while nodes.len() > MAX_NODES {
        let oldest = (0..nodes.len()).min_by_key(|&i| nodes[i].last_heard);
        nodes.remove(oldest.unwrap_or(0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
