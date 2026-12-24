//! What the standards say a terminal does, checked on the grids of the CardputerZero.
//!
//! Sources, by the names the tests use:
//! - ECMA-48, 5th edition: the control functions.
//! - ECMA-35: escape sequences with intermediate bytes.
//! - STD-070: DEC STD-070, Video Systems Reference Manual. Its Last Column Flag (LCF) is
//!   `wrap_pending` here. The operations that reset it are listed in section 5, and in the
//!   README of <https://github.com/mattiase/wraptest>.
//! - VT510: the VT510 Video Terminal Programmer Information.
//! - ctlseqs: XTerm Control Sequences.
//! - UAX #11, UAX #29 and the Unicode core specification: widths, clusters and UTF-8.
//! - terminfo: the `xterm-256color` entry. The terminal sets `$TERM` to it, so programs use
//!   what it lists.
//!
//! All of them pass. A test for a bug that is not fixed yet states what the standard asks for
//! and gets `#[ignore = "BUG(area): cause"]`. Fix the bug, then remove the attribute; do not
//! change the assertion.

include!("support/crate_root.rs");
#[allow(dead_code)]
#[path = "support/screen.rs"]
mod screen;

use prefs::{calc_geom, Font};
use screen::{blank, ch, cursor, erased, snapshot, text, wide_pairs};
use term::{
    cspec_idx, CmdState, Term, ATTR_BOLD, ATTR_REV, ATTR_SPACER, ATTR_WIDE, CSPEC_DEF_FG,
    MARK_INPUT, MARK_OUTPUT, MARK_PROMPT, SB_CAP,
};

