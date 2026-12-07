/*
 * kali-cyberdeck-installer.c — Unprivileged 320x170 RGB565 CardputerZero App
 *                              to Install Kali Linux Cyberdeck Edition (Dual-Boot
 *                              or Full In-Place Replace) Without a Mac or PC
 *
 * Runs strictly as the unprivileged desktop/launcher user (UID 1000).
 * Privileged operations are delegated to /usr/lib/kali-cyberdeck-installer/kali-cz-helper
 * via explicit user-confirmed sudo (using NOPASSWD when configured on Stock OS, or
 * prompting in an on-screen masked password modal piped securely via sudo -S stdin).
 */

#include "kci_ui.h"
#include <sys/wait.h>

#define HELPER_DEFAULT "/usr/lib/kali-cyberdeck-installer/kali-cz-helper"

enum screen_id {
    SCR_HOME = 0,
    SCR_SPLIT,
    SCR_CONFIRM,
    SCR_PASSWORD,
    SCR_PROGRESS,
    SCR_LOG,
    SCR_HELP
};

enum action_kind {
    ACT_DUALBOOT = 0,
    ACT_REPLACE,
    ACT_BOOT_KALI,
    ACT_REMOVE_DUALBOOT
};

struct sys_probe {
    char disk[64];
    long disk_mb;
    char root_dev[64];
    long root_total_mb;
    long root_used_mb;
    long root_free_mb;
    int dualboot_installed;
    long dualboot_kali_mb;
    char active_boot[16];
    char net_ip[48];
    int sudo_nopasswd;
    char local_xz[256];
    char cached_tag[32];
};

struct rel_info {
    int checked;
    int ok;
    char tag[32];
    long xz_mb;
    char sha256[72];
    int sig_valid;
    char err[96];
};

struct app_state {
    enum screen_id screen;
    enum screen_id return_screen;
    enum action_kind pending_action;
    int home_sel;
    int source_local;       /* 0 = Online GitHub Release, 1 = Local .img.xz */
    long stock_split_mb;    /* Target Stock OS (p2) size in Dual-Boot mode */
    int replace_armed;      /* Two-step safety lock for Full Replace */

    struct sys_probe probe;
    struct rel_info rel;

    /* Password modal */
    char sudo_pass[128];
    int sudo_pass_len;
    char pass_err[64];

#define KCI_LOG_LINES 10
#define KCI_UI_LOG_PATH "/tmp/kali-cyberdeck-installer.log"

    /* Async helper job */
    pid_t job_pid;
    int job_out_fd;
    char job_line_buf[512];
    size_t job_line_len;
    int job_pct;
    int job_done;
    int job_failed;
    int job_exit_code;
    char job_phase[64];
    char job_detail[64];
    char job_err_full[256];
    char job_log[KCI_LOG_LINES][64];
    int job_log_count;
    char status_toast[64];
};

static volatile sig_atomic_t g_quit = 0;

static void on_term_sig(int sig)
{
    (void)sig;
    g_quit = 1;
}

static const char *helper_path(void)
{
    const char *env = getenv("KCI_HELPER_BIN");
    if (env && *env && access(env, X_OK) == 0)
        return env;
    if (access(HELPER_DEFAULT, X_OK) == 0)
        return HELPER_DEFAULT;
    if (access("./libexec/kali-cz-helper", X_OK) == 0)
        return "./libexec/kali-cz-helper";
    return HELPER_DEFAULT;
}

static void clamp_split_mb(struct app_state *st)
{
    long min_stock = st->probe.root_used_mb + 1536;
    if (min_stock < 4096) min_stock = 4096;
    long max_stock = st->probe.disk_mb - 513 - 7168; /* Leave >= 7.0 GiB for Kali p3 */
    if (max_stock < min_stock)
        max_stock = min_stock;

    if (st->stock_split_mb <= 0) {
        /* Default: ~40% Stock OS or used + 3 GiB, whichever is reasonable */
        long def = st->probe.root_used_mb + 3072;
        if (def < min_stock) def = min_stock;
        if (def > max_stock) def = max_stock;
        st->stock_split_mb = (def / 512) * 512;
        if (st->stock_split_mb < min_stock) st->stock_split_mb = min_stock;
    }
    if (st->stock_split_mb < min_stock) st->stock_split_mb = min_stock;
    if (st->stock_split_mb > max_stock) st->stock_split_mb = max_stock;
}

static int dualboot_fits(const struct app_state *st)
{
    long min_stock = st->probe.root_used_mb + 1200;
    if (min_stock < 3500) min_stock = 3500;
    long avail_kali = st->probe.disk_mb - 513 - min_stock;
    return (avail_kali >= 6800) ? 1 : 0;
}

static int replace_fits(const struct app_state *st)
{
    return (st->probe.disk_mb >= 8400) ? 1 : 0;
}

static void run_probe(struct app_state *st)
{
    memset(&st->probe, 0, sizeof(st->probe));
    snprintf(st->probe.disk, sizeof(st->probe.disk), "/dev/mmcblk0");
    snprintf(st->probe.active_boot, sizeof(st->probe.active_boot), "stock");

    char cmd[512];
    snprintf(cmd, sizeof(cmd), "'%s' probe 2>/dev/null", helper_path());
    FILE *fp = popen(cmd, "r");
    if (!fp) return;

    char line[384];
    while (fgets(line, sizeof(line), fp)) {
        size_t l = strlen(line);
        while (l > 0 && (line[l - 1] == '\n' || line[l - 1] == '\r')) line[--l] = '\0';
        char *eq = strchr(line, '=');
        if (!eq) continue;
        *eq = '\0';
        const char *k = line;
        const char *v = eq + 1;
        if (strcmp(k, "DISK") == 0) snprintf(st->probe.disk, sizeof(st->probe.disk), "%s", v);
        else if (strcmp(k, "DISK_MB") == 0) st->probe.disk_mb = atol(v);
        else if (strcmp(k, "ROOT_DEV") == 0) snprintf(st->probe.root_dev, sizeof(st->probe.root_dev), "%s", v);
        else if (strcmp(k, "ROOT_TOTAL_MB") == 0) st->probe.root_total_mb = atol(v);
        else if (strcmp(k, "ROOT_USED_MB") == 0) st->probe.root_used_mb = atol(v);
        else if (strcmp(k, "ROOT_FREE_MB") == 0) st->probe.root_free_mb = atol(v);
        else if (strcmp(k, "DUALBOOT_INSTALLED") == 0) st->probe.dualboot_installed = atoi(v);
        else if (strcmp(k, "DUALBOOT_KALI_MB") == 0) st->probe.dualboot_kali_mb = atol(v);
        else if (strcmp(k, "ACTIVE_BOOT") == 0) snprintf(st->probe.active_boot, sizeof(st->probe.active_boot), "%s", v);
        else if (strcmp(k, "NET_IP") == 0) snprintf(st->probe.net_ip, sizeof(st->probe.net_ip), "%s", v);
        else if (strcmp(k, "SUDO_NOPASSWD") == 0) st->probe.sudo_nopasswd = atoi(v);
        else if (strcmp(k, "LOCAL_XZ") == 0) snprintf(st->probe.local_xz, sizeof(st->probe.local_xz), "%s", v);
        else if (strcmp(k, "CACHED_TAG") == 0) snprintf(st->probe.cached_tag, sizeof(st->probe.cached_tag), "%s", v);
    }
    pclose(fp);
    clamp_split_mb(st);

    if (st->probe.local_xz[0] && !st->probe.net_ip[0]) {
        st->source_local = 1;
    }
    if (!st->status_toast[0] && st->probe.local_xz[0]) {
        if (st->probe.cached_tag[0]) {
            snprintf(st->status_toast, sizeof(st->status_toast),
                     "Cached %.12s ready ([5] Source or [7] Next)", st->probe.cached_tag);
        } else {
            snprintf(st->status_toast, sizeof(st->status_toast),
                     "Local .img.xz ready ([5] Source to select)");
        }
    }
}

