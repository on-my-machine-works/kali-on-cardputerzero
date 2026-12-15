/*
 * kali-cz-initrd-ui.c — Early-boot RAMdisk 320x170 LCD Progress Renderer,
 *                       64-bit Byte-Exact Streamer, Rebooter & Hotkey Poller
 *
 * Subcommands:
 *   kali-cz-initrd-ui --render-loop <status-file> [<log-file>]
 *   kali-cz-initrd-ui --stream-write <dest-path> <skip-bytes> <count-bytes> <status-file> <phase-label>
 *   kali-cz-initrd-ui --stream-read  <src-path>  <offset-bytes> <count-bytes>
 *   kali-cz-initrd-ui --stream-copy  <src-path>  <dest-path> <dest-offset-bytes> <status-file> <phase-label>
 *   kali-cz-initrd-ui --run-e2fsck   <status-file> <pct-start> <pct-end> <phase-label> <subdetail> <dev-path>
 *   kali-cz-initrd-ui --run-resize2fs <status-file> <pct-start> <pct-end> <phase-label> <subdetail> <dev-path> [<new-size>]
 *   kali-cz-initrd-ui --reboot
 *   kali-cz-initrd-ui --check-hotkey <timeout-ms>
 *   kali-cz-initrd-ui --dump-ppm <ppm-out> [<status-file> [<log-file>]]
 */

#include "kci_ui.h"
#include <sys/reboot.h>
#include <sys/wait.h>

static volatile sig_atomic_t g_stop = 0;

static void on_sig(int sig)
{
    (void)sig;
    g_stop = 1;
}

static void wake_backlight(void)
{
    DIR *d = opendir("/sys/class/backlight");
    if (!d) return;
    struct dirent *de;
    while ((de = readdir(d))) {
        if (de->d_name[0] == '.') continue;
        char p[320];
        long max_b = 100;
        snprintf(p, sizeof(p), "/sys/class/backlight/%.64s/bl_power", de->d_name);
        int fd = open(p, O_WRONLY | O_CLOEXEC);
        if (fd >= 0) {
            ssize_t r = write(fd, "0\n", 2);
            (void)r;
            close(fd);
        }
        snprintf(p, sizeof(p), "/sys/class/backlight/%.64s/max_brightness", de->d_name);
        if (kci_read_int_file(p, &max_b) != 0 || max_b <= 0)
            max_b = 100;
        long target = (max_b * 70) / 100;
        if (target < 1) target = max_b;
        snprintf(p, sizeof(p), "/sys/class/backlight/%.64s/brightness", de->d_name);
        fd = open(p, O_WRONLY | O_CLOEXEC);
        if (fd >= 0) {
            char b[32];
            int len = snprintf(b, sizeof(b), "%ld\n", target);
            ssize_t r = write(fd, b, (size_t)len);
            (void)r;
            close(fd);
        }
    }
    closedir(d);
}

struct initrd_status {
    char state[32];
    char mode[32];
    char phase[64];
    char detail[160];
    char subdetail[96];
    char warn[80];
    int pct;
};

static void parse_status_file(const char *path, struct initrd_status *st)
{
    snprintf(st->state, sizeof(st->state), "RUNNING");
    snprintf(st->mode, sizeof(st->mode), "INSTALL");
    snprintf(st->phase, sizeof(st->phase), "Preparing block storage...");
    snprintf(st->detail, sizeof(st->detail), "Mounting RAMdisk tools");
    st->subdetail[0] = '\0';
    st->warn[0] = '\0';
    st->pct = 0;

    if (!path || !*path) return;
    FILE *fp = fopen(path, "r");
    if (!fp) return;

    char line[256];
    while (fgets(line, sizeof(line), fp)) {
        size_t l = strlen(line);
        while (l > 0 && (line[l - 1] == '\n' || line[l - 1] == '\r'))
            line[--l] = '\0';
        char *eq = strchr(line, '=');
        if (!eq) continue;
        *eq = '\0';
        const char *k = line;
        const char *v = eq + 1;
        if (strcmp(k, "STATE") == 0)
            snprintf(st->state, sizeof(st->state), "%.30s", v);
        else if (strcmp(k, "MODE") == 0)
            snprintf(st->mode, sizeof(st->mode), "%.30s", v);
        else if (strcmp(k, "PHASE") == 0)
            snprintf(st->phase, sizeof(st->phase), "%.62s", v);
        else if (strcmp(k, "DETAIL") == 0)
            snprintf(st->detail, sizeof(st->detail), "%.156s", v);
        else if (strcmp(k, "SUBDETAIL") == 0)
            snprintf(st->subdetail, sizeof(st->subdetail), "%.92s", v);
        else if (strcmp(k, "WARN") == 0)
            snprintf(st->warn, sizeof(st->warn), "%.76s", v);
        else if (strcmp(k, "PCT") == 0) {
            st->pct = atoi(v);
            if (st->pct < 0) st->pct = 0;
            if (st->pct > 100) st->pct = 100;
        }
    }
    fclose(fp);
}

static void format_eta_suffix(char *out, size_t out_sz,
                              unsigned long long done_b, unsigned long long tot_b,
                              double dt, double spd_mib)
{
    out[0] = '\0';
    if (dt < 0.8 || spd_mib < 0.1 || tot_b <= done_b)
        return;
    double rem_mib = (double)(tot_b - done_b) / (1024.0 * 1024.0);
    int rem_s = (int)(rem_mib / spd_mib + 0.5);
    if (rem_s >= 60)
        snprintf(out, out_sz, ", ETA %dm%02ds", rem_s / 60, rem_s % 60);
    else if (rem_s >= 1)
        snprintf(out, out_sz, ", ETA %ds", rem_s);
}

static void render_status_frame(const struct initrd_status *st, int anim_tick, int elapsed_sec)
{
    int is_err = (strcmp(st->state, "ERROR") == 0);
    int is_done = (strcmp(st->state, "DONE") == 0);

    fill_rect(0, 0, LCD_W, LCD_H, COL_BG);
    kci_draw_topbar("RAMDISK INSTALLER", st->mode);

    fill_rect(6, 20, LCD_W - 12, 108, COL_PANEL);
    draw_rect(6, 20, LCD_W - 12, 108, is_err ? COL_RED : (is_done ? COL_GREEN : COL_BORDER));

    uint16_t badge_bg = is_err ? COL_RED_DARK : (is_done ? rgb565(14, 58, 38) : COL_SEL_BG);
    uint16_t badge_fg = is_err ? COL_RED : (is_done ? COL_GREEN : COL_CYAN);
    const char *badge_txt = is_err ? "INSTALL ERROR" : (is_done ? "COMPLETE" : "ACTIVE STAGE");
    draw_badge(12, 26, badge_txt, badge_bg, badge_fg, badge_fg);

    if (!is_err && !is_done && (anim_tick >= 0 || elapsed_sec > 0)) {
        char el_buf[24];
        snprintf(el_buf, sizeof(el_buf), "[%c] %02d:%02d",
                 kci_spinner_char(anim_tick), elapsed_sec / 60, elapsed_sec % 60);
        int ex = 12 + kci_badge_width(badge_txt) + 8;
        kci_draw_mono_px(ex, 27, el_buf, 110, COL_DIM);
    }

    kci_draw_big_pct(LCD_W - 12, 25, st->pct, is_err ? COL_RED : (is_done ? COL_GREEN : COL_WHITE));

    kci_draw_bold_px(12, 45, st->phase, LCD_W - 24, COL_WHITE);
    if (is_err) {
        int used = kci_draw_wrapped_font(&KCI_FONT_UI, 12, 62, LCD_W - 24, 3, 13,
                                         st->detail, rgb565(255, 196, 200));
        if (st->subdetail[0] && used < 4)
            kci_draw_ui_px(12, 62 + used * 13 + 3, st->subdetail, LCD_W - 24, COL_DIM);
    } else {
        draw_bar_active(12, 62, LCD_W - 24, 16, st->pct,
                        is_done ? COL_GREEN : COL_TAB_ACT, is_done ? -1 : anim_tick);
        kci_draw_mono_px(12, 84, st->detail, LCD_W - 24, COL_CYAN);
        if (st->subdetail[0])
            kci_draw_ui_px(12, 98, st->subdetail, LCD_W - 24, COL_DIM);
    }

    int has_warn = (!is_err && !is_done && st->warn[0] != '\0');
    fill_rect(6, 131, LCD_W - 12, 17,
              is_err ? COL_RED_DARK : (has_warn ? rgb565(48, 22, 12) : rgb565(34, 26, 12)));
    draw_rect(6, 131, LCD_W - 12, 17,
              is_err ? COL_RED : (has_warn ? COL_ORANGE : COL_YELLOW));
    if (is_err) {
        kci_draw_font_center(&KCI_FONT_UI, LCD_W / 2, 135,
                             "Safe boot restored; rebooting in 8 seconds...", LCD_W - 20, COL_TEXT);
    } else if (is_done) {
        kci_draw_font_center(&KCI_FONT_UI, LCD_W / 2, 135,
                             "Sync complete! Rebooting into Kali Cyberdeck", LCD_W - 20, COL_GREEN);
    } else if (has_warn) {
        kci_draw_font_center(&KCI_FONT_UI, LCD_W / 2, 135,
                             st->warn, LCD_W - 20, COL_ORANGE);
    } else {
        kci_draw_font_center(&KCI_FONT_UI, LCD_W / 2, 135,
                             "DO NOT POWER OFF OR REMOVE MICROSD CARD", LCD_W - 20, COL_YELLOW);
    }

    if (is_done || is_err) {
        kci_draw_softkeys("", "LOG", "", "REBOOT", "", 3);
    } else {
        kci_draw_softkeys("", "LOG", "", "", "", -1);
        /* Passive borderless status text (no button box, border, or key-pointer tick) */
        const char *wtxt = "WORKING";
        int wtw = kci_text_width(&KCI_FONT_MONO, wtxt);
        kci_draw_font_n(&KCI_FONT_MONO, KCI_SOFTKEY_X[2] - wtw / 2, 155,
                        wtxt, strlen(wtxt), COL_DIM);
    }
}

