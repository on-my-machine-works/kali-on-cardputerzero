//! Random and hostile input: what must hold for every stream of bytes, and where the
//! screen differs from another emulator's.
//!
//! The runs repeat: the seed is fixed. Set `PROPTEST_RNG_SEED` for another one, and
//! `PROPTEST_CASES` for longer runs. A failure prints the smallest input it found.
//!
//! The other emulator is `termelon-vt`, which models xterm and kitty. It is not a standard:
//! where it and the sources in `spec_probes.rs` disagree, `oracle_is_wrong` skips the step.

include!("support/crate_root.rs");
#[allow(dead_code)]
#[path = "support/screen.rs"]
mod screen;

use std::time::{Duration, Instant};

use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::select;
use proptest::test_runner::RngSeed;
use screen::{snapshot, wide_pairs};
use term::{
    cspec_idx, cspec_rgb, Term, ATTR_BOLD, ATTR_DIM, ATTR_INVIS, ATTR_ITALIC, ATTR_OVERLINE,
    ATTR_REV, ATTR_STRIKE, ATTR_ULINE, ATTR_WIDE, CSPEC_DEF_BG, CSPEC_DEF_FG, MAX_COLS, MAX_ROWS,
    SB_CAP,
};
use termelon_vt::{Color, Emulator, Profile, Underline};
use unicode_width::UnicodeWidthChar;

fn config(cases: u32) -> ProptestConfig {
    let set = |name| std::env::var_os(name).is_some();
    let defaults = ProptestConfig::default();
    ProptestConfig {
        cases: if set("PROPTEST_CASES") { defaults.cases } else { cases },
        rng_seed: if set("PROPTEST_RNG_SEED") {
            defaults.rng_seed
        } else {
            RngSeed::Fixed(0x635A_7465_726D)
        },
        failure_persistence: None,
        ..defaults
    }
}

type Bytes = Vec<u8>;

fn grid() -> impl Strategy<Value = (usize, usize)> {
    select(vec![(53, 12), (53, 14), (45, 11), (80, 24), (2, 2), (1, 1)])
}

/// Counts and positions, with the values that overflow a small integer.
fn number() -> impl Strategy<Value = u32> {
    prop_oneof![4 => 0u32..60, 1 => select(vec![0, 255, 32767, 65535, 65536, i32::MAX as u32, u32::MAX])]
}

fn characters() -> impl Strategy<Value = Bytes> {
    let mixed = select(vec![
        'a',
        'Z',
        ' ',
        '~',
        'é',
        '中',
        '文',
        '한',
        '😀',
        '❤',
        '\u{301}',
        '\u{fe0f}',
        '\u{200d}',
        '\u{1f1ef}',
        '│',
        '\u{a0}',
        '\u{ff9e}',
    ]);
    prop_oneof![
        vec(b' '..=b'~', 1..70),
        vec(mixed, 1..30).prop_map(|s| s.into_iter().collect::<String>().into_bytes()),
    ]
}

/// CSI sequences, known and unknown, with any parameters.
fn control_sequence() -> impl Strategy<Value = Bytes> {
    let lead = select(vec!["", "", "", "", "?", ">", "="]);
    let middle = select(vec!["", "", "", "", "", " ", "!", "$", "*"]);
    let params = vec(prop_oneof![number().prop_map(|n| n.to_string()), Just(String::new())], 0..5);
    (lead, params, middle, b'@'..=b'~').prop_map(|(lead, params, middle, end)| {
        format!("\x1b[{lead}{}{middle}{}", params.join(";"), end as char).into_bytes()
    })
}

fn mode() -> impl Strategy<Value = Bytes> {
    let modes = select(vec![1, 6, 7, 25, 45, 47, 1047, 1049, 2004, 2026]);
    (modes, any::<bool>())
        .prop_map(|(m, on)| format!("\x1b[?{m}{}", if on { 'h' } else { 'l' }).into_bytes())
}

/// OSC, sixel and kitty strings, whole or not closed.
fn string_sequence() -> impl Strategy<Value = Bytes> {
    let body = select(vec![
        "\x1b]0;title",
        "\x1b]8;;http://10.55.0.1/",
        "\x1b]52;c;aGVsbG8=",
        "\x1b]133;A",
        "\x1b]133;B",
        "\x1b]133;C",
        "\x1b]133;D;1",
        "\x1b]11;?",
        "\x1bPq\"1;1;12;12#1;2;100;0;0!12~-!12~",
        "\x1bP+q544e",
        "\x1b_Ga=T,f=32,s=1,v=1,i=1;/////w==",
        "\x1b_Ga=q,i=2,s=1,v=1,f=24;AAAA",
        "\x1b^private",
    ]);
    (body, select(vec!["\x07", "\x1b\\", "\x1b\\", "\x1b\\", ""]))
        .prop_map(|(body, end)| format!("{body}{end}").into_bytes())
}