static void run_check_release(struct app_state *st)
{
    memset(&st->rel, 0, sizeof(st->rel));
    st->rel.checked = 1;

    char cmd[512];
    snprintf(cmd, sizeof(cmd), "'%s' check-release 2>/dev/null", helper_path());
    FILE *fp = popen(cmd, "r");
    if (!fp) {
        snprintf(st->rel.err, sizeof(st->rel.err), "Failed to launch release checker");
        return;
    }

    char line[384];
    while (fgets(line, sizeof(line), fp)) {
        size_t l = strlen(line);
        while (l > 0 && (line[l - 1] == '\n' || line[l - 1] == '\r')) line[--l] = '\0';
        if (strncmp(line, "ERROR\t", 6) == 0) {
            snprintf(st->rel.err, sizeof(st->rel.err), "%.90s", line + 6);
            continue;
        }
        char *eq = strchr(line, '=');
        if (!eq) continue;
        *eq = '\0';
        const char *k = line;
        const char *v = eq + 1;
        if (strcmp(k, "REL_TAG") == 0) snprintf(st->rel.tag, sizeof(st->rel.tag), "%.30s", v);
        else if (strcmp(k, "REL_XZ_BYTES") == 0) st->rel.xz_mb = (long)(strtoull(v, NULL, 10) / 1048576ULL);
        else if (strcmp(k, "REL_XZ_SHA256") == 0) snprintf(st->rel.sha256, sizeof(st->rel.sha256), "%.66s", v);
        else if (strcmp(k, "REL_SIG_VALID") == 0) st->rel.sig_valid = atoi(v);
    }
    int rc = pclose(fp);
    if (rc == 0 && st->rel.tag[0] != '\0') {
        st->rel.ok = 1;
        snprintf(st->status_toast, sizeof(st->status_toast), "Latest: %.16s (%ld MiB, %s)",
                 st->rel.tag, st->rel.xz_mb, st->rel.sig_valid ? "Ed25519 OK" : "Unsigned");
    } else if (!st->rel.err[0]) {
        snprintf(st->rel.err, sizeof(st->rel.err), "Offline or GitHub unreachable");
        snprintf(st->status_toast, sizeof(st->status_toast), "%.60s", st->rel.err);
    } else {
        snprintf(st->status_toast, sizeof(st->status_toast), "%.60s", st->rel.err);
    }
}

static void append_job_log(struct app_state *st, const char *raw)
{
    if (!raw || !*raw) return;
    char clean[256];
    size_t j = 0;
    for (size_t i = 0; raw[i] && j + 1 < sizeof(clean); i++) {
        unsigned char c = (unsigned char)raw[i];
        clean[j++] = (c == '\t') ? ' ' : ((c >= 32 && c <= 126) ? (char)c : ' ');
    }
    clean[j] = '\0';

    FILE *lf = fopen(KCI_UI_LOG_PATH, "a");
    if (lf) {
        fprintf(lf, "%s\n", clean);
        fclose(lf);
    }

    /* Push word-wrapped 48-char chunks into the 10-line on-screen log buffer */
    const char *p = clean;
    while (*p) {
        while (*p == ' ') p++;
        if (!*p) break;
        int len = (int)strlen(p);
        int take = len;
        if (take > 48) {
            take = 48;
            for (int k = 48; k > 24; k--) {
                if (p[k] == ' ') {
                    take = k;
                    break;
                }
            }
        }
        char row[64];
        memcpy(row, p, (size_t)take);
        row[take] = '\0';
        if (st->job_log_count < KCI_LOG_LINES) {
            snprintf(st->job_log[st->job_log_count++], 64, "%s", row);
        } else {
            for (int k = 1; k < KCI_LOG_LINES; k++)
                memcpy(st->job_log[k - 1], st->job_log[k], 64);
            snprintf(st->job_log[KCI_LOG_LINES - 1], 64, "%s", row);
        }
        p += take;
    }
}

static int verify_sudo_password(const char *pass)
{
    int in_pipe[2];
    if (pipe(in_pipe) != 0) return 0;
    pid_t pid = fork();
    if (pid < 0) {
        close(in_pipe[0]);
        close(in_pipe[1]);
        return 0;
    }
    if (pid == 0) {
        dup2(in_pipe[0], STDIN_FILENO);
        close(in_pipe[0]);
        close(in_pipe[1]);
        int devnull = open("/dev/null", O_WRONLY);
        if (devnull >= 0) {
            dup2(devnull, STDOUT_FILENO);
            dup2(devnull, STDERR_FILENO);
            close(devnull);
        }
        execlp("sudo", "sudo", "-S", "-k", "-p", "", "true", (char *)NULL);
        _exit(127);
    }
    close(in_pipe[0]);
    if (pass && *pass) {
        ssize_t r1 = write(in_pipe[1], pass, strlen(pass));
        (void)r1;
    }
    ssize_t r2 = write(in_pipe[1], "\n", 1);
    (void)r2;
    close(in_pipe[1]);

    int wstatus = 0;
    if (waitpid(pid, &wstatus, 0) < 0) return 0;
    return (WIFEXITED(wstatus) && WEXITSTATUS(wstatus) == 0) ? 1 : 0;
}

static int start_privileged_job(struct app_state *st, const char *pass_opt)
{
    int in_pipe[2] = { -1, -1 };
    int out_pipe[2] = { -1, -1 };
    if (pipe(in_pipe) != 0 || pipe(out_pipe) != 0) {
        if (in_pipe[0] >= 0) { close(in_pipe[0]); close(in_pipe[1]); }
        return -1;
    }

    char stock_mb_str[32];
    snprintf(stock_mb_str, sizeof(stock_mb_str), "%ld", st->stock_split_mb);
    const char *hlp = helper_path();

    pid_t pid = fork();
    if (pid < 0) {
        close(in_pipe[0]); close(in_pipe[1]);
        close(out_pipe[0]); close(out_pipe[1]);
        return -1;
    }

    if (pid == 0) {
        setpgid(0, 0);
        dup2(in_pipe[0], STDIN_FILENO);
        dup2(out_pipe[1], STDOUT_FILENO);
        dup2(out_pipe[1], STDERR_FILENO);
        close(in_pipe[0]); close(in_pipe[1]);
        close(out_pipe[0]); close(out_pipe[1]);

        const char *argv[20];
        int ac = 0;
        if (geteuid() != 0) {
            argv[ac++] = "sudo";
            if (st->probe.sudo_nopasswd && (!pass_opt || !*pass_opt)) {
                argv[ac++] = "-n";
            } else {
                argv[ac++] = "-S";
                argv[ac++] = "-p";
                argv[ac++] = "";
            }
        }
        argv[ac++] = hlp;

        if (st->pending_action == ACT_DUALBOOT || st->pending_action == ACT_REPLACE) {
            argv[ac++] = "download-and-stage";
            argv[ac++] = "--mode";
            argv[ac++] = (st->pending_action == ACT_DUALBOOT) ? "dualboot" : "replace";
            if (st->pending_action == ACT_DUALBOOT) {
                argv[ac++] = "--stock-mb";
                argv[ac++] = stock_mb_str;
            }
            argv[ac++] = "--source";
            argv[ac++] = st->source_local ? "local" : "online";
            if (st->source_local && st->probe.local_xz[0]) {
                argv[ac++] = "--local-xz";
                argv[ac++] = st->probe.local_xz;
            }
        } else if (st->pending_action == ACT_BOOT_KALI) {
            argv[ac++] = "boot-kali";
        } else if (st->pending_action == ACT_REMOVE_DUALBOOT) {
            argv[ac++] = "remove-dualboot";
        }
        argv[ac] = NULL;

        execvp(argv[0], (char *const *)argv);
        _exit(127);
    }

    close(in_pipe[0]);
    close(out_pipe[1]);

    if (pass_opt && *pass_opt) {
        ssize_t r1 = write(in_pipe[1], pass_opt, strlen(pass_opt));
        ssize_t r2 = write(in_pipe[1], "\n", 1);
        (void)r1;
        (void)r2;
    }
    close(in_pipe[1]);

    int flags = fcntl(out_pipe[0], F_GETFL, 0);
    if (flags >= 0) fcntl(out_pipe[0], F_SETFL, flags | O_NONBLOCK);

    st->job_pid = pid;
    st->job_out_fd = out_pipe[0];
    st->job_line_len = 0;
    st->job_pct = 2;
    st->job_done = 0;
    st->job_failed = 0;
    st->job_exit_code = 0;
    st->job_err_full[0] = '\0';
    st->job_log_count = 0;
    (void)unlink(KCI_UI_LOG_PATH);
    append_job_log(st, "--- Starting kali-cz-helper job ---");
    snprintf(st->job_phase, sizeof(st->job_phase), "Starting installer helper...");
    snprintf(st->job_detail, sizeof(st->job_detail), "Authenticating & checking preflight");
    st->screen = SCR_PROGRESS;
    return 0;
}

