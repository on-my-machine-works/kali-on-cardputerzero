/*
 * cz-term.c — Monospace ProFont & Multi-Theme Framebuffer Terminal
 *             with OSC 133 Command-Aware Scrollback, Softkey HUD, Quick Help,
 *             and Overlay-PTY `ov` Section Pager for M5Stack CardputerZero (320x170)
 *
 * Font modes (`u8g2_font_profont*` + 80x24 micro-font):
 *   0 (--std, default): ProFont12  (6x12 cell -> 53 cols x 14 rows full / 13 rows HUD)
 *   1 (--large)       : ProFont15  (7x15 cell -> 45 cols x 11 rows full / 10 rows HUD)
 *   2 (--11)          : ProFont11  (6x11 cell -> 53 cols x 15 rows full / 14 rows HUD)
 *   3 (--80)          : Micro 3x6  (4x7  cell -> 80 cols x 24 rows full / 22 rows HUD)
 *
 * Live shortcuts (`Fn` is sticky on CardputerZero; pair with `Ctrl` or `Opt` + `1..0/O/P` = `F1..F12`):
 *   - Fn+H ([HELP])          : Toggle Quick Help & Live Toggles modal (?HLP) anywhere
 *   - Fn+Q / W / E           : Toggle DECK Review (Play/Pause) / Prev Cmd (<CMD) / ->OV (or Next Cmd)
 *   - Ctrl/Opt + F4 (Fn+4)   : Jump into DECK Review Mode at previous OSC 133 command (<CMD)
 *   - Ctrl/Opt + F5 (Fn+5)   : Inspect last command output in `ov` overlay PTY (->OV)
 *   - Ctrl/Opt + F6 (Fn+6)   : Cycle font sizes (PF12 -> PF15 -> PF11 -> 80x24)
 *   - Ctrl/Opt + F7 (Fn+7)   : Toggle DECK (Command Review & Scrollback) Mode
 *   - Ctrl/Opt + F8 / F1     : Toggle Quick Help & Live Toggles modal (?HLP)
 *   - Ctrl/Opt + F2 / F3     : Cycle chrome bars (HUD/Bars/Full) / Cycle color theme
 *   - Ctrl/Opt + F9/F11/F12  : Jump to Dense 80x24 / Standard PF12 / Large PF15
 *   - Ctrl/Opt + F10 or Hold ESC 1.2s : Close `ov` overlay if active, else exit terminal
 */

#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif

#include <ctype.h>
#include <dirent.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/fb.h>
#include <linux/input.h>
#include <poll.h>
#include <pty.h>
#include <pwd.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

#include "flipper_term_fonts.h"

#define LCD_W 320
#define LCD_H 170
#define MAX_COLS 80
#define MAX_ROWS 24
#define SB_CAP 2048
#define CMD_CAP 64

#define TOP_BAR_H 12
#define BOT_BAR_H 14

#define CZ_MAX_INPUT_FDS 12
#define CZ_TCA8418_KEYMAP_PATH "/usr/share/keymaps/tca8418_keypad_m5stack_keymap.map"
#define CZ_TCA8418_SYM_MAX 256

static const int CZ_SOFTKEY_X[5] = { 48, 104, 160, 216, 272 };

static inline uint16_t rgb565(uint8_t r, uint8_t g, uint8_t b)
{
    return (uint16_t)(((r >> 3) << 11) | ((g >> 2) << 5) | (b >> 3));
}

/* Compact 5x7 ASCII UI chrome font (0x20..0x7E, 5 columns per glyph, LSB = top row) */
static const uint8_t UI_FONT5X7[95][5] = {
    {0x00,0x00,0x00,0x00,0x00}, {0x00,0x00,0x5F,0x00,0x00}, {0x00,0x07,0x00,0x07,0x00},
    {0x14,0x7F,0x14,0x7F,0x14}, {0x24,0x2A,0x7F,0x2A,0x12}, {0x23,0x13,0x08,0x64,0x62},
    {0x36,0x49,0x55,0x22,0x50}, {0x00,0x05,0x03,0x00,0x00}, {0x00,0x1C,0x22,0x41,0x00},
    {0x00,0x41,0x22,0x1C,0x00}, {0x14,0x08,0x3E,0x08,0x14}, {0x08,0x08,0x3E,0x08,0x08},
    {0x00,0x50,0x30,0x00,0x00}, {0x08,0x08,0x08,0x08,0x08}, {0x00,0x60,0x60,0x00,0x00},
    {0x20,0x10,0x08,0x04,0x02}, {0x3E,0x51,0x49,0x45,0x3E}, {0x00,0x42,0x7F,0x40,0x00},
    {0x42,0x61,0x51,0x49,0x46}, {0x21,0x41,0x45,0x4B,0x31}, {0x18,0x14,0x12,0x7F,0x10},
    {0x27,0x45,0x45,0x45,0x39}, {0x3C,0x4A,0x49,0x49,0x30}, {0x01,0x71,0x09,0x05,0x03},
    {0x36,0x49,0x49,0x49,0x36}, {0x06,0x49,0x49,0x29,0x1E}, {0x00,0x36,0x36,0x00,0x00},
    {0x00,0x56,0x36,0x00,0x00}, {0x08,0x14,0x22,0x41,0x00}, {0x14,0x14,0x14,0x14,0x14},
    {0x00,0x41,0x22,0x14,0x08}, {0x02,0x01,0x51,0x09,0x06}, {0x32,0x49,0x79,0x41,0x3E},
    {0x7E,0x11,0x11,0x11,0x7E}, {0x7F,0x49,0x49,0x49,0x36}, {0x3E,0x41,0x41,0x41,0x22},
    {0x7F,0x41,0x41,0x22,0x1C}, {0x7F,0x49,0x49,0x49,0x41}, {0x7F,0x09,0x09,0x09,0x01},
    {0x3E,0x41,0x49,0x49,0x7A}, {0x7F,0x08,0x08,0x08,0x7F}, {0x00,0x41,0x7F,0x41,0x00},
    {0x20,0x40,0x41,0x3F,0x01}, {0x7F,0x08,0x14,0x22,0x41}, {0x7F,0x40,0x40,0x40,0x40},
    {0x7F,0x02,0x0C,0x02,0x7F}, {0x7F,0x04,0x08,0x10,0x7F}, {0x3E,0x41,0x41,0x41,0x3E},
    {0x7F,0x09,0x09,0x09,0x06}, {0x3E,0x41,0x51,0x21,0x5E}, {0x7F,0x09,0x19,0x29,0x46},
    {0x46,0x49,0x49,0x49,0x31}, {0x01,0x01,0x7F,0x01,0x01}, {0x3F,0x40,0x40,0x40,0x3F},
    {0x1F,0x20,0x40,0x20,0x1F}, {0x3F,0x40,0x38,0x40,0x3F}, {0x63,0x14,0x08,0x14,0x63},
    {0x07,0x08,0x70,0x08,0x07}, {0x61,0x51,0x49,0x45,0x43}, {0x00,0x7F,0x41,0x41,0x00},
    {0x02,0x04,0x08,0x10,0x20}, {0x00,0x41,0x41,0x7F,0x00}, {0x04,0x02,0x01,0x02,0x04},
    {0x40,0x40,0x40,0x40,0x40}, {0x00,0x01,0x02,0x04,0x00}, {0x20,0x54,0x54,0x54,0x78},
    {0x7F,0x48,0x44,0x44,0x38}, {0x38,0x44,0x44,0x44,0x20}, {0x38,0x44,0x44,0x48,0x7F},
    {0x38,0x54,0x54,0x54,0x18}, {0x08,0x7E,0x09,0x01,0x02}, {0x0C,0x52,0x52,0x52,0x3E},
    {0x7F,0x08,0x04,0x04,0x78}, {0x00,0x44,0x7D,0x40,0x00}, {0x20,0x40,0x44,0x3D,0x00},
    {0x7F,0x10,0x28,0x44,0x00}, {0x00,0x41,0x7F,0x40,0x00}, {0x7C,0x04,0x18,0x04,0x78},
    {0x7C,0x08,0x04,0x04,0x78}, {0x38,0x44,0x44,0x44,0x38}, {0x7C,0x14,0x14,0x14,0x08},
    {0x08,0x14,0x14,0x18,0x7C}, {0x7C,0x08,0x04,0x04,0x08}, {0x48,0x54,0x54,0x54,0x20},
    {0x04,0x3F,0x44,0x40,0x20}, {0x3C,0x40,0x40,0x20,0x7C}, {0x1C,0x20,0x40,0x20,0x1C},
    {0x3C,0x40,0x30,0x40,0x3C}, {0x44,0x28,0x10,0x28,0x44}, {0x0C,0x50,0x50,0x50,0x3C},
    {0x44,0x64,0x54,0x4C,0x44}, {0x00,0x08,0x36,0x41,0x00}, {0x00,0x00,0x7F,0x00,0x00},
    {0x00,0x41,0x36,0x08,0x00}, {0x08,0x04,0x08,0x10,0x08},
};

/* Dense 80x24 opt-in 3x6 micro-font */
static const uint8_t FONT3X6[95][6] = {
    {0,0,0,0,0,0},{2,2,2,2,0,2},{5,5,0,0,0,0},{5,7,5,7,5,0},{2,7,6,3,7,2},{5,1,2,4,5,0},
    {2,5,2,5,3,0},{2,2,0,0,0,0},{1,2,2,2,1,0},{4,2,2,2,4,0},{0,5,2,5,0,0},{0,2,7,2,0,0},
    {0,0,0,0,2,4},{0,0,7,0,0,0},{0,0,0,0,2,0},{1,1,2,4,4,0},{7,5,5,5,7,0},{2,6,2,2,7,0},
    {7,1,7,4,7,0},{7,1,3,1,7,0},{5,5,7,1,1,0},{7,4,7,1,7,0},{7,4,7,5,7,0},{7,1,1,2,2,0},
    {7,5,7,5,7,0},{7,5,7,1,7,0},{0,2,0,2,0,0},{0,2,0,2,4,0},{1,2,4,2,1,0},{0,7,0,7,0,0},
    {4,2,1,2,4,0},{7,1,2,0,2,0},{7,5,7,4,7,0},{2,5,7,5,5,0},{6,5,6,5,6,0},{3,4,4,4,3,0},
    {6,5,5,5,6,0},{7,4,6,4,7,0},{7,4,6,4,4,0},{3,4,5,5,3,0},{5,5,7,5,5,0},{7,2,2,2,7,0},
    {1,1,1,5,2,0},{5,5,6,5,5,0},{4,4,4,4,7,0},{5,7,7,5,5,0},{5,7,7,7,5,0},{2,5,5,5,2,0},
    {6,5,6,4,4,0},{2,5,5,7,3,0},{6,5,6,5,5,0},{3,4,2,1,6,0},{7,2,2,2,2,0},{5,5,5,5,7,0},
    {5,5,5,5,2,0},{5,5,7,7,5,0},{5,5,2,5,5,0},{5,5,2,2,2,0},{7,1,2,4,7,0},{3,2,2,2,3,0},
    {4,4,2,1,1,0},{6,2,2,2,6,0},{2,5,0,0,0,0},{0,0,0,0,0,7},{4,2,0,0,0,0},{0,3,5,5,3,0},
    {4,6,5,5,6,0},{0,3,4,4,3,0},{1,3,5,5,3,0},{0,7,5,6,3,0},{3,2,7,2,2,0},{0,3,5,3,1,6},
    {4,6,5,5,5,0},{2,0,2,2,2,0},{1,0,1,1,5,2},{4,5,6,5,5,0},{6,2,2,2,7,0},{0,7,7,5,5,0},
    {0,6,5,5,5,0},{0,2,5,5,2,0},{0,6,5,6,4,4},{0,3,5,3,1,1},{0,3,4,4,4,0},{0,3,6,1,6,0},
    {2,7,2,2,3,0},{0,5,5,5,3,0},{0,5,5,5,2,0},{0,5,5,7,5,0},{0,5,2,2,5,0},{0,5,5,3,1,6},
    {0,7,1,4,7,0},{1,2,6,2,1,0},{2,2,2,2,2,0},{4,2,3,2,4,0},{0,2,5,2,0,0},
};

enum theme_id {
    THEME_KALI_DARK = 0,
    THEME_OG_FLIPPER = 1,
    THEME_FLIPPER_MONO = 2,
};

enum theme_pref {
    TPREF_AUTO = 0,
    TPREF_KALI_DARK = 1,
    TPREF_OG_FLIPPER = 2,
    TPREF_FLIPPER_MONO = 3,
    TPREF_COUNT = 4
};

enum font_mode {
    FONT_PROFONT12 = 0, /* 6x12 -> 53x14 full / 53x13 HUD */
    FONT_PROFONT15 = 1, /* 7x15 -> 45x11 full / 45x10 HUD */
    FONT_PROFONT11 = 2, /* 6x11 -> 53x15 full / 53x14 HUD */
    FONT_DENSE_4X7 = 3, /* 4x7  -> 80x24 full / 80x22 HUD */
    FONT_MODE_COUNT = 4
};

enum chrome_mode {
    CHROME_HUD  = 0, /* 14px bottom bezel softkeys (default in shell) */
    CHROME_BARS = 1, /* 12px top status + 14px bottom softkeys        */
    CHROME_FULL = 2, /* 0px chrome (full 320x170 terminal grid)       */
    CHROME_COUNT = 3
};

enum ov_preset {
    OV_PRESET_CLI   = 0, /* --cli (section navigation) */
    OV_PRESET_TABLE = 1, /* --table (2D pan + pinned header) */
    OV_PRESET_RAW   = 2, /* --raw */
    OV_PRESET_COUNT = 3
};

enum ui_mode {
    UI_LIVE = 0,
    UI_DECK = 1,
    UI_HELP = 2,
};

struct font_cell_spec {
    int cols;
    int cw;
    int ch;
    int xpad;
    const char *short_name;
};

static const struct font_cell_spec FONT_SPECS[FONT_MODE_COUNT] = {
    { 53, 6, 12, 2, "PF12" },
    { 45, 7, 15, 3, "PF15" },
    { 53, 6, 11, 2, "PF11" },
    { 80, 4,  7, 0, "80c"  },
};

struct view_geom {
    int cols;
    int rows;
    int cw;
    int ch;
    int xpad;
    int y0;
    int show_top;
    int show_bot;
};

static struct view_geom calc_geom(enum font_mode fm, int show_top, int show_bot)
{
    struct view_geom g;
    g.cols = FONT_SPECS[fm].cols;
    g.cw = FONT_SPECS[fm].cw;
    g.ch = FONT_SPECS[fm].ch;
    g.xpad = FONT_SPECS[fm].xpad;
    g.show_top = show_top ? 1 : 0;
    g.show_bot = show_bot ? 1 : 0;
    int top_px = g.show_top ? TOP_BAR_H : 0;
    int bot_px = g.show_bot ? BOT_BAR_H : 0;
    int avail_h = LCD_H - top_px - bot_px;
    int rows = avail_h / g.ch;
    if (rows < 1) rows = 1;
    if (rows > MAX_ROWS) rows = MAX_ROWS;
    g.rows = rows;
    g.y0 = top_px + (avail_h - rows * g.ch) / 2;
    return g;
}

#define CSPEC_DEF_BG 0x0000U
#define CSPEC_DEF_FG 0x0001U
#define CSPEC_IDX(i) ((uint16_t)(0x0100U | ((unsigned int)(i) & 0xFFU)))
#define CSPEC_RGB(r, g, b) ((uint16_t)(0x8000U | (((r) >> 3) << 10) | (((g) >> 3) << 5) | ((b) >> 3)))

static uint16_t g_buf[LCD_H * LCD_W];
static volatile sig_atomic_t g_running = 1;
static volatile sig_atomic_t g_sigchld = 0;

static void on_sigterm(int sig) { (void)sig; g_running = 0; }
static void on_sigchld(int sig) { (void)sig; g_sigchld = 1; }

static inline double mono_sec(void)
{
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (double)ts.tv_sec + (double)ts.tv_nsec * 1e-9;
}

static const char *resolve_user_home(void)
{
    const char *home = getenv("HOME");
    if (home && *home) return home;
    struct passwd *pw = getpwuid(geteuid());
    if (pw && pw->pw_dir && *pw->pw_dir) return pw->pw_dir;
    return NULL;
}

static void get_term_conf_path(char *out, size_t sz)
{
    out[0] = '\0';
    const char *xdg = getenv("XDG_CONFIG_HOME");
    if (xdg && *xdg) {
        snprintf(out, sz, "%s/czctl/term.conf", xdg);
        return;
    }
    const char *home = resolve_user_home();
    if (home && *home)
        snprintf(out, sz, "%s/.config/czctl/term.conf", home);
}

struct term_prefs {
    enum chrome_mode chrome;
    int auto_full_tui;
    enum font_mode font;
    int show_marks;
    enum ov_preset ov_mode;
    enum theme_pref theme_pref;
};

static void prefs_load(struct term_prefs *p, enum font_mode default_fm, int explicit_cmd)
{
    p->chrome = explicit_cmd ? CHROME_FULL : CHROME_HUD;
    p->auto_full_tui = 1;
    p->font = default_fm;
    p->show_marks = 1;
    p->ov_mode = OV_PRESET_CLI;
    p->theme_pref = TPREF_AUTO;

    char path[320];
    get_term_conf_path(path, sizeof(path));
    if (!path[0]) return;
    FILE *fp = fopen(path, "r");
    if (!fp) return;
    char line[128];
    while (fgets(line, sizeof(line), fp)) {
        char *eq = strchr(line, '=');
        if (!eq) continue;
        *eq++ = '\0';
        for (char *s = eq; *s; s++)
            if (*s == '\r' || *s == '\n' || isspace((unsigned char)*s)) { *s = '\0'; break; }
        int val = atoi(eq);
        if (!explicit_cmd && strcmp(line, "chrome") == 0 && val >= 0 && val < CHROME_COUNT)
            p->chrome = (enum chrome_mode)val;
        else if (strcmp(line, "auto_full_tui") == 0)
            p->auto_full_tui = (val != 0);
        else if (strcmp(line, "font") == 0 && val >= 0 && val < FONT_MODE_COUNT)
            p->font = (enum font_mode)val;
        else if (strcmp(line, "show_marks") == 0)
            p->show_marks = (val != 0);
        else if (strcmp(line, "ov_mode") == 0 && val >= 0 && val < OV_PRESET_COUNT)
            p->ov_mode = (enum ov_preset)val;
        else if (strcmp(line, "theme_pref") == 0 && val >= 0 && val < TPREF_COUNT)
            p->theme_pref = (enum theme_pref)val;
    }
    fclose(fp);
}

static void prefs_save(const struct term_prefs *p)
{
    char path[320];
    get_term_conf_path(path, sizeof(path));
    if (!path[0]) return;
    char dir1[320], dir2[320];
    snprintf(dir2, sizeof(dir2), "%s", path);
    char *slash = strrchr(dir2, '/');
    if (slash) {
        *slash = '\0';
        snprintf(dir1, sizeof(dir1), "%s", dir2);
        char *s2 = strrchr(dir1, '/');
        if (s2 && s2 != dir1) { *s2 = '\0'; (void)mkdir(dir1, 0755); }
        (void)mkdir(dir2, 0755);
    }
    FILE *fp = fopen(path, "w");
    if (!fp) return;
    fprintf(fp,
            "chrome=%d\n"
            "auto_full_tui=%d\n"
            "font=%d\n"
            "show_marks=%d\n"
            "ov_mode=%d\n"
            "theme_pref=%d\n",
            (int)p->chrome, p->auto_full_tui, (int)p->font,
            p->show_marks, (int)p->ov_mode, (int)p->theme_pref);
    fclose(fp);
}

static enum theme_id detect_system_theme(void)
{
    char buf[64] = "";
    const char *env = getenv("FLIPCTL_THEME");
    if (env && *env) {
        snprintf(buf, sizeof(buf), "%.63s", env);
    } else {
        char p_xdg_cz[256] = "", p_xdg_fl[256] = "";
        char p_home_cz[256] = "", p_home_fl[256] = "";
        char p_sudo_cz[256] = "";
        const char *xdg = getenv("XDG_CONFIG_HOME");
        if (xdg && *xdg) {
            snprintf(p_xdg_cz, sizeof(p_xdg_cz), "%s/czctl/theme", xdg);
            snprintf(p_xdg_fl, sizeof(p_xdg_fl), "%s/flipctl/theme", xdg);
        }
        const char *home = resolve_user_home();
        if (home && *home) {
            snprintf(p_home_cz, sizeof(p_home_cz), "%s/.config/czctl/theme", home);
            snprintf(p_home_fl, sizeof(p_home_fl), "%s/.config/flipctl/theme", home);
        }
        const char *sudo_uid = getenv("SUDO_UID");
        if (sudo_uid && *sudo_uid) {
            struct passwd *spw = getpwuid((uid_t)strtoul(sudo_uid, NULL, 10));
            if (spw && spw->pw_dir)
                snprintf(p_sudo_cz, sizeof(p_sudo_cz), "%s/.config/czctl/theme", spw->pw_dir);
        }
        const char *paths[5] = { p_xdg_cz, p_xdg_fl, p_home_cz, p_home_fl, p_sudo_cz };
        for (int i = 0; i < 5; i++) {
            if (!paths[i] || !*paths[i]) continue;
            FILE *fp = fopen(paths[i], "r");
            if (fp) {
                if (fgets(buf, sizeof(buf), fp)) {
                    fclose(fp);
                    break;
                }
                fclose(fp);
            }
        }
    }
    for (char *p = buf; *p; p++) {
        if (*p == '\r' || *p == '\n' || isspace((unsigned char)*p)) { *p = '\0'; break; }
        *p = (char)tolower((unsigned char)*p);
    }
    if (strstr(buf, "og") != NULL) return THEME_OG_FLIPPER;
    if (strstr(buf, "mono") != NULL) return THEME_FLIPPER_MONO;
    return THEME_KALI_DARK;
}

