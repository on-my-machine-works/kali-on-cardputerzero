//! Looks for DHCP servers on a port. A DISCOVER takes no lease, and a packet socket leaves
//! NetworkManager's own DHCP client alone.

use std::ffi::CString;
use std::io::{Error, Result};
use std::mem;
use std::net::Ipv4Addr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::time::{Duration, Instant};

use cz_os::{files, random};

/// dnsmasq pings an address for 3 s before it offers it to a client that it does not know.
const WAIT: Duration = Duration::from_secs(6);
const WAIT_FOR_MORE: Duration = Duration::from_secs(1);
const ETHERNET: usize = 14;
const BOOTP: usize = 236;
const COOKIE: [u8; 4] = [0x63, 0x82, 0x53, 0x63];
const DISCOVER: u8 = 1;
const OFFER: u8 = 2;

/// The servers that answer, without `own`. None when the port cannot be asked.
pub fn servers(sys_net: &Path, port: &str, own: Option<Ipv4Addr>) -> Vec<Ipv4Addr> {
    let mut found = Vec::new();
    let _ = ask(sys_net, port, |server| {
        let is_new = Some(server) != own && !found.contains(&server);
        if is_new {
            found.push(server);
        }
        is_new
    });
    found
}

fn ask(sys_net: &Path, port: &str, mut answer: impl FnMut(Ipv4Addr) -> bool) -> Result<()> {
    let mac = files::text(sys_net.join(port).join("address"));
    let mac = parse_mac(mac.trim()).ok_or(Error::from_raw_os_error(libc::ENODEV))?;
    let id = random()?;
    let socket = Socket::open(port)?;
    socket.send(&discover(mac, id))?;
    let mut until = Instant::now() + WAIT;
    let mut buf = [0; 2048];
    while let Some(n) = socket.receive(&mut buf, until)? {
        if offer(&buf[..n], id).is_some_and(&mut answer) {
            until = until.min(Instant::now() + WAIT_FOR_MORE);
        }
    }
    Ok(())
}

fn parse_mac(text: &str) -> Option<[u8; 6]> {
    let mut parts = text
        .split(':')
        .map(|part| u8::from_str_radix(part, 16).ok());
    let mut mac = [0; 6];
    for byte in &mut mac {
        *byte = parts.next()??;
    }
    parts.next().is_none().then_some(mac)
}

/// A whole Ethernet frame, to everyone on the network.
fn discover(mac: [u8; 6], id: [u8; 4]) -> Vec<u8> {
    let options = [53, 1, DISCOVER, 55, 3, 1, 3, 6, 255];
    let mut bootp = vec![1, 1, 6, 0];
    bootp.extend(id);
    bootp.extend([0, 0, 0x80, 0]); // Answer with a broadcast.
    bootp.resize(28, 0);
    bootp.extend(mac);
    bootp.resize(BOOTP, 0);
    bootp.extend(COOKIE);
    bootp.extend(options);

    let udp_len = 8 + bootp.len() as u16;
    let mut ip = [0; 20];
    ip[0] = 0x45;
    ip[2..4].copy_from_slice(&(20 + udp_len).to_be_bytes());
    ip[8] = 64;
    ip[9] = libc::IPPROTO_UDP as u8;
    ip[16..].fill(0xff);
    let sum = checksum(&ip);
    ip[10..12].copy_from_slice(&sum.to_be_bytes());

    let mut frame = vec![0xff; 6];
    frame.extend(mac);
    frame.extend([8, 0]);
    frame.extend(ip);
    for word in [68, 67, udp_len, 0] {
        frame.extend(word.to_be_bytes());
    }
    frame.extend(bootp);
    frame
}

fn checksum(header: &[u8]) -> u16 {
    let words = header
        .chunks(2)
        .map(|pair| u32::from(u16::from_be_bytes([pair[0], pair[1]])));
    let sum: u32 = words.sum();
    let sum = (sum >> 16) + (sum & 0xffff);
    !((sum + (sum >> 16)) as u16)
}

