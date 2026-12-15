/*
 * kci_ui.h — 320x170 RGB565 Framebuffer, Font, Chrome & TCA8418 Evdev Input Kit
 *            for Kali Cyberdeck Installer on Stock M5Stack CardputerZero OS
 *
 * Compatible with:
 *   - Stock CardputerZero OS (Debian 13 / APPLaunch: APPLAUNCH_LINUX_FBDEV_DEVICE,
 *     LV_LINUX_FBDEV_DEVICE, /dev/fb0, /dev/fb1, /dev/fb_lcd)
 *   - Early-boot RAM initramfs (drm_mipi_dbi / panel_mipi_dbi_m / st7789v_m5stack)
 *   - Headless screenshot / CI verification via KCI_DUMP_PPM=<path>
 */

#ifndef KCI_UI_H
#define KCI_UI_H

#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif

#include <ctype.h>
#include <dirent.h>
#include <drm/drm.h>
#include <drm/drm_fourcc.h>
#include <drm/drm_mode.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/fb.h>
#include <linux/input.h>
#include <poll.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <time.h>
#include <unistd.h>

#include "kci_fonts.h"

#define LCD_W 320
#define LCD_H 170
#define KCI_MAX_INPUT_FDS 12

static inline uint16_t rgb565(uint8_t r, uint8_t g, uint8_t b)
{
    return (uint16_t)(((r >> 3) << 11) | ((g >> 2) << 5) | (b >> 3));
}

/* Kali Cyberdeck Dark Palette */
#define COL_BG         rgb565(8, 12, 22)
#define COL_PANEL      rgb565(15, 22, 38)
#define COL_PANEL_ALT  rgb565(20, 30, 50)
#define COL_BORDER     rgb565(34, 56, 92)
#define COL_HDR_BG     rgb565(12, 28, 58)
#define COL_SEL_BG     rgb565(26, 62, 124)
#define COL_TAB_ACT    rgb565(44, 132, 245)
#define COL_TAB_IDLE   rgb565(20, 34, 58)
#define COL_TEXT       rgb565(235, 243, 255)
#define COL_DIM        rgb565(128, 152, 185)
#define COL_CYAN       rgb565(56, 188, 255)
#define COL_GREEN      rgb565(38, 218, 132)
#define COL_YELLOW     rgb565(250, 196, 48)
#define COL_ORANGE     rgb565(255, 140, 42)
#define COL_RED        rgb565(248, 78, 92)
#define COL_RED_DARK   rgb565(72, 18, 28)
#define COL_PURPLE     rgb565(178, 102, 255)
#define COL_BAR_BG     rgb565(24, 34, 54)
#define COL_WHITE      rgb565(255, 255, 255)
#define COL_BLACK      rgb565(0, 0, 0)

/* Physical softkey centers aligned to '4', '5', '6', '7', '8' below the 320px LCD */
static const int KCI_SOFTKEY_X[5] = { 48, 104, 160, 216, 272 };

static uint16_t g_buf[LCD_H * LCD_W];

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

static inline const struct kci_glyph *kci_glyph_for(const struct kci_font *f, unsigned char uc)
{
    unsigned int idx = (uc >= 32 && uc <= 126) ? (unsigned int)(uc - 32)
                                               : (unsigned int)('?' - 32);
    return &f->glyphs[idx];
}

static inline int kci_text_adv_sum(const struct kci_font *f, const char *s, size_t max_n)
{
    if (!f || !s) return 0;
    int sum = 0;
    for (size_t i = 0; i < max_n && s[i]; i++) {
        sum += (int)kci_glyph_for(f, (unsigned char)s[i])->advance;
    }
    return sum;
}

static inline int kci_text_width_n(const struct kci_font *f, const char *s, size_t max_n)
{
    int sum = kci_text_adv_sum(f, s, max_n);
    return (sum > 0) ? (sum - 1) : 0;
}

static inline int kci_text_width(const struct kci_font *f, const char *s)
{
    return s ? kci_text_width_n(f, s, strlen(s)) : 0;
}

static inline void kci_plot_glyph(const struct kci_font *f, const struct kci_glyph *g,
                                  int x, int y, int scale, uint16_t col)
{
    for (int r = 0; r < (int)f->height; r++) {
        uint16_t bits = g->rows[r];
        if (!bits) continue;
        if (scale <= 1) {
            int py = y + r;
            if (py < 0 || py >= LCD_H) continue;
            uint16_t *dst = &g_buf[py * LCD_W];
            for (int c = 0; c < 16; c++) {
                if (bits & (uint16_t)(1U << (15 - c))) {
                    int px = x + c;
                    if (px >= 0 && px < LCD_W)
                        dst[px] = col;
                }
            }
        } else {
            for (int c = 0; c < 16; c++) {
                if (bits & (uint16_t)(1U << (15 - c)))
                    fill_rect(x + c * scale, y + r * scale, scale, scale, col);
            }
        }
    }
}

static inline int kci_draw_font_n(const struct kci_font *f, int x, int y,
                                  const char *s, size_t n, uint16_t col)
{
    if (!f || !s || n == 0) return 0;
    int cx = x;
    for (size_t i = 0; i < n && s[i]; i++) {
        const struct kci_glyph *g = kci_glyph_for(f, (unsigned char)s[i]);
        kci_plot_glyph(f, g, cx, y, 1, col);
        cx += (int)g->advance;
    }
    return (cx > x) ? (cx - x - 1) : 0;
}

