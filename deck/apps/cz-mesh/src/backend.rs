use std::collections::VecDeque;
use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use cz_cap::mesh::link::{self, HeardText};
use cz_cap::mesh::proto::{
    encode_text, encode_want_config, lora_region, FromRadioMsg, BROADCAST_ADDR,
};
use cz_cap::mesh::Frames;

use crate::history::{ChatMessage, MeshNode};
use crate::region;

#[derive(Clone, Debug, PartialEq)]
pub struct Outgoing {
    pub id: u32,
    pub text: String,
}

/// The texts that wait for the connection of the listener. The service serves one client, so a
/// second connection would end the first.
#[derive(Default)]
pub struct Outbox(Mutex<VecDeque<Outgoing>>);

impl Outbox {
    pub fn push(&self, out: Outgoing) {
        self.queue().push_back(out);
    }

    fn pop(&self) -> Option<Outgoing> {
        self.queue().pop_front()
    }

    fn queue(&self) -> std::sync::MutexGuard<'_, VecDeque<Outgoing>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn fail_all(&self, why: &str, on_event: &dyn Fn(MeshEvent)) {
        while let Some(out) = self.pop() {
            on_event(MeshEvent::Sent(out, Err(why.into())));
        }
    }
}

#[derive(Clone, Debug)]
pub enum MeshEvent {
    Message(ChatMessage),
    Node(MeshNode),
    MyNode(u32),
    Region(u32),
    Sent(Outgoing, Result<(), String>),
    /// The service took a text of another program.
    Forwarded(String),
}

pub trait MeshBackend: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn endpoint(&self) -> String;
    /// Changes the LoRa region and returns the one that the node has afterwards. `listen` must not
    /// run at that time: the service serves one client. Refused in Passive.
    fn set_region(&self, code: u32) -> Result<u32, String>;
    /// Reports what the mesh says, and sends what is in `outbox`, until `stop`.
    fn listen(&self, stop: &AtomicBool, outbox: &Outbox, on_event: &dyn Fn(MeshEvent));
}

fn sleep_interruptible(flag: &AtomicBool, total_ms: u64) {
    let steps = (total_ms / 100).max(1);
    for _ in 0..steps {
        if flag.load(Ordering::Relaxed) {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// Active v1.0 backend: local `meshtasticd` framed `ToRadio`/`FromRadio` TCP stream (`127.0.0.1:4403`).
#[derive(Clone, Debug)]
pub struct MeshtasticTcp {
    addr: SocketAddr,
    /// Where other programs find the way to this connection.
    shared: Option<PathBuf>,
}

impl Default for MeshtasticTcp {
    /// `CZ_MESH_ADDR` is for tests.
    fn default() -> Self {
        let other = std::env::var("CZ_MESH_ADDR").ok().and_then(|a| a.parse().ok());
        Self::new(other.unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 4403))))
    }
}

impl MeshtasticTcp {
    pub fn new(addr: SocketAddr) -> Self {
        Self {
            addr,
            shared: link::shared_dir().ok(),
        }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
}

/// How long the listener waits for the service before it looks at the outbox again.
const LISTEN_STEP: Duration = Duration::from_millis(200);
const RETRY_MS: u64 = 1500;

fn lost(e: std::io::Error) -> String {
    format!("meshtasticd: {e}")
}

/// The outer error is the end of the connection.
fn send(frames: &mut Frames, id: u32, text: &str) -> Result<Result<(), String>, String> {
    if cz_cap::passive_enabled() {
        return Ok(Err("Locked by Passive".into()));
    }
    let frame = encode_text(text, BROADCAST_ADDR, 0, id);
    frames.stream.write_all(&frame).map(Ok).map_err(lost)
}

impl MeshtasticTcp {
    fn serve(
        &self,
        stop: &AtomicBool,
        outbox: &Outbox,
        on_event: &dyn Fn(MeshEvent),
    ) -> Result<(), String> {
        let mut stream =
            TcpStream::connect_timeout(&self.addr, Duration::from_millis(800)).map_err(lost)?;
        let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));
        stream.write_all(&encode_want_config(101)).map_err(lost)?;
        let mut frames = Frames::new(stream);
        let others = self.shared.as_deref().map(link::Outbox::open);
        if let Some(Err(e)) = &others {
            eprintln!("mesh outbox: {e}");
        }
        while !stop.load(Ordering::Relaxed) {
            while let Some(out) = outbox.pop() {
                let sent = send(&mut frames, out.id, &out.text);
                let answer = sent.clone().unwrap_or_else(Err);
                on_event(MeshEvent::Sent(out, answer));
                let _ = sent?;
            }
            if let Some(Ok(others)) = &others {
                let mut end = Ok(());
                others.serve(&mut |id, text| {
                    let sent = send(&mut frames, id, text);
                    end = sent.clone().map(|_| ());
                    let answer = sent.unwrap_or_else(Err);
                    if answer.is_ok() {
                        on_event(MeshEvent::Forwarded(text.into()));
                    }
                    answer
                });
                end?;
            }
            if let Some(ev) = frames
                .next(Instant::now() + LISTEN_STEP)
                .map_err(lost)?
                .and_then(event_of)
            {
                on_event(ev);
            }
        }
        Ok(())
    }
}