/// Every grid the fonts and bars give, from 45x9 to 80x24.
fn presets() -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for font in (0..prefs::FONT_COUNT).map(Font::from_index) {
        for (top, bottom) in [(false, false), (false, true), (true, true)] {
            let g = calc_geom(font, top, bottom);
            out.push((g.cols, g.rows));
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// `abc…` across a whole row.
fn line(cols: usize) -> String {
    ('a'..='z').cycle().take(cols).collect()
}

fn last(cols: usize) -> char {
    line(cols).chars().last().unwrap()
}

/// Every row full of `=`, then row 1 full of letters, so the cursor is in the last column
/// of row 1 with a wrap pending.
fn at_margin(cols: usize, rows: usize) -> Term {
    let mut t = Term::new(cols, rows);
    for r in 1..=rows {
        t.feed(format!("\x1b[{r};1H{}", "=".repeat(cols)).as_bytes());
    }
    t.feed(format!("\x1b[2;1H{}", line(cols)).as_bytes());
    assert_eq!(cursor(&t), (cols - 1, 1, true), "a full row leaves a wrap pending");
    t
}

fn on_every_grid(check: impl Fn(usize, usize)) {
    for (cols, rows) in presets() {
        check(cols, rows);
    }
}

/// Feeds `op` at the margin of every grid, checks the screen, then checks that `Z` goes to
/// the last column and not to the next row: `op` ended the pending wrap in place.
fn resets_wrap_in_place(op: &str, check: impl Fn(&Term, usize, usize)) {
    on_every_grid(|cols, rows| {
        let mut t = at_margin(cols, rows);
        t.feed(op.as_bytes());
        check(&t, cols, rows);
        assert_eq!(cursor(&t), (cols - 1, 1, false), "{op:?}\n{}", snapshot(&t));
        t.feed(b"Z");
        assert_eq!(ch(&t, 1, cols - 1), 'Z', "{op:?}\n{}", snapshot(&t));
        assert_eq!(cursor(&t), (cols - 1, 1, true));
    });
}

/// Feeds `op` at the margin of every grid and checks that nothing at all changed, and that
/// `Z` still wraps.
fn changes_nothing(op: &str) {
    on_every_grid(|cols, rows| {
        let mut t = at_margin(cols, rows);
        let before = snapshot(&t);
        t.feed(op.as_bytes());
        assert_eq!(snapshot(&t), before, "{op:?}");
        t.feed(b"Z");
        assert_eq!((ch(&t, 1, cols - 1), ch(&t, 2, 0)), (last(cols), 'Z'), "{op:?}");
    });
}

#[test]
fn the_presets_are_the_grids_the_screen_can_have() {
    let all = presets();
    for size in [(53, 12), (53, 13), (53, 14), (53, 15), (45, 11), (80, 24)] {
        assert!(all.contains(&size), "{size:?} not in {all:?}");
    }
}

// The pending wrap: erasing.

/// EL 0 with a wrap pending does nothing.
///
/// STD-070 and xterm erase the last column and reset the LCF. VTE and kitty do not: GNU
/// grep sends EL 0 after each colour change (<https://bugzilla.gnome.org/show_bug.cgi?id=740789>),
/// and TUIs end a line with it, so each row that is exactly full would lose its last
/// character. With 45 or 53 columns that is common, so this terminal follows VTE and kitty.
#[test]
fn el0_with_a_wrap_pending_does_nothing() {
    changes_nothing("\x1b[K");
    changes_nothing("\x1b[0K");
}

/// ECMA-48 8.3.41: EL 0 without a wrap pending does erase the last column.
#[test]
fn el0_in_the_last_column_erases_it() {
    on_every_grid(|cols, rows| {
        let mut t = at_margin(cols, rows);
        t.feed(format!("\x1b[2;{cols}H\x1b[K").as_bytes());
        assert_eq!(text(&t, 1), line(cols - 1));
        assert_eq!(cursor(&t), (cols - 1, 1, false));
    });
}

/// ECMA-48 8.3.41: EL 1 erases up to and with the cursor. STD-070: EL resets the LCF.
#[test]
fn el1_erases_the_row_and_resets_the_wrap() {
    resets_wrap_in_place("\x1b[1K", |t, cols, _| {
        assert!(blank(t, 1, 0, cols));
        assert_eq!((text(t, 0), text(t, 2)), ("=".repeat(cols), "=".repeat(cols)));
    });
}

/// ECMA-48 8.3.41: EL 2 erases the row. STD-070: EL resets the LCF.
#[test]
fn el2_erases_the_row_and_resets_the_wrap() {
    resets_wrap_in_place("\x1b[2K", |t, cols, _| {
        assert!(blank(t, 1, 0, cols));
        assert_eq!((text(t, 0), text(t, 2)), ("=".repeat(cols), "=".repeat(cols)));
    });
}

/// ECMA-48 8.3.41 defines 0, 1 and 2. A value that is not defined does nothing.
#[test]
fn el_with_an_unknown_value_does_nothing() {
    changes_nothing("\x1b[99K");
    changes_nothing("\x1b[3K");
}

/// ECMA-48 8.3.39: ED 0 erases from the cursor on. STD-070: ED resets the LCF. xterm and
/// VTE do both. kitty erases only the rows below, as for EL 0.
#[test]
fn ed0_erases_from_the_last_column_and_resets_the_wrap() {
    resets_wrap_in_place("\x1b[J", |t, cols, rows| {
        assert_eq!((text(t, 0), text(t, 1)), ("=".repeat(cols), line(cols - 1)));
        assert!((2..rows).all(|r| blank(t, r, 0, cols)));
    });
}

/// ECMA-48 8.3.39 and STD-070, as for ED 0.
#[test]
fn ed1_erases_up_to_the_cursor_and_resets_the_wrap() {
    resets_wrap_in_place("\x1b[1J", |t, cols, rows| {
        assert!((0..=1).all(|r| blank(t, r, 0, cols)));
        assert!((2..rows).all(|r| text(t, r) == "=".repeat(cols)));
    });
}

/// ECMA-48 8.3.39 and STD-070, as for ED 0. The cursor stays.
#[test]
fn ed2_erases_the_screen_and_resets_the_wrap() {
    resets_wrap_in_place("\x1b[2J", |t, cols, rows| {
        assert!((0..rows).all(|r| blank(t, r, 0, cols)));
    });
}

/// ctlseqs: ED 3 erases the saved lines. It touches neither the screen nor the wrap.
#[test]
fn ed3_erases_only_the_scrollback() {
    on_every_grid(|cols, rows| {
        let mut t = Term::new(cols, rows);
        t.feed("x\r\n".repeat(rows + 5).as_bytes());
        t.feed(line(cols).as_bytes());
        assert!(t.sb_count() > 0);
        let before = snapshot(&t);
        t.feed(b"\x1b[3J");
        assert_eq!((t.sb_count(), snapshot(&t)), (0, before));
    });
    changes_nothing("\x1b[3J");
}

/// ctlseqs: ED 3 erases the saved lines, and the alternate screen has none.
#[test]
fn ed3_leaves_the_alternate_screen_alone() {
    let mut t = Term::new(53, 12);
    t.feed(b"\x1b[?1049hkeep\x1b[3J");
    assert_eq!(text(&t, 0), "keep");
}

/// xterm (`do_erase_display`) and VTE (`drop_scrollback`): the saved lines go also when the
/// alternate screen shows.
#[test]
fn ed3_on_the_alternate_screen_erases_the_saved_lines() {
    let mut t = Term::new(53, 12);
    t.feed("x\r\n".repeat(20).as_bytes());
    t.feed(b"\x1b[?1049h\x1b[3J\x1b[?1049l");
    assert_eq!((t.sb_count(), text(&t, 0)), (0, "x".into()));
}

/// ECMA-48 8.3.39 defines 0, 1 and 2, and ctlseqs adds 3. Other values do nothing.
#[test]
fn ed_with_an_unknown_value_does_nothing() {
    changes_nothing("\x1b[99J");
}

/// ECMA-48 8.3.38: ECH erases from the cursor on. STD-070: ECH resets the LCF.
#[test]
fn ech_erases_the_last_column_and_resets_the_wrap() {
    resets_wrap_in_place("\x1b[X", |t, cols, _| assert_eq!(text(t, 1), line(cols - 1)));
}

/// ECMA-48 8.3.26: DCH takes out the character at the cursor. STD-070: DCH resets the LCF.
#[test]
fn dch_deletes_the_last_column_and_resets_the_wrap() {
    resets_wrap_in_place("\x1b[P", |t, cols, _| assert_eq!(text(t, 1), line(cols - 1)));
}

/// ECMA-48 8.3.64: ICH puts a blank at the cursor. STD-070: ICH resets the LCF.
#[test]
fn ich_blanks_the_last_column_and_resets_the_wrap() {
    resets_wrap_in_place("\x1b[@", |t, cols, _| assert_eq!(text(t, 1), line(cols - 1)));
}

// The pending wrap: moving.

/// STD-070: BS and CUB reset the LCF and move left from the last column.
#[test]
fn bs_and_cub_move_left_from_the_last_column() {
    for op in ["\x08", "\x1b[D", "\x1b[?45l\x08", "\x1b[?45l\x1b[D"] {
        on_every_grid(|cols, rows| {
            let mut t = at_margin(cols, rows);
            t.feed(op.as_bytes());
            assert_eq!(cursor(&t), (cols - 2, 1, false), "{op:?}");
            t.feed(b"Z");
            assert_eq!((ch(&t, 1, cols - 2), ch(&t, 1, cols - 1)), ('Z', last(cols)));
        });
    }
}

/// ctlseqs mode 45, reverse wrap: a step back from a pending wrap stays in the last
/// column. esctest2 has the same rule in `test_BS_ReverseWrapStartingInDoWrapPosition`.
#[test]
fn reverse_wrap_steps_back_onto_the_last_column() {
    resets_wrap_in_place("\x1b[?45h\x08", |_, _, _| {});
    resets_wrap_in_place("\x1b[?45h\x1b[D", |_, _, _| {});
}

/// ctlseqs mode 45: at the left edge of a wrapped line, BS goes back to the row above.
#[test]
fn reverse_wrap_goes_back_over_a_soft_wrap() {
    on_every_grid(|cols, rows| {
        let mut t = Term::new(cols, rows);
        t.feed(format!("\x1b[?45h{}Q\x08\x08", line(cols)).as_bytes());
        assert_eq!((t.cx, t.cy), (cols - 1, 0));
    });
}

/// ctlseqs mode 45: "reverse-wraparound mode", within the line only since xterm patch 383. It
/// stops where the line starts, needs autowrap, and works on the alternate screen too.
#[test]
fn reverse_wrap_stays_in_the_line() {
    let long = line(53 * 2 + 5);
    for (op, to) in [
        // The cursor is 5 columns into the third row of the line, which starts on row 2.
        ("\x1b[6D", (52, 2)),
        ("\x1b[58D", (0, 2)),
        ("\x1b[59D", (52, 1)),
        ("\x1b[2147483647D", (0, 1)),
        ("\x1b[?7l\x1b[99D", (0, 3)),
        ("\x1b[?45l\x1b[99D", (0, 3)),
        ("\x1b[!p\x1b[99D", (0, 3)),
        // Origin mode keeps the cursor inside the margins.
        ("\x1b[3;9r\x1b[?6h\x1b[2;1H\x1b[99D", (0, 2)),
    ] {
        for screen in ["", "\x1b[?1047h"] {
            let mut t = Term::new(53, 12);
            t.feed(format!("{screen}\x1b[?45h\x1b[2;1H{long}{op}").as_bytes());
            assert_eq!((t.cx, t.cy), to, "{op:?} {screen:?}");
        }
    }
}

/// STD-070: HT resets the LCF, and there is no tab stop after the last column. xterm
/// keeps the LCF here; the VT220 and VT100 do not.
#[test]
fn ht_stays_in_the_last_column_and_resets_the_wrap() {
    resets_wrap_in_place("\t", |t, cols, _| assert_eq!(text(t, 1), line(cols)));
}

/// STD-070: CR resets the LCF.
#[test]
fn cr_goes_to_the_first_column() {
    on_every_grid(|cols, rows| {
        let mut t = at_margin(cols, rows);
        t.feed(b"\r");
        assert_eq!(cursor(&t), (0, 1, false));
        t.feed(b"Z");
        assert_eq!((ch(&t, 1, 0), ch(&t, 1, cols - 1)), ('Z', last(cols)));
    });
}

/// Feeds `op` at the margin, then `Z`, and checks where both leave the cursor.
fn moves_to(op: &str, to: (usize, usize)) {
    on_every_grid(|cols, rows| {
        let mut t = at_margin(cols, rows);
        let x = if to.0 == usize::MAX { cols - 1 } else { to.0 };
        t.feed(op.as_bytes());
        assert_eq!(cursor(&t), (x, to.1, false), "{op:?}\n{}", snapshot(&t));
        t.feed(b"Z");
        assert_eq!(ch(&t, to.1, x), 'Z', "{op:?}\n{}", snapshot(&t));
    });
}

const LAST: usize = usize::MAX;

/// STD-070: LF, VT and FF reset the LCF and keep the column.
#[test]
fn lf_vt_and_ff_keep_the_column_and_reset_the_wrap() {
    for op in ["\n", "\x0b", "\x0c"] {
        moves_to(op, (LAST, 2));
    }
}

/// STD-070: IND resets the LCF, as LF does.
#[test]
fn ind_keeps_the_column_and_resets_the_wrap() {
    moves_to("\x1bD", (LAST, 2));
}

/// STD-070: NEL resets the LCF. With the wrap still pending, the text after it goes one
/// row too far.
#[test]
fn nel_starts_the_next_row_and_resets_the_wrap() {
    moves_to("\x1bE", (0, 2));
}

/// STD-070: RI resets the LCF.
#[test]
fn ri_goes_up_and_resets_the_wrap() {
    moves_to("\x1bM", (LAST, 0));
}

/// STD-070: the cursor moves and DECSTBM reset the LCF, also when the cursor stays.
#[test]
fn cursor_moves_reset_the_wrap() {
    for (op, to) in [
        ("\x1b[A", (LAST, 0)),
        ("\x1b[B", (LAST, 2)),
        ("\x1b[C", (LAST, 1)),
        ("\x1b[E", (0, 2)),
        ("\x1b[F", (0, 0)),
        ("\x1b[G", (0, 1)),
        ("\x1b[999G", (LAST, 1)),
        ("\x1b[d", (LAST, 0)),
        ("\x1b[2;999H", (LAST, 1)),
        ("\x1b[r", (0, 0)),
    ] {
        moves_to(op, to);
    }
}

/// STD-070 lists what resets the LCF, and these are not on the list.
#[test]
fn other_controls_keep_the_wrap() {
    for op in ["\0", "\x07", "\x1b[m", "\x1b[1;31m\x1b[m", "\x1b7", "\x1b[6n", "\x1b[?25h"] {
        changes_nothing(op);
    }
}

/// STD-070: resetting DECAWM resets the LCF, so setting it again does not bring the wrap
/// back.
#[test]
fn decawm_reset_ends_the_pending_wrap() {
    resets_wrap_in_place("\x1b[?7l\x1b[?7h", |_, _, _| {});
}

/// VT510 DECAWM: with autowrap off, characters past the margin replace the last column.
#[test]
fn autowrap_off_overwrites_the_last_column() {
    on_every_grid(|cols, rows| {
        let mut t = Term::new(cols, rows);
        t.feed(format!("\x1b[?7l{}XYZ", line(cols)).as_bytes());
        assert_eq!(text(&t, 0), line(cols - 1) + "Z");
        assert_eq!((t.cx, t.cy), (cols - 1, 0));
    });
}

/// STD-070: CPR gives the last column with a wrap pending, not the one after it.
#[test]
fn cpr_with_a_wrap_pending_reports_the_last_column() {
    on_every_grid(|cols, rows| {
        let mut t = at_margin(cols, rows);
        t.feed(b"\x1b[6n");
        assert_eq!(String::from_utf8_lossy(&t.replies), format!("\x1b[2;{cols}R"));
    });
}

// Saving the cursor.

/// STD-070 and VT510 DECSC: the LCF is saved and restored.
#[test]
fn decrc_restores_the_pending_wrap() {
    changes_nothing("\x1b7\x1b[4;4H\x1b8");
}

/// VT510 DECSC: the character attributes and the character set are saved too.
/// terminfo lists these as `sc` and `rc`.
#[test]
fn decrc_restores_the_colours_and_the_character_set() {
    let mut t = Term::new(53, 12);
    t.feed(b"\x1b[1;31m\x1b7\x1b[0;44m\x1b(0\x1b8q");
    let cell = t.grid[0][0];
    assert_eq!((cell.ch, cell.fg, cell.attr), ('q' as u32, cspec_idx(1), ATTR_BOLD));
    assert!(erased(&t.grid[0][1], term::CSPEC_DEF_BG));
}

/// ctlseqs: the normal and the alternate screen each have a saved cursor.
#[test]
fn each_screen_has_its_own_saved_cursor() {
    let mut t = Term::new(53, 12);
    t.feed(b"\x1b[3;10H\x1b7\x1b[?1047h\x1b[6;20H\x1b7\x1b[?1047l\x1b[H\x1b8");
    assert_eq!((t.cx, t.cy), (9, 2));
    t.feed(b"\x1b[?1047h\x1b[H\x1b8");
    assert_eq!((t.cx, t.cy), (19, 5));
}

/// ctlseqs mode 1049 saves the cursor as DECSC does, so the wrap comes back with it: a
/// pager opened and closed on a full row must not lose the row's last character.
#[test]
fn the_alternate_screen_gives_the_pending_wrap_back() {
    changes_nothing("\x1b[?1049h\x1b[2J\x1b[Hpager\x1b[?1049l");
}

/// The same on the device, where the alternate screen has more rows than the main one.
#[test]
fn an_alternate_screen_of_another_size_gives_the_pending_wrap_back() {
    let mut t = at_margin(53, 12);
    t.screen_sizes = Some([(53, 12), (53, 14)]);
    let before = snapshot(&t);
    t.feed(b"\x1b[?1049h\x1b[14;1Hpager\x1b[?1049l");
    assert_eq!((snapshot(&t), t.sb_count()), (before, 0));
}

/// VT510 DECSC: it also saves the character sets of G0 and G1, and which one is in use.
#[test]
fn decrc_restores_g1_and_the_shift() {
    let mut t = Term::new(53, 12);
    t.feed(b"\x1b)0\x0e\x1b7\x0f\x1b)B\x1b8q");
    assert_eq!(text(&t, 0), "─");
}

/// xterm and VTE: modes 47 and 1047 only change the screen, and the cursor stays.
#[test]
fn modes_47_and_1047_do_not_save_the_cursor() {
    for mode in [47, 1047] {
        let mut t = Term::new(53, 12);
        t.feed(format!("\x1b[3;10H\x1b7\x1b[4;4H\x1b[?{mode}h").as_bytes());
        assert_eq!(cursor(&t), (3, 3, false));
        t.feed(format!("\x1b[5;5H\x1b[?{mode}l").as_bytes());
        assert_eq!(cursor(&t), (4, 4, false));
        t.feed(b"\x1b8");
        assert_eq!(cursor(&t), (9, 2, false));
    }
}

/// A saved column that is no longer the last one has no wrap pending.
#[test]
fn decrc_after_a_resize_stays_on_the_screen() {
    for cols in [45, 80] {
        let mut t = at_margin(53, 12);
        t.feed(b"\x1b7");
        t.resize(cols, 12);
        t.feed(b"\x1b8");
        assert_eq!(cursor(&t), (52.min(cols - 1), 1, false));
    }
}

/// A program that quits after its window changed leaves the main screen at the new size.
#[test]
fn a_resize_on_the_alternate_screen_stays_after_it() {
    let mut t = Term::new(53, 12);
    t.feed(b"main\x1b[?1049h");
    t.resize(45, 11);
    t.feed(b"\x1b[?1049l");
    assert_eq!((t.cols, t.rows, text(&t, 0)), (45, 11, "main".into()));
}

/// VT510 DECRC: with nothing saved, the cursor goes home.
#[test]
fn decrc_without_a_save_goes_home() {
    let mut t = Term::new(53, 12);
    t.feed(b"\x1b[5;5H\x1b8");
    assert_eq!(cursor(&t), (0, 0, false));
}

// Wide characters and clusters.

/// UAX #11: a CJK character is two cells. It fits in the last two columns, and leaves a
/// wrap pending there.
#[test]
fn a_wide_character_fits_in_the_last_two_columns() {
    on_every_grid(|cols, rows| {
        let mut t = Term::new(cols, rows);
        t.feed(format!("\x1b[1;{}H中", cols - 1).as_bytes());
        assert_eq!(ch(&t, 0, cols - 2), '中');
        assert_eq!(t.grid[0][cols - 2].attr & ATTR_WIDE, ATTR_WIDE);
        assert_eq!(t.grid[0][cols - 1].attr & ATTR_SPACER, ATTR_SPACER);
        assert_eq!(cursor(&t), (cols - 1, 0, true));
        t.feed("文".as_bytes());
        assert_eq!((ch(&t, 1, 0), cursor(&t)), ('文', (2, 1, false)));
        assert!(t.row_wrapped[0]);
        wide_pairs(&t).unwrap();
    });
}

/// UAX #11 and DECAWM: one column is too small, so the character goes to the next row
/// whole, and the last column stays blank.
#[test]
fn a_wide_character_wraps_whole_from_the_last_column() {
    on_every_grid(|cols, rows| {
        let mut t = Term::new(cols, rows);
        t.feed(format!("{}中", line(cols - 1)).as_bytes());
        assert_eq!(text(&t, 0), line(cols - 1));
        assert!(blank(&t, 0, cols - 1, cols));
        assert_eq!((ch(&t, 1, 0), cursor(&t)), ('中', (2, 1, false)));
        assert!(t.row_wrapped[0]);
        wide_pairs(&t).unwrap();
    });
}

/// The column that is too small is not part of the text. An old character that stays there
/// shows up in the middle of the line, on the screen and in copied text.
#[test]
fn the_column_a_wide_character_skips_is_blanked() {
    on_every_grid(|cols, rows| {
        let mut t = Term::new(cols, rows);
        t.feed(format!("{}\x1b[1;{cols}H中", "=".repeat(cols)).as_bytes());
        assert_eq!(text(&t, 0), "=".repeat(cols - 1), "{}", snapshot(&t));
    });
}

/// UAX #11: the skipped column is there for the layout only, so copied text has no space.
#[test]
fn copied_text_has_no_gap_where_a_wide_character_wrapped() {
    let mut t = Term::new(53, 12);
    let long = line(52) + "中文";
    t.feed(long.as_bytes());
    assert_eq!(t.extract_clean_span(0, 1, 0, None, None).unwrap().trim_end(), long);
}

/// A space that a program prints in the last column is text, and so is a blank that DCH moves
/// from there into the row.
#[test]
fn only_the_skipped_column_is_no_text() {
    let text = line(52);
    for (feed, want) in [
        (format!("{text} 中"), format!("{text} 中")),
        (format!("{text}中\x1b[1;53H 文"), format!("{text} 文")),
        (format!("{text}中\x1b[1;53Hx"), format!("{text}x中")),
        (format!("{text}中\x1b[1;53H\u{301}"), format!("{text}\u{301}中")),
        (format!("{text}中\r\u{301}"), format!("{text}\u{301}中")),
        (format!("{text}中\x1b[1;1H\x1b[2P\x1b[1;53Hx"), format!("{}  x\n中", &text[2..])),
        (format!("{text}中\x1b[1;1H\x1b[@"), format!(" {text}中")),
    ] {
        let mut t = Term::new(53, 12);
        t.feed(feed.as_bytes());
        assert_eq!(marked(&t), want, "{feed:?}\n{}", snapshot(&t));
    }
}

/// With DECAWM off terminals differ: xterm drops the character and kitty moves it left.
/// Both keep it on the row and never leave half of it.
#[test]
fn a_wide_character_in_the_last_column_without_autowrap_is_safe() {
    on_every_grid(|cols, rows| {
        for x in [cols - 1, cols] {
            let mut t = Term::new(cols, rows);
            t.feed(format!("\x1b[?7l\x1b[1;{x}H中文x").as_bytes());
            wide_pairs(&t).unwrap();
            assert_eq!((t.cy, text(&t, 1)), (0, String::new()));
        }
    });
}

/// `中` in columns 4 and 5 of `....中....`, then `op`. Whatever part of the character is
/// gone takes the rest with it: half a character cannot be shown (UAX #11), and xterm, VTE
/// and kitty all blank the other half.
fn no_half_is_left(op: &str) {
    let mut t = Term::new(53, 12);
    t.feed("....中....".as_bytes());
    t.feed(op.as_bytes());
    wide_pairs(&t).unwrap_or_else(|e| panic!("{op:?}: {e}\n{}", snapshot(&t)));
    assert!(!text(&t, 0).contains('中'), "{op:?}\n{}", snapshot(&t));
}

#[test]
fn printing_over_half_a_wide_character_blanks_the_other_half() {
    for op in ["\x1b[1;5Hx", "\x1b[1;6Hx", "\x1b[1;4H文", "\x1b[1;6H文"] {
        no_half_is_left(op);
    }
}

#[test]
fn ech_over_half_a_wide_character_blanks_the_other_half() {
    for op in ["\x1b[1;5H\x1b[X", "\x1b[1;6H\x1b[X", "\x1b[1;1H\x1b[5X"] {
        no_half_is_left(op);
    }
}

#[test]
fn el_and_ed_through_a_wide_character_blank_both_halves() {
    for op in ["\x1b[1;6H\x1b[K", "\x1b[1;5H\x1b[1K", "\x1b[1;6H\x1b[J", "\x1b[1;5H\x1b[1J"] {
        no_half_is_left(op);
    }
}

#[test]
fn ich_and_dch_through_a_wide_character_blank_both_halves() {
    for op in ["\x1b[1;6H\x1b[@", "\x1b[1;6H\x1b[P", "\x1b[1;5H\x1b[P", "\x1b[1;1H\x1b[48@"] {
        no_half_is_left(op);
    }
}

/// UAX #29: a combining mark belongs to the character before it. With a wrap pending that
/// is the last column, so nothing moves.
#[test]
fn zero_width_characters_do_not_wrap() {
    for mark in ["\u{301}", "\u{fe0f}", "\u{200d}"] {
        changes_nothing(mark);
    }
}

/// UAX #29: the mark stays with its character, so text that is copied or saved has it. The
/// same goes for Thai, Hindi and file names in NFD.
#[test]
fn combining_marks_stay_with_their_character() {
    for s in ["e\u{301}", "❤\u{fe0f}", "กี่"] {
        let mut t = Term::new(53, 12);
        t.feed(s.as_bytes());
        assert_eq!(t.extract_clean_span(0, 0, 0, None, None).unwrap().trim_end(), s);
    }
}

/// The text of the screen with its combining marks.
fn marked(t: &Term) -> String {
    let first = t.sb_base_abs + t.sb_count() as u64;
    let all = t.extract_clean_span(first, first + t.rows as u64 - 1, 0, None, None).unwrap();
    all.trim_end().to_string()
}

/// A mark joins the cell before the cursor, as in VTE (`insert_char`) and kitty: also with a
/// wrap pending, after a wide character, and in the row above that wraps into this one.
#[test]
fn a_mark_joins_the_character_before_the_cursor() {
    let full = line(53);
    for (text, want) in [
        (format!("{full}\u{301}"), format!("{full}\u{301}")),
        ("中\u{301}x".into(), "中\u{301}x".into()),
        (format!("{}中\u{301}", line(51)), format!("{}中\u{301}", line(51))),
        (format!("{full}x\r\u{301}"), format!("{full}\u{301}x")),
        ("ab\x1b[1m\u{301}".into(), "ab\u{301}".into()),
        // Nothing is before it.
        ("\u{301}a".into(), "a".into()),
        ("ab\r\n\u{301}c".into(), "ab\nc".into()),
        // Only the character is repeated, as in xterm.
        ("e\u{301}\x1b[2b".into(), "e\u{301}ee".into()),
        // C1 controls are not text.
        ("e\u{85}\u{9b}x".into(), "ex".into()),
    ] {
        let mut t = Term::new(53, 12);
        t.feed(text.as_bytes());
        assert_eq!(marked(&t), want, "{text:?}");
    }
}

/// A mark is a part of its character, so it goes where that goes, and goes away with it.
#[test]
fn marks_move_and_go_with_their_character() {
    for (op, want) in [
        ("\x1b[1;1H\x1b[2@", "  xe\u{301}y"),
        ("\x1b[1;1H\x1b[P", "e\u{301}y"),
        ("\x1b[1;1H\x1b[4hab", "abxe\u{301}y"),
        ("\x1b[1;1H\x1b[2L", "\n\nxe\u{301}y"),
        ("\x1b[1;1H\x1b[2L\x1b[M", "\nxe\u{301}y"),
        ("\x1b[2;5r\x1b[2;1H\x1bM\x1b[r\x1b[T", "\nxe\u{301}y"),
        ("\x1b[?1049h\x1b[2Jo\u{302}\x1b[?1049l", "xe\u{301}y"),
        ("\x1b[1;2He", "xey"),
        ("\x1b[1;2H\x1b[X", "x y"),
        ("\x1b[1;2H\x1b[P", "xy"),
        ("\x1b[1;1H中", "中y"),
        ("\x1b[2J", ""),
    ] {
        let mut t = Term::new(53, 12);
        t.feed(format!("xe\u{301}y{op}").as_bytes());
        assert_eq!(marked(&t), want, "{op:?}");
    }
    // Half of a wide character that is blanked has no mark.
    let mut t = Term::new(53, 12);
    t.feed("中\u{301}\x1b[1;2Hx".as_bytes());
    assert_eq!(marked(&t), " x");
    // Into the scrollback.
    t.feed(format!("\x1b[2Je\u{301}{}", "\r\n".repeat(30)).as_bytes());
    let saved = t.extract_clean_span(0, 29, 0, None, None).unwrap();
    assert_eq!(saved.trim(), "e\u{301}");
}

/// A program can send marks without an end, on one character or in new combinations.
#[test]
fn marks_use_bounded_memory() {
    let mut t = Term::new(53, 12);
    t.feed(format!("e{}", "\u{301}".repeat(10_000)).as_bytes());
    assert_eq!(marked(&t).chars().count(), 1 + marks::MARKS_MAX);
    t.feed("\x1b[1;1He\u{301}\u{323}".repeat(10_000).as_bytes());
    assert!(t.marks.bytes() < 4096, "{} bytes for one cell", t.marks.bytes());
    let mark = |n: u32| char::from_u32(0x300 + n % 0x6F).unwrap();
    let flood: String = (0..20_000).flat_map(|n| ['x', mark(n), mark(n / 0x6F)]).collect();
    t.feed(flood.as_bytes());
    assert!(t.marks.bytes() < 512 * 1024, "{} bytes", t.marks.bytes());
    assert!(t.marks.get(t.grid[0][0].comb).len() < 2, "no list is left for the newest rows");
    // The old ones make room when their rows are gone.
    t.feed(b"\x1b[2J\x1b[3J\x1b[H");
    t.feed(&flood.as_bytes()[..flood.len() / 4]);
    t.feed("\x1b[2J\x1b[He\u{301}\u{323}".as_bytes());
    assert_eq!(marked(&t), "e\u{301}\u{323}");
}

// Background colour erase and attributes.

/// Rows of `=`, then the pen: bold, underlined, struck through, red on blue, in a link.
fn with_a_loud_pen(rows: usize) -> Term {
    let mut t = Term::new(53, rows);
    for r in 1..=rows {
        t.feed(format!("\x1b[{r};1H{}", "=".repeat(53)).as_bytes());
    }
    t.feed(b"\x1b]8;;http://10.55.0.1/\x1b\\\x1b[1;4;9;31;44m");
    t
}

/// ctlseqs and terminfo `bce`: a blank from an erase or a scroll has the current background
/// and nothing else of the pen.
#[test]
fn blanks_take_only_the_background_of_the_pen() {
    // The sequence, then the rows and columns it leaves blank.
    let cases: [(&str, std::ops::Range<usize>, std::ops::Range<usize>); 13] = [
        ("\x1b[3;10H\x1b[K", 2..3, 9..53),
        ("\x1b[3;10H\x1b[1K", 2..3, 0..10),
        ("\x1b[3;10H\x1b[2K", 2..3, 0..53),
        ("\x1b[3;10H\x1b[J", 3..12, 0..53),
        ("\x1b[3;10H\x1b[1J", 0..2, 0..53),
        ("\x1b[2J", 0..12, 0..53),
        ("\x1b[3;10H\x1b[4X", 2..3, 9..13),
        ("\x1b[3;10H\x1b[4@", 2..3, 9..13),
        ("\x1b[3;10H\x1b[4P", 2..3, 49..53),
        ("\x1b[3;1H\x1b[2L", 2..4, 0..53),
        ("\x1b[3;1H\x1b[2M", 10..12, 0..53),
        ("\x1b[2S", 10..12, 0..53),
        ("\x1b[2T", 0..2, 0..53),
    ];
    for (op, rows, cols) in cases {
        let mut t = with_a_loud_pen(12);
        t.feed(op.as_bytes());
        for r in rows {
            let clean = t.grid[r][cols.clone()].iter().all(|c| erased(c, cspec_idx(4)));
            assert!(clean, "{op:?} row {r}\n{}", snapshot(&t));
        }
    }
    for op in ["\x1b[12;1H\n", "\x1b[12;1H\x1bD", "\x1b[12;1H\x1bE"] {
        let mut t = with_a_loud_pen(12);
        t.feed(op.as_bytes());
        assert!(t.grid[11][..53].iter().all(|c| erased(c, cspec_idx(4))), "{op:?}");
    }
    let mut t = with_a_loud_pen(12);
    t.feed(b"\x1b[H\x1bM");
    assert!(t.grid[0][..53].iter().all(|c| erased(c, cspec_idx(4))));
}

/// ctlseqs, as xterm does it: reverse video does not swap the colours of an erase. The
/// blank has the background as set, and is not reversed.
#[test]
fn reverse_video_does_not_reach_blanks() {
    for op in ["\x1b[2K", "\x1b[2J", "\x1b[53X", "\x1b[1L"] {
        let mut t = Term::new(53, 12);
        t.feed(format!("\x1b[7;31;44mX\r{op}").as_bytes());
        assert_eq!(t.grid[0][0].attr & ATTR_REV, 0, "{op:?}");
        assert!(t.grid[0][..53].iter().all(|c| erased(c, cspec_idx(4))), "{op:?}");
    }
}

/// ECMA-48 8.3.117: an SGR takes as many parameters as it is given, and xterm takes 30.
/// This one sets three RGB colours and some styles, as TUIs do.
#[test]
fn a_long_sgr_is_used_whole() {
    let sgr = "0;38;2;255;255;255;48;2;128;128;128;58;2;200;200;200;1;3;4;9;53;38;5;196";
    let mut t = Term::new(53, 12);
    t.feed(format!("\x1b[{sgr}mX").as_bytes());
    assert_eq!(t.grid[0][0].fg, cspec_idx(196), "{}", snapshot(&t));
}

/// No source says what a terminal does past its limit. Part of a sequence can mean something
/// else, so none of it runs.
#[test]
fn a_csi_past_the_limit_is_ignored_whole() {
    // 85 parameters in 256 bytes, then one byte more.
    for (extra, fg) in [("", cspec_idx(1)), ("0", CSPEC_DEF_FG)] {
        let mut t = Term::new(53, 12);
        t.feed(format!("\x1b[{}{extra}31mX", "01;".repeat(84) + "1;").as_bytes());
        assert_eq!((text(&t, 0), t.grid[0][0].fg), ("X".into(), fg), "{extra:?}");
    }
}

// Margins and origin mode.

/// Rows `0`, `1`, `2`… with the scroll region on rows 3 to 8, and the cursor at home.
fn with_margins(rows: usize) -> Term {
    let mut t = Term::new(53, rows);
    for r in 0..rows {
        t.feed(format!("\x1b[{};1H{r}", r + 1).as_bytes());
    }
    t.feed(b"\x1b[3;8r");
    assert_eq!((t.margins(), cursor(&t)), ((2, 7), (0, 0, false)));
    t
}

/// VT510 DECSTBM: the top must be above the bottom, or nothing happens.
#[test]
fn decstbm_ignores_an_empty_region() {
    for op in ["\x1b[5;5r", "\x1b[8;3r"] {
        let mut t = with_margins(12);
        t.feed(format!("\x1b[4;4H{op}").as_bytes());
        assert_eq!((t.margins(), cursor(&t)), ((2, 7), (3, 3, false)), "{op:?}");
    }
}

/// VT510 DECSTBM: the largest region is the page, so a larger bottom means the last row.
/// Programs send `CSI 1 ; 999 r` for "everything".
#[test]
fn decstbm_limits_the_bottom_to_the_screen() {
    let mut t = with_margins(12);
    t.feed(b"\x1b[2;999r");
    assert_eq!(t.margins(), (1, 11));
}

/// ECMA-48 8.3.67 and 8.3.32, and VT510: IL and DL outside the margins do nothing.
#[test]
fn il_and_dl_outside_the_margins_do_nothing() {
    for row in [1, 2, 9, 12] {
        for op in ["\x1b[L", "\x1b[M", "\x1b[99L", "\x1b[99M"] {
            let mut t = with_margins(12);
            t.feed(format!("\x1b[{row};4H").as_bytes());
            let before = snapshot(&t);
            t.feed(op.as_bytes());
            assert_eq!(snapshot(&t), before, "{op:?} on row {row}");
        }
    }
}

#[test]
fn il_and_dl_move_only_the_rows_inside_the_margins() {
    let rows = |t: &Term| (0..12).map(|r| text(t, r)).collect::<Vec<_>>().join(",");
    let mut t = with_margins(12);
    t.feed(b"\x1b[4;1H\x1b[2L");
    assert_eq!(rows(&t), "0,1,2,,,3,4,5,8,9,10,11");
    let mut t = with_margins(12);
    t.feed(b"\x1b[4;1H\x1b[2M");
    assert_eq!(rows(&t), "0,1,2,5,6,7,,,8,9,10,11");
}

/// VT510 IL and DL: the cursor goes to the first column.
#[test]
fn il_and_dl_go_to_the_first_column() {
    for op in ["\x1b[L", "\x1b[M"] {
        let mut t = with_margins(12);
        t.feed(format!("\x1b[4;20H{op}").as_bytes());
        assert_eq!(cursor(&t), (0, 3, false), "{op:?}");
    }
}

/// VT510 CUU, CUD, CNL and CPL: a move that starts on the inner side of a margin stops
/// at it.
#[test]
fn vertical_moves_stop_at_the_margins() {
    for (from, op, to) in [
        (5, "\x1b[99A", 3),
        (5, "\x1b[99F", 3),
        (12, "\x1b[99A", 3),
        (5, "\x1b[99B", 8),
        (5, "\x1b[99E", 8),
        (1, "\x1b[99B", 8),
    ] {
        let mut t = with_margins(12);
        t.feed(format!("\x1b[{from};1H{op}").as_bytes());
        assert_eq!(t.cy + 1, to, "{op:?} from row {from}");
    }
}

/// VT510 CUU and CUD: a cursor already past the margin moves on to the edge of the screen.
#[test]
fn vertical_moves_outside_the_margins_reach_the_edge() {
    for (from, op, to) in [(2, "\x1b[99A", 1), (9, "\x1b[99B", 12), (10, "\x1b[A", 9)] {
        let mut t = with_margins(12);
        t.feed(format!("\x1b[{from};1H{op}").as_bytes());
        assert_eq!(t.cy + 1, to, "{op:?} from row {from}");
    }
}

/// VT510 DECOM: rows count from the top margin, the cursor cannot leave the region, and
/// CPR reports the same numbers. Setting and resetting the mode homes the cursor.
#[test]
fn origin_mode_addresses_the_region() {
    let mut t = with_margins(12);
    t.feed(b"\x1b[?6h");
    assert_eq!(cursor(&t), (0, 2, false));
    t.feed(b"\x1b[99;5H\x1b[6n");
    assert_eq!((t.cx, t.cy), (4, 7));
    assert_eq!(String::from_utf8_lossy(&t.replies), "\x1b[6;5R");
    t.feed(b"\x1b[?6l");
    assert_eq!(cursor(&t), (0, 0, false));
}

/// VT510 DECOM: VPA and HVP count from the top margin too, and DECSTBM homes the cursor to
/// the corner of the new region. Every move stays inside.
#[test]
fn origin_mode_keeps_the_cursor_in_the_region() {
    for (op, row) in [
        ("\x1b[2d", 3),
        ("\x1b[99d", 7),
        ("\x1b[3;4f", 4),
        ("\x1b[H", 2),
        ("\x1b[H\x1b[9A", 2),
        ("\x1b[H\x1bM", 2),
        ("\x1b[9B\n\n", 7),
        ("\x1b[5;9r", 4),
        ("\x1b[?1049h", 2),
    ] {
        let mut t = with_margins(12);
        t.feed(format!("\x1b[?6h{op}").as_bytes());
        assert_eq!(t.cy, row, "{op:?}");
    }
}

/// VT510 DECSC: origin mode is saved and restored. DECRC without a save turns it off. VT510
/// DECOM: "The cursor cannot move outside of the margins", so a saved row that is outside them
/// now becomes the nearest one inside. xterm (`CursorSet`) does that at the bottom margin only.
#[test]
fn decrc_restores_origin_mode() {
    let mut t = with_margins(12);
    t.feed(b"\x1b[?6h\x1b[2;5H\x1b7\x1b[?6l\x1b[H\x1b8");
    assert_eq!(cursor(&t), (4, 3, false));
    t.feed(b"\x1b[6n\x1b[H");
    assert_eq!((&t.replies[..], t.cy), (&b"\x1b[2;5R"[..], 2));
    t.feed(b"\x1b[7;9r\x1b8");
    assert_eq!(cursor(&t), (4, 6, false));
    let mut t = with_margins(12);
    t.feed(b"\x1b[?6h\x1b8\x1b[2;2H");
    assert_eq!(cursor(&t), (1, 1, false));
}

/// The margins are the whole screen after a resize and a reset, so CUP counts from its first
/// row again. A reset turns the mode off too.
#[test]
fn origin_mode_ends_with_its_region() {
    for op in ["\x1b[!p\x1b[3;5r", "\x1bc\x1b[3;5r", "\x1b[r"] {
        let mut t = with_margins(12);
        t.feed(format!("\x1b[?6h{op}\x1b[H").as_bytes());
        assert_eq!(t.cy, 0, "{op:?}");
    }
    let mut t = with_margins(12);
    t.feed(b"\x1b[?6h\x1b[99;1H");
    t.resize(53, 5);
    t.feed(b"\x1b[6n\x1b[H");
    assert_eq!((&t.replies[..], t.cy), (&b"\x1b[5;1R"[..], 0));
}

/// VT510 IND and DECSTBM: a line feed below the region moves down, and stops on the last
/// row without a scroll.
#[test]
fn a_line_feed_below_the_margins_does_not_scroll() {
    let mut t = with_margins(12);
    t.feed(b"\x1b[11;1H\n\n\n");
    assert_eq!((t.cy, text(&t, 11), text(&t, 2)), (11, "11".into(), "2".into()));
}

/// VT510 DECAWM and DECSTBM: on the last row, below the region, the cursor goes back to the
/// first column. The line has no next row there, so the row is not soft-wrapped.
#[test]
fn a_wrap_on_the_last_row_below_the_margins_stays_on_it() {
    on_every_grid(|cols, rows| {
        let mut t = Term::new(cols, rows);
        t.feed(format!("\x1b[1;4r\x1b[{rows};1H{}Z", line(cols)).as_bytes());
        assert_eq!((ch(&t, rows - 1, 0), cursor(&t)), ('Z', (1, rows - 1, false)));
        assert!(!t.row_wrapped[rows - 1], "{}", snapshot(&t));
    });
}

/// ctlseqs, as xterm, VTE and kitty do it: rows that scroll off a region that starts on the
/// first row are saved, also when a status line below keeps still. `apt` draws its progress
/// bar this way.
#[test]
fn rows_scrolled_off_above_a_footer_are_saved() {
    let mut t = Term::new(53, 12);
    t.feed(b"\x1b[1;11r");
    t.feed((0..30).map(|n| format!("line {n}\r\n")).collect::<String>().as_bytes());
    assert_eq!(t.sb_count(), 20);
    assert_eq!(t.vrow(0).unwrap().cells[5].ch, '0' as u32);
}

/// xterm (`xtermScroll` and `DeleteLine`) and VTE (`scroll_text_up`): SU, and DL on the
/// first row, save the rows too. A region that starts lower saves nothing.
#[test]
fn su_and_dl_above_a_footer_save_the_rows() {
    for (op, saved) in [
        ("\x1b[1;11r\x1b[3S", 3),
        ("\x1b[1;11r\x1b[3M", 3),
        ("\x1b[1;11r\x1b[2;1H\x1b[3M", 0),
        ("\x1b[2;11r\x1b[3S", 0),
        ("\x1b[2;12r\x1b[12;1H\n\n\n", 0),
        ("\x1b[?1049h\x1b[1;11r\x1b[3S", 0),
    ] {
        let mut t = with_margins(12);
        t.feed(op.as_bytes());
        assert_eq!(t.sb_count(), saved, "{op:?}");
        if saved > 0 {
            assert_eq!(t.vrow(2).unwrap().cells[0].ch, '2' as u32);
            assert_eq!((text(&t, 0), text(&t, 11)), ("3".into(), "11".into()));
        }
    }
}

/// The characters of the row with this absolute number.
fn abs_row(t: &Term, abs: u64) -> String {
    t.extract_clean_span(abs, abs, 0, None, None).unwrap().trim_end().to_string()
}

/// A footer keeps its place while rows above it are saved. The commands and pictures there
/// stay with it, and those above scroll with the text.
#[test]
fn commands_and_pictures_stay_on_their_rows_above_a_footer() {
    let mut t = Term::new(53, 12);
    let picture = |id| format!("\x1b_Ga=T,f=32,s=1,v=1,C=1,i={id};/////w==\x1b\\");
    t.feed(format!("\x1b[12;1H\x1b]133;A\x07foot{}", picture(1)).as_bytes());
    t.feed(format!("\x1b[1;11r\x1b[9;1H{}", picture(2)).as_bytes());
    // The command line is on the last row of the region, so its output starts on a row that
    // is not there yet.
    t.feed(b"\x1b[11;1H\x1b]133;C\x07\x1b]133;D\x07");
    t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07make\x1b]133;C\x07\r\n");
    let rows = |t: &Term| t.gfx.main.iter().map(|p| p.row - t.screen_top()).collect::<Vec<_>>();
    assert_eq!(rows(&t), [11, 7]);
    t.feed((0..30).map(|n| format!("line {n}\r\n")).collect::<String>().as_bytes());
    t.feed(b"\x1b]133;D;0\x07\x1b[1;1H");
    assert_eq!((rows(&t), text(&t, 11)), (vec![11, -23], "foot".into()));
    let (first, last) = (&t.cmds[0], &t.cmds[1]);
    assert_eq!(abs_row(&t, first.prompt_abs), "foot");
    assert_eq!((abs_row(&t, last.prompt_abs), &*last.preview), ("$ make".into(), "make"));
    assert_eq!(abs_row(&t, last.output_abs), "line 0");
    assert_eq!(abs_row(&t, last.end_abs), "line 29");
}

/// The same with the scrollback full, when each new row there pushes out an old one.
#[test]
fn a_footer_keeps_its_row_when_the_scrollback_is_full() {
    let mut t = Term::new(53, 12);
    t.feed("x\n".repeat(SB_CAP + 20).as_bytes());
    t.feed(b"\x1b[12;1H\x1b[2K\x1b]133;A\x07foot\x1b[1;11r\x1b[11;1H");
    t.feed("y\r\n".repeat(50).as_bytes());
    assert_eq!((t.sb_count(), abs_row(&t, t.cmds[0].prompt_abs)), (SB_CAP, "foot".into()));
}

// The alternate screen and the command marks.

/// Each screen has its own soft wraps.
#[test]
fn the_alternate_screen_keeps_the_soft_wraps_of_the_normal_one() {
    let mut t = Term::new(53, 12);
    t.feed(format!("{}\x1b[?45;1049h\x08", line(60)).as_bytes());
    assert_eq!((t.cx, t.cy), (0, 0));
    t.feed(format!("\x1b[5;1H{}\x1b[?1049l", line(60)).as_bytes());
    assert_eq!(t.row_wrapped.map(usize::from).iter().sum::<usize>(), 1);
    assert!(t.row_wrapped[0]);
}

/// ctlseqs: the alternate screen has no saved lines, and the normal screen is as it was.
#[test]
fn the_alternate_screen_leaves_the_normal_one_alone() {
    on_every_grid(|cols, rows| {
        let mut t = Term::new(cols, rows);
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07less x\r\n\x1b]133;C\x07");
        t.feed("out\r\n".repeat(rows).as_bytes());
        let state = |t: &Term| (snapshot(t), t.sb_count(), t.row_marks, t.row_cmd_id, t.cmds.len());
        let before = state(&t);
        t.feed(b"\x1b[?1049h");
        t.feed("alt\r\n".repeat(rows * 3).as_bytes());
        t.feed(b"\x1b]133;A\x07\x1b[2J\x1b[5S\x1b[5T\x1b[3;5r\x1b[H\x1b[9M\x1b[r");
        t.feed(b"\x1b[?1049l");
        assert_eq!(state(&t), before);
        assert_eq!(t.cmds[0].state, CmdState::Running);
        t.feed(b"\r\n\x1b]133;D;0\x07\x1b]133;A\x07");
        assert_eq!((t.cmds.len(), t.row_marks[t.cy] & MARK_PROMPT), (2, MARK_PROMPT));
    });
}