static inline int kci_draw_font_px(const struct kci_font *f, int x, int y,
                                   const char *s, int max_w_px, int ellipsis, uint16_t col)
{
    if (!f || !s || !*s || max_w_px == 0) return 0;
    int budget = (max_w_px > 0) ? max_w_px : (LCD_W - x);
    if (budget <= 0) return 0;

    size_t len = strlen(s);
    int full_w = kci_text_width_n(f, s, len);
    if (full_w <= budget)
        return kci_draw_font_n(f, x, y, s, len, col);

    if (ellipsis) {
        int dot_adv = (int)kci_glyph_for(f, '.')->advance;
        int dots_w = dot_adv * 2 - 1;
        if (budget >= dots_w) {
            size_t take = 0;
            int prefix_adv = 0;
            while (take < len) {
                int a = (int)kci_glyph_for(f, (unsigned char)s[take])->advance;
                if (prefix_adv + a + dots_w > budget)
                    break;
                prefix_adv += a;
                take++;
            }
            kci_draw_font_n(f, x, y, s, take, col);
            kci_draw_font_n(f, x + prefix_adv, y, "..", 2, col);
            return prefix_adv + dots_w;
        }
    }

    size_t take = 0;
    int sum = 0;
    while (take < len) {
        int a = (int)kci_glyph_for(f, (unsigned char)s[take])->advance;
        if (sum + a - 1 > budget)
            break;
        sum += a;
        take++;
    }
    return kci_draw_font_n(f, x, y, s, take, col);
}

static inline int kci_draw_bold_px(int x, int y, const char *s, int max_w_px, uint16_t col)
{
    return kci_draw_font_px(&KCI_FONT_BOLD, x, y, s, max_w_px, 1, col);
}

static inline int kci_draw_ui_px(int x, int y, const char *s, int max_w_px, uint16_t col)
{
    return kci_draw_font_px(&KCI_FONT_UI, x, y, s, max_w_px, 1, col);
}

static inline int kci_draw_mono_px(int x, int y, const char *s, int max_w_px, uint16_t col)
{
    return kci_draw_font_px(&KCI_FONT_MONO, x, y, s, max_w_px, 1, col);
}

static inline void kci_draw_font_center(const struct kci_font *f, int cx, int y,
                                        const char *s, int max_w_px, uint16_t col)
{
    if (!f || !s || !*s) return;
    int w = kci_text_width(f, s);
    if (max_w_px > 0 && w > max_w_px) w = max_w_px;
    kci_draw_font_px(f, cx - w / 2, y, s, max_w_px, 1, col);
}

static inline int kci_draw_wrapped_font(const struct kci_font *f, int x, int y,
                                        int max_w_px, int max_lines, int line_h,
                                        const char *text, uint16_t col)
{
    if (!f || !text || !*text || max_w_px <= 0 || max_lines <= 0) return 0;
    const char *p = text;
    int drawn = 0;

    for (int ln = 0; ln < max_lines && *p; ln++) {
        while (*p == ' ') p++;
        if (!*p) break;

        if (ln == max_lines - 1) {
            kci_draw_font_px(f, x, y + ln * line_h, p, max_w_px, 1, col);
            drawn++;
            break;
        }

        size_t rem = strlen(p);
        if (kci_text_width_n(f, p, rem) <= max_w_px) {
            kci_draw_font_n(f, x, y + ln * line_h, p, rem, col);
            drawn++;
            break;
        }

        size_t fit = 0;
        size_t last_space = 0;
        int adv_sum = 0;
        while (fit < rem) {
            if (p[fit] == ' ')
                last_space = fit;
            int a = (int)kci_glyph_for(f, (unsigned char)p[fit])->advance;
            if (adv_sum + a - 1 > max_w_px && fit > 0)
                break;
            adv_sum += a;
            fit++;
        }

        size_t take = (last_space > 0) ? last_space : fit;
        if (take == 0) take = 1;
        kci_draw_font_n(f, x, y + ln * line_h, p, take, col);
        p += take;
        drawn++;
    }
    return drawn;
}

/* Crisp 2x Born2bSportyV2 display counter (20px cap height), right-aligned to right_x */
static inline void kci_draw_big_pct(int right_x, int y, int pct, uint16_t col)
{
    char s[16];
    snprintf(s, sizeof(s), "%d%%", pct);
    int adv_sum = kci_text_adv_sum(&KCI_FONT_BOLD, s, strlen(s));
    int w = (adv_sum > 0) ? (adv_sum * 2 - 2) : 0;
    int cx = right_x - w;
    for (const char *p = s; *p; p++) {
        const struct kci_glyph *g = kci_glyph_for(&KCI_FONT_BOLD, (unsigned char)*p);
        kci_plot_glyph(&KCI_FONT_BOLD, g, cx, y, 2, col);
        cx += (int)g->advance * 2;
    }
}

/* Legacy monospace wrappers mapped to ProFont11 (6x11) */
static inline void draw_str_clip(int x, int y, const char *s, int max_chars, uint16_t col)
{
    if (!s || max_chars <= 0) return;
    size_t len = strlen(s);
    if (len > (size_t)max_chars) len = (size_t)max_chars;
    kci_draw_font_n(&KCI_FONT_MONO, x, y, s, len, col);
}

static inline void draw_str(int x, int y, const char *s, uint16_t col)
{
    if (!s) return;
    kci_draw_font_px(&KCI_FONT_MONO, x, y, s, LCD_W - x, 0, col);
}

static inline int kci_draw_wrapped(int x, int y, int max_cols, int max_lines,
                                   int line_h, const char *text, uint16_t col)
{
    return kci_draw_wrapped_font(&KCI_FONT_UI, x, y, max_cols * 6, max_lines, line_h, text, col);
}

static inline int kci_badge_width(const char *s)
{
    /* 1px border + 3px pad + exact glyph ink width (tw) + 3px pad + 1px border */
    return kci_text_width(&KCI_FONT_MONO, s ? s : "") + 8;
}

static inline void draw_badge_ex(int x, int y, int h, int force_ty_off,
                                 const char *s, uint16_t bg, uint16_t fg, uint16_t brd)
{
    if (!s) s = "";
    int w = kci_badge_width(s);
    fill_rect(x, y, w, h, bg);
    draw_rect(x, y, w, h, brd);
    int has_desc = (strpbrk(s, "gjpqy,;") != NULL);
    int ty = y + ((force_ty_off >= 0) ? force_ty_off : (has_desc ? 0 : 1));
    kci_draw_font_n(&KCI_FONT_MONO, x + 4, ty, s, strlen(s), fg);
}

