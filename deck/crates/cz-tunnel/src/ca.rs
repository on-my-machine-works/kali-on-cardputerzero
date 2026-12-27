//! A small web server, where a device under test gets the CA certificate of the workstation.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

use super::device::Device;
use super::error::{failed, refused, Result};
use super::nft::{CA_PORT, TAP_ADDRESS};

const WORKERS: usize = 4;
const LIMIT: Duration = Duration::from_secs(5);
const LONGEST_REQUEST: usize = 8192;

const PAGE: &str = include_str!("ca.html");

/// The program of the unit `cz-tunnel-ca-http`, which runs as `nobody`.
pub fn serve(device: &Device) -> Result<()> {
    let path = device.worker_file("ca.crt");
    let Ok(cert) = std::fs::read(&path) else {
        return refused(format!("Cannot read {}", path.display()));
    };
    let host = device.var("CZ_TUNNEL_CA_BIND").unwrap_or(TAP_ADDRESS);
    let port = device
        .var("CZ_TUNNEL_CA_PORT")
        .and_then(|port| port.parse().ok());
    let port = port.unwrap_or(CA_PORT);
    let listener = match TcpListener::bind((host, port)) {
        Ok(listener) => listener,
        Err(e) => return failed(format!("Cannot listen on {host}:{port}: {e}")),
    };
    std::thread::scope(|scope| {
        for _ in 0..WORKERS {
            scope.spawn(|| loop {
                match listener.accept() {
                    // A client that goes away early is not our problem.
                    Ok((client, _)) => drop(answer(client, &cert)),
                    // Out of descriptors, for example. Do not take the whole CPU for it.
                    Err(_) => std::thread::sleep(Duration::from_millis(100)),
                }
            });
        }
    });
    Ok(())
}

fn answer(mut client: TcpStream, cert: &[u8]) -> std::io::Result<()> {
    let end = Instant::now() + LIMIT;
    client.set_write_timeout(Some(LIMIT))?;
    let mut request = Vec::new();
    while !request.windows(4).any(|four| four == b"\r\n\r\n") {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() || request.len() > LONGEST_REQUEST {
            return Ok(());
        }
        client.set_read_timeout(Some(left))?;
        let mut buf = [0; 1024];
        match client.read(&mut buf)? {
            0 => return Ok(()),
            n => request.extend_from_slice(&buf[..n]),
        }
    }
    let request = String::from_utf8_lossy(&request);
    let mut words = request.split_whitespace();
    let (method, path) = (words.next(), words.next().unwrap_or_default());
    let (status, headers, body): (_, _, &[u8]) = match (method, path) {
        (Some("GET" | "HEAD"), "/ca.crt" | "/ca.pem") => (
            "200 OK",
            "Content-Type: application/x-x509-ca-cert\r\n\
             Content-Disposition: attachment; filename=\"cz-iot-tap-ca.crt\"\r\n",
            cert,
        ),
        (Some("GET" | "HEAD"), "/" | "/index.html") => (
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            PAGE.as_bytes(),
        ),
        (Some("GET" | "HEAD"), _) => ("404 Not Found", "", b""),
        _ => ("501 Not Implemented", "", b""),
    };
    let length = body.len();
    let head = format!(
        "HTTP/1.0 {status}\r\n{headers}Content-Length: {length}\r\nConnection: close\r\n\r\n"
    );
    client.write_all(head.as_bytes())?;
    if method != Some("HEAD") {
        client.write_all(body)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(request: &str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client.write_all(request.as_bytes()).unwrap();
        client.shutdown(std::net::Shutdown::Write).unwrap();
        answer(listener.accept().unwrap().0, b"CERT").unwrap();
        let mut answer = String::new();
        client.read_to_string(&mut answer).unwrap();
        answer
    }

    #[test]
    fn the_certificate_and_the_page() {
        let cert = ask("GET /ca.crt HTTP/1.1\r\nHost: x\r\n\r\n");
        assert!(cert.starts_with("HTTP/1.0 200 OK\r\nContent-Type: application/x-x509-ca-cert\r\n"));
        assert!(cert.ends_with("Content-Length: 4\r\nConnection: close\r\n\r\nCERT"));
        assert!(ask("GET / HTTP/1.0\r\n\r\n").ends_with("</html>\n"));
        assert!(ask("HEAD /ca.pem HTTP/1.0\r\n\r\n").ends_with("\r\n\r\n"));
        assert!(ask("GET /../state.json HTTP/1.0\r\n\r\n").starts_with("HTTP/1.0 404 "));
        assert!(ask("POST / HTTP/1.0\r\n\r\n").starts_with("HTTP/1.0 501 "));
        assert_eq!(ask("GET / HTTP/1.0\r\n"), "", "the request has no end");
    }
}