/// VT510 RIS goes back to the state after power-up, which is the normal screen. The
/// terminal gives the two screens different sizes, so the size has to change back as well,
/// or the last rows are behind the soft keys.
#[test]
fn ris_on_the_alternate_screen_gives_the_normal_size_back() {
    let mut t = Term::new(53, 13);
    t.screen_sizes = Some([(53, 13), (53, 14)]);
    t.feed(b"\x1b[?1049h");
    assert_eq!(t.rows, 14);
    t.alt_changed = false;
    t.feed(b"\x1bc");
    assert_eq!((t.in_alt, t.rows, t.alt_changed), (false, 13, true));
}

/// VT510 RIS: the modes, the margins and the saved cursor go back to their defaults, and "all
/// data stored in page memory is lost". xterm and VTE clear the scrollback with it.
#[test]
fn ris_clears_both_screens_and_the_modes() {
    let mut t = Term::new(53, 13);
    t.screen_sizes = Some([(53, 13), (53, 14)]);
    t.feed(format!("{}\r\n", line(53 * 14)).as_bytes());
    assert!(t.sb_count() > 0);
    t.feed(b"\x1b[?1049h\x1b[3;5r\x1b[?1h\x1b[?7l\x1b[?25l\x1b[31mfull screen\x1b7\x1bc");
    assert_eq!((snapshot(&t), t.sb_count()), (snapshot(&Term::new(53, 13)), 0));
    assert_eq!((t.margins(), t.cursor_vis, t.app_cursor), ((0, 12), true, false));
    t.feed(format!("\x1b8{}Z", line(53)).as_bytes());
    assert_eq!((text(&t, 0), text(&t, 1)), (line(53), "Z".into()));
}