static void handle_job_line(struct app_state *st, char *line)
{
    if (strncmp(line, "PROGRESS\t", 9) == 0) {
        char *p = line + 9;
        char *t1 = strchr(p, '\t');
        if (t1) {
            *t1 = '\0';
            st->job_pct = atoi(p);
            char *t2 = strchr(t1 + 1, '\t');
            if (t2) {
                *t2 = '\0';
                snprintf(st->job_phase, sizeof(st->job_phase), "%.60s", t1 + 1);
                snprintf(st->job_detail, sizeof(st->job_detail), "%.60s", t2 + 1);
            } else {
                snprintf(st->job_phase, sizeof(st->job_phase), "%.60s", t1 + 1);
            }
            char lmsg[160];
            snprintf(lmsg, sizeof(lmsg), "[%d%%] %s: %s", st->job_pct, st->job_phase, st->job_detail);
            append_job_log(st, lmsg);
        }
    } else if (strncmp(line, "LOG\t", 4) == 0) {
        append_job_log(st, line + 4);
    } else if (strncmp(line, "DONE\t", 5) == 0) {
        char *p = line + 5;
        char *t1 = strchr(p, '\t');
        st->job_pct = 100;
        st->job_done = 1;
        if (t1) {
            *t1 = '\0';
            snprintf(st->job_phase, sizeof(st->job_phase), "%.60s", t1 + 1);
        }
        snprintf(st->job_detail, sizeof(st->job_detail), "System will restart automatically");
        append_job_log(st, st->job_phase);
    } else if (strncmp(line, "ERROR\t", 6) == 0) {
        const char *emsg = line + 6;
        if (strncmp(emsg, "ERROR\t", 6) == 0)
            emsg += 6;
        st->job_failed = 1;
        snprintf(st->job_err_full, sizeof(st->job_err_full), "%.250s", emsg);
        snprintf(st->job_detail, sizeof(st->job_detail), "%.60s", emsg);
        append_job_log(st, emsg);
    } else {
        /* Raw stderr/stdout diagnostic line from curl, mkinitramfs, sudo, etc. */
        append_job_log(st, line);
        if (!st->job_err_full[0]) {
            snprintf(st->job_err_full, sizeof(st->job_err_full), "%.250s", line);
        }
    }
}

static void poll_job(struct app_state *st)
{
    if (st->job_out_fd >= 0) {
        char buf[256];
        ssize_t n;
        while ((n = read(st->job_out_fd, buf, sizeof(buf))) > 0) {
            for (ssize_t i = 0; i < n; i++) {
                char ch = buf[i];
                if (ch == '\n' || ch == '\r') {
                    if (st->job_line_len > 0) {
                        st->job_line_buf[st->job_line_len] = '\0';
                        handle_job_line(st, st->job_line_buf);
                        st->job_line_len = 0;
                    }
                } else if (st->job_line_len + 1 < sizeof(st->job_line_buf)) {
                    st->job_line_buf[st->job_line_len++] = ch;
                }
            }
        }
    }

    if (st->job_pid > 0) {
        int wstatus = 0;
        pid_t r = waitpid(st->job_pid, &wstatus, WNOHANG);
        if (r == st->job_pid) {
            if (st->job_line_len > 0) {
                st->job_line_buf[st->job_line_len] = '\0';
                handle_job_line(st, st->job_line_buf);
                st->job_line_len = 0;
            }
            if (st->job_out_fd >= 0) {
                close(st->job_out_fd);
                st->job_out_fd = -1;
            }
            st->job_pid = -1;
            if (WIFEXITED(wstatus))
                st->job_exit_code = WEXITSTATUS(wstatus);
            else if (WIFSIGNALED(wstatus))
                st->job_exit_code = 128 + WTERMSIG(wstatus);

            if (!st->job_done && !st->job_failed) {
                if (WIFEXITED(wstatus) && WEXITSTATUS(wstatus) == 0) {
                    st->job_done = 1;
                    st->job_pct = 100;
                } else {
                    st->job_failed = 1;
                    if (!st->job_err_full[0]) {
                        snprintf(st->job_err_full, sizeof(st->job_err_full),
                                 "Helper exited with code %d during '%s'. Press [5] LOG for full trace.",
                                 st->job_exit_code, st->job_phase);
                    }
                }
            }
            if (st->job_done && st->pending_action == ACT_REMOVE_DUALBOOT) {
                run_probe(st);
            }
        }
    }
}

static void cancel_job(struct app_state *st)
{
    if (st->job_pid > 0) {
        kill(-st->job_pid, SIGTERM);
        kill(st->job_pid, SIGTERM);
        waitpid(st->job_pid, NULL, 0);
        st->job_pid = -1;
    }
    if (st->job_out_fd >= 0) {
        close(st->job_out_fd);
        st->job_out_fd = -1;
    }
    st->job_failed = 1;
    snprintf(st->job_phase, sizeof(st->job_phase), "Cancelled by user");
    snprintf(st->job_detail, sizeof(st->job_detail), "Partial download kept for resume");
}

/* ─── Screen Renderers (320x170 RGB565) ────────────────────────────────────── */