static inline void draw_badge(int x, int y, const char *s, uint16_t bg, uint16_t fg, uint16_t brd)
{
    draw_badge_ex(x, y, 13, -1, s, bg, fg, brd);
}

static inline void draw_badge_right(int right_x, int y, const char *s,
                                    uint16_t bg, uint16_t fg, uint16_t brd)
{
    int w = kci_badge_width(s);
    draw_badge_ex(right_x - w, y, 13, -1, s, bg, fg, brd);
}

/* 5x5 rounded pixel LED indicator dot */
static inline void kci_draw_dot(int x, int y, uint16_t col)
{
    fill_rect(x + 1, y,     3, 1, col);
    fill_rect(x,     y + 1, 5, 3, col);
    fill_rect(x + 1, y + 4, 3, 1, col);
}

static inline char kci_spinner_char(int tick)
{
    static const char frames[4] = { '|', '/', '-', '\\' };
    return frames[(tick >= 0 ? tick : 0) & 3];
}

/* Fixed-width 22px monospaced spinner ("[|]" + 4px gap) so trailing proportional text never jitters */
static inline int kci_draw_spinner(int x, int y, int tick, uint16_t col)
{
    char s[4] = { '[', kci_spinner_char(tick), ']', '\0' };
    kci_draw_font_n(&KCI_FONT_MONO, x, y, s, 3, col);
    return 22;
}

static inline void draw_bar_active(int x, int y, int w, int h, int pct, uint16_t fg, int anim_tick)
{
    if (pct < 0) pct = 0;
    if (pct > 100) pct = 100;
    fill_rect(x, y, w, h, COL_BAR_BG);
    int fw = (w * pct) / 100;
    if (fw > 0) fill_rect(x, y, fw, h, fg);

    if (anim_tick >= 0 && pct < 100 && w > 12 && h > 4) {
        if (fw >= 14) {
            int band = 12;
            int span = fw + band;
            int pos = ((anim_tick * 7) % span) - band;
            int sx = x + (pos < 1 ? 1 : pos);
            int ex = x + pos + band;
            if (ex > x + fw - 1) ex = x + fw - 1;
            if (ex > sx)
                fill_rect(sx, y + 1, ex - sx, h - 2, (fg == COL_TAB_ACT) ? COL_CYAN : COL_WHITE);
        } else {
            int shuttle = 16;
            int span = (w - 2) - shuttle;
            if (span > 0) {
                int cycle = span * 2;
                int step = (anim_tick * 6) % cycle;
                int off = (step < span) ? step : (cycle - step);
                fill_rect(x + 1 + off, y + 1, shuttle, h - 2, COL_SEL_BG);
            }
        }
    }
    draw_rect(x, y, w, h, COL_BORDER);
}

static inline void draw_bar(int x, int y, int w, int h, int pct, uint16_t fg)
{
    draw_bar_active(x, y, w, h, pct, fg, -1);
}

static inline int kci_read_str_file(const char *path, char *buf, size_t sz)
{
    FILE *fp = fopen(path, "r");
    if (!fp) return -1;
    if (!fgets(buf, (int)sz, fp)) { fclose(fp); return -1; }
    fclose(fp);
    size_t l = strlen(buf);
    while (l > 0 && (buf[l - 1] == '\n' || buf[l - 1] == '\r')) buf[--l] = '\0';
    return 0;
}

static inline int kci_read_int_file(const char *path, long *out)
{
    FILE *fp = fopen(path, "r");
    if (!fp) return -1;
    int ok = (fscanf(fp, "%ld", out) == 1) ? 0 : -1;
    fclose(fp);
    return ok;
}

static inline int kci_battery_info(int *charging_out)
{
    const char *sim_bat = getenv("KCI_SIM_BATTERY");
    if (sim_bat && *sim_bat) {
        if (charging_out) *charging_out = (strchr(sim_bat, '+') != NULL) ? 1 : 0;
        return atoi(sim_bat);
    }
    int pct = -1;
    if (charging_out) *charging_out = 0;
    DIR *d = opendir("/sys/class/power_supply");
    if (!d) return -1;
    struct dirent *de;
    while ((de = readdir(d))) {
        if (de->d_name[0] == '.') continue;
        char p[320], buf[64];
        long v = 0;
        snprintf(p, sizeof(p), "/sys/class/power_supply/%.64s/capacity", de->d_name);
        if (kci_read_int_file(p, &v) == 0 && v >= 0 && v <= 100)
            pct = (int)v;
        snprintf(p, sizeof(p), "/sys/class/power_supply/%.64s/status", de->d_name);
        if (kci_read_str_file(p, buf, sizeof(buf)) == 0) {
            if ((strcmp(buf, "Charging") == 0 || strcmp(buf, "Full") == 0) && charging_out)
                *charging_out = 1;
        }
    }
    closedir(d);
    return pct;
}

