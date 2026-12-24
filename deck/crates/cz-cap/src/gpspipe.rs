//! `cz-cap gpspipe`: prints what `gpsd` sends, with the options of the `gpspipe` in Debian's
//! `gpsd-clients`. That package pulls in X11, so the image does not have it.

use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use crate::gnss::gpsd_addr;

const DEBIAN: &str = "/usr/bin/gpspipe";
const VERSION: &str = "gpspipe: 3.27.5 (cz-headless)";
const USAGE: &str = "\
Usage: gpspipe [-w | -r | -R] [-n count] [-x sec] [-o file] [-V] [server[:port[:device]]]
  -w         Output native gpsd JSON sentences
  -r         Output raw NMEA sentences
  -R         Output super-raw binary/NMEA data
  -n count   Exit after count sentences
  -x sec     Exit after sec seconds
  -o file    Write output to file
  -V         Print version and exit
";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const READ_TIMEOUT: Duration = Duration::from_secs(1);
/// Longer than any sentence. Binary data may have no line end for a long time.
const MAX_LINE: usize = 64 * 1024;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Mode {
    Json,
    Nmea,
    Raw,
}

#[derive(Clone, Debug, PartialEq)]
struct Options {
    mode: Mode,
    /// 0 is no limit.
    count: u64,
    limit: Option<Duration>,
    outfile: Option<String>,
    host: String,
    port: u16,
    device: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
enum Parsed {
    Help,
    Version,
    Run(Options),
}

fn parse(args: &[String], default_target: &str) -> Result<Parsed, String> {
    let mut mode = None;
    let mut count = 0;
    let mut limit = None;
    let mut outfile = None;
    let mut target = default_target.to_string();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Parsed::Help),
            "-V" | "--version" => return Ok(Parsed::Version),
            "-w" => mode = Some(Mode::Json),
            "-r" => mode = Some(Mode::Nmea),
            "-R" => mode = Some(Mode::Raw),
            "-n" => {
                let val = it.next().ok_or("-n needs a number")?;
                let n: i64 = val.parse().map_err(|_| format!("invalid count '{val}'"))?;
                count = u64::try_from(n).unwrap_or(0);
            }
            "-x" => {
                let val = it.next().ok_or("-x needs a number of seconds")?;
                let secs = val
                    .parse::<f64>()
                    .ok()
                    .filter(|s| s.is_finite())
                    .ok_or_else(|| format!("invalid seconds '{val}'"))?;
                limit = (secs > 0.0)
                    .then(|| Duration::try_from_secs_f64(secs))
                    .transpose()
                    .map_err(|_| format!("invalid seconds '{val}'"))?;
            }
            "-o" => outfile = Some(it.next().ok_or("-o needs a file name")?.clone()),
            // Scripts written for the Debian tool pass -t, -T, -u, -p, -2, -v or -d. They only
            // change how it prints.
            a if a.starts_with('-') => {}
            a => target = a.to_string(),
        }
    }
    let mode = mode.ok_or("must specify at least one of -w, -r, or -R")?;
    let mut parts = target.splitn(3, ':');
    let host = parts.next().filter(|h| !h.is_empty());
    let port = match parts.next().filter(|p| !p.is_empty()) {
        Some(p) => p.parse().map_err(|_| format!("invalid port '{p}'"))?,
        None => 2947,
    };
    Ok(Parsed::Run(Options {
        mode,
        count,
        limit,
        outfile,
        host: host.unwrap_or("127.0.0.1").to_string(),
        port,
        device: parts.next().filter(|d| !d.is_empty()).map(str::to_string),
    }))
}

fn watch_request(mode: Mode, device: Option<&str>) -> String {
    let mut watch = serde_json::json!({ "enable": true });
    match mode {
        Mode::Json => watch["json"] = true.into(),
        Mode::Nmea => watch["nmea"] = true.into(),
        Mode::Raw => watch["raw"] = 2.into(),
    }
    if let Some(device) = device {
        watch["device"] = device.into();
    }
    format!("?WATCH={watch};\n")
}

