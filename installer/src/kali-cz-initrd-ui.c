/*
 * kali-cz-initrd-ui.c — Early-boot RAMdisk 320x170 LCD Progress Renderer,
 *                       64-bit Byte-Exact Streamer, Rebooter & Hotkey Poller
 *
 * Subcommands:
 *   kali-cz-initrd-ui --render-loop <status-file>
 *   kali-cz-initrd-ui --stream-write <dest-path> <skip-bytes> <count-bytes> <status-file> <phase-label>
 *   kali-cz-initrd-ui --stream-read  <src-path>  <offset-bytes> <count-bytes>
 *   kali-cz-initrd-ui --stream-copy  <src-path>  <dest-path> <dest-offset-bytes> <status-file> <phase-label>
 *   kali-cz-initrd-ui --reboot
 *   kali-cz-initrd-ui --check-hotkey <timeout-ms>
 *   kali-cz-initrd-ui --dump-ppm <ppm-out> [<status-file>]
 */

#include "kci_ui.h"
#include <sys/reboot.h>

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
    int pct;
};

static void parse_status_file(const char *path, struct initrd_status *st)
{
    snprintf(st->state, sizeof(st->state), "RUNNING");
    snprintf(st->mode, sizeof(st->mode), "INSTALL");
    snprintf(st->phase, sizeof(st->phase), "Preparing block storage...");
    snprintf(st->detail, sizeof(st->detail), "Mounting RAMdisk tools");
    st->subdetail[0] = '\0';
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

    fill_rect(6, 131, LCD_W - 12, 17, is_err ? COL_RED_DARK : rgb565(34, 26, 12));
    draw_rect(6, 131, LCD_W - 12, 17, is_err ? COL_RED : COL_YELLOW);
    if (is_err) {
        kci_draw_font_center(&KCI_FONT_UI, LCD_W / 2, 135,
                             "Safe boot restored; rebooting in 8 seconds...", LCD_W - 20, COL_TEXT);
    } else if (is_done) {
        kci_draw_font_center(&KCI_FONT_UI, LCD_W / 2, 135,
                             "Sync complete! Rebooting into Kali Cyberdeck", LCD_W - 20, COL_GREEN);
    } else {
        kci_draw_font_center(&KCI_FONT_UI, LCD_W / 2, 135,
                             "DO NOT POWER OFF OR REMOVE MICROSD CARD", LCD_W - 20, COL_YELLOW);
    }

    kci_draw_softkeys("", "", (is_done || is_err) ? "REBOOT" : "WORKING", "", "", -1);
}

static void write_status_atomic(const char *status_path, const char *mode,
                                const char *phase, int pct,
                                const char *detail, const char *subdetail)
{
    if (!status_path || !*status_path) return;
    char tmp[320];
    snprintf(tmp, sizeof(tmp), "%s.tmp", status_path);
    FILE *fp = fopen(tmp, "w");
    if (!fp) return;
    fprintf(fp, "STATE=RUNNING\nMODE=%s\nPHASE=%s\nPCT=%d\nDETAIL=%s\nSUBDETAIL=%s\n",
            mode ? mode : "INSTALL",
            phase ? phase : "Writing...",
            pct,
            detail ? detail : "",
            subdetail ? subdetail : "");
    fclose(fp);
    rename(tmp, status_path);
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
    double t0 = kci_mono_sec();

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
        }
    }

    if (fsync(out_fd) != 0 && errno != EINVAL) {
        perror("fsync dest");
        close(out_fd); free(buf); return 1;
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
    double t0 = kci_mono_sec();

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
        }
    }

    if (fsync(out_fd) != 0 && errno != EINVAL) {
        perror("fsync dest");
        close(in_fd); close(out_fd); free(buf); return 1;
    }
    close(in_fd);
    close(out_fd);
    free(buf);
    return 0;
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

static int cmd_render_loop(const char *status_path)
{
    signal(SIGINT, on_sig);
    signal(SIGTERM, on_sig);
    wake_backlight();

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

    struct initrd_status st;
    double loop_t0 = kci_mono_sec();
    int tick = 0;
    while (!g_stop) {
        parse_status_file(status_path, &st);
        int elapsed = (int)(kci_mono_sec() - loop_t0);
        render_status_frame(&st, tick++, elapsed);
        if (drm.fd >= 0) {
            kci_drm_blit(&drm);
            wake_backlight();
        } else if (fb.fd >= 0) {
            kci_fb_blit(&fb);
        }

        if (strcmp(st.state, "DONE") == 0) {
            usleep(900 * 1000);
            break;
        }
        if (strcmp(st.state, "ERROR") == 0) {
            for (int i = 0; i < 50 && !g_stop; i++)
                usleep(100 * 1000);
            break;
        }
        usleep(120 * 1000);
    }

    if (drm.fd >= 0) kci_drm_close(&drm);
    if (fb.fd >= 0) kci_fb_close(&fb, 0);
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
        render_status_frame(&st, -1, 0);
        return kci_dump_ppm(argv[2]);
    }

    if (argc >= 3 && strcmp(argv[1], "--render-loop") == 0) {
        return cmd_render_loop(argv[2]);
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

    fprintf(stderr,
            "Usage:\n"
            "  %s --render-loop <status-file>\n"
            "  %s --stream-write <dest> <skip-bytes> <count-bytes> <status-file> <phase>\n"
            "  %s --stream-read  <src>  <offset-bytes> <count-bytes>\n"
            "  %s --stream-copy  <src>  <dest> <dest-offset-bytes> <status-file> <phase>\n"
            "  %s --reboot\n"
            "  %s --check-hotkey <timeout-ms>\n"
            "  %s --dump-ppm <ppm-out> [status-file]\n",
            argv[0], argv[0], argv[0], argv[0], argv[0], argv[0], argv[0]);
    return 2;
}