static enum theme_id active_theme(const struct term_prefs *p, enum theme_id sys_th)
{
    switch (p->theme_pref) {
        case TPREF_KALI_DARK:    return THEME_KALI_DARK;
        case TPREF_OG_FLIPPER:   return THEME_OG_FLIPPER;
        case TPREF_FLIPPER_MONO: return THEME_FLIPPER_MONO;
        default:                 return sys_th;
    }
}

static uint16_t theme_bg(enum theme_id th)
{
    switch (th) {
        case THEME_OG_FLIPPER:   return rgb565(0xff, 0x82, 0x00);
        case THEME_FLIPPER_MONO: return rgb565(0xff, 0xff, 0xff);
        default:                 return rgb565(0x08, 0x0c, 0x16);
    }
}

static uint16_t theme_fg(enum theme_id th)
{
    switch (th) {
        case THEME_OG_FLIPPER:   return rgb565(0x00, 0x00, 0x00);
        case THEME_FLIPPER_MONO: return rgb565(0x00, 0x00, 0x00);
        default:                 return rgb565(0xeb, 0xf3, 0xff);
    }
}

static uint16_t theme_cursor_bg(enum theme_id th)
{
    switch (th) {
        case THEME_OG_FLIPPER:   return rgb565(0x00, 0x00, 0x00);
        case THEME_FLIPPER_MONO: return rgb565(0x00, 0x00, 0x00);
        default:                 return rgb565(0x38, 0xbc, 0xff);
    }
}

static uint16_t theme_cursor_fg(enum theme_id th)
{
    switch (th) {
        case THEME_OG_FLIPPER:   return rgb565(0xff, 0x82, 0x00);
        case THEME_FLIPPER_MONO: return rgb565(0xff, 0xff, 0xff);
        default:                 return rgb565(0x08, 0x0c, 0x16);
    }
}

static uint16_t resolve_ansi16(enum theme_id th, int idx, int is_bg)
{
    idx &= 15;
    if (th == THEME_KALI_DARK) {
        static const uint8_t pal[16][3] = {
            {  8,  12,  22}, {235,  72,  86}, { 38, 214, 128}, {245, 194,  48},
            { 54, 138, 255}, {182, 102, 255}, { 56, 200, 250}, {235, 243, 255},
            {112, 132, 165}, {255, 104, 116}, { 78, 242, 158}, {255, 220,  88},
            {102, 172, 255}, {212, 142, 255}, {108, 232, 255}, {255, 255, 255},
        };
        return rgb565(pal[idx][0], pal[idx][1], pal[idx][2]);
    }
    if (th == THEME_OG_FLIPPER) {
        if (is_bg) {
            if (idx == 0) return rgb565(0xff, 0x82, 0x00);
            if (idx == 7 || idx == 15) return rgb565(0x00, 0x00, 0x00);
            return rgb565(0xd8, 0x68, 0x00);
        }
        static const uint8_t og_fg[16][3] = {
            {  0,   0,   0}, { 92,   0,   0}, {  0,  52,  18}, { 76,  28,   0},
            {  0,  28,  88}, { 68,   0,  72}, {  0,  46,  68}, {  0,   0,   0},
            { 84,  38,   0}, {112,   0,   0}, {  0,  62,  22}, { 64,  24,   0},
            {  0,  34, 104}, { 78,   0,  84}, {  0,  54,  78}, {  0,   0,   0},
        };
        return rgb565(og_fg[idx][0], og_fg[idx][1], og_fg[idx][2]);
    }
    if (is_bg) {
        if (idx == 0) return rgb565(0xff, 0xff, 0xff);
        if (idx == 7 || idx == 15) return rgb565(0x00, 0x00, 0x00);
        return rgb565(0xd8, 0xd8, 0xd8);
    }
    if (idx == 8) return rgb565(0x55, 0x55, 0x55);
    return rgb565(0x00, 0x00, 0x00);
}

static uint16_t resolve_cspec(enum theme_id th, uint16_t spec, int is_bg, int bold)
{
    if (spec == CSPEC_DEF_BG) return is_bg ? theme_bg(th) : theme_fg(th);
    if (spec == CSPEC_DEF_FG) return theme_fg(th);
    if ((spec & 0xFF00U) == 0x0100U) {
        int idx = (int)(spec & 0xFFU);
        if (idx < 16) {
            if (!is_bg && bold && idx < 8) idx += 8;
            return resolve_ansi16(th, idx, is_bg);
        }
        uint8_t rv = 0, gv = 0, bv = 0;
        if (idx < 232) {
            int c = idx - 16;
            int r = (c / 36) % 6, g = (c / 6) % 6, b = c % 6;
            rv = r ? (uint8_t)(55 + r * 40) : 0;
            gv = g ? (uint8_t)(55 + g * 40) : 0;
            bv = b ? (uint8_t)(55 + b * 40) : 0;
        } else {
            rv = gv = bv = (uint8_t)(8 + (idx - 232) * 10);
        }
        if (th != THEME_KALI_DARK && !is_bg) {
            int lum = (rv * 30 + gv * 59 + bv * 11) / 100;
            if (lum > 95) return theme_fg(th);
        }
        return rgb565(rv, gv, bv);
    }
    if (spec & 0x8000U) {
        uint8_t rv = (uint8_t)(((spec >> 10) & 0x1FU) * 255U / 31U);
        uint8_t gv = (uint8_t)(((spec >> 5) & 0x1FU) * 255U / 31U);
        uint8_t bv = (uint8_t)((spec & 0x1FU) * 255U / 31U);
        if (th != THEME_KALI_DARK && !is_bg) {
            int lum = (rv * 30 + gv * 59 + bv * 11) / 100;
            if (lum > 95) return theme_fg(th);
        }
        return rgb565(rv, gv, bv);
    }
    return is_bg ? theme_bg(th) : theme_fg(th);
}

static inline void fill_rect(int x, int y, int w, int h, uint16_t col)
{
    if (x < 0) { w += x; x = 0; }
    if (y < 0) { h += y; y = 0; }
    if (x + w > LCD_W) w = LCD_W - x;
    if (y + h > LCD_H) h = LCD_H - y;
    if (w <= 0 || h <= 0) return;
    for (int r = y; r < y + h; r++) {
        uint16_t *row = &g_buf[r * LCD_W + x];
        for (int c = 0; c < w; c++) row[c] = col;
    }
}

static inline void draw_rect(int x, int y, int w, int h, uint16_t col)
{
    fill_rect(x, y, w, 1, col);
    fill_rect(x, y + h - 1, w, 1, col);
    fill_rect(x, y, 1, h, col);
    fill_rect(x + w - 1, y, 1, h, col);
}

static void ui_draw_str_clip(int x, int y, const char *s, int max_chars, uint16_t col)
{
    if (!s || max_chars <= 0) return;
    for (int i = 0; *s && i < max_chars; s++, i++, x += 6) {
        if (x > LCD_W - 5) break;
        unsigned char uc = (unsigned char)*s;
        if (uc < 32 || uc > 126) uc = '?';
        const uint8_t *g = UI_FONT5X7[uc - 32];
        for (int cx = 0; cx < 5; cx++) {
            uint8_t bits = g[cx];
            int px = x + cx;
            if (px < 0 || px >= LCD_W) continue;
            for (int cy = 0; cy < 7; cy++) {
                if ((bits >> cy) & 1) {
                    int py = y + cy;
                    if (py >= 0 && py < LCD_H)
                        g_buf[py * LCD_W + px] = col;
                }
            }
        }
    }
}

static inline void ui_draw_str(int x, int y, const char *s, uint16_t col)
{
    ui_draw_str_clip(x, y, s, 64, col);
}

static int wake_lcd_backlight_if_off(void)
{
    DIR *d = opendir("/sys/class/backlight");
    if (!d) return 0;
    int woke = 0;
    struct dirent *de;
    while ((de = readdir(d))) {
        if (de->d_name[0] == '.') continue;
        char p_cur[320], p_max[320], p_pwr[320];
        snprintf(p_cur, sizeof(p_cur), "/sys/class/backlight/%.64s/brightness", de->d_name);
        snprintf(p_max, sizeof(p_max), "/sys/class/backlight/%.64s/max_brightness", de->d_name);
        snprintf(p_pwr, sizeof(p_pwr), "/sys/class/backlight/%.64s/bl_power", de->d_name);
        FILE *fm = fopen(p_max, "r");
        FILE *fc = fopen(p_cur, "r");
        FILE *fp = fopen(p_pwr, "r");
        long cur = -1, mx = -1, pwr = 0;
        if (fm) { if (fscanf(fm, "%ld", &mx) != 1) mx = -1; fclose(fm); }
        if (fc) { if (fscanf(fc, "%ld", &cur) != 1) cur = -1; fclose(fc); }
        if (fp) { if (fscanf(fp, "%ld", &pwr) != 1) pwr = 0; fclose(fp); }
        if (mx > 0 && (cur == 0 || pwr != 0)) {
            long restore = (mx * 60 + 50) / 100;
            const char *xdg = getenv("XDG_RUNTIME_DIR");
            if (xdg && *xdg) {
                char sp[320];
                snprintf(sp, sizeof(sp), "%.240s/czctl/saved-backlight", xdg);
                FILE *fs = fopen(sp, "r");
                if (fs) {
                    long sv = 0;
                    if (fscanf(fs, "%ld", &sv) == 1 && sv > 0 && sv <= mx) restore = sv;
                    fclose(fs);
                }
            }
            if (cur > 0) restore = cur;
            if (restore < 1) restore = 1;
            if (pwr != 0) {
                FILE *fw_p = fopen(p_pwr, "w");
                if (fw_p) { fprintf(fw_p, "0\n"); fclose(fw_p); }
            }
            FILE *fw = fopen(p_cur, "w");
            if (fw) { fprintf(fw, "%ld\n", restore); fclose(fw); }
            woke = 1;
        }
        break;
    }
    closedir(d);
    return woke;
}

static void step_lcd_backlight(int up)
{
    DIR *d = opendir("/sys/class/backlight");
    if (!d) return;
    struct dirent *de;
    while ((de = readdir(d))) {
        if (de->d_name[0] == '.') continue;
        char p_cur[320], p_max[320];
        snprintf(p_cur, sizeof(p_cur), "/sys/class/backlight/%.64s/brightness", de->d_name);
        snprintf(p_max, sizeof(p_max), "/sys/class/backlight/%.64s/max_brightness", de->d_name);
        FILE * fm = fopen(p_max, "r");
        FILE * fc = fopen(p_cur, "r");
        long cur = -1, mx = -1;
        if (fm) { if (fscanf(fm, "%ld", &mx) != 1) mx = -1; fclose(fm); }
        if (fc) { if (fscanf(fc, "%ld", &cur) != 1) cur = -1; fclose(fc); }
        if (mx > 0 && cur >= 0) {
            long step = mx / 10;
            if (step < 1) step = 1;
            long next = up ? (cur + step) : (cur - step);
            long min_on = mx / 20 > 0 ? mx / 20 : 1;
            if (next < min_on) next = min_on;
            if (next > mx) next = mx;
            FILE *fw = fopen(p_cur, "w");
            if (fw) { fprintf(fw, "%ld\n", next); fclose(fw); }
            break;
        }
    }
    closedir(d);
}

static int read_battery_pct(int *charging_out)
{
    int pct = -1;
    if (charging_out) *charging_out = 0;
    DIR *d = opendir("/sys/class/power_supply");
    if (!d) return -1;
    struct dirent *de;
    while ((de = readdir(d))) {
        if (de->d_name[0] == '.') continue;
        char p[320], buf[64];
        snprintf(p, sizeof(p), "/sys/class/power_supply/%.64s/capacity", de->d_name);
        FILE *fp = fopen(p, "r");
        if (fp) {
            long v = -1;
            if (fscanf(fp, "%ld", &v) == 1 && v >= 0 && v <= 100) pct = (int)v;
            fclose(fp);
        }
        snprintf(p, sizeof(p), "/sys/class/power_supply/%.64s/status", de->d_name);
        fp = fopen(p, "r");
        if (fp) {
            if (fgets(buf, sizeof(buf), fp) && strncmp(buf, "Charging", 8) == 0 && charging_out)
                *charging_out = 1;
            fclose(fp);
        }
    }
    closedir(d);
    return pct;
}

struct cell {
    uint32_t ch;
    uint16_t fg_spec;
    uint16_t bg_spec;
    uint8_t attr;
};

#define ATTR_BOLD  1
#define ATTR_REV   2
#define ATTR_ULINE 4

#define MARK_PROMPT 1
#define MARK_INPUT  2
#define MARK_OUTPUT 4
#define MARK_DONE   8

#define CMD_STATE_PROMPT  0
#define CMD_STATE_RUNNING 1
#define CMD_STATE_DONE    2

struct sb_row {
    struct cell cells[MAX_COLS];
    uint8_t cols_used;
    uint8_t wrapped;
    uint8_t marks;
    int16_t cmd_id;
};

struct cmd_block {
    int id;
    uint64_t prompt_abs;
    uint64_t input_abs;
    uint64_t output_abs;
    uint64_t end_abs;
    int input_col;
    int has_output;
    int state;
    int exit_code;
    char preview[36];
};

struct term_state {
    struct cell grid[MAX_ROWS][MAX_COLS];
    struct cell alt_grid[MAX_ROWS][MAX_COLS];
    uint8_t row_wrapped[MAX_ROWS];
    uint8_t row_marks[MAX_ROWS];
    int16_t row_cmd_id[MAX_ROWS];

    struct sb_row sb[SB_CAP];
    int sb_head;
    int sb_count;
    uint64_t sb_base_abs;

    struct cmd_block cmds[CMD_CAP];
    int cmd_head;
    int cmd_count;
    int next_cmd_id;
    int active_cmd_id;

    int cols, rows;
    int cx, cy;
    int saved_cx, saved_cy;
    int alt_saved_cx, alt_saved_cy;
    int scroll_top, scroll_bot;
    uint16_t cur_fg, cur_bg;
    uint8_t cur_attr;
    int cursor_vis;
    int app_cursor;
    int autowrap;
    int wrap_pending;
    int in_alt;
    int alt_changed;
    int g0_acs;

    int state;
    char csi_buf[64];
    int csi_len;
    char osc_buf[160];
    int osc_len;
    char title[48];
    uint32_t utf8_cp;
    int utf8_rem;
};

static struct cell blank_cell(const struct term_state *t)
{
    struct cell c;
    c.ch = ' ';
    c.fg_spec = t->cur_fg;
    c.bg_spec = t->cur_bg;
    c.attr = 0;
    return c;
}

static uint64_t term_cur_abs_row(const struct term_state *t, int grid_r)
{
    return t->sb_base_abs + (uint64_t)t->sb_count + (uint64_t)grid_r;
}

static uint8_t row_trimmed_len(const struct cell *row, int max_c)
{
    int last = -1;
    for (int c = 0; c < max_c && c < MAX_COLS; c++) {
        if (row[c].ch != ' ' && row[c].ch != 0)
            last = c;
    }
    return (uint8_t)(last + 1);
}

static int term_has_visible_content(const struct term_state *t)
{
    if (t->in_alt || t->sb_count > 0)
        return 1;
    for (int r = 0; r < t->rows && r < MAX_ROWS; r++) {
        if (row_trimmed_len(t->grid[r], t->cols) > 0)
            return 1;
    }
    return 0;
}

static void sb_push_grid_row(struct term_state *t, int r)
{
    if (t->in_alt || r < 0 || r >= MAX_ROWS) return;
    int slot;
    if (t->sb_count < SB_CAP) {
        slot = (t->sb_head + t->sb_count) % SB_CAP;
        t->sb_count++;
    } else {
        slot = t->sb_head;
        t->sb_head = (t->sb_head + 1) % SB_CAP;
        t->sb_base_abs++;
    }
    memcpy(t->sb[slot].cells, t->grid[r], sizeof(t->grid[r]));
    t->sb[slot].cols_used = row_trimmed_len(t->grid[r], t->cols);
    t->sb[slot].wrapped = t->row_wrapped[r];
    t->sb[slot].marks = t->row_marks[r];
    t->sb[slot].cmd_id = t->row_cmd_id[r];
}

static const struct cell *term_get_vrow(const struct term_state *t, int vrow,
                                        uint8_t *wrapped_out, uint8_t *marks_out,
                                        int16_t *cmd_id_out, int *max_cols_out)
{
    if (vrow < 0) return NULL;
    if (!t->in_alt && vrow < t->sb_count) {
        const struct sb_row *sr = &t->sb[(t->sb_head + vrow) % SB_CAP];
        if (wrapped_out) *wrapped_out = sr->wrapped;
        if (marks_out) *marks_out = sr->marks;
        if (cmd_id_out) *cmd_id_out = sr->cmd_id;
        if (max_cols_out) *max_cols_out = MAX_COLS;
        return sr->cells;
    }
    int gr = t->in_alt ? vrow : (vrow - t->sb_count);
    if (gr < 0 || gr >= t->rows) return NULL;
    if (wrapped_out) *wrapped_out = t->in_alt ? 0 : t->row_wrapped[gr];
    if (marks_out) *marks_out = t->in_alt ? 0 : t->row_marks[gr];
    if (cmd_id_out) *cmd_id_out = t->in_alt ? -1 : t->row_cmd_id[gr];
    if (max_cols_out) *max_cols_out = t->cols;
    return t->grid[gr];
}

static int term_total_vrows(const struct term_state *t)
{
    return t->in_alt ? t->rows : (t->sb_count + t->rows);
}

static struct cmd_block *cmd_find_by_id(struct term_state *t, int id)
{
    if (id <= 0) return NULL;
    for (int i = 0; i < t->cmd_count; i++) {
        struct cmd_block *b = &t->cmds[(t->cmd_head + i) % CMD_CAP];
        if (b->id == id) return b;
    }
    return NULL;
}

static const struct cmd_block *cmd_find_by_id_const(const struct term_state *t, int id)
{
    if (id <= 0) return NULL;
    for (int i = 0; i < t->cmd_count; i++) {
        const struct cmd_block *b = &t->cmds[(t->cmd_head + i) % CMD_CAP];
        if (b->id == id) return b;
    }
    return NULL;
}

static const struct cmd_block *cmd_latest_finished(const struct term_state *t)
{
    for (int i = t->cmd_count - 1; i >= 0; i--) {
        const struct cmd_block *b = &t->cmds[(t->cmd_head + i) % CMD_CAP];
        if (b->has_output && b->state == CMD_STATE_DONE)
            return b;
    }
    return NULL;
}

static void term_clear_region(struct term_state *t, int r0, int c0, int r1, int c1)
{
    struct cell bl = blank_cell(t);
    for (int r = r0; r <= r1; r++) {
        if (r < 0 || r >= t->rows) continue;
        int sc = (r == r0) ? c0 : 0;
        int ec = (r == r1) ? c1 : (t->cols - 1);
        for (int c = sc; c <= ec; c++) {
            if (c >= 0 && c < t->cols) t->grid[r][c] = bl;
        }
        if (sc == 0 && ec >= t->cols - 1 && !t->in_alt) {
            t->row_wrapped[r] = 0;
            t->row_marks[r] = 0;
            t->row_cmd_id[r] = (int16_t)t->active_cmd_id;
        }
    }
}

static void term_scroll_up(struct term_state *t, int top, int bot, int n)
{
    if (top < 0) top = 0;
    if (bot >= t->rows) bot = t->rows - 1;
    if (n <= 0 || top > bot) return;
    if (n > bot - top + 1) n = bot - top + 1;

    if (!t->in_alt && top == 0 && bot == t->rows - 1) {
        for (int i = 0; i < n; i++)
            sb_push_grid_row(t, i);
    }

    for (int r = top; r <= bot - n; r++) {
        memcpy(t->grid[r], t->grid[r + n], sizeof(t->grid[0]));
        if (!t->in_alt) {
            t->row_wrapped[r] = t->row_wrapped[r + n];
            t->row_marks[r] = t->row_marks[r + n];
            t->row_cmd_id[r] = t->row_cmd_id[r + n];
        }
    }
    struct cell bl = blank_cell(t);
    for (int r = bot - n + 1; r <= bot; r++) {
        for (int c = 0; c < MAX_COLS; c++) t->grid[r][c] = bl;
        if (!t->in_alt) {
            t->row_wrapped[r] = 0;
            t->row_marks[r] = 0;
            t->row_cmd_id[r] = (int16_t)t->active_cmd_id;
        }
    }
}

static void term_scroll_down(struct term_state *t, int top, int bot, int n)
{
    if (top < 0) top = 0;
    if (bot >= t->rows) bot = t->rows - 1;
    if (n <= 0 || top > bot) return;
    if (n > bot - top + 1) n = bot - top + 1;
    for (int r = bot; r >= top + n; r--) {
        memcpy(t->grid[r], t->grid[r - n], sizeof(t->grid[0]));
        if (!t->in_alt) {
            t->row_wrapped[r] = t->row_wrapped[r - n];
            t->row_marks[r] = t->row_marks[r - n];
            t->row_cmd_id[r] = t->row_cmd_id[r - n];
        }
    }
    struct cell bl = blank_cell(t);
    for (int r = top; r < top + n; r++) {
        for (int c = 0; c < MAX_COLS; c++) t->grid[r][c] = bl;
        if (!t->in_alt) {
            t->row_wrapped[r] = 0;
            t->row_marks[r] = 0;
            t->row_cmd_id[r] = (int16_t)t->active_cmd_id;
        }
    }
}