/* Fixed 3.7 KiB zero-malloc circular log ring + 16 KiB tmpfs file cap for 512 MB RAMdisk safety */
#define KCI_INITRD_LOG_CAP    64
#define KCI_INITRD_LOG_VIEW    9
#define KCI_INITRD_LOG_COLS   50
#define KCI_LOG_FILE_MAX_B  16384
#define KCI_LOG_FILE_KEEP_B  4096

enum initrd_log_kind {
    ILOG_INFO = 0,
    ILOG_STAGE = 1,
    ILOG_OK = 2,
    ILOG_WARN = 3,
    ILOG_ERR = 4
};

struct initrd_log_ring {
    char rows[KCI_INITRD_LOG_CAP][54];
    uint8_t kinds[KCI_INITRD_LOG_CAP];
    int head;
    int count;
    int scroll;
    char part[192];
    size_t part_len;
    off_t file_off;
};

static int str_has_ci(const char *hay, const char *needle)
{
    if (!hay || !needle || !*needle) return 0;
    size_t nlen = strlen(needle);
    for (const char *p = hay; *p; p++) {
        size_t i = 0;
        while (i < nlen && p[i] &&
               tolower((unsigned char)p[i]) == tolower((unsigned char)needle[i]))
            i++;
        if (i == nlen)
            return 1;
    }
    return 0;
}

static void initrd_log_push_raw_row(struct initrd_log_ring *lr, const char *row,
                                    enum initrd_log_kind kind, int follow_tail)
{
    int slot;
    if (lr->count < KCI_INITRD_LOG_CAP) {
        slot = (lr->head + lr->count) % KCI_INITRD_LOG_CAP;
        lr->count++;
    } else {
        slot = lr->head;
        lr->head = (lr->head + 1) % KCI_INITRD_LOG_CAP;
        if (!follow_tail && lr->scroll > 0)
            lr->scroll--;
    }
    snprintf(lr->rows[slot], sizeof(lr->rows[slot]), "%s", row);
    lr->kinds[slot] = (uint8_t)kind;
}

static void initrd_log_push_line(struct initrd_log_ring *lr, const char *raw)
{
    if (!lr || !raw || !*raw) return;

    char clean[192];
    size_t j = 0;
    int prev_sp = 1;
    for (size_t i = 0; raw[i] && j + 1 < sizeof(clean); i++) {
        unsigned char c = (unsigned char)raw[i];
        /* Convert UTF-8 en/em-dash (E2 80 93 / E2 80 94) to ASCII '-' */
        if (c == 0xE2 && (unsigned char)raw[i + 1] == 0x80 &&
            ((unsigned char)raw[i + 2] == 0x93 || (unsigned char)raw[i + 2] == 0x94)) {
            clean[j++] = '-';
            prev_sp = 0;
            i += 2;
            continue;
        }
        if (c == '\t' || c == ' ') {
            if (!prev_sp) {
                clean[j++] = ' ';
                prev_sp = 1;
            }
        } else if (c >= 32 && c <= 126) {
            clean[j++] = (char)c;
            prev_sp = 0;
        }
    }
    while (j > 0 && clean[j - 1] == ' ')
        j--;
    clean[j] = '\0';
    if (!clean[0]) return;

    const char *msg = clean;
    char stage_buf[192];
    enum initrd_log_kind kind = ILOG_INFO;

    if (strncmp(msg, "[INFO] ", 7) == 0) {
        msg += 7;
        kind = ILOG_INFO;
    } else if (msg[0] == '[') {
        const char *rb = strstr(msg, "%]");
        if (rb && (rb - msg) < 28) {
            const char *d = rb;
            while (d > msg + 1 && isdigit((unsigned char)d[-1]))
                d--;
            if (d < rb) {
                const char *rest = rb + 2;
                while (*rest == ' ') rest++;
                snprintf(stage_buf, sizeof(stage_buf), "[%.*s%%] %s",
                         (int)(rb - d), d, rest);
                msg = stage_buf;
            }
            if (strncmp(msg, "[100%]", 6) == 0)
                kind = ILOG_OK;
            else if (str_has_ci(msg, "aborted") || str_has_ci(msg, "error"))
                kind = ILOG_ERR;
            else
                kind = ILOG_STAGE;
        }
    } else if (str_has_ci(msg, "error") || str_has_ci(msg, "fail") ||
               str_has_ci(msg, "mismatch") || str_has_ci(msg, "invalid") ||
               str_has_ci(msg, "abort")) {
        kind = ILOG_ERR;
    } else if (str_has_ci(msg, "warn")) {
        kind = ILOG_WARN;
    }

    int old_max = (lr->count > KCI_INITRD_LOG_VIEW) ? (lr->count - KCI_INITRD_LOG_VIEW) : 0;
    int follow_tail = (lr->scroll >= old_max);

    const char *p = msg;
    int first = 1;
    while (*p) {
        while (*p == ' ') p++;
        if (!*p) break;
        int limit = first ? KCI_INITRD_LOG_COLS : (KCI_INITRD_LOG_COLS - 2);
        int len = (int)strlen(p);
        int take = len;
        if (take > limit) {
            take = limit;
            for (int k = limit; k > 22; k--) {
                if (p[k] == ' ' || p[k - 1] == '/' || p[k - 1] == ',') {
                    take = k;
                    break;
                }
            }
        }
        char row[56];
        if (first) {
            memcpy(row, p, (size_t)take);
            row[take] = '\0';
        } else {
            row[0] = ' ';
            row[1] = ' ';
            memcpy(row + 2, p, (size_t)take);
            row[take + 2] = '\0';
        }
        initrd_log_push_raw_row(lr, row, kind, follow_tail);
        p += take;
        first = 0;
    }

    if (follow_tail)
        lr->scroll = (lr->count > KCI_INITRD_LOG_VIEW) ? (lr->count - KCI_INITRD_LOG_VIEW) : 0;
}