static void draw_home_screen(const struct app_state *st)
{
    fill_rect(0, 0, LCD_W, LCD_H, COL_BG);

    const char *sub = st->probe.dualboot_installed ? "DUAL-BOOT" :
                      (st->rel.ok ? st->rel.tag : (st->probe.cached_tag[0] ? st->probe.cached_tag : "INSTALLER"));
    kci_draw_topbar("CYBERDECK", sub);

    /* Telemetry summary strip (y = 17..30, x = 4..315 -> inner 8..311 = 50 chars max) */
    fill_rect(4, 17, LCD_W - 8, 14, COL_PANEL);
    draw_rect(4, 17, LCD_W - 8, 14, COL_BORDER);
    const char *src_lbl = st->source_local ? "Local" :
                          ((st->probe.cached_tag[0] && st->probe.local_xz[0]) ? "Cached" : "GitHub");
    char tele[160];
    snprintf(tele, sizeof(tele), "SD:%.1fG Free:%.1fG | %.15s | %s",
             (double)st->probe.disk_mb / 1024.0,
             (double)st->probe.root_free_mb / 1024.0,
             st->probe.net_ip[0] ? st->probe.net_ip : "Offline",
             src_lbl);
    draw_str_clip(8, 20, tele, 49, COL_CYAN);

    if (st->probe.dualboot_installed) {
        /* 3 Management cards when Dual-Boot is already installed */
        const char *titles[3] = {
            "1. Boot Kali Cyberdeck Now",
            "2. Update / Reinstall Kali (p3)",
            "3. Remove Kali & Reclaim SD"
        };
        char descs[3][64];
        snprintf(descs[0], sizeof(descs[0]), "Switch boot to p3 (%.1fG) & reboot to Kali",
                 (double)st->probe.dualboot_kali_mb / 1024.0);
        snprintf(descs[1], sizeof(descs[1]), "Refresh p3 from %s signed release",
                 st->source_local ? "local .img.xz" : "GitHub");
        snprintf(descs[2], sizeof(descs[2]), "Delete p3 & grow Stock p2 online (no reboot)");

        for (int i = 0; i < 3; i++) {
            int y = 34 + i * 33;
            int sel = (st->home_sel == i);
            fill_rect(4, y, LCD_W - 8, 30, sel ? COL_SEL_BG : COL_PANEL);
            draw_rect(4, y, LCD_W - 8, 30, sel ? COL_CYAN : COL_BORDER);
            draw_str_clip(10, y + 5, titles[i], 38, sel ? COL_WHITE : COL_TEXT);
            if (i == 0)
                draw_badge_right(LCD_W - 10, y + 3, "READY", rgb565(14, 58, 38), COL_GREEN, COL_GREEN);
            draw_str_clip(10, y + 17, descs[i], 48, sel ? COL_CYAN : COL_DIM);
        }
        draw_str_clip(6, 136, st->status_toast[0] ? st->status_toast :
                      "In Kali: Tools -> Boot Stock OS switches back", 50, COL_DIM);
        kci_draw_softkeys("CHECK", "SOURCE", "HELP",
                          st->home_sel == 0 ? "BOOT" : "SELECT", "EXIT", 3);
    } else {
        /* 2 Primary Install Mode cards */
        int db_ok = dualboot_fits(st);
        int rp_ok = replace_fits(st);

        /* Card 0: Dual-Boot */
        int sel0 = (st->home_sel == 0);
        fill_rect(4, 34, LCD_W - 8, 46, sel0 ? COL_SEL_BG : COL_PANEL);
        draw_rect(4, 34, LCD_W - 8, 46, sel0 ? COL_CYAN : COL_BORDER);
        draw_str_clip(10, 39, "Dual-Boot (Keep Stock + Kali)", 36, sel0 ? COL_WHITE : COL_TEXT);
        draw_badge_right(LCD_W - 10, 37, db_ok ? "RECOMMEND" : "NEED 16G+",
                         db_ok ? rgb565(14, 58, 38) : COL_RED_DARK,
                         db_ok ? COL_GREEN : COL_RED,
                         db_ok ? COL_GREEN : COL_RED);
        draw_str_clip(10, 52, "Shrinks Stock p2 in RAMdisk & adds Kali on p3.", 48, sel0 ? COL_TEXT : COL_DIM);
        long kali_gb_tenths = ((st->probe.disk_mb - 513 - st->stock_split_mb) * 10) / 1024;
        if (kali_gb_tenths < 0) kali_gb_tenths = 0;
        char split_line[64];
        snprintf(split_line, sizeof(split_line), "Split: Stock %.1fG | Kali %ld.%ldG (1-key switch)",
                 (double)st->stock_split_mb / 1024.0, kali_gb_tenths / 10, kali_gb_tenths % 10);
        draw_str_clip(10, 64, split_line, 48, COL_CYAN);

        /* Card 1: Full In-Place Replace */
        int sel1 = (st->home_sel == 1);
        fill_rect(4, 84, LCD_W - 8, 46, sel1 ? COL_SEL_BG : COL_PANEL);
        draw_rect(4, 84, LCD_W - 8, 46, sel1 ? COL_CYAN : COL_BORDER);
        draw_str_clip(10, 89, "Full In-Place Replace (Single OS)", 36, sel1 ? COL_WHITE : COL_TEXT);
        draw_badge_right(LCD_W - 10, 87, rp_ok ? "16GB+ SD" : "TOO SMALL",
                         rp_ok ? COL_PANEL_ALT : COL_RED_DARK,
                         rp_ok ? COL_YELLOW : COL_RED,
                         rp_ok ? COL_YELLOW : COL_RED);
        draw_str_clip(10, 102, "Stages verified .img.xz to SD tail & flashes.", 48, sel1 ? COL_TEXT : COL_DIM);
        draw_str_clip(10, 114, "Works on 16GB+ cards; erases Stock OS on SD.", 48, COL_ORANGE);

        draw_str_clip(6, 136, st->status_toast[0] ? st->status_toast :
                      "F/X:Move  4:Check  5:Src  6:Split  H:Help  7:Next", 50, COL_DIM);
        kci_draw_softkeys("CHECK", "SOURCE",
                          st->home_sel == 0 ? "SPLIT" : "HELP", "NEXT", "EXIT", 3);
    }
}

static void draw_split_screen(const struct app_state *st)
{
    fill_rect(0, 0, LCD_W, LCD_H, COL_BG);
    kci_draw_topbar("DUAL-BOOT SPLIT", st->probe.disk);

    long boot_mb = 513;
    long stock_mb = st->stock_split_mb;
    long kali_mb = st->probe.disk_mb - boot_mb - stock_mb;
    if (kali_mb < 0) kali_mb = 0;
    long tot = st->probe.disk_mb > 0 ? st->probe.disk_mb : 1;

    fill_rect(6, 20, LCD_W - 12, 126, COL_PANEL);
    draw_rect(6, 20, LCD_W - 12, 126, COL_BORDER);

    draw_str_clip(12, 26, "Adjust microSD Split (Left/Right or 4/6):", 47, COL_WHITE);

    /* Visual stacked partition bar */
    int bx = 12, by = 40, bw = LCD_W - 24, bh = 22;
    fill_rect(bx, by, bw, bh, COL_BAR_BG);
    int w_boot = (int)((boot_mb * bw) / tot);
    if (w_boot < 8) w_boot = 8;
    int w_stock = (int)((stock_mb * bw) / tot);
    if (w_stock < 24) w_stock = 24;
    if (w_boot + w_stock > bw - 24) w_stock = bw - 24 - w_boot;
    int w_kali = bw - w_boot - w_stock;

    fill_rect(bx, by, w_boot, bh, COL_PURPLE);
    fill_rect(bx + w_boot, by, w_stock, bh, COL_TAB_ACT);
    fill_rect(bx + w_boot + w_stock, by, w_kali, bh, COL_GREEN);
    draw_rect(bx, by, bw, bh, COL_WHITE);
    if (w_stock >= 36)
        draw_str(bx + w_boot + 4, by + 7, "STOCK", COL_WHITE);
    else if (w_stock >= 14)
        draw_str(bx + w_boot + 4, by + 7, "S", COL_WHITE);
    if (w_kali >= 32)
        draw_str(bx + w_boot + w_stock + 4, by + 7, "KALI", COL_BLACK);
    else if (w_kali >= 14)
        draw_str(bx + w_boot + w_stock + 4, by + 7, "K", COL_BLACK);

    char l1[64], l2[64], l3[64];
    snprintf(l1, sizeof(l1), "p1 /boot/firmware :  0.5 GiB (os_prefix=kali/)");
    snprintf(l2, sizeof(l2), "p2 Stock CP0 OS   : %4.1f GiB (used %.1f GiB)",
             (double)stock_mb / 1024.0, (double)st->probe.root_used_mb / 1024.0);
    snprintf(l3, sizeof(l3), "p3 Kali Cyberdeck : %4.1f GiB (czctl + tools)",
             (double)kali_mb / 1024.0);

    fill_rect(12, 70, 6, 6, COL_PURPLE);  draw_str_clip(22, 69, l1, 46, COL_DIM);
    fill_rect(12, 84, 6, 6, COL_TAB_ACT); draw_str_clip(22, 83, l2, 46, COL_CYAN);
    fill_rect(12, 98, 6, 6, COL_GREEN);   draw_str_clip(22, 97, l3, 46, COL_GREEN);

    draw_str_clip(12, 116, "Stock PARTUUIDs & user files stay 100% intact.", 47, COL_TEXT);
    draw_str_clip(12, 128, "Reclaim full SD anytime via Remove Dual-Boot.", 47, COL_DIM);

    kci_draw_softkeys("-1 GB", "AUTO", "+1 GB", "CONFIRM", "BACK", 3);
}