static void term_init(struct term_state *t, int cols, int rows)
{
    memset(t, 0, sizeof(*t));
    t->cols = cols;
    t->rows = rows;
    t->cur_fg = CSPEC_DEF_FG;
    t->cur_bg = CSPEC_DEF_BG;
    t->scroll_top = 0;
    t->scroll_bot = rows - 1;
    t->cursor_vis = 1;
    t->autowrap = 1;
    t->next_cmd_id = 1;
    t->active_cmd_id = -1;
    struct cell bl = blank_cell(t);
    for (int r = 0; r < MAX_ROWS; r++) {
        t->row_cmd_id[r] = -1;
        for (int c = 0; c < MAX_COLS; c++)
            t->grid[r][c] = t->alt_grid[r][c] = bl;
    }
}

static void term_soft_reset(struct term_state *t)
{
    t->cx = t->cy = 0;
    t->saved_cx = t->saved_cy = 0;
    t->cur_fg = CSPEC_DEF_FG;
    t->cur_bg = CSPEC_DEF_BG;
    t->cur_attr = 0;
    t->scroll_top = 0;
    t->scroll_bot = t->rows - 1;
    t->cursor_vis = 1;
    t->app_cursor = 0;
    t->autowrap = 1;
    t->wrap_pending = 0;
    t->in_alt = 0;
    t->g0_acs = 0;
    term_clear_region(t, 0, 0, t->rows - 1, MAX_COLS - 1);
}

static void term_resize(struct term_state *t, int new_cols, int new_rows, int master_fd, pid_t child_pid)
{
    if (new_cols > MAX_COLS) new_cols = MAX_COLS;
    if (new_rows > MAX_ROWS) new_rows = MAX_ROWS;
    if (new_cols == t->cols && new_rows == t->rows) return;

    int old_rows = t->rows;
    if (t->cy >= new_rows) {
        int shift = t->cy - (new_rows - 1);
        term_scroll_up(t, 0, old_rows - 1, shift);
        t->cy = new_rows - 1;
    } else if (new_rows > old_rows) {
        struct cell bl = blank_cell(t);
        for (int r = old_rows; r < new_rows; r++) {
            for (int c = 0; c < MAX_COLS; c++) t->grid[r][c] = bl;
            t->row_wrapped[r] = 0;
            t->row_marks[r] = 0;
            t->row_cmd_id[r] = (int16_t)t->active_cmd_id;
        }
    }
    if (t->cx >= new_cols) t->cx = new_cols - 1;
    t->cols = new_cols;
    t->rows = new_rows;
    t->scroll_top = 0;
    t->scroll_bot = new_rows - 1;
    t->wrap_pending = 0;

    if (master_fd >= 0) {
        struct winsize ws = {
            .ws_row = (unsigned short)new_rows,
            .ws_col = (unsigned short)new_cols,
            .ws_xpixel = LCD_W,
            .ws_ypixel = LCD_H,
        };
        (void)ioctl(master_fd, TIOCSWINSZ, &ws);
        if (child_pid > 0) kill(-child_pid, SIGWINCH);
    }
}

static uint32_t map_acs(uint32_t ch)
{
    switch (ch) {
        case 'j': return 0x2518;
        case 'k': return 0x2510;
        case 'l': return 0x250C;
        case 'm': return 0x2514;
        case 'n': return 0x253C;
        case 'q': return 0x2500;
        case 't': return 0x251C;
        case 'u': return 0x2524;
        case 'v': return 0x2534;
        case 'w': return 0x252C;
        case 'x': return 0x2502;
        case 'a': return 0x2592;
        case '`': case '+': case '-': case '.': return '*';
        default: return ch;
    }
}

static void term_put_cp(struct term_state *t, uint32_t cp)
{
    if (t->g0_acs && cp >= 0x5F && cp <= 0x7E)
        cp = map_acs(cp);

    if (t->wrap_pending) {
        if (t->autowrap) {
            if (!t->in_alt && t->cy >= 0 && t->cy < MAX_ROWS)
                t->row_wrapped[t->cy] = 1;
            t->cx = 0;
            if (t->cy == t->scroll_bot)
                term_scroll_up(t, t->scroll_top, t->scroll_bot, 1);
            else if (t->cy < t->rows - 1)
                t->cy++;
        }
        t->wrap_pending = 0;
    }

    t->grid[t->cy][t->cx].ch = cp;
    t->grid[t->cy][t->cx].fg_spec = t->cur_fg;
    t->grid[t->cy][t->cx].bg_spec = t->cur_bg;
    t->grid[t->cy][t->cx].attr = t->cur_attr;
    if (!t->in_alt && t->active_cmd_id > 0 && t->row_cmd_id[t->cy] <= 0)
        t->row_cmd_id[t->cy] = (int16_t)t->active_cmd_id;

    if (t->cx < t->cols - 1)
        t->cx++;
    else
        t->wrap_pending = 1;
}

static void term_handle_sgr(struct term_state *t, const int *p, int np)
{
    if (np == 0) {
        t->cur_fg = CSPEC_DEF_FG;
        t->cur_bg = CSPEC_DEF_BG;
        t->cur_attr = 0;
        return;
    }
    for (int i = 0; i < np; i++) {
        int v = p[i];
        if (v == 0) {
            t->cur_fg = CSPEC_DEF_FG;
            t->cur_bg = CSPEC_DEF_BG;
            t->cur_attr = 0;
        } else if (v == 1) t->cur_attr |= ATTR_BOLD;
        else if (v == 4) t->cur_attr |= ATTR_ULINE;
        else if (v == 7) t->cur_attr |= ATTR_REV;
        else if (v == 22) t->cur_attr &= (uint8_t)~ATTR_BOLD;
        else if (v == 24) t->cur_attr &= (uint8_t)~ATTR_ULINE;
        else if (v == 27) t->cur_attr &= (uint8_t)~ATTR_REV;
        else if (v >= 30 && v <= 37) t->cur_fg = CSPEC_IDX(v - 30);
        else if (v == 39) t->cur_fg = CSPEC_DEF_FG;
        else if (v >= 40 && v <= 47) t->cur_bg = CSPEC_IDX(v - 40);
        else if (v == 49) t->cur_bg = CSPEC_DEF_BG;
        else if (v >= 90 && v <= 97) t->cur_fg = CSPEC_IDX(v - 90 + 8);
        else if (v >= 100 && v <= 107) t->cur_bg = CSPEC_IDX(v - 100 + 8);
        else if ((v == 38 || v == 48) && i + 1 < np) {
            int is_fg = (v == 38);
            if (p[i + 1] == 5 && i + 2 < np) {
                uint16_t c = CSPEC_IDX(p[i + 2]);
                if (is_fg) t->cur_fg = c; else t->cur_bg = c;
                i += 2;
            } else if (p[i + 1] == 2 && i + 4 < np) {
                uint16_t c = CSPEC_RGB(p[i + 2] & 0xFF, p[i + 3] & 0xFF, p[i + 4] & 0xFF);
                if (is_fg) t->cur_fg = c; else t->cur_bg = c;
                i += 4;
            }
        }
    }
}

static void term_enter_alt(struct term_state *t, int enter)
{
    if (enter && !t->in_alt) {
        memcpy(t->alt_grid, t->grid, sizeof(t->grid));
        t->alt_saved_cx = t->cx;
        t->alt_saved_cy = t->cy;
        t->in_alt = 1;
        t->alt_changed = 1;
        term_clear_region(t, 0, 0, MAX_ROWS - 1, MAX_COLS - 1);
        t->cx = t->cy = 0;
    } else if (!enter && t->in_alt) {
        memcpy(t->grid, t->alt_grid, sizeof(t->grid));
        t->cx = t->alt_saved_cx < t->cols ? t->alt_saved_cx : t->cols - 1;
        t->cy = t->alt_saved_cy < t->rows ? t->alt_saved_cy : t->rows - 1;
        t->in_alt = 0;
        t->alt_changed = 1;
    }
    t->wrap_pending = 0;
}

static void capture_cmd_preview(struct term_state *t, struct cmd_block *blk)
{
    blk->preview[0] = '\0';
    if (blk->input_abs < t->sb_base_abs) return;
    int vrow = (int)(blk->input_abs - t->sb_base_abs);
    int max_c = 0;
    const struct cell *cells = term_get_vrow(t, vrow, NULL, NULL, NULL, &max_c);
    if (!cells) return;
    int start_c = blk->input_col;
    if (start_c < 0 || start_c >= max_c) start_c = 0;
    int out = 0;
    int started = 0;
    for (int c = start_c; c < max_c && out < (int)sizeof(blk->preview) - 1; c++) {
        uint32_t cp = cells[c].ch;
        if (cp < 0x20 || cp > 0x7E) cp = ' ';
        if (!started && cp == ' ') continue;
        started = 1;
        blk->preview[out++] = (char)cp;
    }
    while (out > 0 && blk->preview[out - 1] == ' ') out--;
    blk->preview[out] = '\0';
}

static void term_exec_osc(struct term_state *t)
{
    t->osc_buf[t->osc_len] = '\0';
    if ((strncmp(t->osc_buf, "0;", 2) == 0 || strncmp(t->osc_buf, "2;", 2) == 0)) {
        const char * src = t->osc_buf + 2;
        size_t j = 0;
        for (; *src && j + 1 < sizeof(t->title); src++) {
            if ((unsigned char)*src >= 0x20 && (unsigned char)*src <= 0x7E)
                t->title[j++] = *src;
        }
        t->title[j] = '\0';
        return;
    }
    if (t->in_alt || strncmp(t->osc_buf, "133;", 4) != 0)
        return;

    const char *arg = t->osc_buf + 4;
    char kind = arg[0];
    uint64_t cur_abs = term_cur_abs_row(t, t->cy);

    if (kind == 'A') {
        struct cmd_block *blk = NULL;
        if (t->cmd_count > 0) {
            struct cmd_block *last = &t->cmds[(t->cmd_head + t->cmd_count - 1) % CMD_CAP];
            if (!last->has_output && last->state == CMD_STATE_PROMPT)
                blk = last;
            else if (last->state == CMD_STATE_RUNNING) {
                last->state = CMD_STATE_DONE;
                last->end_abs = (cur_abs > last->output_abs) ? (cur_abs - 1) : last->output_abs;
            }
        }
        if (!blk) {
            int slot;
            if (t->cmd_count < CMD_CAP) {
                slot = (t->cmd_head + t->cmd_count) % CMD_CAP;
                t->cmd_count++;
            } else {
                slot = t->cmd_head;
                t->cmd_head = (t->cmd_head + 1) % CMD_CAP;
            }
            blk = &t->cmds[slot];
            memset(blk, 0, sizeof(*blk));
            blk->id = t->next_cmd_id++;
            if (t->next_cmd_id > 30000) t->next_cmd_id = 1;
        }
        blk->prompt_abs = cur_abs;
        blk->input_abs = cur_abs;
        blk->output_abs = cur_abs;
        blk->end_abs = cur_abs;
        blk->input_col = t->cx;
        blk->has_output = 0;
        blk->state = CMD_STATE_PROMPT;
        blk->exit_code = 0;
        blk->preview[0] = '\0';
        t->active_cmd_id = blk->id;
        t->row_marks[t->cy] |= MARK_PROMPT;
        t->row_cmd_id[t->cy] = (int16_t)blk->id;
    } else if (kind == 'B') {
        struct cmd_block *blk = cmd_find_by_id(t, t->active_cmd_id);
        if (blk) {
            blk->input_abs = cur_abs;
            blk->input_col = t->cx;
            t->row_marks[t->cy] |= MARK_INPUT;
            t->row_cmd_id[t->cy] = (int16_t)blk->id;
        }
    } else if (kind == 'C') {
        struct cmd_block *blk = cmd_find_by_id(t, t->active_cmd_id);
        if (!blk) {
            int slot = (t->cmd_count < CMD_CAP) ? ((t->cmd_head + t->cmd_count++) % CMD_CAP)
                                                : (t->cmd_head = (t->cmd_head + 1) % CMD_CAP, (t->cmd_head + CMD_CAP - 1) % CMD_CAP);
            blk = &t->cmds[slot];
            memset(blk, 0, sizeof(*blk));
            blk->id = t->next_cmd_id++;
            blk->prompt_abs = cur_abs;
            blk->input_abs = cur_abs;
            t->active_cmd_id = blk->id;
        }
        capture_cmd_preview(t, blk);
        blk->output_abs = (cur_abs == blk->input_abs && t->cx > 0) ? (cur_abs + 1) : cur_abs;
        blk->end_abs = blk->output_abs;
        blk->has_output = 1;
        blk->state = CMD_STATE_RUNNING;
        t->row_marks[t->cy] |= MARK_OUTPUT;
        t->row_cmd_id[t->cy] = (int16_t)blk->id;
    } else if (kind == 'D') {
        int ec = 0;
        if (arg[1] == ';') ec = atoi(arg + 2);
        struct cmd_block *blk = cmd_find_by_id(t, t->active_cmd_id);
        if (blk) {
            blk->exit_code = ec;
            blk->state = CMD_STATE_DONE;
            uint64_t end_r = (t->cx == 0 && cur_abs > blk->output_abs) ? (cur_abs - 1) : cur_abs;
            if (end_r < blk->output_abs) end_r = blk->output_abs;
            blk->end_abs = end_r;
            t->row_marks[t->cy] |= MARK_DONE;
        }
    }
}

static void term_exec_csi(struct term_state *t, char final, int pty_fd)
{
    t->csi_buf[t->csi_len] = '\0';
    char lead = t->csi_buf[0];
    int priv = (lead == '?');
    if (lead == '>' || lead == '=' || lead == '<') {
        if (lead == '>' && final == 'c' && pty_fd >= 0) {
            ssize_t wr = write(pty_fd, "\x1b[>0;10;1c", 10);
            (void)wr;
        }
        return;
    }
    /* Ignore CSI sequences carrying intermediate bytes (' ', '$', '"', '\'', '*', '+') */
    for (int i = 0; i < t->csi_len; i++) {
        unsigned char ch = (unsigned char)t->csi_buf[i];
        if (ch >= 0x20 && ch <= 0x2F)
            return;
    }
    const char *s = priv ? (t->csi_buf + 1) : t->csi_buf;

    int params[16] = {0};
    int np = 0;
    while (*s && np < 16) {
        if (isdigit((unsigned char)*s)) {
            params[np++] = (int)strtol(s, (char **)&s, 10);
            if (*s == ';' || *s == ':') s++;
        } else if (*s == ';' || *s == ':') {
            params[np++] = 0;
            s++;
        } else {
            s++;
        }
    }

    int p0 = (np >= 1 && params[0] > 0) ? params[0] : 1;
    int p1 = (np >= 2 && params[1] > 0) ? params[1] : 1;

    if (priv) {
        int set = (final == 'h');
        if (final == 'h' || final == 'l') {
            for (int i = 0; i < np; i++) {
                switch (params[i]) {
                    case 1: t->app_cursor = set; break;
                    case 7: t->autowrap = set; break;
                    case 25: t->cursor_vis = set; break;
                    case 47:
                    case 1047:
                    case 1049: term_enter_alt(t, set); break;
                }
            }
        }
        return;
    }

    switch (final) {
        case 'A': t->cy -= p0; if (t->cy < 0) t->cy = 0; t->wrap_pending = 0; break;
        case 'B': t->cy += p0; if (t->cy >= t->rows) t->cy = t->rows - 1; t->wrap_pending = 0; break;
        case 'C': t->cx += p0; if (t->cx >= t->cols) t->cx = t->cols - 1; t->wrap_pending = 0; break;
        case 'D': t->cx -= p0; if (t->cx < 0) t->cx = 0; t->wrap_pending = 0; break;
        case 'E': t->cy += p0; if (t->cy >= t->rows) t->cy = t->rows - 1; t->cx = 0; t->wrap_pending = 0; break;
        case 'F': t->cy -= p0; if (t->cy < 0) t->cy = 0; t->cx = 0; t->wrap_pending = 0; break;
        case 'G': t->cx = p0 - 1; if (t->cx >= t->cols) t->cx = t->cols - 1; t->wrap_pending = 0; break;
        case 'd': t->cy = p0 - 1; if (t->cy >= t->rows) t->cy = t->rows - 1; t->wrap_pending = 0; break;
        case 'H':
        case 'f':
            t->cy = p0 - 1;
            t->cx = p1 - 1;
            if (t->cy < 0) t->cy = 0;
            if (t->cy >= t->rows) t->cy = t->rows - 1;
            if (t->cx < 0) t->cx = 0;
            if (t->cx >= t->cols) t->cx = t->cols - 1;
            t->wrap_pending = 0;
            break;
        case 'J': {
            int mode = (np >= 1) ? params[0] : 0;
            if (mode == 3 && !t->in_alt) {
                t->sb_base_abs += (uint64_t)t->sb_count;
                t->sb_head = 0;
                t->sb_count = 0;
            } else if (mode == 0) term_clear_region(t, t->cy, t->cx, t->rows - 1, t->cols - 1);
            else if (mode == 1) term_clear_region(t, 0, 0, t->cy, t->cx);
            else term_clear_region(t, 0, 0, t->rows - 1, t->cols - 1);
            break;
        }
        case 'K': {
            int mode = (np >= 1) ? params[0] : 0;
            if (mode == 0) term_clear_region(t, t->cy, t->cx, t->cy, t->cols - 1);
            else if (mode == 1) term_clear_region(t, t->cy, 0, t->cy, t->cx);
            else term_clear_region(t, t->cy, 0, t->cy, t->cols - 1);
            break;
        }
        case 'X': {
            int end = t->cx + p0 - 1;
            if (end >= t->cols) end = t->cols - 1;
            term_clear_region(t, t->cy, t->cx, t->cy, end);
            break;
        }
        case 'L':
            if (t->cy >= t->scroll_top && t->cy <= t->scroll_bot)
                term_scroll_down(t, t->cy, t->scroll_bot, p0);
            break;
        case 'M':
            if (t->cy >= t->scroll_top && t->cy <= t->scroll_bot)
                term_scroll_up(t, t->cy, t->scroll_bot, p0);
            break;
        case '@': {
            int n = p0;
            if (t->cx + n > t->cols) n = t->cols - t->cx;
            for (int c = t->cols - 1; c >= t->cx + n; c--)
                t->grid[t->cy][c] = t->grid[t->cy][c - n];
            term_clear_region(t, t->cy, t->cx, t->cy, t->cx + n - 1);
            break;
        }
        case 'P': {
            int n = p0;
            if (t->cx + n > t->cols) n = t->cols - t->cx;
            for (int c = t->cx; c < t->cols - n; c++)
                t->grid[t->cy][c] = t->grid[t->cy][c + n];
            term_clear_region(t, t->cy, t->cols - n, t->cy, t->cols - 1);
            break;
        }
        case 'S': term_scroll_up(t, t->scroll_top, t->scroll_bot, p0); break;
        case 'T': term_scroll_down(t, t->scroll_top, t->scroll_bot, p0); break;
        case 'r': {
            int top = (np >= 1 && params[0] > 0) ? params[0] - 1 : 0;
            int bot = (np >= 2 && params[1] > 0) ? params[1] - 1 : t->rows - 1;
            if (top >= 0 && bot < t->rows && top < bot) {
                t->scroll_top = top;
                t->scroll_bot = bot;
                t->cx = t->cy = 0;
                t->wrap_pending = 0;
            }
            break;
        }
        case 's': t->saved_cx = t->cx; t->saved_cy = t->cy; break;
        case 'u': t->cx = t->saved_cx; t->cy = t->saved_cy; t->wrap_pending = 0; break;
        case 'm': term_handle_sgr(t, params, np); break;
        case 'n':
            if (pty_fd >= 0 && np >= 1 && params[0] == 6) {
                char rep[32];
                int rl = snprintf(rep, sizeof(rep), "\x1b[%d;%dR", t->cy + 1, t->cx + 1);
                ssize_t wr = write(pty_fd, rep, (size_t)rl);
                (void)wr;
            }
            break;
        case 'c':
            if (pty_fd >= 0) {
                ssize_t wr = write(pty_fd, "\x1b[?1;2c", 7);
                (void)wr;
            }
            break;
    }
}

