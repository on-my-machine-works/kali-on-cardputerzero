//! The host over Bluetooth: the device as a Bluetooth LE keyboard, mouse and media
//! keys, by HID over GATT, named "Kali CZ HID" in a scan and "Kali CZ USB
//! Keyboard Touchpad" once connected.
//!
//! BlueZ does the radio and the pairing; this app hands it, over D-Bus, the HID
//! service (the same report map the USB device has, one Report characteristic per
//! report with its Report Reference), Device Information and Battery, an
//! advertisement that says it is a HID device, and an agent that accepts a pairing
//! without a code. flipctl's `bt-hid` claim powers the radio and makes it pairable
//! for as long as this runs, and puts both back afterwards.
//!
//! The D-Bus side runs on a thread of its own, which drives zbus's async API with
//! `zbus::block_on`. Reports reach it over a channel and go out as notifications on
//! their characteristic, once the host has subscribed.

use std::collections::{BTreeSet, HashMap};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{interface, Connection, Proxy};

use crate::passive;

/// Where this app's objects live on the bus.
const ROOT: &str = "/flipctl/hid";
const DEVICE: &str = "org.bluez.Device1";
/// What a scanning host sees this device as: the advertisement holds 18 characters
/// of name beside the flags, the service and the appearance.
const NAME: &str = "Kali CZ HID";
/// What a host reads once it connects, and keeps for the paired device: the
/// adapter's name while this runs, which the `bt-hid` claim puts back on release.
const FULL_NAME: &str = "Kali CZ USB Keyboard Touchpad";
const ADAPTER: &str = "/org/bluez/hci0";
/// How often BlueZ is asked who is connected.
const LOOK: Duration = Duration::from_secs(1);
/// How long closing the app waits for the host to be let go.
const CLOSING: Duration = Duration::from_millis(1500);

/// The radio is lent once, and giving it back takes a moment after the page moved on.
static RADIO: Mutex<()> = Mutex::new(());

/// The report map: the `hid` claim's descriptor, report for report.
const REPORT_MAP: &[u8] = &[
    0x05, 0x01, 0x09, 0x06, 0xa1, 0x01, 0x85, 0x01, 0x05, 0x07, 0x19, 0xe0, 0x29, 0xe7, 0x15, 0x00,
    0x25, 0x01, 0x75, 0x01, 0x95, 0x08, 0x81, 0x02, 0x95, 0x01, 0x75, 0x08, 0x81, 0x01, 0x95, 0x06,
    0x75, 0x08, 0x15, 0x00, 0x25, 0x65, 0x05, 0x07, 0x19, 0x00, 0x29, 0x65, 0x81, 0x00, 0xc0, 0x05,
    0x01, 0x09, 0x02, 0xa1, 0x01, 0x85, 0x02, 0x09, 0x01, 0xa1, 0x00, 0x05, 0x09, 0x19, 0x01, 0x29,
    0x03, 0x15, 0x00, 0x25, 0x01, 0x95, 0x03, 0x75, 0x01, 0x81, 0x02, 0x95, 0x01, 0x75, 0x05, 0x81,
    0x01, 0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x09, 0x38, 0x15, 0x81, 0x25, 0x7f, 0x75, 0x08, 0x95,
    0x03, 0x81, 0x06, 0xc0, 0xc0, 0x05, 0x0c, 0x09, 0x01, 0xa1, 0x01, 0x85, 0x03, 0x15, 0x00, 0x26,
    0xff, 0x03, 0x19, 0x00, 0x2a, 0xff, 0x03, 0x75, 0x10, 0x95, 0x01, 0x81, 0x00, 0xc0,
];

/// A 16-bit Bluetooth SIG UUID in the long form BlueZ takes.
fn uuid(short: u16) -> String {
    format!("0000{short:04x}-0000-1000-8000-00805f9b34fb")
}

fn path(rest: &str) -> OwnedObjectPath {
    OwnedObjectPath::try_from(format!("{ROOT}/{rest}")).expect("a valid object path")
}