static inline void kci_draw_topbar(const char *title, const char *subtitle)
{
    fill_rect(0, 0, LCD_W, 16, COL_HDR_BG);
    fill_rect(0, 15, LCD_W, 1, COL_BORDER);

    /* KALI brand badge (y = 2..12 -> 11px tall, ProFont11 caps at y = 4..10) */
    fill_rect(3, 2, 29, 11, COL_TAB_ACT);
    kci_draw_font_n(&KCI_FONT_MONO, 6, 2, "KALI", 4, COL_WHITE);

    int chg = 0;
    int bat = kci_battery_info(&chg);
    const char *sim_clk = getenv("KCI_SIM_CLOCK");
    char clk[16] = "";
    if (sim_clk && *sim_clk) {
        snprintf(clk, sizeof(clk), "%.10s", sim_clk);
    } else {
        time_t now = time(NULL);
        struct tm tmv;
        localtime_r(&now, &tmv);
        snprintf(clk, sizeof(clk), "%02d:%02d", tmv.tm_hour, tmv.tm_min);
    }

    int cw = kci_text_width(&KCI_FONT_MONO, clk);
    int cx = LCD_W - cw - 4;
    kci_draw_font_n(&KCI_FONT_MONO, cx, 2, clk, strlen(clk), COL_DIM);

    int rx = cx;
    if (bat >= 0) {
        char bat_s[16];
        snprintf(bat_s, sizeof(bat_s), "%s%d%%", chg ? "+" : "", bat);
        int bw = kci_text_width(&KCI_FONT_MONO, bat_s);
        rx = cx - 6 - bw;
        uint16_t bcol = chg ? COL_GREEN
                            : (bat <= 15 ? COL_RED : (bat <= 30 ? COL_YELLOW : COL_TEXT));
        kci_draw_font_n(&KCI_FONT_MONO, rx, 2, bat_s, strlen(bat_s), bcol);
    }

    /* Title in Born2bSportyV2 (baseline y = 11) + subtitle in Busy9px (baseline y = 11) */
    int max_title_w = rx - 6 - 36;
    int tw = kci_draw_bold_px(36, 2, title ? title : "", max_title_w, COL_TEXT);

    if (subtitle && *subtitle && tw > 0) {
        int sx = 36 + tw + 6;
        int sub_budget = rx - 6 - sx;
        if (sub_budget >= 18)
            kci_draw_ui_px(sx, 3, subtitle, sub_budget, COL_CYAN);
    }
}

static inline void kci_draw_softkeys(const char *k4, const char *k5, const char *k6,
                                     const char *k7, const char *k8, int active_slot)
{
    const char *labels[5] = { k4, k5, k6, k7, k8 };
    fill_rect(0, 152, LCD_W, 18, COL_HDR_BG);
    fill_rect(0, 152, LCD_W, 1, COL_BORDER);

    for (int i = 0; i < 5; i++) {
        if (!labels[i] || !*labels[i]) continue;
        int cx = KCI_SOFTKEY_X[i];
        /* Odd 53px width ([cx-26..cx+26]) centers odd (6*N - 1) ProFont11 labels to the exact pixel */
        int bw = 53;
        int bx = cx - bw / 2;
        int is_act = (i == active_slot);
        int is_sure = (strcmp(labels[i], "SURE?") == 0);
        int is_danger = is_sure ||
                        (strcmp(labels[i], "EXIT") == 0 ||
                         strcmp(labels[i], "CANCEL") == 0 ||
                         strcmp(labels[i], "WIPE!") == 0);

        uint16_t bg = is_sure ? COL_RED : (is_act ? COL_TAB_ACT : (is_danger ? COL_RED_DARK : COL_TAB_IDLE));
        uint16_t brd = is_sure ? COL_YELLOW : (is_act ? COL_CYAN : (is_danger ? COL_RED : COL_BORDER));
        uint16_t fg = (is_act || is_sure) ? COL_WHITE : (is_danger ? rgb565(255, 190, 196) : COL_TEXT);

        /* 13px button height (y = 154..166) gives 2px top + 7px caps + 2px bottom */
        fill_rect(bx, 154, bw, 13, bg);
        draw_rect(bx, 154, bw, 13, brd);

        int tw = kci_text_width(&KCI_FONT_MONO, labels[i]);
        if (tw > bw - 6)
            kci_draw_font_center(&KCI_FONT_MONO, cx, 155, labels[i], bw - 6, fg);
        else
            kci_draw_font_n(&KCI_FONT_MONO, cx - tw / 2, 155, labels[i], strlen(labels[i]), fg);

        /* Centered 3px downward alignment tick pointing at physical key 4..8 */
        fill_rect(cx - 1, 167, 3, 3, is_sure ? COL_YELLOW : (is_act ? COL_CYAN : COL_DIM));
    }
}

struct kci_drm {
    int fd;
    uint32_t connector_id;
    uint32_t crtc_id;
    struct drm_mode_modeinfo mode;
    uint32_t handle;
    uint32_t fb_id;
    uint32_t pitch;
    uint64_t size;
    uint8_t *map;
    int crtc_set;
};

static inline int kci_drm_ioctl(int fd, unsigned long req, void *arg)
{
    int ret;
    do {
        ret = ioctl(fd, req, arg);
    } while (ret < 0 && errno == EINTR);
    return ret;
}