static void term_feed(struct term_state *t, const uint8_t *buf, size_t len, int pty_fd)
{
    for (size_t i = 0; i < len; i++) {
        uint8_t b = buf[i];
        if (t->state == 3) {
            if (b == 0x07) {
                term_exec_osc(t);
                t->state = 0;
            } else if (b == 0x1B) {
                t->state = 4;
            } else if (t->osc_len < (int)sizeof(t->osc_buf) - 1) {
                t->osc_buf[t->osc_len++] = (char)b;
            }
            continue;
        }
        if (t->state == 4) {
            if (b == '\\') {
                term_exec_osc(t);
                t->state = 0;
            } else {
                t->state = 3;
            }
            continue;
        }
        if (b == 0x1B) {
            t->state = 1;
            t->utf8_rem = 0;
            continue;
        }
        if (t->state == 1) {
            t->state = 0;
            if (b == '[') { t->state = 2; t->csi_len = 0; }
            else if (b == ']') { t->state = 3; t->osc_len = 0; }
            else if (b == '(') { t->state = 5; }
            else if (b == ')' || b == '*' || b == '+') { t->state = 6; }
            else if (b == '7') { t->saved_cx = t->cx; t->saved_cy = t->cy; }
            else if (b == '8') { t->cx = t->saved_cx; t->cy = t->saved_cy; t->wrap_pending = 0; }
            else if (b == 'D') {
                if (t->cy == t->scroll_bot) term_scroll_up(t, t->scroll_top, t->scroll_bot, 1);
                else if (t->cy < t->rows - 1) t->cy++;
            } else if (b == 'M') {
                if (t->cy == t->scroll_top) term_scroll_down(t, t->scroll_top, t->scroll_bot, 1);
                else if (t->cy > 0) t->cy--;
            } else if (b == 'E') {
                if (!t->in_alt) t->row_wrapped[t->cy] = 0;
                t->cx = 0;
                if (t->cy == t->scroll_bot) term_scroll_up(t, t->scroll_top, t->scroll_bot, 1);
                else if (t->cy < t->rows - 1) t->cy++;
            } else if (b == 'c') {
                term_soft_reset(t);
            }
            continue;
        }
        if (t->state == 5) { t->g0_acs = (b == '0'); t->state = 0; continue; }
        if (t->state == 6) { t->state = 0; continue; }
        if (t->state == 2) {
            if (b >= 0x40 && b <= 0x7E) {
                term_exec_csi(t, (char)b, pty_fd);
                t->state = 0;
            } else if (t->csi_len < (int)sizeof(t->csi_buf) - 1) {
                t->csi_buf[t->csi_len++] = (char)b;
            }
            continue;
        }

        if (b == '\r') { t->cx = 0; t->wrap_pending = 0; continue; }
        if (b == '\n' || b == '\v' || b == '\f') {
            if (!t->in_alt && t->cy >= 0 && t->cy < MAX_ROWS)
                t->row_wrapped[t->cy] = 0;
            t->wrap_pending = 0;
            if (t->cy == t->scroll_bot) term_scroll_up(t, t->scroll_top, t->scroll_bot, 1);
            else if (t->cy < t->rows - 1) t->cy++;
            if (!t->in_alt && t->active_cmd_id > 0 && t->row_cmd_id[t->cy] <= 0)
                t->row_cmd_id[t->cy] = (int16_t)t->active_cmd_id;
            continue;
        }
        if (b == '\b' || b == 0x7F) {
            if (t->cx > 0) t->cx--;
            t->wrap_pending = 0;
            continue;
        }
        if (b == '\t') {
            int next = (t->cx + 8) & ~7;
            if (next >= t->cols) next = t->cols - 1;
            t->cx = next;
            t->wrap_pending = 0;
            continue;
        }
        if (b == 0x0E) { t->g0_acs = 1; continue; }
        if (b == 0x0F) { t->g0_acs = 0; continue; }
        if (b < 0x20) continue;

        if (t->utf8_rem > 0) {
            if ((b & 0xC0) == 0x80) {
                t->utf8_cp = (t->utf8_cp << 6) | (b & 0x3F);
                if (--t->utf8_rem == 0) {
                    if (!(t->utf8_cp >= 0x0300 && t->utf8_cp <= 0x036F) &&
                        t->utf8_cp != 0xFE0F && t->utf8_cp != 0x200B)
                        term_put_cp(t, t->utf8_cp);
                }
                continue;
            }
            t->utf8_rem = 0;
        }
        if ((b & 0x80) == 0) {
            term_put_cp(t, b);
        } else if ((b & 0xE0) == 0xC0) {
            t->utf8_cp = b & 0x1F;
            t->utf8_rem = 1;
        } else if ((b & 0xF0) == 0xE0) {
            t->utf8_cp = b & 0x0F;
            t->utf8_rem = 2;
        } else if ((b & 0xF8) == 0xF0) {
            t->utf8_cp = b & 0x07;
            t->utf8_rem = 3;
        }
    }
}

static void draw_cell(int px, int py, enum font_mode fm, enum theme_id th, const struct cell *c, int is_cursor)
{
    int cw = FONT_SPECS[fm].cw;
    int ch = FONT_SPECS[fm].ch;
    int bold = (c->attr & ATTR_BOLD) != 0;
    uint16_t fg = resolve_cspec(th, c->fg_spec, 0, bold);
    uint16_t bg = resolve_cspec(th, c->bg_spec, 1, 0);
    if (c->attr & ATTR_REV) { uint16_t tmp = fg; fg = bg; bg = tmp; }
    if (is_cursor) { fg = theme_cursor_fg(th); bg = theme_cursor_bg(th); }

    fill_rect(px, py, cw, ch, bg);
    uint32_t cp = c->ch;

    if (cp >= 0x20 && cp <= 0x7E) {
        if (fm == FONT_PROFONT12) {
            const uint8_t *g = PROFONT_6X12[cp - 0x20];
            for (int ry = 0; ry < 12; ry++) {
                uint8_t bits = g[ry];
                if (!bits) continue;
                uint16_t *row = &g_buf[(py + ry) * LCD_W + px];
                for (int rx = 0; rx < 6; rx++) {
                    if (bits & (1U << (5 - rx))) row[rx] = fg;
                }
            }
        } else if (fm == FONT_PROFONT15) {
            const uint8_t *g = PROFONT_7X15[cp - 0x20];
            for (int ry = 0; ry < 15; ry++) {
                uint8_t bits = g[ry];
                if (!bits) continue;
                uint16_t *row = &g_buf[(py + ry) * LCD_W + px];
                for (int rx = 0; rx < 7; rx++) {
                    if (bits & (1U << (6 - rx))) row[rx] = fg;
                }
            }
        } else if (fm == FONT_PROFONT11) {
            const uint8_t *g = PROFONT_6X11[cp - 0x20];
            for (int ry = 0; ry < 11; ry++) {
                uint8_t bits = g[ry];
                if (!bits) continue;
                uint16_t *row = &g_buf[(py + ry) * LCD_W + px];
                for (int rx = 0; rx < 6; rx++) {
                    if (bits & (1U << (5 - rx))) row[rx] = fg;
                }
            }
        } else {
            const uint8_t *g = FONT3X6[cp - 0x20];
            for (int ry = 0; ry < 6; ry++) {
                uint8_t bits = g[ry];
                if (!bits) continue;
                uint16_t *row = &g_buf[(py + ry) * LCD_W + px];
                if (bits & 4) row[0] = fg;
                if (bits & 2) row[1] = fg;
                if (bits & 1) row[2] = fg;
            }
        }
    } else if (cp >= 0x2500 && cp <= 0x257F) {
        int h_left = 0, h_right = 0, v_up = 0, v_dn = 0;
        switch (cp) {
            case 0x2500: case 0x2501: case 0x254C: case 0x2550: h_left = h_right = 1; break;
            case 0x2502: case 0x2503: case 0x254E: case 0x2551: v_up = v_dn = 1; break;
            case 0x250C: case 0x250F: case 0x2554: case 0x256D: h_right = v_dn = 1; break;
            case 0x2510: case 0x2513: case 0x2557: case 0x256E: h_left = v_dn = 1; break;
            case 0x2514: case 0x2517: case 0x255A: case 0x2570: h_right = v_up = 1; break;
            case 0x2518: case 0x251B: case 0x255D: case 0x256F: h_left = v_up = 1; break;
            case 0x251C: case 0x2523: case 0x2560: v_up = v_dn = h_right = 1; break;
            case 0x2524: case 0x252B: case 0x2563: v_up = v_dn = h_left = 1; break;
            case 0x252C: case 0x2533: case 0x2566: h_left = h_right = v_dn = 1; break;
            case 0x2534: case 0x253B: case 0x2569: h_left = h_right = v_up = 1; break;
            default: h_left = h_right = v_up = v_dn = 1; break;
        }
        int mx = cw / 2;
        int my = ch / 2;
        if (h_left)  fill_rect(px, py + my, mx + 1, 1, fg);
        if (h_right) fill_rect(px + mx, py + my, cw - mx, 1, fg);
        if (v_up)    fill_rect(px + mx, py, 1, my + 1, fg);
        if (v_dn)    fill_rect(px + mx, py + my, 1, ch - my, fg);
    } else if (cp >= 0x2580 && cp <= 0x259F) {
        if (cp == 0x2580) fill_rect(px, py, cw, ch / 2, fg);
        else if (cp >= 0x2581 && cp <= 0x2588) {
            int h = ((int)(cp - 0x2580) * ch + 4) / 8;
            if (h < 1) h = 1;
            fill_rect(px, py + ch - h, cw, h, fg);
        } else if (cp >= 0x2589 && cp <= 0x258F) {
            int w = ((int)(0x2590 - cp) * cw + 4) / 8;
            if (w < 1) w = 1;
            fill_rect(px, py, w, ch, fg);
        } else if (cp == 0x2590) fill_rect(px + cw / 2, py, cw - cw / 2, ch, fg);
        else if (cp == 0x2591 || cp == 0x2592 || cp == 0x2593) {
            int step = (cp == 0x2591) ? 3 : 2;
            for (int ry = 0; ry < ch; ry++)
                for (int rx = 0; rx < cw; rx++)
                    if (((rx + ry) % step) == 0)
                        g_buf[(py + ry) * LCD_W + px + rx] = fg;
        } else {
            fill_rect(px, py, cw, ch, fg);
        }
    } else if (cp >= 0x2800 && cp <= 0x28FF) {
        uint8_t br = (uint8_t)(cp - 0x2800);
        int x0 = cw / 4, x1 = (cw * 3) / 4;
        int dy[4] = { ch / 8, (ch * 3) / 8, (ch * 5) / 8, (ch * 7) / 8 };
        for (int row = 0; row < 3; row++) {
            if (br & (1 << row))       g_buf[(py + dy[row]) * LCD_W + px + x0] = fg;
            if (br & (1 << (row + 3))) g_buf[(py + dy[row]) * LCD_W + px + x1] = fg;
        }
        if (br & 0x40) g_buf[(py + dy[3]) * LCD_W + px + x0] = fg;
        if (br & 0x80) g_buf[(py + dy[3]) * LCD_W + px + x1] = fg;
    } else if (cp > 0x7E) {
        fill_rect(px + cw / 2 - 1, py + ch / 2 - 1, 2, 2, fg);
    }

    if (c->attr & ATTR_ULINE)
        fill_rect(px, py + ch - 2, cw - 1, 1, fg);
}

struct chrome_palette {
    uint16_t bar_bg;
    uint16_t border;
    uint16_t pill_idle;
    uint16_t pill_act;
    uint16_t text;
    uint16_t dim;
    uint16_t accent;
    uint16_t ok;
    uint16_t err;
    uint16_t panel;
};

static struct chrome_palette get_chrome_pal(enum theme_id th)
{
    struct chrome_palette p;
    if (th == THEME_OG_FLIPPER) {
        p.bar_bg = rgb565(0xd8, 0x66, 0x00);
        p.border = rgb565(0x00, 0x00, 0x00);
        p.pill_idle = rgb565(0xff, 0x82, 0x00);
        p.pill_act = rgb565(0x00, 0x00, 0x00);
        p.text = rgb565(0x00, 0x00, 0x00);
        p.dim = rgb565(0x3a, 0x1a, 0x00);
        p.accent = rgb565(0x00, 0x00, 0x00);
        p.ok = rgb565(0x00, 0x44, 0x14);
        p.err = rgb565(0x78, 0x00, 0x00);
        p.panel = rgb565(0xf2, 0x78, 0x00);
    } else if (th == THEME_FLIPPER_MONO) {
        p.bar_bg = rgb565(0xe4, 0xe4, 0xe4);
        p.border = rgb565(0x00, 0x00, 0x00);
        p.pill_idle = rgb565(0xff, 0xff, 0xff);
        p.pill_act = rgb565(0x00, 0x00, 0x00);
        p.text = rgb565(0x00, 0x00, 0x00);
        p.dim = rgb565(0x48, 0x48, 0x48);
        p.accent = rgb565(0x00, 0x00, 0x00);
        p.ok = rgb565(0x00, 0x00, 0x00);
        p.err = rgb565(0x00, 0x00, 0x00);
        p.panel = rgb565(0xf4, 0xf4, 0xf4);
    } else {
        p.bar_bg = rgb565(12, 24, 48);
        p.border = rgb565(36, 62, 102);
        p.pill_idle = rgb565(18, 34, 62);
        p.pill_act = rgb565(40, 126, 238);
        p.text = rgb565(235, 243, 255);
        p.dim = rgb565(126, 152, 188);
        p.accent = rgb565(56, 196, 255);
        p.ok = rgb565(42, 218, 132);
        p.err = rgb565(248, 82, 96);
        p.panel = rgb565(14, 22, 38);
    }
    return p;
}

static void draw_softkey_bar(enum theme_id th, const char *labels[5], int active_slot, int live_hint)
{
    struct chrome_palette cp = get_chrome_pal(th);
    int y0 = LCD_H - BOT_BAR_H;
    fill_rect(0, y0, LCD_W, BOT_BAR_H, cp.bar_bg);
    fill_rect(0, y0, LCD_W, 1, cp.border);

    if (live_hint) {
        /* Left-edge modifier cue: sticky Fn + Ctrl/Opt + 4..8 triggers F4..F8 bezel actions */
        ui_draw_str(2, y0 + 3, "^Fn", cp.accent);
    }

    for (int i = 0; i < 5; i++) {
        if (!labels[i] || !*labels[i]) continue;
        int cx = CZ_SOFTKEY_X[i];
        int bw = 50;
        int bx = cx - bw / 2;
        int is_act = (i == active_slot);

        uint16_t bg = is_act ? cp.pill_act : cp.pill_idle;
        uint16_t brd = is_act ? cp.accent : cp.border;
        uint16_t fg = is_act ? ((th == THEME_KALI_DARK) ? rgb565(255, 255, 255) : theme_bg(th)) : cp.text;

        fill_rect(bx, y0 + 2, bw, 10, bg);
        draw_rect(bx, y0 + 2, bw, 10, brd);

        int len = (int)strlen(labels[i]);
        if (len > 8) len = 8;
        int tx = cx - (len * 6 - 1) / 2;
        ui_draw_str_clip(tx, y0 + 3, labels[i], 8, fg);

        /* Bezel alignment tick pointing directly to physical keys 4..8 */
        fill_rect(cx - 1, LCD_H - 2, 2, 2, is_act ? cp.accent : cp.dim);
    }
}

struct deck_state {
    enum ui_mode mode;
    enum ui_mode prev_mode;
    int scroll_off;       /* 0 = bottom; >0 = rows above bottom */
    int unwrap;           /* 0 = wrapped view, 1 = 2D unwrapped pan */
    int pan_x;            /* horizontal char pan when unwrap == 1 */
    int focused_cmd_idx;  /* index 0..cmd_count-1, or -1 */
    int help_tab;         /* 0 = Toggles, 1 = Term Keys, 2 = ov Keys */
    int help_sel;         /* 0..5 toggle index */
    int cached_bat;
    int cached_chg;
    double last_hw_poll;
};

static const struct cmd_block *deck_focused_cmd(const struct term_state *t, const struct deck_state *d)
{
    if (t->cmd_count <= 0) return NULL;
    if (d->focused_cmd_idx >= 0 && d->focused_cmd_idx < t->cmd_count)
        return &t->cmds[(t->cmd_head + d->focused_cmd_idx) % CMD_CAP];

    /* Infer command from top visible virtual row */
    int total = term_total_vrows(t);
    int top_v = total - t->rows - d->scroll_off;
    if (top_v < 0) top_v = 0;
    uint64_t top_abs = t->sb_base_abs + (uint64_t)top_v;
    const struct cmd_block *best = NULL;
    for (int i = 0; i < t->cmd_count; i++) {
        const struct cmd_block *b = &t->cmds[(t->cmd_head + i) % CMD_CAP];
        if (b->prompt_abs <= top_abs + 1)
            best = b;
    }
    return best ? best : cmd_latest_finished(t);
}

static void draw_top_statusbar(const struct term_state *t, const struct term_prefs *prefs,
                               const struct deck_state *d, enum theme_id th, int vis_rows)
{
    struct chrome_palette cp = get_chrome_pal(th);
    fill_rect(0, 0, LCD_W, TOP_BAR_H, cp.bar_bg);
    fill_rect(0, TOP_BAR_H - 1, LCD_W, 1, cp.border);

    int is_deck = (d->mode == UI_DECK);
    uint16_t badge_bg = is_deck ? cp.pill_act : cp.pill_idle;
    uint16_t badge_fg = is_deck ? ((th == THEME_KALI_DARK) ? rgb565(255, 255, 255) : theme_bg(th)) : cp.accent;
    fill_rect(2, 1, 28, 9, badge_bg);
    if (!is_deck) draw_rect(2, 1, 28, 9, cp.border);
    ui_draw_str(4, 2, is_deck ? "DECK" : "TERM", badge_fg);

    char mid[64] = "";
    uint16_t mid_col = cp.text;
    if (is_deck) {
        const struct cmd_block *fc = deck_focused_cmd(t, d);
        if (fc && fc->has_output) {
            if (fc->state == CMD_STATE_DONE)
                mid_col = (fc->exit_code == 0) ? cp.ok : cp.err;
            if (d->unwrap)
                snprintf(mid, sizeof(mid), "#%d[%d] x+%d %.14s",
                         fc->id, fc->exit_code, d->pan_x, fc->preview[0] ? fc->preview : "cmd");
            else
                snprintf(mid, sizeof(mid), "#%d[%s%d] -%dL %.15s",
                         fc->id, fc->exit_code == 0 ? "ok:" : "er:", fc->exit_code,
                         d->scroll_off, fc->preview[0] ? fc->preview : "cmd");
        } else {
            snprintf(mid, sizeof(mid), "Scroll -%d/%d %s",
                     d->scroll_off, t->sb_count, d->unwrap ? "PAN" : "WRP");
        }
    } else {
        const struct cmd_block *last = cmd_latest_finished(t);
        if (last) {
            mid_col = (last->exit_code == 0) ? cp.ok : cp.err;
            snprintf(mid, sizeof(mid), "%dx%d #%d:%s%d %.12s",
                     FONT_SPECS[prefs->font].cols, vis_rows, last->id,
                     last->exit_code == 0 ? "ok" : "E", last->exit_code,
                     last->preview[0] ? last->preview : (t->title[0] ? t->title : ""));
        } else {
            snprintf(mid, sizeof(mid), "%s %dx%d %s",
                     FONT_SPECS[prefs->font].short_name, FONT_SPECS[prefs->font].cols, vis_rows,
                     t->title[0] ? t->title : "zsh");
        }
    }
    ui_draw_str_clip(33, 2, mid, 33, mid_col);

    time_t now = time(NULL);
    struct tm tmv;
    localtime_r(&now, &tmv);
    char right[24];
    if (d->cached_bat >= 0)
        snprintf(right, sizeof(right), "%s%d%% %02d:%02d",
                 d->cached_chg ? "+" : "", d->cached_bat, tmv.tm_hour, tmv.tm_min);
    else
        snprintf(right, sizeof(right), "%02d:%02d", tmv.tm_hour, tmv.tm_min);
    int rx = LCD_W - (int)strlen(right) * 6 - 2;
    uint16_t rcol = (d->cached_bat >= 0 && d->cached_bat <= 15 && !d->cached_chg) ? cp.err : cp.dim;
    ui_draw_str(rx, 2, right, rcol);
}

/* Reconstruct one logical unwrapped line starting at `start_vrow` into `out_cells` (returns next vrow) */
static int build_logical_line(const struct term_state *t, int start_vrow,
                              struct cell *out_cells, int max_out, int *out_len,
                              uint8_t *marks_out, int16_t *cmd_id_out)
{
    int total = term_total_vrows(t);
    int len = 0;
    int v = start_vrow;
    uint8_t agg_marks = 0;
    int16_t cid = -1;

    while (v < total) {
        uint8_t wr = 0, mk = 0;
        int16_t rc = -1;
        int row_cols = 0;
        const struct cell *rcells = term_get_vrow(t, v, &wr, &mk, &rc, &row_cols);
        if (!rcells) break;
        agg_marks |= mk;
        if (cid <= 0 && rc > 0) cid = rc;

        int copy_n = wr ? row_cols : (int)row_trimmed_len(rcells, row_cols);
        for (int c = 0; c < copy_n && len < max_out; c++)
            out_cells[len++] = rcells[c];
        v++;
        if (!wr || (v - start_vrow) >= 32)
            break;
    }
    if (out_len) *out_len = len;
    if (marks_out) *marks_out = agg_marks;
    if (cmd_id_out) *cmd_id_out = cid;
    return v;
}

static void draw_cmd_gutter(int py, int ch, enum font_mode fm, enum theme_id th,
                            const struct term_state *t, uint8_t marks, int16_t cmd_id)
{
    if (cmd_id <= 0 && !marks) return;
    struct chrome_palette cp = get_chrome_pal(th);
    const struct cmd_block *blk = cmd_find_by_id_const(t, cmd_id);
    if (!blk && !(marks & (MARK_PROMPT | MARK_OUTPUT))) return;

    uint16_t col = cp.accent;
    if (blk) {
        if (blk->state == CMD_STATE_DONE)
            col = (blk->exit_code == 0) ? cp.ok : cp.err;
        else if (blk->state == CMD_STATE_PROMPT && !blk->has_output)
            col = cp.dim;
    }
    /* In 80-col 4x7 mode (xpad=0), draw on right spare column x=319 so col 0 glyphs stay crisp */
    int gx = (fm == FONT_DENSE_4X7) ? (LCD_W - 1) : 0;
    int gw = (fm == FONT_DENSE_4X7) ? 1 : ((marks & (MARK_PROMPT | MARK_OUTPUT)) ? 2 : 1);
    if ((marks & (MARK_PROMPT | MARK_OUTPUT)) || (blk && blk->has_output))
        fill_rect(gx, py, gw, ch, col);
}