/// Nothing that names a row, a command, a picture or a mark is left after RIS, on either screen,
/// and the terminal goes on as a new one.
#[test]
fn ris_leaves_nothing_that_names_an_old_row() {
    let session = "\x1b]133;A\x07$ \x1b]133;B\x07ls\r\n\x1b]133;C\x07e\u{301}\r\n\x1b]133;D;1\x07";
    let sixel = "\x1bPq#1;2;100;0;0#1~~~~~~\x1b\\";
    let kitty = "\x1b_Ga=T,f=24,s=1,v=1,i=7;/wAA\x1b\\";
    for screen in ["", "\x1b[?1049h", "\x1b[?47h"] {
        let mut t = Term::new(53, 12);
        t.feed(format!("{sixel}{kitty}{}", session.repeat(300)).as_bytes());
        t.feed(format!("\x1b]133;A\x07$ \x1b]133;B\x07vi\r\n\x1b]133;C\x07{kitty}").as_bytes());
        t.feed(format!("{screen}{sixel}{kitty}o\u{308}").as_bytes());
        let (saved, last_id) = (t.rows_saved(), t.cmds.back().unwrap().id);
        assert!(t.sb_count() > 0 && !t.gfx.tiles.is_empty() && !t.gfx.images.is_empty());
        t.replies.clear();
        t.feed(b"\x1bc");
        assert_eq!((t.in_alt, t.sb_count(), t.total_vrows()), (false, 0, 12), "{screen:?}");
        assert!(t.cmds.is_empty() && t.completed_cmds.is_empty(), "{screen:?}");
        assert!(t.gfx.tiles.is_empty() && t.gfx.images.is_empty(), "{screen:?}");
        assert!(t.gfx.placements(false).is_empty() && t.gfx.placements(true).is_empty());
        assert_eq!(t.marks.bytes(), 0, "{screen:?}");
        for v in 0..12 {
            let row = t.vrow(v).unwrap();
            assert_eq!((row.wrapped, row.marks, row.cmd_id), (false, 0, -1), "{screen:?}");
            assert!(row.cells.iter().all(|c| *c == term::Cell::BLANK), "{screen:?}");
        }
        // The end of the command that sent it belongs to no block.
        t.feed(b"\x1b]133;D;0\x07");
        assert!(t.cmds.is_empty() && t.completed_cmds.is_empty());
        // Nor do the rows that come next.
        t.feed("plain\r\n".repeat(20).as_bytes());
        assert!((0..t.total_vrows()).all(|v| t.vrow(v).unwrap().cmd_id == -1), "{screen:?}");
        t.feed(session.as_bytes());
        let b = &t.cmds[0];
        assert_eq!((t.cmds.len(), b.exit_code, t.completed_cmds.len()), (1, 1, 1));
        assert!(b.id > last_id && b.prompt_abs >= saved);
        let out = t.extract_clean_span(b.output_abs, b.end_abs, 0, b.end_col, None);
        assert_eq!(out.as_deref(), Some("e\u{301}\n"));
    }
}