fn connect(opts: &Options, deadline: Option<Instant>) -> io::Result<TcpStream> {
    let mut last = io::Error::new(ErrorKind::NotFound, "no address for this name");
    for addr in (opts.host.as_str(), opts.port).to_socket_addrs()? {
        let wait = left(deadline, CONNECT_TIMEOUT);
        match TcpStream::connect_timeout(&addr, wait) {
            Ok(stream) => return Ok(stream),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// The time until the deadline, at most `max`. Never zero, which sockets refuse.
fn left(deadline: Option<Instant>, max: Duration) -> Duration {
    deadline.map_or(max, |d| {
        d.saturating_duration_since(Instant::now())
            .clamp(Duration::from_millis(1), max)
    })
}

enum Failure {
    Gpsd(io::Error),
    Output(io::Error),
}

fn stream(opts: &Options, out: &mut dyn Write) -> Result<(), Failure> {
    let deadline = opts.limit.map(|l| Instant::now() + l);
    let mut sock = connect(opts, deadline).map_err(Failure::Gpsd)?;
    sock.write_all(watch_request(opts.mode, opts.device.as_deref()).as_bytes())
        .map_err(Failure::Gpsd)?;
    let mut seen = 0;
    let mut pending: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if deadline.is_some_and(|d| Instant::now() >= d) {
            return Ok(());
        }
        sock.set_read_timeout(Some(left(deadline, READ_TIMEOUT)))
            .map_err(Failure::Gpsd)?;
        let n = match sock.read(&mut chunk) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                continue
            }
            Err(e) => return Err(Failure::Gpsd(e)),
        };
        pending.extend_from_slice(&chunk[..n]);
        let mut start = 0;
        while let Some(len) = pending[start..]
            .iter()
            .position(|&b| b == b'\n')
            .or_else(|| (pending.len() - start >= MAX_LINE).then_some(MAX_LINE - 1))
        {
            let end = start + len;
            // A line that was cut for its length keeps its last byte.
            let line = if pending[end] == b'\n' {
                &pending[start..end]
            } else {
                &pending[start..=end]
            };
            start = end + 1;
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            // In NMEA mode gpsd still sends its own JSON answers.
            if line.is_empty() || (opts.mode == Mode::Nmea && line.starts_with(b"{")) {
                continue;
            }
            out.write_all(line)
                .and_then(|()| out.write_all(b"\n"))
                .and_then(|()| out.flush())
                .map_err(Failure::Output)?;
            seen += 1;
            if opts.count > 0 && seen >= opts.count {
                return Ok(());
            }
        }
        pending.drain(..start);
    }
}

/// The Debian program, if it is there and is not a link or a script that leads back here.
fn debian_program(path: &Path) -> bool {
    let Ok(real) = fs::canonicalize(path) else {
        return false;
    };
    let executable =
        fs::metadata(&real).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    let ours = fs::read_link("/proc/self/exe").is_ok_and(|exe| exe == real);
    let mut magic = [0u8; 4];
    executable
        && !ours
        && File::open(&real).is_ok_and(|mut f| f.read_exact(&mut magic).is_ok())
        && &magic == b"\x7fELF"
}

extern "C" fn interrupted(_: libc::c_int) {
    // SAFETY: `_exit` is async-signal-safe. Every line was flushed when it was written.
    unsafe { libc::_exit(0) }
}