static void draw_confirm_screen(const struct app_state *st)
{
    fill_rect(0, 0, LCD_W, LCD_H, COL_BG);
    int is_rep = (st->pending_action == ACT_REPLACE);
    int is_rem = (st->pending_action == ACT_REMOVE_DUALBOOT);
    int is_boot = (st->pending_action == ACT_BOOT_KALI);

    kci_draw_topbar(is_rep ? "CONFIRM WIPE" : "CONFIRM ACTION",
                    is_rep ? "DESTRUCTIVE" : "SAFE");

    fill_rect(6, 20, LCD_W - 12, 126, is_rep ? rgb565(28, 12, 20) : COL_PANEL);
    draw_rect(6, 20, LCD_W - 12, 126, is_rep ? COL_RED : COL_BORDER);

    if (is_boot) {
        draw_str_clip(12, 28, "Reboot into Kali Linux Cyberdeck Edition?", 47, COL_WHITE);
        draw_str_clip(12, 46, "- Activates os_prefix=kali/ in boot config.txt", 47, COL_CYAN);
        draw_str_clip(12, 60, "- Boots native 320x170 czctl shell on p3", 47, COL_TEXT);
        draw_str_clip(12, 74, "- Return anytime via Tools -> Boot Stock OS", 47, COL_GREEN);
        kci_draw_softkeys("BACK", "", "", "REBOOT", "CANCEL", 3);
    } else if (is_rem) {
        draw_str_clip(12, 28, "Remove Kali Dual-Boot & Reclaim Space?", 47, COL_YELLOW);
        draw_str_clip(12, 46, "- Deletes Kali p3 & /boot/firmware/kali/ tree", 47, COL_TEXT);
        draw_str_clip(12, 60, "- Expands Stock OS (p2) to 100% of SD online", 47, COL_GREEN);
        draw_str_clip(12, 74, "- Stock OS files & apps remain untouched", 47, COL_CYAN);
        kci_draw_softkeys("BACK", "", "", "REMOVE", "CANCEL", 3);
    } else if (!is_rep) {
        long kali_mb = st->probe.disk_mb - 513 - st->stock_split_mb;
        const char *src_desc = st->source_local ? "Local .img.xz archive" :
                               ((st->probe.cached_tag[0] && st->probe.local_xz[0]) ?
                                "Cached release (.img.xz)" : "GitHub (Ed25519 + SHA-256)");
        draw_str_clip(12, 26, "Ready to Stage Dual-Boot Installation:", 47, COL_WHITE);
        char b1[64], b2[64];
        snprintf(b1, sizeof(b1), "1. Source: %s", src_desc);
        snprintf(b2, sizeof(b2), "2. Split: Stock %.1fG (p2) + Kali %.1fG (p3)",
                 (double)st->stock_split_mb / 1024.0, (double)kali_mb / 1024.0);
        draw_str_clip(12, 42, b1, 47, COL_CYAN);
        draw_str_clip(12, 55, b2, 47, COL_GREEN);
        draw_str_clip(12, 68, "3. Reboots to RAMdisk to shrink unmounted p2", 47, COL_TEXT);
        draw_str_clip(12, 81, "4. Restores Stock boot if interrupted early", 47, COL_TEXT);
        draw_str_clip(12, 102, "Plug in USB-C power if battery is below 50%.", 47, COL_YELLOW);
        kci_draw_softkeys("BACK", "SPLIT", "", "INSTALL", "CANCEL", 3);
    } else {
        fill_rect(10, 24, LCD_W - 20, 16, COL_RED_DARK);
        draw_rect(10, 24, LCD_W - 20, 16, COL_RED);
        draw_str_clip(16, 28, "WARNING: ERASES ENTIRE MICROSD CARD!", 46, COL_WHITE);

        char dline[160];
        snprintf(dline, sizeof(dline), "Target: %.18s (%.1f GiB) -> 100%% Kali",
                 st->probe.disk, (double)st->probe.disk_mb / 1024.0);
        draw_str_clip(12, 48, dline, 47, COL_YELLOW);
        draw_str_clip(12, 62, "- Verifies Ed25519 + SHA-256 before disk write", 47, COL_TEXT);
        draw_str_clip(12, 75, "- Stages .img.xz to SD tail & flashes in RAM", 47, COL_TEXT);
        draw_str_clip(12, 88, "- All Stock OS files & settings will be wiped!", 47, COL_RED);

        if (!st->replace_armed) {
            draw_str_clip(12, 112, "Lock: Press [5] ARM first, then [7] WIPE!", 47, COL_CYAN);
            kci_draw_softkeys("BACK", "ARM", "", "", "CANCEL", 1);
        } else {
            draw_str_clip(12, 112, "ARMED! Press [7] WIPE! to erase & flash Kali.", 47, COL_YELLOW);
            kci_draw_softkeys("BACK", "DISARM", "", "WIPE!", "CANCEL", 3);
        }
    }
}

static void draw_password_screen(const struct app_state *st)
{
    fill_rect(0, 0, LCD_W, LCD_H, COL_BG);
    kci_draw_topbar("SUDO AUTH", "ADMIN");

    fill_rect(12, 24, LCD_W - 24, 118, COL_PANEL);
    draw_rect(12, 24, LCD_W - 24, 118, COL_CYAN);

    draw_str_clip(20, 32, "Enter your Linux sudo password:", 45, COL_WHITE);
    draw_str_clip(20, 44, "(App runs unprivileged; helper needs root)", 45, COL_DIM);

    fill_rect(20, 62, LCD_W - 40, 22, COL_BG);
    draw_rect(20, 62, LCD_W - 40, 22, COL_TAB_ACT);

    char masked[52];
    int show_n = st->sudo_pass_len;
    if (show_n > 42) show_n = 42;
    memset(masked, '*', (size_t)show_n);
    masked[show_n] = '_';
    masked[show_n + 1] = '\0';
    draw_str_clip(26, 70, masked, 43, COL_WHITE);

    if (st->pass_err[0]) {
        draw_str_clip(20, 92, st->pass_err, 45, COL_RED);
    } else {
        draw_str_clip(20, 92, "Shift/Sym supported; password never saved.", 45, COL_CYAN);
    }
    draw_str_clip(20, 110, "Enter:Submit  Backspace:Del  Esc:Cancel", 45, COL_DIM);

    kci_draw_softkeys("CANCEL", "", "", "UNLOCK", "", 3);
}

static void draw_progress_screen(const struct app_state *st)
{
    fill_rect(0, 0, LCD_W, LCD_H, COL_BG);
    const char *m = (st->pending_action == ACT_DUALBOOT) ? "DUAL-BOOT" :
                    (st->pending_action == ACT_REPLACE)  ? "REPLACE" : "WORKING";
    kci_draw_topbar(st->job_failed ? "INSTALL ERROR" : "INSTALLING", m);

    fill_rect(6, 20, LCD_W - 12, 126, COL_PANEL);
    draw_rect(6, 20, LCD_W - 12, 126,
              st->job_failed ? COL_RED : (st->job_done ? COL_GREEN : COL_BORDER));

    if (st->job_failed) {
        char hdr[80];
        snprintf(hdr, sizeof(hdr), "Failed at %d%% (rc=%d): %.25s",
                 st->job_pct, st->job_exit_code, st->job_phase);
        fill_rect(10, 24, LCD_W - 20, 14, COL_RED_DARK);
        draw_rect(10, 24, LCD_W - 20, 14, COL_RED);
        draw_str_clip(14, 27, hdr, 47, COL_WHITE);

        const char *verbose = st->job_err_full[0] ? st->job_err_full : st->job_detail;
        (void)kci_draw_wrapped(12, 43, 47, 4, 12, verbose, rgb565(255, 196, 200));

        draw_str_clip(12, 98, "Disk NOT modified. Press [5] LOG for output.", 47, COL_YELLOW);
        draw_str_clip(12, 110, "Tip: [6] SOURCE toggles Local/Cached archive.", 47, COL_CYAN);
        draw_str_clip(12, 124, "Saved log: /tmp/kali-cyberdeck-installer.log", 47, COL_DIM);
        kci_draw_softkeys("HOME", "LOG", "SOURCE", "RETRY", "EXIT", 3);
        return;
    }

    /* 4-step pipeline pills */
    const char *steps[4] = { "1.Verify", "2.Download", "3.SHA256", "4.Initrd" };
    int thresholds[4] = { 5, 15, 78, 88 };
    for (int i = 0; i < 4; i++) {
        int done = st->job_done || (st->job_pct > thresholds[i] + 8);
        int act = !st->job_done && !st->job_failed && (st->job_pct >= thresholds[i]) && !done;
        uint16_t bg = done ? rgb565(14, 58, 38) : (act ? COL_SEL_BG : COL_TAB_IDLE);
        uint16_t fg = done ? COL_GREEN : (act ? COL_CYAN : COL_DIM);
        draw_badge(12 + i * 75, 26, steps[i], bg, fg, fg);
    }

    char pct_s[16];
    snprintf(pct_s, sizeof(pct_s), "%3d%%", st->job_pct);
    draw_str_2x(LCD_W - 62, 44, pct_s, st->job_done ? COL_GREEN : COL_WHITE);

    draw_str_clip(12, 48, st->job_phase, 38, COL_WHITE);
    draw_bar(12, 66, LCD_W - 24, 16, st->job_pct, st->job_done ? COL_GREEN : COL_TAB_ACT);
    draw_str_clip(12, 90, st->job_detail, 47, COL_CYAN);

    if (st->job_done) {
        draw_str_clip(12, 112, "Completed! Device is restarting if staged...", 47, COL_GREEN);
        kci_draw_softkeys("HOME", "LOG", "", "DONE", "EXIT", 3);
    } else {
        draw_str_clip(12, 112, "Downloads resume automatically if interrupted.", 47, COL_DIM);
        draw_str_clip(12, 124, "Keep CardputerZero powered until reboot.", 47, COL_YELLOW);
        kci_draw_softkeys("", "LOG", "", "", "CANCEL", -1);
    }
}