fn escape() -> impl Strategy<Value = Bytes> {
    let whole = ["\x1b7", "\x1b8", "\x1bD", "\x1bE", "\x1bM", "\x1bc", "\x1b(0", "\x1b(B", "\x1bH"];
    let more = ["\x1b[4h", "\x1b[4l", "\x1b[!p"];
    let part =
        ["\x1b)0", "\x1b)B", "\x1b%G", "\x1b #8", "\x1b", "\x1b(", "\x1b[1;", "\x18", "\x7f"];
    select([&whole[..], &more, &part].concat()).prop_map(|s| s.as_bytes().to_vec())
}

/// One piece of a program's output.
fn piece() -> impl Strategy<Value = Bytes> {
    prop_oneof![
        6 => characters(),
        4 => vec(0u8..0x20, 1..4),
        2 => Just(b"\r\n".to_vec()),
        6 => control_sequence(),
        2 => mode(),
        3 => string_sequence(),
        2 => escape(),
        1 => vec(any::<u8>(), 1..12),
    ]
}

#[derive(Clone, Debug)]
enum Step {
    Feed(Bytes),
    Resize(usize, usize),
}

fn program() -> impl Strategy<Value = Vec<Step>> {
    let resize = (1..=MAX_COLS, 1..=MAX_ROWS).prop_map(|(c, r)| Step::Resize(c, r));
    vec(prop_oneof![12 => piece().prop_map(Step::Feed), 1 => resize], 1..40)
}

/// All that a program or the user can see, and what the next byte depends on.
fn state(t: &Term) -> String {
    let mut out = snapshot(t);
    out += &format!(
        "{:?} {:?} {:?} {} {}",
        t.margins(),
        t.in_alt,
        t.title,
        t.cursor_vis,
        t.sb_base_abs
    );
    out += &format!(" {:?} {:?}", t.row_marks, String::from_utf8_lossy(&t.replies));
    for v in 0..t.total_vrows() {
        let row = t.vrow(v).expect("every row of the view is there");
        out += &format!("\n{:?}{}{}", row.wrapped, row.marks, row.cmd_id);
        row.cells.iter().for_each(|c| t.push_text(&mut out, c));
    }
    for b in &t.cmds {
        // Any part of it can be gone.
        out += &format!(
            "{:?}",
            t.extract_clean_span(b.input_abs, b.output_abs, b.input_col, None, None)
        );
        out += &format!("{:?}", t.extract_clean_span(b.output_abs, b.end_abs, 0, b.end_col, None));
    }
    let cmds = t.cmds.iter().map(|b| (b.id, b.prompt_abs, b.end_abs, b.state, b.exit_code));
    out + &format!("\n{:?}", cmds.collect::<Vec<_>>())
}

fn inside(t: &Term) -> Result<(), TestCaseError> {
    let (top, bottom) = t.margins();
    prop_assert!(t.cx < t.cols && t.cy < t.rows, "cursor outside\n{}", snapshot(t));
    prop_assert!(top <= bottom && bottom < t.rows, "margins {top}..{bottom} of {}", t.rows);
    prop_assert!(t.sb_count() <= SB_CAP);
    Ok(())
}

proptest! {
    #![proptest_config(config(400))]

    /// A program's writes reach the terminal in pieces of any size, so the pieces must not
    /// matter. The cursor and the margins stay on the screen after each one.
    #[test]
    fn the_size_of_the_reads_does_not_matter(
        size in grid(),
        steps in program(),
        cuts in vec(1usize..=7, 1..64),
    ) {
        let mut whole = Term::new(size.0, size.1);
        let mut split = Term::new(size.0, size.1);
        let mut cuts = cuts.into_iter().cycle();
        for step in &steps {
            match step {
                Step::Resize(cols, rows) => {
                    whole.resize(*cols, *rows);
                    split.resize(*cols, *rows);
                }
                Step::Feed(bytes) => {
                    whole.feed(bytes);
                    let mut rest = &bytes[..];
                    while !rest.is_empty() {
                        let n = cuts.next().unwrap().min(rest.len());
                        split.feed(&rest[..n]);
                        rest = &rest[n..];
                        inside(&split)?;
                    }
                }
            }
            inside(&whole)?;
        }
        prop_assert_eq!(state(&whole), state(&split));
    }

    /// Printing, moving and scrolling never leave half a wide character.
    #[test]
    fn printing_and_scrolling_keep_wide_characters_whole(
        size in grid(),
        pieces in vec(prop_oneof![
            4 => characters(),
            1 => Just(b"\r\n".to_vec()),
            1 => (1u32..14, 1u32..60).prop_map(|(r, c)| format!("\x1b[{r};{c}H").into_bytes()),
            1 => (1u32..9, select(vec!['L', 'M', 'S', 'T', 'A', 'B', 'C', 'D', 'b', 'I', 'Z']))
                .prop_map(|(n, c)| format!("\x1b[{n}{c}").into_bytes()),
            1 => select(vec!["\x1b[?7l", "\x1b[?7h", "\x1b[2J", "\x1b[?1049h", "\x1b[?1049l"])
                .prop_map(|s| s.as_bytes().to_vec()),
            1 => select(vec!["\x1b[4h", "\x1b[4h", "\x1b[4l", "\x1b[?45h", "\x1b[2;9r", "\x1b[!p"])
                .prop_map(|s| s.as_bytes().to_vec()),
        ], 1..40),
    ) {
        let mut t = Term::new(size.0, size.1);
        for p in &pieces {
            t.feed(p);
            let pairs = wide_pairs(&t);
            prop_assert!(pairs.is_ok(), "after {:?}: {:?}\n{}", String::from_utf8_lossy(p), pairs, snapshot(&t));
        }
    }

    /// The same for every sequence and size.
    #[test]
    fn nothing_leaves_half_a_wide_character(size in grid(), steps in program()) {
        let mut t = Term::new(size.0, size.1);
        for step in &steps {
            match step {
                Step::Feed(bytes) => t.feed(bytes),
                Step::Resize(cols, rows) => { t.resize(*cols, *rows); }
            }
            let pairs = wide_pairs(&t);
            prop_assert!(pairs.is_ok(), "after {step:?}: {pairs:?}\n{}", snapshot(&t));
        }
    }
}