/// Who is at the other end. Subscriptions alone do not say: BlueZ keeps the ones of a
/// paired host that went out of reach, and calls no `StopNotify` for them.
#[derive(Default)]
struct Hosts {
    /// The Reports that are subscribed to, by ID.
    reports: BTreeSet<u8>,
    /// Devices that were connected before anything was served: none of them is a host.
    before: BTreeSet<String>,
    /// Devices that read or wrote something here.
    asked: BTreeSet<String>,
    /// Devices connected now, or `None` when BlueZ did not say.
    connected: Option<BTreeSet<String>>,
}

impl Hosts {
    fn connected(&self) -> impl Iterator<Item = &String> {
        let now = self.connected.iter().flatten();
        now.filter(|d| self.asked.contains(*d) || !self.before.contains(*d))
    }

    /// Whether keys reach a host.
    fn ready(&self) -> bool {
        !self.reports.is_empty() && (self.connected.is_none() || self.connected().next().is_some())
    }

    fn asked(&mut self, options: &HashMap<String, OwnedValue>) {
        if let Some(Value::ObjectPath(device)) = options.get("device").map(|v| &**v) {
            let device = device.to_string();
            if let Some(connected) = self.connected.as_mut() {
                connected.insert(device.clone());
            }
            self.asked.insert(device);
        }
    }
}

struct Service {
    uuid: u16,
}

#[interface(name = "org.bluez.GattService1")]
impl Service {
    #[zbus(property, name = "UUID")]
    fn uuid(&self) -> String {
        uuid(self.uuid)
    }

    #[zbus(property)]
    fn primary(&self) -> bool {
        true
    }
}

/// One characteristic. A Report's value is what was last sent; the others never
/// change.
struct Characteristic {
    uuid: u16,
    service: OwnedObjectPath,
    flags: Vec<&'static str>,
    value: Vec<u8>,
    notifying: bool,
    /// The Report's ID, for a characteristic that is one.
    report: Option<u8>,
    hosts: Arc<Mutex<Hosts>>,
}

#[interface(name = "org.bluez.GattCharacteristic1")]
impl Characteristic {
    #[zbus(property, name = "UUID")]
    fn uuid(&self) -> String {
        uuid(self.uuid)
    }

    #[zbus(property)]
    fn service(&self) -> OwnedObjectPath {
        self.service.clone()
    }

    #[zbus(property)]
    fn flags(&self) -> Vec<String> {
        self.flags.iter().map(|f| f.to_string()).collect()
    }

    #[zbus(property)]
    fn value(&self) -> Vec<u8> {
        self.value.clone()
    }

    #[zbus(property)]
    fn notifying(&self) -> bool {
        self.notifying
    }

    fn read_value(&self, options: HashMap<String, OwnedValue>) -> Vec<u8> {
        self.hosts.lock().unwrap().asked(&options);
        self.value.clone()
    }

    /// Protocol Mode and the Control Point: taken and ignored. Report mode is the
    /// only one there is, and suspend means nothing to a remote control.
    fn write_value(&mut self, _value: Vec<u8>, options: HashMap<String, OwnedValue>) {
        self.hosts.lock().unwrap().asked(&options);
    }

    fn start_notify(&mut self) {
        self.notifying = true;
        if let Some(id) = self.report {
            self.hosts.lock().unwrap().reports.insert(id);
        }
    }

    fn stop_notify(&mut self) {
        self.notifying = false;
        if let Some(id) = self.report {
            self.hosts.lock().unwrap().reports.remove(&id);
        }
    }
}

/// A Report's Report Reference: its report ID and that it is an input report.
struct Descriptor {
    characteristic: OwnedObjectPath,
    value: Vec<u8>,
}

#[interface(name = "org.bluez.GattDescriptor1")]
impl Descriptor {
    #[zbus(property, name = "UUID")]
    fn uuid(&self) -> String {
        uuid(0x2908)
    }

    #[zbus(property)]
    fn characteristic(&self) -> OwnedObjectPath {
        self.characteristic.clone()
    }