static void draw_log_screen(const struct app_state *st)
{
    fill_rect(0, 0, LCD_W, LCD_H, COL_BG);
    kci_draw_topbar("HELPER LOG", "TRACE");

    fill_rect(4, 18, LCD_W - 8, 130, COL_PANEL);
    draw_rect(4, 18, LCD_W - 8, 130, COL_BORDER);

    if (st->job_log_count == 0) {
        draw_str_clip(10, 30, "(No helper output recorded yet)", 48, COL_DIM);
    } else {
        for (int i = 0; i < st->job_log_count && i < KCI_LOG_LINES; i++) {
            uint16_t col = (i == st->job_log_count - 1 && st->job_failed) ? COL_RED : COL_TEXT;
            draw_str_clip(10, 22 + i * 12, st->job_log[i], 48, col);
        }
    }
    kci_draw_softkeys("BACK", "", "", "OK", "", 3);
}

#ifndef KCI_VERSION
#define KCI_VERSION "dev"
#endif

static void draw_help_screen(const struct app_state *st)
{
    (void)st;
    fill_rect(0, 0, LCD_W, LCD_H, COL_BG);
    kci_draw_topbar("HELP & ABOUT", "v" KCI_VERSION);

    fill_rect(6, 20, LCD_W - 12, 126, COL_PANEL);
    draw_rect(6, 20, LCD_W - 12, 126, COL_BORDER);

    draw_str_clip(12, 24, "Dual-Boot: Shrinks p2 in RAM, installs Kali", 47, COL_CYAN);
    draw_str_clip(12, 35, "  on p3 (os_prefix=kali/) + 1-key OS switch.", 47, COL_TEXT);
    draw_str_clip(12, 48, "Full Replace: Stages verified .img.xz to SD", 47, COL_YELLOW);
    draw_str_clip(12, 59, "  tail sectors & flashes 0..7GB in RAMdisk.", 47, COL_TEXT);
    draw_str_clip(12, 72, "Offline: Put .img.xz in ~/Downloads -> [5]", 47, COL_GREEN);
    draw_str_clip(12, 84, "Keys: F/X Move | Z/C Split | H Help | 4-8", 47, COL_DIM);

    /* Highlighted About / Repository inset card */
    fill_rect(10, 97, LCD_W - 20, 43, COL_BG);
    draw_rect(10, 97, LCD_W - 20, 43, COL_TAB_ACT);
    draw_str_clip(16, 102, "Project & Docs (MIT License):", 45, COL_WHITE);
    draw_str_clip(16, 114, "github.com/on-my-machine-works", 45, COL_CYAN);
    draw_str_clip(16, 126, "  /kali-on-cardputerzero", 45, COL_GREEN);

    kci_draw_softkeys("BACK", "", "", "OK", "", 3);
}

static void render_app(const struct app_state *st)
{
    switch (st->screen) {
        case SCR_HOME:     draw_home_screen(st); break;
        case SCR_SPLIT:    draw_split_screen(st); break;
        case SCR_CONFIRM:  draw_confirm_screen(st); break;
        case SCR_PASSWORD: draw_password_screen(st); break;
        case SCR_PROGRESS: draw_progress_screen(st); break;
        case SCR_LOG:      draw_log_screen(st); break;
        case SCR_HELP:     draw_help_screen(st); break;
    }
}

static void request_privileged_start(struct app_state *st)
{
    if (geteuid() == 0 || st->probe.sudo_nopasswd) {
        start_privileged_job(st, NULL);
    } else {
        memset(st->sudo_pass, 0, sizeof(st->sudo_pass));
        st->sudo_pass_len = 0;
        st->pass_err[0] = '\0';
        st->return_screen = SCR_CONFIRM;
        st->screen = SCR_PASSWORD;
    }
}

/* Generate all 5 authentic 320x170 PPM frames for Store screenshots & CI tests */
static int dump_all_screenshots(const char *out_dir)
{
    struct app_state st;
    memset(&st, 0, sizeof(st));
    setenv("KCI_SIM_BATTERY", "+88", 1);
    setenv("KCI_SIM_CLOCK", "14:20", 1);

    snprintf(st.probe.disk, sizeof(st.probe.disk), "/dev/mmcblk0");
    st.probe.disk_mb = 30436;       /* 32 GB microSD */
    st.probe.root_total_mb = 29900;
    st.probe.root_used_mb = 4820;
    st.probe.root_free_mb = 24980;
    snprintf(st.probe.net_ip, sizeof(st.probe.net_ip), "192.168.1.42");
    st.probe.sudo_nopasswd = 1;
    st.rel.checked = 1;
    st.rel.ok = 1;
    snprintf(st.rel.tag, sizeof(st.rel.tag), "v0.5.5");
    st.rel.xz_mb = 1038;
    st.rel.sig_valid = 1;
    st.stock_split_mb = 10240; /* 10.0 GiB Stock, ~19.2 GiB Kali */
    snprintf(st.status_toast, sizeof(st.status_toast), "Latest: v0.5.5 (1038 MiB, Ed25519 OK)");

    char path[512];

    /* 01: Home screen */
    st.screen = SCR_HOME;
    st.home_sel = 0;
    render_app(&st);
    snprintf(path, sizeof(path), "%s/01-home.ppm", out_dir);
    if (kci_dump_ppm(path) != 0) return 1;

    /* 02: Dual-Boot Partition Split Configurator */
    st.screen = SCR_SPLIT;
    render_app(&st);
    snprintf(path, sizeof(path), "%s/02-dualboot-split.ppm", out_dir);
    if (kci_dump_ppm(path) != 0) return 1;

    /* 03: Live Download & Ed25519/SHA256 Verification Progress */
    st.screen = SCR_PROGRESS;
    st.pending_action = ACT_DUALBOOT;
    st.job_pct = 54;
    snprintf(st.job_phase, sizeof(st.job_phase), "Downloading Kali v0.5.5");
    snprintf(st.job_detail, sizeof(st.job_detail), "698 / 1038 MiB (11.4 MiB/s)");
    render_app(&st);
    snprintf(path, sizeof(path), "%s/03-downloading.ppm", out_dir);
    if (kci_dump_ppm(path) != 0) return 1;

    /* 04: Full In-Place Replace Two-Step Safety Confirmation */
    st.screen = SCR_CONFIRM;
    st.pending_action = ACT_REPLACE;
    st.replace_armed = 0;
    render_app(&st);
    snprintf(path, sizeof(path), "%s/04-confirm-replace.ppm", out_dir);
    if (kci_dump_ppm(path) != 0) return 1;

    /* 05: Dual-Boot Installed / 1-Key OS Switcher Ready */
    st.screen = SCR_HOME;
    st.probe.dualboot_installed = 1;
    st.probe.dualboot_kali_mb = 19680;
    st.probe.root_free_mb = 5420;
    st.home_sel = 0;
    snprintf(st.status_toast, sizeof(st.status_toast), "Dual-Boot active: press [7] BOOT to enter Kali");
    render_app(&st);
    snprintf(path, sizeof(path), "%s/05-dualboot-ready.ppm", out_dir);
    if (kci_dump_ppm(path) != 0) return 1;

    return 0;
}