// Wrapping again after a change of the size.

/// Characters with up to two combining marks. A line ends in one that is not a space, because
/// blanks at the end of a line are not text.
fn text_line() -> impl Strategy<Value = String> {
    let base = select("abcdefg  xyz中文한😀❤é".chars().collect::<Vec<_>>());
    let marks = select(vec!["", "", "", "", "\u{301}", "\u{fe0f}", "\u{200d}", "\u{301}\u{323}"]);
    let pen = select(vec!["", "", "", "", "", "", "\x1b[31m", "\x1b[1;32m", "\x1b[0m"]);
    let cell = (pen, base, marks).prop_map(|(pen, base, marks)| format!("{pen}{base}{marks}"));
    let end = select(vec!["", ".", "中", "e\u{301}"]);
    (prop_oneof![3 => vec(cell.clone(), 0..20), 2 => vec(cell, 0..240)], end)
        .prop_map(|(cells, end)| if end.is_empty() { String::new() } else { cells.concat() + end })
}

fn new_size() -> impl Strategy<Value = (usize, usize)> {
    prop_oneof![
        2 => (2..=MAX_COLS, 1..=MAX_ROWS),
        1 => select(vec![(53, 12), (53, 13), (53, 14), (45, 11), (45, 9), (80, 24)]),
    ]
}

/// The lines of the scrollback and the screen, joined where they wrap, without the blanks at
/// their ends and the empty lines at the end.
fn lines(t: &Term) -> Vec<String> {
    let mut out = vec![String::new()];
    for v in 0..t.total_vrows() {
        let row = t.vrow(v).unwrap();
        let line = out.last_mut().unwrap();
        row.cells[..row.text_len(None)].iter().for_each(|c| t.push_text(line, c));
        if !row.wrapped {
            line.truncate(line.trim_end_matches(' ').len());
            out.push(String::new());
        }
    }
    let used = out.iter().rposition(|l| !l.is_empty()).map_or(0, |n| n + 1);
    out.truncate(used);
    out
}

/// The line of the cursor, and the text before the cursor in it.
fn cursor_text(t: &Term) -> (usize, String) {
    let at = t.sb_count() + t.cy;
    let wrapped = |v: usize| t.vrow(v).unwrap().wrapped;
    let first = (0..at).rev().take_while(|&v| wrapped(v)).last().unwrap_or(at);
    let mut out = String::new();
    for v in first..=at {
        let row = t.vrow(v).unwrap();
        let end = if v < at { row.text_len(None) } else { t.cx + usize::from(t.wrap_pending()) };
        // The padding is not text for the cursor on it, too.
        let text = row.cells[..end].iter().filter(|c| c.comb != term::PADDING);
        text.for_each(|c| t.push_text(&mut out, c));
    }
    ((0..first).filter(|&v| !wrapped(v)).count(), out)
}

/// What each row holds, without the blank ones at the end, and the cursor.
fn rows(t: &Term) -> String {
    let mut rows: Vec<String> = (0..t.total_vrows())
        .map(|v| {
            let row = t.vrow(v).unwrap();
            let cell = |c: &term::Cell| {
                let mut out = String::new();
                t.push_text(&mut out, c);
                let fg = if c.ch == ' ' as u32 { CSPEC_DEF_FG } else { c.fg };
                format!("{out}{fg:x},{:x},{:x},{}", c.bg, c.attr, c.comb == term::PADDING)
            };
            let cells: String = row.cells[..row.text_len(None)].iter().map(cell).collect();
            format!("{}{cells}", if row.wrapped { "+" } else { "" })
        })
        .collect();
    let used = rows.iter().rposition(|r| !r.is_empty()).map_or(0, |n| n + 1);
    rows.truncate(used);
    format!("{} {} {}\n{}", t.sb_count() + t.cy, t.cx, t.wrap_pending(), rows.join("\n"))
}

