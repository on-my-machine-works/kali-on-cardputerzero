//! The LoRa region of the node.
//!
//! `meshtasticd` keeps it in its own database, not in the YAML file, and changes it when a client
//! of `:4403` sends an admin message with the whole `LoRaConfig`. Then it restarts, and serves
//! only one client at a time: the listener must stop first.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::proto::{
    decode_from_radio, encode_set_lora_config, encode_want_config, lora_region, with_lora_region,
    FromRadioMsg, FRAME_START_1, FRAME_START_2, NONCE_ONLY_CONFIG,
};

#[derive(Debug, PartialEq)]
pub struct Region {
    pub name: &'static str,
    /// `Config.LoRaConfig.RegionCode`.
    pub code: u32,
    /// The band in MHz.
    pub band: &'static str,
    pub place: &'static str,
}

impl Region {
    /// Whether the 868/915 MHz antenna of the Cap fits.
    pub fn fits_cap(&self) -> bool {
        self.band.starts_with(['8', '9'])
    }
}

/// The regions that the app offers, each with a code of its own, so the node reads back what a
/// person chose. Meshtastic has no code for the UK, which uses the European one.
pub const REGIONS: [Region; 9] = [
    Region {
        name: "US",
        code: 1,
        band: "902-928",
        place: "United States",
    },
    Region {
        name: "EU_868",
        code: 3,
        band: "869.4-869.65",
        place: "EU / UK 868 MHz",
    },
    Region {
        name: "EU_433",
        code: 2,
        band: "433-434",
        place: "Europe",
    },
    Region {
        name: "CN",
        code: 4,
        band: "470-510",
        place: "China",
    },
    Region {
        name: "JP",
        code: 5,
        band: "920.5-923.5",
        place: "Japan",
    },
    Region {
        name: "ANZ",
        code: 6,
        band: "915-928",
        place: "Australia, NZ",
    },
    Region {
        name: "KR",
        code: 7,
        band: "920-923",
        place: "Korea",
    },
    Region {
        name: "TW",
        code: 8,
        band: "920-925",
        place: "Taiwan",
    },
    Region {
        name: "IN",
        code: 10,
        band: "865-867",
        place: "India",
    },
];

/// The upstream names, by code. A node can have a region that the app does not offer.
const NAMES: [&str; 27] = [
    "UNSET", "US", "EU_433", "EU_868", "CN", "JP", "ANZ", "KR", "TW", "RU", "IN", "NZ_865", "TH",
    "LORA_24", "UA_433", "UA_868", "MY_433", "MY_919", "SG_923", "PH_433", "PH_868", "PH_915",
    "ANZ_433", "KZ_433", "KZ_863", "NP_865", "BR_902",
];

pub fn name(code: u32) -> String {
    NAMES
        .get(code as usize)
        .map_or_else(|| format!("region {code}"), ToString::to_string)
}

#[derive(Copy, Clone)]
pub struct Timing {
    /// To answer a config request.
    pub answer: Duration,
    /// To start the restart after a change. The service waits a few seconds.
    pub restart: Duration,
    /// To come back after it.
    pub back: Duration,
    pub retry: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            answer: Duration::from_secs(8),
            restart: Duration::from_secs(12),
            back: Duration::from_secs(45),
            retry: Duration::from_secs(1),
        }
    }
}

fn unreachable(addr: SocketAddr, why: impl std::fmt::Display) -> String {
    format!("meshtasticd ({addr}) unreachable: {why}")
}

/// More than any frame of the protocol. A longer one is boot text that looks like a start.
const MAX_FRAME: usize = 4096;

pub(crate) struct Frames {
    pub(crate) stream: TcpStream,
    pending: Vec<u8>,
}

impl Frames {
    pub(crate) fn new(stream: TcpStream) -> Self {
        Self {
            stream,
            pending: Vec::new(),
        }
    }