/// The server in an answer to our DISCOVER. Anybody on the network can send a frame that is cut
/// off or wrong.
fn offer(frame: &[u8], id: [u8; 4]) -> Option<Ipv4Addr> {
    let ip = frame.get(ETHERNET..)?;
    let address = |bytes: &[u8]| Some(Ipv4Addr::from(<[u8; 4]>::try_from(bytes).ok()?));
    if *ip.get(9)? != libc::IPPROTO_UDP as u8 {
        return None;
    }
    let udp = ip.get(usize::from(ip[0] & 0xf) * 4..)?;
    let bootp = udp.get(8..)?;
    let is_answer = udp[2..4] == 68u16.to_be_bytes() && *bootp.first()? == 2;
    if !is_answer || bootp.get(4..8)? != id || bootp.get(BOOTP..BOOTP + 4)? != COOKIE {
        return None;
    }
    let mut server = address(&ip[12..16]);
    let mut kind = None;
    let mut options = &bootp[BOOTP + 4..];
    while let [code, rest @ ..] = options {
        match code {
            0 => options = rest,
            255 => break,
            _ => {
                let Some((len, rest)) = rest.split_first() else {
                    break;
                };
                let Some((value, rest)) = rest.split_at_checked(usize::from(*len)) else {
                    break;
                };
                match code {
                    53 => kind = value.first(),
                    54 => server = address(value).or(server),
                    _ => {}
                }
                options = rest;
            }
        }
    }
    server.filter(|_| kind == Some(&OFFER))
}

struct Socket(OwnedFd);

impl Socket {
    fn open(port: &str) -> Result<Socket> {
        let protocol = (libc::ETH_P_IP as u16).to_be();
        let port = CString::new(port)?;
        // SAFETY: the descriptor is new, the name ends with a NUL, and the address is plain data
        // that is valid for its length.
        unsafe {
            let kind = libc::SOCK_RAW | libc::SOCK_CLOEXEC;
            let fd = check(libc::socket(libc::AF_PACKET, kind, protocol.into()) as isize)?;
            let fd = OwnedFd::from_raw_fd(fd as i32);
            let mut address: libc::sockaddr_ll = mem::zeroed();
            address.sll_family = libc::AF_PACKET as u16;
            address.sll_protocol = protocol;
            address.sll_ifindex = libc::if_nametoindex(port.as_ptr()) as i32;
            if address.sll_ifindex == 0 {
                return Err(Error::last_os_error());
            }
            let len = mem::size_of_val(&address) as u32;
            check(libc::bind(fd.as_raw_fd(), (&raw const address).cast(), len) as isize)?;
            Ok(Socket(fd))
        }
    }

    fn send(&self, frame: &[u8]) -> Result<()> {
        // SAFETY: the buffer is valid for its length.
        let n = unsafe { libc::send(self.0.as_raw_fd(), frame.as_ptr().cast(), frame.len(), 0) };
        check(n).map(drop)
    }