/// The output of command `b`, as `->OV`, DECK and the saved file read it.
fn output(t: &Term, b: &term::CmdBlock) -> String {
    t.extract_clean_span(b.output_abs, b.end_abs, 0, b.end_col, None).unwrap_or_default()
}

fn numbers(range: std::ops::RangeInclusive<usize>) -> (String, String) {
    let lines: String = range.map(|n| format!("{n}\n")).collect();
    (lines.replace('\n', "\r\n"), lines)
}

/// `clear; seq 1 15`: OSC 133 C comes before `clear`, which moves the output above that row.
#[test]
fn a_command_that_clears_first_has_all_its_output() {
    for above in [0, 3, 9, 30] {
        let mut t = Term::new(53, 12);
        t.feed("old\r\n".repeat(above).as_bytes());
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07clear; seq 1 15\r\n\x1b]133;C\x07");
        t.feed(b"\x1b[H\x1b[2J\x1b[3J");
        let (sent, want) = numbers(1..=15);
        t.feed(sent.as_bytes());
        t.feed(b"\x1b]133;D;0\x07\x1b]133;A\x07$ ");
        assert_eq!(output(&t, &t.cmds[0]), want, "{above}");
        assert_eq!(t.cmds[0].command_text.as_deref(), Some("clear; seq 1 15"));
        assert_eq!(t.vrow(0).unwrap().marks & MARK_OUTPUT, MARK_OUTPUT);
    }
}

/// Without ED 3 the scrollback stays, and the output still starts on the first row. ED 0 from
/// the first cell erases the same.
#[test]
fn a_command_that_erases_the_screen_starts_at_its_top() {
    for clear in ["\x1b[2J\x1b[H", "\x1b[H\x1b[J", "\x1b[H\x1b[0J"] {
        let mut t = Term::new(53, 12);
        t.feed("old\r\n".repeat(20).as_bytes());
        t.feed(b"\x1b[H\x1b[J\x1b[9;1H\x1b]133;A\x07$ \x1b]133;B\x07x\r\n\x1b]133;C\x07");
        assert_eq!((t.cy, t.cmds[0].output_abs), (9, t.rows_saved() + 9));
        let saved = t.rows_saved();
        t.feed(clear.as_bytes());
        let (sent, want) = numbers(1..=5);
        t.feed(sent.as_bytes());
        t.feed(b"\x1b]133;D;0\x07");
        let b = &t.cmds[0];
        assert_eq!((b.output_abs, b.end_abs, t.sb_count()), (saved, saved + 4, 9), "{clear:?}");
        assert_eq!(output(&t, b), want, "{clear:?}");
    }
}

/// What the command printed before `clear` is gone, and what comes after it is its output.
#[test]
fn output_before_clear_is_gone() {
    for before in ["before\r\n".to_string(), "before\r\n".repeat(40), "no line end".into()] {
        let mut t = Term::new(53, 12);
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07x\r\n\x1b]133;C\x07");
        t.feed(format!("{before}\x1b[H\x1b[2J\x1b[3Jafter\r\n").as_bytes());
        t.feed(b"\x1b]133;D;0\x07\x1b]133;A\x07");
        assert_eq!(output(&t, &t.cmds[0]), "after\n");
    }
    // Without ED 3, what has scrolled off by then still counts, as it is still there.
    let mut t = Term::new(53, 12);
    t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07x\r\n\x1b]133;C\x07");
    let (sent, _) = numbers(1..=20);
    t.feed(format!("{sent}\x1b[H\x1b[2Jafter\r\n\x1b]133;D;0\x07").as_bytes());
    let out = output(&t, &t.cmds[0]);
    assert!(out.starts_with("1\n2\n") && out.ends_with("9\nafter\n"), "{out:?}");
}

/// A program on the alternate screen erases that one. The rows above the prompt are not its
/// output, also when it erases the scrollback from there.
#[test]
fn erasing_the_alternate_screen_moves_no_command() {
    for alt in ["\x1b[2J", "\x1b[H\x1b[J", "\x1b[2J\x1b[H\x1b[J text\r\n"] {
        let mut t = Term::new(53, 12);
        t.feed(b"above the prompt\r\n\r\n\x1b]133;A\x07$ \x1b]133;B\x07vim\r\n\x1b]133;C\x07");
        let state = |t: &Term| {
            let b = &t.cmds[0];
            (b.prompt_abs, b.input_abs, b.output_abs, t.row_marks, snapshot(t))
        };
        let before = state(&t);
        t.feed(format!("\x1b[?1049h{alt}\x1b[?1049l").as_bytes());
        assert_eq!(state(&t), before, "{alt:?}");
        t.feed(b"\x1b]133;D;0\x07\x1b]133;A\x07$ ");
        assert_eq!(output(&t, &t.cmds[0]).trim(), "", "{alt:?}");
        let (mut t, mut same) = (Term::new(53, 12), Term::new(53, 12));
        for (t, clear) in [(&mut t, "\x1b[3J"), (&mut same, "")] {
            t.feed("above\r\n".repeat(20).as_bytes());
            t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07vim\r\n\x1b]133;C\x07");
            t.feed(format!("\x1b[?1049h{clear}{alt}\x1b[?1049lbye\r\n\x1b]133;D;0\x07").as_bytes());
        }
        // One row scrolls off after the erasure, with the end of the last line.
        assert_eq!((t.sb_count(), output(&t, &t.cmds[0])), (1, "bye\n".into()), "{alt:?}");
        assert_eq!(t.cmds[0].output_abs, same.cmds[0].output_abs);
    }
}

/// Finished commands go with their rows. One that is partly erased keeps the rest, and one
/// that the session log has not seen yet stays for it.
#[test]
fn finished_commands_go_with_their_rows() {
    let list = |t: &Term| t.cmds.iter().map(|b| b.preview.clone()).collect::<Vec<_>>();
    let cmd = |t: &mut Term, name: &str, lines: usize| {
        t.feed(format!("\x1b]133;A\x07$ \x1b]133;B\x07{name}\r\n\x1b]133;C\x07").as_bytes());
        t.feed(format!("{name}\r\n").repeat(lines).as_bytes());
        t.feed(b"\x1b]133;D;0\x07");
    };
    let three = || {
        let mut t = Term::new(53, 12);
        for (name, lines) in [("saved", 3), ("both", 20), ("screen", 3)] {
            cmd(&mut t, name, lines);
        }
        t.completed_cmds.clear();
        t
    };
    let mut t = three();
    t.feed(b"\x1b[H\x1b[2J");
    assert_eq!(list(&t), ["saved", "both"]);
    let rest = output(&t, &t.cmds[1]);
    assert_eq!((rest.lines().count(), rest.lines().all(|l| l == "both")), (13, true));
    t.feed(b"new text\r\n\x1b[3J");
    assert!(t.cmds.is_empty());
    cmd(&mut t, "next", 1);
    assert_eq!((list(&t), output(&t, &t.cmds[0])), (vec!["next".into()], "next\n".into()));

    // ED 3 alone: the screen keeps its rows, and with them the commands.
    let mut t = three();
    t.feed(b"\x1b[3J");
    assert_eq!(list(&t), ["both", "screen"]);
    assert_eq!(output(&t, &t.cmds[0]), "both\n".repeat(7));
    cmd(&mut t, "unseen", 1);
    t.feed(b"\x1b[H\x1b[2J\x1b[3J");
    assert_eq!(list(&t), ["unseen"]);
}

/// Ctrl+L: the shell erases the screen and draws its prompt again at the top. zsh sends OSC 133
/// B with the prompt but A only once, before it.
#[test]
fn the_prompt_moves_up_with_ctrl_l() {
    let mut t = Term::new(53, 12);
    t.feed(b"a\r\nb\r\nc\r\n\x1b]133;A\x07$ \x1b]133;B\x07");
    t.feed(b"\x1b[H\x1b[2J$ \x1b]133;B\x07ls\r\n\x1b]133;C\x07out\r\n\x1b]133;D;0\x07");
    let b = &t.cmds[0];
    assert_eq!((t.cmds.len(), b.prompt_abs, b.input_abs, b.output_abs), (1, 0, 0, 1));
    assert_eq!((b.preview.as_str(), output(&t, b)), ("ls", "out\n".into()));
    assert_eq!(t.row_marks[0] & (MARK_PROMPT | MARK_INPUT), MARK_PROMPT | MARK_INPUT);
}

/// VT510 DECSTR: a soft reset ends insert mode, the margins and the colours, and shows the
/// cursor. terminfo has it in `is2` and `rs2`, so `tput init` and `tput reset` rely on it.
#[test]
fn decstr_resets_the_margins_the_pen_and_the_cursor() {
    let mut t = with_margins(12);
    t.feed(b"\x1b[?25l\x1b[1;31m\x1b[!pX");
    assert_eq!((t.margins(), t.cursor_vis), ((0, 11), true));
    assert_eq!((t.grid[0][0].fg, t.grid[0][0].attr), (term::CSPEC_DEF_FG, 0));
}

/// ctlseqs, mode 2004: a paste gets brackets only while the program wants them. A shell asks for
/// them once, so they stay when a full-screen program comes and goes. DECSTR and RIS end them.
#[test]
fn bracketed_paste_stays_on_until_a_reset() {
    let mut t = Term::new(53, 12);
    for (op, on) in [
        ("", false),
        ("\x1b[?2004h", true),
        ("\x1b[?1049h", true),
        ("\x1b[?1049l", true),
        ("\x1b[?47h\x1b[?47l\x1b7\x1b8", true),
        ("\x1b[?2004l", false),
        ("\x1b[2004h", false),
        ("\x1b[?1049h\x1b[?2004h", true),
        ("\x1b[?1049l", true),
        ("\x1b[!p", false),
        ("\x1b[?1;2004h", true),
        ("\x1bc", false),
        ("\x1b[?2004h\x1b[?1049h\x1bc", false),
    ] {
        t.feed(op.as_bytes());
        assert_eq!(t.bracketed_paste, on, "after {op:?}");
    }
}

/// VT510 DECSTR: the saved cursor is the home position after it, and neither the text nor the
/// cursor moves. xterm and VTE turn autowrap on, and xterm keeps the wrap that is pending.
#[test]
fn decstr_keeps_the_screen_and_forgets_the_saved_cursor() {
    changes_nothing("\x1b[!p");
    let mut t = with_margins(12);
    t.feed(b"\x1b[4;5H\x1b[1m\x1b)0\x0e\x1b7\x1b[?1h\x1b[?7l\x1b[!pq");
    assert_eq!((text(&t, 3), cursor(&t), t.app_cursor), ("3   q".into(), (5, 3, false), false));
    t.feed(format!("\x1b8{}Z", line(53)).as_bytes());
    assert_eq!((text(&t, 0), t.grid[1][0].ch), (line(53), 'Z' as u32));
}

/// xterm resets the saved cursor of the screen that shows. The one that mode 1049 saved is
/// still there when a program ends.
#[test]
fn decstr_on_the_alternate_screen_keeps_the_cursor_of_the_normal_one() {
    changes_nothing("\x1b[?1049h\x1b[!p\x1b[?1049l");
}

// Resizing: the font and bar shortcuts, and a TUI that opens.

/// VT510: the margins are the whole page after its size changes.
#[test]
fn a_resize_resets_the_margins_and_keeps_the_cursor_inside() {
    let mut t = with_margins(12);
    t.feed(format!("\x1b[8;1H{}", line(53)).as_bytes());
    for (cols, rows) in [(80, 24), (53, 12), (45, 11), (45, 9), (53, 14)] {
        t.resize(cols, rows);
        assert_eq!(t.margins(), (0, rows - 1));
        assert!(t.cx < cols && t.cy < rows, "{}", snapshot(&t));
        t.feed(b"\x1b[3;5r");
        assert_eq!(t.margins(), (2, 4));
    }
}

/// STD-070 does not list a change of rows as a reset of the LCF, and the cursor is still
/// in the last column. Showing the bars must not make the next character replace the last.
#[test]
fn a_change_of_rows_keeps_the_pending_wrap() {
    let mut t = Term::new(53, 14);
    t.feed(line(53).as_bytes());
    t.resize(53, 12);
    t.feed(b"Z");
    assert_eq!((text(&t, 0), text(&t, 1)), (line(53), "Z".into()), "{}", snapshot(&t));
}

