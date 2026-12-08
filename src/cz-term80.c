/*
 * cz-term80.c — Native 320x170 RGB565 High-Density 80x24 Framebuffer Terminal
 *               for Kali Linux on M5Stack CardputerZero
 *
 * Shares the unified `cz-term.c` VT100/xterm-256color/truecolor + OSC 133
 * scrollback + softkey DECK + Quick Help + `ov` overlay PTY engine, defaulting
 * to the crisp 80x24 (4x7 cell) dense font mode.
 */

#define CZ_TERM_DEFAULT_80 1
#include "cz-term.c"