static void render_help_modal(const struct term_prefs *prefs, const struct deck_state *d, enum theme_id th)
{
    struct chrome_palette cp = get_chrome_pal(th);
    fill_rect(0, 0, LCD_W, LCD_H, theme_bg(th));

    /* Header */
    fill_rect(0, 0, LCD_W, 13, cp.bar_bg);
    fill_rect(0, 12, LCD_W, 1, cp.border);
    fill_rect(3, 2, 28, 9, cp.pill_act);
    ui_draw_str(5, 3, "?HLP", (th == THEME_KALI_DARK) ? rgb565(255, 255, 255) : theme_bg(th));

    const char *tab_titles[3] = {
        "Cardputer Term Toggles",
        "cz-term & DECK Shortcuts",
        "ov Section & Table Keys"
    };
    ui_draw_str(36, 3, tab_titles[d->help_tab % 3], cp.text);

    if (d->help_tab == 0) {
        static const char *chrome_names[3] = { "Bottom HUD (14px)", "Top+Bottom Bars", "Fullscreen (0px)" };
        static const char *font_names[4]   = { "ProFont12 (53c)", "ProFont15 (45c)", "ProFont11 (53c)", "Dense 4x7 (80c)" };
        static const char *ov_names[3]     = { "CLI Sections", "Table 2D Pan", "Raw Pager" };
        static const char *th_names[4]     = { "Auto (czctl)", "Kali Dark", "OG Flipper", "Flipper Mono" };

        const char *keys[6] = {
            "Chrome Layout",
            "Auto-Full TUI",
            "Font Size",
            "OSC 133 Marks",
            "->OV Preset",
            "Color Theme"
        };
        const char *vals[6] = {
            chrome_names[prefs->chrome % 3],
            prefs->auto_full_tui ? "ON (1049h)" : "OFF",
            font_names[prefs->font % 4],
            prefs->show_marks ? "ON (2px bar)" : "OFF",
            ov_names[prefs->ov_mode % 3],
            th_names[prefs->theme_pref % 4]
        };

        for (int i = 0; i < 6; i++) {
            int ry = 16 + i * 22;
            int sel = (i == d->help_sel);
            fill_rect(6, ry, LCD_W - 12, 20, sel ? cp.pill_act : cp.panel);
            draw_rect(6, ry, LCD_W - 12, 20, sel ? cp.accent : cp.border);
            uint16_t kcol = sel ? ((th == THEME_KALI_DARK) ? rgb565(255, 255, 255) : theme_bg(th)) : cp.text;
            uint16_t vcol = sel ? kcol : cp.accent;
            ui_draw_str(12, ry + 6, keys[i], kcol);
            char vbuf[32];
            snprintf(vbuf, sizeof(vbuf), "< %s >", vals[i]);
            int vx = LCD_W - 12 - (int)strlen(vbuf) * 6;
            ui_draw_str(vx, ry + 6, vbuf, vcol);
        }
    } else if (d->help_tab == 1) {
        static const char *lines[] = {
            "LIVE MODE (tap sticky Fn, then Ctrl or Opt):",
            " Fn+H / ^F1 / ^F8  Open/Close Help & Toggles",
            " ^F4..^F8 (Fn+4-8) <CMD / ->OV / Font / DECK / ?HLP",
            " ^F2 / ^F3         Cycle Bars / Cycle Theme",
            " ^F9 / ^F11 / ^F12 80x24 / Std PF12 / Lrg PF15",
            " Fn+Q / W / E      1-tap DECK / <CMD / ->OV",
            " ^F10 / Hold ESC   Close ov overlay, or exit term",
            "DECK REVIEW MODE (1-tap bezel keys 4..8):",
            " [4] / [5]         Prev / Next OSC 133 Command",
            " [6] / Enter / o   Open Cmd in ov (Shift: All)",
            " [7] / w           Toggle 2D Pan/Wrap (v: Font)",
            " [8] / Esc / q     Return to Live Prompt"
        };
        for (size_t i = 0; i < sizeof(lines) / sizeof(lines[0]); i++) {
            int hdr = (i == 0 || i == 7);
            ui_draw_str_clip(6, 17 + (int)i * 11, lines[i], 51, hdr ? cp.accent : cp.text);
        }
    } else {
        static const char *lines[] = {
            "ov SECTION & 2D TABLE NAVIGATION:",
            " Space / ]       Jump to Next Section",
            " [     / ^       Jump to Previous Section",
            " S (Shift+s)     Open Interactive Sections List",
            " z               Fold / Hide Other Sections",
            " w               Toggle Line Wrap / 2D Pan",
            " Arrows          2D Scroll (Ctrl+L/R: Half-Pan)",
            " H / c / a       Pin Header / Columns / Align",
            " p               Switch Mode (cli/man/table/git)",
            " / or ?  (n/N)   Incremental Regex Search",
            " &               Filter Matching Lines (K: Clear)",
            " q or Esc        Exit ov back to cz-term"
        };
        for (size_t i = 0; i < sizeof(lines) / sizeof(lines[0]); i++) {
            int hdr = (i == 0);
            ui_draw_str_clip(6, 17 + (int)i * 11, lines[i], 51, hdr ? cp.accent : cp.text);
        }
    }

    const char *sk[5] = { "Toggles", "TermKey", "ov Keys", "->OV All", "Close" };
    draw_softkey_bar(th, sk, d->help_tab, 0);
}

static struct view_geom effective_live_geom(const struct term_state *t, const struct term_prefs *prefs)
{
    if (t->in_alt && prefs->auto_full_tui)
        return calc_geom(prefs->font, 0, 0);
    int top = (prefs->chrome == CHROME_BARS) ? 1 : 0;
    int bot = (prefs->chrome == CHROME_HUD || prefs->chrome == CHROME_BARS) ? 1 : 0;
    return calc_geom(prefs->font, top, bot);
}

static void render_ui(const struct term_state *t, const struct term_prefs *prefs,
                      const struct deck_state *d, enum theme_id th)
{
    if (d->mode == UI_HELP) {
        render_help_modal(prefs, d, th);
        return;
    }

    fill_rect(0, 0, LCD_W, LCD_H, theme_bg(th));
    int is_deck = (d->mode == UI_DECK) && !t->in_alt;
    struct view_geom g = is_deck ? calc_geom(prefs->font, 1, 1)
                                 : effective_live_geom(t, prefs);

    struct cell bl = blank_cell(t);
    int total = term_total_vrows(t);

    if (is_deck && d->unwrap) {
        /* 2D horizontal pan across reconstructed logical lines */
        int end_v = total - d->scroll_off;
        if (end_v > total) end_v = total;
        if (end_v < 1) end_v = 1;

        /* Walk backward to find up to g.rows logical line starts ending <= end_v */
        int starts[MAX_ROWS];
        int n_starts = 0;
        int cur = end_v - 1;
        while (cur >= 0 && n_starts < g.rows) {
            int s = cur;
            while (s > 0) {
                uint8_t prev_wr = 0;
                if (!term_get_vrow(t, s - 1, &prev_wr, NULL, NULL, NULL) || !prev_wr)
                    break;
                s--;
            }
            starts[n_starts++] = s;
            cur = s - 1;
        }

        struct cell lbuf[MAX_COLS * 16];
        for (int r = 0; r < g.rows; r++) {
            int py = g.y0 + r * g.ch;
            int idx = n_starts - 1 - r;
            if (idx < 0) {
                for (int c = 0; c < g.cols; c++)
                    draw_cell(g.xpad + c * g.cw, py, prefs->font, th, &bl, 0);
                continue;
            }
            int llen = 0;
            uint8_t mk = 0;
            int16_t cid = -1;
            build_logical_line(t, starts[idx], lbuf, (int)(sizeof(lbuf) / sizeof(lbuf[0])), &llen, &mk, &cid);
            for (int c = 0; c < g.cols; c++) {
                int sc = d->pan_x + c;
                const struct cell *cellp = (sc < llen) ? &lbuf[sc] : &bl;
                draw_cell(g.xpad + c * g.cw, py, prefs->font, th, cellp, 0);
            }
            if (llen > d->pan_x + g.cols) {
                struct chrome_palette cp = get_chrome_pal(th);
                fill_rect(LCD_W - 2, py + 1, 2, g.ch - 2, cp.accent);
            }
            if (prefs->show_marks)
                draw_cmd_gutter(py, g.ch, prefs->font, th, t, mk, cid);
        }
    } else {
        int off = is_deck ? d->scroll_off : 0;
        int start_v = total - g.rows - off;
        for (int r = 0; r < g.rows; r++) {
            int py = g.y0 + r * g.ch;
            int vrow = start_v + r;
            uint8_t wr = 0, mk = 0;
            int16_t cid = -1;
            int rcols = 0;
            const struct cell *rcells = term_get_vrow(t, vrow, &wr, &mk, &cid, &rcols);
            int live_gr = t->in_alt ? vrow : (vrow - t->sb_count);
            for (int c = 0; c < g.cols; c++) {
                const struct cell *cellp = (rcells && c < rcols) ? &rcells[c] : &bl;
                int is_cur = (!is_deck) && t->cursor_vis && (live_gr == t->cy && c == t->cx);
                draw_cell(g.xpad + c * g.cw, py, prefs->font, th, cellp, is_cur);
            }
            if (prefs->show_marks && !t->in_alt && rcells)
                draw_cmd_gutter(py, g.ch, prefs->font, th, t, mk, cid);
        }
    }

    if (g.show_top)
        draw_top_statusbar(t, prefs, d, th, g.rows);

    if (g.show_bot) {
        if (is_deck) {
            const char *sk[5] = {
                "<CMD",
                "CMD>",
                "->OV",
                d->unwrap ? "WRAP" : "2D PAN",
                "LIVE"
            };
            draw_softkey_bar(th, sk, d->unwrap ? 3 : -1, 0);
        } else {
            char deck_lbl[12] = "DECK";
            const struct cmd_block *last = cmd_latest_finished(t);
            if (last) {
                if (last->exit_code == 0) snprintf(deck_lbl, sizeof(deck_lbl), "DECK:OK");
                else snprintf(deck_lbl, sizeof(deck_lbl), "DECK:!%d", last->exit_code % 100);
            }
            const char *sk[5] = {
                "<CMD",
                "->OV",
                FONT_SPECS[prefs->font].short_name,
                deck_lbl,
                "?HLP"
            };
            draw_softkey_bar(th, sk, -1, 1);
        }
    }
}

/* UTF-8 & ANSI SGR exporter for `->OV` overlay PTY */
struct str_buf {
    char *data;
    size_t len;
    size_t cap;
};

static void sb_append(struct str_buf *b, const char *s, size_t n)
{
    if (n == 0) return;
    if (b->len + n + 1 > b->cap) {
        size_t ncap = b->cap ? b->cap * 2 : 8192;
        while (ncap < b->len + n + 1) ncap *= 2;
        char *nd = realloc(b->data, ncap);
        if (!nd) return;
        b->data = nd;
        b->cap = ncap;
    }
    memcpy(b->data + b->len, s, n);
    b->len += n;
    b->data[b->len] = '\0';
}

static void sb_append_utf8(struct str_buf *b, uint32_t cp)
{
    char u[4];
    if (cp < 0x80) {
        u[0] = (char)cp;
        sb_append(b, u, 1);
    } else if (cp < 0x800) {
        u[0] = (char)(0xC0 | (cp >> 6));
        u[1] = (char)(0x80 | (cp & 0x3F));
        sb_append(b, u, 2);
    } else if (cp < 0x10000) {
        u[0] = (char)(0xE0 | (cp >> 12));
        u[1] = (char)(0x80 | ((cp >> 6) & 0x3F));
        u[2] = (char)(0x80 | (cp & 0x3F));
        sb_append(b, u, 3);
    } else {
        u[0] = (char)(0xF0 | (cp >> 18));
        u[1] = (char)(0x80 | ((cp >> 12) & 0x3F));
        u[2] = (char)(0x80 | ((cp >> 6) & 0x3F));
        u[3] = (char)(0x80 | (cp & 0x3F));
        sb_append(b, u, 4);
    }
}

static void sb_append_sgr(struct str_buf *b, uint16_t fg, uint16_t bg, uint8_t attr)
{
    char seq[64];
    int n = snprintf(seq, sizeof(seq), "\x1b[0");
    if (attr & ATTR_BOLD)  n += snprintf(seq + n, sizeof(seq) - (size_t)n, ";1");
    if (attr & ATTR_ULINE) n += snprintf(seq + n, sizeof(seq) - (size_t)n, ";4");
    if (attr & ATTR_REV)   n += snprintf(seq + n, sizeof(seq) - (size_t)n, ";7");

    if ((fg & 0xFF00U) == 0x0100U) {
        int idx = fg & 0xFFU;
        if (idx < 8) n += snprintf(seq + n, sizeof(seq) - (size_t)n, ";%d", 30 + idx);
        else if (idx < 16) n += snprintf(seq + n, sizeof(seq) - (size_t)n, ";%d", 90 + idx - 8);
        else n += snprintf(seq + n, sizeof(seq) - (size_t)n, ";38;5;%d", idx);
    } else if (fg & 0x8000U) {
        int r = ((fg >> 10) & 0x1F) * 255 / 31;
        int g = ((fg >> 5) & 0x1F) * 255 / 31;
        int bl = (fg & 0x1F) * 255 / 31;
        n += snprintf(seq + n, sizeof(seq) - (size_t)n, ";38;2;%d;%d;%d", r, g, bl);
    }

    if ((bg & 0xFF00U) == 0x0100U) {
        int idx = bg & 0xFFU;
        if (idx < 8) n += snprintf(seq + n, sizeof(seq) - (size_t)n, ";%d", 40 + idx);
        else if (idx < 16) n += snprintf(seq + n, sizeof(seq) - (size_t)n, ";%d", 100 + idx - 8);
        else n += snprintf(seq + n, sizeof(seq) - (size_t)n, ";48;5;%d", idx);
    } else if (bg & 0x8000U) {
        int r = ((bg >> 10) & 0x1F) * 255 / 31;
        int g = ((bg >> 5) & 0x1F) * 255 / 31;
        int bl = (bg & 0x1F) * 255 / 31;
        n += snprintf(seq + n, sizeof(seq) - (size_t)n, ";48;2;%d;%d;%d", r, g, bl);
    }

    seq[n++] = 'm';
    sb_append(b, seq, (size_t)n);
}

static int create_anon_buffer_fd(const char *data, size_t len)
{
    int fd = -1;
#ifdef MFD_CLOEXEC
    fd = memfd_create("cz-ov-buf", MFD_CLOEXEC);
#endif
    if (fd < 0) {
        const char *rt = getenv("XDG_RUNTIME_DIR");
        if (rt && *rt) {
            char tmpl[320];
            snprintf(tmpl, sizeof(tmpl), "%s/cz-ov-XXXXXX", rt);
            fd = mkstemp(tmpl);
            if (fd >= 0) {
                (void)unlink(tmpl);
                int fl = fcntl(fd, F_GETFD, 0);
                if (fl >= 0) (void)fcntl(fd, F_SETFD, fl | FD_CLOEXEC);
            }
        }
    }
    if (fd < 0) return -1;
    size_t off = 0;
    while (off < len) {
        ssize_t wr = write(fd, data + off, len - off);
        if (wr <= 0) {
            if (errno == EINTR) continue;
            close(fd);
            return -1;
        }
        off += (size_t)wr;
    }
    (void)lseek(fd, 0, SEEK_SET);
    return fd;
}

static int export_vrows_to_fd(const struct term_state *t, int v_start, int v_end, char *caption_out, size_t cap_sz)
{
    int total = term_total_vrows(t);
    if (v_start < 0) v_start = 0;
    if (v_end >= total) v_end = total - 1;
    if (v_start > v_end) return -1;

    /* Trim trailing completely blank live rows */
    while (v_end > v_start) {
        int rcols = 0;
        uint8_t wr = 0;
        const struct cell *rc = term_get_vrow(t, v_end, &wr, NULL, NULL, &rcols);
        if (rc && (wr || row_trimmed_len(rc, rcols) > 0)) break;
        v_end--;
    }

    struct str_buf out = { NULL, 0, 0 };
    struct cell lbuf[MAX_COLS * 16];
    int v = v_start;
    int line_count = 0;

    while (v <= v_end) {
        int llen = 0;
        int next_v = build_logical_line(t, v, lbuf, (int)(sizeof(lbuf) / sizeof(lbuf[0])), &llen, NULL, NULL);
        if (next_v <= v) next_v = v + 1;
        v = next_v;

        uint16_t cur_fg = CSPEC_DEF_FG, cur_bg = CSPEC_DEF_BG;
        uint8_t cur_attr = 0;
        for (int c = 0; c < llen; c++) {
            const struct cell *cl = &lbuf[c];
            if (cl->fg_spec != cur_fg || cl->bg_spec != cur_bg || cl->attr != cur_attr) {
                cur_fg = cl->fg_spec;
                cur_bg = cl->bg_spec;
                cur_attr = cl->attr;
                sb_append_sgr(&out, cur_fg, cur_bg, cur_attr);
            }
            uint32_t cp = cl->ch ? cl->ch : ' ';
            sb_append_utf8(&out, cp);
        }
        if (cur_fg != CSPEC_DEF_FG || cur_bg != CSPEC_DEF_BG || cur_attr != 0)
            sb_append(&out, "\x1b[0m", 4);
        sb_append(&out, "\n", 1);
        line_count++;
    }

    if (out.len == 0)
        sb_append(&out, "(empty command output)\n", 23);
    if (caption_out && cap_sz > 0 && !caption_out[0])
        snprintf(caption_out, cap_sz, "[Scrollback %dL]", line_count);

    int fd = create_anon_buffer_fd(out.data, out.len);
    free(out.data);
    return fd;
}

static int export_cmd_or_all_to_fd(const struct term_state *t, const struct deck_state *d,
                                   int export_all, char *caption_out, size_t cap_sz)
{
    if (caption_out && cap_sz > 0) caption_out[0] = '\0';
    int total = term_total_vrows(t);
    if (export_all)
        return export_vrows_to_fd(t, 0, total - 1, caption_out, cap_sz);

    const struct cmd_block *blk = (d->mode == UI_DECK) ? deck_focused_cmd(t, d) : cmd_latest_finished(t);
    if (!blk && t->cmd_count > 0) {
        /* Fall back to most recent command with output (even if still running) */
        for (int i = t->cmd_count - 1; i >= 0; i--) {
            const struct cmd_block *b = &t->cmds[(t->cmd_head + i) % CMD_CAP];
            if (b->has_output) { blk = b; break; }
        }
    }

    if (blk && blk->has_output) {
        uint64_t a0 = (blk->output_abs > t->sb_base_abs) ? blk->output_abs : t->sb_base_abs;
        uint64_t a1 = (blk->state == CMD_STATE_DONE) ? blk->end_abs : (t->sb_base_abs + (uint64_t)total - 1);
        if (a1 < a0) a1 = a0;
        int v0 = (int)(a0 - t->sb_base_abs);
        int v1 = (int)(a1 - t->sb_base_abs);
        if (caption_out && cap_sz > 0) {
            if (blk->state == CMD_STATE_DONE)
                snprintf(caption_out, cap_sz, "[#%d exit:%d] %s",
                         blk->id, blk->exit_code, blk->preview[0] ? blk->preview : "cmd");
            else
                snprintf(caption_out, cap_sz, "[#%d live] %s",
                         blk->id, blk->preview[0] ? blk->preview : "cmd");
        }
        return export_vrows_to_fd(t, v0, v1, caption_out, cap_sz);
    }

    return export_vrows_to_fd(t, 0, total - 1, caption_out, cap_sz);
}

static pid_t spawn_ov_overlay(int buf_fd, const char *caption, const struct term_prefs *prefs,
                              struct term_state *ov_ts, int *ov_master_out)
{
    const char *env_ov = getenv("CZ_OV_BIN");
    const char *ov_prog = (env_ov && *env_ov) ? env_ov : "/usr/bin/cz-ov";
    int use_wrapper = (strstr(ov_prog, "cz-ov") != NULL) && (access(ov_prog, X_OK) == 0);
    if (!use_wrapper && (!env_ov || !*env_ov || access(ov_prog, X_OK) != 0)) {
        ov_prog = "/usr/bin/ov";
        if (access(ov_prog, X_OK) != 0)
            ov_prog = "/usr/bin/less";
    }

    struct view_geom fg = calc_geom(prefs->font, 0, 0);
    term_init(ov_ts, fg.cols, fg.rows);

    struct winsize ws = {
        .ws_row = (unsigned short)fg.rows,
        .ws_col = (unsigned short)fg.cols,
        .ws_xpixel = LCD_W,
        .ws_ypixel = LCD_H,
    };

    int mfd = -1;
    pid_t pid = forkpty(&mfd, NULL, NULL, &ws);
    if (pid < 0) {
        close(buf_fd);
        return -1;
    }
    if (pid == 0) {
        char cols_s[16], rows_s[16];
        snprintf(cols_s, sizeof(cols_s), "%d", fg.cols);
        snprintf(rows_s, sizeof(rows_s), "%d", fg.rows);
        setenv("TERM", "xterm-256color", 1);
        setenv("COLORTERM", "truecolor", 1);
        setenv("COLUMNS", cols_s, 1);
        setenv("LINES", rows_s, 1);
        unsetenv("LD_PRELOAD");

        if (dup2(buf_fd, STDIN_FILENO) < 0) _exit(127);
        if (buf_fd > 2) close(buf_fd);

        if (use_wrapper) {
            const char *mode_flag = "--cli";
            if (prefs->ov_mode == OV_PRESET_TABLE) mode_flag = "--table";
            else if (prefs->ov_mode == OV_PRESET_RAW) mode_flag = "--raw";
            execl(ov_prog, "cz-ov", "--no-quit", mode_flag,
                  "--caption", (caption && *caption) ? caption : "[cz-term]", (char *)NULL);
        } else if (strstr(ov_prog, "/ov") != NULL) {
            execl(ov_prog, "ov", "--quit-if-one-screen=false",
                  "--caption", (caption && *caption) ? caption : "[cz-term]", (char *)NULL);
        } else {
            execl(ov_prog, "less", "-R", (char *)NULL);
        }
        _exit(127);
    }

    close(buf_fd);
    int fl = fcntl(mfd, F_GETFL, 0);
    if (fl >= 0) (void)fcntl(mfd, F_SETFL, fl | O_NONBLOCK);
    *ov_master_out = mfd;
    return pid;
}

/* Scrollback & OSC 133 Command Jump Helpers */
static void deck_clamp_scroll(const struct term_state *t, const struct term_prefs *prefs, struct deck_state *d)
{
    struct view_geom g = calc_geom(prefs->font, 1, 1);
    int max_off = term_total_vrows(t) - g.rows;
    if (max_off < 0) max_off = 0;
    if (d->scroll_off < 0) d->scroll_off = 0;
    if (d->scroll_off > max_off) d->scroll_off = max_off;
    if (d->pan_x < 0) d->pan_x = 0;
    if (d->pan_x > MAX_COLS * 15) d->pan_x = MAX_COLS * 15;
}