/// VTE (`screen_set_size`, `doc/rewrap.txt`) and xterm: the rows above the cursor go into the
/// scrollback until its line fits, and what is below that line is lost when it does not.
#[test]
fn a_lower_screen_keeps_the_line_of_the_cursor() {
    let full: String = (0..14).map(|n| format!("\x1b[{};1Hrow {n}", n + 1)).collect();
    for (at, saved, first, y) in [("14;3H", 1, "row 1", 12), ("5;3H", 0, "row 0", 4)] {
        let mut t = Term::new(53, 14);
        t.feed(format!("{full}\x1b[{at}").as_bytes());
        t.resize(53, 13);
        assert_eq!((t.sb_count(), text(&t, 0), t.cy), (saved, first.into(), y));
        // The new row is blank, and nothing moves.
        t.resize(53, 14);
        assert_eq!((t.sb_count(), text(&t, 13), t.cy), (saved, String::new(), y));
    }
    // The cursor is in the first row of a line that needs three.
    let mut t = Term::new(53, 14);
    t.feed(format!("{full}\x1b[12;1H{}\x1b[12;1H", line(150)).as_bytes());
    t.resize(53, 12);
    assert_eq!((t.sb_count(), t.cy, text(&t, 11)), (2, 9, line(150)[106..].into()));
}

/// The command marks are the main screen's: the alternate one has none.
#[test]
fn a_resize_on_the_alternate_screen_keeps_the_command_marks() {
    let mut t = Term::new(53, 14);
    t.feed(b"\x1b[14;1H\x1b]133;A\x07$ ");
    let marks = (t.row_marks, t.row_cmd_id);
    t.feed(b"\x1b[?1049h");
    t.resize(53, 12);
    t.resize(80, 24);
    t.resize(53, 14);
    t.feed(b"\x1b[?1049l");
    assert_eq!((t.row_marks, t.row_cmd_id), marks);
    assert_eq!(text(&t, 13), "$");
}

/// The cursor is after the last character. On a wider screen that is a real column, so the
/// next character goes there, as in VTE and kitty, and does not replace the last one.
#[test]
fn a_wider_screen_continues_after_a_full_row() {
    let mut t = Term::new(53, 12);
    t.feed(line(53).as_bytes());
    t.resize(80, 24);
    t.feed(b"Z");
    assert!(t.grid[0][52].ch == last(53) as u32, "{}", snapshot(&t));
}

/// ECMA-48 8.3.39: ED 2 erases the page. What a narrower screen hides must not come back
/// after it.
#[test]
fn erased_text_does_not_come_back_on_a_wider_screen() {
    let mut t = Term::new(53, 12);
    t.feed(line(53).as_bytes());
    t.resize(45, 11);
    t.feed(b"\x1b[2J\x1b[Hnew");
    t.resize(53, 12);
    assert_eq!(text(&t, 0), "new");
}

/// UAX #11: a narrower screen that cuts a wide character cannot show half of it.
#[test]
fn a_narrower_screen_leaves_no_half_character() {
    let mut t = Term::new(53, 12);
    t.feed("\x1b[1;45H中\r\n".as_bytes());
    t.resize(45, 12);
    wide_pairs(&t).unwrap();
}

/// No standard asks for reflow and xterm has none. VTE and kitty join and split soft-wrapped
/// rows, and without it the large font hides the end of every line.
#[test]
fn soft_wrapped_rows_reflow_and_hard_ones_do_not() {
    let mut t = Term::new(53, 12);
    let long = line(70);
    t.feed(format!("{long}\r\nshort\r\n").as_bytes());
    for (cols, rows) in [(80, 24), (53, 12), (45, 11)] {
        t.resize(cols, rows);
        let split = long.len().div_ceil(cols);
        let joined: String = (0..split).map(|r| text(&t, r)).collect();
        assert_eq!(joined, long, "at {cols}x{rows}\n{}", snapshot(&t));
        assert_eq!(text(&t, split), "short", "at {cols}x{rows}\n{}", snapshot(&t));
    }
}

/// VTE (`doc/rewrap.txt`): the normal screen wraps again also when the alternate one shows. The
/// alternate one does not, because its program draws it again.
#[test]
fn the_normal_screen_wraps_again_behind_the_alternate_one() {
    let long = line(70);
    let mut t = Term::new(53, 12);
    t.screen_sizes = Some([(53, 12), (53, 14)]);
    t.feed(format!("{long}\r\n\x1b]133;A\x07$ {long}\x1b[?1049h\x1b[H{long}").as_bytes());
    t.screen_sizes = Some([(80, 23), (80, 24)]);
    t.resize(80, 24);
    assert_eq!((text(&t, 0), text(&t, 1)), (line(53), long[53..].into()));
    t.feed(b"\x1b[?1049l");
    assert_eq!((t.cols, t.rows, cursor(&t)), (80, 23, (72, 1, false)));
    assert_eq!((text(&t, 0), text(&t, 1)), (long.clone(), format!("$ {long}")));
    assert_eq!(t.row_marks[..3], [0, MARK_PROMPT, 0]);
}

/// A command and a picture name their rows by number, so the numbers have to follow the text.
#[test]
fn commands_and_pictures_follow_their_rows() {
    let mut t = Term::new(80, 24);
    let long = line(200);
    t.feed(format!("{long}\r\n\x1b]133;A\x07$ \x1b]133;B\x07make\r\n\x1b]133;C\x07").as_bytes());
    t.feed(format!("{long}\r\n  \x1b_Ga=T,f=32,s=1,v=1,C=1;/////w==\x1b\\\r\n").as_bytes());
    // The prompt is on the row where the output ends, and makes it wrap.
    t.feed(format!("no line end\x1b]133;D;0\x07\x1b]133;A\x07$ {long}").as_bytes());
    let check = |t: &Term| {
        let (make, next) = (&t.cmds[0], &t.cmds[1]);
        assert_eq!(abs_row(t, make.prompt_abs), "$ make");
        let input =
            t.extract_clean_span(make.input_abs, make.output_abs - 1, make.input_col, None, None);
        assert_eq!(input.unwrap(), "make\n");
        let output = t.extract_clean_span(make.output_abs, make.end_abs, 0, make.end_col, None);
        assert_eq!(output.unwrap(), format!("{long}\n\nno line end\n"));
        assert!(abs_row(t, next.prompt_abs).starts_with("no line end$ a"));
        // The picture is on the blank row between the two.
        let picture = &t.gfx.main[0];
        assert_eq!((picture.row, picture.col), (make.end_abs as i64 - 1, 2));
    };
    check(&t);
    for (cols, rows) in [(45, 9), (53, 12), (30, 2), (80, 24)] {
        t.resize(cols, rows);
        check(&t);
    }
}

/// A narrower screen makes more rows of the same lines. The oldest go, as when they scroll off.
#[test]
fn the_scrollback_keeps_its_limit_when_lines_wrap_again() {
    let mut t = Term::new(80, 24);
    for n in 0..SB_CAP {
        t.feed(format!("{n:05}{}\r\n", line(55)).as_bytes());
    }
    t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07ls\r\n\x1b]133;C\x07out\r\n\x1b]133;D;0\x07end");
    let last = t.sb_base_abs + (t.sb_count() + t.cy) as u64;
    t.resize(45, 11);
    assert_eq!((t.sb_count(), abs_row(&t, t.cmds[0].output_abs)), (SB_CAP, "out".into()));
    let now = t.sb_base_abs + (t.sb_count() + t.cy) as u64;
    assert!(now > last && t.sb_base_abs > 0 && abs_row(&t, now) == "end");
    // The rows are in order and whole.
    let rows = t.sb_count() as u64 + t.cy as u64 - 2;
    let all = t.extract_clean_span(t.sb_base_abs, t.sb_base_abs + rows - 1, 0, None, None).unwrap();
    let whole: Vec<&str> = all.lines().filter(|l| l.len() == 60).collect();
    assert!(whole.len() >= SB_CAP / 2 - 1);
    for (n, l) in (0..SB_CAP).rev().zip(whole.iter().rev()) {
        assert_eq!(*l, format!("{n:05}{}", line(55)));
    }
}

// The parser.

/// ECMA-35 13.2: an escape sequence can have intermediate bytes, 02/00 to 02/15, before
/// its final byte. `ESC % G` (use UTF-8) and `ESC # 8` print nothing of themselves.
#[test]
fn escape_sequences_with_an_intermediate_print_nothing() {
    for op in ["\x1b%G", "\x1b%@", "\x1b F", "\x1b#3", "\x1b-A", "\x1b.A"] {
        let mut t = Term::new(53, 12);
        t.feed(op.as_bytes());
        assert_eq!((text(&t, 0), t.cx), (String::new(), 0), "{op:?}");
    }
}

/// ECMA-48 8.3.6 CAN, and VT510: CAN and SUB end a sequence that is not complete.
#[test]
fn can_and_sub_end_a_sequence() {
    for end in ["\x18", "\x1a"] {
        let mut t = Term::new(53, 12);
        t.feed(format!("\x1b[31{end}5Cx").as_bytes());
        assert!(text(&t, 0).ends_with("5Cx"), "{end:?}\n{}", snapshot(&t));
    }
}

/// STD-070 and VT510: a C0 control inside a sequence runs at once, then the sequence goes
/// on. vttest checks it too.
#[test]
fn controls_inside_a_sequence_run() {
    let mut t = Term::new(53, 12);
    t.feed(b"\x1b[1;11H\x1b[2\x08C");
    assert_eq!(t.cx, 11);
}

/// ECMA-48 8.3.89: ESC cannot be part of an OSC, so one that is not ST ends it and starts a
/// new sequence. If not, a title that is cut off hides all output up to the next BEL or ST.
#[test]
fn an_escape_sequence_ends_an_unclosed_osc() {
    let mut t = Term::new(53, 12);
    t.feed(b"\x1b]0;cut off\x1b[2;1Hhello\r\nworld");
    assert_eq!((text(&t, 1), text(&t, 2)), ("hello".into(), "world".into()));
}

/// An OSC of 512 bytes runs whole. Each of them needs its end: the title has its text there,
/// the query its last colour, and a link must not leave its end on the screen.
#[test]
fn a_long_osc_runs_whole() {
    let padded = |start: &str, end: &str| {
        let fill = "é".repeat((512 - start.len() - end.len()) / 2);
        format!("{start}{fill}{end}")
    };
    for end in ["\x07", "\x1b\\"] {
        let mut t = Term::new(53, 12);
        t.feed(format!("\x1b]{}{end}", padded("0;", "the end.")).as_bytes());
        assert_eq!(t.title, "the end.");
        let link = padded("8;;https://10.55.0.1/", "/a.");
        t.feed(format!("\x1b]{link}{end}link\x1b]8;;{end}").as_bytes());
        assert_eq!((text(&t, 0), t.title.as_str()), ("link".into(), "the end."));
        let query = format!("4;{}7;?", "1;x;".repeat(127));
        t.feed(format!("\x1b]{query}{end}").as_bytes());
        assert_eq!(query.len(), 513);
        assert!(t.replies.starts_with(b"\x1b]4;7;rgb:"), "{:?}", t.replies.escape_ascii());
    }
}

/// An OSC past the limit does nothing at all, however it ends. Its start alone would be another
/// command: another title, exit code or answer. The one that comes next runs.
#[test]
fn an_osc_past_the_limit_is_dropped_whole() {
    let fits = 4096;
    for end in ["\x07", "\x1b\\", "\x18", "\x1a", "\x1b\x18"] {
        let mut t = Term::new(53, 12);
        t.feed(b"\x1b]0;old\x07\x1b]133;A\x07$ \x1b]133;B\x07ls\r\n\x1b]133;C\x07");
        let before = snapshot(&t);
        for start in ["0;new", "2;new", "8;;http://10.55.0.1/", "133;D;1;", "4;1;?;", "11;?;"] {
            for len in [fits + 1, 3 * fits] {
                let fill = "x".repeat(len - start.len());
                t.feed(format!("\x1b]{start}{fill}{end}").as_bytes());
                assert_eq!((snapshot(&t), t.title.as_str()), (before.clone(), "old"), "{start}");
                assert_eq!(t.cmds[0].state, CmdState::Running, "{start}");
                assert!(t.replies.is_empty(), "{start}");
            }
        }
        t.feed(b"\x1b]0;new\x07ok");
        assert_eq!((t.title.as_str(), text(&t, 1)), ("new", "ok".into()), "{end:?}");
    }
    // One that is as long as the limit runs.
    let mut t = Term::new(53, 12);
    t.feed(format!("\x1b]0;{}end\x07", "é".repeat((fits - 5) / 2)).as_bytes());
    assert_eq!(t.title, "end");
}

/// ECMA-48 8.3.89 again, for an OSC that is past the limit: the sequence that ends it runs, and
/// so does an OSC that starts there.
#[test]
fn an_escape_sequence_ends_an_osc_past_the_limit() {
    let long = format!("\x1b]0;{}", "x".repeat(5000));
    let mut t = Term::new(53, 12);
    t.feed(format!("{long}\x1b[3;5Hhello").as_bytes());
    assert_eq!((text(&t, 2), t.title.as_str()), ("    hello".into(), ""));
    t.feed(format!("{long}\x1b]0;next\x07").as_bytes());
    assert_eq!(t.title, "next");
    assert!((0..12).all(|r| !text(&t, r).contains('x')), "{}", snapshot(&t));
}

/// ECMA-48 8.3.27 and 8.3.143: the same for the other strings, which do get it right.
#[test]
fn an_escape_sequence_ends_the_other_strings() {
    for start in ["\x1bPz", "\x1b_G", "\x1b^", "\x1bX", "\x1bP1;2;3q"] {
        let mut t = Term::new(53, 12);
        t.feed(format!("{start}junk\x1b[2;1Hhello").as_bytes());
        assert_eq!((text(&t, 0), text(&t, 1)), (String::new(), "hello".into()), "{start:?}");
    }
}