static int dump_all_states(const char *out_dir)
{
    if (dump_all_screenshots(out_dir) != 0)
        return 1;

    struct app_state st;
    memset(&st, 0, sizeof(st));
    setenv("KCI_SIM_BATTERY", "+100", 1);
    setenv("KCI_SIM_CLOCK", "23:59", 1);

    snprintf(st.probe.disk, sizeof(st.probe.disk), "/dev/mmcblk0");
    st.probe.disk_mb = 30436;
    st.probe.root_total_mb = 29900;
    st.probe.root_used_mb = 4820;
    st.probe.root_free_mb = 22886;
    snprintf(st.probe.net_ip, sizeof(st.probe.net_ip), "192.168.100.208");
    snprintf(st.probe.local_xz, sizeof(st.probe.local_xz),
             "/var/tmp/kali-cyberdeck-installer/kali-cardputerzero-arm64.img.xz");
    snprintf(st.probe.cached_tag, sizeof(st.probe.cached_tag), "v0.5.5");
    st.stock_split_mb = 7168;

    char path[512];

    /* 06: Confirm Dual-Boot */
    st.screen = SCR_CONFIRM;
    st.pending_action = ACT_DUALBOOT;
    render_app(&st);
    snprintf(path, sizeof(path), "%s/06-confirm-dualboot.ppm", out_dir);
    if (kci_dump_ppm(path) != 0) return 1;

    /* 07: Confirm Boot Kali */
    st.pending_action = ACT_BOOT_KALI;
    render_app(&st);
    snprintf(path, sizeof(path), "%s/07-confirm-boot-kali.ppm", out_dir);
    if (kci_dump_ppm(path) != 0) return 1;

    /* 08: Confirm Remove Dual-Boot */
    st.pending_action = ACT_REMOVE_DUALBOOT;
    render_app(&st);
    snprintf(path, sizeof(path), "%s/08-confirm-remove.ppm", out_dir);
    if (kci_dump_ppm(path) != 0) return 1;

    /* 09: Confirm Replace Armed */
    st.pending_action = ACT_REPLACE;
    st.replace_armed = 1;
    render_app(&st);
    snprintf(path, sizeof(path), "%s/09-confirm-replace-armed.ppm", out_dir);
    if (kci_dump_ppm(path) != 0) return 1;

    /* 10: Sudo Password Modal */
    st.screen = SCR_PASSWORD;
    st.sudo_pass_len = 16;
    render_app(&st);
    snprintf(path, sizeof(path), "%s/10-sudo-password.ppm", out_dir);
    if (kci_dump_ppm(path) != 0) return 1;

    /* 11: Verbose Error Diagnostic Screen */
    st.screen = SCR_PROGRESS;
    st.pending_action = ACT_DUALBOOT;
    st.job_failed = 1;
    st.job_pct = 4;
    st.job_exit_code = 1;
    snprintf(st.job_phase, sizeof(st.job_phase), "Checking latest release");
    snprintf(st.job_err_full, sizeof(st.job_err_full),
             "GitHub API HTTP 403 (rate-limited). Toggle [6] SOURCE to use cached/local .img.xz, or wait a few minutes.");
    append_job_log(&st, "[4%] Checking latest release: Verify Ed25519...");
    append_job_log(&st, st.job_err_full);
    render_app(&st);
    snprintf(path, sizeof(path), "%s/11-verbose-error.ppm", out_dir);
    if (kci_dump_ppm(path) != 0) return 1;

    /* 12: Helper Log Viewer */
    st.screen = SCR_LOG;
    render_app(&st);
    snprintf(path, sizeof(path), "%s/12-helper-log.ppm", out_dir);
    if (kci_dump_ppm(path) != 0) return 1;

    /* 13: Help & Guide Screen */
    st.screen = SCR_HELP;
    render_app(&st);
    snprintf(path, sizeof(path), "%s/13-help.ppm", out_dir);
    if (kci_dump_ppm(path) != 0) return 1;

    return 0;
}