fn whole(t: &Term) -> Result<(), TestCaseError> {
    inside(t)?;
    let pairs = wide_pairs(t);
    prop_assert!(pairs.is_ok(), "{pairs:?}\n{}", snapshot(t));
    for v in 0..t.total_vrows() {
        prop_assert_eq!(t.vrow(v).unwrap().cells.len(), t.cols);
    }
    let mut hidden = t.grid[..t.rows].iter().flat_map(|r| &r[t.cols..]);
    prop_assert!(hidden.all(|c| screen::erased(c, c.bg)), "text past the width");
    Ok(())
}

proptest! {
    #![proptest_config(config(250))]

    /// No resize changes the text or moves the cursor off its character.
    #[test]
    fn resizes_keep_the_text_and_the_cursor(
        size in new_size(),
        text in vec(text_line(), 1..30),
        cursor in proptest::option::of((1usize..25, 1usize..81)),
        sizes in vec(new_size(), 1..6),
    ) {
        let mut t = Term::new(size.0, size.1);
        t.feed(text.join("\r\n").as_bytes());
        let mut want: Vec<String> = text
            .iter()
            .map(|l| l.replace("\x1b[31m", "").replace("\x1b[1;32m", "").replace("\x1b[0m", ""))
            .collect();
        want.truncate(want.iter().rposition(|l| !l.is_empty()).map_or(0, |n| n + 1));
        prop_assert_eq!(&lines(&t), &want);
        if let Some((row, col)) = cursor {
            t.feed(format!("\x1b[{row};{col}H").as_bytes());
        }
        let at = cursor_text(&t);
        for (cols, rows) in sizes {
            t.resize(cols, rows);
            whole(&t)?;
            if t.sb_count() == SB_CAP {
                break;
            }
            // What is below the cursor is lost when it does not fit.
            let kept = if cursor.is_none() { want.len() } else { want.len().min(at.0) };
            let now = lines(&t);
            let same = (0..kept).all(|n| want[n] == now.get(n).map_or("", |l| l));
            prop_assert!(same, "{cols}x{rows}: {now:?}, not {want:?}");
            prop_assert_eq!(cursor_text(&t), at.clone(), "{}x{}\n{}", cols, rows, snapshot(&t));
        }
    }

    /// The rows are those that the program would have got at the new width.
    #[test]
    fn a_resize_gives_the_rows_of_the_new_width(
        a in new_size(),
        b in new_size(),
        text in vec(text_line(), 1..20),
    ) {
        let text = text.join("\r\n");
        let (mut resized, mut fed) = (Term::new(a.0, a.1), Term::new(b.0, b.1));
        resized.feed(text.as_bytes());
        resized.resize(b.0, b.1);
        fed.feed(text.as_bytes());
        if resized.sb_base_abs + fed.sb_base_abs == 0 {
            prop_assert_eq!(rows(&resized), rows(&fed));
        }
    }

    /// OSC 133: a command has the same input and output at every width.
    #[test]
    fn resizes_keep_the_text_of_the_commands(
        size in new_size(),
        cmds in vec((text_line(), vec(text_line(), 0..6), any::<bool>()), 1..8),
        sizes in vec(new_size(), 1..5),
    ) {
        let mut t = Term::new(size.0, size.1);
        for (input, output, line_end) in &cmds {
            t.feed(format!("\x1b]133;A\x07$ \x1b]133;B\x07{input}\r\n\x1b]133;C\x07").as_bytes());
            t.feed(output.join("\r\n").as_bytes());
            t.feed(if *line_end { b"\r\n\x1b]133;D;0\x07" } else { b"\x1b]133;D;0\x07" });
        }
        t.feed(b"\x1b]133;A\x07$ and the next prompt, which can wrap too");
        let text = |t: &Term| -> Vec<(i32, Option<String>, Option<String>)> {
            let trim = |s: Option<String>| {
                s.map(|s| s.lines().map(|l| l.trim_end().to_string() + "\n").collect::<String>())
            };
            let done = t.cmds.iter().filter(|b| b.has_output);
            done.map(|b| {
                let input = t.extract_clean_span(b.input_abs, b.output_abs - 1, b.input_col, None, None);
                (b.id, trim(input), trim(t.extract_clean_span(b.output_abs, b.end_abs, 0, b.end_col, None)))
            })
            .collect()
        };
        let want = text(&t);
        for (cols, rows) in sizes {
            t.resize(cols, rows);
            if t.sb_base_abs > 0 {
                break;
            }
            prop_assert_eq!(text(&t), want.clone(), "{}x{}\n{}", cols, rows, snapshot(&t));
            for b in &t.cmds {
                let row = t.vrow((b.prompt_abs - t.sb_base_abs) as usize).unwrap();
                prop_assert!(row.marks & term::MARK_PROMPT != 0 && row.cmd_id > 0);
            }
        }
    }
}