    #[zbus(property)]
    fn flags(&self) -> Vec<String> {
        vec!["read".into()]
    }

    fn read_value(&self, _options: HashMap<String, OwnedValue>) -> Vec<u8> {
        self.value.clone()
    }
}

struct Advertisement;

#[interface(name = "org.bluez.LEAdvertisement1")]
impl Advertisement {
    #[zbus(property, name = "Type")]
    fn kind(&self) -> String {
        "peripheral".into()
    }

    #[zbus(property, name = "ServiceUUIDs")]
    fn service_uuids(&self) -> Vec<String> {
        vec![uuid(0x1812)]
    }

    /// Given here rather than included from the adapter, which has [`FULL_NAME`]: the
    /// kernel cuts an included name past 10 characters short.
    #[zbus(property)]
    fn local_name(&self) -> String {
        NAME.into()
    }

    /// A generic HID device: it is a keyboard and a mouse at once.
    #[zbus(property)]
    fn appearance(&self) -> u16 {
        0x03c0
    }

    #[zbus(property)]
    fn discoverable(&self) -> bool {
        true
    }

    fn release(&self) {}
}

/// Pairing without a code: this app has no way to show or take one that the
/// host's prompt would ask for.
struct Agent;

#[interface(name = "org.bluez.Agent1")]
impl Agent {
    fn release(&self) {}

    fn request_pin_code(&self, _device: OwnedObjectPath) -> String {
        "0000".into()
    }

    fn display_pin_code(&self, _device: OwnedObjectPath, _pincode: String) {}

    fn request_passkey(&self, _device: OwnedObjectPath) -> u32 {
        0
    }

    fn display_passkey(&self, _device: OwnedObjectPath, _passkey: u32, _entered: u16) {}

    fn request_confirmation(&self, _device: OwnedObjectPath, _passkey: u32) {}

    fn request_authorization(&self, _device: OwnedObjectPath) {}

    fn authorize_service(&self, _device: OwnedObjectPath, _uuid: String) {}

    fn cancel(&self) {}
}

/// The reports' characteristics, by report ID.
const REPORTS: [(u8, &str); 3] = [(1, "hid/keyboard"), (2, "hid/mouse"), (3, "hid/media")];

/// Put the objects on the bus. Returns the connection that serves them.
async fn serve(hosts: &Arc<Mutex<Hosts>>) -> zbus::Result<Connection> {
    let hid = path("hid");
    let ch = |uuid: u16, service: &OwnedObjectPath, flags: &[&'static str], value: Vec<u8>| {
        Characteristic {
            uuid,
            service: service.clone(),
            flags: flags.to_vec(),
            value,
            notifying: false,
            report: None,
            hosts: Arc::clone(hosts),
        }
    };
    let info = path("info");
    let battery = path("battery");
    let mut b = zbus::connection::Builder::system()?
        .serve_at(ROOT, zbus::fdo::ObjectManager)?
        .serve_at(hid.clone(), Service { uuid: 0x1812 })?
        .serve_at(path("hid/mode"), ch(0x2a4e, &hid, &["read", "write-without-response"], vec![1]))?
        .serve_at(
            path("hid/map"),
            ch(0x2a4b, &hid, &["read", "encrypt-read"], REPORT_MAP.to_vec()),
        )?
        .serve_at(path("hid/info"), ch(0x2a4a, &hid, &["read"], vec![0x11, 0x01, 0x00, 0x02]))?
        .serve_at(path("hid/control"), ch(0x2a4c, &hid, &["write-without-response"], vec![0]))?
        .serve_at(info.clone(), Service { uuid: 0x180a })?
        // PnP ID: a USB vendor ID, the USB gadget's own IDs, version 1.0
        .serve_at(
            path("info/pnp"),
            ch(0x2a50, &info, &["read"], vec![0x02, 0x6b, 0x1d, 0x04, 0x01, 0x00, 0x01]),
        )?
        .serve_at(battery.clone(), Service { uuid: 0x180f })?
        .serve_at(path("battery/level"), ch(0x2a19, &battery, &["read", "notify"], vec![100]))?
        .serve_at(path("adv"), Advertisement)?
        .serve_at(path("agent"), Agent)?;
    for (id, at) in REPORTS {
        let report = Characteristic {
            report: Some(id),
            ..ch(0x2a4d, &hid, &["read", "encrypt-read", "notify"], vec![0; size(id)])
        };
        b = b.serve_at(path(at), report)?.serve_at(
            path(&format!("{at}/ref")),
            Descriptor { characteristic: path(at), value: vec![id, 1] },
        )?;
    }
    b.build().await
}