    /// The next message, or `None` at the deadline. An error means that the connection ended.
    pub(crate) fn next(&mut self, deadline: Instant) -> io::Result<Option<FromRadioMsg>> {
        let mut chunk = [0u8; 2048];
        loop {
            if let Some(body) = self.take() {
                return Ok(Some(decode_from_radio(&body)));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            self.stream.set_read_timeout(Some(left))?;
            match self.stream.read(&mut chunk) {
                Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                Ok(n) => self.pending.extend_from_slice(&chunk[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) => {}
                Err(e) => return Err(e),
            }
        }
    }

    /// Takes the first complete frame. The service may print text between two frames.
    fn take(&mut self) -> Option<Vec<u8>> {
        let len = loop {
            let start = self
                .pending
                .windows(2)
                .position(|w| w == [FRAME_START_1, FRAME_START_2])
                .unwrap_or_else(|| self.pending.len().saturating_sub(1));
            self.pending.drain(..start);
            let len = usize::from(u16::from_be_bytes([
                *self.pending.get(2)?,
                *self.pending.get(3)?,
            ]));
            if len <= MAX_FRAME {
                break len;
            }
            self.pending.drain(..2);
        };
        if self.pending.len() < 4 + len {
            return None;
        }
        let body = self.pending[4..4 + len].to_vec();
        self.pending.drain(..4 + len);
        Some(body)
    }
}

struct Node {
    frames: Frames,
    num: u32,
    lora: Vec<u8>,
}

fn connect(addr: SocketAddr, t: &Timing) -> Result<Node, String> {
    let deadline = Instant::now() + t.answer;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(800))
        .map_err(|e| unreachable(addr, e))?;
    let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));
    stream
        .write_all(&encode_want_config(NONCE_ONLY_CONFIG))
        .map_err(|e| unreachable(addr, e))?;
    let mut frames = Frames::new(stream);
    let (mut num, mut lora) = (None, None);
    while let Some(msg) = frames.next(deadline).map_err(|e| unreachable(addr, e))? {
        match msg {
            FromRadioMsg::MyNodeNum(n) => num = Some(n),
            FromRadioMsg::LoraConfig(bytes) => lora = Some(bytes),
            FromRadioMsg::ConfigComplete(NONCE_ONLY_CONFIG) => break,
            _ => {}
        }
    }
    match (num, lora) {
        (Some(num), Some(lora)) => Ok(Node { frames, num, lora }),
        _ => Err("meshtasticd sent no LoRa config".into()),
    }
}

fn region_of(node: &Node) -> Result<u32, String> {
    lora_region(&node.lora).ok_or_else(|| "meshtasticd sent a damaged LoRa config".into())
}

pub fn read(addr: SocketAddr, t: &Timing) -> Result<u32, String> {
    region_of(&connect(addr, t)?)
}