/// ECMA-48 8.3.6 and 8.3.148: CAN and SUB end a string too, and nothing of it runs.
#[test]
fn can_and_sub_cancel_a_string() {
    for start in ["\x1b]0;", "\x1bP+q", "\x1bPq", "\x1b_G", "\x1b^"] {
        for end in ["\x18", "\x1a", "\x1b\x18"] {
            let mut t = Term::new(53, 12);
            t.feed(format!("{start}524742{end}ok\x07\x1b\\").as_bytes());
            assert_eq!((text(&t, 0), t.title.as_str()), ("ok".into(), ""), "{start:?} {end:?}");
            assert!(t.replies.is_empty(), "{start:?} {end:?}");
        }
    }
}

/// ctlseqs: xterm lets BEL end an OSC, but no other string. ST ends all of them, also when
/// a string starts right after one that was cut off.
#[test]
fn bel_ends_only_an_osc() {
    for (bytes, title, row) in [
        ("\x1b]0;a\x07b", "a", "b"),
        ("\x1b]0;a\x1b\\b", "a", "b"),
        ("\x1bPza\x07b\x1b\\c", "", "c"),
        ("\x1b_xa\x07b\x1b\\c", "", "c"),
        ("\x1b]0;a\x1b]0;b\x07c", "b", "c"),
        ("\x1bPza\x1b\x1b]0;b\x07c", "b", "c"),
        ("\x1b]0;a\x1b[mb", "", "b"),
    ] {
        let mut t = Term::new(53, 12);
        t.feed(bytes.as_bytes());
        assert_eq!((t.title.as_str(), text(&t, 0).as_str()), (title, row), "{bytes:?}");
    }
}

/// VT510: DEL in the text is ignored. It is not a backspace.
#[test]
fn del_is_ignored() {
    let mut t = Term::new(53, 12);
    t.feed(b"ab\x7fc");
    assert_eq!(text(&t, 0), "abc");
}

/// Unicode core specification 3.9, table 3-7 and D93b: bytes that are not UTF-8 show as
/// U+FFFD, so the user sees that something was there.
#[test]
fn bad_utf8_shows_as_the_replacement_character() {
    for (bytes, want) in [
        (&b"a\xffb"[..], "a\u{FFFD}b"),
        (b"a\x80b", "a\u{FFFD}b"),
        (b"a\xe4\xb8b", "a\u{FFFD}b"),
        (b"a\xe4\xb8\r\nb", "a\u{FFFD}"),
    ] {
        let mut t = Term::new(53, 12);
        t.feed(bytes);
        assert_eq!(text(&t, 0), want, "{bytes:?}");
    }
}

/// Unicode core specification 3.9: a longer form of a character is not UTF-8. `C0 AF`
/// must never read as `/`.
#[test]
fn overlong_utf8_is_not_decoded() {
    for bytes in [&b"\xc0\xaf"[..], b"\xe0\x80\xaf", b"\xf0\x80\x80\xaf", b"\xe0\x80\x9b"] {
        let mut t = Term::new(53, 12);
        t.feed(bytes);
        let row = text(&t, 0);
        assert!(!row.contains(['/', '\x1b']), "{bytes:?} gave {row:?}");
    }
}

// What terminfo promises.

/// terminfo `rep`, ECMA-48 8.3.103 REP: repeat the character before. ncurses uses it for
/// runs, such as the line of a box.
#[test]
fn rep_repeats_the_last_character() {
    let mut t = Term::new(53, 12);
    t.feed(b"a-\x1b[9bz");
    assert_eq!(text(&t, 0), "a----------z");
}

/// ECMA-48 8.3.103 defines REP only right after a character. As in xterm and VTE, a control
/// or a sequence in between, also another REP, leaves nothing to repeat.
#[test]
fn rep_repeats_nothing_after_a_control() {
    for between in ["\r", "\x07", "\x1b[m", "\x1b(B", "\x1b7", "\x1b]0;x\x07", "\x1b[\x18"] {
        let mut t = Term::new(53, 12);
        t.feed(format!("a{between}\x1b[5b").as_bytes());
        assert_eq!(text(&t, 0), "a", "{between:?}");
    }
    let mut t = Term::new(53, 12);
    t.feed(b"\x1b[5ba\x1b[2b\x1b[2b\x1b[0b.");
    assert_eq!(text(&t, 0), "aaa.");
}

/// The repeated character goes through the same steps as one that is sent: the character set,
/// the pen, the width, insert mode and the wrap.
#[test]
fn rep_prints_as_text_does() {
    for (rep, sent) in [
        ("\x1b(0q\x1b[4b", "\x1b(0qqqqq".to_string()),
        ("\x1b[1;31m中\x1b[30b", format!("\x1b[1;31m{}", "中".repeat(31))),
        ("end\r\x1b[4hx\x1b[2b", "end\r\x1b[4hxxx".into()),
        ("\x1b[?7lx\x1b[99b", format!("\x1b[?7l{}", "x".repeat(100))),
        ("\x1b[12;50Hx\x1b[60b", format!("\x1b[12;50H{}", "x".repeat(61))),
    ] {
        let (mut a, mut b) = (Term::new(53, 12), Term::new(53, 12));
        a.feed(rep.as_bytes());
        b.feed(sent.as_bytes());
        assert_eq!(snapshot(&a), snapshot(&b), "{rep:?}");
    }
}

/// A count as large as it gets fills the screen, and is done at once.
#[test]
fn rep_with_a_huge_count_only_fills_the_screen() {
    let mut t = Term::new(80, 24);
    t.feed("x\x1b[2147483647b".repeat(100).as_bytes());
    assert!(t.sb_count() <= 100 * 24 + 1);
    assert_eq!(text(&t, 23), "x".repeat(text(&t, 23).len()));
}

/// terminfo `smir` and `rmir`, ECMA-48 7.2.10 IRM: insert mode.
#[test]
fn insert_mode_moves_the_rest_of_the_row() {
    let mut t = Term::new(53, 12);
    t.feed(b"abc\r\x1b[4hXY\x1b[4lZ");
    assert_eq!(text(&t, 0), "XYZbc");
}

/// VT510 IRM: what goes past the last column is lost, and a wide character moves the row by
/// two. As xterm does it (`InsertChar`), no half of a wide character stays at either edge, and
/// a pending wrap comes first.
#[test]
fn insert_mode_keeps_wide_characters_whole() {
    let abc = line(53);
    for (row, op, first, second) in [
        // Between two characters, then in the middle of one.
        ("中文c", "\x1b[1;3HX", "中X文c".into(), "next"),
        ("中文c", "\x1b[1;4HX", "中 X c".into(), "next"),
        ("abc", "\x1b[1;2H文", "a文bc".into(), "next"),
        ("中文c", "\x1b[1;2H한", " 한 文c".into(), "next"),
        // At the right edge the row ends in `z中`, and one column is not enough for it.
        ("\x1b[1;51Hz中", "\x1b[1;1HX", format!("X{}z", " ".repeat(50)), "next"),
        (&abc, "\x1b[1;1HX", format!("X{}", &abc[..52]), "next"),
        (&abc, "\x1b[1;1H文", format!("文{}", &abc[..51]), "next"),
        // In the last column, with a wrap pending and without, and when it is too small.
        (&abc, "X", abc.clone(), "Xnext"),
        (&abc, "文", abc.clone(), "文next"),
        (&abc, "\x1b[1;53HX", format!("{}X", &abc[..52]), "next"),
        (&abc, "\x1b[1;53H文", abc[..52].into(), "文next"),
    ] {
        let mut t = Term::new(53, 12);
        t.feed(format!("\x1b[2;1Hnext\x1b[H{row}\x1b[4h{op}").as_bytes());
        assert_eq!((text(&t, 0), text(&t, 1)), (first, second.into()), "{row:?} {op:?}");
        wide_pairs(&t).unwrap();
    }
}

/// VT510 DECSTR and RIS end insert mode, and CUP does not.
#[test]
fn resets_end_insert_mode() {
    for (op, want) in [("\x1b[H", "Xabc"), ("\x1b[!p\x1b[H", "Xbc"), ("\x1bcabc\r", "Xbc")] {
        let mut t = Term::new(53, 12);
        t.feed(format!("abc\x1b[4h{op}X").as_bytes());
        assert_eq!(text(&t, 0), want, "{op:?}");
    }
}

/// terminfo `hts`, `tbc` and `cbt`, ECMA-48 8.3.62, 8.3.154 and 8.3.7: `tabs -4` sets
/// stops, and ncurses goes back with CBT.
#[test]
fn tab_stops_can_be_set_cleared_and_used_backwards() {
    let mut t = Term::new(53, 12);
    t.feed(b"\x1b[3g\x1b[5G\x1bH\x1b[21G\x1bH\r\t");
    assert_eq!(t.cx, 4);
    t.feed(b"\t");
    assert_eq!(t.cx, 20);
    t.feed(b"\x1b[Z");
    assert_eq!(t.cx, 4);
}

/// ECMA-48 8.3.10 CHT and 8.3.7 CBT take a count, and stop at the edge of the screen. The
/// default stops are 8 columns apart.
#[test]
fn cht_and_cbt_take_a_count() {
    for (from, op, to) in [
        (1, "\x1b[I", 8),
        (1, "\x1b[0I", 8),
        (9, "\x1b[3I", 32),
        (9, "\x1b[99999I", 52),
        (53, "\x1b[Z", 48),
        (9, "\x1b[Z", 0),
        (10, "\x1b[Z", 8),
        (53, "\x1b[3Z", 32),
        (53, "\x1b[99999Z", 0),
    ] {
        let mut t = Term::new(53, 12);
        t.feed(format!("\x1b[2;{from}H{op}").as_bytes());
        assert_eq!(cursor(&t), (to, 1, false), "{op:?} from column {from}");
    }
}

/// STD-070: like HT, a tab in either direction resets the LCF.
#[test]
fn cht_and_cbt_reset_the_wrap() {
    moves_to("\x1b[I", (LAST, 1));
    let mut t = at_margin(53, 12);
    t.feed(b"\x1b[ZZ");
    assert_eq!((ch(&t, 1, 48), cursor(&t)), ('Z', (49, 1, false)));
}

/// ECMA-48 8.3.154 TBC: 0 clears the stop at the cursor only. The values for line tabs do
/// nothing.
#[test]
fn tbc_clears_only_what_it_names() {
    let stops = |ops: &str| {
        let mut t = Term::new(45, 11);
        t.feed(format!("\x1b[17G{ops}\r").as_bytes());
        let mut at = Vec::new();
        while t.cx < 44 {
            t.feed(b"\t");
            at.push(t.cx);
        }
        at
    };
    assert_eq!(stops(""), [8, 16, 24, 32, 40, 44]);
    assert_eq!(stops("\x1b[g"), [8, 24, 32, 40, 44]);
    assert_eq!(stops("\x1b[1g\x1b[2g\x1b[9g"), stops(""));
    assert_eq!(stops("\x1b[3g"), [44]);
    assert_eq!(stops("\x1b[3g\x1b[!p"), [44]);
    assert_eq!(stops("\x1b[3g\x1bc"), stops(""));
}

/// A resize keeps the stops, and the columns that a wider screen adds have the default ones.
/// In xterm they do not after TBC 3; this follows VTE.
#[test]
fn a_resize_keeps_the_tab_stops() {
    let mut t = Term::new(53, 12);
    t.feed(b"\x1b[3g\x1b[5G\x1bH\r");
    t.resize(45, 11);
    t.resize(80, 24);
    for x in [4, 56, 64, 72, 79] {
        t.feed(b"\t");
        assert_eq!(t.cx, x);
    }
}

/// terminfo `acsc`, VT510 DEC Special Graphics: ncurses draws the degree sign, the diamond
/// and the scan lines with these.
#[test]
fn dec_special_graphics_are_complete() {
    let mut t = Term::new(53, 12);
    t.feed(b"\x1b(0`afgjklmnopqrstuvwxyz{|}~\x1b(B");
    assert_eq!(text(&t, 0), "◆▒°±┘┐┌└┼⎺⎻─⎼⎽├┤┴┬│≤≥π≠£·");
}

/// ECMA-35 and VT510: SO picks G1, which is ASCII until a program changes it. A stray SO in
/// binary output must not turn the text into lines.
#[test]
fn so_uses_the_g1_character_set() {
    let mut t = Term::new(53, 12);
    t.feed(b"\x0eqx\x0f\x1b)0\x0eqx\x0f");
    assert_eq!(text(&t, 0), "qx─│");
}

/// VT510 SCS: `ESC (` sets G0 and `ESC )` sets G1, whichever of the two is in use. RIS makes
/// both ASCII and goes back to G0.
#[test]
fn g0_and_g1_are_set_apart() {
    let mut t = Term::new(53, 12);
    t.feed(b"\x1b)0q\x0eq\x1b(0\x1b)Bq\x0fq\x1b(Bq");
    assert_eq!(text(&t, 0), "q─q─q");
    t.feed(b"\x1b(0\x1b)0\x0e\x1bcq\x0eq");
    assert_eq!(text(&t, 0), "qq");
}

/// ECMA-48 8.3.35 DSR: `CSI 5 n` asks if the terminal is ready, and it says `CSI 0 n`.
#[test]
fn dsr_reports_that_the_terminal_is_ready() {
    let mut t = Term::new(53, 12);
    t.feed(b"\x1b[5n");
    assert_eq!(String::from_utf8_lossy(&t.replies), "\x1b[0n");
}

/// ctlseqs, as xterm, VTE and kitty do it: EL 0 cuts the row, so it does not run on into the
/// next one. If it does, copied text joins two lines with a gap between them.
#[test]
fn el0_ends_the_soft_wrap_of_the_row() {
    let mut t = Term::new(53, 12);
    t.feed(format!("{}\x1b[1;10H\x1b[K", line(60)).as_bytes());
    assert!(!t.row_wrapped[0], "{}", snapshot(&t));
}