fn event_of(msg: FromRadioMsg) -> Option<MeshEvent> {
    let finite = |v: f32| if v.is_finite() { v } else { 0.0 };
    Some(match msg {
        FromRadioMsg::TextMessage { .. } => MeshEvent::Message(HeardText::of(msg)?.into()),
        FromRadioMsg::NodeInfo {
            num,
            long_name,
            short_name,
            snr,
            last_heard,
            hops_away,
            lat,
            lon,
        } => MeshEvent::Node(MeshNode {
            num,
            // What the firmware shows for a node that has not said its name.
            short_name: if short_name.is_empty() {
                format!("{:04x}", num & 0xFFFF)
            } else {
                short_name
            },
            long_name: if long_name.is_empty() {
                "Mesh Node".into()
            } else {
                long_name
            },
            snr: finite(snr),
            rssi: 0,
            hops: hops_away,
            last_heard: u64::from(last_heard),
            lat,
            lon,
        }),
        FromRadioMsg::MyNodeNum(num) => MeshEvent::MyNode(num),
        FromRadioMsg::LoraConfig(lora) => MeshEvent::Region(lora_region(&lora)?),
        _ => return None,
    })
}

impl MeshBackend for MeshtasticTcp {
    fn name(&self) -> &'static str {
        "Meshtastic TCP"
    }

    fn endpoint(&self) -> String {
        self.addr.to_string()
    }

    fn set_region(&self, code: u32) -> Result<u32, String> {
        region::set(
            self.addr,
            code,
            &cz_cap::passive_enabled,
            &region::Timing::default(),
        )
    }

    fn listen(&self, stop: &AtomicBool, outbox: &Outbox, on_event: &dyn Fn(MeshEvent)) {
        while !stop.load(Ordering::Relaxed) {
            if let Err(why) = self.serve(stop, outbox, on_event) {
                outbox.fail_all(&why, on_event);
                sleep_interruptible(stop, RETRY_MS);
            }
        }
    }
}

/// Extension point for v1.1 MeshCore Companion radio transport:
/// - For 14-pin Cap LoRa-1262 native MeshCore daemon: assert `ext_5v_out=1` + `PI4IOE5V6408`
///   (`0x43`) `P0=1` LNA enable via `cz_cap::lora_power_on()` before opening `/dev/spidev0.1`.
/// - For external USB Companion nodes (`/dev/ttyACM*`, `/dev/ttyUSB*` at 115200 8N1) or local
///   socket bridge: exchange MeshCore Companion frames (`0x3C` `<` host->radio, `0x3E` `>`
///   radio->host, followed by `u16` little-endian length + command byte + payload).
#[derive(Clone, Debug)]
pub struct MeshCoreCompanion {
    pub device_path: String,
}

impl MeshCoreCompanion {
    pub const FRAME_HOST_TO_RADIO: u8 = 0x3C;
    pub const FRAME_RADIO_TO_HOST: u8 = 0x3E;

    pub fn new(device_path: impl Into<String>) -> Self {
        Self {
            device_path: device_path.into(),
        }
    }
}