proptest! {
    #![proptest_config(config(400))]

    /// OSC 133 B: the command is what is typed after the prompt, and nothing of the prompt. Every
    /// second prompt fills its last row, and the size can change before the first key.
    #[test]
    fn a_command_starts_after_any_prompt(
        size in new_size(),
        above in 0usize..30,
        (prompt, full) in (1usize..165, any::<bool>()),
        sizes in vec(new_size(), 0..3),
        command in text_line(),
    ) {
        let mut t = Term::new(size.0, size.1);
        t.feed("old\r\n".repeat(above).as_bytes());
        let prompt = "$".repeat(if full { size.0 * (1 + prompt % 2) } else { prompt });
        t.feed(format!("\x1b]133;A\x07{prompt}\x1b]133;B\x07").as_bytes());
        for (cols, rows) in sizes {
            t.resize(cols, rows);
        }
        t.feed(format!("{command}\x1b[m\r\n\x1b]133;C\x07out\r\n\x1b]133;D;0\x07").as_bytes());
        let typed = ["\x1b[31m", "\x1b[1;32m", "\x1b[0m"].iter().fold(command, |c, sgr| c.replace(sgr, ""));
        let b = &t.cmds[0];
        prop_assert_eq!(b.command_text.as_deref(), Some(typed.trim()), "{}", snapshot(&t));
        let out = t.extract_clean_span(b.output_abs, b.end_abs, 0, b.end_col, None);
        prop_assert_eq!(out.as_deref(), Some("out\n"));
    }
}

/// Characters, whole or cut off, and bytes that are not UTF-8. No controls.
fn broken_text() -> impl Strategy<Value = Bytes> {
    let edges = select(vec![
        &b"\xc0\xaf"[..],
        b"\xc1\xbf",
        b"\xe0\x9f\xbf",
        b"\xe0\xa0\x80",
        b"\xed\x9f\xbf",
        b"\xed\xa0\x80",
        b"\xf0\x8f\xbf\xbf",
        b"\xf0\x90\x80\x80",
        b"\xf4\x8f\xbf\xbf",
        b"\xf4\x90\x80\x80",
        b"\xf5\x80\x80\x80",
    ]);
    let whole = any::<char>().prop_filter("a control", |c| !c.is_ascii_control());
    let part = prop_oneof![
        3 => (whole, 1usize..=4).prop_map(|(c, n)| {
            let s = c.to_string().into_bytes();
            s[..n.min(s.len())].to_vec()
        }),
        1 => edges.prop_map(<[u8]>::to_vec),
        2 => prop_oneof![b' '..=b'~', 0x80..=0xffu8].prop_map(|b| vec![b]),
    ];
    vec(part, 1..200).prop_map(|p| p.concat())
}

proptest! {
    #![proptest_config(config(400))]

    /// Bytes that are not UTF-8 show as U+FFFD, one for each maximal part of a character, as
    /// the Unicode core specification 3.9 advises and the standard library does it.
    #[test]
    fn broken_utf8_reads_as_in_the_standard_library(bytes in broken_text(), cut in 0usize..800) {
        // Characters without a width have no cell. Spaces are left out: there is one in the
        // last column where a wide character did not fit.
        let shown = |c: &char| !c.is_whitespace() && UnicodeWidthChar::width(*c).is_some_and(|w| w > 0);
        // A letter ends a character that is cut off at the end.
        let bytes = [&bytes[..], b"."].concat();
        let want: String = String::from_utf8_lossy(&bytes).chars().filter(shown).collect();
        // `cut` falls on every kind of byte. The second screen gets one byte at a time.
        let (a, b) = bytes.split_at(cut.min(bytes.len()));
        for reads in [vec![a, b], bytes.chunks(1).collect()] {
            let mut t = Term::new(80, 24);
            reads.iter().for_each(|r| t.feed(r));
            prop_assert_eq!(t.sb_count(), 0);
            let got: String = (0..t.rows).map(|r| screen::text(&t, r)).collect();
            prop_assert_eq!(got.replace(char::is_whitespace, ""), &want[..], "{}", snapshot(&t));
        }
    }
}

// Hostile input.

/// Feeds 8 MiB in reads of 4 KiB, as the PTY gives them.
fn flood(start: &[u8], fill: &[u8]) -> (Term, Duration) {
    let mut t = Term::new(53, 12);
    let chunk: Bytes = fill.iter().copied().cycle().take(4096).collect();
    let started = Instant::now();
    t.feed(start);
    for _ in 0..2048 {
        t.feed(&chunk);
    }
    (t, started.elapsed())
}

/// Debug builds on a busy runner are slow; a release build needs a small part of this.
const SOON: Duration = Duration::from_secs(1);