/// Changes the region and returns the one that the service has after its restart, which is the old
/// one when it refused. `passive` is asked again just before the change goes out: a node with a
/// region transmits.
pub fn set(
    addr: SocketAddr,
    code: u32,
    passive: &dyn Fn() -> bool,
    t: &Timing,
) -> Result<u32, String> {
    let locked = || Err("Locked by Passive".to_string());
    if passive() {
        return locked();
    }
    let mut node = connect(addr, t)?;
    if region_of(&node)? == code {
        return Ok(code);
    }
    let lora =
        with_lora_region(&node.lora, code).ok_or("meshtasticd sent a damaged LoRa config")?;
    if passive() {
        return locked();
    }
    // The service drops a packet with the number of an earlier one.
    let id = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1, |d| (d.as_millis() as u32).max(1));
    node.frames
        .stream
        .write_all(&encode_set_lora_config(&lora, node.num, id))
        .map_err(|e| unreachable(addr, e))?;

    // The old process keeps answering until it restarts, so wait for the end of the connection.
    let deadline = Instant::now() + t.restart;
    while let Ok(Some(_)) = node.frames.next(deadline) {}
    drop(node);

    let deadline = Instant::now() + t.back;
    loop {
        match read(addr, t) {
            Err(_) if Instant::now() < deadline => thread::sleep(t.retry),
            Err(why) => return Err(format!("no answer after the change: {why}")),
            done => return done,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::tests::{
        from_radio_complete, from_radio_config, from_radio_my_node, lora_in_admin, sample_lora,
    };
    use std::cell::Cell;
    use std::net::TcpListener;
    use std::sync::mpsc;

    const NODE: u32 = 0x1122_3344;
    const FAST: Timing = Timing {
        answer: Duration::from_millis(600),
        restart: Duration::from_millis(600),
        back: Duration::from_millis(900),
        retry: Duration::from_millis(20),
    };

    /// What the fake service does with an admin message.
    #[derive(Copy, Clone, PartialEq)]
    enum Service {
        Applies,
        Ignores,
        Dies,
    }

    /// A service that knows its config, restarts after a change, and reports each `LoRaConfig`
    /// that it was sent.
    fn service(lora: Vec<u8>, does: Service) -> (SocketAddr, mpsc::Receiver<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut lora = lora;
            while let Ok((mut conn, _)) = listener.accept() {
                let mut request = [0u8; 8];
                if conn.read_exact(&mut request).is_err() {
                    continue;
                }
                assert_eq!(request[..], encode_want_config(NONCE_ONLY_CONFIG)[..]);
                let mut answer = b"boot text ".to_vec();
                answer.extend(from_radio_my_node(NODE));
                answer.extend(from_radio_config(&lora));
                answer.extend(from_radio_complete(NONCE_ONLY_CONFIG));
                // In two pieces that split a frame.
                let (a, b) = answer.split_at(23);
                conn.write_all(a).unwrap();
                thread::sleep(Duration::from_millis(10));
                conn.write_all(b).unwrap();

                let mut frame = vec![0u8; 4];
                if conn.read_exact(&mut frame).is_err() {
                    continue;
                }
                let len = usize::from(u16::from_be_bytes([frame[2], frame[3]]));
                frame.resize(4 + len, 0);
                conn.read_exact(&mut frame[4..]).unwrap();
                let new = lora_in_admin(&frame, NODE).unwrap();
                tx.send(new.clone()).unwrap();
                match does {
                    Service::Applies => lora = new,
                    Service::Ignores => {}
                    Service::Dies => return,
                }
            }
        });
        (addr, rx)
    }

    #[test]
    fn codes_are_the_upstream_ones() {
        // meshtastic/protobufs config.proto, Config.LoRaConfig.RegionCode.
        let expected = [
            ("US", 1),
            ("EU_868", 3),
            ("EU_433", 2),
            ("CN", 4),
            ("JP", 5),
            ("ANZ", 6),
            ("KR", 7),
            ("TW", 8),
            ("IN", 10),
        ];
        assert_eq!(REGIONS.map(|r| (r.name, r.code)), expected);
        for r in &REGIONS {
            assert_eq!(name(r.code), r.name, "the node reads back what was set");
            assert_eq!(REGIONS.iter().filter(|o| o.code == r.code).count(), 1);
        }
        assert_eq!(
            (name(0), name(9), name(26)),
            ("UNSET".into(), "RU".into(), "BR_902".into())
        );
        assert_eq!(name(99), "region 99");
        let other: Vec<_> = REGIONS
            .iter()
            .filter(|r| !r.fits_cap())
            .map(|r| r.name)
            .collect();
        assert_eq!(other, ["EU_433", "CN"]);
    }

    #[test]
    fn changes_only_the_region_and_reads_it_back() {
        let (addr, sent) = service(sample_lora(Some(1)), Service::Applies);
        assert_eq!(read(addr, &FAST), Ok(1));
        assert_eq!(set(addr, 3, &|| false, &FAST), Ok(3));
        assert_eq!(sent.recv().unwrap(), sample_lora(Some(3)));
        assert_eq!(read(addr, &FAST), Ok(3));

        // The same region again is not a change, and needs no restart.
        assert_eq!(set(addr, 3, &|| false, &FAST), Ok(3));
        assert!(sent.try_recv().is_err());
    }

    #[test]
    fn a_node_without_a_region_gets_one() {
        let (addr, sent) = service(sample_lora(None), Service::Applies);
        assert_eq!(read(addr, &FAST), Ok(0));
        assert_eq!(set(addr, 8, &|| false, &FAST), Ok(8));
        assert_eq!(lora_region(&sent.recv().unwrap()), Some(8));
    }

    #[test]
    fn a_refused_change_shows_the_region_that_is_there() {
        let (addr, sent) = service(sample_lora(Some(1)), Service::Ignores);
        assert_eq!(set(addr, 3, &|| false, &FAST), Ok(1));
        assert!(sent.recv().is_ok());
    }

    #[test]
    fn passive_sends_nothing_also_when_it_comes_on_late() {
        let (addr, sent) = service(sample_lora(Some(1)), Service::Applies);
        assert_eq!(
            set(addr, 3, &|| true, &FAST),
            Err("Locked by Passive".into())
        );
        let asked = Cell::new(0);
        let late = || {
            asked.set(asked.get() + 1);
            asked.get() > 1
        };
        assert_eq!(set(addr, 3, &late, &FAST), Err("Locked by Passive".into()));
        assert!(sent.try_recv().is_err());
        assert_eq!(read(addr, &FAST), Ok(1), "reading stays allowed");
    }

    #[test]
    fn a_service_that_does_not_come_back_is_an_error() {
        let (addr, _sent) = service(sample_lora(Some(1)), Service::Dies);
        let why = set(addr, 3, &|| false, &FAST).unwrap_err();
        assert!(
            why.starts_with("no answer after the change: meshtasticd"),
            "{why}"
        );
        let why = read(addr, &FAST).unwrap_err();
        assert!(why.contains("unreachable"), "{why}");
    }
}
