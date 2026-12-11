[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Reading Long CLI Output in `cz-term` and `ov`

# Reading Long CLI Output in `cz-term` and `ov`

`cz-term` keeps a 2,048-line scrollback buffer so long command outputs remain readable on the `320x170` screen. `OSC 133` is a protocol that marks command boundaries. Interactive Zsh and Bash sessions send `OSC 133` marks by default. `cz-term` draws a thin color bar next to each command (green for exit `0` and red for errors).

In live typing mode, keys `4` through `8` always type digits `4` through `8`. `Fn` is a sticky layer key on the keypad. To run a bottom bar action, tap `Fn`, hold `Ctrl` or `Opt`, and press `4` through `8`:

- Open help and configuration: Press `Fn + H` (`[HELP]`), `Ctrl + F8`, or `Opt + F8` to open `?HLP`.
- Jump to the previous command: Press `Fn + W`, `Ctrl + F4`, or `Opt + F4` (`<CMD`).
- Open the last output in `ov`: Press `Fn + E`, `Ctrl + F5`, or `Opt + F5` (`->OV`).
- Change the font size: Press `Ctrl + F6` or `Opt + F6` (`F9` for `80x24`, `F11` for `PF12`, `F12` for `PF15`). From a shell script, `cz-term80` also opens `cz-term --80`.
- Change the bar layout: Press `Ctrl + F2` or `Opt + F2` to cycle `Bottom HUD`, `Top+Bottom`, and `Fullscreen`.
- Change the color theme: Press `Ctrl + F3` or `Opt + F3` to cycle themes.
- Pause and review history: Press `Fn + Q`, `Ctrl + F7`, or `Opt + F7` to enter `DECK` mode.

`DECK` mode is a pause mode for command history. In `DECK` mode, keys `4` through `8` work with one tap:

1. Press `4` (`<CMD`) or `5` (`CMD>`) to jump to the previous or next command block.
2. Press `Arrows`, `F/Z/X/C`, or `H/J/K/L` to scroll lines (`u` and `d` scroll a half page).
3. If a wide table wraps across lines, press `7` (`2D PAN`) or `w` to pan left and right.
4. Press `6` (`->OV`), `o`, or `Enter` to open the command output in `ov` (`Shift + 6` opens all history).
5. Press `8` (`LIVE`), `Esc`, or `q` to return to the live shell prompt.

`ov` (`cz-ov`) is the default pager for `PAGER`, `MANPAGER`, `GIT_PAGER`, and `SYSTEMD_PAGER` (`ovs`, `ovt`, `ovn`, and `ovl` aliases). When `cz-term` opens `ov` from `->OV`, `ov` runs in a separate overlay terminal and leaves your shell prompt untouched:

- Jump between sections: Press `Space` or `]` for the next section, and `[` for the previous section.
- List or fold sections: Press `S` for the section list, or press `z` to hide other sections.
- Read wide tables: Press `w` to toggle line wrap, `H` to pin headers, or `a` to align columns.
- Switch view modes or search: Press `p` to pick a preset (`cli`, `man`, `table`, `nmap`, `git`), or `/` to search.
- Close `ov`: Press `q` or `Esc` to return to `cz-term` (or hold `Esc` for `1.2s`).

`tldr` (`tealdeer`) is also preinstalled with an offline cache of Linux and common command examples. It uses a compact layout so examples fit on the `320x170` screen without internet access:

- Look up examples for a tool: Run `tldr nmap`, `tldr ip`, or `tldr tcpdump`.
- Open a long page in `ov`: Press `Fn + E` in `cz-term`, or run `tldr --pager nmap`.
- Refresh the offline cache: If the device is online, run `tldr --update`.
