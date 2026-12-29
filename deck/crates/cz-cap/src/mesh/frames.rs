use std::io::{self, ErrorKind, Read};
use std::net::TcpStream;
use std::time::Instant;

use super::proto::{decode_from_radio, FromRadioMsg, FRAME_START_1, FRAME_START_2};

/// More than any frame of the protocol. A longer one is boot text that looks like a start.
const MAX_FRAME: usize = 4096;

pub struct Frames {
    pub stream: TcpStream,
    pending: Vec<u8>,
}

impl Frames {
    pub fn new(stream: TcpStream) -> Self {
        Self {
            stream,
            pending: Vec::new(),
        }
    }

    /// The next message, or `None` at the deadline. An error means that the connection ended.
    pub fn next(&mut self, deadline: Instant) -> io::Result<Option<FromRadioMsg>> {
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