/// A string that is never closed takes a fixed amount of memory. Only a kitty picture may be
/// large, up to the limit in `gfx.rs`.
#[test]
fn unclosed_strings_use_bounded_memory() {
    for (start, limit) in [
        (&b"\x1b]0;"[..], 4096),
        (b"\x1b]52;c;", 4096),
        (b"\x1b]8;;", 4096),
        (b"\x1bPq", 4096),
        (b"\x1bPq\"1;1;4096;1024#1", 4096),
        (b"\x1bP+q", 4096),
        (b"\x1bPz", 4096),
        (b"\x1b^", 4096),
        (b"\x1bX", 4096),
        (b"\x1b_G", gfx::MAX_DATA),
        (b"\x1b_x", gfx::MAX_DATA),
        (b"\x1b[", 4096),
    ] {
        let fill = if start == b"\x1b[" { &b"1;"[..] } else { b"~4B1" };
        let (mut t, took) = flood(start, fill);
        let name = String::from_utf8_lossy(start).into_owned();
        assert!(t.held_bytes() <= limit, "{name:?} holds {} bytes", t.held_bytes());
        assert!(took < SOON, "{name:?} took {took:?}");
        // CSI ends at its first letter, the others at ST.
        t.feed(b"m\x1b\\\x1b[2J\x1b[Hok");
        assert_eq!(screen::text(&t, 0), "ok", "{name:?}");
    }
}

/// Counts far past the screen stop at its edge at once.
#[test]
fn huge_counts_finish_at_once() {
    let started = Instant::now();
    for (cols, rows) in [(53, 12), (80, 24)] {
        for end in "@ABCDEFGHIJKLMPSTXZ`abdefgr".chars() {
            for n in ["9999999", "2147483647", "4294967295", "99999999999999999999"] {
                let mut t = Term::new(cols, rows);
                t.feed(format!("text\x1b[3;5H\x1b[{n}{end}\x1b[{n};{n}{end}").as_bytes());
                // SU and DL save the rows they move off the screen: one screen each time.
                assert!(t.cx < cols && t.cy < rows && t.sb_count() <= 2 * rows, "{n}{end}");
            }
        }
    }
    assert!(started.elapsed() < SOON, "{:?}", started.elapsed());
}

/// Queries give more bytes than they take. One read must still give a limited reply.
#[test]
fn replies_grow_with_the_input_only() {
    let mut t = Term::new(53, 12);
    let flood = b"\x1b[6n\x1b[c\x1b[>c\x1b[14t\x1b[18t\x1b]4;1;?\x07\x1b[>q".repeat(100);
    t.feed(&flood);
    assert!(t.replies.len() < flood.len() * 8, "{} for {}", t.replies.len(), flood.len());
}

// Against termelon-vt.

#[derive(Clone, Debug, PartialEq)]
struct Seen {
    ch: char,
    marks: String,
    wide: bool,
    fg: u16,
    bg: u16,
    attr: u16,
}

/// The attributes both emulators have, on screens of the same size.
const SHARED: u16 = ATTR_BOLD
    | ATTR_DIM
    | ATTR_ITALIC
    | ATTR_ULINE
    | ATTR_REV
    | ATTR_INVIS
    | ATTR_STRIKE
    | ATTR_OVERLINE;

fn colour(c: Color, default: u16) -> u16 {
    match c {
        Color::Default => default,
        Color::Indexed(n) => cspec_idx(n),
        Color::Rgb(r, g, b) => cspec_rgb(r, g, b),
        named => cspec_idx(named.named_index().expect("a palette name")),
    }
}

fn ours(t: &Term, r: usize, c: usize) -> Seen {
    let cell = &t.grid[r][c];
    let ch = char::from_u32(cell.ch).unwrap_or('\u{FFFD}');
    let fg = if ch == ' ' { CSPEC_DEF_FG } else { cell.fg };
    let marks = t.marks.get(cell.comb).iter().filter_map(|&m| char::from_u32(m)).collect();
    let wide = cell.attr & ATTR_WIDE != 0;
    Seen { ch, marks, wide, fg, bg: cell.bg, attr: cell.attr & SHARED }
}

fn theirs(e: &Emulator, r: usize, c: usize) -> Seen {
    let cell = e.cell(c as u16, r as u16).expect("inside the screen");
    let s = cell.style();
    let mut text = cell.text().chars();
    let ch = text.next().unwrap_or(' ');
    let attr = [
        (s.bold, ATTR_BOLD),
        (s.dim, ATTR_DIM),
        (s.italic, ATTR_ITALIC),
        (s.underline != Underline::None, ATTR_ULINE),
        (s.reverse, ATTR_REV),
        (s.hidden, ATTR_INVIS),
        (s.strike, ATTR_STRIKE),
        (s.overline, ATTR_OVERLINE),
    ];
    Seen {
        ch,
        // It has no limit.
        marks: text.take(marks::MARKS_MAX).collect(),
        wide: cell.width() == 2,
        fg: if ch == ' ' { CSPEC_DEF_FG } else { colour(s.fg, CSPEC_DEF_FG) },
        bg: colour(s.bg, CSPEC_DEF_BG),
        attr: attr.iter().filter(|(on, _)| *on).map(|(_, bit)| bit).sum(),
    }
}

