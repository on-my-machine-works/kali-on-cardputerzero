use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::proto::{
    decode_from_radio, encode_text, encode_want_config, lora_region, FromRadioMsg, BROADCAST_ADDR,
};
use crate::region;
use crate::state::{ChatMessage, MeshNode};

#[derive(Clone, Debug)]
pub enum MeshEvent {
    Message(ChatMessage),
    Node(MeshNode),
    Region(u32),
}

pub trait MeshBackend: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn endpoint(&self) -> String;
    fn send_broadcast_text(&self, text: &str, packet_id: u32) -> Result<(), String>;
    /// Changes the LoRa region and returns the one that the node has afterwards. The listener must
    /// not run: the service serves one client. Refused in Passive.
    fn set_region(&self, code: u32) -> Result<u32, String>;
    fn spawn_listener(
        &self,
        stop: Arc<AtomicBool>,
        on_event: Box<dyn Fn(MeshEvent) + Send + Sync>,
    ) -> JoinHandle<()>;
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
}

impl Default for MeshtasticTcp {
    fn default() -> Self {
        Self::new("127.0.0.1:4403".parse().expect("valid localhost mesh addr"))
    }
}

impl MeshtasticTcp {
    pub fn new(addr: SocketAddr) -> Self {
        Self { addr }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
}

impl MeshBackend for MeshtasticTcp {
    fn name(&self) -> &'static str {
        "Meshtastic TCP"
    }

    fn endpoint(&self) -> String {
        self.addr.to_string()
    }

    fn send_broadcast_text(&self, text: &str, packet_id: u32) -> Result<(), String> {
        let frame = encode_text(text, BROADCAST_ADDR, 0, packet_id);
        let mut stream = TcpStream::connect_timeout(&self.addr, Duration::from_millis(600))
            .map_err(|e| format!("meshtasticd: {e}"))?;
        stream.write_all(&frame).map_err(|e| e.to_string())?;
        let _ = stream.flush();
        Ok(())
    }

    fn set_region(&self, code: u32) -> Result<u32, String> {
        region::set(
            self.addr,
            code,
            &cz_cap::passive_enabled,
            &region::Timing::default(),
        )
    }

    fn spawn_listener(
        &self,
        stop: Arc<AtomicBool>,
        on_event: Box<dyn Fn(MeshEvent) + Send + Sync>,
    ) -> JoinHandle<()> {
        let addr = self.addr;
        thread::spawn(move || {
            let mut hdr = [0u8; 4];
            while !stop.load(Ordering::Relaxed) {
                let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(800))
                else {
                    sleep_interruptible(&stop, 1500);
                    continue;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_millis(400)));
                let _ = stream.write_all(&encode_want_config(101));
                while !stop.load(Ordering::Relaxed) {
                    match stream.read_exact(&mut hdr) {
                        Ok(()) if hdr[0] == 0x94 && hdr[1] == 0xC3 => {
                            let len = ((hdr[2] as usize) << 8) | hdr[3] as usize;
                            if len == 0 || len > 4096 {
                                continue;
                            }
                            let mut body = vec![0u8; len];
                            if stream.read_exact(&mut body).is_err() {
                                break;
                            }
                            match decode_from_radio(&body) {
                                FromRadioMsg::TextMessage { from, text, .. } => {
                                    on_event(MeshEvent::Message(ChatMessage {
                                        sender: format!("!{from:04x}"),
                                        body: text,
                                        age: "now".into(),
                                        mine: false,
                                    }));
                                }
                                FromRadioMsg::NodeInfo {
                                    num,
                                    long_name,
                                    short_name,
                                    snr,
                                    hops_away,
                                    lat,
                                    lon,
                                    ..
                                } => {
                                    on_event(MeshEvent::Node(MeshNode {
                                        num,
                                        short_name: if short_name.is_empty() {
                                            format!("{num:04X}")
                                        } else {
                                            short_name
                                        },
                                        long_name: if long_name.is_empty() {
                                            "Mesh Node".into()
                                        } else {
                                            long_name
                                        },
                                        snr,
                                        rssi: 0,
                                        hops: hops_away,
                                        age_label: "live".into(),
                                        lat,
                                        lon,
                                    }));
                                }
                                FromRadioMsg::LoraConfig(lora) => {
                                    if let Some(code) = lora_region(&lora) {
                                        on_event(MeshEvent::Region(code));
                                    }
                                }
                                _ => {}
                            }
                        }
                        Ok(()) => {}
                        Err(e)
                            if e.kind() == std::io::ErrorKind::WouldBlock
                                || e.kind() == std::io::ErrorKind::TimedOut => {}
                        Err(_) => break,
                    }
                }
                sleep_interruptible(&stop, 1500);
            }
        })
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

    fn send_broadcast_text(&self, _text: &str, _packet_id: u32) -> Result<(), String> {
        Err("MeshCore Companion TX transport is scheduled for v1.1; use LoRa Inspector MeshCore presets for RF RX".into())
    }

    fn set_region(&self, _code: u32) -> Result<u32, String> {
        Err("MeshCore Companion has no region setting".into())
    }

    fn spawn_listener(
        &self,
        stop: Arc<AtomicBool>,
        _on_event: Box<dyn Fn(MeshEvent) + Send + Sync>,
    ) -> JoinHandle<()> {
        thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                sleep_interruptible(&stop, 1000);
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backends_report_distinct_names_and_endpoints() {
        let mt = MeshtasticTcp::default();
        assert_eq!(mt.name(), "Meshtastic TCP");
        assert_eq!(mt.endpoint(), "127.0.0.1:4403");

        let mc = MeshCoreCompanion::new("/dev/ttyACM0");
        assert_eq!(mc.name(), "MeshCore Companion (v1.1)");
        assert_eq!(mc.endpoint(), "/dev/ttyACM0");
        assert!(mc.send_broadcast_text("ping", 1).is_err());
        assert!(mc.set_region(1).is_err());
    }
}