static inline int kci_drm_try_card(const char *path, int require_panel_match, struct kci_drm *d)
{
    int fd = open(path, O_RDWR | O_CLOEXEC);
    if (fd < 0) return -1;

    if (require_panel_match) {
        char drv_name[64] = "";
        struct drm_version ver;
        memset(&ver, 0, sizeof(ver));
        ver.name_len = sizeof(drv_name) - 1;
        ver.name = drv_name;
        if (kci_drm_ioctl(fd, DRM_IOCTL_VERSION, &ver) == 0) {
            drv_name[sizeof(drv_name) - 1] = '\0';
            if (!strstr(drv_name, "mipi-dbi") &&
                !strstr(drv_name, "mipi_dbi") &&
                !strstr(drv_name, "st7789")) {
                close(fd);
                return -1;
            }
        }
    }

    (void)kci_drm_ioctl(fd, DRM_IOCTL_SET_MASTER, NULL);

    struct drm_mode_card_res res;
    memset(&res, 0, sizeof(res));
    if (kci_drm_ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES, &res) < 0 ||
        res.count_connectors == 0 || res.count_crtcs == 0) {
        close(fd);
        return -1;
    }

    uint32_t *fbs   = (uint32_t *)calloc(res.count_fbs ? res.count_fbs : 1, sizeof(uint32_t));
    uint32_t *conns = (uint32_t *)calloc(res.count_connectors, sizeof(uint32_t));
    uint32_t *encs  = (uint32_t *)calloc(res.count_encoders ? res.count_encoders : 1, sizeof(uint32_t));
    uint32_t *crtcs = (uint32_t *)calloc(res.count_crtcs, sizeof(uint32_t));
    if (!fbs || !conns || !encs || !crtcs) {
        free(fbs); free(conns); free(encs); free(crtcs);
        close(fd);
        return -1;
    }

    res.fb_id_ptr        = (uint64_t)(uintptr_t)fbs;
    res.connector_id_ptr = (uint64_t)(uintptr_t)conns;
    res.encoder_id_ptr   = (uint64_t)(uintptr_t)encs;
    res.crtc_id_ptr      = (uint64_t)(uintptr_t)crtcs;
    if (kci_drm_ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES, &res) < 0) {
        free(fbs); free(conns); free(encs); free(crtcs);
        close(fd);
        return -1;
    }
    free(fbs);

    int found = 0;
    for (uint32_t i = 0; i < res.count_connectors && !found; i++) {
        struct drm_mode_get_connector c;
        memset(&c, 0, sizeof(c));
        c.connector_id = conns[i];
        if (kci_drm_ioctl(fd, DRM_IOCTL_MODE_GETCONNECTOR, &c) < 0) continue;
        if (c.count_modes == 0) continue;

        struct drm_mode_modeinfo *modes = (struct drm_mode_modeinfo *)calloc(c.count_modes, sizeof(*modes));
        uint32_t *cencs = (uint32_t *)calloc(c.count_encoders ? c.count_encoders : 1, sizeof(uint32_t));
        uint32_t *props = (uint32_t *)calloc(c.count_props ? c.count_props : 1, sizeof(uint32_t));
        uint64_t *pvals = (uint64_t *)calloc(c.count_props ? c.count_props : 1, sizeof(uint64_t));
        if (!modes || !cencs || !props || !pvals) {
            free(modes); free(cencs); free(props); free(pvals);
            continue;
        }
        c.modes_ptr = (uint64_t)(uintptr_t)modes;
        c.encoders_ptr = (uint64_t)(uintptr_t)cencs;
        c.props_ptr = (uint64_t)(uintptr_t)props;
        c.prop_values_ptr = (uint64_t)(uintptr_t)pvals;

        if (kci_drm_ioctl(fd, DRM_IOCTL_MODE_GETCONNECTOR, &c) == 0 &&
            c.connection == 1 /* DRM_MODE_CONNECTED */ && c.count_modes > 0) {
            uint32_t crtc_id = 0;
            uint32_t enc_id = c.encoder_id ? c.encoder_id : (c.count_encoders ? cencs[0] : 0);
            if (enc_id) {
                struct drm_mode_get_encoder enc;
                memset(&enc, 0, sizeof(enc));
                enc.encoder_id = enc_id;
                if (kci_drm_ioctl(fd, DRM_IOCTL_MODE_GETENCODER, &enc) == 0) {
                    if (enc.crtc_id) crtc_id = enc.crtc_id;
                    else {
                        for (uint32_t k = 0; k < res.count_crtcs; k++) {
                            if (enc.possible_crtcs & (1u << k)) {
                                crtc_id = crtcs[k];
                                break;
                            }
                        }
                    }
                }
            }
            if (!crtc_id && res.count_crtcs > 0) crtc_id = crtcs[0];
            if (crtc_id) {
                d->connector_id = c.connector_id;
                d->crtc_id = crtc_id;
                d->mode = modes[0];
                found = 1;
            }
        }
        free(modes); free(cencs); free(props); free(pvals);
    }

    free(conns); free(encs); free(crtcs);
    if (!found) {
        close(fd);
        return -1;
    }

    struct drm_mode_create_dumb creq;
    memset(&creq, 0, sizeof(creq));
    creq.width = d->mode.hdisplay;
    creq.height = d->mode.vdisplay;
    creq.bpp = 16;
    if (kci_drm_ioctl(fd, DRM_IOCTL_MODE_CREATE_DUMB, &creq) < 0) {
        close(fd);
        return -1;
    }
    d->handle = creq.handle;
    d->pitch = creq.pitch;
    d->size = creq.size;

    struct drm_mode_fb_cmd2 add2;
    memset(&add2, 0, sizeof(add2));
    add2.width = d->mode.hdisplay;
    add2.height = d->mode.vdisplay;
    add2.pixel_format = DRM_FORMAT_RGB565;
    add2.handles[0] = d->handle;
    add2.pitches[0] = d->pitch;
    if (kci_drm_ioctl(fd, DRM_IOCTL_MODE_ADDFB2, &add2) == 0) {
        d->fb_id = add2.fb_id;
    } else {
        struct drm_mode_fb_cmd add1;
        memset(&add1, 0, sizeof(add1));
        add1.width = d->mode.hdisplay;
        add1.height = d->mode.vdisplay;
        add1.pitch = d->pitch;
        add1.bpp = 16;
        add1.depth = 16;
        add1.handle = d->handle;
        if (kci_drm_ioctl(fd, DRM_IOCTL_MODE_ADDFB, &add1) < 0) {
            close(fd);
            return -1;
        }
        d->fb_id = add1.fb_id;
    }

    struct drm_mode_map_dumb mreq;
    memset(&mreq, 0, sizeof(mreq));
    mreq.handle = d->handle;
    if (kci_drm_ioctl(fd, DRM_IOCTL_MODE_MAP_DUMB, &mreq) < 0) {
        close(fd);
        return -1;
    }

    void *m = mmap(NULL, (size_t)d->size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, (off_t)mreq.offset);
    if (m == MAP_FAILED) {
        close(fd);
        return -1;
    }
    memset(m, 0, (size_t)d->size);

    d->fd = fd;
    d->map = (uint8_t *)m;
    d->crtc_set = 0;
    return 0;
}

/*
 * Open the internal ST7789v3 320x170 SPI DRM panel directly (powers on the MIPI-DBI
 * CRTC & sends cardputerzero,st7789v_lcd.bin init sequence even when fbcon=map:99/off).
 */