int main(int argc, char **argv)
{
    signal(SIGINT, on_term_sig);
    signal(SIGTERM, on_term_sig);

    if (argc >= 3 && strcmp(argv[1], "--dump-screenshots") == 0) {
        return dump_all_screenshots(argv[2]);
    }
    if (argc >= 3 && strcmp(argv[1], "--dump-all-states") == 0) {
        return dump_all_states(argv[2]);
    }

    struct app_state st;
    memset(&st, 0, sizeof(st));
    st.job_pid = -1;
    st.job_out_fd = -1;
    run_probe(&st);

    const char *env_ppm = getenv("KCI_DUMP_PPM");
    if (env_ppm && *env_ppm) {
        render_app(&st);
        return kci_dump_ppm(env_ppm);
    }

    struct kci_fb fb;
    if (kci_fb_open(&fb) != 0) {
        fprintf(stderr, "kali-cyberdeck-installer: unable to open 320x170 framebuffer\n");
        return 1;
    }

    int in_fds[KCI_MAX_INPUT_FDS];
    int in_tca[KCI_MAX_INPUT_FDS];
    int nfds = kci_inputs_open(in_fds, KCI_MAX_INPUT_FDS);
    for (int i = 0; i < nfds; i++)
        in_tca[i] = kci_is_tca8418_fd(in_fds[i]);

    char sym_map[KCI_TCA8418_SYM_MAX];
    kci_tca8418_sym_defaults(sym_map);

    int shift_down = 0;
    double esc_down_at = 0.0;

    render_app(&st);
    kci_fb_blit(&fb);

    while (!g_quit) {
        if (st.screen == SCR_PROGRESS && (st.job_pid > 0 || st.job_out_fd >= 0)) {
            poll_job(&st);
        }

        if (esc_down_at > 0.0 && (kci_mono_sec() - esc_down_at) >= 2.2) {
            if (st.job_pid > 0) cancel_job(&st);
            break;
        }

        struct pollfd pfds[KCI_MAX_INPUT_FDS + 1];
        int np = 0;
        for (int i = 0; i < nfds; i++) {
            pfds[np].fd = in_fds[i];
            pfds[np].events = POLLIN;
            pfds[np].revents = 0;
            np++;
        }
        if (st.job_out_fd >= 0) {
            pfds[np].fd = st.job_out_fd;
            pfds[np].events = POLLIN;
            pfds[np].revents = 0;
            np++;
        }

        int r = poll(pfds, (nfds_t)np, (st.job_pid > 0) ? 100 : 250);
        if (r < 0 && errno == EINTR) continue;

        for (int i = 0; i < nfds; i++) {
            if (!(pfds[i].revents & POLLIN)) continue;
            struct input_event ev;
            while (read(in_fds[i], &ev, sizeof(ev)) == (ssize_t)sizeof(ev)) {
                if (ev.type != EV_KEY) continue;

                if (ev.code == KEY_LEFTSHIFT || ev.code == KEY_RIGHTSHIFT) {
                    shift_down = (ev.value != 0);
                    continue;
                }
                if (ev.code == KEY_ESC) {
                    if (ev.value == 1) esc_down_at = kci_mono_sec();
                    else if (ev.value == 0) esc_down_at = 0.0;
                }

                /* Act on key press (1) and hold-repeat (2) for navigation */
                if (ev.value == 0) continue;

                if (st.screen == SCR_PASSWORD) {
                    if (ev.code == KEY_ESC || (ev.code == KEY_4 && !shift_down)) {
                        memset(st.sudo_pass, 0, sizeof(st.sudo_pass));
                        st.sudo_pass_len = 0;
                        st.screen = st.return_screen;
                    } else if (ev.code == KEY_BACKSPACE) {
                        if (st.sudo_pass_len > 0)
                            st.sudo_pass[--st.sudo_pass_len] = '\0';
                    } else if (ev.code == KEY_ENTER) {
                        if (verify_sudo_password(st.sudo_pass)) {
                            char tmp_pass[128];
                            memcpy(tmp_pass, st.sudo_pass, sizeof(tmp_pass));
                            memset(st.sudo_pass, 0, sizeof(st.sudo_pass));
                            st.sudo_pass_len = 0;
                            start_privileged_job(&st, tmp_pass);
                            memset(tmp_pass, 0, sizeof(tmp_pass));
                        } else {
                            snprintf(st.pass_err, sizeof(st.pass_err), "Incorrect password; try again");
                            memset(st.sudo_pass, 0, sizeof(st.sudo_pass));
                            st.sudo_pass_len = 0;
                        }
                    } else if (ev.value == 1) {
                        int ch = kci_evdev_to_ascii(sym_map, in_tca[i], ev.code, shift_down);
                        if (ch >= 32 && ch <= 126 && st.sudo_pass_len + 1 < (int)sizeof(st.sudo_pass)) {
                            st.sudo_pass[st.sudo_pass_len++] = (char)ch;
                            st.sudo_pass[st.sudo_pass_len] = '\0';
                        }
                    }
                    continue;
                }

                /* Non-text screens */
                int code = ev.code;
                if (st.screen == SCR_HOME) {
                    int max_items = st.probe.dualboot_installed ? 3 : 2;
                    if (code == KEY_UP || code == KEY_F) {
                        st.home_sel = (st.home_sel + max_items - 1) % max_items;
                    } else if (code == KEY_DOWN || code == KEY_X) {
                        st.home_sel = (st.home_sel + 1) % max_items;
                    } else if (code == KEY_4) {
                        snprintf(st.status_toast, sizeof(st.status_toast), "Querying GitHub Releases...");
                        render_app(&st);
                        kci_fb_blit(&fb);
                        run_check_release(&st);
                    } else if (code == KEY_5) {
                        if (!st.source_local && !st.probe.local_xz[0]) {
                            snprintf(st.status_toast, sizeof(st.status_toast),
                                     "No local .img.xz in ~/Downloads or /media");
                        } else {
                            st.source_local = !st.source_local;
                            snprintf(st.status_toast, sizeof(st.status_toast),
                                     st.source_local ? "Source: Local .img.xz" : "Source: Online GitHub Release");
                        }
                    } else if (code == KEY_H) {
                        st.screen = SCR_HELP;
                    } else if (code == KEY_6) {
                        if (!st.probe.dualboot_installed && st.home_sel == 0) {
                            st.screen = SCR_SPLIT;
                        } else {
                            st.screen = SCR_HELP;
                        }
                    } else if (code == KEY_7 || code == KEY_ENTER) {
                        if (st.probe.dualboot_installed) {
                            if (st.home_sel == 0) st.pending_action = ACT_BOOT_KALI;
                            else if (st.home_sel == 1) st.pending_action = ACT_DUALBOOT;
                            else st.pending_action = ACT_REMOVE_DUALBOOT;
                            st.screen = SCR_CONFIRM;
                        } else if (st.home_sel == 0) {
                            if (!dualboot_fits(&st)) {
                                snprintf(st.status_toast, sizeof(st.status_toast),
                                         "Card too full for Dual-Boot; use Full Replace");
                            } else {
                                st.pending_action = ACT_DUALBOOT;
                                st.screen = SCR_SPLIT;
                            }
                        } else {
                            if (!replace_fits(&st)) {
                                snprintf(st.status_toast, sizeof(st.status_toast),
                                         "SD card <16GB; cannot stage Full Replace");
                            } else {
                                st.pending_action = ACT_REPLACE;
                                st.replace_armed = 0;
                                st.screen = SCR_CONFIRM;
                            }
                        }
                    } else if (code == KEY_8 || (code == KEY_Q && ev.value == 1)) {
                        g_quit = 1;
                    }
                } else if (st.screen == SCR_SPLIT) {
                    if (code == KEY_LEFT || code == KEY_Z || code == KEY_4) {
                        st.stock_split_mb -= 1024;
                        clamp_split_mb(&st);
                    } else if (code == KEY_RIGHT || code == KEY_C || code == KEY_6) {
                        st.stock_split_mb += 1024;
                        clamp_split_mb(&st);
                    } else if (code == KEY_5) {
                        st.stock_split_mb = 0;
                        clamp_split_mb(&st);
                    } else if (code == KEY_7 || code == KEY_ENTER) {
                        st.pending_action = ACT_DUALBOOT;
                        st.screen = SCR_CONFIRM;
                    } else if (code == KEY_8 || code == KEY_ESC) {
                        st.screen = SCR_HOME;
                    }
                } else if (st.screen == SCR_CONFIRM) {
                    if (code == KEY_4 || code == KEY_8 || code == KEY_ESC) {
                        st.replace_armed = 0;
                        st.screen = SCR_HOME;
                    } else if (code == KEY_5) {
                        if (st.pending_action == ACT_REPLACE)
                            st.replace_armed = !st.replace_armed;
                        else if (st.pending_action == ACT_DUALBOOT)
                            st.screen = SCR_SPLIT;
                    } else if (code == KEY_7 || code == KEY_ENTER) {
                        if (st.pending_action == ACT_REPLACE && !st.replace_armed) {
                            /* Require explicit [5] ARM step first */
                        } else {
                            request_privileged_start(&st);
                        }
                    }
                } else if (st.screen == SCR_PROGRESS) {
                    if (code == KEY_5 || code == KEY_L) {
                        st.return_screen = SCR_PROGRESS;
                        st.screen = SCR_LOG;
                    } else if (st.job_pid > 0) {
                        if (code == KEY_8 || code == KEY_ESC) {
                            cancel_job(&st);
                        }
                    } else {
                        if (code == KEY_4 || (st.job_done && (code == KEY_7 || code == KEY_ENTER))) {
                            st.screen = SCR_HOME;
                        } else if (st.job_failed && code == KEY_6 && st.probe.local_xz[0]) {
                            st.source_local = !st.source_local;
                            snprintf(st.job_err_full, sizeof(st.job_err_full),
                                     "Switched source to %s (%.140s). Press [7] RETRY to start.",
                                     st.source_local ? "Local .img.xz" : "Online GitHub",
                                     st.probe.local_xz);
                        } else if (st.job_failed && (code == KEY_7 || code == KEY_ENTER)) {
                            request_privileged_start(&st);
                        } else if (code == KEY_8 || code == KEY_Q) {
                            g_quit = 1;
                        }
                    }
                } else if (st.screen == SCR_LOG) {
                    if (code == KEY_4 || code == KEY_5 || code == KEY_7 ||
                        code == KEY_8 || code == KEY_ESC || code == KEY_ENTER) {
                        st.screen = st.return_screen;
                    }
                } else if (st.screen == SCR_HELP) {
                    if (code == KEY_4 || code == KEY_6 || code == KEY_7 || code == KEY_8 ||
                        code == KEY_H || code == KEY_ESC || code == KEY_ENTER) {
                        st.screen = SCR_HOME;
                    }
                }
            }
        }

        render_app(&st);
        kci_fb_blit(&fb);
    }

    if (st.job_pid > 0) cancel_job(&st);
    kci_inputs_close(in_fds, nfds);
    kci_fb_close(&fb, 1);
    return 0;
}
