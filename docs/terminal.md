# Terminal, Sessions and Web Browser

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Terminal, Sessions and Web Browser

`cz-term` keeps 2,048 lines of scrollback. It marks each command with a thin color bar (green for exit `0`, red for errors), so you can jump between commands. The marks use the `OSC 133` protocol, which Zsh and Bash send by default.

## Keyboard Shortcuts

Keys `4` through `8` type digits. To use the bottom bar, tap `Fn` (it stays on for the next key), hold `Ctrl`, and press `4` through `8`. For the bottom bar and the `F` keys, `Alt` works the same as `Ctrl`:

- Open help and configuration (`?HLP`): Press `Fn + H` (`[HELP]`) or `Ctrl + F8`.
- Paste a recent value: Press `Fn + V` (`Ctrl + Shift + V` on an external keyboard).
  - Left and Right change the type, and Up and Down select a value. `Enter` pastes the value, but does not run it. `Esc` cancels.
  - In Terminal, press **`Q`** to show the selected value as a QR code. Scan it with a phone, then press `Esc` to return. This works for short printable ASCII text, including values from QR Scanner. The limit is 90 characters, or 78 for text such as lowercase URLs. Use Web KVM for longer values.
  - `Fn + V` also works in `Looking Glass` and `Net Map`. There, `Backspace` cancels.