/// A report's length without its ID: keyboard 8, mouse 4, media 2.
fn size(id: u8) -> usize {
    match id {
        1 => 8,
        2 => 4,
        _ => 2,
    }
}

/// Register the agent, the GATT application and the advertisement with BlueZ.
async fn register(conn: &Connection) -> zbus::Result<()> {
    let none: HashMap<&str, Value> = HashMap::new();
    let adapter = Proxy::new(conn, "org.bluez", ADAPTER, "org.freedesktop.DBus.Properties").await?;
    adapter.call_method("Set", &("org.bluez.Adapter1", "Alias", Value::from(FULL_NAME))).await?;
    let agent = ObjectPath::from(path("agent"));
    let agents = Proxy::new(conn, "org.bluez", "/org/bluez", "org.bluez.AgentManager1").await?;
    agents.call_method("RegisterAgent", &(&agent, "NoInputNoOutput")).await?;
    agents.call_method("RequestDefaultAgent", &(&agent,)).await?;
    let gatt = Proxy::new(conn, "org.bluez", ADAPTER, "org.bluez.GattManager1").await?;
    gatt.call_method("RegisterApplication", &(ObjectPath::try_from(ROOT)?, &none)).await?;
    let adverts = Proxy::new(conn, "org.bluez", ADAPTER, "org.bluez.LEAdvertisingManager1").await?;
    adverts.call_method("RegisterAdvertisement", &(ObjectPath::from(path("adv")), &none)).await?;
    Ok(())
}

/// Take it all back: the advertisement, the host's connection, the application and the
/// agent. In that order, or the host connects again at once.
async fn unregister(conn: &Connection, hosts: &Mutex<Hosts>) {
    let call = async |at: &str, iface: &str, method: &str, arg: OwnedObjectPath| {
        if let Ok(p) = Proxy::new(conn, "org.bluez", at, iface).await {
            let _ = p.call_method(method, &(ObjectPath::from(arg),)).await;
        }
    };
    let root = OwnedObjectPath::try_from(ROOT).expect("a valid object path");
    let adverts = "org.bluez.LEAdvertisingManager1";
    call(ADAPTER, adverts, "UnregisterAdvertisement", path("adv")).await;
    look(conn, hosts).await;
    let there: Vec<String> = hosts.lock().unwrap().connected().cloned().collect();
    for device in there {
        if let Ok(p) = Proxy::new(conn, "org.bluez", device, DEVICE).await {
            let _ = p.call_method("Disconnect", &()).await;
        }
    }
    call(ADAPTER, "org.bluez.GattManager1", "UnregisterApplication", root).await;
    call("/org/bluez", "org.bluez.AgentManager1", "UnregisterAgent", path("agent")).await;
}

/// Note which devices are connected. What they are to this device is in their icon: a
/// headset or a keyboard that connects meanwhile is no host.
async fn look(conn: &Connection, hosts: &Mutex<Hosts>) {
    let found = async {
        let bluez = zbus::fdo::ObjectManagerProxy::new(conn, "org.bluez", "/").await?;
        zbus::Result::Ok(bluez.get_managed_objects().await?)
    };
    let connected = found.await.ok().map(|objects| {
        let devices = objects.into_iter().filter_map(|(path, interfaces)| {
            let device = interfaces.into_iter().find(|(name, _)| name.as_str() == DEVICE)?.1;
            let icon = device.get("Icon").and_then(|v| <&str>::try_from(v).ok()).unwrap_or("");
            let on = device.get("Connected").and_then(|v| bool::try_from(v).ok());
            let host = !icon.starts_with("audio") && !icon.starts_with("input");
            (on == Some(true) && host).then(|| path.to_string())
        });
        devices.collect()
    });
    hosts.lock().unwrap().connected = connected;
}

