//! The way of an alert to the mesh, and of the texts of the mesh to `cz-mesh`.
//!
//! `meshtasticd` ends the connection of a client when another one connects. So alerts go through
//! `cz-mesh` while that has the connection, and only without it does this program connect.

use std::io::{self, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use cz_cap::mesh::link::{
    keep_for_app, port_has_client, send_through_app_unless, shared_dir, HeardText, LinkStatus,
};
use cz_cap::mesh::proto::{
    encode_text, encode_want_config, FromRadioMsg, BROADCAST_ADDR, NONCE_ONLY_CONFIG,
};
use cz_cap::mesh::Frames;
use cz_cap::passive_enabled;

pub const DEFAULT_HOST: &str = "127.0.0.1:4403";
/// `cz-mesh` tries again 1.5 s after it lost the service.
const PATIENCE: Duration = Duration::from_secs(3);
/// When the connection ends, another program can have taken it.
const RETRY: Duration = Duration::from_secs(3);

pub struct Link {
    host: String,
    /// Where `cz-mesh` is found. `None` for the service of another device.
    shared: Option<PathBuf>,
    frames: Option<Frames>,
    retry_at: Instant,
    my_num: u32,
}

/// Names the daemon, and the host only when it is not this device.
fn unreachable(host: &str, why: &io::Error) -> String {
    let at = if host == DEFAULT_HOST { ":4403" } else { host };
    format!("meshtasticd ({at}) unreachable: {why}")
}

impl Link {
    pub fn to(host: &str) -> Self {
        let local = host == DEFAULT_HOST;
        Self::sharing(host, local.then(shared_dir).and_then(Result::ok))
    }

    fn sharing(host: &str, shared: Option<PathBuf>) -> Self {
        Self {
            host: host.into(),
            shared,
            frames: None,
            retry_at: Instant::now(),
            my_num: 0,
        }
    }

    fn connect(&self) -> Result<TcpStream, String> {
        let host = self.host.as_str();
        let addr = host
            .to_socket_addrs()
            .map_err(|e| format!("resolve {host}: {e}"))?
            .next()
            .ok_or_else(|| format!("no address for {host}"))?;
        let stream = TcpStream::connect_timeout(&addr, Duration::from_millis(800))
            .map_err(|e| unreachable(host, &e))?;
        let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));
        Ok(stream)
    }

    /// Sends `text` and says which way it went.
    pub fn send(&mut self, id: u32, text: &str) -> Result<&'static str, String> {
        self.send_unless(id, text, passive_enabled)
    }

    fn send_unless(
        &mut self,
        id: u32,
        text: &str,
        mut blocked: impl FnMut() -> bool,
    ) -> Result<&'static str, String> {
        if blocked() {
            return Err("blocked: Passive is on".into());
        }
        if let Some(dir) = &self.shared {
            if let Some(answer) = send_through_app_unless(dir, id, text, PATIENCE, &mut blocked) {
                return answer.map(|()| "cz-mesh");
            }
        }
        if blocked() {
            return Err("blocked: Passive is on".into());
        }
        let frame = encode_text(text, BROADCAST_ADDR, 0, id);
        if let Some(frames) = &mut self.frames {
            if blocked() {
                return Err("blocked: Passive is on".into());
            }
            let sent = frames.stream.write_all(&frame);
            if sent.is_err() {
                self.lose();
            }
            return sent.map(|()| "tcp").map_err(|e| unreachable(&self.host, &e));
        }
        let mut stream = self.connect()?;
        if blocked() {
            return Err("blocked: Passive is on".into());
        }
        stream
            .write_all(&frame)
            .map(|()| "tcp")
            .map_err(|e| unreachable(&self.host, &e))
    }

    fn lose(&mut self) {
        self.frames = None;
        self.retry_at = Instant::now() + RETRY;
        if let Some(dir) = &self.shared {
            let _ = LinkStatus::update(dir, LinkStatus::release);
        }
    }

    /// Keeps one connection for `step`, unless another program has it. The texts that come in
    /// are counted, and kept for the chat of `cz-mesh`.
    pub fn listen(&mut self, step: Duration) {
        let until = Instant::now() + step;
        if let Some(dir) = self.shared.clone() {
            if LinkStatus::read(&dir).held_by_another() {
                self.frames = None;
            } else {
                self.receive(&dir, until);
            }
        }
        thread::sleep(until.saturating_duration_since(Instant::now()));
    }

    fn receive(&mut self, dir: &std::path::Path, until: Instant) {
        if self.frames.is_none() {
            if Instant::now() < self.retry_at {
                return;
            }
            // A phone or another tool. The service would end its connection for this one.
            let port = self.host.rsplit(':').next().and_then(|p| p.parse().ok());
            if port.is_some_and(port_has_client) {
                return;
            }
            let ready = self.connect().and_then(|mut stream| {
                stream
                    .write_all(&encode_want_config(NONCE_ONLY_CONFIG))
                    .map_err(|e| unreachable(&self.host, &e))?;
                Ok(Frames::new(stream))
            });
            let Ok(frames) = ready else {
                self.retry_at = Instant::now() + RETRY;
                return;
            };
            self.frames = Some(frames);
            let _ = LinkStatus::update(dir, LinkStatus::claim);
        }
        while let Some(frames) = &mut self.frames {
            match frames.next(until) {
                Ok(None) => return,
                Ok(Some(FromRadioMsg::MyNodeNum(num))) => self.my_num = num,
                Ok(Some(msg)) => {
                    if let Some(text) = HeardText::of(msg).filter(|t| t.from != self.my_num) {
                        let kept = keep_for_app(dir, &text)
                            .and_then(|()| LinkStatus::update(dir, |s| s.count(text.id)));
                        if let Err(e) = kept {
                            eprintln!("cz-mesh-pipe: {e}");
                        }
                    }
                }
                Err(_) => self.lose(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cz_cap::mesh::link::{take_kept, Outbox};
    use cz_cap::mesh::proto::sample::{from_radio_my_node, from_radio_text, text_in_packet};
    use std::io::Read;
    use std::net::TcpListener;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;

    const LONG: Duration = Duration::from_secs(5);
    const STEP: Duration = Duration::from_millis(150);

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cz-mesh-pipe-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn read_frame(conn: &mut TcpStream) -> Vec<u8> {
        conn.set_read_timeout(Some(LONG)).unwrap();
        let mut frame = vec![0u8; 4];
        conn.read_exact(&mut frame).unwrap();
        frame.resize(4 + usize::from(u16::from_be_bytes([frame[2], frame[3]])), 0);
        conn.read_exact(&mut frame[4..]).unwrap();
        frame
    }

    fn link_to(service: &TcpListener, dir: &Path) -> Link {
        let host = service.local_addr().unwrap().to_string();
        Link::sharing(&host, Some(dir.into()))
    }

    #[test]
    fn an_alert_connects_only_when_the_app_does_not_answer() {
        let dir = temp("send");
        let service = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut link = link_to(&service, &dir);
        assert_eq!(link.send(1, "direct"), Ok("tcp"));
        let (mut conn, _) = service.accept().unwrap();
        assert_eq!(text_in_packet(&read_frame(&mut conn)), Some((1, "direct".into())));

        let outbox = Outbox::open(&dir).unwrap();
        let (stop, stopped) = mpsc::channel::<()>();
        let app = thread::spawn(move || {
            let mut got = Vec::new();
            while stopped.try_recv().is_err() {
                outbox.serve(&mut |id, text| {
                    got.push((id, text.to_string()));
                    if id == 3 { Err("Locked by Passive".into()) } else { Ok(()) }
                });
                thread::sleep(Duration::from_millis(5));
            }
            got
        });
        assert_eq!(link.send(2, "through"), Ok("cz-mesh"));
        assert_eq!(link.send(3, "refused"), Err("cz-mesh: Locked by Passive".into()));
        stop.send(()).unwrap();
        assert_eq!(app.join().unwrap(), [(2, "through".into()), (3, "refused".into())]);
        service.set_nonblocking(true).unwrap();
        assert!(service.accept().is_err(), "a refused alert does not take another way");

        assert_eq!(link.send(4, "direct again"), Ok("tcp"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_daemon_keeps_one_connection_and_counts_what_it_hears() {
        let dir = temp("listen");
        let service = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut link = link_to(&service, &dir);
        link.listen(STEP);
        let (mut conn, _) = service.accept().unwrap();
        assert_eq!(read_frame(&mut conn), encode_want_config(NONCE_ONLY_CONFIG));
        assert_eq!(LinkStatus::read(&dir).holder_pid, std::process::id());

        conn.write_all(&from_radio_my_node(9)).unwrap();
        for (from, id) in [(5, 71), (5, 71), (9, 72), (6, 73)] {
            conn.write_all(&from_radio_text(from, id, 1_798_000_000, &format!("t{id}"))).unwrap();
        }
        link.listen(STEP);
        let status = LinkStatus::read(&dir);
        assert_eq!((status.unread, status.last_id), (2, 73), "not twice, and not the own one");
        let kept = take_kept(&dir).unwrap();
        assert!(kept.contains("t71") && kept.contains("t73") && !kept.contains("t72"), "{kept}");

        assert_eq!(link.send(8, "alert"), Ok("tcp"));
        assert_eq!(text_in_packet(&read_frame(&mut conn)), Some((8, "alert".into())));
        service.set_nonblocking(true).unwrap();
        assert!(service.accept().is_err(), "one connection for all");

        // cz-mesh connects, so the service ends this one.
        drop(conn);
        link.listen(STEP);
        let status = LinkStatus::read(&dir);
        assert_eq!((status.unread, status.holder_pid), (2, 0));
        link.listen(STEP);
        assert!(service.accept().is_err(), "it does not take the connection back at once");
        link.retry_at = Instant::now();
        link.listen(STEP);
        assert!(service.accept().is_ok());

        // A shell with the name of the app has the connection.
        std::os::unix::fs::symlink("/bin/sh", dir.join("cz-deck")).unwrap();
        let mut app = Command::new(dir.join("cz-deck"))
            .args(["-c", "read x"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        LinkStatus::update(&dir, |s| s.holder_pid = app.id()).unwrap();
        link.listen(STEP);
        assert!(link.frames.is_none(), "it steps back");
        link.retry_at = Instant::now();
        link.listen(STEP);
        assert!(service.accept().is_err(), "and stays away, also without a socket");
        app.kill().unwrap();
        app.wait().unwrap();
        link.listen(STEP);
        assert!(service.accept().is_ok(), "until the app has ended");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn it_does_not_take_the_connection_of_another_program() {
        let dir = temp("polite");
        let service = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut link = link_to(&service, &dir);

        let phone = TcpStream::connect(service.local_addr().unwrap()).unwrap();
        let (served, _) = service.accept().unwrap();
        service.set_nonblocking(true).unwrap();
        link.listen(STEP);
        assert!(service.accept().is_err(), "a phone");
        drop((phone, served));

        std::os::unix::fs::symlink("/bin/sh", dir.join("cz-mesh-pipe")).unwrap();
        let mut pipe = Command::new(dir.join("cz-mesh-pipe"))
            .args(["-c", "read x"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        LinkStatus::update(&dir, |s| s.holder_pid = pipe.id()).unwrap();
        link.listen(STEP);
        assert!(service.accept().is_err(), "another cz-mesh-pipe");
        pipe.kill().unwrap();
        pipe.wait().unwrap();

        link.listen(STEP);
        assert!(service.accept().is_ok(), "both are gone");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_daemon_that_is_down_is_named_and_nothing_else_is_tried() {
        let refused = io::Error::from_raw_os_error(libc::ECONNREFUSED);
        assert_eq!(
            unreachable(DEFAULT_HOST, &refused),
            format!("meshtasticd (:4403) unreachable: {refused}")
        );

        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let host = free.local_addr().unwrap().to_string();
        drop(free);
        let mut link = Link::to(&host);
        assert!(link.shared.is_none(), "cz-mesh talks to this device only");
        assert_eq!(
            link.send(1, "CZ ALERT"),
            Err(format!("meshtasticd ({host}) unreachable: {refused}")),
            "one reason only"
        );
    }

    #[test]
    fn passive_flip_during_arbitration_or_connect_writes_no_outbound_bytes() {
        let dir = temp("passive-race");
        let service = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut link = link_to(&service, &dir);

        let mut checks = 0u32;
        let res = link.send_unless(7, "SECRET ALERT", || {
            checks += 1;
            checks >= 4
        });
        assert_eq!(res, Err("blocked: Passive is on".into()));

        let (mut accepted, _) = service.accept().unwrap();
        accepted
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let mut buf = Vec::new();
        let _ = accepted.read_to_end(&mut buf);
        assert!(buf.is_empty(), "outbound bytes leaked after Passive flip: {buf:?}");

        std::os::unix::fs::symlink("/bin/sh", dir.join("cz-deck")).unwrap();
        let mut app = Command::new(dir.join("cz-deck"))
            .args(["-c", "read x"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        LinkStatus::update(&dir, |s| s.holder_pid = app.id()).unwrap();
        let mut wait_checks = 0u32;
        let res2 = link.send_unless(8, "SECRET ALERT 2", || {
            wait_checks += 1;
            wait_checks >= 3
        });
        assert_eq!(res2, Err("blocked: Passive is on".into()));
        app.kill().unwrap();
        app.wait().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
