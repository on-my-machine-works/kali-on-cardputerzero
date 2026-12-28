//! The lines of a file. Those that nobody changes keep each byte, also the line ends of another
//! system.

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// As in the file, without the line feed. `None` for a new line, which gets the line end of
    /// the file.
    raw: Option<Vec<u8>>,
    pub text: String,
}

impl Line {
    fn of(raw: &[u8]) -> Line {
        let text = String::from_utf8_lossy(raw);
        Line {
            text: text.trim_end_matches('\r').into(),
            raw: Some(raw.into()),
        }
    }

    pub fn new(text: &str) -> Line {
        Line {
            text: text.into(),
            raw: None,
        }
    }

    pub fn is_blank(&self) -> bool {
        self.text.trim().is_empty()
    }
}

pub struct Text {
    pub lines: Vec<Line>,
    is_crlf: bool,
}

impl Text {
    pub fn parse(bytes: &[u8]) -> Text {
        let lines: Vec<_> = bytes.split(|b| *b == b'\n').map(Line::of).collect();
        let is_crlf = lines.len() > 1
            && bytes
                .split(|b| *b == b'\n')
                .next()
                .is_some_and(|line| line.ends_with(b"\r"));
        Text { lines, is_crlf }
    }

    pub fn render(&self, lines: &[Line]) -> Vec<u8> {
        let end: &[u8] = if self.is_crlf { b"\r\n" } else { b"\n" };
        let last = lines.iter().rposition(|line| !line.text.is_empty());
        let mut out = Vec::new();
        for line in &lines[..last.map_or(0, |last| last + 1)] {
            match &line.raw {
                Some(raw) => {
                    out.extend_from_slice(raw);
                    out.push(b'\n');
                }
                None => {
                    out.extend_from_slice(line.text.as_bytes());
                    out.extend_from_slice(end);
                }
            }
        }
        out
    }
}