static void poll_log_file(struct initrd_log_ring *lr, const char *log_path, int allow_compact)
{
    if (!lr || !log_path || !*log_path) return;

    int rw = 0;
    int fd = -1;
    if (allow_compact) {
        fd = open(log_path, O_RDWR | O_CLOEXEC);
        if (fd >= 0) rw = 1;
    }
    if (fd < 0)
        fd = open(log_path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return;

    struct stat st;
    if (fstat(fd, &st) != 0 || st.st_size <= 0) {
        if (st.st_size == 0) {
            lr->file_off = 0;
            lr->part_len = 0;
        }
        close(fd);
        return;
    }

    if (st.st_size < lr->file_off) {
        lr->file_off = 0;
        lr->part_len = 0;
    }

    /* If a noisy subprocess bursts >16 KiB at once, jump to tail 8 KiB in O(1) */
    int skip_partial = 0;
    if (st.st_size - lr->file_off > KCI_LOG_FILE_MAX_B) {
        lr->file_off = st.st_size - (KCI_LOG_FILE_KEEP_B * 2);
        lr->part_len = 0;
        skip_partial = 1;
    }

    if (st.st_size > lr->file_off && lseek(fd, lr->file_off, SEEK_SET) != (off_t)-1) {
        char buf[512];
        ssize_t n;
        while ((n = read(fd, buf, sizeof(buf))) > 0) {
            lr->file_off += (off_t)n;
            for (ssize_t i = 0; i < n; i++) {
                char ch = buf[i];
                if (skip_partial) {
                    if (ch == '\n') skip_partial = 0;
                    continue;
                }
                if (ch == '\n' || ch == '\r') {
                    if (lr->part_len > 0) {
                        lr->part[lr->part_len] = '\0';
                        initrd_log_push_line(lr, lr->part);
                        lr->part_len = 0;
                    }
                } else if (lr->part_len + 1 < sizeof(lr->part)) {
                    lr->part[lr->part_len++] = ch;
                }
            }
        }
    }

    /* Strictly bound /run tmpfs log size to <= 16 KiB (compacts back to 4 KiB) */
    if (rw && lr->file_off > KCI_LOG_FILE_MAX_B) {
        char keep[KCI_LOG_FILE_KEEP_B];
        off_t tail_pos = lr->file_off - KCI_LOG_FILE_KEEP_B;
        ssize_t kn = pread(fd, keep, sizeof(keep), tail_pos);
        if (kn > 0) {
            ssize_t nl = 0;
            while (nl < kn - 1 && keep[nl] != '\n')
                nl++;
            if (keep[nl] == '\n')
                nl++;
            size_t rem = (size_t)(kn - nl);
            if (pwrite(fd, keep + nl, rem, 0) == (ssize_t)rem &&
                ftruncate(fd, (off_t)rem) == 0) {
                lr->file_off = (off_t)rem;
            }
        }
    }

    close(fd);
}

static void scroll_initrd_log(struct initrd_log_ring *lr, int delta)
{
    int max_sc = (lr->count > KCI_INITRD_LOG_VIEW) ? (lr->count - KCI_INITRD_LOG_VIEW) : 0;
    lr->scroll += delta;
    if (lr->scroll < 0) lr->scroll = 0;
    if (lr->scroll > max_sc) lr->scroll = max_sc;
}

static void render_log_frame(const struct initrd_status *st, const struct initrd_log_ring *lr,
                             int anim_tick, int elapsed_sec)
{
    int is_err = (strcmp(st->state, "ERROR") == 0);
    int is_done = (strcmp(st->state, "DONE") == 0);
    int has_warn = (!is_err && !is_done && st->warn[0] != '\0');

    fill_rect(0, 0, LCD_W, LCD_H, COL_BG);

    int max_sc = (lr->count > KCI_INITRD_LOG_VIEW) ? (lr->count - KCI_INITRD_LOG_VIEW) : 0;
    int start = lr->scroll;
    if (start < 0) start = 0;
    if (start > max_sc) start = max_sc;
    int vis = lr->count - start;
    if (vis > KCI_INITRD_LOG_VIEW) vis = KCI_INITRD_LOG_VIEW;

    char sub[48];
    if (lr->count > 0)
        snprintf(sub, sizeof(sub), "%d%% | %d-%d/%d", st->pct, start + 1, start + vis, lr->count);
    else
        snprintf(sub, sizeof(sub), "%d%% | LIVE", st->pct);
    kci_draw_topbar("RAMDISK LOG", sub);

    /* Compact 14px live stage & progress strip so % and elapsed remain visible */
    fill_rect(4, 18, LCD_W - 8, 14, is_err ? COL_RED_DARK : COL_PANEL);
    int pw = ((LCD_W - 10) * st->pct) / 100;
    if (pw > 0)
        fill_rect(5, 30, pw, 1, is_err ? COL_RED : (is_done ? COL_GREEN : COL_TAB_ACT));
    draw_rect(4, 18, LCD_W - 8, 14,
              is_err ? COL_RED : (is_done ? COL_GREEN : (has_warn ? COL_ORANGE : COL_BORDER)));

    char lead[20];
    uint16_t lead_col;
    if (is_err) {
        snprintf(lead, sizeof(lead), "ERR");
        lead_col = COL_RED;
    } else if (is_done) {
        snprintf(lead, sizeof(lead), "100%%");
        lead_col = COL_GREEN;
    } else {
        snprintf(lead, sizeof(lead), "%c %d%%", kci_spinner_char(anim_tick), st->pct);
        lead_col = has_warn ? COL_ORANGE : COL_CYAN;
    }
    int lw = kci_draw_mono_px(8, 19, lead, 64, lead_col);
    kci_draw_font_n(&KCI_FONT_MONO, 8 + lw + 4, 19, "|", 1, COL_BORDER);

    int right_edge = LCD_W - 8;
    if (elapsed_sec > 0 || anim_tick >= 0) {
        char el_s[16];
        snprintf(el_s, sizeof(el_s), "%02d:%02d", elapsed_sec / 60, elapsed_sec % 60);
        int ew = kci_text_width(&KCI_FONT_MONO, el_s);
        right_edge = LCD_W - 8 - ew - 6;
        kci_draw_font_n(&KCI_FONT_MONO, LCD_W - 8 - ew, 19, el_s, strlen(el_s), COL_DIM);
    }
    int mx = 8 + lw + 12;
    const char *live_txt = st->detail[0] ? st->detail : st->phase;
    if (right_edge > mx + 16)
        kci_draw_mono_px(mx, 19, live_txt, right_edge - mx, is_err ? COL_WHITE : COL_TEXT);

    /* 9-row scrollable ProFont11 monospace log viewport */
    fill_rect(4, 33, LCD_W - 8, 117, COL_PANEL);
    draw_rect(4, 33, LCD_W - 8, 117, COL_BORDER);

    if (lr->count == 0) {
        kci_draw_ui_px(10, 42, "Waiting for RAMdisk engine log output...", LCD_W - 20, COL_DIM);
    } else {
        for (int i = 0; i < vis; i++) {
            int slot = (lr->head + start + i) % KCI_INITRD_LOG_CAP;
            uint16_t col = COL_TEXT;
            switch ((enum initrd_log_kind)lr->kinds[slot]) {
                case ILOG_STAGE: col = COL_CYAN;   break;
                case ILOG_OK:    col = COL_GREEN;  break;
                case ILOG_WARN:  col = COL_YELLOW; break;
                case ILOG_ERR:   col = COL_RED;    break;
                default:         col = COL_TEXT;   break;
            }
            kci_draw_mono_px(9, 36 + i * 12, lr->rows[slot], LCD_W - 20, col);
        }
        if (lr->count > KCI_INITRD_LOG_VIEW) {
            int track_y = 36, track_h = 109;
            fill_rect(LCD_W - 8, track_y, 2, track_h, COL_BAR_BG);
            int thumb_h = (track_h * KCI_INITRD_LOG_VIEW) / lr->count;
            if (thumb_h < 10) thumb_h = 10;
            int thumb_y = track_y + ((track_h - thumb_h) * start) / (max_sc > 0 ? max_sc : 1);
            fill_rect(LCD_W - 8, thumb_y, 2, thumb_h, COL_CYAN);
        }
    }

    const char *act_lbl = (is_done || is_err) ? "REBOOT" : "";
    int act_slot = (is_done || is_err) ? 3 : 0;
    if (lr->count > KCI_INITRD_LOG_VIEW)
        kci_draw_softkeys("BACK", "UP", "DOWN", act_lbl, "", act_slot);
    else
        kci_draw_softkeys("BACK", "", "", act_lbl, "", act_slot);
}

static void write_status_atomic_warn(const char *status_path, const char *mode,
                                     const char *phase, int pct,
                                     const char *detail, const char *subdetail,
                                     const char *warn)
{
    if (!status_path || !*status_path) return;
    char tmp[320];
    snprintf(tmp, sizeof(tmp), "%s.tmp", status_path);
    FILE *fp = fopen(tmp, "w");
    if (!fp) return;
    fprintf(fp, "STATE=RUNNING\nMODE=%s\nPHASE=%s\nPCT=%d\nDETAIL=%s\nSUBDETAIL=%s\n",
            mode ? mode : "INSTALL",
            phase ? phase : "Working...",
            pct,
            detail ? detail : "",
            subdetail ? subdetail : "");
    if (warn && *warn)
        fprintf(fp, "WARN=%s\n", warn);
    fclose(fp);
    rename(tmp, status_path);
}

static void write_status_atomic(const char *status_path, const char *mode,
                                const char *phase, int pct,
                                const char *detail, const char *subdetail)
{
    write_status_atomic_warn(status_path, mode, phase, pct, detail, subdetail, NULL);
}

static int cmd_stream_write(const char *dest_path, unsigned long long skip_bytes,
                            unsigned long long count_bytes, const char *status_path,
                            const char *phase_label)
{
    /* 4 MiB AU-aligned write buffer eliminates microSD FTL write amplification */
    const size_t chunk_sz = 4 * 1024 * 1024;
    uint8_t *buf = (uint8_t *)malloc(chunk_sz);
    if (!buf) { perror("malloc"); return 1; }

    int out_fd = open(dest_path, O_WRONLY | O_CREAT, 0600);
    if (out_fd < 0) { perror("open dest"); free(buf); return 1; }

    const char *mode_env = getenv("KCI_MODE_LABEL");
    const char *mode_lbl = (mode_env && *mode_env) ? mode_env : "INSTALL";

    unsigned long long skipped = 0;
    while (skipped < skip_bytes) {
        size_t want = chunk_sz;
        if (skip_bytes - skipped < want)
            want = (size_t)(skip_bytes - skipped);
        ssize_t n = read(STDIN_FILENO, buf, want);
        if (n < 0) {
            if (errno == EINTR) continue;
            perror("read skip");
            close(out_fd); free(buf); return 1;
        }
        if (n == 0) {
            fprintf(stderr, "EOF while skipping %llu bytes (got %llu)\n", skip_bytes, skipped);
            close(out_fd); free(buf); return 1;
        }
        skipped += (unsigned long long)n;
    }

    unsigned long long written = 0;
    unsigned long long last_report = 0;
    int next_log_ms = 25;
    double t0 = kci_mono_sec();
    double last_log_t = t0;

    while (count_bytes == 0 || written < count_bytes) {
        size_t want = chunk_sz;
        if (count_bytes > 0 && count_bytes - written < want)
            want = (size_t)(count_bytes - written);
        /* Coalesce pipe reads into full 4 MiB SD-AU blocks before writing to MMC */
        size_t fill = 0;
        while (fill < want) {
            ssize_t n = read(STDIN_FILENO, buf + fill, want - fill);
            if (n < 0) {
                if (errno == EINTR) continue;
                perror("read stream");
                close(out_fd); free(buf); return 1;
            }
            if (n == 0) break;
            fill += (size_t)n;
        }
        if (fill == 0) {
            if (count_bytes > 0 && written < count_bytes) {
                fprintf(stderr, "Unexpected EOF at %llu / %llu bytes\n", written, count_bytes);
                close(out_fd); free(buf); return 1;
            }
            break;
        }

        size_t off = 0;
        while (off < fill) {
            ssize_t w = write(out_fd, buf + off, fill - off);
            if (w < 0) {
                if (errno == EINTR) continue;
                perror("write dest");
                close(out_fd); free(buf); return 1;
            }
            off += (size_t)w;
        }
        written += (unsigned long long)fill;

        if (written - last_report >= (8ULL * 1024ULL * 1024ULL) ||
            (count_bytes > 0 && written == count_bytes)) {
            last_report = written;
            double dt = kci_mono_sec() - t0;
            double mib = (double)written / (1024.0 * 1024.0);
            double spd = (dt > 0.05) ? (mib / dt) : 0.0;
            int pct = 50;
            char detail[80], sub[64], eta[24];
            if (count_bytes > 0) {
                double tot_mib = (double)count_bytes / (1024.0 * 1024.0);
                /* Map stream progress smoothly across 40%..92% of overall job */
                pct = 40 + (int)((written * 52ULL) / count_bytes);
                format_eta_suffix(eta, sizeof(eta), written, count_bytes, dt, spd);
                snprintf(detail, sizeof(detail), "%.0f / %.0f MiB (%.1f MiB/s%s)",
                         mib, tot_mib, spd, eta);
            } else {
                snprintf(detail, sizeof(detail), "%.0f MiB written (%.1f MiB/s)", mib, spd);
            }
            snprintf(sub, sizeof(sub), "Target: %.40s", dest_path);
            write_status_atomic(status_path, mode_lbl, phase_label, pct, detail, sub);

            if (count_bytes > 0 && status_path && *status_path && written < count_bytes) {
                unsigned long long pct_raw = (written * 100ULL) / count_bytes;
                if (pct_raw >= (unsigned long long)next_log_ms) {
                    while (next_log_ms <= 75 && pct_raw >= (unsigned long long)next_log_ms)
                        next_log_ms += 25;
                    double now_t = kci_mono_sec();
                    if (now_t - last_log_t >= 1.5) {
                        fprintf(stderr, "[INFO] Write: %s\n", detail);
                        last_log_t = now_t;
                    }
                }
            }
        }
    }

    if (fsync(out_fd) != 0 && errno != EINVAL) {
        perror("fsync dest");
        close(out_fd); free(buf); return 1;
    }
    {
        double dt_end = kci_mono_sec() - t0;
        double mib_end = (double)written / (1024.0 * 1024.0);
        double spd_end = (dt_end > 0.05) ? (mib_end / dt_end) : 0.0;
        if (mib_end > 0.0 && mib_end < 1.0)
            fprintf(stderr, "[INFO] Synced %.2f MiB -> %s (%.1fs, %.1f MiB/s)\n",
                    mib_end, dest_path, dt_end, spd_end);
        else
            fprintf(stderr, "[INFO] Synced %.0f MiB -> %s (%.1fs, %.1f MiB/s)\n",
                    mib_end, dest_path, dt_end, spd_end);
    }
    close(out_fd);
    free(buf);
    return 0;
}

static int cmd_stream_read(const char *src_path, unsigned long long offset_bytes,
                           unsigned long long count_bytes)
{
    signal(SIGPIPE, SIG_IGN);
    /* 32 MiB sequential burst buffer prevents back-and-forth SD FTL seeking */
    const size_t chunk_sz = 32 * 1024 * 1024;
    uint8_t *buf = (uint8_t *)malloc(chunk_sz);
    if (!buf) { perror("malloc"); return 1; }

    int in_fd = open(src_path, O_RDONLY);
    if (in_fd < 0) { perror("open src"); free(buf); return 1; }

    if (lseek(in_fd, (off_t)offset_bytes, SEEK_SET) == (off_t)-1) {
        perror("lseek src");
        close(in_fd); free(buf); return 1;
    }

    unsigned long long sent = 0;
    while (sent < count_bytes) {
        size_t want = chunk_sz;
        if (count_bytes - sent < want)
            want = (size_t)(count_bytes - sent);
        ssize_t n = read(in_fd, buf, want);
        if (n < 0) {
            if (errno == EINTR) continue;
            perror("read src");
            close(in_fd); free(buf); return 1;
        }
        if (n == 0) {
            fprintf(stderr, "Unexpected EOF in --stream-read at %llu / %llu\n", sent, count_bytes);
            close(in_fd); free(buf); return 1;
        }
        size_t off = 0;
        while (off < (size_t)n) {
            ssize_t w = write(STDOUT_FILENO, buf + off, (size_t)n - off);
            if (w < 0) {
                if (errno == EINTR) continue;
                if (errno == EPIPE) {
                    close(in_fd); free(buf); return 0;
                }
                perror("write stdout");
                close(in_fd); free(buf); return 1;
            }
            off += (size_t)w;
        }
        sent += (unsigned long long)n;
    }

    close(in_fd);
    free(buf);
    return 0;
}

static int cmd_stream_copy(const char *src_path, const char *dest_path,
                           unsigned long long dest_offset_bytes,
                           const char *status_path, const char *phase_label)
{
    /* 32 MiB burst read/write cuts single-SD-bus staging seeks by 32x */
    const size_t chunk_sz = 32 * 1024 * 1024;
    uint8_t *buf = (uint8_t *)malloc(chunk_sz);
    if (!buf) { perror("malloc"); return 1; }

    int in_fd = open(src_path, O_RDONLY);
    if (in_fd < 0) { perror("open src"); free(buf); return 1; }

    struct stat st_in;
    unsigned long long total_bytes = 0;
    if (fstat(in_fd, &st_in) == 0 && st_in.st_size > 0)
        total_bytes = (unsigned long long)st_in.st_size;

    int out_fd = open(dest_path, O_WRONLY);
    if (out_fd < 0) { perror("open dest"); close(in_fd); free(buf); return 1; }

    if (lseek(out_fd, (off_t)dest_offset_bytes, SEEK_SET) == (off_t)-1) {
        perror("lseek dest");
        close(in_fd); close(out_fd); free(buf); return 1;
    }

    const char *mode_env = getenv("KCI_MODE_LABEL");
    const char *mode_lbl = (mode_env && *mode_env) ? mode_env : "FULL REPLACE";

    unsigned long long copied = 0, last_report = 0;
    int next_log_ms = 25;
    double t0 = kci_mono_sec();
    double last_log_t = t0;

    if (total_bytes > 0) {
        double tot_m = (double)total_bytes / (1024.0 * 1024.0);
        if (tot_m < 1.0)
            fprintf(stderr, "[INFO] Stage: %.2f MiB -> %s @ %llu MiB\n",
                    tot_m, dest_path, dest_offset_bytes / (1024ULL * 1024ULL));
        else
            fprintf(stderr, "[INFO] Stage: %.0f MiB -> %s @ %llu MiB\n",
                    tot_m, dest_path, dest_offset_bytes / (1024ULL * 1024ULL));
    }

    for (;;) {
        ssize_t n = read(in_fd, buf, chunk_sz);
        if (n < 0) {
            if (errno == EINTR) continue;
            perror("read src");
            close(in_fd); close(out_fd); free(buf); return 1;
        }
        if (n == 0) break;

        size_t off = 0;
        while (off < (size_t)n) {
            ssize_t w = write(out_fd, buf + off, (size_t)n - off);
            if (w < 0) {
                if (errno == EINTR) continue;
                perror("write dest");
                close(in_fd); close(out_fd); free(buf); return 1;
            }
            off += (size_t)w;
        }
        copied += (unsigned long long)n;

        if (copied - last_report >= (8ULL * 1024ULL * 1024ULL) ||
            (total_bytes > 0 && copied == total_bytes)) {
            last_report = copied;
            double dt = kci_mono_sec() - t0;
            double mib = (double)copied / (1024.0 * 1024.0);
            double spd = (dt > 0.05) ? (mib / dt) : 0.0;
            int pct = 20;
            char detail[80], sub[64], eta[24];
            if (total_bytes > 0) {
                double tot_mib = (double)total_bytes / (1024.0 * 1024.0);
                pct = 18 + (int)((copied * 17ULL) / total_bytes); /* 18%..35% */
                format_eta_suffix(eta, sizeof(eta), copied, total_bytes, dt, spd);
                snprintf(detail, sizeof(detail), "%.0f / %.0f MiB (%.1f MiB/s%s)",
                         mib, tot_mib, spd, eta);
            } else {
                snprintf(detail, sizeof(detail), "%.0f MiB staged (%.1f MiB/s)", mib, spd);
            }
            snprintf(sub, sizeof(sub), "Tail offset: %llu MiB",
                     dest_offset_bytes / (1024ULL * 1024ULL));
            write_status_atomic(status_path, mode_lbl, phase_label, pct, detail, sub);

            if (total_bytes > 0 && copied < total_bytes) {
                unsigned long long pct_raw = (copied * 100ULL) / total_bytes;
                if (pct_raw >= (unsigned long long)next_log_ms) {
                    while (next_log_ms <= 75 && pct_raw >= (unsigned long long)next_log_ms)
                        next_log_ms += 25;
                    double now_t = kci_mono_sec();
                    if (now_t - last_log_t >= 1.5) {
                        fprintf(stderr, "[INFO] Stage: %s\n", detail);
                        last_log_t = now_t;
                    }
                }
            }
        }
    }

    if (fsync(out_fd) != 0 && errno != EINVAL) {
        perror("fsync dest");
        close(in_fd); close(out_fd); free(buf); return 1;
    }
    {
        double dt_end = kci_mono_sec() - t0;
        double mib_end = (double)copied / (1024.0 * 1024.0);
        double spd_end = (dt_end > 0.05) ? (mib_end / dt_end) : 0.0;
        if (mib_end > 0.0 && mib_end < 1.0)
            fprintf(stderr, "[INFO] Staged %.2f MiB in %.1fs (%.1f MiB/s)\n",
                    mib_end, dt_end, spd_end);
        else
            fprintf(stderr, "[INFO] Staged %.0f MiB in %.1fs (%.1f MiB/s)\n",
                    mib_end, dt_end, spd_end);
    }
    close(in_fd);
    close(out_fd);
    free(buf);
    return 0;
}

static int append_err_buf(char *ebuf, size_t *elen, size_t ecap, int fd)
{
    char tmp[512];
    ssize_t n = read(fd, tmp, sizeof(tmp));
    if (n < 0)
        return (errno == EINTR) ? 1 : 0;
    if (n == 0)
        return 0;
    if (*elen + 1 < ecap) {
        size_t copy_n = (size_t)n;
        if (*elen + copy_n >= ecap)
            copy_n = ecap - 1 - *elen;
        memcpy(ebuf + *elen, tmp, copy_n);
        *elen += copy_n;
        ebuf[*elen] = '\0';
    }
    return 1;
}

static void flush_err_buf(const char *ebuf, size_t elen)
{
    size_t off = 0;
    while (off < elen) {
        ssize_t w = write(STDERR_FILENO, ebuf + off, elen - off);
        if (w < 0) {
            if (errno == EINTR) continue;
            break;
        }
        off += (size_t)w;
    }
}

static void format_rem_eta(char *out, size_t out_sz, int rem_s)
{
    out[0] = '\0';
    if (rem_s >= 60)
        snprintf(out, out_sz, ", ETA %dm%02ds", rem_s / 60, rem_s % 60);
    else if (rem_s >= 1)
        snprintf(out, out_sz, ", ETA %ds", rem_s);
}

/* Spawn e2fsck -fy -C <pipe_fd> <dev> and stream live pass/inode progress to LCD */
static int cmd_run_e2fsck(const char *status_path, int pct_start, int pct_end,
                          const char *phase_label, const char *subdetail,
                          const char *dev_path)
{
    int prog_pipe[2] = { -1, -1 };
    int out_pipe[2] = { -1, -1 };
    int err_pipe[2] = { -1, -1 };
    if (pipe(prog_pipe) != 0 || pipe(out_pipe) != 0 || pipe(err_pipe) != 0) {
        if (prog_pipe[0] >= 0) { close(prog_pipe[0]); close(prog_pipe[1]); }
        if (out_pipe[0] >= 0) { close(out_pipe[0]); close(out_pipe[1]); }
        perror("pipe e2fsck");
        return 8;
    }

    const char *mode_env = getenv("KCI_MODE_LABEL");
    const char *mode_lbl = (mode_env && *mode_env) ? mode_env : "INSTALL";
    if (pct_end < pct_start) pct_end = pct_start;

    write_status_atomic(status_path, mode_lbl, phase_label, pct_start,
                        "Pass 1: Checking inodes & blocks...", subdetail);
    fprintf(stderr, "[INFO] e2fsck -fy %s\n", dev_path);

    pid_t pid = fork();
    if (pid < 0) {
        perror("fork e2fsck");
        close(prog_pipe[0]); close(prog_pipe[1]);
        close(out_pipe[0]); close(out_pipe[1]);
        close(err_pipe[0]); close(err_pipe[1]);
        return 8;
    }
    if (pid == 0) {
        close(prog_pipe[0]);
        close(out_pipe[0]);
        close(err_pipe[0]);
        int devnull = open("/dev/null", O_RDONLY);
        if (devnull >= 0) {
            dup2(devnull, STDIN_FILENO);
            close(devnull);
        }
        dup2(out_pipe[1], STDOUT_FILENO);
        dup2(err_pipe[1], STDERR_FILENO);
        if (out_pipe[1] != STDOUT_FILENO)
            close(out_pipe[1]);
        if (err_pipe[1] != STDERR_FILENO)
            close(err_pipe[1]);

        /* Ensure prog_pipe[1] stays open across exec for -C <fd> */
        int fl = fcntl(prog_pipe[1], F_GETFD, 0);
        if (fl >= 0)
            (void)fcntl(prog_pipe[1], F_SETFD, fl & ~FD_CLOEXEC);
        char fd_arg[16];
        snprintf(fd_arg, sizeof(fd_arg), "%d", prog_pipe[1]);
        execlp("e2fsck", "e2fsck", "-fy", "-C", fd_arg, dev_path, (char *)NULL);
        perror("exec e2fsck");
        _exit(127);
    }

    close(prog_pipe[1]);
    close(out_pipe[1]);
    close(err_pipe[1]);

    static const int pass_weights[6] = { 0, 70, 90, 92, 95, 100 };
    static const char *pass_names[6] = {
        "Checking filesystem",
        "Pass 1: Inodes & blocks",
        "Pass 2: Directory structure",
        "Pass 3: Connectivity",
        "Pass 4: Reference counts",
        "Pass 5: Group summary"
    };

    char lbuf[256];
    size_t llen = 0;
    char out_lbuf[192];
    size_t out_llen = 0;
    int repair_logged = 0;
    char err_acc[2048];
    size_t err_len = 0;
    err_acc[0] = '\0';
    int best_pct = pct_start;
    double t0 = kci_mono_sec();
    double last_emit = 0.0;
    int prog_open = 1, out_open = 1, err_open = 1;

    while (prog_open || out_open || err_open) {
        struct pollfd pfds[3];
        int np = 0, prog_idx = -1, out_idx = -1, err_idx = -1;
        if (prog_open) {
            prog_idx = np;
            pfds[np].fd = prog_pipe[0];
            pfds[np].events = POLLIN;
            pfds[np].revents = 0;
            np++;
        }
        if (out_open) {
            out_idx = np;
            pfds[np].fd = out_pipe[0];
            pfds[np].events = POLLIN;
            pfds[np].revents = 0;
            np++;
        }
        if (err_open) {
            err_idx = np;
            pfds[np].fd = err_pipe[0];
            pfds[np].events = POLLIN;
            pfds[np].revents = 0;
            np++;
        }
        int r = poll(pfds, (nfds_t)np, 250);
        if (r < 0) {
            if (errno == EINTR) continue;
            break;
        }
        if (err_idx >= 0 && (pfds[err_idx].revents & (POLLIN | POLLHUP))) {
            if (!append_err_buf(err_acc, &err_len, sizeof(err_acc), err_pipe[0]))
                err_open = 0;
        }
        if (out_idx >= 0 && (pfds[out_idx].revents & (POLLIN | POLLHUP))) {
            char obuf[256];
            ssize_t on = read(out_pipe[0], obuf, sizeof(obuf));
            if (on <= 0) {
                if (on == 0 || errno != EINTR)
                    out_open = 0;
            } else {
                for (ssize_t i = 0; i < on; i++) {
                    char ch = obuf[i];
                    if (ch == '\n' || ch == '\r') {
                        if (out_llen > 0) {
                            out_lbuf[out_llen] = '\0';
                            if (strncmp(out_lbuf, "Pass ", 5) == 0) {
                                /* Pass transitions are tracked live in the status bar */
                            } else if (strstr(out_lbuf, "files") && strstr(out_lbuf, "blocks")) {
                                fprintf(stderr, "[INFO] %s\n", out_lbuf);
                            } else if (repair_logged < 6) {
                                fprintf(stderr, "[INFO] e2fsck: %s\n", out_lbuf);
                                repair_logged++;
                                if (repair_logged == 6)
                                    fprintf(stderr, "[INFO] e2fsck: (further fix lines condensed)\n");
                            }
                            out_llen = 0;
                        }
                    } else if (out_llen + 1 < sizeof(out_lbuf)) {
                        out_lbuf[out_llen++] = ch;
                    }
                }
            }
        }
        if (prog_idx >= 0 && (pfds[prog_idx].revents & (POLLIN | POLLHUP))) {
            char cbuf[256];
            ssize_t cn = read(prog_pipe[0], cbuf, sizeof(cbuf));
            if (cn <= 0) {
                if (cn == 0 || errno != EINTR)
                    prog_open = 0;
            } else {
                for (ssize_t i = 0; i < cn; i++) {
                    char ch = cbuf[i];
                    if (ch == '\n' || ch == '\r') {
                        if (llen > 0) {
                            lbuf[llen] = '\0';
                            int pass = 0;
                            unsigned long cur = 0, mx = 0;
                            if (sscanf(lbuf, "%d %lu %lu", &pass, &cur, &mx) == 3 &&
                                pass >= 1 && pass <= 5 && mx > 0) {
                                if (cur > mx) cur = mx;
                                double base = (double)pass_weights[pass - 1];
                                double span = (double)(pass_weights[pass] - pass_weights[pass - 1]);
                                double overall = (base + span * ((double)cur / (double)mx)) / 100.0;
                                int sub_pct = (int)(overall * 100.0 + 0.5);
                                if (sub_pct > 100) sub_pct = 100;
                                int mapped = pct_start + (int)((double)(pct_end - pct_start) * overall + 0.5);
                                if (mapped > best_pct) best_pct = mapped;
                                double now = kci_mono_sec();
                                if (now - last_emit >= 0.12 || (pass == 5 && cur == mx)) {
                                    last_emit = now;
                                    char eta[24] = "";
                                    double dt = now - t0;
                                    if (dt >= 1.5 && overall >= 0.03 && overall < 0.995) {
                                        int rem_s = (int)(dt * (1.0 - overall) / overall + 0.5);
                                        format_rem_eta(eta, sizeof(eta), rem_s);
                                    }
                                    char detail[128];
                                    snprintf(detail, sizeof(detail), "%s (%d%%%s)",
                                             pass_names[pass], sub_pct, eta);
                                    write_status_atomic(status_path, mode_lbl, phase_label,
                                                        best_pct, detail, subdetail);
                                }
                            }
                            llen = 0;
                        }
                    } else if (llen + 1 < sizeof(lbuf)) {
                        lbuf[llen++] = ch;
                    }
                }
            }
        }
    }

    close(prog_pipe[0]);
    close(out_pipe[0]);
    close(err_pipe[0]);

    int wst = 0;
    while (waitpid(pid, &wst, 0) < 0) {
        if (errno != EINTR) return 8;
    }
    int rc = 8;
    if (WIFEXITED(wst))
        rc = WEXITSTATUS(wst);
    else if (WIFSIGNALED(wst))
        rc = 128 + WTERMSIG(wst);
    if (rc > 2 && err_len > 0)
        flush_err_buf(err_acc, err_len);
    return rc;
}

/* Spawn resize2fs -p <dev> [new_size] and parse unbuffered byte-level 'X' bar ticks */
static int cmd_run_resize2fs(const char *status_path, int pct_start, int pct_end,
                             const char *phase_label, const char *subdetail,
                             const char *dev_path, const char *new_size_opt)
{
    int out_pipe[2] = { -1, -1 };
    int err_pipe[2] = { -1, -1 };
    if (pipe(out_pipe) != 0 || pipe(err_pipe) != 0) {
        if (out_pipe[0] >= 0) { close(out_pipe[0]); close(out_pipe[1]); }
        perror("pipe resize2fs");
        return 1;
    }

    const char *mode_env = getenv("KCI_MODE_LABEL");
    const char *mode_lbl = (mode_env && *mode_env) ? mode_env : "INSTALL";
    int is_shrink = (new_size_opt && *new_size_opt) ? 1 : 0;
    const char *warn_msg = is_shrink ? "IN-PLACE EXT4 SHRINK: DO NOT CUT POWER!" : NULL;
    if (pct_end < pct_start) pct_end = pct_start;

    write_status_atomic_warn(status_path, mode_lbl, phase_label, pct_start,
                             is_shrink ? "Analyzing ext4 block groups..." : "Expanding ext4 block groups...",
                             subdetail, warn_msg);

    pid_t pid = fork();
    if (pid < 0) {
        perror("fork resize2fs");
        close(out_pipe[0]); close(out_pipe[1]);
        close(err_pipe[0]); close(err_pipe[1]);
        return 1;
    }
    if (pid == 0) {
        close(out_pipe[0]);
        close(err_pipe[0]);
        int devnull = open("/dev/null", O_RDONLY);
        if (devnull >= 0) {
            dup2(devnull, STDIN_FILENO);
            close(devnull);
        }
        dup2(out_pipe[1], STDOUT_FILENO);
        dup2(err_pipe[1], STDERR_FILENO);
        if (out_pipe[1] != STDOUT_FILENO) close(out_pipe[1]);
        if (err_pipe[1] != STDERR_FILENO) close(err_pipe[1]);

        if (is_shrink)
            execlp("resize2fs", "resize2fs", "-p", dev_path, new_size_opt, (char *)NULL);
        else
            execlp("resize2fs", "resize2fs", "-p", dev_path, (char *)NULL);
        perror("exec resize2fs");
        _exit(127);
    }

    close(out_pipe[1]);
    close(err_pipe[1]);

    char line_buf[256];
    size_t line_len = 0;
    char err_acc[2048];
    size_t err_len = 0;
    err_acc[0] = '\0';
    char pass_label[48] = "Resizing ext4";
    int cur_pass = 0;
    unsigned long long pass_max = 0;
    int saw_pass2 = 0;
    int dash_run = 0;
    int in_bar = 0;
    int x_count = 0;
    int pass_logged_q = 0;
    int info_logged = 0;
    int best_pct = pct_start;
    double pass_t0 = kci_mono_sec();
    double last_emit = 0.0;
    int out_open = 1, err_open = 1;

    while (out_open || err_open) {
        struct pollfd pfds[2];
        int np = 0, out_idx = -1, err_idx = -1;
        if (out_open) {
            out_idx = np;
            pfds[np].fd = out_pipe[0];
            pfds[np].events = POLLIN;
            pfds[np].revents = 0;
            np++;
        }
        if (err_open) {
            err_idx = np;
            pfds[np].fd = err_pipe[0];
            pfds[np].events = POLLIN;
            pfds[np].revents = 0;
            np++;
        }
        int r = poll(pfds, (nfds_t)np, 250);
        if (r < 0) {
            if (errno == EINTR) continue;
            break;
        }
        if (err_idx >= 0 && (pfds[err_idx].revents & (POLLIN | POLLHUP))) {
            if (!append_err_buf(err_acc, &err_len, sizeof(err_acc), err_pipe[0]))
                err_open = 0;
        }
        if (out_idx >= 0 && (pfds[out_idx].revents & (POLLIN | POLLHUP))) {
            char obuf[256];
            ssize_t on = read(out_pipe[0], obuf, sizeof(obuf));
            if (on <= 0) {
                if (on == 0 || errno != EINTR)
                    out_open = 0;
            } else {
                for (ssize_t i = 0; i < on; i++) {
                    char ch = obuf[i];
                    if (ch == '\r' || ch == '\b')
                        continue;
                    if (ch == '\n') {
                        line_buf[line_len] = '\0';
                        int pnum = 0;
                        unsigned long long pmax = 0;
                        if (sscanf(line_buf, "Begin pass %d (max = %llu)", &pnum, &pmax) == 2) {
                            cur_pass = pnum;
                            pass_max = pmax;
                            if (pnum == 2) saw_pass2 = 1;
                        }
                        if (!in_bar && line_len > 0 && info_logged < 16) {
                            fprintf(stderr, "[INFO] %s\n", line_buf);
                            info_logged++;
                        }
                        line_len = 0;
                        dash_run = 0;
                        in_bar = 0;
                        x_count = 0;
                        continue;
                    }

                    if (!in_bar) {
                        if (line_len + 1 < sizeof(line_buf))
                            line_buf[line_len++] = ch;
                        if (ch == '-') {
                            dash_run++;
                            if (dash_run == 40) {
                                size_t lbl_end = (line_len >= 40) ? (line_len - 40) : 0;
                                while (lbl_end > 0 && line_buf[lbl_end - 1] == ' ')
                                    lbl_end--;
                                size_t lbl_start = 0;
                                while (lbl_start < lbl_end && line_buf[lbl_start] == ' ')
                                    lbl_start++;
                                size_t copy_n = lbl_end - lbl_start;
                                if (copy_n >= sizeof(pass_label))
                                    copy_n = sizeof(pass_label) - 1;
                                if (copy_n > 0) {
                                    memcpy(pass_label, line_buf + lbl_start, copy_n);
                                    pass_label[copy_n] = '\0';
                                }
                                in_bar = 1;
                                x_count = 0;
                                pass_logged_q = 0;
                                pass_t0 = kci_mono_sec();
                                char detail[128];
                                snprintf(detail, sizeof(detail), "%s: 0%%", pass_label);
                                fprintf(stderr, "[INFO] %s: 0%%\n", pass_label);
                                write_status_atomic_warn(status_path, mode_lbl, phase_label,
                                                         best_pct, detail, subdetail, warn_msg);
                                last_emit = pass_t0;
                            }
                        } else {
                            dash_run = 0;
                        }
                    } else if (ch == 'X') {
                        if (x_count < 40) x_count++;
                        double pfrac = (double)x_count / 40.0;
                        double overall = pfrac;
                        if (is_shrink) {
                            if (cur_pass == 2)
                                overall = 0.04 + 0.58 * pfrac;
                            else if (cur_pass == 3)
                                overall = (saw_pass2 ? 0.62 : 0.04) + (saw_pass2 ? 0.26 : 0.82) * pfrac;
                            else if (cur_pass == 4)
                                overall = 0.88 + 0.08 * pfrac;
                            else if (cur_pass >= 5)
                                overall = 0.96 + 0.04 * pfrac;
                        }
                        int mapped = pct_start + (int)((double)(pct_end - pct_start) * overall + 0.5);
                        if (mapped > pct_end) mapped = pct_end;
                        if (mapped > best_pct) best_pct = mapped;

                        double now = kci_mono_sec();
                        int q = x_count / 10;
                        if (x_count == 40 && pass_logged_q < 4) {
                            pass_logged_q = 4;
                            fprintf(stderr, "[INFO] %s: 100%% (%.1fs)\n", pass_label, now - pass_t0);
                        } else if (q > pass_logged_q && q < 4 && (now - pass_t0) >= 1.8) {
                            pass_logged_q = q;
                            char q_eta[24] = "";
                            int q_rem = (int)((now - pass_t0) * (double)(40 - x_count) / (double)x_count + 0.5);
                            format_rem_eta(q_eta, sizeof(q_eta), q_rem);
                            fprintf(stderr, "[INFO] %s: %d%%%s\n", pass_label, q * 25, q_eta);
                        }
                        if (now - last_emit >= 0.12 || x_count == 40) {
                            last_emit = now;
                            int sub_pct = (x_count * 100) / 40;
                            char eta[24] = "";
                            double dt = now - pass_t0;
                            if (dt >= 1.2 && x_count >= 1 && x_count < 40) {
                                int rem_s = (int)(dt * (double)(40 - x_count) / (double)x_count + 0.5);
                                format_rem_eta(eta, sizeof(eta), rem_s);
                            }
                            char detail[128];
                            if (eta[0]) {
                                snprintf(detail, sizeof(detail), "%s: %d%%%s",
                                         pass_label, sub_pct, eta);
                            } else if (cur_pass == 3 && pass_max > 0) {
                                snprintf(detail, sizeof(detail), "%s: %d%% (%llu grps)",
                                         pass_label, sub_pct, pass_max);
                            } else {
                                snprintf(detail, sizeof(detail), "%s: %d%%",
                                         pass_label, sub_pct);
                            }
                            write_status_atomic_warn(status_path, mode_lbl, phase_label,
                                                     best_pct, detail, subdetail, warn_msg);
                        }
                    }
                }
            }
        }
    }

    close(out_pipe[0]);
    close(err_pipe[0]);

    int wst = 0;
    while (waitpid(pid, &wst, 0) < 0) {
        if (errno != EINTR) return 1;
    }
    int rc = 1;
    if (WIFEXITED(wst))
        rc = WEXITSTATUS(wst);
    else if (WIFSIGNALED(wst))
        rc = 128 + WTERMSIG(wst);

    if (rc == 0) {
        write_status_atomic_warn(status_path, mode_lbl, phase_label, pct_end,
                                 "Filesystem resize complete", subdetail, NULL);
    } else if (err_len > 0) {
        flush_err_buf(err_acc, err_len);
    }
    return rc;
}

static int cmd_check_hotkey(int timeout_ms)
{
    int fds[KCI_MAX_INPUT_FDS];
    int nfds = kci_inputs_open(fds, KCI_MAX_INPUT_FDS);
    if (nfds <= 0) return 1;

    for (int i = 0; i < nfds; i++) {
        unsigned long kbits[(KEY_MAX + 1) / (sizeof(unsigned long) * 8) + 1];
        memset(kbits, 0, sizeof(kbits));
        if (ioctl(fds[i], EVIOCGKEY(sizeof(kbits)), kbits) >= 0) {
            unsigned int bpl = (unsigned int)(sizeof(unsigned long) * 8);
            int k4 = (int)((kbits[KEY_4 / bpl] >> (KEY_4 % bpl)) & 1UL);
            int bs = (int)((kbits[KEY_BACKSPACE / bpl] >> (KEY_BACKSPACE % bpl)) & 1UL);
            if (k4 || bs) {
                kci_inputs_close(fds, nfds);
                puts("SWITCH_OS");
                return 0;
            }
        }
    }

    double deadline = kci_mono_sec() + (double)timeout_ms / 1000.0;
    while (kci_mono_sec() < deadline) {
        struct pollfd pfds[KCI_MAX_INPUT_FDS];
        for (int i = 0; i < nfds; i++) {
            pfds[i].fd = fds[i];
            pfds[i].events = POLLIN;
            pfds[i].revents = 0;
        }
        int rem = (int)((deadline - kci_mono_sec()) * 1000.0);
        if (rem < 1) rem = 1;
        int r = poll(pfds, (nfds_t)nfds, rem > 100 ? 100 : rem);
        if (r > 0) {
            for (int i = 0; i < nfds; i++) {
                if (!(pfds[i].revents & POLLIN)) continue;
                struct input_event ev;
                while (read(fds[i], &ev, sizeof(ev)) == (ssize_t)sizeof(ev)) {
                    if (ev.type == EV_KEY && ev.value == 1 &&
                        (ev.code == KEY_4 || ev.code == KEY_BACKSPACE)) {
                        kci_inputs_close(fds, nfds);
                        puts("SWITCH_OS");
                        return 0;
                    }
                }
            }
        }
    }

    kci_inputs_close(fds, nfds);
    return 1;
}

static int cmd_render_loop(const char *status_path, const char *log_path_opt)
{
    signal(SIGINT, on_sig);
    signal(SIGTERM, on_sig);
    wake_backlight();

    const char *log_path = (log_path_opt && *log_path_opt) ? log_path_opt : "/run/kali-engine.log";

    struct kci_drm drm;
    struct kci_fb fb;
    memset(&drm, 0, sizeof(drm));
    memset(&fb, 0, sizeof(fb));
    drm.fd = -1;
    fb.fd = -1;

    /* Prefer direct DRM/KMS modeset (SETCRTC + DIRTYFB) in initramfs because
     * fbcon=map:99 / fbcon=map:off leaves the ST7789v3 MIPI-DBI CRTC disabled
     * until an explicit DRM_IOCTL_MODE_SETCRTC powers on the panel & backlight. */
    for (int i = 0; i < 25 && !g_stop; i++) {
        wake_backlight();
        if (kci_drm_open(&drm) == 0)
            break;
        if (i >= 6 && kci_fb_open(&fb) == 0)
            break;
        usleep(150 * 1000);
    }

    int in_fds[KCI_MAX_INPUT_FDS];
    int in_tca[KCI_MAX_INPUT_FDS];
    int nfds = kci_inputs_open(in_fds, KCI_MAX_INPUT_FDS);
    for (int i = 0; i < nfds; i++)
        in_tca[i] = kci_is_tca8418_fd(in_fds[i]);

    struct initrd_status st;
    struct initrd_log_ring lr;
    memset(&lr, 0, sizeof(lr));

    int show_log = 0;
    int user_reboot = 0;
    double loop_t0 = kci_mono_sec();
    double err_deadline = 0.0;
    int tick = 0;

    while (!g_stop && !user_reboot) {
        if (nfds == 0 && (tick % 10) == 5) {
            nfds = kci_inputs_open(in_fds, KCI_MAX_INPUT_FDS);
            for (int i = 0; i < nfds; i++)
                in_tca[i] = kci_is_tca8418_fd(in_fds[i]);
        }

        parse_status_file(status_path, &st);
        poll_log_file(&lr, log_path, 1);

        double now = kci_mono_sec();
        int elapsed = (int)(now - loop_t0);
        int is_done = (strcmp(st.state, "DONE") == 0);
        int is_err = (strcmp(st.state, "ERROR") == 0);

        if (is_err && err_deadline <= 0.0)
            err_deadline = now + 8.0;

        if (show_log)
            render_log_frame(&st, &lr, tick++, elapsed);
        else
            render_status_frame(&st, tick++, elapsed);

        if (drm.fd >= 0) {
            kci_drm_blit(&drm);
            wake_backlight();
        } else if (fb.fd >= 0) {
            kci_fb_blit(&fb);
        }

        if (is_done) {
            usleep(900 * 1000);
            break;
        }
        if (is_err && now >= err_deadline)
            break;

        struct pollfd pfds[KCI_MAX_INPUT_FDS];
        for (int i = 0; i < nfds; i++) {
            pfds[i].fd = in_fds[i];
            pfds[i].events = POLLIN;
            pfds[i].revents = 0;
        }
        int r = poll(pfds, (nfds_t)nfds, 120);
        if (r > 0) {
            double ev_now = kci_mono_sec();
            for (int i = 0; i < nfds; i++) {
                if (!(pfds[i].revents & POLLIN)) continue;
                struct input_event ev;
                while (read(in_fds[i], &ev, sizeof(ev)) == (ssize_t)sizeof(ev)) {
                    if (ev.type != EV_KEY || ev.value == 0)
                        continue;
                    int code = kci_normalize_menu_key(ev.code, in_tca[i]);
                    if (!show_log) {
                        if (code == KEY_5 || code == KEY_L) {
                            show_log = 1;
                            scroll_initrd_log(&lr, KCI_INITRD_LOG_CAP);
                            if (is_err)
                                err_deadline = ev_now + 60.0;
                        } else if ((is_done || is_err) && (code == KEY_7 || code == KEY_ENTER)) {
                            user_reboot = 1;
                        }
                    } else {
                        if (is_err)
                            err_deadline = ev_now + 60.0;
                        if ((is_done || is_err) && code == KEY_7) {
                            user_reboot = 1;
                        } else if (code == KEY_UP || code == KEY_F ||
                                   (code == KEY_5 && lr.count > KCI_INITRD_LOG_VIEW)) {
                            scroll_initrd_log(&lr, -1);
                        } else if (code == KEY_DOWN || code == KEY_X ||
                                   (code == KEY_6 && lr.count > KCI_INITRD_LOG_VIEW)) {
                            scroll_initrd_log(&lr, 1);
                        } else if (code == KEY_PAGEUP || code == KEY_LEFT || code == KEY_Z) {
                            scroll_initrd_log(&lr, -5);
                        } else if (code == KEY_PAGEDOWN || code == KEY_RIGHT || code == KEY_C) {
                            scroll_initrd_log(&lr, 5);
                        } else if (code == KEY_HOME) {
                            lr.scroll = 0;
                        } else if (code == KEY_END) {
                            scroll_initrd_log(&lr, KCI_INITRD_LOG_CAP);
                        } else if (code == KEY_4 || code == KEY_5 || code == KEY_7 ||
                                   code == KEY_8 || code == KEY_L || code == KEY_ESC ||
                                   code == KEY_BACKSPACE || code == KEY_ENTER) {
                            show_log = 0;
                        }
                    }
                }
            }
        }
    }

    kci_inputs_close(in_fds, nfds);
    if (drm.fd >= 0) kci_drm_close(&drm);
    if (fb.fd >= 0) kci_fb_close(&fb, 0);
    return 0;
}

static int write_updated_stamp(const char *path, unsigned long long nsec,
                               const struct timespec ts[2])
{
    char tmp[384];
    snprintf(tmp, sizeof(tmp), "%s.tmp", path);
    int fd = open(tmp, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);
    if (fd < 0) return -1;
    char buf[256];
    int len = snprintf(buf, sizeof(buf),
                       "# Pre-stamped by kali-cyberdeck-installer after ldconfig sync.\n"
                       "TIMESTAMP_NSEC=%llu\n",
                       nsec);
    int ok = (len > 0 && write(fd, buf, (size_t)len) == len);
    if (ok) {
        (void)futimens(fd, ts);
        (void)fsync(fd);
    }
    close(fd);
    if (!ok || rename(tmp, path) != 0) {
        unlink(tmp);
        return -1;
    }
    return 0;
}

static int cmd_stamp_systemd_updated(const char *kr)
{
    if (!kr || !*kr) return 1;
    char usr_p[320], dir_p[352], dst_p[368];
    snprintf(usr_p, sizeof(usr_p), "%s/usr", kr);
    struct stat st;
    if (stat(usr_p, &st) != 0 || !S_ISDIR(st.st_mode))
        return 0;

    unsigned long long nsec = (unsigned long long)st.st_mtim.tv_sec * 1000000000ULL +
                              (unsigned long long)st.st_mtim.tv_nsec;
    struct timespec ts[2];
    ts[0] = st.st_atim;
    ts[1] = st.st_mtim;

    struct stat dst;
    snprintf(dir_p, sizeof(dir_p), "%s/etc", kr);
    if (stat(dir_p, &dst) == 0 && S_ISDIR(dst.st_mode)) {
        snprintf(dst_p, sizeof(dst_p), "%s/etc/.updated", kr);
        (void)write_updated_stamp(dst_p, nsec, ts);
    }
    snprintf(dir_p, sizeof(dir_p), "%s/var", kr);
    if (stat(dir_p, &dst) == 0 && S_ISDIR(dst.st_mode)) {
        snprintf(dst_p, sizeof(dst_p), "%s/var/.updated", kr);
        (void)write_updated_stamp(dst_p, nsec, ts);
    }
    return 0;
}

int main(int argc, char **argv)
{
    const char *env_ppm = getenv("KCI_DUMP_PPM");
    if (env_ppm && *env_ppm) {
        struct initrd_status st;
        parse_status_file(argc > 1 ? argv[1] : NULL, &st);
        render_status_frame(&st, -1, 0);
        return kci_dump_ppm(env_ppm);
    }

    if (argc >= 2 && strcmp(argv[1], "--reboot") == 0) {
        sync();
        usleep(200 * 1000);
        if (reboot(RB_AUTOBOOT) != 0) {
            perror("reboot");
            return 1;
        }
        return 0;
    }

    if (argc >= 3 && strcmp(argv[1], "--dump-ppm") == 0) {
        struct initrd_status st;
        parse_status_file(argc >= 4 ? argv[3] : NULL, &st);
        if (argc >= 5 && argv[4][0]) {
            struct initrd_log_ring lr;
            memset(&lr, 0, sizeof(lr));
            poll_log_file(&lr, argv[4], 0);
            if (lr.part_len > 0) {
                lr.part[lr.part_len] = '\0';
                initrd_log_push_line(&lr, lr.part);
                lr.part_len = 0;
            }
            render_log_frame(&st, &lr, 0, 134);
        } else {
            render_status_frame(&st, -1, 0);
        }
        return kci_dump_ppm(argv[2]);
    }

    if (argc >= 3 && strcmp(argv[1], "--render-loop") == 0) {
        return cmd_render_loop(argv[2], argc >= 4 ? argv[3] : NULL);
    }

    if (argc >= 3 && strcmp(argv[1], "--check-hotkey") == 0) {
        return cmd_check_hotkey(atoi(argv[2]));
    }

    if (argc >= 5 && strcmp(argv[1], "--stream-read") == 0) {
        unsigned long long off_b = strtoull(argv[3], NULL, 10);
        unsigned long long cnt_b = strtoull(argv[4], NULL, 10);
        return cmd_stream_read(argv[2], off_b, cnt_b);
    }

    if (argc >= 7 && strcmp(argv[1], "--stream-copy") == 0) {
        unsigned long long dst_off = strtoull(argv[4], NULL, 10);
        return cmd_stream_copy(argv[2], argv[3], dst_off, argv[5], argv[6]);
    }

    if (argc >= 7 && strcmp(argv[1], "--stream-write") == 0) {
        unsigned long long skip_b = strtoull(argv[3], NULL, 10);
        unsigned long long count_b = strtoull(argv[4], NULL, 10);
        return cmd_stream_write(argv[2], skip_b, count_b, argv[5], argv[6]);
    }

    if (argc >= 3 && strcmp(argv[1], "--stamp-systemd-updated") == 0) {
        return cmd_stamp_systemd_updated(argv[2]);
    }

    if (argc >= 8 && strcmp(argv[1], "--run-e2fsck") == 0) {
        return cmd_run_e2fsck(argv[2], atoi(argv[3]), atoi(argv[4]),
                              argv[5], argv[6], argv[7]);
    }

    if (argc >= 8 && strcmp(argv[1], "--run-resize2fs") == 0) {
        const char *new_sz = (argc >= 9 && argv[8][0]) ? argv[8] : NULL;
        return cmd_run_resize2fs(argv[2], atoi(argv[3]), atoi(argv[4]),
                                 argv[5], argv[6], argv[7], new_sz);
    }

    fprintf(stderr,
            "Usage:\n"
            "  %s --render-loop <status-file> [<log-file>]\n"
            "  %s --stream-write <dest> <skip-bytes> <count-bytes> <status-file> <phase>\n"
            "  %s --stream-read  <src>  <offset-bytes> <count-bytes>\n"
            "  %s --stream-copy  <src>  <dest> <dest-offset-bytes> <status-file> <phase>\n"
            "  %s --run-e2fsck   <status-file> <pct0> <pct1> <phase> <subdetail> <dev>\n"
            "  %s --run-resize2fs <status-file> <pct0> <pct1> <phase> <subdetail> <dev> [size]\n"
            "  %s --reboot\n"
            "  %s --check-hotkey <timeout-ms>\n"
            "  %s --dump-ppm <ppm-out> [status-file [log-file]]\n",
            argv[0], argv[0], argv[0], argv[0], argv[0], argv[0], argv[0], argv[0], argv[0]);
    return 2;
}