/// A report on a characteristic, sent as a notification if the host subscribed.
async fn notify(conn: &Connection, at: &str, value: &[u8]) -> zbus::Result<()> {
    let iface = conn.object_server().interface::<_, Characteristic>(path(at)).await?;
    let notifying = {
        let mut ch = iface.get_mut().await;
        ch.value = value.to_vec();
        ch.notifying
    };
    if notifying {
        iface.get().await.value_changed(iface.signal_emitter()).await?;
    }
    Ok(())
}

pub struct Bluetooth {
    reports: Sender<Vec<u8>>,
    state: Arc<Mutex<String>>,
    hosts: Arc<Mutex<Hosts>>,
    /// Closes when the radio has been given back.
    ended: Receiver<()>,
}

impl Bluetooth {
    /// Take the radio, put the objects on the bus, and send reports until dropped.
    pub fn start() -> Bluetooth {
        let (reports, rx) = channel::<Vec<u8>>();
        let state = Arc::new(Mutex::new("starting".to_string()));
        let hosts = Arc::<Mutex<Hosts>>::default();
        let (ending, ended) = channel();
        let (s, h) = (Arc::clone(&state), Arc::clone(&hosts));
        std::thread::spawn(move || {
            let _ending = ending;
            run(rx, s, h);
        });
        Bluetooth { reports, state, hosts, ended }
    }

    /// Let the host go before the app ends, which would leave it connected to nothing.
    pub fn close(self) {
        drop(self.reports);
        let _ = self.ended.recv_timeout(CLOSING);
    }

    /// Served, with no host yet, and what is sent to one.
    #[cfg(test)]
    pub fn for_test() -> (Bluetooth, Receiver<Vec<u8>>) {
        let (reports, sent) = channel();
        let state = Arc::new(Mutex::new("ready".to_string()));
        (Bluetooth { reports, state, hosts: Arc::default(), ended: channel().1 }, sent)
    }

    /// One report, its ID first as the USB device sends it.
    pub fn send(&mut self, report: &[u8]) {
        let _ = self.reports.send(report.to_vec());
    }

    pub fn state(&self) -> String {
        let state = self.state.lock().unwrap().clone();
        if state == "ready" && !self.hosts.lock().unwrap().ready() {
            return "waiting".into();
        }
        state
    }
}