static inline int kci_drm_open(struct kci_drm *d)
{
    memset(d, 0, sizeof(*d));
    d->fd = -1;

    if (geteuid() == 0) {
        (void)mkdir("/dev/dri", 0755);
        for (int i = 0; i < 8; i++) {
            char spath[64], dpath[64], mm[32];
            snprintf(dpath, sizeof(dpath), "/dev/dri/card%d", i);
            if (access(dpath, F_OK) == 0) continue;
            snprintf(spath, sizeof(spath), "/sys/class/drm/card%d/dev", i);
            if (kci_read_str_file(spath, mm, sizeof(mm)) == 0) {
                unsigned int maj = 0, min = 0;
                if (sscanf(mm, "%u:%u", &maj, &min) == 2 && maj > 0)
                    (void)mknod(dpath, S_IFCHR | 0660, makedev(maj, min));
            }
        }
    }

    if (kci_drm_try_card("/dev/dri/cardputer-zero-internal", 0, d) == 0)
        return 0;

    char path[64];
    for (int i = 0; i < 8; i++) {
        snprintf(path, sizeof(path), "/dev/dri/card%d", i);
        if (kci_drm_try_card(path, 1, d) == 0)
            return 0;
    }
    return -1;
}

static inline int kci_drm_set_crtc(struct kci_drm *d)
{
    struct drm_mode_crtc crtc;
    memset(&crtc, 0, sizeof(crtc));
    crtc.crtc_id = d->crtc_id;
    crtc.fb_id = d->fb_id;
    crtc.set_connectors_ptr = (uint64_t)(uintptr_t)&d->connector_id;
    crtc.count_connectors = 1;
    crtc.mode = d->mode;
    crtc.mode_valid = 1;
    return kci_drm_ioctl(d->fd, DRM_IOCTL_MODE_SETCRTC, &crtc);
}

static inline void kci_drm_blit(struct kci_drm *d)
{
    if (!d || d->fd < 0 || !d->map) return;
    int cw = ((int)d->mode.hdisplay < LCD_W) ? (int)d->mode.hdisplay : LCD_W;
    int ch = ((int)d->mode.vdisplay < LCD_H) ? (int)d->mode.vdisplay : LCD_H;
    int xoff = ((int)d->mode.hdisplay > LCD_W) ? ((int)d->mode.hdisplay - LCD_W) / 2 : 0;
    int yoff = ((int)d->mode.vdisplay > LCD_H) ? ((int)d->mode.vdisplay - LCD_H) / 2 : 0;

    for (int y = 0; y < ch; y++) {
        uint8_t *dst = d->map + (size_t)(y + yoff) * d->pitch + (size_t)xoff * 2;
        memcpy(dst, &g_buf[y * LCD_W], (size_t)cw * 2);
    }
    msync(d->map, (size_t)d->size, MS_SYNC);

    if (!d->crtc_set) {
        if (kci_drm_set_crtc(d) == 0)
            d->crtc_set = 1;
    } else {
        struct drm_clip_rect clip = { 0, 0, (unsigned short)d->mode.hdisplay, (unsigned short)d->mode.vdisplay };
        struct drm_mode_fb_dirty_cmd dirty;
        memset(&dirty, 0, sizeof(dirty));
        dirty.fb_id = d->fb_id;
        dirty.num_clips = 1;
        dirty.clips_ptr = (uint64_t)(uintptr_t)&clip;
        if (kci_drm_ioctl(d->fd, DRM_IOCTL_MODE_DIRTYFB, &dirty) < 0) {
            dirty.num_clips = 0;
            dirty.clips_ptr = 0;
            if (kci_drm_ioctl(d->fd, DRM_IOCTL_MODE_DIRTYFB, &dirty) < 0)
                (void)kci_drm_set_crtc(d);
        }
    }
}

static inline void kci_drm_close(struct kci_drm *d)
{
    if (!d) return;
    if (d->map && d->map != MAP_FAILED) munmap(d->map, (size_t)d->size);
    if (d->fd >= 0) {
        if (d->fb_id) (void)kci_drm_ioctl(d->fd, DRM_IOCTL_MODE_RMFB, &d->fb_id);
        if (d->handle) {
            struct drm_mode_destroy_dumb dreq;
            memset(&dreq, 0, sizeof(dreq));
            dreq.handle = d->handle;
            (void)kci_drm_ioctl(d->fd, DRM_IOCTL_MODE_DESTROY_DUMB, &dreq);
        }
        close(d->fd);
    }
    memset(d, 0, sizeof(*d));
    d->fd = -1;
}

struct kci_fb {
    int fd;
    uint8_t *map;
    size_t map_len;
    struct fb_fix_screeninfo fix;
    struct fb_var_screeninfo var;
};

