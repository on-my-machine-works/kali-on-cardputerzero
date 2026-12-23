//! What waits to go to a program: keys, pastes and the terminal's replies, in order. The
//! kernel takes only a few KiB of it until the program reads.

use std::collections::VecDeque;
use std::io::{ErrorKind, Write};

/// Replies that would make the queue longer than this are dropped, or a program that never
/// reads could fill the memory. The replies to one `READ_MAX` of output fit.
pub const REPLY_CAP: usize = 1 << 20;

/// The most to read from a PTY at once. A program that never stops writing must not keep the
/// keys and the screen waiting.
pub const READ_MAX: usize = 64 * 1024;

/// An empty queue keeps no more memory than this.
const SPARE: usize = 4096;

#[derive(Default)]
pub struct TxQueue {
    buf: VecDeque<u8>,
}

impl TxQueue {
    pub fn push(&mut self, data: &[u8]) {
        self.buf.extend(data);
    }

    /// Queues all of `replies` or nothing: a program would read half a reply as keys.
    pub fn push_replies(&mut self, replies: &[u8]) {
        if self.buf.len() + replies.len() <= REPLY_CAP {
            self.push(replies);
        }
    }

    pub fn clear(&mut self) {
        self.buf = VecDeque::new();
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    /// What to poll the PTY for. An idle PTY can always be written to, so asking for
    /// `POLLOUT` with nothing to send would make the main loop spin.
    pub fn events(&self) -> libc::c_short {
        if self.buf.is_empty() {
            libc::POLLIN
        } else {
            libc::POLLIN | libc::POLLOUT
        }
    }

    /// Writes what `out` takes now and keeps the rest. A closed `out` empties the queue.
    pub fn flush(&mut self, out: &mut impl Write) {
        while !self.buf.is_empty() {
            match out.write(self.buf.as_slices().0) {
                Ok(0) => return,
                Ok(n) => drop(self.buf.drain(..n)),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => return,
                Err(_) => return self.clear(),
            }
        }
        self.buf.shrink_to(SPARE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    /// Takes `room` bytes in small pieces with a signal before each, then fails with `full`.
    struct Out {
        got: Vec<u8>,
        room: usize,
        signal: bool,
        full: ErrorKind,
    }

    impl Out {
        fn new(room: usize, full: ErrorKind) -> Out {
            Out { got: Vec::new(), room, signal: false, full }
        }
    }

    impl Write for Out {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.signal = !self.signal;
            if self.signal {
                return Err(ErrorKind::Interrupted.into());
            }
            if self.room == 0 {
                return Err(self.full.into());
            }
            let n = data.len().min(self.room).min(7);
            self.got.extend_from_slice(&data[..n]);
            self.room -= n;
            Ok(n)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn every_byte_goes_out_once_and_in_order() {
        let mut tx = TxQueue::default();
        let mut out = Out::new(0, ErrorKind::WouldBlock);
        let mut want = Vec::new();
        for turn in 0..500_u32 {
            let data: Vec<u8> = (0..turn % 60).map(|i| (turn + i) as u8).collect();
            want.extend_from_slice(&data);
            if turn % 2 == 0 {
                tx.push(&data);
            } else {
                tx.push_replies(&data);
            }
            out.room = turn as usize * 31 % 50;
            tx.flush(&mut out);
            assert_eq!(out.got.len() + tx.len(), want.len());
        }
        assert!(tx.len() > 0, "the queue never had to wait");
        out.room = usize::MAX;
        tx.flush(&mut out);
        assert_eq!((tx.len(), out.got == want), (0, true));
    }

    #[test]
    fn it_waits_for_room_only_while_something_is_queued() {
        let mut tx = TxQueue::default();
        assert_eq!(tx.events(), libc::POLLIN);
        tx.push(&[b'x'; 300_000]);
        tx.flush(&mut Out::new(10, ErrorKind::WouldBlock));
        assert_eq!((tx.len(), tx.events()), (299_990, libc::POLLIN | libc::POLLOUT));
        tx.flush(&mut Out::new(usize::MAX, ErrorKind::WouldBlock));
        assert_eq!((tx.len(), tx.events()), (0, libc::POLLIN));
        assert!(tx.buf.capacity() <= SPARE, "it keeps {} bytes", tx.buf.capacity());
    }

    #[test]
    fn a_closed_pty_empties_it() {
        let mut tx = TxQueue::default();
        tx.push(&[b'x'; 300_000]);
        // EIO, which has no kind of its own.
        tx.flush(&mut Out::new(10, ErrorKind::Other));
        assert_eq!((tx.len(), tx.events()), (0, libc::POLLIN));
        assert!(tx.buf.capacity() <= SPARE);
    }

    #[test]
    fn the_cap_drops_whole_replies_and_no_keys() {
        let mut tx = TxQueue::default();
        tx.push_replies(&vec![b'r'; REPLY_CAP - 5]);
        tx.push_replies(b"\x1b[1;1R");
        assert_eq!(tx.len(), REPLY_CAP - 5);
        tx.push_replies(b"\x1b[0n");
        tx.push(b"keys");
        assert_eq!(tx.len(), REPLY_CAP + 3);
        tx.push_replies(b"\x1b[0n");
        assert!(tx.buf.iter().rev().take(8).rev().eq(b"\x1b[0nkeys"));
    }
}