/// VTE (`clear_above_current`): when the first row is erased, the saved line above it does
/// not run on into the next text there.
#[test]
fn ed1_and_ed2_end_the_soft_wrap_of_the_last_saved_line() {
    for op in ["\x1b[2;1H\x1b[1J", "\x1b[2J"] {
        let mut t = Term::new(53, 12);
        t.feed(format!("{}{}", line(60), "\r\n".repeat(11)).as_bytes());
        assert!(t.vrow(0).unwrap().wrapped && t.sb_count() == 1);
        t.feed(op.as_bytes());
        assert!(!t.vrow(0).unwrap().wrapped, "{op:?}");
    }
}

/// VTE (`scroll_text_up`, `scroll_text_down`): rows that move away from each other, or next to
/// a new one, are not one line any more, and those that move together still are.
#[test]
fn rows_that_move_apart_end_the_soft_wrap() {
    // Two lines on two rows each, in rows 2 to 5 of the screen.
    let lines = format!("\x1b[2;1H{}\x1b[4;1H{}", line(60), line(60).to_uppercase());
    for (op, want) in [
        ("", vec![1, 3]),
        // IL, DL and scrolling from the second row of a line.
        ("\x1b[3;1H\x1b[L", vec![4]),
        ("\x1b[3;1H\x1b[M", vec![2]),
        ("\x1b[2;1H\x1b[L", vec![2, 4]),
        ("\x1b[2;1H\x1b[2M", vec![1]),
        ("\x1b[3;12r\x1b[S", vec![2]),
        ("\x1b[3;12r\x1b[T", vec![4]),
        ("\x1b[3;12r\x1b[3;1H\x1bM", vec![4]),
        ("\x1b[3;12r\x1b[12;1H\n", vec![2]),
        // The bottom margin between two rows of a line.
        ("\x1b[1;4r\x1b[S", vec![0]),
        ("\x1b[1;4r\x1b[T", vec![2]),
        ("\x1b[2;4r\x1b[2;1H\x1b[M", vec![]),
        ("\x1b[1;4r\x1b[99S", vec![]),
        // On the whole screen.
        ("\x1b[T", vec![2, 4]),
    ] {
        let mut t = Term::new(53, 12);
        t.feed(format!("{lines}{op}").as_bytes());
        let wrapped: Vec<usize> = (0..12).filter(|&r| t.row_wrapped[r]).collect();
        assert_eq!(wrapped, want, "{op:?}\n{}", snapshot(&t));
        let saved = t.sb_count();
        assert!(op != "\x1b[1;4r\x1b[99S" || !t.vrow(saved - 1).unwrap().wrapped, "{op:?}");
    }
    // The first row goes on in the scrollback.
    for (op, wrapped) in [("", true), ("\x1b[H\x1b[L", false), ("\x1b[H\x1bM", false)] {
        let mut t = Term::new(53, 12);
        t.feed(format!("{}{}{op}", line(60), "\r\n".repeat(11)).as_bytes());
        assert_eq!((t.sb_count(), t.vrow(0).unwrap().wrapped), (1, wrapped), "{op:?}");
    }
}

/// The text of a command, as the log and the copy of it have it: from OSC 133 B to C.
fn typed(t: &Term, b: &term::CmdBlock) -> String {
    t.extract_clean_span(b.input_abs, b.output_abs - 1, b.input_col, None, None).unwrap()
}

/// OSC 133 B after a prompt that fills its row: the command starts in the first column of the
/// next one, where its first character goes. On the last row that one comes in when the screen
/// scrolls, and the row numbers go on.
#[test]
fn a_command_after_a_full_prompt_starts_on_the_next_row() {
    let prompt = line(53);
    for row in [0, 5, 10, 11] {
        for command in ["ls -l", "x", &line(60), &line(53)] {
            let mut t = Term::new(53, 12);
            // Older text, which must not come into the command.
            t.feed("old\r\n".repeat(11).as_bytes());
            t.feed(format!("\x1b[{};1H\x1b]133;A\x07{prompt}\x1b]133;B\x07", row + 1).as_bytes());
            assert_eq!(cursor(&t), (52, row, true));
            let start = t.rows_saved() + row as u64 + 1;
            let b = &t.cmds[0];
            assert_eq!((b.prompt_abs, b.input_abs, b.input_col), (start - 1, start, 0));
            t.feed(format!("{command}\x1b[K").as_bytes());
            let first = t.vrow((start - t.sb_base_abs) as usize).unwrap();
            assert_eq!((first.cells[0].ch, first.cmd_id), (command.as_bytes()[0].into(), 1));
            t.feed(b"\r\n\x1b]133;C\x07out\r\n\x1b]133;D;0\x07");
            let b = &t.cmds[0];
            assert_eq!(b.command_text.as_deref(), Some(command), "on row {row}");
            assert_eq!(typed(&t, b), format!("{command}\n"));
            assert_eq!(b.preview, command[..command.len().min(35)]);
            let out = t.extract_clean_span(b.output_abs, b.end_abs, 0, b.end_col, None);
            assert_eq!(out.as_deref(), Some("out\n"));
            // The prompt is one line with the command.
            assert!(t.vrow((b.prompt_abs - t.sb_base_abs) as usize).unwrap().wrapped);
        }
    }
}

/// The same with nothing typed: the output starts there, and the command has no text.
#[test]
fn enter_after_a_full_prompt_is_an_empty_command() {
    for row in [0, 5, 11] {
        let mut t = Term::new(53, 12);
        t.feed("old\r\n".repeat(11).as_bytes());
        let prompt = line(53);
        t.feed(format!("\x1b[{};1H\x1b]133;A\x07{prompt}\x1b]133;B\x07", row + 1).as_bytes());
        t.feed(b"\r\n\x1b]133;C\x07\x1b[Kout\r\n\x1b]133;D;0\x07");
        let b = &t.cmds[0];
        assert_eq!((b.command_text.as_deref(), b.preview.as_str()), (Some(""), ""), "row {row}");
        let out = t.extract_clean_span(b.output_abs, b.end_abs, 0, b.end_col, None);
        assert_eq!(out.as_deref(), Some("out\n"));
    }
}

/// Between B and the first character, the start of the command goes with the cursor to each
/// width. It is behind the prompt where that does not fill its row any more.
#[test]
fn a_resize_moves_the_start_of_a_command_with_the_cursor() {
    for sizes in [&[80][..], &[45], &[45, 80], &[80, 45, 53], &[53, 30], &[27, 53]] {
        for (above, len) in [(0, 53), (11, 53), (20, 53), (11, 106), (3, 45)] {
            let mut t = Term::new(53, 12);
            let prompt = line(len);
            t.feed("old\r\n".repeat(above).as_bytes());
            t.feed(format!("\x1b]133;A\x07{prompt}\x1b]133;B\x07").as_bytes());
            for &cols in sizes {
                t.resize(cols, 12);
                let at = t.rows_saved() + t.cy as u64;
                let want = if t.wrap_pending() { (at + 1, 0) } else { (at, t.cx) };
                let b = &t.cmds[0];
                assert_eq!((b.input_abs, b.input_col), want, "{len} at {cols} of {sizes:?}");
            }
            t.feed(b"make all\r\n\x1b]133;C\x07out\r\n\x1b]133;D;0\x07");
            let b = &t.cmds[0];
            assert_eq!(b.command_text.as_deref(), Some("make all"), "{sizes:?} {len}");
            // The preview is what fits in the first row.
            assert!("make all".starts_with(&b.preview) && !b.preview.is_empty(), "{:?}", b.preview);
            t.resize(53, 12);
            assert_eq!(typed(&t, &t.cmds[0]), "make all\n", "{sizes:?} {len}");
        }
    }
}

/// With a row below the scroll region, the new row comes in above that one.
#[test]
fn a_command_after_a_full_prompt_starts_above_a_footer() {
    let mut t = Term::new(53, 12);
    t.feed(format!("\x1b[12;1Hfoot\x1b[1;11r\x1b[11;1H\x1b]133;A\x07{}", line(53)).as_bytes());
    t.feed(b"\x1b]133;B\x07make\r\n\x1b]133;C\x07out\r\n\x1b]133;D;0\x07");
    let b = &t.cmds[0];
    assert_eq!((b.command_text.as_deref(), typed(&t, b)), (Some("make"), "make\n".into()));
    assert_eq!(text(&t, 11), "foot");
}

/// A and C with a wrap pending: the output before A filled its row and had no line end, so the
/// next prompt starts below it, and all of the output is still in its block. The row of the
/// prompt gets the mark, and the output does not run on in it.
#[test]
fn a_prompt_after_a_full_row_of_output_starts_on_the_next_row() {
    for above in [0, 5, 20] {
        // With and without a D before the next A.
        for end in ["\x1b]133;D;0\x07", ""] {
            let mut t = Term::new(53, 12);
            t.feed("old\r\n".repeat(above).as_bytes());
            let (out, prompt) = (line(53), "\x1b]133;A\x07$ \x1b]133;B\x07");
            t.feed(format!("{prompt}ls\r\n\x1b]133;C\x07{out}{end}{prompt}id").as_bytes());
            let (a, b) = (&t.cmds[0], &t.cmds[1]);
            assert_eq!((a.end_abs, b.prompt_abs), (a.output_abs, a.output_abs + 1));
            let copied = t.extract_clean_span(a.output_abs, a.end_abs, 0, a.end_col, None);
            assert_eq!(copied, Some(format!("{out}\n")));
            let row = t.vrow((b.prompt_abs - t.sb_base_abs) as usize).unwrap();
            assert_eq!((row.marks & MARK_PROMPT, row.cmd_id), (MARK_PROMPT, 2));
            let above = t.vrow((a.output_abs - t.sb_base_abs) as usize).unwrap();
            assert_eq!((above.marks & MARK_PROMPT, above.cmd_id, above.wrapped), (0, 1, false));
        }
    }
    // C right after a command that fills its row.
    let mut t = Term::new(53, 12);
    let command = line(51);
    t.feed(format!("\x1b]133;A\x07$ \x1b]133;B\x07{command}\x1b]133;C\x07out").as_bytes());
    let b = &t.cmds[0];
    assert_eq!((b.command_text.as_ref(), b.output_abs), (Some(&command), b.input_abs + 1));
}

/// OSC 133 A starts a prompt, and C an output, on a line of its own. zsh prints `%` and a
/// row of spaces before the prompt, to go to the next row when the output had no line end.
#[test]
fn a_prompt_is_not_part_of_the_line_above() {
    let mut t = Term::new(53, 12);
    let sp = format!("%{}\r \r", " ".repeat(52));
    t.feed(format!("\x1b]133;C\x07out{sp}\x1b]133;D;0\x07").as_bytes());
    assert!(t.row_wrapped[0]);
    t.feed(b"\x1b]133;A\x07$ ");
    assert!(!t.row_wrapped[0], "{}", snapshot(&t));
    assert_eq!((text(&t, 0), text(&t, 1)), ("out%".into(), "$".into()));
}

/// xterm and VTE: DCH takes the end of the row away from the next one, and ICH does not.
#[test]
fn dch_ends_the_soft_wrap_of_the_row() {
    let mut t = Term::new(53, 12);
    t.feed(format!("{}\x1b[1;1H\x1b[@", line(60)).as_bytes());
    assert!(t.row_wrapped[0], "{}", snapshot(&t));
    t.feed(b"\x1b[P");
    assert!(!t.row_wrapped[0], "{}", snapshot(&t));
}

// What programs on the device send.

/// Issue #15: `dst` writes its prompt, fills the row and sends EL 0. The character just
/// typed must show.
#[test]
fn dst_shows_the_last_character_of_a_full_prompt() {
    let mut t = Term::new(53, 12);
    let typed = line(51);
    t.feed(format!("\x1b[1;33m> \x1b[0m{typed}\x1b[K").as_bytes());
    assert_eq!(text(&t, 0), format!("> {typed}"));
}

/// GNU grep `--color` sends EL 0 after each SGR. A match that ends in the last column must
/// keep its last character, and the text after it goes on in the next row.
#[test]
fn grep_shows_a_match_that_ends_in_the_last_column() {
    let mut t = Term::new(53, 12);
    let before = "x".repeat(48);
    t.feed(format!("{before}\x1b[01;31m\x1b[Kmatch\x1b[m\x1b[Ktail\r\n").as_bytes());
    assert_eq!((text(&t, 0), text(&t, 1)), (format!("{before}match"), "tail".into()));
}

/// Synchronized output, mode 2026: a program that dies after `CSI ? 2026 h` must not stop
/// the screen. This terminal ignores the mode, so there is nothing to time out.
#[test]
fn an_unclosed_synchronized_update_does_not_stall() {
    let mut t = Term::new(53, 12);
    t.feed(b"\x1b[?2026hframe\x1b[6n");
    assert_eq!((text(&t, 0), &t.replies[..]), ("frame".into(), &b"\x1b[1;6R"[..]));
}

// Safety.

/// ctlseqs DECRQCRA reads the screen back as checksums, so a file shown with `cat` could
/// learn what is on it. Without the `test-queries` feature it gets no answer.
#[cfg(not(feature = "test-queries"))]
#[test]
fn decrqcra_gets_no_answer() {
    let mut t = Term::new(53, 12);
    t.feed(b"secret\x1b[1;1;1;1;1;1*y\x1b[1;0;1;1;12;53*y\x1b[*y");
    assert!(t.replies.is_empty(), "{:?}", String::from_utf8_lossy(&t.replies));
    assert_eq!(text(&t, 0), "secret");
}

/// The scrollback has a fixed size, whatever a program prints.
#[test]
fn the_scrollback_is_bounded() {
    let mut t = Term::new(53, 12);
    t.feed("x\n".repeat(SB_CAP * 2).as_bytes());
    assert_eq!(t.sb_count(), SB_CAP);
}