static inline int kci_fb_open(struct kci_fb *fb)
{
    memset(fb, 0, sizeof(*fb));
    fb->fd = -1;

    char discovered[128] = "";
    DIR *d = opendir("/sys/class/graphics");
    if (d) {
        struct dirent *de;
        while ((de = readdir(d))) {
            if (strncmp(de->d_name, "fb", 2) != 0 || !isdigit((unsigned char)de->d_name[2]))
                continue;
            char np[320], nm[64];
            snprintf(np, sizeof(np), "/sys/class/graphics/%.64s/name", de->d_name);
            if (kci_read_str_file(np, nm, sizeof(nm)) == 0 &&
                (strstr(nm, "st7789") || strstr(nm, "panel-mipi-dbi") || strstr(nm, "mipi_dbi"))) {
                snprintf(discovered, sizeof(discovered), "/dev/%.64s", de->d_name);
                break;
            }
        }
        closedir(d);
    }

    const char *cands[6] = {
        getenv("KCI_FBDEV_DEVICE"),
        getenv("APPLAUNCH_LINUX_FBDEV_DEVICE"),
        getenv("LV_LINUX_FBDEV_DEVICE"),
        "/dev/fb_lcd",
        discovered[0] ? discovered : NULL,
        "/dev/fb0",
    };

    for (int i = 0; i < 6; i++) {
        if (!cands[i] || !*cands[i]) continue;
        int fd = open(cands[i], O_RDWR | O_CLOEXEC);
        if (fd < 0) continue;
        if (ioctl(fd, FBIOGET_FSCREENINFO, &fb->fix) == 0 &&
            ioctl(fd, FBIOGET_VSCREENINFO, &fb->var) == 0 &&
            (fb->var.bits_per_pixel == 16 || fb->var.bits_per_pixel == 32)) {
            fb->map_len = fb->fix.smem_len ? fb->fix.smem_len
                                           : (size_t)fb->fix.line_length * fb->var.yres_virtual;
            void *m = mmap(NULL, fb->map_len, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
            if (m != MAP_FAILED) {
                fb->fd = fd;
                fb->map = (uint8_t *)m;
                return 0;
            }
        }
        close(fd);
    }
    return -1;
}

static inline void kci_fb_blit(struct kci_fb *fb)
{
    if (!fb || fb->fd < 0 || !fb->map) return;
    int bpp = (int)(fb->var.bits_per_pixel / 8);
    int xoff = ((int)fb->var.xres > LCD_W) ? ((int)fb->var.xres - LCD_W) / 2 : 0;
    int yoff = ((int)fb->var.yres > LCD_H) ? ((int)fb->var.yres - LCD_H) / 2 : 0;
    int cw = ((int)fb->var.xres < LCD_W) ? (int)fb->var.xres : LCD_W;
    int ch = ((int)fb->var.yres < LCD_H) ? (int)fb->var.yres : LCD_H;

    /* Fast contiguous pwrite for 320x170 RGB565 drm_mipi_dbi deferred-IO flush */
    if (bpp == 2 && xoff == 0 && yoff == 0 && fb->var.xoffset == 0 &&
        fb->var.yoffset == 0 && fb->fix.line_length == LCD_W * 2 && cw == LCD_W && ch == LCD_H) {
        ssize_t wr = pwrite(fb->fd, g_buf, sizeof(g_buf), 0);
        if (wr == (ssize_t)sizeof(g_buf))
            return;
    }

    for (int y = 0; y < ch; y++) {
        uint8_t *dst = fb->map + (size_t)(y + yoff + (int)fb->var.yoffset) * fb->fix.line_length
                               + (size_t)(xoff + (int)fb->var.xoffset) * (size_t)bpp;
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
    msync(fb->map, fb->map_len, MS_SYNC);
}

static inline void kci_fb_close(struct kci_fb *fb, int clear_on_close)
{
    if (!fb) return;
    if (clear_on_close && fb->fd >= 0 && fb->map) {
        memset(g_buf, 0, sizeof(g_buf));
        kci_fb_blit(fb);
    }
    if (fb->map && fb->map != MAP_FAILED) munmap(fb->map, fb->map_len);
    if (fb->fd >= 0) close(fb->fd);
    fb->fd = -1;
    fb->map = NULL;
}

static inline int kci_dump_ppm(const char *path)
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

static inline int kci_inputs_open(int *fds, int max_fds)
{
    if (geteuid() == 0) {
        (void)mkdir("/dev/input", 0755);
        for (int i = 0; i < 16; i++) {
            char spath[64], dpath[64], mm[32];
            snprintf(dpath, sizeof(dpath), "/dev/input/event%d", i);
            if (access(dpath, F_OK) == 0) continue;
            snprintf(spath, sizeof(spath), "/sys/class/input/event%d/dev", i);
            if (kci_read_str_file(spath, mm, sizeof(mm)) == 0) {
                unsigned int maj = 0, min = 0;
                if (sscanf(mm, "%u:%u", &maj, &min) == 2 && maj > 0)
                    (void)mknod(dpath, S_IFCHR | 0660, makedev(maj, min));
            }
        }
    }

    dev_t seen[KCI_MAX_INPUT_FDS];
    int n = 0;
    const char *primary = "/dev/input/by-path/platform-3f804000.i2c-event";
    struct stat st;
    int pfd = open(primary, O_RDONLY | O_NONBLOCK | O_CLOEXEC);
    if (pfd >= 0) {
        if (fstat(pfd, &st) == 0 && n < max_fds) {
            seen[n] = st.st_rdev;
            fds[n++] = pfd;
        } else {
            close(pfd);
        }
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
            for (int i = 0; i < n; i++) {
                if (seen[i] == st.st_rdev) { dup = 1; break; }
            }
            unsigned long evbit = 0;
            if (!dup &&
                ioctl(fd, EVIOCGBIT(0, sizeof(evbit)), &evbit) >= 0 &&
                (evbit & (1UL << EV_KEY))) {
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

static inline void kci_inputs_close(int *fds, int n)
{
    for (int i = 0; i < n; i++) {
        if (fds[i] >= 0) close(fds[i]);
    }
}

/* CardputerZero TCA8418 46-key I2C matrix keyboard `Sym` layer + ASCII helpers */
#define KCI_TCA8418_KEYMAP_PATH "/usr/share/keymaps/tca8418_keypad_m5stack_keymap.map"
#define KCI_TCA8418_SYM_MAX 256

static inline void kci_tca8418_sym_defaults(char sym_map[KCI_TCA8418_SYM_MAX])
{
    memset(sym_map, 0, KCI_TCA8418_SYM_MAX);
    sym_map[26] = '!';  sym_map[27] = '@';  sym_map[39] = '#';  sym_map[40] = '$';
    sym_map[41] = '%';  sym_map[43] = '^';  sym_map[51] = '&';  sym_map[52] = '*';
    sym_map[53] = '(';  sym_map[94] = ')';  sym_map[55] = '~';  sym_map[69] = '`';
    sym_map[70] = '_';  sym_map[71] = '-';  sym_map[72] = '+';  sym_map[73] = '=';
    sym_map[74] = '[';  sym_map[75] = ']';  sym_map[76] = '{';  sym_map[77] = '}';
    sym_map[79] = ';';  sym_map[80] = ':';  sym_map[81] = '\''; sym_map[82] = '"';
    sym_map[83] = '<';  sym_map[85] = '>';  sym_map[86] = '\\'; sym_map[89] = '|';
    sym_map[90] = ',';  sym_map[91] = '.';  sym_map[92] = '/';  sym_map[93] = '?';
}

static inline int kci_is_tca8418_fd(int fd)
{
    struct stat st, ref;
    if (fstat(fd, &st) == 0) {
        if (stat("/dev/input/by-path/platform-3f804000.i2c-event", &ref) == 0 &&
            st.st_rdev == ref.st_rdev)
            return 1;
        if (stat("/dev/input/cardputer-zero-internal", &ref) == 0 &&
            st.st_rdev == ref.st_rdev)
            return 1;
    }
    char name[64] = "";
    if (ioctl(fd, EVIOCGNAME(sizeof(name)), name) >= 0) {
        for (const char *p = name; *p; p++) {
            if (tolower((unsigned char)p[0]) == 't' &&
                tolower((unsigned char)p[1]) == 'c' &&
                tolower((unsigned char)p[2]) == 'a' &&
                p[3] == '8' && p[4] == '4' && p[5] == '1' && p[6] == '8')
                return 1;
        }
    }
    return 0;
}

static inline int kci_us_qwerty_to_ascii(int code, int shift)
{
    switch (code) {
        case KEY_A: return shift ? 'A' : 'a';
        case KEY_B: return shift ? 'B' : 'b';
        case KEY_C: return shift ? 'C' : 'c';
        case KEY_D: return shift ? 'D' : 'd';
        case KEY_E: return shift ? 'E' : 'e';
        case KEY_F: return shift ? 'F' : 'f';
        case KEY_G: return shift ? 'G' : 'g';
        case KEY_H: return shift ? 'H' : 'h';
        case KEY_I: return shift ? 'I' : 'i';
        case KEY_J: return shift ? 'J' : 'j';
        case KEY_K: return shift ? 'K' : 'k';
        case KEY_L: return shift ? 'L' : 'l';
        case KEY_M: return shift ? 'M' : 'm';
        case KEY_N: return shift ? 'N' : 'n';
        case KEY_O: return shift ? 'O' : 'o';
        case KEY_P: return shift ? 'P' : 'p';
        case KEY_Q: return shift ? 'Q' : 'q';
        case KEY_R: return shift ? 'R' : 'r';
        case KEY_S: return shift ? 'S' : 's';
        case KEY_T: return shift ? 'T' : 't';
        case KEY_U: return shift ? 'U' : 'u';
        case KEY_V: return shift ? 'V' : 'v';
        case KEY_W: return shift ? 'W' : 'w';
        case KEY_X: return shift ? 'X' : 'x';
        case KEY_Y: return shift ? 'Y' : 'y';
        case KEY_Z: return shift ? 'Z' : 'z';
        case KEY_1: return shift ? '!' : '1';
        case KEY_2: return shift ? '@' : '2';
        case KEY_3: return shift ? '#' : '3';
        case KEY_4: return shift ? '$' : '4';
        case KEY_5: return shift ? '%' : '5';
        case KEY_6: return shift ? '^' : '6';
        case KEY_7: return shift ? '&' : '7';
        case KEY_8: return shift ? '*' : '8';
        case KEY_9: return shift ? '(' : '9';
        case KEY_0: return shift ? ')' : '0';
        case KEY_MINUS:      return shift ? '_' : '-';
        case KEY_EQUAL:      return shift ? '+' : '=';
        case KEY_LEFTBRACE:  return shift ? '{' : '[';
        case KEY_RIGHTBRACE: return shift ? '}' : ']';
        case KEY_BACKSLASH:  return shift ? '|' : '\\';
        case KEY_SEMICOLON:  return shift ? ':' : ';';
        case KEY_APOSTROPHE: return shift ? '"' : '\'';
        case KEY_GRAVE:      return shift ? '~' : '`';
        case KEY_COMMA:      return shift ? '<' : ',';
        case KEY_DOT:        return shift ? '>' : '.';
        case KEY_SLASH:      return shift ? '?' : '/';
        case KEY_SPACE:      return ' ';
        default: return 0;
    }
}

static inline int kci_evdev_to_ascii(const char sym_map[KCI_TCA8418_SYM_MAX],
                                     int is_tca8418, int code, int shift)
{
    if (is_tca8418 && sym_map && code >= 0 && code < KCI_TCA8418_SYM_MAX && sym_map[code] != 0)
        return (unsigned char)sym_map[code];
    return kci_us_qwerty_to_ascii(code, shift);
}

/* Normalize Fn-latched (F4..F8, Help, Del), Sym-latched (TCA8418 keymap1), and WASD/JK/Space keys in menus */
static inline int kci_normalize_menu_key(int code, int is_tca8418)
{
    switch (code) {
        case KEY_F4: return KEY_4;
        case KEY_F5: return KEY_5;
        case KEY_F6: return KEY_6;
        case KEY_F7: return KEY_7;
        case KEY_F8: return KEY_8;
        case KEY_HELP: return KEY_H;
        case KEY_DELETE: return KEY_BACKSPACE;
        case KEY_W:
        case KEY_K:  return KEY_UP;
        case KEY_S:
        case KEY_J:  return KEY_DOWN;
        case KEY_A:  return KEY_LEFT;
        case KEY_D:  return KEY_RIGHT;
        case KEY_KPENTER:
        case KEY_SPACE: return KEY_ENTER;
        default: break;
    }
    if (is_tca8418) {
        switch (code) {
            case 40: return KEY_4;
            case 41: return KEY_5;
            case 43: return KEY_6;
            case 51: return KEY_7;
            case 52: return KEY_8;
            default: break;
        }
    }
    return code;
}

static inline double kci_mono_sec(void)
{
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (double)ts.tv_sec + (double)ts.tv_nsec * 1e-9;
}

#endif /* KCI_UI_H */