static void deck_scroll_to_cmd(const struct term_state *t, const struct term_prefs *prefs,
                               struct deck_state *d, int cmd_idx)
{
    if (cmd_idx < 0 || cmd_idx >= t->cmd_count) return;
    const struct cmd_block *b = &t->cmds[(t->cmd_head + cmd_idx) % CMD_CAP];
    struct view_geom g = calc_geom(prefs->font, 1, 1);
    int total = term_total_vrows(t);
    uint64_t target_abs = b->prompt_abs;
    if (target_abs < t->sb_base_abs) target_abs = t->sb_base_abs;
    int target_v = (int)(target_abs - t->sb_base_abs);
    d->scroll_off = total - g.rows - target_v;
    d->focused_cmd_idx = cmd_idx;
    deck_clamp_scroll(t, prefs, d);
}

static void deck_jump_cmd(const struct term_state *t, const struct term_prefs *prefs,
                          struct deck_state *d, int dir)
{
    struct view_geom g = calc_geom(prefs->font, 1, 1);
    if (t->cmd_count <= 0) {
        d->scroll_off += (dir < 0) ? (g.rows / 2 + 1) : -(g.rows / 2 + 1);
        deck_clamp_scroll(t, prefs, d);
        return;
    }

    int cur = d->focused_cmd_idx;
    if (cur < 0 || cur >= t->cmd_count) {
        /* Locate command nearest current top of viewport */
        int total = term_total_vrows(t);
        int top_v = total - g.rows - d->scroll_off;
        if (top_v < 0) top_v = 0;
        uint64_t top_abs = t->sb_base_abs + (uint64_t)top_v;
        cur = t->cmd_count;
        for (int i = t->cmd_count - 1; i >= 0; i--) {
            const struct cmd_block *b = &t->cmds[(t->cmd_head + i) % CMD_CAP];
            if (b->prompt_abs <= top_abs) { cur = i; break; }
        }
    }

    int idx = cur + dir;
    while (idx >= 0 && idx < t->cmd_count) {
        const struct cmd_block *b = &t->cmds[(t->cmd_head + idx) % CMD_CAP];
        if (b->has_output || idx == 0) {
            deck_scroll_to_cmd(t, prefs, d, idx);
            return;
        }
        idx += dir;
    }

    if (dir > 0) {
        d->focused_cmd_idx = -1;
        d->scroll_off = 0;
    } else if (t->cmd_count > 0) {
        deck_scroll_to_cmd(t, prefs, d, 0);
    }
}

struct cz_fb {
    int fd;
    struct fb_fix_screeninfo fix;
    struct fb_var_screeninfo var;
    uint8_t *map;
    size_t map_len;
};