    /// The length of the next frame, or `None` after `until`. The socket also sees what this
    /// device sends, and gives it a length of 0.
    fn receive(&self, buf: &mut [u8], until: Instant) -> Result<Option<usize>> {
        let left = until.saturating_duration_since(Instant::now()).as_millis();
        let mut wait = libc::pollfd {
            fd: self.0.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid entry, a buffer that is valid for its length, and an address that is
        // plain data.
        unsafe {
            if left == 0 || check(libc::poll(&mut wait, 1, left as i32) as isize)? == 0 {
                return Ok(None);
            }
            let mut from: libc::sockaddr_ll = mem::zeroed();
            let mut len = mem::size_of_val(&from) as u32;
            let (to, size) = (buf.as_mut_ptr().cast(), buf.len());
            let from_ptr = (&raw mut from).cast();
            let n = check(libc::recvfrom(wait.fd, to, size, 0, from_ptr, &mut len))?;
            let is_own = from.sll_pkttype == libc::PACKET_OUTGOING;
            Ok(Some(if is_own { 0 } else { n as usize }))
        }
    }
}

fn check(result: isize) -> Result<isize> {
    if result < 0 {
        return Err(Error::last_os_error());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC: [u8; 6] = [2, 0, 0, 0, 0, 9];
    const ID: [u8; 4] = [1, 2, 3, 4];

    /// An answer from 192.0.2.1 with these options.
    fn answer(options: &[u8]) -> Vec<u8> {
        let mut frame = discover(MAC, ID);
        frame[ETHERNET + 12..ETHERNET + 16].copy_from_slice(&[192, 0, 2, 1]);
        let udp = ETHERNET + 20;
        frame[udp + 2..udp + 4].copy_from_slice(&68u16.to_be_bytes());
        frame[udp + 8] = 2;
        frame.truncate(udp + 8 + BOOTP + 4);
        frame.extend(options);
        frame
    }

    #[test]
    fn a_discover_is_a_whole_broadcast_frame() {
        let frame = discover(MAC, ID);
        assert_eq!(frame.len(), ETHERNET + 20 + 8 + BOOTP + 4 + 9);
        assert_eq!(
            frame[..14],
            [[0xff; 6], MAC]
                .concat()
                .into_iter()
                .chain([8, 0])
                .collect::<Vec<_>>()
        );
        let ip = &frame[ETHERNET..];
        assert_eq!(usize::from(u16::from_be_bytes([ip[2], ip[3]])), ip.len());
        assert_eq!(checksum(&ip[..20]), 0, "the sum with its own checksum");
        assert_eq!(ip[16..28], [255, 255, 255, 255, 0, 68, 0, 67, 1, 1, 0, 0]);
        let bootp = &ip[28..];
        assert_eq!(bootp[..12], [1, 1, 6, 0, 1, 2, 3, 4, 0, 0, 0x80, 0]);
        assert_eq!(bootp[28..34], MAC);
        assert_eq!(
            bootp[BOOTP..],
            [0x63, 0x82, 0x53, 0x63, 53, 1, 1, 55, 3, 1, 3, 6, 255]
        );
    }

    #[test]
    fn only_an_offer_for_us_names_a_server() {
        let ip = |a, b, c, d| Some(Ipv4Addr::new(a, b, c, d));
        for (options, want) in [
            (&[53, 1, OFFER, 255][..], ip(192, 0, 2, 1)),
            (
                &[0, 0, 53, 1, OFFER, 54, 4, 10, 0, 0, 1, 255],
                ip(10, 0, 0, 1),
            ),
            (&[54, 4, 10, 0, 0, 1, 1, 0, 53, 1, OFFER], ip(10, 0, 0, 1)),
            (&[54, 3, 10, 0, 0, 53, 1, OFFER, 255], ip(192, 0, 2, 1)),
            (&[53, 1, 5, 54, 4, 10, 0, 0, 1, 255], None),
            (&[255, 53, 1, OFFER], None),
            (&[53, 0, 255], None),
            (&[53, 9, OFFER], None),
            (&[53], None),
            (&[], None),
        ] {
            assert_eq!(offer(&answer(options), ID), want, "{options:?}");
        }
        let good = answer(&[53, 1, OFFER, 255]);
        assert_eq!(offer(&good, [9; 4]), None, "for somebody else");
        for (at, value) in [(9, 6), (20 + 3, 67), (28, 1), (28 + BOOTP, 0)] {
            let mut bad = good.clone();
            bad[ETHERNET + at] = value;
            assert_eq!(offer(&bad, ID), None, "byte {at}");
        }
        for len in 0..good.len() - 1 {
            assert_eq!(offer(&good[..len], ID), None, "cut off at {len}");
        }
        for len in 0..16 {
            let mut bad = good.clone();
            bad[ETHERNET] = 0x40 | len;
            assert_eq!(
                offer(&bad, ID).is_some(),
                len == 5,
                "a header of {len} words"
            );
        }
    }

    #[test]
    fn an_address_of_a_port() {
        assert_eq!(parse_mac("02:00:00:00:00:09"), Some(MAC));
        for bad in [
            "",
            "02:00:00:00:00",
            "02:00:00:00:00:09:01",
            "02:00:00:00:00:zz",
        ] {
            assert_eq!(parse_mac(bad), None, "{bad}");
        }
    }
}
