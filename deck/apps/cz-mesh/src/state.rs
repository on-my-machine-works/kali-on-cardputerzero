use std::collections::VecDeque;

use cz_cap::gpsd::{distance_bearing, format_distance, FixMode, GnssFix};
use cz_cap::loot::{LootDir, StorageMode};
use cz_cap::mesh::link::MAX_TEXT_BYTES;
use cz_cap::{MeshStage0, PreflightCheck, TxInterlock};
use cz_kit::geometry::{fit_px, wrap_px};
use cz_kit::keys::DeckKey;
use cz_kit::model::{Chip, Kv, Row, Softkey, Tone};
use cz_kit::nav::{ListNav, ViewStack};
use cz_kit::screen::{Body, Col, Detail, InspectPopup, Screen, Table};
use serde::Serialize;

use crate::backend::Outgoing;
use crate::history::{age_label, epoch_now, limit_nodes, History, MAX_MESSAGES};
pub use crate::history::{ChatMessage, MeshNode};
use crate::region::{self, Region, REGIONS};

pub const APP: &str = "cz-mesh";
pub const TITLE: &str = "Mesh";

const CHAT_COLS: &[Col] = &[("Chat", 6, 300, false)];
const NODE_COLS: &[Col] = &[("Node", 6, 232, false)];
const REGION_COLS: &[Col] = &[("LoRa Region", 6, 232, false)];
const PRESET_COLS: &[Col] = &[("Send Message", 6, 300, false)];

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum View {
    Preflight,
    SetupGuide,
    Chat,
    Nodes,
    AlertPipe,
    Compose,
    ChatDetail,
    NodeDetail,
    Qr,
    TxConfirm,
    Region,
    Advanced,
    Help,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Quit,
    RetryPreflight,
    StartService,
    StopService,
    OpenSetup,
    EnterDemo,
    SendText(String),
    SetRegion(&'static Region),
    TogglePipe,
    SendTestAlert,
    OpenInput,
    FocusInlineInput { prompt: String, initial: String },
    SaveLoot,
}

impl MeshNode {
    pub fn signal_badge(&self) -> (&'static str, Tone) {
        if self.snr >= 4.0 {
            ("[STRONG]", Tone::Ok)
        } else if self.snr >= -2.0 {
            ("[FAIR]", Tone::Warn)
        } else {
            ("[WEAK]", Tone::Bad)
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum PendingTx {
    StartService,
    Text(String),
    EnablePipe,
    TestAlert,
    SetRegion(&'static Region),
}

#[derive(Clone, Debug, Default)]
pub struct PipeInfo {
    pub enabled: bool,
    pub forwarded: u64,
    pub rate_limited: u64,
    pub backend_name: String,
    pub host: String,
    pub alerts_path: String,
}

pub struct Model {
    pub popup: Option<InspectPopup>,
    pub stack: ViewStack<View>,
    pub demo: bool,
    pub passive: bool,
    pub preflight: PreflightCheck,
    pub messages: VecDeque<ChatMessage>,
    pub nodes: Vec<MeshNode>,
    pub my_fix: Option<GnssFix>,
    pub pipe: PipeInfo,
    /// The region code of the node, once it said so. 0 is no region.
    pub region: Option<u32>,
    pub stopping: bool,
    /// The region that is being set. The service restarts for it.
    pub region_busy: Option<&'static Region>,
    pub interlock: TxInterlock,
    pub loot: Option<LootDir>,
    /// The number of the own node, once it said so.
    pub my_num: u32,
    /// The time that ages are counted from, in seconds of the epoch.
    pub now_s: u64,
    /// The open node and message. New arrivals do not touch them.
    pub selected_node: Option<MeshNode>,
    pub selected_message: Option<ChatMessage>,
    pub qr_frame_idx: usize,
    pub qr_for_chat: bool,
    pub pending_tx: Option<PendingTx>,
    pub toast: String,
    pub logs: VecDeque<String>,
    pub pre_nav: ListNav,
    pub guide_nav: ListNav,
    pub chat_nav: ListNav,
    pub message_nav: ListNav,
    pub node_nav: ListNav,
    pub pipe_nav: ListNav,
    pub compose_nav: ListNav,
    pub region_nav: ListNav,
    pub detail_nav: ListNav,
    pub tx_nav: ListNav,
    pub adv_nav: ListNav,
    pub help_nav: ListNav,
}

impl Model {
    pub fn new(demo: bool, passive: bool, preflight: PreflightCheck) -> Self {
        let mut pre_nav = ListNav::detail();
        pre_nav.set_len(3);
        let mut guide_nav = ListNav::detail();
        guide_nav.set_len(4);
        let mut pipe_nav = ListNav::detail();
        pipe_nav.set_len(3);
        let mut compose_nav = ListNav::table();
        compose_nav.set_len(3);
        let mut region_nav = ListNav::table();
        region_nav.set_len(REGIONS.len());
        let mut tx_nav = ListNav::detail();
        tx_nav.set_len(4);
        let mut adv_nav = ListNav::detail();
        adv_nav.set_len(6);
        let mut help_nav = ListNav::detail();
        help_nav.set_len(8);
        let root = if preflight.ready {
            View::Chat
        } else {
            View::Preflight
        };
        Self {
            popup: None,
            stack: ViewStack::new(root),
            demo,
            passive,
            preflight,
            messages: VecDeque::new(),
            nodes: Vec::new(),
            my_fix: None,
            pipe: PipeInfo {
                enabled: false,
                forwarded: 0,
                rate_limited: 0,
                backend_name: "Meshtastic TCP".into(),
                host: "127.0.0.1:4403".into(),
                alerts_path: cz_cap::user_runtime_dir()
                    .join("cz-wardrive-alerts.jsonl")
                    .display()
                    .to_string(),
            },
            region: None,
            region_busy: None,
            stopping: false,
            interlock: TxInterlock::new(),
            loot: cz_cap::loot::resolve(APP).ok(),
            my_num: 0,
            now_s: epoch_now(),
            selected_node: None,
            selected_message: None,
            qr_frame_idx: 0,
            qr_for_chat: false,
            pending_tx: None,
            toast: String::new(),
            logs: VecDeque::new(),
            pre_nav,
            guide_nav,
            chat_nav: ListNav::table(),
            message_nav: ListNav::detail(),
            node_nav: ListNav::table(),
            pipe_nav,
            compose_nav,
            region_nav,
            detail_nav: ListNav::detail(),
            tx_nav,
            adv_nav,
            help_nav,
        }
    }

    pub fn view(&self) -> View {
        self.stack.current()
    }

    pub fn tx_armed(&self) -> bool {
        !self.passive && self.interlock.is_armed_for("868/915 MHz")
    }

    fn storage_chip(&self) -> Chip {
        match self.loot.as_ref().map(|l| l.mode) {
            Some(StorageMode::Vault) => Chip::new(StorageMode::Vault.label(), Tone::Ok),
            Some(mode) => Chip::new(mode.label(), Tone::Dim),
            None => Chip::new("NO SAVE", Tone::Warn),
        }
    }

    pub fn build_loot_jsonl(&self, ts_utc: &str) -> String {
        #[derive(Serialize)]
        struct MetaRecord<'a> {
            #[serde(rename = "type")]
            kind: &'static str,
            ts: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            region_code: Option<u32>,
            region: String,
            node_count: usize,
            message_count: usize,
            #[serde(skip_serializing_if = "Option::is_none")]
            my_lat: Option<f64>,
            #[serde(skip_serializing_if = "Option::is_none")]
            my_lon: Option<f64>,
            #[serde(skip_serializing_if = "Option::is_none")]
            my_alt_m: Option<f64>,
        }
        #[derive(Serialize)]
        struct NodeRecord<'a> {
            #[serde(rename = "type")]
            kind: &'static str,
            id: String,
            num: u32,
            short_name: &'a str,
            long_name: &'a str,
            snr_db: f32,
            rssi_dbm: i32,
            hops: u8,
            last_heard: String,
            last_heard_epoch: u64,
            #[serde(skip_serializing_if = "Option::is_none")]
            lat: Option<f64>,
            #[serde(skip_serializing_if = "Option::is_none")]
            lon: Option<f64>,
        }
        #[derive(Serialize)]
        struct ChatRecord<'a> {
            #[serde(rename = "type")]
            kind: &'static str,
            id: u32,
            from: String,
            sender: String,
            body: &'a str,
            age: String,
            epoch_s: u64,
            mine: bool,
        }

        let reg_name = match self.region {
            Some(0) | None => "UNSET".into(),
            Some(c) => region::name(c),
        };
        let (my_lat, my_lon, my_alt_m) = match &self.my_fix {
            Some(f) => (f.lat, f.lon, f.alt_m),
            None => (None, None, None),
        };
        let mut out = String::new();
        if let Ok(line) = serde_json::to_string(&MetaRecord {
            kind: "meta",
            ts: ts_utc,
            region_code: self.region,
            region: reg_name,
            node_count: self.nodes.len(),
            message_count: self.messages.len(),
            my_lat,
            my_lon,
            my_alt_m,
        }) {
            out.push_str(&line);
            out.push('\n');
        }
        for n in &self.nodes {
            if let Ok(line) = serde_json::to_string(&NodeRecord {
                kind: "node",
                id: format!("!{:08x}", n.num),
                num: n.num,
                short_name: &n.short_name,
                long_name: &n.long_name,
                snr_db: (n.snr * 10.0).round() / 10.0,
                rssi_dbm: n.rssi,
                hops: n.hops,
                last_heard: age_label(n.last_heard, self.now_s),
                last_heard_epoch: n.last_heard,
                lat: n.lat,
                lon: n.lon,
            }) {
                out.push_str(&line);
                out.push('\n');
            }
        }
        for m in self.messages.iter().rev() {
            if let Ok(line) = serde_json::to_string(&ChatRecord {
                kind: "chat",
                id: m.id,
                from: format!("!{:08x}", m.from),
                sender: m.sender_label(),
                body: &m.body,
                age: age_label(m.epoch_s, self.now_s),
                epoch_s: m.epoch_s,
                mine: m.mine,
            }) {
                out.push_str(&line);
                out.push('\n');
            }
        }
        out
    }

    pub fn qr_summary_payload(&self) -> Option<(String, String, Vec<u8>)> {
        let reg = match self.region {
            Some(0) | None => "UNSET".into(),
            Some(c) => region::name(c),
        };
        if !self.qr_for_chat {
            if let Some(n) = &self.selected_node {
                let id = format!("!{:08x}", n.num);
                let json = serde_json::json!({
                    "type": "mesh_node",
                    "region": reg,
                    "id": id,
                    "short_name": n.short_name,
                    "long_name": n.long_name,
                    "snr_db": (n.snr * 10.0).round() / 10.0,
                    "rssi_dbm": n.rssi,
                    "hops": n.hops,
                    "last_heard": n.last_heard,
                    "lat": n.lat,
                    "lon": n.lon,
                });
                let preview = format!("{} ({}) SNR {:+.1}", n.short_name, id, n.snr);
                return Some(("Mesh Node".into(), preview, serde_json::to_vec(&json).ok()?));
            }
        }
        let msg = self.selected_message.as_ref()?;
        let json = serde_json::json!({
            "type": "mesh_chat",
            "region": reg,
            "from": format!("!{:08x}", msg.from),
            "sender": msg.sender_label(),
            "body": msg.body,
            "epoch_s": msg.epoch_s,
        });
        let preview = format!("{}: {}", msg.sender_label(), msg.body);
        Some(("Mesh Chat".into(), preview, serde_json::to_vec(&json).ok()?))
    }

    /// Takes the position only while the receiver has a fix.
    pub fn set_fix(&mut self, fix: GnssFix) {
        let fixed = fix.mode != FixMode::NoFix && fix.lat.is_some() && fix.lon.is_some();
        self.my_fix = fixed.then_some(fix);
    }

    fn open_compose(&mut self) {
        if self.passive {
            self.toast = "Locked by Passive".into();
            return;
        }
        self.compose_nav.select(0);
        self.stack.push(View::Compose);
    }

    fn open_region(&mut self) {
        let current = REGIONS.iter().position(|r| Some(r.code) == self.region);
        self.region_nav.select(current.unwrap_or(0));
        self.stack.push(View::Region);
    }

    /// A node with a region transmits by itself, so the antenna check comes first. The radio needs
    /// most of a minute for a change, so the view goes back at once and the header tells the rest.
    fn request_region(&mut self, to: &'static Region) -> Vec<Effect> {
        if self.passive {
            self.toast = "Locked by Passive".into();
        } else if self.region_busy.is_some() {
            self.toast = "Radio is restarting".into();
        } else if self.region == Some(to.code) {
            self.toast = format!("Region: {}", region::name(to.code));
            self.stack.pop();
        } else if !self.tx_armed() {
            self.pending_tx = Some(PendingTx::SetRegion(to));
            self.stack.push(View::TxConfirm);
        } else {
            self.region_busy = Some(to);
            self.stack.reset(self.stack.root());
            return vec![Effect::SetRegion(to)];
        }
        Vec::new()
    }

    /// Shows what the node has now, which is not always what was asked for.
    pub fn region_done(&mut self, result: Result<u32, String>) {
        let asked = self.region_busy.take();
        match result {
            Ok(code) => {
                self.region = Some(code);
                self.toast = if asked.is_some_and(|r| r.code != code) {
                    format!("Refused: still {}", region::name(code))
                } else {
                    format!("Region: {}", region::name(code))
                };
            }
            Err(why) => {
                self.region = None;
                self.toast = "Region failed: see Adv".into();
                self.logs.push_back(why);
            }
        }
    }

    pub fn set_preflight(&mut self, check: PreflightCheck) {
        self.preflight = check;
        if self.preflight.ready && self.stack.root() == View::Preflight {
            self.stack.reset(View::Chat);
        }
    }

    fn request_start_service(&mut self) -> Vec<Effect> {
        if self.passive {
            self.toast = "Locked by Passive".into();
            return Vec::new();
        }
        if !self.tx_armed() {
            self.pending_tx = Some(PendingTx::StartService);
            self.stack.push(View::TxConfirm);
            return Vec::new();
        }
        vec![Effect::StartService]
    }

    fn can_stop_service(&self) -> bool {
        !self.demo
            && !self.stopping
            && self.region_busy.is_none()
            && self.preflight.mesh_stage != MeshStage0::ServiceStopped
    }

    /// Passive does not lock this: after it, nothing transmits any more.
    fn request_stop_service(&mut self) -> Vec<Effect> {
        if self.can_stop_service() {
            self.stopping = true;
            self.toast = "Stopping mesh..".into();
            return vec![Effect::StopService];
        }
        self.toast = match (self.demo, self.region_busy) {
            (true, _) => "The demo uses no service",
            (_, Some(_)) => "Radio is restarting",
            _ if self.stopping => "Stopping mesh..",
            _ => "Already stopped",
        }
        .into();
        Vec::new()
    }

    pub fn service_stopped(&mut self, check: PreflightCheck) {
        self.stopping = false;
        self.preflight = check;
        if self.preflight.ready {
            self.toast = "Could not stop mesh".into();
            return;
        }
        self.toast = "meshtasticd stopped".into();
        self.pending_tx = None;
        self.popup = None;
        self.stack.reset(View::Preflight);
    }

    /// Installing needs the network, and the node transmits as soon as it runs.
    fn request_setup(&mut self) -> Vec<Effect> {
        if self.passive {
            self.toast = "Locked by Passive".into();
            return Vec::new();
        }
        vec![Effect::OpenSetup]
    }

    /// False for a message that is there already.
    pub fn push_message(&mut self, mut msg: ChatMessage) -> bool {
        if self.messages.iter().any(|m| m.is_same(&msg)) {
            return false;
        }
        if let Some(n) = self.nodes.iter_mut().find(|n| n.num == msg.from) {
            if msg.sender.is_empty() {
                msg.sender.clone_from(&n.short_name);
            }
            n.last_heard = n.last_heard.max(msg.epoch_s);
        }
        self.messages.push_front(msg);
        self.messages.truncate(MAX_MESSAGES);
        self.chat_nav.pushed_front(self.messages.len());
        true
    }

    pub fn put_node(&mut self, node: MeshNode) {
        for m in &mut self.messages {
            if m.from == node.num && !m.mine {
                m.sender.clone_from(&node.short_name);
            }
        }
        match self.nodes.iter_mut().find(|n| n.num == node.num) {
            Some(known) => {
                let heard = known.last_heard.max(node.last_heard);
                *known = MeshNode {
                    last_heard: heard,
                    ..node
                };
            }
            None => self.nodes.push(node),
        }
        self.keep_node_cursor(limit_nodes);
    }

    fn keep_node_cursor(&mut self, change: impl FnOnce(&mut Vec<MeshNode>)) {
        let held = self.nodes.get(self.node_nav.sel).map(|n| n.num);
        change(&mut self.nodes);
        self.node_nav.set_len(self.nodes.len());
        if let Some(at) = self.nodes.iter().position(|n| Some(n.num) == held) {
            self.node_nav.select(at);
        }
    }

    pub fn history(&self) -> History {
        History {
            messages: self.messages.iter().cloned().collect(),
            nodes: self.nodes.clone(),
        }
    }

    /// Adds what an earlier start remembered, and leaves both cursors on their items.
    pub fn add_history(&mut self, earlier: History) {
        let mut all = self.history();
        all.merge(earlier);
        let held = (self.chat_nav.sel > 0)
            .then(|| self.messages.get(self.chat_nav.sel).cloned())
            .flatten();
        self.messages = all.messages.into();
        self.chat_nav.set_len(self.messages.len());
        let at = held.and_then(|h| self.messages.iter().position(|m| m.is_same(&h)));
        self.chat_nav.select(at.unwrap_or(0));
        self.keep_node_cursor(|nodes| *nodes = all.nodes);
    }

    /// The service took the text, or did not. Only a sent text belongs in the chat.
    pub fn text_sent(&mut self, out: Outgoing, result: Result<(), String>) {
        match result {
            Ok(()) => {
                self.push_message(ChatMessage {
                    id: out.id,
                    from: self.my_num,
                    sender: "You".into(),
                    body: out.text,
                    epoch_s: self.now_s,
                    snr: None,
                    hops: None,
                    mine: true,
                });
                self.toast = "Sent!".into();
            }
            Err(why) => {
                self.toast = "Not sent: see Adv".into();
                self.logs.push_back(why);
            }
        }
    }

    fn open_message(&mut self) -> bool {
        let Some(msg) = self.messages.get(self.chat_nav.sel).cloned() else {
            return false;
        };
        self.message_nav.set_len(message_rows(&msg, self.now_s).len());
        self.message_nav.select(0);
        self.selected_message = Some(msg);
        self.stack.push(View::ChatDetail);
        true
    }

    fn open_qr(&mut self, for_chat: bool) {
        self.qr_frame_idx = 0;
        self.qr_for_chat = for_chat;
        self.stack.push(View::Qr);
    }

    fn cycle_tab(&mut self, forward: bool) {
        let next = match (self.stack.current(), forward) {
            (View::Chat, true) => View::Nodes,
            (View::Nodes, true) => View::AlertPipe,
            (View::AlertPipe, true) => View::Chat,
            (View::Chat, false) => View::AlertPipe,
            (View::AlertPipe, false) => View::Nodes,
            (View::Nodes, false) => View::Chat,
            (other, _) => other,
        };
        self.stack.reset(next);
    }

    fn toggle_help(&mut self) {
        if self.stack.current() != View::Help {
            self.help_nav.select(0);
        }
        self.stack.toggle(View::Help);
    }

    fn request_send(&mut self, text: String) -> Vec<Effect> {
        if self.passive {
            self.toast = "Locked by Passive".into();
            return Vec::new();
        }
        if self.region_busy.is_some() {
            self.toast = "Radio is restarting".into();
            return Vec::new();
        }
        if text.len() > MAX_TEXT_BYTES {
            self.toast = format!("Too long: {}/{MAX_TEXT_BYTES}", text.len());
            return Vec::new();
        }
        if !self.tx_armed() {
            self.pending_tx = Some(PendingTx::Text(text));
            self.stack.push(View::TxConfirm);
            return Vec::new();
        }
        self.stack.reset(View::Chat);
        vec![Effect::SendText(text)]
    }

    fn request_pipe_action(&mut self, action: PendingTx) -> Vec<Effect> {
        if self.passive {
            self.toast = "Locked by Passive".into();
            return Vec::new();
        }
        if !self.tx_armed() {
            self.pending_tx = Some(action);
            self.stack.push(View::TxConfirm);
            return Vec::new();
        }
        match action {
            PendingTx::StartService => vec![Effect::StartService],
            PendingTx::EnablePipe => vec![Effect::TogglePipe],
            PendingTx::TestAlert => vec![Effect::SendTestAlert],
            PendingTx::Text(text) => self.request_send(text),
            PendingTx::SetRegion(to) => self.request_region(to),
        }
    }

    fn pin_text(&self) -> String {
        if let Some(f) = &self.my_fix {
            if let (Some(lat), Some(lon)) = (f.lat, f.lon) {
                return format!("GPS Pin: {lat:.4}, {lon:.4}");
            }
        }
        "Check-in: No GPS fix yet".into()
    }

    pub fn on_input_accepted(&mut self, text: String) -> Vec<Effect> {
        let trimmed = text.trim().to_string();
        if trimmed.is_empty() {
            return Vec::new();
        }
        self.request_send(trimmed)
    }

    fn focus_inline_msg(&mut self) -> Vec<Effect> {
        if self.passive {
            self.toast = "Locked by Passive".into();
            return Vec::new();
        }
        vec![Effect::FocusInlineInput {
            prompt: "Msg>".into(),
            initial: String::new(),
        }]
    }

    fn step_back(&mut self, quit_at_root: bool) -> Vec<Effect> {
        let leaving = self.stack.current();
        if self.stack.pop() {
            if leaving == View::TxConfirm {
                self.pending_tx = None;
            }
            Vec::new()
        } else if quit_at_root {
            vec![Effect::Quit]
        } else {
            Vec::new()
        }
    }

    /// What all rows of the node view leave out.
    fn inspect_node(&self) -> Option<InspectPopup> {
        let n = self.selected_node.as_ref()?;
        let position = match (n.lat, n.lon) {
            (Some(lat), Some(lon)) => format!("{lat:.6}, {lon:.6}"),
            _ => "not known".into(),
        };
        let text = format!(
            "Name: {}\nShort name: {}\nNode ID: !{:08x}\nNode number: {}\nPosition: {position}\n\
             Distance: {}\nRSSI: {} dBm, SNR {:+.1} dB\nHops: {}\nLast heard: {}",
            n.long_name,
            n.short_name,
            n.num,
            n.num,
            self.node_distance(n),
            n.rssi,
            n.snr,
            n.hops,
            age_label(n.last_heard, self.now_s),
        );
        Some(InspectPopup::text("Node", &text))
    }

    pub fn on_key(&mut self, key: DeckKey) -> Vec<Effect> {
        if InspectPopup::take_key(&mut self.popup, key) {
            return Vec::new();
        }
        if key == DeckKey::Help {
            self.toggle_help();
            return Vec::new();
        }
        match key {
            DeckKey::Esc | DeckKey::Soft(0) => return self.step_back(true),
            DeckKey::Back => return self.step_back(false),
            _ => {}
        }
        match self.stack.current() {
            View::Preflight => match key {
                DeckKey::Enter | DeckKey::Soft(4) => match self.preflight.mesh_stage {
                    MeshStage0::ServiceStopped => self.request_start_service(),
                    MeshStage0::SetupNeeded => self.request_setup(),
                    _ => vec![Effect::RetryPreflight],
                },
                DeckKey::Soft(1) if self.preflight.mesh_stage == MeshStage0::SetupNeeded => {
                    vec![Effect::RetryPreflight]
                }
                DeckKey::Soft(2) => {
                    self.demo = true;
                    self.preflight.ready = true;
                    self.stack.reset(View::Chat);
                    vec![Effect::EnterDemo]
                }
                DeckKey::Soft(3) => match self.preflight.mesh_stage {
                    MeshStage0::SetupNeeded => {
                        self.guide_nav.select(0);
                        self.stack.push(View::SetupGuide);
                        Vec::new()
                    }
                    MeshStage0::ServiceStopped => vec![Effect::RetryPreflight],
                    _ => Vec::new(),
                },
                k if self.pre_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::SetupGuide => match key {
                DeckKey::Enter | DeckKey::Soft(4) => self.request_setup(),
                DeckKey::Soft(1) => vec![Effect::RetryPreflight],
                DeckKey::Soft(2) => {
                    self.demo = true;
                    self.preflight.ready = true;
                    self.stack.reset(View::Chat);
                    vec![Effect::EnterDemo]
                }
                k if self.guide_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::Chat => match key {
                DeckKey::Enter if self.open_message() => Vec::new(),
                DeckKey::Enter | DeckKey::Soft(4) => {
                    self.open_compose();
                    Vec::new()
                }
                DeckKey::Search => self.focus_inline_msg(),
                DeckKey::Soft(1) => {
                    self.open_region();
                    Vec::new()
                }
                DeckKey::Right | DeckKey::Soft(2) => {
                    self.cycle_tab(true);
                    Vec::new()
                }
                DeckKey::Left => {
                    self.cycle_tab(false);
                    Vec::new()
                }
                DeckKey::Soft(3) => {
                    self.stack.push(View::Advanced);
                    Vec::new()
                }
                k if self.chat_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::Nodes => match key {
                DeckKey::Enter | DeckKey::Soft(4) => {
                    if let Some(n) = self.nodes.get(self.node_nav.sel).cloned() {
                        self.selected_node = Some(n);
                        self.detail_nav.set_len(5);
                        self.detail_nav.select(0);
                        self.stack.push(View::NodeDetail);
                    }
                    Vec::new()
                }
                DeckKey::Soft(1) => vec![Effect::SaveLoot],
                DeckKey::Right | DeckKey::Soft(2) => {
                    self.cycle_tab(true);
                    Vec::new()
                }
                DeckKey::Left => {
                    self.cycle_tab(false);
                    Vec::new()
                }
                DeckKey::Soft(3) => {
                    self.stack.push(View::Advanced);
                    Vec::new()
                }
                k if self.node_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::AlertPipe => match key {
                DeckKey::Enter | DeckKey::Soft(4) => {
                    if self.pipe.enabled {
                        vec![Effect::TogglePipe]
                    } else {
                        self.request_pipe_action(PendingTx::EnablePipe)
                    }
                }
                DeckKey::Right | DeckKey::Soft(2) => {
                    self.cycle_tab(true);
                    Vec::new()
                }
                DeckKey::Left => {
                    self.cycle_tab(false);
                    Vec::new()
                }
                DeckKey::Soft(1) => self.request_pipe_action(PendingTx::TestAlert),
                DeckKey::Soft(3) => {
                    self.stack.push(View::Advanced);
                    Vec::new()
                }
                k if self.pipe_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::Compose => match key {
                k if self.compose_nav.key(k) => Vec::new(),
                DeckKey::Search => self.focus_inline_msg(),
                DeckKey::Enter | DeckKey::Soft(4) => match self.compose_nav.sel {
                    0 if self.passive => {
                        self.toast = "Locked by Passive".into();
                        Vec::new()
                    }
                    0 => vec![Effect::OpenInput],
                    1 => self.request_send("Check-in: All clear".into()),
                    _ => {
                        let pin = self.pin_text();
                        self.request_send(pin)
                    }
                },
                _ => Vec::new(),
            },
            View::ChatDetail => match key {
                DeckKey::Enter | DeckKey::Soft(1) => {
                    self.open_qr(true);
                    Vec::new()
                }
                DeckKey::Soft(2) => vec![Effect::SaveLoot],
                DeckKey::Soft(3) => {
                    self.stack.push(View::Advanced);
                    Vec::new()
                }
                DeckKey::Soft(4) => {
                    self.open_compose();
                    Vec::new()
                }
                DeckKey::Search => self.focus_inline_msg(),
                k if self.message_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::NodeDetail => match key {
                DeckKey::Enter => {
                    self.popup = self.inspect_node();
                    Vec::new()
                }
                DeckKey::Soft(4) => {
                    self.open_compose();
                    Vec::new()
                }
                DeckKey::Search => self.focus_inline_msg(),
                DeckKey::Soft(1) => {
                    if self.selected_node.is_some() {
                        self.open_qr(false);
                    }
                    Vec::new()
                }
                DeckKey::Soft(2) => vec![Effect::SaveLoot],
                DeckKey::Soft(3) => {
                    self.stack.push(View::Advanced);
                    Vec::new()
                }
                k if self.detail_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::Qr => match key {
                DeckKey::Left => {
                    self.qr_frame_idx = self.qr_frame_idx.wrapping_sub(1);
                    Vec::new()
                }
                DeckKey::Right => {
                    self.qr_frame_idx = self.qr_frame_idx.wrapping_add(1);
                    Vec::new()
                }
                DeckKey::Enter | DeckKey::Soft(4) => vec![Effect::SaveLoot],
                _ => Vec::new(),
            },
            View::TxConfirm => match key {
                DeckKey::Enter | DeckKey::Soft(4) => {
                    if self.passive {
                        self.toast = "Locked by Passive".into();
                        return Vec::new();
                    }
                    self.interlock.confirm_antenna("868/915 MHz");
                    self.stack.pop();
                    match self.pending_tx.take() {
                        Some(PendingTx::StartService) => vec![Effect::StartService],
                        Some(PendingTx::Text(msg)) => self.request_send(msg),
                        Some(PendingTx::EnablePipe) => vec![Effect::TogglePipe],
                        Some(PendingTx::TestAlert) => vec![Effect::SendTestAlert],
                        Some(PendingTx::SetRegion(to)) => self.request_region(to),
                        None => Vec::new(),
                    }
                }
                k if self.tx_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::Region => match key {
                DeckKey::Enter | DeckKey::Soft(4) => {
                    self.request_region(&REGIONS[self.region_nav.sel])
                }
                k if self.region_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::Advanced => match key {
                DeckKey::Soft(1) => {
                    self.open_region();
                    Vec::new()
                }
                DeckKey::Soft(2) => self.request_stop_service(),
                DeckKey::Soft(3) => vec![Effect::SaveLoot],
                DeckKey::Enter => {
                    self.popup = InspectPopup::row(&self.adv_nav, &self.advanced_items());
                    Vec::new()
                }
                DeckKey::Soft(4) => vec![Effect::RetryPreflight],
                k if self.adv_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::Help => match key {
                DeckKey::Enter => {
                    self.stack.pop();
                    Vec::new()
                }
                k if self.help_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
        }
    }

    fn node_distance(&self, n: &MeshNode) -> String {
        if let (Some(my), Some(lat), Some(lon)) = (&self.my_fix, n.lat, n.lon) {
            if let (Some(mlat), Some(mlon)) = (my.lat, my.lon) {
                let (dist, dir) = distance_bearing(mlat, mlon, lat, lon);
                return format_distance(dist, dir);
            }
        }
        "No GPS pos".into()
    }

    fn advanced_items(&self) -> Vec<Kv> {
        let node_hex = self
            .selected_node
            .as_ref()
            .or_else(|| self.nodes.first())
            .map(|n| format!("!{:08x} RSSI:{} SNR:{:+.1}", n.num, n.rssi, n.snr))
            .unwrap_or_else(|| "-".into());
        let port = self.pipe.host.rsplit(':').next().unwrap_or_default();
        let (service, tone) = if self.demo {
            ("Not used (demo)".into(), Tone::Dim)
        } else if self.stopping {
            ("Stopping..".into(), Tone::Warn)
        } else if self.preflight.ready {
            (format!("Active (:{port})"), Tone::Ok)
        } else if self.preflight.mesh_stage == MeshStage0::ServiceStopped {
            ("Stopped".into(), Tone::Warn)
        } else {
            (self.preflight.detected.clone(), Tone::Warn)
        };
        vec![
            Kv::new("Service", service).tone(tone),
            Kv::new("Backend", self.pipe.backend_name.clone()).tone(Tone::Accent),
            Kv::new("Endpoint", self.pipe.host.clone()),
            Kv::new("Node Hex", node_hex),
            Kv::new("Alerts", self.pipe.alerts_path.clone()),
            Kv::new(
                "Events",
                self.logs.back().cloned().unwrap_or_else(|| "none".into()),
            ),
        ]
    }

    pub fn render(&self) -> Screen {
        let mut chips = Vec::new();
        if self.demo {
            chips.push(Chip::new("DEMO", Tone::Warn));
        }
        if self.passive {
            chips.push(Chip::new("PASSIVE", Tone::Bad));
        } else if self.tx_armed() {
            chips.push(Chip::new("TX:OK", Tone::Ok));
        }
        match (self.region_busy, self.region) {
            (Some(to), _) => chips.push(Chip::new(format!("SET:{}..", to.name), Tone::Warn)),
            (None, Some(code)) if code != 0 => {
                chips.push(Chip::new(region::name(code), Tone::Accent));
            }
            _ => {}
        }
        chips.push(self.storage_chip());

        let close = Softkey::close(!self.stack.at_root());

        let mut screen = match self.stack.current() {
            View::Preflight => match self.preflight.mesh_stage {
                MeshStage0::SetupNeeded => {
                    let online = !self.passive && self.preflight.online_ready;
                    let (readiness, r_tone) = if online {
                        ("Ready to install over Wi-Fi", Tone::Ok)
                    } else {
                        ("Connect Wi-Fi & disable Passive first", Tone::Warn)
                    };
                    let items = vec![
                        Kv::new("Hardware", self.preflight.expected.clone()).tone(Tone::Ok),
                        Kv::new("Network", readiness).tone(r_tone),
                        Kv::new("Install", "sudo cz-cap setup meshtastic").tone(Tone::Accent),
                    ];
                    Screen {
                        title: "Setup".into(),
                        chips,
                        softkeys: vec![
                            close,
                            Softkey::new("Retry"),
                            Softkey::new("Demo"),
                            Softkey::new("Guide"),
                            Softkey::probe("Setup", self.passive),
                        ],
                        toast: self.toast.clone(),
                        body: Body::Detail(
                            Detail::windowed("Setup Needed: meshtasticd", &self.pre_nav, &items)
                                .key_w(64),
                        ),
                        ..Default::default()
                    }
                }
                MeshStage0::ServiceStopped => {
                    let items = vec![
                        Kv::new("Hardware", self.preflight.expected.clone()).tone(Tone::Ok),
                        Kv::new("Status", "meshtasticd service is stopped").tone(Tone::Warn),
                        Kv::new("Antenna", "Attach 868/915 MHz RP-SMA whip").tone(Tone::Accent),
                    ];
                    Screen {
                        title: "Setup".into(),
                        chips,
                        softkeys: vec![
                            close,
                            Softkey::none(),
                            Softkey::new("Demo"),
                            Softkey::new("Retry"),
                            Softkey::probe("Start", self.passive),
                        ],
                        toast: self.toast.clone(),
                        body: Body::Detail(
                            Detail::windowed("Mesh Service Stopped", &self.pre_nav, &items)
                                .key_w(64),
                        ),
                        ..Default::default()
                    }
                }
                MeshStage0::WrongHardware | MeshStage0::NoHardware | MeshStage0::Generic => {
                    let hdr = if self.preflight.mesh_stage == MeshStage0::WrongHardware {
                        "Hardware Mismatch"
                    } else {
                        "Hardware Check"
                    };
                    let items = vec![
                        Kv::new("Required", self.preflight.expected.clone()).tone(Tone::Accent),
                        Kv::new("Detected", self.preflight.detected.clone()).tone(Tone::Warn),
                        Kv::new("Next Step", self.preflight.fix_hint.clone()),
                    ];
                    Screen {
                        title: "Setup".into(),
                        chips,
                        softkeys: vec![
                            close,
                            Softkey::none(),
                            Softkey::new("Demo"),
                            Softkey::none(),
                            Softkey::new("Retry"),
                        ],
                        toast: self.toast.clone(),
                        body: Body::Detail(Detail::windowed(hdr, &self.pre_nav, &items).key_w(68)),
                        ..Default::default()
                    }
                }
            },
            View::SetupGuide => {
                let items = vec![
                    Kv::new("Setup", "[8] runs sudo cz-cap setup meshtastic").tone(Tone::Accent),
                    Kv::new("Config", "Writes SX1262 SPI0 + 0x43 LNA hook"),
                    Kv::new("Safety", "Boot auto-start OFF (protects PA)").tone(Tone::Ok),
                    Kv::new("Region", "Start the service, then [5] in Chat"),
                ];
                Screen {
                    title: "Guide".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("Retry"),
                        Softkey::new("Demo"),
                        Softkey::none(),
                        Softkey::probe("Setup", self.passive),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed("Meshtastic Setup Guide", &self.guide_nav, &items)
                            .key_w(64),
                    ),
                    ..Default::default()
                }
            }
            View::Chat => {
                let table = Table::windowed(CHAT_COLS, &self.chat_nav, |i| {
                    let m = &self.messages[i];
                    let head = format!("{} · {}", m.sender_label(), age_label(m.epoch_s, self.now_s));
                    Row::new([fit_px(&head, 290)])
                        .sub(fit_px(&m.body, 290))
                        .tone(if m.mine { Tone::Accent } else { Tone::Fg })
                })
                .header(format!("Mesh Chat ({} messages)", self.messages.len()))
                .empty(if self.region == Some(0) {
                    "Set a region first: [5] Region"
                } else {
                    "No messages yet"
                });
                Screen {
                    title: "Chat".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("Region"),
                        Softkey::new("View"),
                        Softkey::new("Adv"),
                        Softkey::probe("Msg", self.passive),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Table(table),
                    ..Default::default()
                }
            }
            View::Nodes => {
                let table = Table::windowed(NODE_COLS, &self.node_nav, |i| {
                    let n = &self.nodes[i];
                    let (badge, tone) = n.signal_badge();
                    let age = age_label(n.last_heard, self.now_s);
                    let sub = format!("Seen {age} · {}", self.node_distance(n));
                    Row::new([format!("{} · {}", n.short_name, n.long_name)])
                        .sub(sub)
                        .badge(badge, tone)
                })
                .header(format!("Nearby Nodes ({})", self.nodes.len()))
                .badge(250, 60)
                .empty("No nodes heard yet");
                Screen {
                    title: "Nodes".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("Save"),
                        Softkey::new("View"),
                        Softkey::new("Adv"),
                        Softkey::new("Detail"),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Table(table),
                    ..Default::default()
                }
            }
            View::AlertPipe => {
                let items = vec![
                    Kv::new(
                        "Forwarding",
                        if self.passive {
                            "BLOCKED (Passive)"
                        } else if self.pipe.enabled {
                            "ON · Sending recon alerts"
                        } else {
                            "OFF · Paused"
                        },
                    )
                    .tone(if self.passive {
                        Tone::Bad
                    } else if self.pipe.enabled {
                        Tone::Ok
                    } else {
                        Tone::Dim
                    }),
                    Kv::new("Sent", format!("{} alert(s)", self.pipe.forwarded)),
                    Kv::new(
                        "Rate-Ltd",
                        format!("{} skipped (anti-flood)", self.pipe.rate_limited),
                    ),
                ];
                let toggle = if self.pipe.enabled {
                    Softkey::new("Disable").active(true)
                } else {
                    Softkey::probe("Enable", self.passive)
                };
                Screen {
                    title: "Alert Pipe".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::probe("Test", self.passive),
                        Softkey::new("View"),
                        Softkey::new("Adv"),
                        toggle,
                    ],
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed("Wardrive-to-Mesh Alerts", &self.pipe_nav, &items)
                            .key_w(72),
                    ),
                    ..Default::default()
                }
            }
            View::Compose => {
                let presets = [
                    ("Type Message...", "Use the keyboard to write a note"),
                    ("Check-in · All clear", "Broadcast a quick status ping"),
                    ("Send GPS Pin", "Share current coordinates if locked"),
                ];
                let table = Table::windowed(PRESET_COLS, &self.compose_nav, |i| {
                    Row::new([presets[i].0.to_string()]).sub(presets[i].1)
                })
                .header("Choose a message to send");
                Screen {
                    title: "Compose".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::none(),
                        Softkey::none(),
                        Softkey::none(),
                        Softkey::probe("Send", self.passive),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Table(table),
                    ..Default::default()
                }
            }
            View::ChatDetail => {
                let items = self
                    .selected_message
                    .as_ref()
                    .map(|m| message_rows(m, self.now_s))
                    .unwrap_or_default();
                Screen {
                    title: "Message".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("QR"),
                        Softkey::new("Save"),
                        Softkey::new("Adv"),
                        Softkey::probe("Msg", self.passive),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed("Mesh Message", &self.message_nav, &items)
                            .key_w(MESSAGE_KEY_W),
                    ),
                    ..Default::default()
                }
            }
            View::NodeDetail => {
                let items = self
                    .selected_node
                    .as_ref()
                    .map(|n| {
                        let (sig, tone) = n.signal_badge();
                        vec![
                            Kv::new("Name", format!("{} ({})", n.long_name, n.short_name))
                                .tone(Tone::Accent),
                            Kv::new("Signal", format!("{sig} (SNR {:+.1} dB)", n.snr)).tone(tone),
                            Kv::new("Distance", self.node_distance(n)),
                            Kv::new("Hops", format!("{} hop(s) away", n.hops)),
                            Kv::new("Last Seen", age_label(n.last_heard, self.now_s)),
                        ]
                    })
                    .unwrap_or_default();
                Screen {
                    title: "Node".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("QR").enabled(self.selected_node.is_some()),
                        Softkey::new("Save"),
                        Softkey::new("Adv"),
                        Softkey::probe("Msg", self.passive),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed("Node Summary", &self.detail_nav, &items).key_w(64),
                    ),
                    ..Default::default()
                }
            }
            View::Qr => {
                let body = self
                    .qr_summary_payload()
                    .and_then(|(kind, preview, payload)| {
                        cz_kit::qr::build_qr_view(
                            "Mesh Summary QR",
                            &kind,
                            "mesh_item.json",
                            &payload,
                            self.qr_frame_idx,
                            &preview,
                        )
                        .ok()
                        .map(|(qv, _)| Body::Qr(qv))
                    })
                    .unwrap_or_else(|| {
                        Body::Detail(Detail::windowed("No Mesh Data", &self.detail_nav, &[]))
                    });
                Screen {
                    title: "QR Share".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::none(),
                        Softkey::none(),
                        Softkey::none(),
                        Softkey::new("Save"),
                    ],
                    toast: self.toast.clone(),
                    body,
                    ..Default::default()
                }
            }
            View::TxConfirm => {
                let antenna = match &self.pending_tx {
                    Some(PendingTx::SetRegion(r)) if !r.fits_cap() => {
                        format!("{} MHz, not the 868/915 whip?", r.band)
                    }
                    _ => "868/915 MHz RP-SMA whip attached?".into(),
                };
                let items = vec![
                    Kv::new("Antenna", antenna).tone(Tone::Warn),
                    Kv::new(
                        "Passive",
                        if self.passive {
                            "ACTIVE (Locked)"
                        } else {
                            "OFF"
                        },
                    )
                    .tone(if self.passive { Tone::Bad } else { Tone::Ok }),
                    Kv::new(
                        "Action",
                        match &self.pending_tx {
                            Some(PendingTx::StartService) => "Start meshtasticd service".into(),
                            Some(PendingTx::Text(t)) => t.clone(),
                            Some(PendingTx::EnablePipe) => "Enable Alert Pipe".into(),
                            Some(PendingTx::TestAlert) => "Send Test Alert".into(),
                            Some(PendingTx::SetRegion(r)) => {
                                format!("Set region {}, radio restarts", r.name)
                            }
                            None => String::new(),
                        },
                    ),
                    Kv::new("Warning", "TX without antenna can damage the PA"),
                ];
                Screen {
                    title: "Antenna".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::none(),
                        Softkey::none(),
                        Softkey::none(),
                        Softkey::probe("Arm TX", self.passive),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed("Confirm RP-SMA Antenna", &self.tx_nav, &items).key_w(64),
                    ),
                    ..Default::default()
                }
            }
            View::Region => {
                let header = match (self.region_busy, self.region) {
                    (Some(to), _) => format!("Setting {}, radio restarts..", to.name),
                    (None, None) => "Reading node region..".into(),
                    (None, Some(0)) => "LoRa Region: UNSET (radio stays silent)".into(),
                    (None, Some(code)) => format!("LoRa Region: {}", region::name(code)),
                };
                let table = Table::windowed(REGION_COLS, &self.region_nav, |i| {
                    let r = &REGIONS[i];
                    let row =
                        Row::new([format!("{} · {}", r.name, r.place)]).sub(if r.fits_cap() {
                            format!("{} MHz", r.band)
                        } else {
                            format!("{} MHz · needs another antenna", r.band)
                        });
                    if self.region_busy == Some(r) {
                        row.badge("[APPLYING]", Tone::Warn)
                    } else if self.region == Some(r.code) {
                        row.badge("[ACTIVE]", Tone::Ok)
                    } else {
                        row
                    }
                })
                .header(header)
                .badge(238, 72);
                Screen {
                    title: "Region".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::none(),
                        Softkey::none(),
                        Softkey::none(),
                        Softkey::probe("Apply", self.passive).enabled(self.region_busy.is_none()),
                    ],
                    busy: self.region.is_none(),
                    toast: self.toast.clone(),
                    body: Body::Table(table),
                    ..Default::default()
                }
            }
            View::Advanced => {
                let items = self.advanced_items();
                Screen {
                    title: "Advanced".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("Region"),
                        Softkey::new("Stop Svc").enabled(self.can_stop_service()),
                        Softkey::new("Save"),
                        Softkey::new("Refresh"),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed("Mesh Diagnostics", &self.adv_nav, &items).key_w(68),
                    ),
                    ..Default::default()
                }
            }
            View::Help => {
                let items = vec![
                    Kv::new("What", "Off-grid Meshtastic chat & alert pipe"),
                    Kv::new("Hardware", "Cap LoRa-1262 with 868/915 MHz whip"),
                    Kv::new("Keys", "Left/Right switches Chat, Nodes, Alerts"),
                    Kv::new("Enter", "Shows a node or an Advanced row in full"),
                    Kv::new("Alerts", "Forwards Wardrive hits with rate limits"),
                    Kv::new("Region", "[5] in Chat sets the LoRa region"),
                    Kv::new("Service", "[6] in Advanced stops the node"),
                    Kv::new("Safety", "Confirms RP-SMA antenna before first TX"),
                ];
                Screen {
                    title: "Help".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::none(),
                        Softkey::none(),
                        Softkey::none(),
                        Softkey::none(),
                    ],
                    body: Body::Detail(
                        Detail::windowed("Mesh Help", &self.help_nav, &items).key_w(68),
                    ),
                    ..Default::default()
                }
            }
        };
        screen.busy |= self.region_busy.is_some() || self.stopping;
        screen.with_popup(&self.popup)
    }
}

const MESSAGE_KEY_W: u32 = 44;
/// The rest of a line, without the margins and the scrollbar.
const MESSAGE_TEXT_PX: u32 = 250;

fn message_rows(m: &ChatMessage, now_s: u64) -> Vec<Kv> {
    let mut rows = vec![Kv::new("From", m.sender_label()).tone(Tone::Accent)];
    for (i, line) in wrap_px(&m.body, MESSAGE_TEXT_PX).into_iter().enumerate() {
        rows.push(Kv::new(if i == 0 { "Text" } else { "" }, line));
    }
    let time = m.epoch_s % 86_400;
    rows.push(Kv::new(
        "Time",
        format!(
            "{} · {:02}:{:02} UTC",
            age_label(m.epoch_s, now_s),
            time / 3_600,
            time % 3_600 / 60
        ),
    ));
    let hops = match m.hops {
        Some(0) => "direct".into(),
        Some(n) => format!("{n} hop(s)"),
        None => "hops unknown".into(),
    };
    rows.push(match m.snr {
        Some(snr) => Kv::new("Radio", format!("SNR {snr:+.1} dB · {hops}")),
        None => Kv::new("Radio", "Sent from this node"),
    });
    if !m.mine {
        rows.push(Kv::new("Node", format!("!{:08x}", m.from)).tone(Tone::Dim));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use cz_cap::ExpectedHardware;

    #[test]
    fn cycles_chat_nodes_pipe_and_gates_tx() {
        let mut m = Model::new(
            true,
            false,
            PreflightCheck::ok(ExpectedHardware::MeshtasticDaemon),
        );
        assert_eq!(m.view(), View::Chat);
        m.on_key(DeckKey::Right);
        assert_eq!(m.view(), View::Nodes);
        m.on_key(DeckKey::Soft(2));
        assert_eq!(m.view(), View::AlertPipe);
        m.on_key(DeckKey::Right);
        assert_eq!(m.view(), View::Chat);

        m.on_key(DeckKey::Enter); // Compose, without a message to open
        m.on_key(DeckKey::Down); // Check-in preset
        m.on_key(DeckKey::Enter); // triggers TxConfirm
        assert_eq!(m.view(), View::TxConfirm);
        let eff = m.on_key(DeckKey::Soft(4)); // Arm TX
        assert!(m.tx_armed());
        assert!(matches!(eff.first(), Some(Effect::SendText(_))));
    }

    #[test]
    fn alert_pipe_requires_antenna_confirmation_before_tx() {
        let mut m = Model::new(
            false,
            false,
            PreflightCheck::ok(ExpectedHardware::MeshtasticDaemon),
        );
        m.on_key(DeckKey::Left); // AlertPipe
        assert_eq!(m.view(), View::AlertPipe);
        assert!(m.on_key(DeckKey::Soft(4)).is_empty());
        assert_eq!(m.view(), View::TxConfirm);
        let eff = m.on_key(DeckKey::Enter);
        assert_eq!(eff, vec![Effect::TogglePipe]);
        assert_eq!(m.view(), View::AlertPipe);
    }

    #[test]
    fn passive_locks_every_way_to_a_message() {
        let mut m = Model::new(
            true,
            true,
            PreflightCheck::ok(ExpectedHardware::MeshtasticDaemon),
        );
        assert!(m.render().softkeys[4].locked);
        m.on_key(DeckKey::Soft(4));
        assert_eq!(m.view(), View::Chat);

        // Passive comes on while the message list is open.
        m.passive = false;
        m.on_key(DeckKey::Soft(4));
        assert_eq!(m.view(), View::Compose);
        m.passive = true;
        assert!(m.render().softkeys[4].locked);
        for _ in 0..3 {
            assert!(m.on_key(DeckKey::Enter).is_empty());
            m.on_key(DeckKey::Down);
        }
        assert_eq!(m.view(), View::Compose);
    }

    #[test]
    fn setup_opens_from_both_screens_and_passive_locks_it() {
        let stage = |mesh_stage| PreflightCheck {
            mesh_stage,
            ..PreflightCheck::checking(ExpectedHardware::MeshtasticDaemon)
        };
        let mut m = Model::new(false, false, stage(MeshStage0::SetupNeeded));
        assert_eq!(m.on_key(DeckKey::Soft(4)), vec![Effect::OpenSetup]);
        assert_eq!(m.on_key(DeckKey::Soft(1)), vec![Effect::RetryPreflight]);
        m.on_key(DeckKey::Soft(3));
        assert_eq!(m.view(), View::SetupGuide);
        assert_eq!(m.on_key(DeckKey::Enter), vec![Effect::OpenSetup]);

        m.passive = true;
        assert!(m.render().softkeys[4].locked);
        assert!(m.on_key(DeckKey::Soft(4)).is_empty());
        assert_eq!(m.toast, "Locked by Passive");
        m.on_key(DeckKey::Back);
        assert!(m.render().softkeys[4].locked);
        assert!(m.on_key(DeckKey::Enter).is_empty());

        // The other stages keep their own key.
        let mut m = Model::new(false, false, stage(MeshStage0::NoHardware));
        assert_eq!(m.on_key(DeckKey::Soft(4)), vec![Effect::RetryPreflight]);
        assert!(m.on_key(DeckKey::Soft(1)).is_empty());
    }

    #[test]
    fn a_region_change_needs_the_antenna_and_shows_what_the_node_has() {
        let mut m = Model::new(
            false,
            false,
            PreflightCheck::ok(ExpectedHardware::MeshtasticDaemon),
        );
        m.region = Some(0);
        assert!(format!("{:?}", m.render()).contains("Set a region first"));
        m.on_key(DeckKey::Soft(1));
        assert_eq!(m.view(), View::Region);
        assert!(format!("{:?}", m.render()).contains("UNSET"));

        // The antenna check comes first, and Back drops the change.
        assert!(m.on_key(DeckKey::Soft(4)).is_empty());
        assert_eq!(m.view(), View::TxConfirm);
        m.on_key(DeckKey::Soft(0));
        assert_eq!((m.view(), m.pending_tx.clone()), (View::Region, None));

        m.on_key(DeckKey::Enter);
        assert_eq!(
            m.on_key(DeckKey::Enter),
            vec![Effect::SetRegion(&REGIONS[0])]
        );
        // Back at once, and the header tells that the radio is not ready yet.
        assert_eq!((m.view(), m.stack.at_root()), (View::Chat, true));
        let chips = |m: &Model| m.render().chips.iter().map(|c| c.text.clone()).collect::<Vec<_>>();
        assert!(m.render().busy && chips(&m).contains(&"SET:US..".into()));
        assert!(m.request_send("hi".into()).is_empty());
        assert_eq!(m.toast, "Radio is restarting");

        m.on_key(DeckKey::Soft(1));
        assert!(format!("{:?}", m.render()).contains("[APPLYING]"));
        assert!(!m.render().softkeys[4].usable(), "one change at a time");
        assert!(m.on_key(DeckKey::Enter).is_empty());

        m.region_done(Ok(1));
        assert_eq!((m.region, m.toast.as_str()), (Some(1), "Region: US"));
        assert!(!m.render().busy && chips(&m).contains(&"US".into()));
        m.toast.clear();

        assert!(m.on_key(DeckKey::Enter).is_empty());
        assert_eq!((m.view(), m.toast.as_str()), (View::Chat, "Region: US"));

        // The node kept its own.
        m.on_key(DeckKey::Soft(1));
        m.on_key(DeckKey::Down);
        assert_eq!(
            m.on_key(DeckKey::Enter),
            vec![Effect::SetRegion(&REGIONS[1])]
        );
        m.region_done(Ok(1));
        assert_eq!((m.region, m.toast.as_str()), (Some(1), "Refused: still US"));

        // Nobody knows the region after a failure.
        m.on_key(DeckKey::Soft(1));
        m.on_key(DeckKey::Down);
        m.on_key(DeckKey::Enter);
        m.region_done(Err("no answer".into()));
        assert_eq!((m.region, m.region_busy.is_none()), (None, true));

        m.on_key(DeckKey::Soft(1));
        assert!(m.render().busy && format!("{:?}", m.render()).contains("Reading node region.."));
        m.region = Some(1);
        assert!(!m.render().busy);
    }

    fn online() -> Model {
        let ready = PreflightCheck::ok(ExpectedHardware::MeshtasticDaemon);
        let mut m = Model::new(false, false, ready);
        m.now_s = 10_000;
        m
    }

    fn heard(id: u32, from: u32, body: &str) -> ChatMessage {
        ChatMessage {
            id,
            from,
            body: body.into(),
            epoch_s: 9_880,
            snr: Some(4.5),
            hops: Some(2),
            ..ChatMessage::default()
        }
    }

    #[test]
    fn stop_service_works_in_passive_and_leads_to_start() {
        let stopped = || PreflightCheck {
            mesh_stage: MeshStage0::ServiceStopped,
            detected: "meshtasticd service is stopped".into(),
            ..PreflightCheck::default()
        };
        let mut m = online();
        m.passive = true;
        m.push_message(heard(1, 0x1122_3344, "hi"));
        m.on_key(DeckKey::Soft(3));
        assert!(m.render().text().contains("Service: Active (:4403)"));
        let key = m.render().softkeys[2].clone();
        assert!(key.label == "Stop Svc" && key.usable() && !key.locked && !m.tx_armed());
        assert_eq!(m.on_key(DeckKey::Soft(2)), vec![Effect::StopService]);
        assert!(m.render().busy && m.render().text().contains("Service: Stopping.."));
        assert!(m.on_key(DeckKey::Soft(2)).is_empty(), "one stop at a time");

        // It did not work: the view stays, and the key is there again.
        m.service_stopped(PreflightCheck::ok(ExpectedHardware::MeshtasticDaemon));
        assert_eq!((m.view(), m.toast.as_str()), (View::Advanced, "Could not stop mesh"));
        assert!(!m.render().busy && m.render().softkeys[2].usable());

        m.on_key(DeckKey::Soft(2));
        m.service_stopped(stopped());
        assert_eq!((m.view(), m.stack.at_root()), (View::Preflight, true));
        assert_eq!((m.toast.as_str(), m.messages.len()), ("meshtasticd stopped", 1));
        assert!(m.render().softkeys[4].locked, "Passive locks the start");
        m.passive = false;
        m.on_key(DeckKey::Soft(4));
        assert_eq!(m.on_key(DeckKey::Soft(4)), vec![Effect::StartService]);
        m.set_preflight(PreflightCheck::ok(ExpectedHardware::MeshtasticDaemon));
        assert_eq!(m.view(), View::Chat);

        m.on_key(DeckKey::Soft(3));
        for (demo, busy, check, why) in [
            (true, None, stopped(), "The demo uses no service"),
            (false, Some(&REGIONS[0]), PreflightCheck::default(), "Radio is restarting"),
            (false, None, stopped(), "Already stopped"),
        ] {
            (m.demo, m.region_busy, m.preflight) = (demo, busy, check);
            assert!(!m.render().softkeys[2].usable());
            assert!(m.on_key(DeckKey::Soft(2)).is_empty() && !m.stopping);
            assert_eq!(m.toast, why);
        }
    }

    #[test]
    fn enter_shows_a_node_and_an_advanced_row_in_full() {
        let mut m = online();
        let long_name = "Relay station on the north ridge, above the old quarry road";
        m.put_node(MeshNode {
            num: 0x0011_2233,
            long_name: long_name.into(),
            short_name: "RDG".into(),
            rssi: -97,
            snr: -3.25,
            lat: Some(37.783_912),
            lon: Some(-122.409_417),
            ..MeshNode::default()
        });
        let whole = |m: &Model| -> String {
            let popup = m.popup.as_ref().unwrap();
            assert!(m.render().text().contains(&format!("[{} 1-", popup.title)));
            popup.lines.iter().map(|l| l.text.clone()).collect::<Vec<_>>().join(" ")
        };
        m.on_key(DeckKey::Right);
        m.on_key(DeckKey::Enter);
        assert_eq!((m.view(), m.popup.is_none()), (View::NodeDetail, true));
        assert!(m.on_key(DeckKey::Enter).is_empty());
        let text = whole(&m);
        for part in [long_name, "!00112233", "37.783912, -122.409417", "-97 dBm"] {
            assert!(text.contains(part), "{part} in {text}");
        }
        assert!(m.on_key(DeckKey::Soft(4)).is_empty() && m.view() == View::NodeDetail);
        m.on_key(DeckKey::Back);
        assert_eq!((m.view(), m.popup.is_none()), (View::NodeDetail, true));
        m.on_key(DeckKey::Soft(4));
        assert_eq!(m.view(), View::Compose, "the key for a message is still there");

        m.stack.reset(View::Chat);
        m.stack.push(View::Advanced);
        let error = format!("meshtasticd: {}", "connection reset by peer ".repeat(6));
        m.logs.push_back(error.clone());
        m.on_key(DeckKey::End);
        assert!(m.on_key(DeckKey::Enter).is_empty());
        assert_eq!(whole(&m), error.trim_end());
    }

    #[test]
    fn a_text_is_in_the_chat_only_after_the_service_took_it() {
        let mut m = online();
        m.interlock.confirm_antenna("868/915 MHz");
        assert!(m.request_send("x".repeat(231)).is_empty());
        assert_eq!(m.toast, "Too long: 231/230");
        assert_eq!(m.request_send("hi".into()), vec![Effect::SendText("hi".into())]);
        assert!(m.messages.is_empty());

        let out = Outgoing {
            id: 5,
            text: "hi".into(),
        };
        m.text_sent(out.clone(), Err("meshtasticd: refused".into()));
        assert!(m.messages.is_empty() && m.toast.starts_with("Not sent"));
        m.text_sent(out, Ok(()));
        assert_eq!((m.messages[0].sender_label(), m.messages[0].mine), ("You".into(), true));
    }

    #[test]
    fn names_come_from_the_nodes_and_ages_go_on() {
        let mut m = online();
        m.push_message(heard(1, 0xAB, "first"));
        assert!(m.render().text().contains("!000000ab · 2m"), "{}", m.render().text());
        m.put_node(MeshNode {
            num: 0xAB,
            short_name: "RDG".into(),
            ..MeshNode::default()
        });
        assert!(m.render().text().contains("RDG · 2m"));
        m.push_message(heard(2, 0xAB, "second"));
        assert_eq!(m.messages[0].sender, "RDG");
        m.push_message(heard(2, 0xAB, "second"));
        assert_eq!(m.messages.len(), 2, "the same packet again");
        assert_eq!(m.nodes[0].last_heard, 9_880, "a text is a sign of life");
        m.now_s += 3_600;
        assert!(m.render().text().contains("RDG · 1h"));
    }

    #[test]
    fn an_open_message_is_whole_and_stays() {
        use cz_kit::geometry::row_px;
        let mut m = online();
        let long = "Ridge relay online ".repeat(13);
        let body = &long[..MAX_TEXT_BYTES];
        m.push_message(heard(1, 0xAB, body));
        m.push_message(heard(2, 0xAB, "newer"));
        m.on_key(DeckKey::Down);
        m.push_message(heard(3, 0xAB, "newest"));
        assert_eq!(m.messages[m.chat_nav.sel].id, 1);

        m.on_key(DeckKey::Enter);
        assert_eq!(m.view(), View::ChatDetail);
        let rows = message_rows(m.selected_message.as_ref().unwrap(), m.now_s);
        let text: Vec<_> = rows
            .iter()
            .filter(|r| matches!(r.key.as_str(), "Text" | ""))
            .map(|r| r.value.clone())
            .collect();
        assert!(text.iter().all(|l| row_px(l) <= MESSAGE_TEXT_PX));
        assert_eq!(text.join(" "), body.trim_end());
        assert!(rows.iter().any(|r| r.value == "SNR +4.5 dB · 2 hop(s)"));

        m.on_key(DeckKey::Soft(1));
        let qr = m.qr_summary_payload().unwrap().2;
        for i in 10..100 {
            m.push_message(heard(i, 0xAB, "flood"));
        }
        assert_eq!(m.messages.len(), MAX_MESSAGES);
        assert_eq!(m.qr_summary_payload().unwrap().2, qr);
        m.on_key(DeckKey::Soft(0));
        m.on_key(DeckKey::Soft(4));
        assert_eq!(m.view(), View::Compose);
    }

    #[test]
    fn earlier_history_joins_without_moving_the_cursors() {
        let mut m = online();
        for (i, n) in [(4, 40), (5, 50)] {
            m.push_message(ChatMessage {
                epoch_s: 9_000 + u64::from(i),
                ..heard(i, n, "live")
            });
            m.put_node(MeshNode {
                num: n,
                last_heard: 9_000,
                ..MeshNode::default()
            });
        }
        m.chat_nav.select(1);
        m.node_nav.select(1);
        let earlier = History {
            messages: vec![
                ChatMessage {
                    epoch_s: 9_500,
                    ..heard(6, 60, "late")
                },
                ChatMessage {
                    epoch_s: 100,
                    ..heard(1, 10, "old")
                },
            ],
            nodes: vec![MeshNode {
                num: 10,
                ..MeshNode::default()
            }],
        };
        m.add_history(earlier.clone());
        m.add_history(earlier);
        assert_eq!(m.messages.iter().map(|m| m.id).collect::<Vec<_>>(), [6, 5, 4, 1]);
        assert_eq!(m.messages[m.chat_nav.sel].id, 4);
        assert_eq!((m.nodes.len(), m.nodes[m.node_nav.sel].num), (3, 50));
    }

    #[test]
    fn passive_shows_the_region_but_does_not_change_it() {
        let mut m = Model::new(
            false,
            true,
            PreflightCheck::ok(ExpectedHardware::MeshtasticDaemon),
        );
        m.region = Some(9);
        m.on_key(DeckKey::Soft(1));
        assert_eq!(m.view(), View::Region);
        let screen = m.render();
        assert!(format!("{screen:?}").contains("LoRa Region: RU"));
        assert!(screen.softkeys[4].locked);
        assert!(m.on_key(DeckKey::Soft(4)).is_empty());
        assert_eq!(
            (m.view(), m.toast.as_str()),
            (View::Region, "Locked by Passive")
        );

        // Passive comes on during the antenna check.
        m.passive = false;
        m.on_key(DeckKey::Enter);
        assert_eq!(m.view(), View::TxConfirm);
        m.passive = true;
        assert!(m.on_key(DeckKey::Enter).is_empty());
        assert!(m.region_busy.is_none());
    }

    #[test]
    fn region_texts_fit_the_panel() {
        use cz_kit::geometry::fit_title_px;
        let mut m = Model::new(
            false,
            false,
            PreflightCheck::ok(ExpectedHardware::MeshtasticDaemon),
        );
        m.on_key(DeckKey::Soft(1));
        for r in &REGIONS {
            for busy in [None, Some(r)] {
                for now in [None, Some(0), Some(r.code)] {
                    (m.region_busy, m.region) = (busy, now);
                    let Body::Table(t) = m.render().body else {
                        panic!("not a table");
                    };
                    assert_eq!(fit_title_px(&t.header, 300), t.header);
                }
            }
            m.region_busy = Some(r);
            for result in [Ok(r.code), Ok(99), Err("no answer".into())] {
                m.region_done(result);
                let px = cz_kit::screen::TOAST_PX;
                assert_eq!(fit_title_px(&m.toast, px), m.toast);
            }
        }
    }

    #[test]
    fn position_needs_a_fix() {
        let mut m = Model::new(
            false,
            false,
            PreflightCheck::ok(ExpectedHardware::MeshtasticDaemon),
        );
        let mut fix = GnssFix {
            mode: FixMode::Fix2D,
            lat: Some(1.0),
            lon: Some(2.0),
            ..GnssFix::default()
        };
        m.set_fix(fix.clone());
        assert!(m.my_fix.is_some());
        fix.mode = FixMode::NoFix;
        m.set_fix(fix);
        assert!(m.my_fix.is_none());
    }
}