pub fn run(args: &[String]) -> i32 {
    if debian_program(Path::new(DEBIAN)) {
        let err = Command::new(DEBIAN).args(args).exec();
        eprintln!("gpspipe: cannot run {DEBIAN}: {err}");
        return 1;
    }
    let opts = match parse(args, &gpsd_addr()) {
        Ok(Parsed::Help) => {
            print!("{USAGE}");
            return 0;
        }
        Ok(Parsed::Version) => {
            println!("{VERSION}");
            return 0;
        }
        Ok(Parsed::Run(opts)) => opts,
        Err(why) => {
            eprintln!("gpspipe: {why}");
            return 1;
        }
    };
    let on_int = interrupted as extern "C" fn(libc::c_int);
    // SAFETY: the handler only calls `_exit`.
    unsafe {
        libc::signal(libc::SIGINT, on_int as libc::sighandler_t);
    }
    let mut out: Box<dyn Write> = match &opts.outfile {
        Some(path) => match File::create(path) {
            Ok(f) => Box::new(f),
            Err(e) => {
                eprintln!("gpspipe: could not write {path}: {e}");
                return 1;
            }
        },
        None => Box::new(io::stdout().lock()),
    };
    match stream(&opts, &mut *out) {
        Ok(()) => 0,
        // The reader has what it wants, as in `gpspipe -w | head`.
        Err(Failure::Output(e)) if e.kind() == ErrorKind::BrokenPipe => 0,
        Err(Failure::Output(e)) => {
            eprintln!("gpspipe: could not write: {e}");
            1
        }
        Err(Failure::Gpsd(e)) => {
            eprintln!(
                "gpspipe: could not connect to {}:{}: {e}",
                opts.host, opts.port
            );
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::thread::{self, JoinHandle};

    const VERSION_LINE: &str = r#"{"class":"VERSION","release":"3.27.5"}"#;
    const TPV: &str = r#"{"class":"TPV","mode":3,"lat":37.5}"#;
    const NMEA: &str = "$GNGGA,120000.00,3746.4940,N,12225.1640,W,1,09,1.0,15.0,M,,,,*55";

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_string).collect()
    }

    fn options(line: &str) -> Options {
        match parse(&args(line), "127.0.0.1:2947") {
            Ok(Parsed::Run(o)) => o,
            other => panic!("{line}: {other:?}"),
        }
    }

    /// Answers one client with `chunks`, then keeps the connection open for `hold`. Returns the
    /// request that came in.
    fn gpsd(chunks: Vec<Vec<u8>>, hold: Duration) -> (u16, JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut request = String::new();
            BufReader::new(conn.try_clone().unwrap())
                .read_line(&mut request)
                .unwrap();
            for chunk in chunks {
                if conn.write_all(&chunk).is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
            thread::sleep(hold);
            request
        });
        (port, server)
    }

    fn read(line: &str, chunks: Vec<Vec<u8>>) -> (String, String) {
        let (port, server) = gpsd(chunks, Duration::ZERO);
        let mut out = Vec::new();
        assert!(stream(&options(&format!("{line} 127.0.0.1:{port}")), &mut out).is_ok());
        (
            String::from_utf8(out).unwrap(),
            server.join().unwrap().trim_end().to_string(),
        )
    }

    #[test]
    fn options_match_the_debian_tool() {
        let all = options("-t -w -n 20 -x 2.5 -o fix.log gps.lan:2948:/dev/ttyS0");
        assert_eq!(all.mode, Mode::Json);
        assert_eq!(all.count, 20);
        assert_eq!(all.limit, Some(Duration::from_millis(2500)));
        assert_eq!(all.outfile.as_deref(), Some("fix.log"));
        assert_eq!((all.host.as_str(), all.port), ("gps.lan", 2948));
        assert_eq!(all.device.as_deref(), Some("/dev/ttyS0"));

        let short = options("-r");
        assert_eq!((short.host.as_str(), short.port), ("127.0.0.1", 2947));
        assert_eq!((short.count, short.limit, short.device), (0, None, None));
        assert_eq!(options("-R ::/dev/ttyACM0").port, 2947);
        // The last mode wins, and a limit below one is none.
        let last = options("-r -w -n -3 -x 0");
        assert_eq!((last.mode, last.count, last.limit), (Mode::Json, 0, None));

        assert_eq!(parse(&args("-w -h"), ""), Ok(Parsed::Help));
        assert_eq!(parse(&args("--version"), ""), Ok(Parsed::Version));
    }

    #[test]
    fn wrong_options_are_named() {
        for (line, why) in [
            ("", "must specify at least one of -w, -r, or -R"),
            ("-n 5", "must specify at least one of -w, -r, or -R"),
            ("-w -n five", "invalid count 'five'"),
            ("-w -n", "-n needs a number"),
            ("-w -x soon", "invalid seconds 'soon'"),
            ("-w -x inf", "invalid seconds 'inf'"),
            ("-w -x 1e300", "invalid seconds '1e300'"),
            ("-w -o", "-o needs a file name"),
            ("-w host:gps", "invalid port 'gps'"),
            ("-w host:70000", "invalid port '70000'"),
        ] {
            assert_eq!(parse(&args(line), ""), Err(why.to_string()), "{line}");
        }
    }

    #[test]
    fn watch_requests_are_valid_json() {
        for (mode, device, expected) in [
            (
                Mode::Json,
                None,
                serde_json::json!({"enable": true, "json": true}),
            ),
            (
                Mode::Raw,
                None,
                serde_json::json!({"enable": true, "raw": 2}),
            ),
            (
                Mode::Nmea,
                Some("/dev/x\"};?"),
                serde_json::json!({"enable": true, "nmea": true, "device": "/dev/x\"};?"}),
            ),
        ] {
            let request = watch_request(mode, device);
            let body = request
                .strip_prefix("?WATCH=")
                .and_then(|r| r.strip_suffix(";\n"))
                .unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(body).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn json_mode_prints_every_line_until_gpsd_ends() {
        // One line comes in two packets, and there is an empty one.
        let (first, rest) = TPV.split_at(12);
        let (out, request) = read(
            "-w",
            vec![
                format!("{VERSION_LINE}\r\n\r\n{first}").into_bytes(),
                format!("{rest}\n").into_bytes(),
            ],
        );
        assert_eq!(out, format!("{VERSION_LINE}\n{TPV}\n"));
        assert!(request.contains("\"json\":true"), "{request}");
    }

    #[test]
    fn nmea_mode_leaves_out_the_json_answers() {
        let sent = format!("{VERSION_LINE}\n{NMEA}\r\n{NMEA}\r\n").into_bytes();
        let (out, request) = read("-r", vec![sent]);
        assert_eq!(out, format!("{NMEA}\n{NMEA}\n"));
        assert!(request.contains("\"nmea\":true"), "{request}");
    }

    #[test]
    fn a_count_stops_while_gpsd_goes_on() {
        let sent = format!("{NMEA}\n").repeat(5).into_bytes();
        let (port, server) = gpsd(vec![sent], Duration::from_millis(600));
        let started = Instant::now();
        let mut out = Vec::new();
        let opts = options(&format!("-r -n 2 127.0.0.1:{port}"));
        assert!(stream(&opts, &mut out).is_ok());
        assert!(started.elapsed() < Duration::from_millis(500));
        assert_eq!(out, format!("{NMEA}\n{NMEA}\n").as_bytes());
        server.join().unwrap();
    }

    #[test]
    fn a_time_limit_ends_a_silent_connection() {
        let (port, server) = gpsd(Vec::new(), Duration::from_millis(900));
        let started = Instant::now();
        let mut out = Vec::new();
        let opts = options(&format!("-w -x 0.2 127.0.0.1:{port}"));
        assert!(stream(&opts, &mut out).is_ok());
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(190) && took < Duration::from_millis(700));
        assert!(out.is_empty());
        server.join().unwrap();
    }

    #[test]
    fn data_without_line_ends_is_not_kept_for_ever() {
        let (out, _) = read("-R", vec![vec![b'x'; MAX_LINE + 10], b"\n".to_vec()]);
        let lines: Vec<usize> = out.lines().map(str::len).collect();
        assert_eq!(lines, [MAX_LINE, 10]);
    }

    #[test]
    fn a_refused_connection_and_a_closed_reader_are_told_apart() {
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let opts = options(&format!("-w 127.0.0.1:{port}"));
        assert!(matches!(
            stream(&opts, &mut Vec::new()),
            Err(Failure::Gpsd(e)) if e.kind() == ErrorKind::ConnectionRefused
        ));

        struct Closed;
        impl Write for Closed {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let (port, server) = gpsd(vec![format!("{TPV}\n").into_bytes()], Duration::ZERO);
        let opts = options(&format!("-w 127.0.0.1:{port}"));
        assert!(matches!(
            stream(&opts, &mut Closed),
            Err(Failure::Output(e)) if e.kind() == ErrorKind::BrokenPipe
        ));
        server.join().unwrap();
    }

    #[test]
    fn only_another_program_takes_over() {
        assert!(debian_program(Path::new("/bin/sh")));
        assert!(!debian_program(Path::new("/proc/self/exe")), "ourselves");
        assert!(!debian_program(Path::new("/nonexistent/gpspipe")));
        let shim = std::env::temp_dir().join(format!("cz-gpspipe-shim-{}", std::process::id()));
        fs::write(&shim, "#!/bin/sh\nexec /usr/bin/cz-cap gpspipe \"$@\"\n").unwrap();
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!debian_program(&shim), "a script that calls us");
        let _ = fs::remove_file(&shim);
    }
}
