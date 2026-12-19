# Reading Long CLI Output in `cz-term` and `ov`

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Reading Long CLI Output in `cz-term` and `ov`

`cz-term` keeps a 2,048-line scrollback buffer so long command outputs remain readable on the `320x170` screen. `OSC 133` is a protocol that marks command boundaries. Interactive Zsh and Bash sessions send `OSC 133` marks by default. `cz-term` draws a thin color bar next to each command (green for exit `0` and red for errors).

In live typing mode, keys `4` through `8` always type digits `4` through `8`. `Fn` is a sticky layer key on the keypad. To run a bottom bar action, tap `Fn`, hold `Ctrl` or `Opt`, and press `4` through `8`:

- Open help and configuration: Press `Fn + H` (`[HELP]`), `Ctrl + F8`, or `Opt + F8` to open `?HLP`.
- Paste a recent value: Press `Fn + V`, or `Ctrl + Shift + V` on an external keyboard. Left and Right change the type. Up and Down select a value. `Enter` pastes the value, but does not run it. To cancel, press `Esc`. `Fn + V` also works in `Looking Glass` and `Net Map`, where it opens the input field and turns on direct keyboard input. To cancel in these apps, press `Backspace`.
- Open or switch sessions: Press `Fn + T` for a new shell session, or `Fn + G` for the [session list](#sessions) (`Ctrl + Shift + T` and `Ctrl + Shift + G` on an external keyboard).
- Jump to the previous command: Press `Fn + W`, `Ctrl + F4`, or `Opt + F4` (`<CMD`).
- Open the last output in `ov`: Press `Fn + E`, `Ctrl + F5`, or `Opt + F5` (`->OV`).
- Change the font size: Press `Ctrl + F6` or `Opt + F6` (`F9` for `80x24`, `F11` for `PF12`, `F12` for `PF15`). From a shell script, `cz-term80` also opens `cz-term --80`.
- Change the bar layout: Press `Ctrl + F2` or `Opt + F2` to cycle `Bottom HUD`, `Top+Bottom`, and `Fullscreen`.
- Change the color theme: Press `Ctrl + F3` or `Opt + F3` to cycle themes.
- Pause and review history: Press `Fn + Q`, `Ctrl + F7`, or `Opt + F7` to enter `DECK` mode.
- Switch to another app: Press `Opt + Tab`. The terminal goes behind the App Switcher, and the programs in it keep running. Select its card to come back to it. `Tab` alone stays with the shell for completion.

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
- Close `ov`: Press `q` or `Esc` to return to `cz-term`.

`tldr` (`tealdeer`) shows short examples of how to use a command. It uses a compact layout so examples fit on the `320x170` screen:

- Install it: Go to `Menu -> Settings -> Apps & Updates -> Extra Packages -> tldr Pages`. The install downloads the English pages from GitHub, so the device must be able to reach `github.com`. After that, `tldr` works without internet access.
- Look up examples for a tool: Run `tldr nmap`, `tldr ip`, or `tldr tcpdump`.
- Open a long page in `ov`: Press `Fn + E` in `cz-term`, or run `tldr --pager nmap`.
- Get new pages: If the device is online, run `tldr --update`.

`man` pages are an extra package too: install `Man Pages` from the same list. When you run a command from `Extra Packages` that is not installed, such as `man`, `git`, or `rg`, the shell tells you which row installs it.

## Sessions

`cz-term` can keep up to six shell sessions open, one on the screen at a time. With more than one, the left end of the bottom bar shows which one you see, for example `2/3`.

- Go back to the session you used before: Press `Fn + G`, then `Enter`.
- Select a session: In the list, press its number, or use Up and Down and then `Enter`.
- End a session and the programs in it: Type `exit`, or select it in the list and press `Backspace` two times.

[`zmx`](https://github.com/neurosnap/zmx) keeps the sessions running when you close the terminal (hold `Esc` for `2.8s`, or press `Ctrl + F10`) and when `czctl` restarts. They end when the device restarts or turns off. When you open the terminal again, the text of the last session comes back, but `DECK` mode finds only new commands, and pictures are gone.

To use a session from a computer, attach to it over SSH. The list shows its name in the top right corner. To leave it, press `Ctrl + \`:

```bash
ssh -t kali@10.55.0.1 zmx attach term1
```

The session takes the size of the terminal where you typed last. If lines look broken on the other one, press a key there.

## Pictures, Wide Characters, and the Web Browser

`cz-term` shows more than plain text:

- Text styles: bold, dim, italic, underline (single, double, curly, and dotted), strikethrough, overline, and 256 or 24-bit colors.
- Wide characters: Chinese, Japanese, Korean, and other characters that ProFont does not have come from Noto Sans CJK and DejaVu. The `LANG` setting picks the Chinese, Japanese, or Korean glyph style.
- Pictures: programs can show images with the kitty graphics protocol or with sixel. Pictures move with the text when it scrolls.
- Queries: `cz-term` tells programs its size in cells and pixels, its colors, and its version, so programs can size their images to fit.

[Chawan](https://chawan.net/) (`cha`) is a text web browser that uses these features. It shows page layouts, colors, and images in the terminal:

<p align="center">
  <img src="media/screen-web-browser.png" width="380" alt="Chawan showing xkcd.com in cz-term" />
</p>

- Install it: Go to `Menu -> Web Browser -> Install Browser`, or `Menu -> Settings -> Apps & Updates -> Extra Packages -> Web Browser`. It needs a network connection, and the menu shows how much disk it takes.
- Open it from the handheld shell: Go to `Menu -> Web Browser`, then select `Start Page`, `Bookmarks`, `Browser Help`, or `Browser Settings`.
- Open it from a shell: Run `cz-browser` for the start page, or `cz-browser URL` for a page.
- The start page has a search box and your bookmarks. To add the open page to your bookmarks, press `Opt + A`. To see them all, press `Opt + B`. The bookmarks are in `~/.local/share/chawan/bookmark.md`.
- While Chawan runs, the bottom bar changes to browser keys. Tap `Fn`, hold `Ctrl` or `Opt`, and press `4` (`BACK`), `5` (`URL`), `6` (`LINKS`), or `7` (`SEARCH`). Key `8` still opens `?HLP`. The `Web Browser` menu opens Chawan with this bar. In a terminal that has no bar, press `Ctrl + F2` to show it.
- `LINKS` puts a letter on each link. Type the letters of a link to go to it.
- `SEARCH` opens the URL bar with `search:`. Type words after it to search the web. You can also press `Ctrl + K`.
- In the URL bar, an address opens the page, and words search the web. One word without a dot, `:`, or `/` is a search too, except `localhost`. To open a host name like `router`, type `http://router`.
- Move with the arrow keys or `h`, `j`, `k`, `l`. Press `Enter` to follow a link, `,` and `.` to go back and forward, and `q` to quit. `about:chawan` lists all keys.

Web searches use DuckDuckGo Lite by default. To use a different search engine, go to `Menu -> Web Browser -> Search Engine` and select `DuckDuckGo`, `Bing`, `Brave`, or `Marginalia`. Some networks block some engines. For example, if DuckDuckGo does not load, try Bing. To use another engine, such as a SearXNG server, put its search address in `~/.config/czctl/search_url`, with `%s` for the words. Then select `Custom`. The start page, the `SEARCH` key, and the URL bar all use the selected engine.

On first use, `cz-browser` copies `/etc/czctl/chawan/config.toml` to `~/.config/chawan/config.toml`. Edit that copy to change the browser. For example, set `images = false` to save data and memory. JavaScript is off, as in Chawan's default settings. With `Man Pages` installed, `man cha-config` lists all options.