fn run(rx: Receiver<Vec<u8>>, state: Arc<Mutex<String>>, hosts: Arc<Mutex<Hosts>>) {
    let set = |s: &str| {
        *state.lock().unwrap() = s.to_string();
        flipctl_app::redraw();
    };
    // The host's screen has room for a word: the reason goes to the log
    let fail = |why: String| {
        eprintln!("usb-keyboard-touchpad: Bluetooth: {why}");
        set("failed");
    };
    // Passive allows no advertisement. The claim is what powers the radio, so it
    // is asked before that, before advertising, and for as long as this runs.
    let _radio = RADIO.lock().unwrap_or_else(PoisonError::into_inner);
    if passive::active() {
        return set(passive::LOCKED);
    }
    if matches!(rx.try_recv(), Err(TryRecvError::Disconnected)) {
        return;
    }
    // Held for as long as the thread runs: closing it gives the radio back
    let _claim = match flipctl_app::claim("bt-hid") {
        Ok(c) => c,
        Err(e) => return fail(e),
    };
    let conn = match zbus::block_on(serve(&hosts)) {
        Ok(c) => c,
        Err(e) => return fail(format!("D-Bus: {e}")),
    };
    if passive::active() {
        return set(passive::LOCKED);
    }
    zbus::block_on(look(&conn, &hosts));
    {
        let mut hosts = hosts.lock().unwrap();
        hosts.before = hosts.connected.clone().unwrap_or_default();
    }
    if let Err(e) = zbus::block_on(register(&conn)) {
        zbus::block_on(unregister(&conn, &hosts));
        return fail(format!("BlueZ: {e}"));
    }
    set("ready");
    let mut looked = Instant::now();
    while !passive::active() {
        if looked.elapsed() >= LOOK {
            zbus::block_on(look(&conn, &hosts));
            looked = Instant::now();
        }
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(report) => {
                let Some((&id, body)) = report.split_first() else { continue };
                if let Some((_, at)) = REPORTS.iter().find(|(r, _)| *r == id) {
                    let _ = zbus::block_on(notify(&conn, at, body));
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    zbus::block_on(unregister(&conn, &hosts));
    set(if passive::active() { passive::LOCKED } else { "idle" });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_report_map_is_the_usb_descriptor() {
        assert_eq!(REPORT_MAP.len(), 126);
        // Report IDs 1, 2 and 3, in that order
        let ids: Vec<u8> = REPORT_MAP.windows(2).filter(|w| w[0] == 0x85).map(|w| w[1]).collect();
        assert_eq!(ids, [1, 2, 3]);
        assert_eq!(uuid(0x1812), "00001812-0000-1000-8000-00805f9b34fb");
    }

    fn report(id: u8, hosts: &Arc<Mutex<Hosts>>) -> Characteristic {
        Characteristic {
            uuid: 0x2a4d,
            service: path("hid"),
            flags: vec![],
            value: vec![],
            notifying: false,
            report: Some(id),
            hosts: Arc::clone(hosts),
        }
    }

    fn served() -> (Bluetooth, Characteristic, Characteristic) {
        let bt = Bluetooth::for_test().0;
        let (keyboard, mouse) = (report(1, &bt.hosts), report(2, &bt.hosts));
        (bt, keyboard, mouse)
    }

    #[test]
    fn the_last_subscription_that_ends_leaves_no_host() {
        let (bt, mut keyboard, mut mouse) = served();
        assert_eq!(bt.state(), "waiting");
        keyboard.start_notify();
        mouse.start_notify();
        assert_eq!(bt.state(), "ready");
        keyboard.stop_notify();
        assert_eq!(bt.state(), "ready", "the mouse is still subscribed to");
        mouse.stop_notify();
        assert_eq!(bt.state(), "waiting");
        // A battery level that is watched is no way to type.
        let mut battery = Characteristic { report: None, ..report(0, &bt.hosts) };
        battery.start_notify();
        assert_eq!(bt.state(), "waiting");
    }

    #[test]
    fn a_paired_host_that_goes_away_keeps_its_subscription_and_is_not_there() {
        const PHONE: &str = "/org/bluez/hci0/dev_PHONE";
        const SPEAKER: &str = "/org/bluez/hci0/dev_SPEAKER";
        let set = |paths: &[&str]| paths.iter().map(|p| p.to_string()).collect::<BTreeSet<_>>();
        let (bt, mut keyboard, _) = served();
        bt.hosts.lock().unwrap().before = set(&[SPEAKER]);
        bt.hosts.lock().unwrap().connected = Some(set(&[SPEAKER]));
        keyboard.start_notify();
        assert_eq!(bt.state(), "waiting", "what was connected before is no host");
        let device = Value::from(ObjectPath::try_from(PHONE).unwrap()).try_into().unwrap();
        let _ = keyboard.read_value(HashMap::from([("device".to_string(), device)]));
        assert_eq!(bt.state(), "ready", "at once, not when BlueZ is next asked");
        assert_eq!(bt.hosts.lock().unwrap().connected().collect::<Vec<_>>(), [PHONE]);
        bt.hosts.lock().unwrap().connected = Some(set(&[SPEAKER]));
        assert_eq!(bt.state(), "waiting");
        bt.hosts.lock().unwrap().connected = Some(set(&[PHONE, SPEAKER]));
        assert_eq!(bt.state(), "ready", "back, with no new subscription");
    }
}