static int cz_fb_open(struct cz_fb *fb)
{
    memset(fb, 0, sizeof(*fb));
    fb->fd = -1;
    const char *devs[] = { getenv("LV_LINUX_FBDEV_DEVICE"), "/dev/fb_lcd", "/dev/fb0", "/dev/fb1", NULL };
    for (int i = 0; i < 4; i++) {
        if (!devs[i] || !*devs[i]) continue;
        int fd = open(devs[i], O_RDWR | O_CLOEXEC);
        if (fd < 0) continue;
        if (ioctl(fd, FBIOGET_FSCREENINFO, &fb->fix) == 0 &&
            ioctl(fd, FBIOGET_VSCREENINFO, &fb->var) == 0 &&
            fb->fix.smem_len > 0) {
            void *m = mmap(NULL, fb->fix.smem_len, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
            if (m != MAP_FAILED) {
                (void)flock(fd, LOCK_SH);
                fb->fd = fd;
                fb->map = (uint8_t *)m;
                fb->map_len = fb->fix.smem_len;
                return 0;
            }
        }
        close(fd);
    }
    return -1;
}

static void cz_fb_blit(struct cz_fb *fb)
{
    if (!fb || fb->fd < 0 || !fb->map) return;
    int bpp = (int)(fb->var.bits_per_pixel / 8);
    int cw = ((int)fb->var.xres < LCD_W) ? (int)fb->var.xres : LCD_W;
    int ch = ((int)fb->var.yres < LCD_H) ? (int)fb->var.yres : LCD_H;
    for (int y = 0; y < ch; y++) {
        uint8_t *dst = fb->map + (size_t)(y + (int)fb->var.yoffset) * fb->fix.line_length
                               + (size_t)fb->var.xoffset * (size_t)bpp;
        const uint16_t *src = &g_buf[y * LCD_W];
        if (bpp == 2) {
            memcpy(dst, src, (size_t)cw * 2);
        } else {
            uint32_t *d32 = (uint32_t *)dst;
            for (int x = 0; x < cw; x++) {
                uint16_t p = src[x];
                uint32_t r = ((p >> 11) & 0x1F) * 255 / 31;
                uint32_t g = ((p >> 5) & 0x3F) * 255 / 63;
                uint32_t b = (p & 0x1F) * 255 / 31;
                d32[x] = (0xFFU << 24) | (r << 16) | (g << 8) | b;
            }
        }
    }
}

static void cz_fb_close(struct cz_fb *fb)
{
    if (!fb) return;
    if (fb->map && fb->map != MAP_FAILED) munmap(fb->map, fb->map_len);
    if (fb->fd >= 0) close(fb->fd);
    fb->fd = -1;
    fb->map = NULL;
}

static int dump_ppm(const char *path)
{
    FILE *fp = fopen(path, "wb");
    if (!fp) return -1;
    fprintf(fp, "P6\n%d %d\n255\n", LCD_W, LCD_H);
    for (int i = 0; i < LCD_W * LCD_H; i++) {
        uint16_t p = g_buf[i];
        uint8_t rgb[3] = {
            (uint8_t)(((p >> 11) & 0x1F) * 255 / 31),
            (uint8_t)(((p >> 5) & 0x3F) * 255 / 63),
            (uint8_t)((p & 0x1F) * 255 / 31),
        };
        fwrite(rgb, 1, 3, fp);
    }
    fclose(fp);
    return 0;
}

static int inputs_open(int *fds, int max_fds)
{
    dev_t seen[CZ_MAX_INPUT_FDS];
    int n = 0;
    struct stat st;
    int pfd = open("/dev/input/by-path/platform-3f804000.i2c-event", O_RDONLY | O_NONBLOCK | O_CLOEXEC);
    if (pfd >= 0) {
        if (fstat(pfd, &st) == 0 && n < max_fds) { seen[n] = st.st_rdev; fds[n++] = pfd; }
        else close(pfd);
    }
    DIR *d = opendir("/dev/input");
    if (d) {
        struct dirent *de;
        while (n < max_fds && (de = readdir(d))) {
            if (strncmp(de->d_name, "event", 5) != 0) continue;
            char p[128];
            snprintf(p, sizeof(p), "/dev/input/%.64s", de->d_name);
            int fd = open(p, O_RDONLY | O_NONBLOCK | O_CLOEXEC);
            if (fd < 0) continue;
            if (fstat(fd, &st) != 0) { close(fd); continue; }
            int dup = 0;
            for (int i = 0; i < n; i++) if (seen[i] == st.st_rdev) { dup = 1; break; }
            unsigned long evbit = 0;
            if (!dup && ioctl(fd, EVIOCGBIT(0, sizeof(evbit)), &evbit) >= 0 && (evbit & (1UL << EV_KEY))) {
                seen[n] = st.st_rdev;
                fds[n++] = fd;
            } else {
                close(fd);
            }
        }
        closedir(d);
    }
    return n;
}

static int test_evdev_bit(const unsigned long *bits, unsigned int bit)
{
    unsigned int bpl = (unsigned int)(sizeof(unsigned long) * 8);
    return (int)((bits[bit / bpl] >> (bit % bpl)) & 1UL);
}

static void inputs_sync_modifiers(const int *fds, int n, int *shift_out, int *ctrl_out, int *alt_out)
{
    int sh = 0, ct = 0, al = 0;
    for (int i = 0; i < n; i++) {
        unsigned long kbits[(KEY_MAX + 1) / (sizeof(unsigned long) * 8) + 1];
        memset(kbits, 0, sizeof(kbits));
        if (fds[i] >= 0 && ioctl(fds[i], EVIOCGKEY(sizeof(kbits)), kbits) >= 0) {
            if (test_evdev_bit(kbits, KEY_LEFTSHIFT) || test_evdev_bit(kbits, KEY_RIGHTSHIFT)) sh = 1;
            if (test_evdev_bit(kbits, KEY_LEFTCTRL) || test_evdev_bit(kbits, KEY_RIGHTCTRL))   ct = 1;
            if (test_evdev_bit(kbits, KEY_LEFTALT) || test_evdev_bit(kbits, KEY_RIGHTALT))     al = 1;
        }
    }
    if (shift_out) *shift_out = sh;
    if (ctrl_out)  *ctrl_out  = ct;
    if (alt_out)   *alt_out   = al;
}

static void tca8418_sym_defaults(char sym_map[CZ_TCA8418_SYM_MAX])
{
    memset(sym_map, 0, CZ_TCA8418_SYM_MAX);
    sym_map[26] = '!'; sym_map[27] = '@'; sym_map[39] = '#'; sym_map[40] = '$'; sym_map[41] = '%';
    sym_map[43] = '^'; sym_map[51] = '&'; sym_map[52] = '*'; sym_map[53] = '('; sym_map[94] = ')';
    sym_map[55] = '~'; sym_map[69] = '`'; sym_map[70] = '_'; sym_map[71] = '-'; sym_map[72] = '+';
    sym_map[73] = '='; sym_map[74] = '['; sym_map[75] = ']'; sym_map[76] = '{'; sym_map[77] = '}';
    sym_map[79] = ';'; sym_map[80] = ':'; sym_map[81] = '\''; sym_map[82] = '"'; sym_map[83] = '<';
    sym_map[85] = '>'; sym_map[86] = '\\'; sym_map[89] = '|';
    sym_map[90] = ','; sym_map[91] = '.'; sym_map[92] = '/'; sym_map[93] = '?';
}

static char keysym_to_ascii(const char *name)
{
    static const struct { const char *name; char ch; } tbl[] = {
        {"space",' '},{"exclam",'!'},{"quotedbl",'"'},{"numbersign",'#'},{"dollar",'$'},
        {"percent",'%'},{"ampersand",'&'},{"apostrophe",'\''},{"quoteright",'\''},{"parenleft",'('},
        {"parenright",')'},{"asterisk",'*'},{"plus",'+'},{"comma",','},{"minus",'-'},
        {"period",'.'},{"slash",'/'},{"colon",':'},{"semicolon",';'},{"less",'<'},
        {"equal",'='},{"greater",'>'},{"question",'?'},{"at",'@'},{"bracketleft",'['},
        {"backslash",'\\'},{"bracketright",']'},{"asciicircum",'^'},{"underscore",'_'},{"grave",'`'},
        {"quoteleft",'`'},{"braceleft",'{'},{"bar",'|'},{"braceright",'}'},{"asciitilde",'~'},
    };
    if (!name || !*name) return 0;
    if (name[1] == '\0' && (unsigned char)name[0] >= 0x20 && (unsigned char)name[0] <= 0x7E)
        return name[0];
    for (size_t i = 0; i < sizeof(tbl) / sizeof(tbl[0]); i++)
        if (strcmp(name, tbl[i].name) == 0) return tbl[i].ch;
    return 0;
}

static void tca8418_keymap_load(const char *path, char sym_map[CZ_TCA8418_SYM_MAX])
{
    tca8418_sym_defaults(sym_map);
    FILE *fp = path ? fopen(path, "r") : NULL;
    if (!fp) return;
    char line[256];
    while (fgets(line, sizeof(line), fp)) {
        char *hash = strchr(line, '#');
        if (hash) *hash = '\0';
        char *p = line;
        while (*p && isspace((unsigned char)*p)) p++;
        unsigned int kc = 0;
        char sym[64] = "";
        if (*p && sscanf(p, "keycode %u = %63s", &kc, sym) == 2 && kc < CZ_TCA8418_SYM_MAX) {
            char ch = keysym_to_ascii(sym);
            if (ch != 0) sym_map[kc] = ch;
        }
    }
    fclose(fp);
}

static int is_tca8418_fd(int fd)
{
    struct stat st, ref;
    if (fstat(fd, &st) == 0) {
        if (stat("/dev/input/by-path/platform-3f804000.i2c-event", &ref) == 0 && st.st_rdev == ref.st_rdev) return 1;
        if (stat("/dev/input/cardputer-zero-internal", &ref) == 0 && st.st_rdev == ref.st_rdev) return 1;
    }
    char name[64] = "";
    if (ioctl(fd, EVIOCGNAME(sizeof(name)), name) >= 0) {
        for (const char *p = name; *p; p++)
            if (tolower((unsigned char)p[0]) == 't' && tolower((unsigned char)p[1]) == 'c' &&
                tolower((unsigned char)p[2]) == 'a' && p[3] == '8' && p[4] == '4') return 1;
    }
    return 0;
}

/*
 * External keyboards type in the system layout (/etc/default/keyboard), compiled
 * by libxkbcommon. The library is loaded at runtime, so without it they type US
 * QWERTY as before. The keypad keeps its own US + Sym tables: they match its legends.
 */
struct xkb_rule_names_c {
    const char *rules, *model, *layout, *variant, *options;
};

static struct {
    void *state;
    int (*update_key)(void *, uint32_t, int);
    int (*get_utf8)(void *, uint32_t, char *, size_t);
} ext_xkb;

static void ext_xkb_load(void)
{
    char model[64] = "pc105", layout[64] = "us", variant[64] = "", options[128] = "";
    FILE *fp = fopen("/etc/default/keyboard", "r");
    if (fp) {
        char line[256];
        while (fgets(line, sizeof(line), fp)) {
            char *eq = strchr(line, '=');
            if (!eq) continue;
            *eq = 0;
            char *v = eq + 1;
            v[strcspn(v, "\r\n")] = 0;
            size_t vl = strlen(v);
            if (vl >= 2 && (v[0] == '"' || v[0] == '\'') && v[vl - 1] == v[0]) {
                v[vl - 1] = 0;
                v++;
            }
            char *k = line;
            while (*k == ' ' || *k == '\t') k++;
            if (!strcmp(k, "XKBMODEL") && *v) snprintf(model, sizeof(model), "%s", v);
            else if (!strcmp(k, "XKBLAYOUT") && *v) snprintf(layout, sizeof(layout), "%s", v);
            else if (!strcmp(k, "XKBVARIANT")) snprintf(variant, sizeof(variant), "%s", v);
            else if (!strcmp(k, "XKBOPTIONS")) snprintf(options, sizeof(options), "%s", v);
        }
        fclose(fp);
    }

    void *lib = dlopen("libxkbcommon.so.0", RTLD_NOW | RTLD_LOCAL);
    if (!lib) return;
    void *(*context_new)(int) = (void *(*)(int))dlsym(lib, "xkb_context_new");
    void *(*keymap_new)(void *, const struct xkb_rule_names_c *, int) =
        (void *(*)(void *, const struct xkb_rule_names_c *, int))dlsym(lib, "xkb_keymap_new_from_names");
    void *(*state_new)(void *) = (void *(*)(void *))dlsym(lib, "xkb_state_new");
    ext_xkb.update_key = (int (*)(void *, uint32_t, int))dlsym(lib, "xkb_state_update_key");
    ext_xkb.get_utf8 = (int (*)(void *, uint32_t, char *, size_t))dlsym(lib, "xkb_state_key_get_utf8");
    if (!context_new || !keymap_new || !state_new || !ext_xkb.update_key || !ext_xkb.get_utf8) return;

    /* XKB_CONTEXT_NO_ENVIRONMENT_NAMES: the file is the setting. */
    void *ctx = context_new(1 << 1);
    if (!ctx) return;
    struct xkb_rule_names_c names = { "evdev", model, layout, variant, options };
    void *keymap = keymap_new(ctx, &names, 0);
    if (!keymap) return;
    ext_xkb.state = state_new(keymap);
}

/* Feed a press (1) or release (0) of an external keyboard's key. */
static void ext_xkb_update(int code, int down)
{
    if (ext_xkb.state) ext_xkb.update_key(ext_xkb.state, (uint32_t)code + 8, down ? 1 : 0);
}

/* UTF-8 an external key types now, Ctrl applied; 0 bytes if none or no layout. */
static int ext_xkb_utf8(int code, char *buf, size_t len)
{
    if (!ext_xkb.state) return 0;
    int n = ext_xkb.get_utf8(ext_xkb.state, (uint32_t)code + 8, buf, len);
    return (n > 0 && (size_t)n < len) ? n : 0;
}

/* While the HDMI desktop has external keyboards, czctl leaves this flag. */
static int ext_keyboards_on_desktop(void)
{
    char p[256];
    const char *rt = getenv("XDG_RUNTIME_DIR");
    if (rt && *rt) snprintf(p, sizeof(p), "%s/czctl/external-keyboard-on-desktop", rt);
    else snprintf(p, sizeof(p), "/run/user/%u/czctl/external-keyboard-on-desktop", (unsigned)getuid());
    return access(p, F_OK) == 0;
}

/* Map physical keys 4..8 to softkey slot 0..4 (for DECK / ?HLP & Ctrl+Alt+4..8) */
static int softkey_slot(int code, int is_tca8418)
{
    /* An external keyboard has no softkeys: its 4..8 and F4..F8 are keys. */
    if (!is_tca8418) return -1;
    switch (code) {
        case KEY_4: case KEY_F4: return 0;
        case KEY_5: case KEY_F5: return 1;
        case KEY_6: case KEY_F6: return 2;
        case KEY_7: case KEY_F7: return 3;
        case KEY_8: case KEY_F8: return 4;
        default:
            if (is_tca8418) {
                if (code == 40) return 0;
                if (code == 41) return 1;
                if (code == 43) return 2;
                if (code == 51) return 3;
                if (code == 52) return 4;
            }
            return -1;
    }
}

static int us_qwerty_to_ascii(int code, int shift)
{
    switch (code) {
        case KEY_A: return shift ? 'A' : 'a'; case KEY_B: return shift ? 'B' : 'b';
        case KEY_C: return shift ? 'C' : 'c'; case KEY_D: return shift ? 'D' : 'd';
        case KEY_E: return shift ? 'E' : 'e'; case KEY_F: return shift ? 'F' : 'f';
        case KEY_G: return shift ? 'G' : 'g'; case KEY_H: return shift ? 'H' : 'h';
        case KEY_I: return shift ? 'I' : 'i'; case KEY_J: return shift ? 'J' : 'j';
        case KEY_K: return shift ? 'K' : 'k'; case KEY_L: return shift ? 'L' : 'l';
        case KEY_M: return shift ? 'M' : 'm'; case KEY_N: return shift ? 'N' : 'n';
        case KEY_O: return shift ? 'O' : 'o'; case KEY_P: return shift ? 'P' : 'p';
        case KEY_Q: return shift ? 'Q' : 'q'; case KEY_R: return shift ? 'R' : 'r';
        case KEY_S: return shift ? 'S' : 's'; case KEY_T: return shift ? 'T' : 't';
        case KEY_U: return shift ? 'U' : 'u'; case KEY_V: return shift ? 'V' : 'v';
        case KEY_W: return shift ? 'W' : 'w'; case KEY_X: return shift ? 'X' : 'x';
        case KEY_Y: return shift ? 'Y' : 'y'; case KEY_Z: return shift ? 'Z' : 'z';
        case KEY_1: return shift ? '!' : '1'; case KEY_2: return shift ? '@' : '2';
        case KEY_3: return shift ? '#' : '3'; case KEY_4: return shift ? '$' : '4';
        case KEY_5: return shift ? '%' : '5'; case KEY_6: return shift ? '^' : '6';
        case KEY_7: return shift ? '&' : '7'; case KEY_8: return shift ? '*' : '8';
        case KEY_9: return shift ? '(' : '9'; case KEY_0: return shift ? ')' : '0';
        case KEY_MINUS: return shift ? '_' : '-'; case KEY_EQUAL: return shift ? '+' : '=';
        case KEY_LEFTBRACE: return shift ? '{' : '['; case KEY_RIGHTBRACE: return shift ? '}' : ']';
        case KEY_BACKSLASH: return shift ? '|' : '\\'; case KEY_SEMICOLON: return shift ? ':' : ';';
        case KEY_APOSTROPHE: return shift ? '"' : '\''; case KEY_GRAVE: return shift ? '~' : '`';
        case KEY_COMMA: return shift ? '<' : ','; case KEY_DOT: return shift ? '>' : '.';
        case KEY_SLASH: return shift ? '?' : '/'; case KEY_SPACE: return ' ';
        default: return 0;
    }
}

static void send_key_to_pty(int pty_fd, const struct term_state *t,
                            const char sym_map[CZ_TCA8418_SYM_MAX], int is_tca8418,
                            int code, int shift, int ctrl, int alt)
{
    char seq[16];
    int slen = 0;
    char pfx = t->app_cursor ? 'O' : '[';
    int xmod = 1 + (shift ? 1 : 0) + (alt ? 2 : 0) + (ctrl ? 4 : 0);

    switch (code) {
        case KEY_ENTER:
        case KEY_KPENTER:
            if (alt) { seq[0] = 0x1B; seq[1] = '\r'; slen = 2; }
            else { seq[0] = '\r'; slen = 1; }
            break;
        case KEY_BACKSPACE:
            if (alt) { seq[0] = 0x1B; seq[1] = 0x7F; slen = 2; }
            else { seq[0] = ctrl ? 0x08 : 0x7F; slen = 1; }
            break;
        case KEY_TAB:
            if (shift) { memcpy(seq, "\x1b[Z", 3); slen = 3; }
            else { seq[0] = '\t'; slen = 1; }
            break;
        case KEY_ESC: seq[0] = 0x1B; slen = 1; break;
        case KEY_UP:
            slen = (xmod > 1) ? snprintf(seq, sizeof(seq), "\x1b[1;%dA", xmod)
                              : snprintf(seq, sizeof(seq), "\x1b%cA", pfx);
            break;
        case KEY_DOWN:
            slen = (xmod > 1) ? snprintf(seq, sizeof(seq), "\x1b[1;%dB", xmod)
                              : snprintf(seq, sizeof(seq), "\x1b%cB", pfx);
            break;
        case KEY_RIGHT:
            slen = (xmod > 1) ? snprintf(seq, sizeof(seq), "\x1b[1;%dC", xmod)
                              : snprintf(seq, sizeof(seq), "\x1b%cC", pfx);
            break;
        case KEY_LEFT:
            slen = (xmod > 1) ? snprintf(seq, sizeof(seq), "\x1b[1;%dD", xmod)
                              : snprintf(seq, sizeof(seq), "\x1b%cD", pfx);
            break;
        case KEY_HOME:
            slen = (xmod > 1) ? snprintf(seq, sizeof(seq), "\x1b[1;%dH", xmod)
                              : (memcpy(seq, "\x1b[H", 3), 3);
            break;
        case KEY_END:
            slen = (xmod > 1) ? snprintf(seq, sizeof(seq), "\x1b[1;%dF", xmod)
                              : (memcpy(seq, "\x1b[F", 3), 3);
            break;
        case KEY_INSERT:
            slen = (xmod > 1) ? snprintf(seq, sizeof(seq), "\x1b[2;%d~", xmod)
                              : (memcpy(seq, "\x1b[2~", 4), 4);
            break;
        case KEY_DELETE:
            slen = (xmod > 1) ? snprintf(seq, sizeof(seq), "\x1b[3;%d~", xmod)
                              : (memcpy(seq, "\x1b[3~", 4), 4);
            break;
        case KEY_PAGEUP:
            slen = (xmod > 1) ? snprintf(seq, sizeof(seq), "\x1b[5;%d~", xmod)
                              : (memcpy(seq, "\x1b[5~", 4), 4);
            break;
        case KEY_PAGEDOWN:
            slen = (xmod > 1) ? snprintf(seq, sizeof(seq), "\x1b[6;%d~", xmod)
                              : (memcpy(seq, "\x1b[6~", 4), 4);
            break;
        case KEY_F1:
            slen = (xmod > 1) ? snprintf(seq, sizeof(seq), "\x1b[1;%dP", xmod)
                              : (memcpy(seq, "\x1bOP", 3), 3);
            break;
        case KEY_F2:
            slen = (xmod > 1) ? snprintf(seq, sizeof(seq), "\x1b[1;%dQ", xmod)
                              : (memcpy(seq, "\x1bOQ", 3), 3);
            break;
        case KEY_F3:
            slen = (xmod > 1) ? snprintf(seq, sizeof(seq), "\x1b[1;%dR", xmod)
                              : (memcpy(seq, "\x1bOR", 3), 3);
            break;
        case KEY_F4:
            slen = (xmod > 1) ? snprintf(seq, sizeof(seq), "\x1b[1;%dS", xmod)
                              : (memcpy(seq, "\x1bOS", 3), 3);
            break;
        case KEY_F5:
            slen = (xmod > 1) ? snprintf(seq, sizeof(seq), "\x1b[15;%d~", xmod)
                              : (memcpy(seq, "\x1b[15~", 5), 5);
            break;
        case KEY_F6:
            slen = (xmod > 1) ? snprintf(seq, sizeof(seq), "\x1b[17;%d~", xmod)
                              : (memcpy(seq, "\x1b[17~", 5), 5);
            break;
        case KEY_F7:
            slen = (xmod > 1) ? snprintf(seq, sizeof(seq), "\x1b[18;%d~", xmod)
                              : (memcpy(seq, "\x1b[18~", 5), 5);
            break;
        case KEY_F8:
            slen = (xmod > 1) ? snprintf(seq, sizeof(seq), "\x1b[19;%d~", xmod)
                              : (memcpy(seq, "\x1b[19~", 5), 5);
            break;
        case KEY_F9:
            slen = (xmod > 1) ? snprintf(seq, sizeof(seq), "\x1b[20;%d~", xmod)
                              : (memcpy(seq, "\x1b[20~", 5), 5);
            break;
        case KEY_F10:
            slen = (xmod > 1) ? snprintf(seq, sizeof(seq), "\x1b[21;%d~", xmod)
                              : (memcpy(seq, "\x1b[21~", 5), 5);
            break;
        case KEY_F11:
            slen = (xmod > 1) ? snprintf(seq, sizeof(seq), "\x1b[23;%d~", xmod)
                              : (memcpy(seq, "\x1b[23~", 5), 5);
            break;
        case KEY_F12:
            slen = (xmod > 1) ? snprintf(seq, sizeof(seq), "\x1b[24;%d~", xmod)
                              : (memcpy(seq, "\x1b[24~", 5), 5);
            break;
        default: {
            if (!is_tca8418) {
                char u[8];
                int n = ext_xkb_utf8(code, u, sizeof(u));
                if (n > 0) {
                    /* Ctrl is already applied; Alt is ESC first, as below. */
                    if (alt && n < (int)sizeof(seq) - 1) { seq[0] = 0x1B; memcpy(seq + 1, u, (size_t)n); slen = n + 1; }
                    else { memcpy(seq, u, (size_t)n); slen = n; }
                    break;
                }
                if (ext_xkb.state) break; /* a dead key, or one that types nothing */
            }
            int ch = (is_tca8418 && code >= 0 && code < CZ_TCA8418_SYM_MAX && sym_map[code] != 0)
                   ? (unsigned char)sym_map[code]
                   : us_qwerty_to_ascii(code, shift);
            if (ch > 0) {
                if (ctrl) {
                    if (ch >= 'a' && ch <= 'z') ch = ch - 'a' + 1;
                    else if (ch >= 'A' && ch <= 'Z') ch = ch - 'A' + 1;
                    else if (ch == ' ' || ch == '@') ch = 0;
                    else if (ch == '[') ch = 27;
                    else if (ch == '\\') ch = 28;
                    else if (ch == ']') ch = 29;
                    else if (ch == '^' || ch == '~') ch = 30;
                    else if (ch == '_' || ch == '/') ch = 31;
                    else if (ch == '?') ch = 127;
                }
                if (alt) { seq[0] = 0x1B; seq[1] = (char)ch; slen = 2; }
                else { seq[0] = (char)ch; slen = 1; }
            }
            break;
        }
    }
    if (slen > 0 && pty_fd >= 0) {
        ssize_t wr = write(pty_fd, seq, (size_t)slen);
        (void)wr;
    }
}

static void sync_live_pty_geom(struct term_state *ts, const struct term_prefs *prefs,
                               int master_fd, pid_t main_pid)
{
    struct view_geom g = effective_live_geom(ts, prefs);
    term_resize(ts, g.cols, g.rows, master_fd, main_pid);
}

static void toggle_help_setting(struct term_prefs *prefs, int sel, int dir,
                                struct term_state *ts, int master_fd, pid_t main_pid)
{
    int step = (dir < 0) ? -1 : 1;
    switch (sel) {
        case 0:
            prefs->chrome = (enum chrome_mode)((prefs->chrome + CHROME_COUNT + step) % CHROME_COUNT);
            sync_live_pty_geom(ts, prefs, master_fd, main_pid);
            break;
        case 1:
            prefs->auto_full_tui = !prefs->auto_full_tui;
            sync_live_pty_geom(ts, prefs, master_fd, main_pid);
            break;
        case 2:
            prefs->font = (enum font_mode)((prefs->font + FONT_MODE_COUNT + step) % FONT_MODE_COUNT);
            sync_live_pty_geom(ts, prefs, master_fd, main_pid);
            break;
        case 3:
            prefs->show_marks = !prefs->show_marks;
            break;
        case 4:
            prefs->ov_mode = (enum ov_preset)((prefs->ov_mode + OV_PRESET_COUNT + step) % OV_PRESET_COUNT);
            break;
        case 5:
            prefs->theme_pref = (enum theme_pref)((prefs->theme_pref + TPREF_COUNT + step) % TPREF_COUNT);
            break;
    }
    prefs_save(prefs);
}

int main(int argc, char **argv)
{
    signal(SIGINT, on_sigterm);
    signal(SIGTERM, on_sigterm);
    signal(SIGCHLD, on_sigchld);

    enum font_mode def_fm = FONT_PROFONT12;

    int font_overridden = 0;
    int chrome_overridden = -1;
    int keep_cwd = 0;
    int argi = 1;
    while (argi < argc && argv[argi][0] == '-') {
        if (strcmp(argv[argi], "--std") == 0)   { def_fm = FONT_PROFONT12; font_overridden = 1; argi++; }
        else if (strcmp(argv[argi], "--large") == 0) { def_fm = FONT_PROFONT15; font_overridden = 1; argi++; }
        else if (strcmp(argv[argi], "--11") == 0)    { def_fm = FONT_PROFONT11; font_overridden = 1; argi++; }
        else if (strcmp(argv[argi], "--80") == 0)    { def_fm = FONT_DENSE_4X7; font_overridden = 1; argi++; }
        else if (strcmp(argv[argi], "--hud") == 0)   { chrome_overridden = CHROME_HUD; argi++; }
        else if (strcmp(argv[argi], "--bars") == 0)  { chrome_overridden = CHROME_BARS; argi++; }
        else if (strcmp(argv[argi], "--full") == 0)  { chrome_overridden = CHROME_FULL; argi++; }
        else if (strcmp(argv[argi], "--keep-cwd") == 0) { keep_cwd = 1; argi++; }
        else if (strcmp(argv[argi], "-v") == 0 || strcmp(argv[argi], "--version") == 0) {
            puts("cz-term 2.0 (CardputerZero OSC 133 + DECK + ov)");
            return 0;
        } else if (strcmp(argv[argi], "-h") == 0 || strcmp(argv[argi], "--help") == 0) {
            puts("Usage: cz-term [--std|--large|--11|--80] [--hud|--bars|--full] [--keep-cwd] [-- CMD ARGS...]\n"
                 "CardputerZero shortcuts: Fn+H (?HLP), Ctrl/Opt+F4..F8 (<CMD/->OV/Font/DECK/?HLP), Ctrl/Opt+F2 (Bars), Ctrl/Opt+F10 or Hold ESC (Exit)");
            return 0;
        } else if (strcmp(argv[argi], "--") == 0) { argi++; break; }
        else break;
    }

    int explicit_cmd = (argi < argc);
    struct term_prefs prefs;
    prefs_load(&prefs, def_fm, explicit_cmd);
    if (font_overridden || def_fm == FONT_DENSE_4X7)
        prefs.font = def_fm;
    if (chrome_overridden >= 0)
        prefs.chrome = (enum chrome_mode)chrome_overridden;

    enum theme_id sys_th = detect_system_theme();
    enum theme_id th = active_theme(&prefs, sys_th);

    struct term_state *ts = calloc(1, sizeof(*ts));
    if (!ts) return 1;

    struct deck_state deck;
    memset(&deck, 0, sizeof(deck));
    deck.mode = UI_LIVE;
    deck.prev_mode = UI_LIVE;
    deck.focused_cmd_idx = -1;
    deck.cached_bat = read_battery_pct(&deck.cached_chg);
    deck.last_hw_poll = mono_sec();

    struct view_geom init_g = calc_geom(prefs.font,
                                        prefs.chrome == CHROME_BARS,
                                        prefs.chrome == CHROME_HUD || prefs.chrome == CHROME_BARS);
    term_init(ts, init_g.cols, init_g.rows);

    const char *dump_path = getenv("CZ_DUMP_PPM");
    if (dump_path) {
        const char *demo =
            "\x1b]133;A\x07\x1b[1;32mkali@cz\x1b[0m:\x1b[1;34m~\x1b[0m$ \x1b]133;B\x07ip -br -4 a\r\n"
            "\x1b]133;C\x07wlan0  UP  192.168.1.42/24\r\n"
            "usb0   UP  10.55.0.1/24  (OTG Net+HID)\r\n"
            "\x1b]133;D;0\x07"
            "\x1b]133;A\x07\x1b[1;32mkali@cz\x1b[0m:\x1b[1;34m~\x1b[0m$ \x1b]133;B\x07nmap -F 10.55.0.2\r\n"
            "\x1b]133;C\x07PORT   STATE SERVICE\r\n"
            "22/tcp open  ssh\r\n"
            "\x1b]133;D;0\x07"
            "\x1b]133;A\x07\x1b[1;32mkali@cz\x1b[0m:\x1b[1;34m~\x1b[0m$ \x1b]133;B\x07";
        term_feed(ts, (const uint8_t *)demo, strlen(demo), -1);
        const char *dmode = getenv("CZ_DUMP_MODE");
        if (dmode && strcmp(dmode, "deck") == 0) {
            deck.mode = UI_DECK;
            deck_jump_cmd(ts, &prefs, &deck, -1);
        } else if (dmode && strcmp(dmode, "help") == 0) {
            deck.mode = UI_HELP;
        } else if (dmode && strcmp(dmode, "help1") == 0) {
            deck.mode = UI_HELP;
            deck.help_tab = 1;
        } else if (dmode && strcmp(dmode, "help2") == 0) {
            deck.mode = UI_HELP;
            deck.help_tab = 2;
        }
        render_ui(ts, &prefs, &deck, th);
        int rc = dump_ppm(dump_path);
        free(ts);
        return rc == 0 ? 0 : 1;
    }

    struct winsize ws = {
        .ws_row = (unsigned short)init_g.rows,
        .ws_col = (unsigned short)init_g.cols,
        .ws_xpixel = LCD_W,
        .ws_ypixel = LCD_H,
    };

    int master_fd = -1;
    pid_t pid = forkpty(&master_fd, NULL, NULL, &ws);
    if (pid < 0) {
        free(ts);
        return 1;
    }
    if (pid == 0) {
        char cols_s[16], rows_s[16];
        snprintf(cols_s, sizeof(cols_s), "%d", init_g.cols);
        snprintf(rows_s, sizeof(rows_s), "%d", init_g.rows);
        setenv("TERM", "xterm-256color", 1);
        setenv("COLORTERM", "truecolor", 1);
        setenv("COLUMNS", cols_s, 1);
        setenv("LINES", rows_s, 1);
        unsetenv("LD_PRELOAD");
        if (!keep_cwd) {
            const char *home = resolve_user_home();
            if (!home) home = "/";
            if (chdir(home) == 0)
                setenv("PWD", home, 1);
        }
        if (argi < argc) {
            execvp(argv[argi], &argv[argi]);
        } else {
            const char *sh = getenv("SHELL");
            if (!sh || !*sh) sh = "/usr/bin/zsh";
            if (access(sh, X_OK) == 0)
                execl(sh, sh, "-l", (char *)NULL);
            execl("/bin/bash", "bash", "-l", (char *)NULL);
        }
        _exit(127);
    }

    int flags = fcntl(master_fd, F_GETFL, 0);
    if (flags >= 0) (void)fcntl(master_fd, F_SETFL, flags | O_NONBLOCK);

    int in_fds[CZ_MAX_INPUT_FDS];
    int in_tca8418[CZ_MAX_INPUT_FDS];
    int n_in = inputs_open(in_fds, CZ_MAX_INPUT_FDS);

    char tca_sym_map[CZ_TCA8418_SYM_MAX];
    tca8418_keymap_load(CZ_TCA8418_KEYMAP_PATH, tca_sym_map);
    for (int i = 0; i < n_in; i++) in_tca8418[i] = is_tca8418_fd(in_fds[i]);
    ext_xkb_load();

    int shift = 0, ctrl = 0, alt = 0;
    inputs_sync_modifiers(in_fds, n_in, &shift, &ctrl, &alt);

    struct term_state *ov_ts = calloc(1, sizeof(*ov_ts));
    if (!ov_ts) {
        kill(pid, SIGHUP);
        for (int i = 0; i < n_in; i++) if (in_fds[i] >= 0) close(in_fds[i]);
        close(master_fd);
        free(ts);
        return 1;
    }
    pid_t ov_pid = -1;
    int ov_master_fd = -1;

    double esc_down_at = 0.0;
    double last_theme_check = mono_sec();
    int main_dead = 0;
    int dirty = 1;

    /*
     * Pre-drain the shell's initial prompt burst (up to ~380ms) before our very
     * first `/dev/fb_lcd` blit so login shells (`zsh -l`, ~290ms on Cortex-A53)
     * transition directly from `czctl` into a populated terminal prompt without
     * flashing an empty dark grid first.
     */
    {
        double start_deadline = mono_sec() + 0.38;
        while (!g_sigchld && !term_has_visible_content(ts)) {
            double rem = start_deadline - mono_sec();
            if (rem <= 0.0)
                break;
            int wait_ms = (int)(rem * 1000.0);
            if (wait_ms < 1)
                wait_ms = 1;
            struct pollfd spfd = { .fd = master_fd, .events = POLLIN, .revents = 0 };
            int sprc = poll(&spfd, 1, wait_ms);
            if (sprc <= 0)
                break;
            if (spfd.revents & (POLLIN | POLLHUP | POLLERR)) {
                uint8_t rbuf[4096];
                ssize_t rd;
                int got = 0;
                while ((rd = read(master_fd, rbuf, sizeof(rbuf))) > 0) {
                    term_feed(ts, rbuf, (size_t)rd, master_fd);
                    got = 1;
                }
                if (ts->alt_changed) {
                    ts->alt_changed = 0;
                    sync_live_pty_geom(ts, &prefs, master_fd, pid);
                }
                if ((spfd.revents & (POLLHUP | POLLERR)) && !got)
                    break;
            }
        }
        /* Coalesce remainder of multi-line prompt burst (e.g. 2nd line of Kali prompt) */
        if (!g_sigchld && term_has_visible_content(ts)) {
            struct pollfd spfd = { .fd = master_fd, .events = POLLIN, .revents = 0 };
            if (poll(&spfd, 1, 16) > 0 && (spfd.revents & POLLIN)) {
                uint8_t rbuf[4096];
                ssize_t rd;
                while ((rd = read(master_fd, rbuf, sizeof(rbuf))) > 0)
                    term_feed(ts, rbuf, (size_t)rd, master_fd);
                if (ts->alt_changed) {
                    ts->alt_changed = 0;
                    sync_live_pty_geom(ts, &prefs, master_fd, pid);
                }
            }
        }
    }

    /*
     * Open `/dev/fb_lcd` (and take its shared `flock`) right when our first
     * populated prompt frame is ready to blit, allowing `czctl`'s native
     * `app_starting` wash + animated spinner to spin cleanly during shell init.
     */
    struct cz_fb fb;
    if (cz_fb_open(&fb) != 0) {
        fprintf(stderr, "cz-term: cannot open /dev/fb_lcd\n");
        kill(pid, SIGHUP);
        for (int i = 0; i < n_in; i++) if (in_fds[i] >= 0) close(in_fds[i]);
        close(master_fd);
        free(ov_ts);
        free(ts);
        return 1;
    }

    while (g_running && !main_dead) {
        if (g_sigchld) {
            g_sigchld = 0;
            int status = 0;
            pid_t reaped;
            while ((reaped = waitpid(-1, &status, WNOHANG)) > 0) {
                if (reaped == pid) {
                    main_dead = 1;
                } else if (reaped == ov_pid) {
                    ov_pid = -1;
                    if (ov_master_fd >= 0) { close(ov_master_fd); ov_master_fd = -1; }
                    inputs_sync_modifiers(in_fds, n_in, &shift, &ctrl, &alt);
                    dirty = 1;
                }
            }
            if (main_dead) break;
        }

        double now = mono_sec();
        if (now - last_theme_check >= 1.5) {
            last_theme_check = now;
            sys_th = detect_system_theme();
            enum theme_id next_th = active_theme(&prefs, sys_th);
            if (next_th != th) {
                th = next_th;
                dirty = 1;
            }
        }
        if (now - deck.last_hw_poll >= 10.0) {
            deck.last_hw_poll = now;
            int nchg = 0;
            int nbat = read_battery_pct(&nchg);
            if (nbat != deck.cached_bat || nchg != deck.cached_chg) {
                deck.cached_bat = nbat;
                deck.cached_chg = nchg;
                if (deck.mode == UI_DECK || prefs.chrome == CHROME_BARS)
                    dirty = 1;
            }
        }

        if (dirty) {
            th = active_theme(&prefs, sys_th);
            if (deck.mode == UI_HELP) {
                render_help_modal(&prefs, &deck, th);
            } else if (ov_pid > 0) {
                /* Render embedded `ov` overlay PTY fullscreen */
                fill_rect(0, 0, LCD_W, LCD_H, theme_bg(th));
                struct view_geom og = calc_geom(prefs.font, 0, 0);
                for (int r = 0; r < ov_ts->rows; r++) {
                    int py = og.y0 + r * og.ch;
                    for (int c = 0; c < ov_ts->cols; c++) {
                        int is_cur = ov_ts->cursor_vis && (r == ov_ts->cy && c == ov_ts->cx);
                        draw_cell(og.xpad + c * og.cw, py, prefs.font, th, &ov_ts->grid[r][c], is_cur);
                    }
                }
            } else {
                render_ui(ts, &prefs, &deck, th);
            }
            cz_fb_blit(&fb);
            dirty = 0;
        }

        struct pollfd pfds[CZ_MAX_INPUT_FDS + 2];
        nfds_t nfds = 0;
        pfds[nfds].fd = master_fd;
        pfds[nfds].events = POLLIN;
        pfds[nfds].revents = 0;
        nfds++;

        int ov_pfd_idx = -1;
        if (ov_pid > 0 && ov_master_fd >= 0) {
            ov_pfd_idx = (int)nfds;
            pfds[nfds].fd = ov_master_fd;
            pfds[nfds].events = POLLIN;
            pfds[nfds].revents = 0;
            nfds++;
        }

        int in_base = (int)nfds;
        for (int i = 0; i < n_in; i++) {
            pfds[nfds].fd = in_fds[i];
            pfds[nfds].events = POLLIN;
            pfds[nfds].revents = 0;
            nfds++;
        }

        int prc = poll(pfds, nfds, 40);
        if (esc_down_at > 0.0 && (mono_sec() - esc_down_at) >= 1.2) {
            esc_down_at = 0.0;
            if (ov_pid > 0) {
                kill(-ov_pid, SIGTERM);
                kill(ov_pid, SIGTERM);
            } else {
                g_running = 0;
                break;
            }
        }
        if (prc <= 0) continue;

        /* Drain primary shell PTY */
        if (pfds[0].revents & (POLLIN | POLLHUP | POLLERR)) {
            uint8_t rbuf[4096];
            ssize_t rd;
            int got = 0;
            int prev_sb = ts->sb_count;
            while ((rd = read(master_fd, rbuf, sizeof(rbuf))) > 0) {
                term_feed(ts, rbuf, (size_t)rd, master_fd);
                got = 1;
            }
            if (ts->alt_changed) {
                ts->alt_changed = 0;
                if (ts->in_alt && deck.mode == UI_DECK) {
                    deck.mode = UI_LIVE;
                    deck.scroll_off = 0;
                }
                sync_live_pty_geom(ts, &prefs, master_fd, pid);
                got = 1;
            }
            if (got) {
                if (deck.mode == UI_DECK && deck.scroll_off > 0 && ts->sb_count > prev_sb) {
                    deck.scroll_off += (ts->sb_count - prev_sb);
                    deck_clamp_scroll(ts, &prefs, &deck);
                }
                if (ov_pid <= 0) dirty = 1;
            }
            if ((pfds[0].revents & (POLLHUP | POLLERR)) && !got) break;
        }

        /* Drain `ov` overlay PTY when active */
        if (ov_pfd_idx >= 0 && (pfds[ov_pfd_idx].revents & (POLLIN | POLLHUP | POLLERR))) {
            uint8_t rbuf[4096];
            ssize_t rd;
            int got = 0;
            while ((rd = read(ov_master_fd, rbuf, sizeof(rbuf))) > 0) {
                term_feed(ov_ts, rbuf, (size_t)rd, ov_master_fd);
                got = 1;
            }
            if (got) dirty = 1;
            if ((pfds[ov_pfd_idx].revents & (POLLHUP | POLLERR)) && !got) {
                (void)waitpid(ov_pid, NULL, WNOHANG);
                ov_pid = -1;
                close(ov_master_fd);
                ov_master_fd = -1;
                inputs_sync_modifiers(in_fds, n_in, &shift, &ctrl, &alt);
                dirty = 1;
            }
        }

        /* Process keyboard evdev events */
        static int wake_swallow_code = -1;
        int ext_on_desktop = -1;
        for (int i = 0; i < n_in; i++) {
            if (!(pfds[in_base + i].revents & POLLIN)) continue;
            struct input_event ev;
            while (read(in_fds[i], &ev, sizeof(ev)) == (ssize_t)sizeof(ev)) {
                if (ev.type != EV_KEY) continue;
                if (!in_tca8418[i]) {
                    if (ev.value != 2) ext_xkb_update(ev.code, ev.value);
                    if (ext_on_desktop < 0) ext_on_desktop = ext_keyboards_on_desktop();
                    if (ext_on_desktop) continue;
                    /* AltGr picks a level; it is not Alt. */
                    if (ev.code == KEY_RIGHTALT && ext_xkb.state) continue;
                }
                if (ev.value == 0) {
                    if (ev.code == KEY_LEFTSHIFT || ev.code == KEY_RIGHTSHIFT) shift = 0;
                    if (ev.code == KEY_LEFTCTRL || ev.code == KEY_RIGHTCTRL)   ctrl  = 0;
                    if (ev.code == KEY_LEFTALT || ev.code == KEY_RIGHTALT)     alt   = 0;
                    if (ev.code == KEY_ESC) esc_down_at = 0.0;
                    if ((int)ev.code == wake_swallow_code) { wake_swallow_code = -1; continue; }
                }
                if ((int)ev.code == wake_swallow_code) continue;
                if (ev.value == 1 && wake_lcd_backlight_if_off()) {
                    wake_swallow_code = (int)ev.code;
                    esc_down_at = 0.0;
                    dirty = 1;
                    continue;
                }
                if (ev.code == KEY_LEFTSHIFT || ev.code == KEY_RIGHTSHIFT) { shift = (ev.value != 0); continue; }
                if (ev.code == KEY_LEFTCTRL || ev.code == KEY_RIGHTCTRL)   { ctrl  = (ev.value != 0); continue; }
                if (ev.code == KEY_LEFTALT || ev.code == KEY_RIGHTALT)     { alt   = (ev.value != 0); continue; }
                if (ev.code == KEY_ESC) {
                    if (ev.value == 1) esc_down_at = mono_sec();
                    else if (ev.value == 0) esc_down_at = 0.0;
                }
                if (ev.value != 1 && ev.value != 2) continue;

                int mod_fn = (ctrl || alt);

                /* Hardware Fn+U / Fn+I backlight adjustment */
                if (ev.code == KEY_BRIGHTNESSDOWN || ev.code == KEY_BRIGHTNESSUP) {
                    step_lcd_backlight(ev.code == KEY_BRIGHTNESSUP);
                    continue;
                }

                /* Universal Ctrl/Opt + F10 quit (closes ov overlay first if active) */
                if (mod_fn && ev.code == KEY_F10 && ev.value == 1) {
                    if (ov_pid > 0) {
                        kill(-ov_pid, SIGTERM);
                        kill(ov_pid, SIGTERM);
                    } else {
                        g_running = 0;
                    }
                    break;
                }

                /* Universal Ctrl/Opt + F6/F9/F11/F12 font zoom (resizes both shell & ov overlay!) */
                if (mod_fn && ev.value == 1 &&
                    (ev.code == KEY_F6 || ev.code == KEY_F9 || ev.code == KEY_F11 || ev.code == KEY_F12)) {
                    if (ev.code == KEY_F11) prefs.font = FONT_PROFONT12;
                    else if (ev.code == KEY_F12) prefs.font = FONT_PROFONT15;
                    else if (ev.code == KEY_F9)  prefs.font = FONT_DENSE_4X7;
                    else prefs.font = (enum font_mode)((prefs.font + 1) % FONT_MODE_COUNT);
                    prefs_save(&prefs);
                    sync_live_pty_geom(ts, &prefs, master_fd, pid);
                    if (ov_pid > 0 && ov_master_fd >= 0) {
                        struct view_geom og = calc_geom(prefs.font, 0, 0);
                        term_resize(ov_ts, og.cols, og.rows, ov_master_fd, ov_pid);
                    }
                    dirty = 1;
                    continue;
                }

                /* Universal Ctrl/Opt + F3 theme cycle */
                if (mod_fn && ev.code == KEY_F3 && ev.value == 1) {
                    prefs.theme_pref = (enum theme_pref)((prefs.theme_pref + 1) % TPREF_COUNT);
                    prefs_save(&prefs);
                    dirty = 1;
                    continue;
                }

                int sk = softkey_slot(ev.code, in_tca8418[i]);

                /* Universal Fn+H ([HELP]) or Ctrl/Opt + F1 / F8 toggles Quick Help & Toggles anywhere */
                if (ev.value == 1 && (ev.code == KEY_HELP || (mod_fn && (ev.code == KEY_F1 || ev.code == KEY_F8)))) {
                    if (deck.mode == UI_HELP) {
                        deck.mode = deck.prev_mode;
                    } else {
                        deck.prev_mode = deck.mode;
                        deck.mode = UI_HELP;
                        if (ov_pid > 0 || ts->in_alt)
                            deck.help_tab = 2; /* open directly on `ov Keys` when viewing a pager/TUI */
                    }
                    dirty = 1;
                    continue;
                }

                /* 1. Quick Help & Toggles Modal (`UI_HELP`) */
                if (deck.mode == UI_HELP) {
                    if (ev.value == 1 && (ev.code == KEY_ESC || ev.code == KEY_Q ||
                        ev.code == KEY_BACKSPACE || (!mod_fn && sk == 4))) {
                        deck.mode = deck.prev_mode;
                        dirty = 1;
                        continue;
                    }
                    if (ev.value == 1 && !mod_fn && sk >= 0 && sk <= 2) {
                        deck.help_tab = sk;
                        dirty = 1;
                        continue;
                    }
                    if (ev.value == 1 && !mod_fn && sk == 3) {
                        /* [7] ->OV All */
                        if (ov_pid <= 0) {
                            char cap[64] = "[All Scrollback]";
                            int bfd = export_cmd_or_all_to_fd(ts, &deck, 1, cap, sizeof(cap));
                            if (bfd >= 0) {
                                deck.mode = deck.prev_mode;
                                ov_pid = spawn_ov_overlay(bfd, cap, &prefs, ov_ts, &ov_master_fd);
                            }
                        } else {
                            deck.mode = deck.prev_mode;
                        }
                        dirty = 1;
                        continue;
                    }
                    if (deck.help_tab == 0) {
                        if (ev.code == KEY_UP || ev.code == KEY_K || ev.code == KEY_W || ev.code == KEY_F) {
                            deck.help_sel = (deck.help_sel + 5) % 6;
                            dirty = 1;
                        } else if (ev.code == KEY_DOWN || ev.code == KEY_J || ev.code == KEY_S || ev.code == KEY_X) {
                            deck.help_sel = (deck.help_sel + 1) % 6;
                            dirty = 1;
                        } else if (ev.value == 1 && (ev.code == KEY_LEFT || ev.code == KEY_H || ev.code == KEY_A || ev.code == KEY_Z)) {
                            toggle_help_setting(&prefs, deck.help_sel, -1, ts, master_fd, pid);
                            if (ov_pid > 0 && ov_master_fd >= 0 && deck.help_sel == 2) {
                                struct view_geom og = calc_geom(prefs.font, 0, 0);
                                term_resize(ov_ts, og.cols, og.rows, ov_master_fd, ov_pid);
                            }
                            dirty = 1;
                        } else if (ev.value == 1 && (ev.code == KEY_RIGHT || ev.code == KEY_L || ev.code == KEY_D ||
                                   ev.code == KEY_C || ev.code == KEY_ENTER || ev.code == KEY_KPENTER || ev.code == KEY_SPACE)) {
                            toggle_help_setting(&prefs, deck.help_sel, +1, ts, master_fd, pid);
                            if (ov_pid > 0 && ov_master_fd >= 0 && deck.help_sel == 2) {
                                struct view_geom og = calc_geom(prefs.font, 0, 0);
                                term_resize(ov_ts, og.cols, og.rows, ov_master_fd, ov_pid);
                            }
                            dirty = 1;
                        }
                    } else if (ev.value == 1 && (ev.code == KEY_LEFT || ev.code == KEY_RIGHT || ev.code == KEY_TAB)) {
                        int step = (ev.code == KEY_LEFT) ? 2 : 1;
                        deck.help_tab = (deck.help_tab + step) % 3;
                        dirty = 1;
                    }
                    continue;
                }

                /* 2. If `ov` overlay PTY is active, route all remaining keys to `ov` */
                if (ov_pid > 0 && ov_master_fd >= 0) {
                    send_key_to_pty(ov_master_fd, ov_ts, tca_sym_map, in_tca8418[i], ev.code, shift, ctrl, alt);
                    continue;
                }

                /* 2b. Single-tap `Fn` media keys (`Fn+Q` Play/Pause, `Fn+W` Prev, `Fn+E` Next) */
                if (ev.value == 1 && !ts->in_alt) {
                    if (ev.code == KEY_PLAYPAUSE) {
                        if (deck.mode == UI_DECK) {
                            deck.mode = UI_LIVE;
                            deck.scroll_off = 0;
                            deck.focused_cmd_idx = -1;
                        } else {
                            deck.mode = UI_DECK;
                            deck.focused_cmd_idx = -1;
                            deck_clamp_scroll(ts, &prefs, &deck);
                        }
                        dirty = 1;
                        continue;
                    }
                    if (ev.code == KEY_PREVIOUSSONG) {
                        deck.mode = UI_DECK;
                        deck.focused_cmd_idx = -1;
                        deck_jump_cmd(ts, &prefs, &deck, -1);
                        dirty = 1;
                        continue;
                    }
                    if (ev.code == KEY_NEXTSONG) {
                        if (deck.mode == UI_DECK) {
                            deck_jump_cmd(ts, &prefs, &deck, +1);
                        } else {
                            char cap[64] = "";
                            int bfd = export_cmd_or_all_to_fd(ts, &deck, shift, cap, sizeof(cap));
                            if (bfd >= 0)
                                ov_pid = spawn_ov_overlay(bfd, cap, &prefs, ov_ts, &ov_master_fd);
                        }
                        dirty = 1;
                        continue;
                    }
                }

                /* 3. Sticky `Fn` + `Ctrl` or `Opt` + F2/F4/F5/F7 Cardputer Chrome & Bezel Actions */
                if (mod_fn && ev.value == 1) {
                    if (ev.code == KEY_F2) {
                        prefs.chrome = (enum chrome_mode)((prefs.chrome + 1) % CHROME_COUNT);
                        prefs_save(&prefs);
                        sync_live_pty_geom(ts, &prefs, master_fd, pid);
                        dirty = 1;
                        continue;
                    }
                    if (ev.code == KEY_F5) {
                        /* Ctrl/Opt + F5: Inspect command output in `ov` */
                        char cap[64] = "";
                        int bfd = export_cmd_or_all_to_fd(ts, &deck, shift, cap, sizeof(cap));
                        if (bfd >= 0)
                            ov_pid = spawn_ov_overlay(bfd, cap, &prefs, ov_ts, &ov_master_fd);
                        dirty = 1;
                        continue;
                    }
                    if (!ts->in_alt && ev.code == KEY_F4) {
                        /* Ctrl/Opt + F4: Enter DECK & jump to previous OSC 133 command */
                        deck.mode = UI_DECK;
                        deck.focused_cmd_idx = -1;
                        deck_jump_cmd(ts, &prefs, &deck, -1);
                        dirty = 1;
                        continue;
                    }
                    if (!ts->in_alt && ev.code == KEY_F7) {
                        /* Ctrl/Opt + F7: Toggle DECK Review Mode */
                        if (deck.mode == UI_DECK) {
                            deck.mode = UI_LIVE;
                            deck.scroll_off = 0;
                            deck.focused_cmd_idx = -1;
                        } else {
                            deck.mode = UI_DECK;
                            deck.focused_cmd_idx = -1;
                            deck_clamp_scroll(ts, &prefs, &deck);
                        }
                        dirty = 1;
                        continue;
                    }
                }

                /* 4. DECK Scrollback & Command Review Mode (`UI_DECK`) */
                if (deck.mode == UI_DECK) {
                    struct view_geom dg = calc_geom(prefs.font, 1, 1);
                    int half = (dg.rows / 2 > 0) ? (dg.rows / 2) : 1;
                    int ascii_ch = (in_tca8418[i] && (unsigned int)ev.code < CZ_TCA8418_SYM_MAX && tca_sym_map[ev.code] != 0)
                                 ? (unsigned char)tca_sym_map[ev.code]
                                 : us_qwerty_to_ascii(ev.code, shift);

                    if (ev.value == 1 && (sk == 4 || ev.code == KEY_ESC || ev.code == KEY_Q || ev.code == KEY_BACKSPACE)) {
                        deck.mode = UI_LIVE;
                        deck.scroll_off = 0;
                        deck.focused_cmd_idx = -1;
                        dirty = 1;
                        continue;
                    }
                    if (ev.value == 1 && (sk == 0 || ascii_ch == '[' || ev.code == KEY_P)) {
                        deck_jump_cmd(ts, &prefs, &deck, -1);
                        dirty = 1;
                        continue;
                    }
                    if (ev.value == 1 && (sk == 1 || ascii_ch == ']' || ev.code == KEY_N)) {
                        deck_jump_cmd(ts, &prefs, &deck, +1);
                        dirty = 1;
                        continue;
                    }
                    if (ev.value == 1 && (sk == 2 || ev.code == KEY_ENTER || ev.code == KEY_KPENTER || ev.code == KEY_O)) {
                        char cap[64] = "";
                        int bfd = export_cmd_or_all_to_fd(ts, &deck, shift || ascii_ch == 'O', cap, sizeof(cap));
                        if (bfd >= 0)
                            ov_pid = spawn_ov_overlay(bfd, cap, &prefs, ov_ts, &ov_master_fd);
                        dirty = 1;
                        continue;
                    }
                    if (ev.value == 1 && (sk == 3 || ascii_ch == 'w' || ascii_ch == 'W')) {
                        deck.unwrap = !deck.unwrap;
                        if (!deck.unwrap) deck.pan_x = 0;
                        dirty = 1;
                        continue;
                    }
                    if (ev.value == 1 && (ascii_ch == '?' || ascii_ch == '/' || ev.code == KEY_F1)) {
                        deck.prev_mode = UI_DECK;
                        deck.mode = UI_HELP;
                        dirty = 1;
                        continue;
                    }
                    if (ev.value == 1 && (ascii_ch == 'v' || ascii_ch == 'V')) {
                        prefs.font = (enum font_mode)((prefs.font + 1) % FONT_MODE_COUNT);
                        prefs_save(&prefs);
                        sync_live_pty_geom(ts, &prefs, master_fd, pid);
                        deck_clamp_scroll(ts, &prefs, &deck);
                        dirty = 1;
                        continue;
                    }
                    if (ev.code == KEY_UP || ev.code == KEY_K || ev.code == KEY_F) {
                        deck.focused_cmd_idx = -1;
                        deck.scroll_off++;
                        deck_clamp_scroll(ts, &prefs, &deck);
                        dirty = 1;
                        continue;
                    }
                    if (ev.code == KEY_DOWN || ev.code == KEY_J || ev.code == KEY_S || ev.code == KEY_X) {
                        deck.focused_cmd_idx = -1;
                        deck.scroll_off--;
                        deck_clamp_scroll(ts, &prefs, &deck);
                        dirty = 1;
                        continue;
                    }
                    if (ev.code == KEY_LEFT || ev.code == KEY_H || ev.code == KEY_A || ev.code == KEY_Z) {
                        if (deck.unwrap) deck.pan_x -= shift ? 16 : 4;
                        else { deck.focused_cmd_idx = -1; deck.scroll_off += half; }
                        deck_clamp_scroll(ts, &prefs, &deck);
                        dirty = 1;
                        continue;
                    }
                    if (ev.code == KEY_RIGHT || ev.code == KEY_L || ev.code == KEY_D || ev.code == KEY_C) {
                        if (deck.unwrap) deck.pan_x += shift ? 16 : 4;
                        else { deck.focused_cmd_idx = -1; deck.scroll_off -= half; }
                        deck_clamp_scroll(ts, &prefs, &deck);
                        dirty = 1;
                        continue;
                    }
                    if (ev.code == KEY_PAGEUP || ev.code == KEY_U || ev.code == KEY_B) {
                        deck.focused_cmd_idx = -1;
                        deck.scroll_off += half;
                        deck_clamp_scroll(ts, &prefs, &deck);
                        dirty = 1;
                        continue;
                    }
                    if (ev.code == KEY_PAGEDOWN || ev.code == KEY_SPACE) {
                        deck.focused_cmd_idx = -1;
                        deck.scroll_off -= half;
                        deck_clamp_scroll(ts, &prefs, &deck);
                        dirty = 1;
                        continue;
                    }
                    if (ev.code == KEY_HOME || ascii_ch == 'g' || ascii_ch == '0') {
                        if (ascii_ch == '0' && deck.unwrap) {
                            deck.pan_x = 0;
                        } else {
                            deck.focused_cmd_idx = -1;
                            deck.scroll_off = SB_CAP + MAX_ROWS;
                            deck_clamp_scroll(ts, &prefs, &deck);
                        }
                        dirty = 1;
                        continue;
                    }
                    if (ev.code == KEY_END || ascii_ch == 'G') {
                        deck.focused_cmd_idx = -1;
                        deck.scroll_off = 0;
                        dirty = 1;
                        continue;
                    }
                    continue;
                }

                /* 5. Standard Shift+PageUp enters DECK scrollback when on primary screen */
                if (!ts->in_alt && shift && !ctrl && !alt && ev.code == KEY_PAGEUP) {
                    struct view_geom dg = calc_geom(prefs.font, 1, 1);
                    deck.mode = UI_DECK;
                    deck.scroll_off = (dg.rows / 2 > 0) ? (dg.rows / 2) : 1;
                    deck_clamp_scroll(ts, &prefs, &deck);
                    dirty = 1;
                    continue;
                }

                /* 6. Normal LIVE Terminal Mode -> pass untouched to primary shell PTY */
                send_key_to_pty(master_fd, ts, tca_sym_map, in_tca8418[i], ev.code, shift, ctrl, alt);
            }
        }
    }

    if (ov_pid > 0) {
        kill(-ov_pid, SIGHUP);
        kill(ov_pid, SIGHUP);
        (void)waitpid(ov_pid, NULL, WNOHANG);
    }
    if (ov_master_fd >= 0) close(ov_master_fd);
    free(ov_ts);

    kill(pid, SIGHUP);
    (void)waitpid(pid, NULL, WNOHANG);
    for (int i = 0; i < n_in; i++) if (in_fds[i] >= 0) close(in_fds[i]);
    close(master_fd);
    cz_fb_close(&fb);
    free(ts);
    return 0;
}