/// The first difference between the two screens or their replies, if there is one.
fn difference(t: &Term, e: &Emulator) -> Option<String> {
    let c = e.cursor();
    let (us, them) = ((t.cx, t.cy, t.wrap_pending()), (c.x as usize, c.y as usize, c.pending_wrap));
    if us != them {
        return Some(format!("cursor: ours {us:?}, theirs {them:?}"));
    }
    if t.replies != e.output() {
        let (us, them) = (t.replies.escape_ascii(), e.output().escape_ascii());
        return Some(format!("replies: ours {us}, theirs {them}"));
    }
    (0..t.rows).flat_map(|r| (0..t.cols).map(move |c| (r, c))).find_map(|(r, c)| {
        let (us, them) = (ours(t, r, c), theirs(e, r, c));
        (us != them).then(|| format!("row {r} col {c}: ours {us:?}, theirs {them:?}"))
    })
}

/// One sequence for both emulators. ICH, DCH and ECH are missing, because termelon-vt does
/// not have them. The probes and esctest2 cover those.
#[derive(Clone, Debug)]
enum Op {
    Text(String),
    Control(&'static str),
    Csi(char, Vec<u32>),
}

impl Op {
    fn bytes(&self) -> Bytes {
        match self {
            Op::Text(s) => s.clone().into_bytes(),
            Op::Control(s) => s.as_bytes().to_vec(),
            Op::Csi(end, p) => {
                let p: Vec<String> = p.iter().map(u32::to_string).collect();
                format!("\x1b[{}{end}", p.join(";")).into_bytes()
            }
        }
    }
}

fn op() -> impl Strategy<Value = Op> {
    let glyph = select("abcXYZ019 ~|é中文한😀│\u{301}\u{323}".chars().collect::<Vec<_>>());
    let count = prop_oneof![6 => 0u32..8, 1 => select(vec![53, 80, 999, 65535])];
    let place = (0u32..26, 0u32..84);
    let sgr = select(vec![
        vec![0],
        vec![1],
        vec![2],
        vec![3],
        vec![4],
        vec![7],
        vec![9],
        vec![21],
        vec![22],
        vec![24],
        vec![27],
        vec![31],
        vec![94],
        vec![39],
        vec![42],
        vec![103],
        vec![49],
        vec![38, 5, 200],
        vec![48, 2, 10, 200, 30],
        vec![1, 33, 44],
    ]);
    prop_oneof![
        8 => vec(glyph, 1..90).prop_map(|s| Op::Text(s.into_iter().collect())),
        4 => select(vec!["\r", "\n", "\r\n", "\x08", "\t", "\x0b", "\x1bD", "\x1bE", "\x1bM"])
            .prop_map(Op::Control),
        1 => select(vec!["\x1b[?7l", "\x1b[?7h", "\x1b7", "\x1b8", "\x1bc"]).prop_map(Op::Control),
        1 => select(vec!["\x1b[?6l", "\x1b[?6h", "\x1b[?6h"]).prop_map(Op::Control),
        5 => (select("ABCDEFGd".chars().collect::<Vec<_>>()), count.clone())
            .prop_map(|(end, n)| Op::Csi(end, vec![n])),
        4 => place.prop_map(|(r, c)| Op::Csi('H', vec![r, c])),
        5 => (select("LMST".chars().collect::<Vec<_>>()), count)
            .prop_map(|(end, n)| Op::Csi(end, vec![n])),
        3 => (select(vec!['J', 'K']), 0u32..3).prop_map(|(end, n)| Op::Csi(end, vec![n])),
        1 => (0u32..14, 0u32..26).prop_map(|(top, bottom)| Op::Csi('r', vec![top, bottom])),
        4 => sgr.prop_map(|p| Op::Csi('m', p)),
        1 => (5u32..7).prop_map(|n| Op::Csi('n', vec![n])),
    ]
}

/// The wide characters that `op` picks from.
fn is_wide(s: &str) -> bool {
    s.contains(['中', '文', '한', '😀'])
}

/// Steps where termelon-vt 0.1.1 does not do what the sources in `spec_probes.rs` say. Each one
/// names the sequence, the source, and what cz-term does.
fn oracle_is_wrong(op: &Op, t: &Term) -> bool {
    let soft_wrapped = t.cy > 0 && t.row_wrapped[t.cy - 1];
    match op {
        // `CSI K` with the LCF set. It erases the last column, as xterm (`ClearRight`) does. In
        // VTE (`clear_to_eol`) and kitty the cursor is past that column, so nothing is erased.
        // cz-term does that on purpose: `EL 0` after a full row must not take its last character.
        Op::Csi('K', p) if p[0] == 0 => t.wrap_pending(),
        // `CSI 1 K`, `CSI 2 K`, `CSI 1 J` and `CSI 2 J` with the LCF set. It keeps the LCF. STD-070
        // resets it on every EL and ED, and so does xterm (`ClearInLine2`, `ClearScreen`).
        Op::Csi('J' | 'K', p) if p[0] != 0 => t.wrap_pending(),
        // `CSI ? 7 l` with the LCF set. It keeps the LCF, as xterm does. STD-070 has DECRST DECAWM
        // in the list of what resets it, and wraptest checks that.
        Op::Control("\x1b[?7l") => t.wrap_pending(),
        // `CSI ? 6 h ESC 7 CSI Pt ; Pb r ESC 8` with the saved row outside the new margins. It
        // goes to that row. VT510, DECOM: "The cursor cannot move outside of the margins."
        Op::Control("\x1b8") => {
            let ((top, bottom), (row, origin)) = (t.margins(), t.saved_row());
            origin && !(top..=bottom).contains(&row)
        }
        // A combining mark in the first column (`CSI G U+0301`) of a row that the row above goes on
        // in. It drops the mark. VTE (`insert_char`) joins it to the last character above.
        Op::Text(s) if s.starts_with(['\u{301}', '\u{323}']) => {
            t.cx == 0 && !t.wrap_pending() && soft_wrapped
        }
        // A wide character in the last column (`CSI 1 m CSI 53 G U+4E2D`), which wraps. The column
        // it leaves gets the style of the pen there, and only its colours in cz-term. No standard
        // says what goes there: xterm and VTE leave what was in it, and kitty too.
        Op::Text(s) if is_wide(s) && t.cx + 1 == t.cols && !t.wrap_pending() => {
            t.pen_attr() & SHARED != 0
        }
        _ => false,
    }
}

/// Each skip above is for a real difference: these are its sequences, and the two emulators do
/// not agree after them. One that agrees here has no reason to be skipped any more.
#[test]
fn the_oracle_differs_in_every_skipped_case() {
    let full = "x".repeat(53);
    for (before, op, after) in [
        (full.clone(), Op::Csi('K', vec![0]), ""),
        (full.clone(), Op::Csi('K', vec![1]), ""),
        (full.clone(), Op::Csi('K', vec![2]), ""),
        (full.clone(), Op::Csi('J', vec![1]), ""),
        (full.clone(), Op::Csi('J', vec![2]), ""),
        (full.clone(), Op::Control("\x1b[?7l"), ""),
        // The LCF decides where the next character goes.
        (full.clone(), Op::Control("\x1b[?7l"), "\x1b[?7hy"),
        ("\x1b[?6h\x1b7\x1b[4;9r".into(), Op::Control("\x1b8"), ""),
        ("\x1b[?6h\x1b[9;1H\x1b7\x1b[4;6r".into(), Op::Control("\x1b8"), ""),
        (format!("{full}y\r"), Op::Text("\u{301}".into()), ""),
        ("\x1b[1m\x1b[53G".into(), Op::Text("中".into()), ""),
    ] {
        let mut t = Term::new(53, 12);
        let mut e = Emulator::with_profile(Profile::xterm(), 53, 12);
        t.feed(before.as_bytes());
        e.feed(before.as_bytes()).unwrap();
        assert_eq!(difference(&t, &e), None, "before {op:?}");
        assert!(oracle_is_wrong(&op, &t), "{op:?} after {before:?} is not skipped");
        for bytes in [&op.bytes()[..], after.as_bytes()] {
            t.feed(bytes);
            e.feed(bytes).unwrap();
        }
        assert!(difference(&t, &e).is_some(), "no difference: {op:?} after {before:?}");
    }
}

/// Text goes in one character at a time, so that `oracle_is_wrong` sees each cursor position.
fn single(op: &Op) -> Vec<Op> {
    match op {
        Op::Text(s) => s.chars().map(|c| Op::Text(c.to_string())).collect(),
        _ => vec![op.clone()],
    }
}

/// Runs the steps in both emulators and compares them after each one.
fn compare(profile: Profile, (cols, rows): (usize, usize), ops: &[Op]) -> Result<(), String> {
    let mut t = Term::new(cols, rows);
    let mut e = Emulator::with_profile(profile, cols as u16, rows as u16);
    e.set_record_events(false);
    for op in ops {
        let before = snapshot(&t);
        for step in single(op) {
            if oracle_is_wrong(&step, &t) {
                continue;
            }
            t.feed(&step.bytes());
            // It fails on a sequence it does not have, so `op` can pick only what both know.
            e.feed(&step.bytes()).map_err(|e| e.to_string())?;
        }
        if let Some(d) = difference(&t, &e) {
            return Err(format!("after {op:?}: {d}\nbefore: {before}after: {}", snapshot(&t)));
        }
    }
    Ok(())
}

fn sizes() -> impl Strategy<Value = (usize, usize)> {
    select(vec![(53, 12), (80, 24)])
}

proptest! {
    #![proptest_config(config(600))]

    #[test]
    fn no_step_differs_from_xterm(size in sizes(), ops in vec(op(), 1..50)) {
        compare(Profile::xterm(), size, &ops).map_err(TestCaseError::fail)?;
    }

    #[test]
    fn the_screen_is_the_same_as_in_kitty(size in sizes(), ops in vec(op(), 1..50)) {
        compare(Profile::kitty(), size, &ops).map_err(TestCaseError::fail)?;
    }
}