impl MeshBackend for MeshCoreCompanion {
    fn name(&self) -> &'static str {
        "MeshCore Companion (v1.1)"
    }

    fn endpoint(&self) -> String {
        self.device_path.clone()
    }

    fn set_region(&self, _code: u32) -> Result<u32, String> {
        Err("MeshCore Companion has no region setting".into())
    }

    fn listen(&self, stop: &AtomicBool, outbox: &Outbox, on_event: &dyn Fn(MeshEvent)) {
        while !stop.load(Ordering::Relaxed) {
            outbox.fail_all("MeshCore Companion cannot send yet", on_event);
            sleep_interruptible(stop, 1000);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cz_cap::mesh::link::send_through_app;
    use cz_cap::mesh::proto::sample::{
        from_radio_config, from_radio_my_node, from_radio_text, sample_lora, text_in_packet,
    };
    use std::io::Read;
    use std::net::TcpListener;
    use std::sync::{mpsc, Arc};

    const LONG: Duration = Duration::from_secs(5);

    #[test]
    fn backends_report_distinct_names_and_endpoints() {
        let mt = MeshtasticTcp::default();
        assert_eq!(mt.name(), "Meshtastic TCP");
        assert_eq!(mt.endpoint(), "127.0.0.1:4403");

        let mc = MeshCoreCompanion::new("/dev/ttyACM0");
        assert_eq!(mc.name(), "MeshCore Companion (v1.1)");
        assert_eq!(mc.endpoint(), "/dev/ttyACM0");
        assert!(mc.set_region(1).is_err());
    }

    fn read_frame(conn: &mut TcpStream) -> Vec<u8> {
        let mut frame = vec![0u8; 4];
        conn.read_exact(&mut frame).unwrap();
        let len = usize::from(u16::from_be_bytes([frame[2], frame[3]]));
        frame.resize(4 + len, 0);
        conn.read_exact(&mut frame[4..]).unwrap();
        frame
    }

    struct Running {
        events: mpsc::Receiver<MeshEvent>,
        stop: Arc<AtomicBool>,
        outbox: Arc<Outbox>,
        thread: Option<thread::JoinHandle<()>>,
    }

    impl Running {
        fn at(addr: SocketAddr) -> Self {
            Self::sharing(addr, None)
        }

        fn sharing(addr: SocketAddr, shared: Option<PathBuf>) -> Self {
            let (tx, events) = mpsc::channel();
            let stop = Arc::new(AtomicBool::new(false));
            let outbox = Arc::new(Outbox::default());
            let (s, o) = (Arc::clone(&stop), Arc::clone(&outbox));
            let thread = thread::spawn(move || {
                MeshtasticTcp { addr, shared }.listen(&s, &o, &|ev| {
                    let _ = tx.send(ev);
                });
            });
            Self {
                events,
                stop,
                outbox,
                thread: Some(thread),
            }
        }

        fn next(&self) -> MeshEvent {
            self.events.recv_timeout(LONG).unwrap()
        }

        fn send(&self, id: u32, text: &str) {
            self.outbox.push(Outgoing {
                id,
                text: text.into(),
            });
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            let _ = self.thread.take().unwrap().join();
        }
    }

    #[test]
    fn texts_go_out_on_the_connection_that_listens() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mesh = Running::at(listener.local_addr().unwrap());
        let (mut conn, _) = listener.accept().unwrap();
        conn.set_read_timeout(Some(LONG)).unwrap();
        assert_eq!(read_frame(&mut conn), encode_want_config(101));

        // Boot text, and a frame in two pieces with a pause that is longer than one step.
        conn.write_all(b"boot \x94\xC3\xFF\xFF text").unwrap();
        conn.write_all(&from_radio_my_node(9)).unwrap();
        let config = from_radio_config(&sample_lora(Some(3)));
        conn.write_all(&config[..7]).unwrap();
        thread::sleep(LISTEN_STEP + Duration::from_millis(100));
        conn.write_all(&config[7..]).unwrap();
        assert!(matches!(mesh.next(), MeshEvent::MyNode(9)));
        assert!(matches!(mesh.next(), MeshEvent::Region(3)));

        for (id, text) in [(71, "one"), (72, "two")] {
            mesh.send(id, text);
            let frame = read_frame(&mut conn);
            assert_eq!(text_in_packet(&frame), Some((id, text.into())));
            let MeshEvent::Sent(out, Ok(())) = mesh.next() else {
                panic!("not sent");
            };
            assert_eq!((out.id, out.text.as_str()), (id, text));
        }

        conn.write_all(&from_radio_text(0x1122_3344, 5, 1_798_000_000, "hi"))
            .unwrap();
        let MeshEvent::Message(msg) = mesh.next() else {
            panic!("not a message");
        };
        assert_eq!((msg.id, msg.from, msg.epoch_s), (5, 0x1122_3344, 1_798_000_000));
        assert_eq!((msg.snr, msg.hops), (Some(6.5), Some(1)));

        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_err(), "one connection for all");
    }

    #[test]
    fn texts_of_other_programs_go_out_on_the_same_connection() {
        let dir = std::env::temp_dir().join(format!("cz-mesh-share-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mesh = Running::sharing(listener.local_addr().unwrap(), Some(dir.clone()));
        let (mut conn, _) = listener.accept().unwrap();
        conn.set_read_timeout(Some(LONG)).unwrap();
        read_frame(&mut conn);
        let socket = dir.join(link::OUTBOX);
        while !socket.exists() {
            thread::sleep(Duration::from_millis(5));
        }

        for (id, text) in [(5, "alert one"), (6, "alert two")] {
            assert_eq!(send_through_app(&dir, id, text, LONG), Some(Ok(())));
            assert_eq!(text_in_packet(&read_frame(&mut conn)), Some((id, text.into())));
            assert!(matches!(mesh.next(), MeshEvent::Forwarded(t) if t == text));
        }
        mesh.send(7, "own");
        assert_eq!(text_in_packet(&read_frame(&mut conn)), Some((7, "own".into())));
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_err(), "nobody made another connection");

        drop(mesh);
        assert!(!socket.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_text_without_a_service_fails_and_does_not_wait_for_ever() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let mesh = Running::at(addr);
        mesh.send(1, "lost");
        let MeshEvent::Sent(out, Err(why)) = mesh.next() else {
            panic!("not refused");
        };
        assert_eq!(out.text, "lost");
        assert!(why.starts_with("meshtasticd: "), "{why}");
    }
}