- Open or switch sessions: Press `Fn + T` for a new shell session, or `Fn + G` for the [session list](#sessions) (`Ctrl + Shift + T` and `Ctrl + Shift + G` on an external keyboard).
- Jump to the previous command (`<CMD`): Press `Fn + W` or `Ctrl + F4`.
- Open the last output in `ov` (`->OV`): Press `Fn + E` or `Ctrl + F5`.
- Change the font size: Press `Ctrl + F6`. `Ctrl + F9` selects `80x24`, `Ctrl + F11` selects `PF12`, and `Ctrl + F12` selects `PF15`.
- Change the bar layout: Press `Ctrl + F2` to cycle `Bottom HUD`, `Top+Bottom`, and `Fullscreen`.
- Change the color theme: Press `Ctrl + F3`.
- Pause and review history (`DECK` mode): Press `Fn + Q` or `Ctrl + F7`.
- Switch to another app: Press `Alt + Tab`. The terminal and its programs keep running behind the App Switcher. Select its card to come back. `Tab` alone completes commands in the shell.

If a held key stops repeating after 10 seconds, release it and press it again. This [software repeat limit](controls.md#physical-keymap--gestures) also applies when you type through the Web KVM.

## Review Command Output

`DECK` pauses the display so you can review earlier commands. In this mode, tap keys `4` through `8` directly.

1. Press `4` (`<CMD`) or `5` (`CMD>`) to jump to the previous or next command block.
2. Press `Arrows`, `F/Z/X/C`, or `H/J/K/L` to scroll lines (`u` and `d` scroll a half page).
3. If a wide table wraps across lines, press `7` (`2D PAN`) or `w` to pan left and right.
4. Press `6` (`->OV`), `o`, or `Enter` to open the command output in `ov` (`Shift + 6` opens all history).
5. Press **`S`** (`Save Block`) to save a finished command to `~/captures/notes/`. During an [engagement session](field-tools.md#engagement-sessions), the file goes to the session folder. The bottom bar shows the filename for 1.5 seconds. Use `Fn + V` to paste the path later. The terminal keeps 2,048 lines of history, and it can only save a command that is still completely in it. For longer output, send it to a file as the command runs: `nmap -A 10.0.0.0/24 > scan.txt`. If `~/captures` is a [locked vault](vault.md), the bar shows `Unlock Storage Vault first`. The private log includes the save time, folder when available, command, exit code and plain text output. Check for secrets before sharing it.
6. Press `8` (`LIVE`), `Esc`, or `q` to return to the live shell prompt.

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

Press **`Fn + T`** to start a new shell, or **`Fn + G`** to open the session picker. On an external keyboard, use `Ctrl + Shift + T` and `Ctrl + Shift + G`. You can open up to six sessions. The bottom bar shows the current session and the total, for example `2/3`.

<p align="center">
  <img src="media/screen-terminal-sessions.png" width="380" alt="Terminal session picker with term2 selected, showing four sessions and their command status" /><br />
  <sub>The top right shows the selected session’s name. Use it to attach over SSH.</sub>
</p>

- To return to your previous session, press `Fn + G`, then `Enter`.
- To switch to another session, press its number in the picker or use Up and Down, then `Enter`.
- To end a session and its programs, type `exit` in the shell or select the session in the picker and press `Backspace` twice.

To close the terminal and leave your shells running, hold `Esc` for 1.6 seconds, or for [the time that you set](controls.md#hold-esc-to-quit). [`zmx`](https://github.com/neurosnap/zmx) keeps sessions alive even if `czctl` restarts. Rebooting or turning off the device ends them.

When you reopen Terminal, the last session’s text returns. Pictures disappear, and `DECK` can only jump to commands you run after reopening.

To attach from a computer over USB, replace `term1` below with the name from the picker. Press `Ctrl + \` to detach and leave the session running.

```bash
ssh -t kali@10.55.0.1 zmx attach term1
```

The session resizes to the terminal where you last typed. If lines wrap incorrectly on the other screen, press a key there.

## Tab Completion

Press `Tab` to complete a command, a file name, or an option. `Tab` first adds the letters that all matches share. If the matches do not fit on the screen, they open as a menu. For a short list, press `Tab` again to open the menu. In the menu:

- Press `Tab` for the next match and `Shift + Tab` for the previous one, or use the arrow keys.
- Type more letters to filter the matches.
- Press `Enter` to pick. `Enter` does not run the command until you press it again. `Space` also picks the selected match.
- Press `Esc` to close the menu and keep what you typed.

For `apt install`, type the first letters of the package before you press `Tab`. If more than 3,000 packages match, the terminal asks for more letters.

These settings replace only Kali's defaults. They step aside automatically if `~/.zshrc` loads Oh-My-Zsh, zimfw, `fzf-tab`, `zsh-autocomplete`, or a custom `Tab` binding.

## Shell Integration and Login Shell

`/etc/czctl/shell-integration.sh` adds `OSC 133` command marks, syncs [`cz-tunnel`](tunnel.md) `[px:*]` prompt tags, loads `~/.selected_editor` in both login and desktop terminals, and points `ov` and `tldr` at `/usr/share/czctl/{ov,tealdeer}` when you have no config of your own in `~/.config` or, from an older release, in `/etc/czctl`. It runs after prompt tools such as Starship and preserves `$?` for trailing Bash `PROMPT_COMMAND` hooks.

- **Keep `OSC 133` and proxy sync, skip aliases/completion/pager defaults**: set `CZ_SHELL_TUNING=0` or create `~/.config/czctl/no-shell-tuning`.
- **Turn off all `/etc/czctl/` shell hooks**: set `CZ_SHELL_INTEGRATION=0` or create `~/.config/czctl/no-shell-integration`.
- **Change your login shell**: `chsh -s /bin/bash` (or another shell in `/etc/shells` such as `fish` or `nu`) takes effect in the next `cz-term` or Web KVM session without a reboot.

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
- The start page has a search box and your bookmarks. Press `Alt + A` to bookmark the open page, and `Alt + B` to see all bookmarks. They are in `~/.local/share/chawan/bookmark.md`.
- While Chawan runs, the bottom bar shows browser keys: `4` (`BACK`), `5` (`URL`), `6` (`LINKS`), and `7` (`SEARCH`). Tap `Fn` and hold `Ctrl` or `Alt`, as for the other bar keys. If a terminal has no bar, press `Ctrl + F2` to show it.
- `LINKS` puts a letter on each link. Type the letters of a link to go to it.
- `SEARCH` opens the URL bar with `search:`. Type words after it to search the web. You can also press `Ctrl + K`.
- In the URL bar, an address opens the page, and other words search the web. To open a host name without a dot, such as `router`, type `http://router`.
- Move with the arrow keys or `h`, `j`, `k`, `l`. Press `Enter` to follow a link, `,` and `.` to go back and forward, and `q` to quit. `about:chawan` lists all keys.

Web searches use DuckDuckGo Lite by default. To change this, go to `Menu -> Web Browser -> Search Engine` and select `DuckDuckGo`, `Bing`, `Brave`, or `Marginalia`. Some networks block some engines, so if one does not load, try a different one.

To use another engine, such as a SearXNG server, put its search address in `~/.config/czctl/search_url`, with `%s` for the words. Then select `Custom`.

On first use, `cz-browser` copies `/usr/share/czctl/chawan/base.toml` to `~/.config/chawan/config.toml` if you do not already have one. Edit `~/.config/chawan/config.toml` to change the browser. For example, set `images = false` to save data and memory. JavaScript is off, as in Chawan's default settings. With `Man Pages` installed, `man cha-config` lists all options.
