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
#include <arpa/inet.h>
#include <ifaddrs.h>
#include <net/if.h>
#include <netdb.h>
#include <sys/socket.h>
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

enum net_state {
    NET_OFFLINE = 0,
    NET_CHECKING,
    NET_LAN_ONLY,
    NET_ONLINE
};

struct sys_probe {
    char disk[64];
    long disk_mb;
    char root_dev[64];
    long root_total_mb;
    long root_used_mb;
    long root_free_mb;
    long cache_xz_mb;
    long root_used_inodes;
    long root_total_inodes;
    long ext4_errors_count;
    int mbg_valid;
    long mbg_span_mb;
    long mbg_buckets[64];
    int dualboot_installed;
    long dualboot_kali_mb;
    char dualboot_tag[32];
    char active_boot[16];
    char net_ip[48];
    char net_iface[24];
    int net_has_route;
    int sudo_nopasswd;
    char local_xz[256];
    char cached_tag[32];
};

enum risk_tier {
    RISK_SAFE = 0,      /* Green: RECOMMEND */
    RISK_CAUTION = 1,   /* Yellow: CAUTION (two-step lock + >=60% bat or USB-C) */
    RISK_NOT_REC = 2,   /* Orange: USE PC! (slow/heavy shrink; USB-C + lock required) */
    RISK_BLOCKED = 3    /* Red: USE PC! (hard-blocked OOM / ext4 error hazard) */
};

struct install_eval {
    enum risk_tier tier;
    long reloc_mb;
    int est_min_lo;
    int est_min_hi;
    int require_charger;
    int min_battery_pct;
    char badge[16];
    char reason[80];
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
    int dualboot_armed;     /* Two-step safety lock for Caution / Heavy Dual-Boot shrink */
    int replace_armed;      /* Two-step safety lock for Full Replace */
    int anim_tick;

    struct sys_probe probe;
    struct rel_info rel;

    /* Live network & internet reachability state */
    enum net_state net_state;
    pid_t net_probe_pid;
    int net_probe_fd;
    double last_route_poll;
    double last_reach_probe;

    /* Async non-blocking [4] CHECK release query */
    pid_t check_pid;
    int check_fd;
    char check_line_buf[384];
    size_t check_line_len;
    char check_status[64];
    struct rel_info check_tmp;

    /* Password modal */
    char sudo_pass[128];
    int sudo_pass_len;
    char pass_err[64];

#define KCI_LOG_CAP 64
#define KCI_LOG_VIEW 10
#define KCI_LOG_FILE_MAX_B 16384
#define KCI_LOG_FILE_KEEP_B 4096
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
    double job_started_at;
    double cancel_arm_until;
    char job_phase[64];
    char job_detail[64];
    char job_err_full[256];
    char job_log[KCI_LOG_CAP][56];
    uint8_t job_log_kind[KCI_LOG_CAP];
    int job_log_head;
    int job_log_count;
    int log_scroll;
    int job_prog_active;
    char job_prog_phase[64];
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

static long net_stock_used_mb(const struct sys_probe *p)
{
    long used = p->root_used_mb;
    if (p->cache_xz_mb > 0 && used > p->cache_xz_mb + 512) {
        long cand = used - p->cache_xz_mb;
        /* Only exclude cached .img.xz when Dual-Boot p3 has room for SD-tail evacuation (>=7.1 GiB) */
        if (p->disk_mb - 513 - (cand + 1280) >= 7296)
            used = cand;
    }
    return (used > 512) ? used : 512;
}

static long split_step_mb(long disk_mb)
{
    if (disk_mb >= 180000) return 4096; /* >= 200 GB decimal SD (~186 GiB): 4 GiB steps */
    if (disk_mb >= 60000)  return 2048; /* >= 64 GB decimal SD (~59 GiB): 2 GiB steps */
    return 1024;                        /* < 64 GB SD: 1 GiB steps */
}

static void clamp_split_mb(struct app_state *st)
{
    long net_used = net_stock_used_mb(&st->probe);
    long min_stock = net_used + 1280;
    if (min_stock < 3584) min_stock = 3584;
    long max_stock = st->probe.disk_mb - 513 - 6144; /* Leave >= 6.0 GiB for Kali p3 */
    if (max_stock < min_stock)
        max_stock = min_stock;

    if (st->stock_split_mb <= 0) {
        /* Scale default Stock split on large cards (~35% Stock / ~65% Kali, or used + 3 GiB)
         * so 128-512 GB cards are not needlessly crammed down to ~7.5 GiB by default. */
        long def = net_used + 3072;
        long pct35 = ((st->probe.disk_mb - 513) * 35L) / 100L;
        if (pct35 > def) def = pct35;
        if (def < min_stock) def = min_stock;
        if (def > max_stock) def = max_stock;
        long align = (st->probe.disk_mb >= 65536) ? 1024 : 512;
        st->stock_split_mb = (def / align) * align;
        if (st->stock_split_mb < min_stock) st->stock_split_mb = min_stock;
    }
    if (st->stock_split_mb < min_stock) st->stock_split_mb = min_stock;
    if (st->stock_split_mb > max_stock) st->stock_split_mb = max_stock;
}

static int dualboot_fits(const struct app_state *st)
{
    long min_stock = net_stock_used_mb(&st->probe) + 1280;
    if (min_stock < 3584) min_stock = 3584;
    long avail_kali = st->probe.disk_mb - 513 - min_stock;
    return (avail_kali >= 6144) ? 1 : 0;
}

static int replace_fits(const struct app_state *st)
{
    return (st->probe.disk_mb >= 6144) ? 1 : 0;
}

static long estimate_reloc_mb(const struct sys_probe *p, long split_mb)
{
    if (split_mb <= 0) return 0;
    if (p->mbg_valid && p->mbg_span_mb > 0) {
        long span = p->mbg_span_mb;
        if (p->root_total_mb > span) span = p->root_total_mb;
        long reloc = 0;
        for (int b = 0; b < 64; b++) {
            long b_lo = (b * span) / 64;
            long b_hi = ((b + 1) * span) / 64;
            long val = p->mbg_buckets[b];
            if (val <= 0 || b_hi <= split_mb)
                continue;
            if (b_lo >= split_mb) {
                reloc += val;
            } else if (b_hi > b_lo) {
                reloc += (val * (b_hi - split_mb)) / (b_hi - b_lo);
            }
        }
        return reloc;
    }
    long net_used = net_stock_used_mb(p);
    long p2_tot = (p->root_total_mb > 0) ? p->root_total_mb : (p->disk_mb - 513);
    if (p2_tot > split_mb && net_used > 4608) {
        return ((net_used - 4608) * (p2_tot - split_mb)) / p2_tot;
    }
    return 0;
}

static void evaluate_dualboot(const struct app_state *st, long split_mb, struct install_eval *ev)
{
    memset(ev, 0, sizeof(*ev));
    const struct sys_probe *p = &st->probe;
    long disk_mb = p->disk_mb;
    if (split_mb <= 0) split_mb = st->stock_split_mb;

    long reloc = estimate_reloc_mb(p, split_mb);
    ev->reloc_mb = reloc;

    /* Calibrated CardputerZero BCM2710A1 + single 50 MHz 4-bit SDIO bus model */
    double lo = 5.5; /* Boot, SHA-256, 4.3 GiB xz stream, config/UUID sync */
    double hi = 7.5;
    if (disk_mb - 513 - split_mb >= 6656) {
        lo += 1.2; /* 32 MiB burst SD-tail evacuation + staged SHA-256 verify */
        hi += 1.8;
    }
    /* Block-group table scan (~1,520 groups on 200 GB) */
    lo += (double)disk_mb / 260000.0;
    hi += (double)disk_mb / 150000.0;
    /* Physical single-bus block relocation (~3.5 MB/s best .. ~2.0 MB/s TLC FTL worst) */
    lo += (double)reloc / 210.0;
    hi += (double)reloc / 120.0;
    /* High-group inode & directory Pass-4 fsync overhead */
    if (p->root_used_inodes > 150000 && disk_mb > split_mb && disk_mb > 0) {
        double moved_ino_k = ((double)(p->root_used_inodes - 150000) / 1000.0) *
                             ((double)(disk_mb - split_mb) / (double)disk_mb);
        lo += moved_ino_k / 120.0;
        hi += moved_ino_k / 55.0;
    }

    ev->est_min_lo = (int)(lo + 0.5);
    ev->est_min_hi = (int)(hi + 0.9);
    if (ev->est_min_lo < 6) ev->est_min_lo = 6;
    if (ev->est_min_hi < ev->est_min_lo + 2) ev->est_min_hi = ev->est_min_lo + 2;

    if (p->ext4_errors_count > 0) {
        ev->tier = RISK_BLOCKED;
        snprintf(ev->badge, sizeof(ev->badge), "USE PC!");
        snprintf(ev->reason, sizeof(ev->reason),
                 "Ext4 errors on Stock p2 (%ld)! Back up & flash from PC.", p->ext4_errors_count);
        return;
    }
    if (disk_mb > 532480) {
        ev->tier = RISK_BLOCKED;
        snprintf(ev->badge, sizeof(ev->badge), "USE PC!");
        snprintf(ev->reason, sizeof(ev->reason),
                 "SD >512 GiB risks 512MB RAMdisk OOM! Flash from a PC.");
        return;
    }
    if (p->root_used_inodes > 850000) {
        ev->tier = RISK_BLOCKED;
        snprintf(ev->badge, sizeof(ev->badge), "USE PC!");
        snprintf(ev->reason, sizeof(ev->reason),
                 "%ldk files (>850k) risks 512MB RAM OOM! Flash from PC.",
                 p->root_used_inodes / 1000);
        return;
    }

    if (reloc > 16384 || ev->est_min_hi > 30) {
        ev->tier = RISK_NOT_REC;
        ev->require_charger = 1;
        ev->min_battery_pct = 60;
        snprintf(ev->badge, sizeof(ev->badge), "USE PC!");
        snprintf(ev->reason, sizeof(ev->reason),
                 "Not recommended (~%.1fG move, >30m). Widen p2 or use PC.",
                 (double)reloc / 1024.0);
        return;
    }

    if (disk_mb > 262144 || reloc >= 6144 || p->root_used_inodes >= 350000 || ev->est_min_hi > 15) {
        ev->tier = RISK_CAUTION;
        ev->require_charger = 0;
        ev->min_battery_pct = 60;
        snprintf(ev->badge, sizeof(ev->badge), "CAUTION");
        snprintf(ev->reason, sizeof(ev->reason),
                 "Long in-place shrink; keep USB-C power & never cut power.");
        return;
    }

    ev->tier = RISK_SAFE;
    ev->require_charger = 0;
    ev->min_battery_pct = (disk_mb >= 120000) ? 50 : 35;
    snprintf(ev->badge, sizeof(ev->badge), "RECOMMEND");
    snprintf(ev->reason, sizeof(ev->reason),
             "Stock PARTUUIDs & user files stay 100%% intact.");
}

static void evaluate_replace(const struct app_state *st, struct install_eval *ev)
{
    memset(ev, 0, sizeof(*ev));
    const struct sys_probe *p = &st->probe;
    long tail_reloc = p->mbg_valid ? p->mbg_buckets[63] : 0;
    double lo = 6.5 + (double)tail_reloc / 210.0;
    double hi = 9.0 + (double)tail_reloc / 120.0;
    ev->reloc_mb = tail_reloc;
    ev->est_min_lo = (int)(lo + 0.5);
    ev->est_min_hi = (int)(hi + 0.9);
    if (ev->est_min_hi < ev->est_min_lo + 2) ev->est_min_hi = ev->est_min_lo + 2;

    if (p->disk_mb > 532480) {
        ev->tier = RISK_CAUTION;
        ev->min_battery_pct = 60;
        snprintf(ev->badge, sizeof(ev->badge), "CAUTION");
        snprintf(ev->reason, sizeof(ev->reason), ">512G SD: PC flash recommended if p2 is full.");
    } else {
        ev->tier = RISK_SAFE;
        ev->min_battery_pct = (p->disk_mb >= 128000) ? 50 : 35;
        snprintf(ev->badge, sizeof(ev->badge), "ERASES SD");
        snprintf(ev->reason, sizeof(ev->reason), "Stages .img.xz to SD tail & flashes Kali.");
    }
}

enum app_log_kind {
    ALOG_INFO = 0,
    ALOG_STAGE = 1,
    ALOG_OK = 2,
    ALOG_ERR = 3,
    ALOG_DIM = 4
};

static void append_job_log_kind(struct app_state *st, const char *raw, int persist_tmp, enum app_log_kind kind);

static void parse_mbg_buckets(const char *csv, long out[64])
{
    for (int i = 0; i < 64; i++) out[i] = 0;
    if (!csv || !*csv) return;
    const char *p = csv;
    for (int i = 0; i < 64 && *p; i++) {
        char *end = NULL;
        long v = strtol(p, &end, 10);
        if (end == p) break;
        out[i] = (v > 0) ? v : 0;
        p = (*end == ',') ? (end + 1) : end;
    }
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

    char line[512];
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
        else if (strcmp(k, "CACHE_XZ_MB") == 0) st->probe.cache_xz_mb = atol(v);
        else if (strcmp(k, "ROOT_USED_INODES") == 0) st->probe.root_used_inodes = atol(v);
        else if (strcmp(k, "ROOT_TOTAL_INODES") == 0) st->probe.root_total_inodes = atol(v);
        else if (strcmp(k, "EXT4_ERRORS_COUNT") == 0) st->probe.ext4_errors_count = atol(v);
        else if (strcmp(k, "MBG_VALID") == 0) st->probe.mbg_valid = atoi(v);
        else if (strcmp(k, "MBG_SPAN_MB") == 0) st->probe.mbg_span_mb = atol(v);
        else if (strcmp(k, "MBG_BUCKETS") == 0) parse_mbg_buckets(v, st->probe.mbg_buckets);
        else if (strcmp(k, "DUALBOOT_INSTALLED") == 0) st->probe.dualboot_installed = atoi(v);
        else if (strcmp(k, "DUALBOOT_KALI_MB") == 0) st->probe.dualboot_kali_mb = atol(v);
        else if (strcmp(k, "DUALBOOT_TAG") == 0) snprintf(st->probe.dualboot_tag, sizeof(st->probe.dualboot_tag), "%.30s", v);
        else if (strcmp(k, "ACTIVE_BOOT") == 0) snprintf(st->probe.active_boot, sizeof(st->probe.active_boot), "%s", v);
        else if (strcmp(k, "NET_IP") == 0) snprintf(st->probe.net_ip, sizeof(st->probe.net_ip), "%s", v);
        else if (strcmp(k, "NET_IFACE") == 0) snprintf(st->probe.net_iface, sizeof(st->probe.net_iface), "%s", v);
        else if (strcmp(k, "NET_HAS_ROUTE") == 0) st->probe.net_has_route = atoi(v);
        else if (strcmp(k, "SUDO_NOPASSWD") == 0) st->probe.sudo_nopasswd = atoi(v);
        else if (strcmp(k, "LOCAL_XZ") == 0) snprintf(st->probe.local_xz, sizeof(st->probe.local_xz), "%s", v);
        else if (strcmp(k, "CACHED_TAG") == 0) snprintf(st->probe.cached_tag, sizeof(st->probe.cached_tag), "%s", v);
    }
    pclose(fp);
    clamp_split_mb(st);

    if (st->probe.disk_mb > 0 && st->job_pid <= 0) {
        char pl1[160], pl2[160];
        snprintf(pl1, sizeof(pl1), "Probe: %s (%.1f GiB), p2 used %.1fG / free %.1fG",
                 st->probe.disk, (double)st->probe.disk_mb / 1024.0,
                 (double)st->probe.root_used_mb / 1024.0,
                 (double)st->probe.root_free_mb / 1024.0);
        append_job_log_kind(st, pl1, 0, ALOG_INFO);
        snprintf(pl2, sizeof(pl2), "Ext4: inodes=%ldk, err=%ld, mbg=%s, cache=%ldM",
                 st->probe.root_used_inodes / 1000, st->probe.ext4_errors_count,
                 st->probe.mbg_valid ? "ok" : "n/a", st->probe.cache_xz_mb);
        append_job_log_kind(st, pl2, 0, ALOG_INFO);
    }

    if (!st->probe.net_ip[0])
        st->net_state = NET_OFFLINE;
    else if (!st->probe.net_has_route)
        st->net_state = NET_LAN_ONLY;
    else
        st->net_state = NET_CHECKING;

    if (st->probe.local_xz[0] && !st->probe.net_has_route) {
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

static void stop_net_probe(struct app_state *st)
{
    if (st->net_probe_pid > 0) {
        kill(st->net_probe_pid, SIGKILL);
        waitpid(st->net_probe_pid, NULL, 0);
        st->net_probe_pid = -1;
    }
    if (st->net_probe_fd >= 0) {
        close(st->net_probe_fd);
        st->net_probe_fd = -1;
    }
}

static int tcp_reach_443(const char *host, int timeout_ms)
{
    struct addrinfo hints, *res = NULL, *rp;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_UNSPEC;
    hints.ai_socktype = SOCK_STREAM;
    if (getaddrinfo(host, "443", &hints, &res) != 0 || !res)
        return 0;

    int ok = 0;
    for (rp = res; rp != NULL && !ok; rp = rp->ai_next) {
        int s = socket(rp->ai_family, rp->ai_socktype | SOCK_NONBLOCK | SOCK_CLOEXEC, rp->ai_protocol);
        if (s < 0) continue;
        int cr = connect(s, rp->ai_addr, rp->ai_addrlen);
        if (cr == 0) {
            ok = 1;
        } else if (errno == EINPROGRESS) {
            struct pollfd pfd = { .fd = s, .events = POLLOUT, .revents = 0 };
            if (poll(&pfd, 1, timeout_ms) > 0 && (pfd.revents & POLLOUT)) {
                int serr = 0;
                socklen_t slen = sizeof(serr);
                if (getsockopt(s, SOL_SOCKET, SO_ERROR, &serr, &slen) == 0 && serr == 0)
                    ok = 1;
            }
        }
        close(s);
    }
    freeaddrinfo(res);
    return ok;
}

static void start_net_probe(struct app_state *st)
{
    if (st->net_probe_pid > 0 || !st->probe.net_has_route || !st->probe.net_ip[0])
        return;
    int pfd[2];
    if (pipe(pfd) != 0)
        return;

    pid_t pid = fork();
    if (pid < 0) {
        close(pfd[0]);
        close(pfd[1]);
        return;
    }
    if (pid == 0) {
        close(pfd[0]);
        alarm(4);
        int online = tcp_reach_443("api.github.com", 2000) ||
                     tcp_reach_443("github.com", 1500);
        const char *msg = online ? "ONLINE\n" : "LAN\n";
        ssize_t wr = write(pfd[1], msg, strlen(msg));
        (void)wr;
        close(pfd[1]);
        _exit(0);
    }
    close(pfd[1]);
    int fl = fcntl(pfd[0], F_GETFL, 0);
    if (fl >= 0) fcntl(pfd[0], F_SETFL, fl | O_NONBLOCK);
    st->net_probe_pid = pid;
    st->net_probe_fd = pfd[0];
    st->last_reach_probe = kci_mono_sec();
}

static void poll_net_probe(struct app_state *st)
{
    if (st->net_probe_fd >= 0) {
        char buf[32];
        ssize_t n = read(st->net_probe_fd, buf, sizeof(buf) - 1);
        if (n > 0) {
            buf[n] = '\0';
            if (strncmp(buf, "ONLINE", 6) == 0) {
                st->net_state = NET_ONLINE;
            } else if (st->probe.net_ip[0]) {
                st->net_state = NET_LAN_ONLY;
            } else {
                st->net_state = NET_OFFLINE;
            }
        }
    }
    if (st->net_probe_pid > 0) {
        int wst = 0;
        if (waitpid(st->net_probe_pid, &wst, WNOHANG) == st->net_probe_pid) {
            st->net_probe_pid = -1;
            if (st->net_probe_fd >= 0) {
                close(st->net_probe_fd);
                st->net_probe_fd = -1;
            }
            if (st->net_state == NET_CHECKING)
                st->net_state = st->probe.net_ip[0] ? NET_LAN_ONLY : NET_OFFLINE;
        }
    }
}

/* Zero-fork kernel routing table + interface lookup (<0.05 ms) */
static void refresh_local_network(struct app_state *st, int allow_spawn)
{
    char new_ip[48] = "";
    char new_if[24] = "";
    int has_route = 0;

    int usock = socket(AF_INET, SOCK_DGRAM | SOCK_CLOEXEC, 0);
    if (usock >= 0) {
        struct sockaddr_in dst;
        memset(&dst, 0, sizeof(dst));
        dst.sin_family = AF_INET;
        dst.sin_port = htons(443);
        (void)inet_pton(AF_INET, "1.1.1.1", &dst.sin_addr);
        if (connect(usock, (struct sockaddr *)&dst, sizeof(dst)) == 0) {
            struct sockaddr_in local;
            socklen_t llen = sizeof(local);
            if (getsockname(usock, (struct sockaddr *)&local, &llen) == 0 &&
                local.sin_addr.s_addr != htonl(INADDR_LOOPBACK) &&
                local.sin_addr.s_addr != 0) {
                if (inet_ntop(AF_INET, &local.sin_addr, new_ip, sizeof(new_ip)))
                    has_route = 1;
            }
        }
        close(usock);
    }

    struct ifaddrs *ifa = NULL;
    if (getifaddrs(&ifa) == 0 && ifa) {
        char fallback_ip[48] = "";
        char fallback_if[24] = "";
        int fallback_prio = -1;
        for (struct ifaddrs *p = ifa; p != NULL; p = p->ifa_next) {
            if (!p->ifa_addr || p->ifa_addr->sa_family != AF_INET)
                continue;
            if (!(p->ifa_flags & IFF_UP) || (p->ifa_flags & IFF_LOOPBACK))
                continue;
            char cand[48] = "";
            const struct sockaddr_in *sin = (const struct sockaddr_in *)p->ifa_addr;
            if (!inet_ntop(AF_INET, &sin->sin_addr, cand, sizeof(cand)))
                continue;
            if (strncmp(cand, "169.254.", 8) == 0)
                continue;
            if (has_route && strcmp(cand, new_ip) == 0) {
                snprintf(new_if, sizeof(new_if), "%.22s", p->ifa_name);
                break;
            }
            int prio = (strncmp(p->ifa_name, "wl", 2) == 0 || strncmp(p->ifa_name, "eth", 3) == 0 ||
                        strncmp(p->ifa_name, "en", 2) == 0 || strncmp(p->ifa_name, "lan", 3) == 0) ? 2 : 1;
            if (prio > fallback_prio) {
                fallback_prio = prio;
                snprintf(fallback_ip, sizeof(fallback_ip), "%s", cand);
                snprintf(fallback_if, sizeof(fallback_if), "%.22s", p->ifa_name);
            }
        }
        freeifaddrs(ifa);
        if (!has_route && fallback_ip[0]) {
            snprintf(new_ip, sizeof(new_ip), "%s", fallback_ip);
            snprintf(new_if, sizeof(new_if), "%s", fallback_if);
        }
    }

    int changed = (strcmp(new_ip, st->probe.net_ip) != 0) ||
                  (has_route != st->probe.net_has_route);
    snprintf(st->probe.net_ip, sizeof(st->probe.net_ip), "%s", new_ip);
    snprintf(st->probe.net_iface, sizeof(st->probe.net_iface), "%s", new_if);
    st->probe.net_has_route = has_route;
    st->last_route_poll = kci_mono_sec();

    if (!new_ip[0]) {
        stop_net_probe(st);
        st->net_state = NET_OFFLINE;
        return;
    }
    if (!has_route) {
        stop_net_probe(st);
        st->net_state = NET_LAN_ONLY;
        return;
    }

    if (changed) {
        stop_net_probe(st);
        st->net_state = NET_CHECKING;
        if (allow_spawn)
            start_net_probe(st);
    } else if (allow_spawn && st->net_probe_pid <= 0 &&
               (kci_mono_sec() - st->last_reach_probe) >= 20.0) {
        start_net_probe(st);
    }
}

static void cancel_check_release(struct app_state *st, int notify)
{
    if (st->check_pid > 0) {
        kill(-st->check_pid, SIGTERM);
        kill(st->check_pid, SIGTERM);
        waitpid(st->check_pid, NULL, 0);
        st->check_pid = -1;
    }
    if (st->check_fd >= 0) {
        close(st->check_fd);
        st->check_fd = -1;
    }
    st->check_line_len = 0;
    if (notify)
        snprintf(st->status_toast, sizeof(st->status_toast), "Release check cancelled");
}

static void start_async_check_release(struct app_state *st)
{
    cancel_check_release(st, 0);
    memset(&st->check_tmp, 0, sizeof(st->check_tmp));
    st->check_tmp.checked = 1;

    int pfd[2];
    if (pipe(pfd) != 0) {
        snprintf(st->status_toast, sizeof(st->status_toast), "Failed to open pipe for release check");
        return;
    }
    const char *hlp = helper_path();
    pid_t pid = fork();
    if (pid < 0) {
        close(pfd[0]);
        close(pfd[1]);
        snprintf(st->status_toast, sizeof(st->status_toast), "Failed to start release checker");
        return;
    }
    if (pid == 0) {
        setpgid(0, 0);
        dup2(pfd[1], STDOUT_FILENO);
        int devnull = open("/dev/null", O_RDWR);
        if (devnull >= 0) {
            dup2(devnull, STDIN_FILENO);
            dup2(devnull, STDERR_FILENO);
            close(devnull);
        }
        close(pfd[0]);
        close(pfd[1]);
        setenv("KCI_CHECK_VERBOSE", "1", 1);
        execl(hlp, hlp, "check-release", (char *)NULL);
        _exit(127);
    }
    close(pfd[1]);
    int fl = fcntl(pfd[0], F_GETFL, 0);
    if (fl >= 0) fcntl(pfd[0], F_SETFL, fl | O_NONBLOCK);
    st->check_pid = pid;
    st->check_fd = pfd[0];
    st->check_line_len = 0;
    snprintf(st->check_status, sizeof(st->check_status), "Querying GitHub Releases...");
}

static void handle_check_line(struct app_state *st, char *line)
{
    if (strncmp(line, "STATUS\t", 7) == 0) {
        snprintf(st->check_status, sizeof(st->check_status), "%.58s", line + 7);
        return;
    }
    if (strncmp(line, "ERROR\t", 6) == 0) {
        snprintf(st->check_tmp.err, sizeof(st->check_tmp.err), "%.90s", line + 6);
        return;
    }
    char *eq = strchr(line, '=');
    if (!eq) return;
    *eq = '\0';
    const char *k = line;
    const char *v = eq + 1;
    if (strcmp(k, "REL_TAG") == 0)
        snprintf(st->check_tmp.tag, sizeof(st->check_tmp.tag), "%.30s", v);
    else if (strcmp(k, "REL_XZ_BYTES") == 0)
        st->check_tmp.xz_mb = (long)(strtoull(v, NULL, 10) / 1048576ULL);
    else if (strcmp(k, "REL_XZ_SHA256") == 0)
        snprintf(st->check_tmp.sha256, sizeof(st->check_tmp.sha256), "%.66s", v);
    else if (strcmp(k, "REL_SIG_VALID") == 0)
        st->check_tmp.sig_valid = atoi(v);
}

static void poll_check_release(struct app_state *st)
{
    if (st->check_fd >= 0) {
        char buf[256];
        ssize_t n;
        while ((n = read(st->check_fd, buf, sizeof(buf))) > 0) {
            for (ssize_t i = 0; i < n; i++) {
                char ch = buf[i];
                if (ch == '\n' || ch == '\r') {
                    if (st->check_line_len > 0) {
                        st->check_line_buf[st->check_line_len] = '\0';
                        handle_check_line(st, st->check_line_buf);
                        st->check_line_len = 0;
                    }
                } else if (st->check_line_len + 1 < sizeof(st->check_line_buf)) {
                    st->check_line_buf[st->check_line_len++] = ch;
                }
            }
        }
    }

    if (st->check_pid > 0) {
        int wst = 0;
        pid_t r = waitpid(st->check_pid, &wst, WNOHANG);
        if (r == st->check_pid) {
            if (st->check_line_len > 0) {
                st->check_line_buf[st->check_line_len] = '\0';
                handle_check_line(st, st->check_line_buf);
                st->check_line_len = 0;
            }
            if (st->check_fd >= 0) {
                close(st->check_fd);
                st->check_fd = -1;
            }
            st->check_pid = -1;

            int ok = (WIFEXITED(wst) && WEXITSTATUS(wst) == 0 && st->check_tmp.tag[0] != '\0');
            st->rel = st->check_tmp;
            if (ok) {
                st->rel.ok = 1;
                st->net_state = NET_ONLINE;
                snprintf(st->status_toast, sizeof(st->status_toast), "Latest: %.16s (%ld MiB, %s)",
                         st->rel.tag, st->rel.xz_mb, st->rel.sig_valid ? "Ed25519 OK" : "Unsigned");
                append_job_log_kind(st, st->status_toast, 0, ALOG_OK);
            } else if (!st->rel.err[0]) {
                snprintf(st->rel.err, sizeof(st->rel.err), "Offline or GitHub unreachable");
                snprintf(st->status_toast, sizeof(st->status_toast), "%.60s", st->rel.err);
                append_job_log_kind(st, st->rel.err, 0, ALOG_ERR);
            } else {
                snprintf(st->status_toast, sizeof(st->status_toast), "%.60s", st->rel.err);
                append_job_log_kind(st, st->rel.err, 0, ALOG_ERR);
            }
        }
    }
}

static void sanitize_log_ascii(const char *raw, char *clean, size_t cap)
{
    size_t j = 0;
    int prev_sp = 1;
    if (!raw || cap == 0) {
        if (cap > 0) clean[0] = '\0';
        return;
    }
    for (size_t i = 0; raw[i] && j + 1 < cap; i++) {
        unsigned char c = (unsigned char)raw[i];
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
}

/* Append to /tmp log file while strictly bounding tmpfs RAM usage to <= 16 KiB */
static void write_bounded_tmp_log(const char *line)
{
    if (!line || !*line) return;
    int fd = open(KCI_UI_LOG_PATH, O_RDWR | O_CREAT | O_APPEND | O_CLOEXEC, 0600);
    if (fd < 0) return;

    size_t len = strlen(line);
    ssize_t w1 = write(fd, line, len);
    ssize_t w2 = write(fd, "\n", 1);
    (void)w1;
    (void)w2;

    struct stat st;
    if (fstat(fd, &st) == 0 && st.st_size > KCI_LOG_FILE_MAX_B) {
        char keep[KCI_LOG_FILE_KEEP_B];
        off_t pos = st.st_size - KCI_LOG_FILE_KEEP_B;
        ssize_t kn = pread(fd, keep, sizeof(keep), pos);
        if (kn > 0) {
            ssize_t nl = 0;
            while (nl < kn - 1 && keep[nl] != '\n')
                nl++;
            if (keep[nl] == '\n')
                nl++;
            size_t rem = (size_t)(kn - nl);
            if (pwrite(fd, keep + nl, rem, 0) == (ssize_t)rem) {
                int trc = ftruncate(fd, (off_t)rem);
                (void)trc;
            }
        }
    }
    close(fd);
}

static void push_log_ring_row(struct app_state *st, const char *row, enum app_log_kind kind, int follow_tail)
{
    int slot;
    if (st->job_log_count < KCI_LOG_CAP) {
        slot = (st->job_log_head + st->job_log_count) % KCI_LOG_CAP;
        st->job_log_count++;
    } else {
        slot = st->job_log_head;
        st->job_log_head = (st->job_log_head + 1) % KCI_LOG_CAP;
        if (!follow_tail && st->log_scroll > 0)
            st->log_scroll--;
    }
    snprintf(st->job_log[slot], sizeof(st->job_log[slot]), "%s", row);
    st->job_log_kind[slot] = (uint8_t)kind;
}

static void append_job_log_kind(struct app_state *st, const char *raw, int persist_tmp, enum app_log_kind kind)
{
    if (!raw || !*raw) return;
    char clean[256];
    sanitize_log_ascii(raw, clean, sizeof(clean));
    if (!clean[0]) return;

    if (persist_tmp)
        write_bounded_tmp_log(clean);

    if (kind == ALOG_INFO) {
        if (strncmp(clean, "---", 3) == 0)
            kind = ALOG_DIM;
        else if (strncmp(clean, "[100%]", 6) == 0)
            kind = ALOG_OK;
        else if (clean[0] == '[')
            kind = ALOG_STAGE;
    }

    st->job_prog_active = 0;

    /* Push word-wrapped 50-char chunks into the 64-line O(1) circular ring buffer (3.5 KiB) */
    int old_max = (st->job_log_count > KCI_LOG_VIEW) ? (st->job_log_count - KCI_LOG_VIEW) : 0;
    int follow_tail = (st->log_scroll >= old_max);
    const char *p = clean;
    int first = 1;
    while (*p) {
        while (*p == ' ') p++;
        if (!*p) break;
        int limit = first ? 50 : 48;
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
        push_log_ring_row(st, row, kind, follow_tail);
        p += take;
        first = 0;
    }
    if (follow_tail) {
        st->log_scroll = (st->job_log_count > KCI_LOG_VIEW) ? (st->job_log_count - KCI_LOG_VIEW) : 0;
    }
}

static void append_job_log(struct app_state *st, const char *raw)
{
    append_job_log_kind(st, raw, 1, ALOG_INFO);
}

/* Update active phase progress in-place so 0.4s ticks never flood RAM or push history out */
static void update_job_progress_log(struct app_state *st)
{
    char raw[192], clean[192], row[56];
    if (st->job_detail[0])
        snprintf(raw, sizeof(raw), "[%d%%] %s: %s", st->job_pct, st->job_phase, st->job_detail);
    else
        snprintf(raw, sizeof(raw), "[%d%%] %s", st->job_pct, st->job_phase);
    sanitize_log_ascii(raw, clean, sizeof(clean));
    snprintf(row, sizeof(row), "%.50s", clean);
    enum app_log_kind kind = (st->job_pct >= 100) ? ALOG_OK : ALOG_STAGE;

    if (st->job_prog_active && st->job_log_count > 0 &&
        strcmp(st->job_phase, st->job_prog_phase) == 0) {
        int slot = (st->job_log_head + st->job_log_count - 1) % KCI_LOG_CAP;
        snprintf(st->job_log[slot], sizeof(st->job_log[slot]), "%s", row);
        st->job_log_kind[slot] = (uint8_t)kind;
        return;
    }

    write_bounded_tmp_log(clean);
    int old_max = (st->job_log_count > KCI_LOG_VIEW) ? (st->job_log_count - KCI_LOG_VIEW) : 0;
    int follow_tail = (st->log_scroll >= old_max);
    push_log_ring_row(st, row, kind, follow_tail);
    if (follow_tail)
        st->log_scroll = (st->job_log_count > KCI_LOG_VIEW) ? (st->job_log_count - KCI_LOG_VIEW) : 0;
    st->job_prog_active = 1;
    snprintf(st->job_prog_phase, sizeof(st->job_prog_phase), "%s", st->job_phase);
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
    st->job_started_at = kci_mono_sec();
    st->cancel_arm_until = 0.0;
    st->job_err_full[0] = '\0';
    st->job_log_head = 0;
    st->job_log_count = 0;
    st->log_scroll = 0;
    st->job_prog_active = 0;
    st->job_prog_phase[0] = '\0';
    (void)unlink(KCI_UI_LOG_PATH);
    append_job_log(st, "--- Starting kali-cz-helper job ---");
    if (st->pending_action == ACT_REMOVE_DUALBOOT) {
        snprintf(st->job_phase, sizeof(st->job_phase), "Removing Kali Dual-Boot...");
        snprintf(st->job_detail, sizeof(st->job_detail), "Restoring Stock boot & reclaiming p3");
    } else if (st->pending_action == ACT_BOOT_KALI) {
        snprintf(st->job_phase, sizeof(st->job_phase), "Switching default boot OS...");
        snprintf(st->job_detail, sizeof(st->job_detail), "Activating os_prefix=kali/ in boot config");
    } else {
        snprintf(st->job_phase, sizeof(st->job_phase), "Starting installer helper...");
        snprintf(st->job_detail, sizeof(st->job_detail), "Authenticating & checking preflight");
    }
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
            update_job_progress_log(st);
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
        if (st->pending_action == ACT_REMOVE_DUALBOOT) {
            snprintf(st->job_detail, sizeof(st->job_detail), "Stock OS expanded online (no reboot needed)");
        } else if (st->pending_action == ACT_BOOT_KALI) {
            snprintf(st->job_detail, sizeof(st->job_detail), "Rebooting into Kali Cyberdeck...");
        } else {
            snprintf(st->job_detail, sizeof(st->job_detail), "System will restart into RAMdisk installer");
        }
        append_job_log_kind(st, st->job_phase, 1, ALOG_OK);
    } else if (strncmp(line, "ERROR\t", 6) == 0) {
        const char *emsg = line + 6;
        if (strncmp(emsg, "ERROR\t", 6) == 0)
            emsg += 6;
        st->job_failed = 1;
        snprintf(st->job_err_full, sizeof(st->job_err_full), "%.250s", emsg);
        snprintf(st->job_detail, sizeof(st->job_detail), "%.60s", emsg);
        append_job_log_kind(st, emsg, 1, ALOG_ERR);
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
                st->home_sel = 0;
                snprintf(st->status_toast, sizeof(st->status_toast),
                         "Kali removed; Stock p2 now has %.1f GiB free",
                         (double)st->probe.root_free_mb / 1024.0);
                snprintf(st->job_detail, sizeof(st->job_detail),
                         "Stock p2 free: %.1f GiB (no reboot needed)",
                         (double)st->probe.root_free_mb / 1024.0);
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
    st->cancel_arm_until = 0.0;
    snprintf(st->job_phase, sizeof(st->job_phase), "Cancelled by user");
    snprintf(st->job_detail, sizeof(st->job_detail), "Partial download kept for resume");
}

/* ─── Screen Renderers (320x170 RGB565) ────────────────────────────────────── */

static void draw_telemetry_strip(const struct app_state *st)
{
    fill_rect(4, 18, LCD_W - 8, 14, COL_PANEL);
    draw_rect(4, 18, LCD_W - 8, 14, COL_BORDER);

    char left[64];
    snprintf(left, sizeof(left), "SD:%.1fG Free:%.1fG",
             (double)st->probe.disk_mb / 1024.0,
             (double)st->probe.root_free_mb / 1024.0);
    int lw = kci_draw_mono_px(8, 19, left, 130, COL_CYAN);
    int sep1_x = 8 + lw + 4;
    kci_draw_font_n(&KCI_FONT_MONO, sep1_x, 19, "|", 1, COL_BORDER);

    const char *src_lbl = st->source_local ? "Local" :
                          ((st->probe.cached_tag[0] && st->probe.local_xz[0]) ? "Cached" : "GitHub");
    int sw = kci_text_width(&KCI_FONT_MONO, src_lbl);
    int sx = LCD_W - 8 - sw;
    int sep2_x = sx - 9;
    kci_draw_font_n(&KCI_FONT_MONO, sep2_x, 19, "|", 1, COL_BORDER);
    kci_draw_font_n(&KCI_FONT_MONO, sx, 19, src_lbl, strlen(src_lbl),
                    st->source_local ? COL_GREEN : COL_TEXT);

    int mx = sep1_x + 9;
    int mbudget = sep2_x - 4 - mx;
    if (mbudget <= 12) return;

    uint16_t dot_col = COL_RED;
    uint16_t txt_col = COL_DIM;
    char net_txt[64] = "Offline";

    if (st->net_state == NET_ONLINE && st->probe.net_ip[0]) {
        dot_col = COL_GREEN;
        txt_col = COL_GREEN;
        snprintf(net_txt, sizeof(net_txt), "%.15s Online", st->probe.net_ip);
        if (8 + kci_text_width(&KCI_FONT_MONO, net_txt) > mbudget)
            snprintf(net_txt, sizeof(net_txt), "%.15s OK", st->probe.net_ip);
    } else if (st->net_state == NET_CHECKING && st->probe.net_ip[0]) {
        dot_col = (st->anim_tick & 1) ? COL_CYAN : COL_TAB_ACT;
        txt_col = COL_CYAN;
        snprintf(net_txt, sizeof(net_txt), "%.15s Check..", st->probe.net_ip);
        if (8 + kci_text_width(&KCI_FONT_MONO, net_txt) > mbudget)
            snprintf(net_txt, sizeof(net_txt), "%.15s ..", st->probe.net_ip);
    } else if (st->net_state == NET_LAN_ONLY && st->probe.net_ip[0]) {
        dot_col = COL_YELLOW;
        txt_col = COL_YELLOW;
        snprintf(net_txt, sizeof(net_txt), "%.15s %s",
                 st->probe.net_ip, st->probe.net_has_route ? "NoNet" : "LAN");
    } else {
        dot_col = COL_RED;
        txt_col = COL_RED;
        snprintf(net_txt, sizeof(net_txt), "Offline");
    }

    kci_draw_dot(mx, 22, dot_col);
    kci_draw_mono_px(mx + 8, 19, net_txt, mbudget - 8, txt_col);
}

static void draw_home_toast(const struct app_state *st, const char *fallback)
{
    if (st->check_pid > 0) {
        int sw = kci_draw_spinner(6, 137, st->anim_tick, COL_CYAN);
        const char *msg = st->check_status[0] ? st->check_status : "Querying GitHub Releases...";
        kci_draw_ui_px(6 + sw, 137, msg, LCD_W - 12 - sw, COL_CYAN);
        return;
    }
    const char *txt = st->status_toast[0] ? st->status_toast : fallback;
    uint16_t col = COL_DIM;
    if (st->status_toast[0]) {
        if (strncmp(txt, "Latest:", 7) == 0 || strncmp(txt, "Source:", 7) == 0)
            col = COL_GREEN;
        else if (strstr(txt, "Offline") || strstr(txt, "No ") || strstr(txt, "HTTP") ||
                 strstr(txt, "too ") || strstr(txt, "<16GB") || strstr(txt, "error") ||
                 strstr(txt, "failed"))
            col = COL_YELLOW;
    }
    kci_draw_ui_px(6, 137, txt, LCD_W - 12, col);
}

static void draw_home_screen(const struct app_state *st)
{
    fill_rect(0, 0, LCD_W, LCD_H, COL_BG);

    char db_sub[48];
    const char *sub;
    if (st->probe.dualboot_installed) {
        if (st->probe.dualboot_tag[0]) {
            snprintf(db_sub, sizeof(db_sub), "DUAL-BOOT %.14s", st->probe.dualboot_tag);
            sub = db_sub;
        } else {
            sub = "DUAL-BOOT";
        }
    } else {
        sub = st->rel.ok ? st->rel.tag : (st->probe.cached_tag[0] ? st->probe.cached_tag : "INSTALLER");
    }
    kci_draw_topbar("CYBERDECK", sub);
    draw_telemetry_strip(st);

    const char *k4_lbl = (st->check_pid > 0) ? "STOP" : "CHECK";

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
        if (!st->source_local && st->rel.ok && st->probe.dualboot_tag[0]) {
            snprintf(descs[1], sizeof(descs[1]), "Installed %.12s -> GitHub %.12s",
                     st->probe.dualboot_tag, st->rel.tag);
        } else {
            snprintf(descs[1], sizeof(descs[1]), "Refresh p3 from %s signed release",
                     st->source_local ? "local .img.xz" : "GitHub");
        }
        snprintf(descs[2], sizeof(descs[2]), "Delete p3 & grow Stock p2 online (no reboot)");

        for (int i = 0; i < 3; i++) {
            int y = 34 + i * 33;
            int sel = (st->home_sel == i);
            fill_rect(4, y, LCD_W - 8, 31, sel ? COL_SEL_BG : COL_PANEL);
            draw_rect(4, y, LCD_W - 8, 31, sel ? COL_CYAN : COL_BORDER);
            int title_max = (i == 0) ? (LCD_W - 22 - kci_badge_width("READY")) : (LCD_W - 20);
            kci_draw_bold_px(10, y + 3, titles[i], title_max, sel ? COL_WHITE : COL_TEXT);
            if (i == 0)
                draw_badge_right(LCD_W - 7, y + 3, "READY", rgb565(14, 58, 38), COL_GREEN, COL_GREEN);
            kci_draw_ui_px(10, y + 17, descs[i], LCD_W - 20, sel ? COL_CYAN : COL_DIM);
        }
        draw_home_toast(st, "In Kali: Apps -> System -> Boot Stock OS");
        kci_draw_softkeys(k4_lbl, "SOURCE", "HELP",
                          st->home_sel == 0 ? "BOOT" : "SELECT", "EXIT",
                          (st->check_pid > 0) ? 0 : 3);
    } else {
        /* 2 Primary Install Mode cards */
        int db_ok = dualboot_fits(st);
        int rp_ok = replace_fits(st);
        struct install_eval db_ev, rp_ev;
        evaluate_dualboot(st, st->stock_split_mb, &db_ev);
        evaluate_replace(st, &rp_ev);

        /* Card 0: Dual-Boot */
        int sel0 = (st->home_sel == 0);
        const char *b0 = !db_ok ? "NEED 16G+" : db_ev.badge;
        uint16_t b0_bg = rgb565(14, 58, 38), b0_fg = COL_GREEN;
        if (!db_ok || db_ev.tier == RISK_BLOCKED) {
            b0_bg = COL_RED_DARK; b0_fg = COL_RED;
        } else if (db_ev.tier == RISK_NOT_REC) {
            b0_bg = rgb565(56, 24, 12); b0_fg = COL_ORANGE;
        } else if (db_ev.tier == RISK_CAUTION) {
            b0_bg = COL_PANEL_ALT; b0_fg = COL_YELLOW;
        }
        fill_rect(4, 34, LCD_W - 8, 47, sel0 ? COL_SEL_BG : COL_PANEL);
        draw_rect(4, 34, LCD_W - 8, 47, sel0 ? COL_CYAN : COL_BORDER);
        kci_draw_bold_px(10, 37, "Dual-Boot (Keep Stock + Kali)",
                         LCD_W - 22 - kci_badge_width(b0), sel0 ? COL_WHITE : COL_TEXT);
        draw_badge_right(LCD_W - 7, 37, b0, b0_bg, b0_fg, b0_fg);
        if (db_ok && db_ev.tier >= RISK_NOT_REC) {
            kci_draw_ui_px(10, 52, db_ev.reason, LCD_W - 20, COL_ORANGE);
        } else {
            kci_draw_ui_px(10, 52, "Shrinks Stock p2 in RAMdisk & adds Kali on p3.",
                           LCD_W - 20, sel0 ? COL_TEXT : COL_DIM);
        }
        long kali_gb_tenths = ((st->probe.disk_mb - 513 - st->stock_split_mb) * 10) / 1024;
        if (kali_gb_tenths < 0) kali_gb_tenths = 0;
        char split_line[64];
        snprintf(split_line, sizeof(split_line), "Split: Stock %.1fG | Kali %ld.%ldG (~%d-%d min)",
                 (double)st->stock_split_mb / 1024.0, kali_gb_tenths / 10, kali_gb_tenths % 10,
                 db_ev.est_min_lo, db_ev.est_min_hi);
        kci_draw_ui_px(10, 65, split_line, LCD_W - 20, COL_CYAN);

        /* Card 1: Full In-Place Replace */
        int sel1 = (st->home_sel == 1);
        const char *b1 = rp_ok ? rp_ev.badge : "TOO SMALL";
        uint16_t b1_bg = !rp_ok ? COL_RED_DARK :
                         (rp_ev.tier == RISK_CAUTION ? COL_PANEL_ALT : rgb565(46, 22, 14));
        uint16_t b1_fg = !rp_ok ? COL_RED :
                         (rp_ev.tier == RISK_CAUTION ? COL_YELLOW : COL_ORANGE);
        fill_rect(4, 84, LCD_W - 8, 47, sel1 ? COL_SEL_BG : COL_PANEL);
        draw_rect(4, 84, LCD_W - 8, 47, sel1 ? COL_CYAN : COL_BORDER);
        kci_draw_bold_px(10, 87, "Full In-Place Replace (Single OS)",
                         LCD_W - 22 - kci_badge_width(b1), sel1 ? COL_WHITE : COL_TEXT);
        draw_badge_right(LCD_W - 7, 87, b1, b1_bg, b1_fg, b1_fg);
        kci_draw_ui_px(10, 102, "Stages verified .img.xz to SD tail & flashes.",
                       LCD_W - 20, sel1 ? COL_TEXT : COL_DIM);
        char rep_line[64];
        snprintf(rep_line, sizeof(rep_line), "Erases Stock OS; uses full %.1fG SD (~%d-%d min)",
                 (double)st->probe.disk_mb / 1024.0, rp_ev.est_min_lo, rp_ev.est_min_hi);
        kci_draw_ui_px(10, 115, rep_line, LCD_W - 20, COL_ORANGE);

        draw_home_toast(st, "F/X:Move  4:Check  5:Src  6:Split  H:Help  7:Next");
        kci_draw_softkeys(k4_lbl, "SOURCE",
                          st->home_sel == 0 ? "SPLIT" : "HELP", "NEXT", "EXIT",
                          (st->check_pid > 0) ? 0 : 3);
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

    struct install_eval ev;
    evaluate_dualboot(st, stock_mb, &ev);

    uint16_t brd = (ev.tier == RISK_BLOCKED) ? COL_RED :
                   (ev.tier == RISK_NOT_REC) ? COL_ORANGE :
                   (ev.tier == RISK_CAUTION) ? COL_YELLOW : COL_BORDER;
    fill_rect(6, 20, LCD_W - 12, 127, COL_PANEL);
    draw_rect(6, 20, LCD_W - 12, 127, brd);

    uint16_t b_bg = (ev.tier == RISK_BLOCKED) ? COL_RED_DARK :
                    (ev.tier == RISK_NOT_REC) ? rgb565(56, 24, 12) :
                    (ev.tier == RISK_CAUTION) ? COL_PANEL_ALT : rgb565(14, 58, 38);
    uint16_t b_fg = (ev.tier == RISK_BLOCKED) ? COL_RED :
                    (ev.tier == RISK_NOT_REC) ? COL_ORANGE :
                    (ev.tier == RISK_CAUTION) ? COL_YELLOW : COL_GREEN;

    kci_draw_bold_px(12, 23, "Adjust microSD Split (Arrows or 4/6):",
                     LCD_W - 26 - kci_badge_width(ev.badge), COL_WHITE);
    draw_badge_right(LCD_W - 10, 23, ev.badge, b_bg, b_fg, b_fg);

    /* Visual stacked partition bar */
    int bx = 12, by = 38, bw = LCD_W - 24, bh = 19;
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
    if (w_stock >= 44)
        kci_draw_bold_px(bx + w_boot + 5, by + 5, "STOCK", w_stock - 8, COL_WHITE);
    else if (w_stock >= 14)
        kci_draw_bold_px(bx + w_boot + 4, by + 5, "S", w_stock - 6, COL_WHITE);
    if (w_kali >= 38)
        kci_draw_bold_px(bx + w_boot + w_stock + 5, by + 5, "KALI", w_kali - 8, COL_BLACK);
    else if (w_kali >= 14)
        kci_draw_bold_px(bx + w_boot + w_stock + 4, by + 5, "K", w_kali - 6, COL_BLACK);

    long net_used = net_stock_used_mb(&st->probe);
    char l1[64], l2[64], l3[64], l4[64];
    snprintf(l1, sizeof(l1), "p1 /boot/firmware :   0.5 GiB (os_prefix=kali/)");
    snprintf(l2, sizeof(l2), "p2 Stock CP0 OS   : %5.1f GiB (used %.1f GiB)",
             (double)stock_mb / 1024.0, (double)net_used / 1024.0);
    snprintf(l3, sizeof(l3), "p3 Kali Cyberdeck : %5.1f GiB (czctl + tools)",
             (double)kali_mb / 1024.0);
    if (ev.reloc_mb >= 128) {
        snprintf(l4, sizeof(l4), "Est. flash time: ~%d-%d min (moves ~%.1f GiB)",
                 ev.est_min_lo, ev.est_min_hi, (double)ev.reloc_mb / 1024.0);
    } else {
        snprintf(l4, sizeof(l4), "Est. flash time: ~%d-%d min (minimal p2 move)",
                 ev.est_min_lo, ev.est_min_hi);
    }

    /* Aligned tabular layout in monospaced ProFont11 */
    fill_rect(12, 63, 7, 7, COL_PURPLE);  kci_draw_mono_px(23, 61, l1, LCD_W - 35, COL_DIM);
    fill_rect(12, 76, 7, 7, COL_TAB_ACT); kci_draw_mono_px(23, 74, l2, LCD_W - 35, COL_CYAN);
    fill_rect(12, 89, 7, 7, COL_GREEN);   kci_draw_mono_px(23, 87, l3, LCD_W - 35, COL_GREEN);
    kci_draw_mono_px(12, 102, l4, LCD_W - 24,
                     (ev.tier >= RISK_NOT_REC) ? COL_ORANGE :
                     (ev.tier == RISK_CAUTION ? COL_YELLOW : COL_TEXT));

    if (ev.tier == RISK_BLOCKED) {
        kci_draw_ui_px(12, 117, ev.reason, LCD_W - 24, COL_RED);
        kci_draw_ui_px(12, 130, "Dual-Boot unsafe here; flash from a PC instead.", LCD_W - 24, COL_YELLOW);
    } else if (ev.tier == RISK_NOT_REC) {
        kci_draw_ui_px(12, 117, "Not recommended: >30m non-recoverable shrink!", LCD_W - 24, COL_ORANGE);
        kci_draw_ui_px(12, 130, "Widen Stock p2 (+) or back up & flash from a PC.", LCD_W - 24, COL_YELLOW);
    } else if (ev.tier == RISK_CAUTION) {
        kci_draw_ui_px(12, 117, "Caution: p2 shrink is non-recoverable if power", LCD_W - 24, COL_YELLOW);
        kci_draw_ui_px(12, 130, "dies. Keep USB-C power plugged in (or widen p2).", LCD_W - 24, COL_DIM);
    } else {
        kci_draw_ui_px(12, 117, "Stock PARTUUIDs & user files stay 100% intact.", LCD_W - 24, COL_TEXT);
        kci_draw_ui_px(12, 130, "Shift+Left/Right fine-tunes by 1 GB; 5 resets.", LCD_W - 24, COL_DIM);
    }

    long step_gb = split_step_mb(st->probe.disk_mb) / 1024;
    char k4_s[12], k6_s[12];
    snprintf(k4_s, sizeof(k4_s), "-%ld GB", step_gb);
    snprintf(k6_s, sizeof(k6_s), "+%ld GB", step_gb);
    kci_draw_softkeys(k4_s, "AUTO", k6_s,
                      ev.tier == RISK_BLOCKED ? "DETAILS" : "CONFIRM", "BACK", 3);
}

static void draw_confirm_screen(const struct app_state *st)
{
    fill_rect(0, 0, LCD_W, LCD_H, COL_BG);
    int is_rep = (st->pending_action == ACT_REPLACE);
    int is_rem = (st->pending_action == ACT_REMOVE_DUALBOOT);
    int is_boot = (st->pending_action == ACT_BOOT_KALI);

    struct install_eval db_ev, rp_ev;
    evaluate_dualboot(st, st->stock_split_mb, &db_ev);
    evaluate_replace(st, &rp_ev);

    const char *top_sub = "SAFE";
    uint16_t panel_bg = COL_PANEL;
    uint16_t panel_brd = COL_BORDER;
    if (is_rep) {
        top_sub = "DESTRUCTIVE";
        panel_bg = rgb565(28, 12, 20);
        panel_brd = COL_RED;
    } else if (!is_rem && !is_boot) {
        if (db_ev.tier == RISK_BLOCKED) {
            top_sub = "PC FLASH ONLY";
            panel_bg = rgb565(28, 12, 20);
            panel_brd = COL_RED;
        } else if (db_ev.tier == RISK_NOT_REC) {
            top_sub = "NOT REC.";
            panel_bg = rgb565(30, 18, 12);
            panel_brd = COL_ORANGE;
        } else if (db_ev.tier == RISK_CAUTION) {
            top_sub = "CAUTION";
            panel_brd = COL_YELLOW;
        }
    }

    kci_draw_topbar(is_rep ? "CONFIRM WIPE" : "CONFIRM ACTION", top_sub);

    fill_rect(6, 20, LCD_W - 12, 127, panel_bg);
    draw_rect(6, 20, LCD_W - 12, 127, panel_brd);

    if (is_boot) {
        kci_draw_bold_px(12, 26, "Reboot into Kali Linux Cyberdeck Edition?", LCD_W - 24, COL_WHITE);
        kci_draw_ui_px(12, 46, "- Activates os_prefix=kali/ in boot config.txt", LCD_W - 24, COL_CYAN);
        kci_draw_ui_px(12, 63, "- Boots native 320x170 czctl shell on p3", LCD_W - 24, COL_TEXT);
        kci_draw_ui_px(12, 80, "- Remembers Kali across power-offs until switched", LCD_W - 24, COL_YELLOW);
        kci_draw_ui_px(12, 97, "- Return via Apps -> System -> Boot Stock OS", LCD_W - 24, COL_GREEN);
        kci_draw_softkeys("BACK", "", "", "REBOOT", "CANCEL", 3);
    } else if (is_rem) {
        kci_draw_bold_px(12, 26, "Remove Kali Dual-Boot & Reclaim Space?", LCD_W - 24, COL_YELLOW);
        kci_draw_ui_px(12, 46, "- Deletes Kali p3 & /boot/firmware/kali/ tree", LCD_W - 24, COL_TEXT);
        kci_draw_ui_px(12, 62, "- Expands Stock OS (p2) to 100% of SD online", LCD_W - 24, COL_GREEN);
        kci_draw_ui_px(12, 78, "- Stock OS files & apps remain untouched", LCD_W - 24, COL_CYAN);
        kci_draw_softkeys("BACK", "", "", "REMOVE", "CANCEL", 3);
    } else if (!is_rep) {
        long kali_mb = st->probe.disk_mb - 513 - st->stock_split_mb;
        if (kali_mb < 0) kali_mb = 0;

        if (db_ev.tier == RISK_BLOCKED) {
            fill_rect(10, 24, LCD_W - 20, 17, COL_RED_DARK);
            draw_rect(10, 24, LCD_W - 20, 17, COL_RED);
            kci_draw_font_center(&KCI_FONT_BOLD, LCD_W / 2, 27,
                                 "UNSAFE ON-DEVICE: FLASH FROM PC INSTEAD!", LCD_W - 28, COL_WHITE);
            (void)kci_draw_wrapped_font(&KCI_FONT_UI, 12, 46, LCD_W - 24, 2, 13,
                                        db_ev.reason, rgb565(255, 196, 200));
            kci_draw_ui_px(12, 76, "- RAMdisk has 512MB RAM & zero swap;", LCD_W - 24, COL_TEXT);
            kci_draw_ui_px(12, 89, "  an OOM or error mid-resize2fs corrupts Stock p2!", LCD_W - 24, COL_ORANGE);
            kci_draw_ui_px(12, 105, "- Back up Stock files & flash Kali on a Mac/PC.", LCD_W - 24, COL_GREEN);
            kci_draw_ui_px(12, 120, "- Or use Full Replace if Stock data is backed up.", LCD_W - 24, COL_CYAN);
            kci_draw_softkeys("BACK", "SPLIT", "", "", "CANCEL", 0);
        } else if (db_ev.tier == RISK_NOT_REC || db_ev.tier == RISK_CAUTION) {
            int not_rec = (db_ev.tier == RISK_NOT_REC);
            fill_rect(10, 23, LCD_W - 20, 17, not_rec ? COL_RED_DARK : rgb565(46, 32, 12));
            draw_rect(10, 23, LCD_W - 20, 17, not_rec ? COL_ORANGE : COL_YELLOW);
            kci_draw_font_center(&KCI_FONT_BOLD, LCD_W / 2, 26,
                                 not_rec ? "NOT RECOMMENDED: USE PC FLASH INSTEAD!"
                                         : "CAUTION: NON-RECOVERABLE P2 SHRINK!",
                                 LCD_W - 28, not_rec ? COL_WHITE : COL_YELLOW);

            char l1[72], l2[72];
            snprintf(l1, sizeof(l1), "Split: Stock %.1fG + Kali %.1fG (move ~%.1fG)",
                     (double)st->stock_split_mb / 1024.0, (double)kali_mb / 1024.0,
                     (double)db_ev.reloc_mb / 1024.0);
            snprintf(l2, sizeof(l2), "Est. flash time: ~%d-%d min (+ download)",
                     db_ev.est_min_lo, db_ev.est_min_hi);
            kci_draw_ui_px(12, 44, l1, LCD_W - 24, COL_CYAN);
            kci_draw_ui_px(12, 57, l2, LCD_W - 24, not_rec ? COL_ORANGE : COL_YELLOW);
            kci_draw_ui_px(12, 70, "- Power loss mid-shrink CORRUPTS Stock OS (p2)!", LCD_W - 24, COL_RED);
            kci_draw_ui_px(12, 83,
                           db_ev.require_charger ? "- Mandatory: Plug in USB-C charger to proceed"
                                                 : "- Required: USB-C charger or battery >= 60%",
                           LCD_W - 24, COL_TEXT);
            kci_draw_ui_px(12, 96,
                           not_rec ? "- Better: [5] SPLIT widen p2, or flash from PC"
                                   : "- Evacuates .img.xz to SD tail before p2 shrink",
                           LCD_W - 24, COL_GREEN);

            int chg = 0;
            int bat = kci_battery_info(&chg);
            int pwr_blocked = (bat >= 0) &&
                              ((db_ev.require_charger && !chg) ||
                               (!chg && bat < db_ev.min_battery_pct));
            if (pwr_blocked) {
                char pmsg[72];
                if (db_ev.require_charger)
                    snprintf(pmsg, sizeof(pmsg), "Plug in USB-C charger first (at %d%% unplugged)!", bat);
                else
                    snprintf(pmsg, sizeof(pmsg), "Charge >=%d%% or plug USB-C (now %d%%)!",
                             db_ev.min_battery_pct, bat);
                kci_draw_ui_px(12, 116, pmsg, LCD_W - 24, COL_ORANGE);
                kci_draw_softkeys("BACK", "SPLIT", "", "", "CANCEL", 1);
            } else if (!st->dualboot_armed) {
                kci_draw_ui_px(12, 116, "Lock: Press [6] ARM to accept risk, or [5] SPLIT", LCD_W - 24, COL_CYAN);
                kci_draw_softkeys("BACK", "SPLIT", "ARM", "", "CANCEL", 1);
            } else {
                kci_draw_ui_px(12, 116, "ARMED! Press [7] INSTALL (do NOT cut power!).", LCD_W - 24, COL_YELLOW);
                kci_draw_softkeys("BACK", "SPLIT", "DISARM", "INSTALL", "CANCEL", 3);
            }
        } else {
            const char *src_desc = st->source_local ? "Local .img.xz archive" :
                                   ((st->probe.cached_tag[0] && st->probe.local_xz[0]) ?
                                    "Cached release (.img.xz)" : "GitHub (Ed25519 + SHA-256)");
            kci_draw_bold_px(12, 24, "Ready to Stage Dual-Boot Installation:", LCD_W - 24, COL_WHITE);
            char b1[64], b2[64], b3[64];
            snprintf(b1, sizeof(b1), "1. Source: %s", src_desc);
            snprintf(b2, sizeof(b2), "2. Split: Stock %.1fG (p2) + Kali %.1fG (p3)",
                     (double)st->stock_split_mb / 1024.0, (double)kali_mb / 1024.0);
            snprintf(b3, sizeof(b3), "3. Est. flash time: ~%d-%d min (+ download)",
                     db_ev.est_min_lo, db_ev.est_min_hi);
            kci_draw_ui_px(12, 41, b1, LCD_W - 24, COL_CYAN);
            kci_draw_ui_px(12, 55, b2, LCD_W - 24, COL_GREEN);
            kci_draw_ui_px(12, 69, b3, LCD_W - 24, COL_TEXT);
            kci_draw_ui_px(12, 83, "4. Evacuates .img.xz to SD tail before p2 shrink", LCD_W - 24, COL_TEXT);
            kci_draw_ui_px(12, 102, "Warning: Once p2 shrink begins, cutting power", LCD_W - 24, COL_YELLOW);
            kci_draw_ui_px(12, 115, "is non-recoverable! Keep USB-C power connected.", LCD_W - 24, COL_ORANGE);
            kci_draw_softkeys("BACK", "SPLIT", "", "INSTALL", "CANCEL", 3);
        }
    } else {
        fill_rect(10, 24, LCD_W - 20, 18, COL_RED_DARK);
        draw_rect(10, 24, LCD_W - 20, 18, COL_RED);
        kci_draw_font_center(&KCI_FONT_BOLD, LCD_W / 2, 28,
                             "WARNING: ERASES ENTIRE MICROSD CARD!", LCD_W - 28, COL_WHITE);

        char dline[160], eline[72];
        snprintf(dline, sizeof(dline), "Target: %.18s (%.1f GiB) -> 100%% Kali",
                 st->probe.disk, (double)st->probe.disk_mb / 1024.0);
        snprintf(eline, sizeof(eline), "- Est. flash time: ~%d-%d min (+ download)",
                 rp_ev.est_min_lo, rp_ev.est_min_hi);
        kci_draw_ui_px(12, 47, dline, LCD_W - 24, COL_YELLOW);
        kci_draw_ui_px(12, 61, eline, LCD_W - 24, COL_CYAN);
        kci_draw_ui_px(12, 75, "- Stages verified .img.xz to SD tail in RAMdisk", LCD_W - 24, COL_TEXT);
        kci_draw_ui_px(12, 89, "- Non-recoverable once flash starts (erases SD!)", LCD_W - 24, COL_RED);

        if (!st->replace_armed) {
            kci_draw_ui_px(12, 115, "Lock: Press [5] ARM first, then [7] WIPE!", LCD_W - 24, COL_CYAN);
            kci_draw_softkeys("BACK", "ARM", "", "", "CANCEL", 1);
        } else {
            kci_draw_ui_px(12, 115, "ARMED! Press [7] WIPE! to erase & flash Kali.", LCD_W - 24, COL_YELLOW);
            kci_draw_softkeys("BACK", "DISARM", "", "WIPE!", "CANCEL", 3);
        }
    }
}

static void draw_password_screen(const struct app_state *st)
{
    fill_rect(0, 0, LCD_W, LCD_H, COL_BG);
    kci_draw_topbar("SUDO AUTH", "ADMIN");

    fill_rect(12, 23, LCD_W - 24, 120, COL_PANEL);
    draw_rect(12, 23, LCD_W - 24, 120, COL_CYAN);

    kci_draw_bold_px(20, 29, "Enter your Linux sudo password:", LCD_W - 40, COL_WHITE);
    kci_draw_ui_px(20, 44, "(App runs unprivileged; helper needs root)", LCD_W - 40, COL_DIM);

    fill_rect(20, 61, LCD_W - 40, 23, COL_BG);
    draw_rect(20, 61, LCD_W - 40, 23, COL_TAB_ACT);

    char masked[52];
    int show_n = st->sudo_pass_len;
    if (show_n > 42) show_n = 42;
    memset(masked, '*', (size_t)show_n);
    masked[show_n] = '_';
    masked[show_n + 1] = '\0';
    kci_draw_mono_px(26, 67, masked, LCD_W - 52, COL_WHITE);

    if (st->pass_err[0]) {
        kci_draw_ui_px(20, 92, st->pass_err, LCD_W - 40, COL_RED);
    } else {
        kci_draw_ui_px(20, 92, "Shift/Sym supported; password never saved.", LCD_W - 40, COL_CYAN);
    }
    kci_draw_ui_px(20, 112, "Enter:Submit   Backspace:Del   Esc:Cancel", LCD_W - 40, COL_DIM);

    kci_draw_softkeys("CANCEL", "", "", "UNLOCK", "", 3);
}

static void draw_progress_screen(const struct app_state *st)
{
    fill_rect(0, 0, LCD_W, LCD_H, COL_BG);
    int is_rem = (st->pending_action == ACT_REMOVE_DUALBOOT);
    int is_boot = (st->pending_action == ACT_BOOT_KALI);
    const char *top_title;
    const char *m_base;
    if (is_rem) {
        top_title = st->job_failed ? "REMOVE ERROR" : (st->job_done ? "KALI REMOVED" : "REMOVING KALI");
        m_base = "RECLAIM SD";
    } else if (is_boot) {
        top_title = st->job_failed ? "SWITCH ERROR" : "BOOTING KALI";
        m_base = "DUAL-BOOT";
    } else {
        top_title = st->job_failed ? "INSTALL ERROR" : (st->job_done ? "STAGE READY" : "INSTALLING");
        m_base = (st->pending_action == ACT_DUALBOOT) ? "DUAL-BOOT" : "REPLACE";
    }
    kci_draw_topbar(top_title, m_base);

    fill_rect(6, 20, LCD_W - 12, 127, COL_PANEL);
    draw_rect(6, 20, LCD_W - 12, 127,
              st->job_failed ? COL_RED : (st->job_done ? COL_GREEN : COL_BORDER));

    if (st->job_failed) {
        char hdr[96];
        snprintf(hdr, sizeof(hdr), "Failed at %d%% (rc=%d): %.32s",
                 st->job_pct, st->job_exit_code, st->job_phase);
        fill_rect(10, 24, LCD_W - 20, 16, COL_RED_DARK);
        draw_rect(10, 24, LCD_W - 20, 16, COL_RED);
        kci_draw_ui_px(15, 27, hdr, LCD_W - 30, COL_WHITE);

        const char *verbose = st->job_err_full[0] ? st->job_err_full : st->job_detail;
        (void)kci_draw_wrapped_font(&KCI_FONT_UI, 12, 44, LCD_W - 24, 4, 13,
                                    verbose, rgb565(255, 196, 200));

        if (is_rem || is_boot) {
            kci_draw_ui_px(12, 100, "Action aborted. Press [5] LOG for full trace.", LCD_W - 24, COL_YELLOW);
            kci_draw_ui_px(12, 113, "Press [4] HOME to return or [7] RETRY.", LCD_W - 24, COL_CYAN);
            kci_draw_mono_px(12, 126, "Saved log: /tmp/kali-cyberdeck-installer.log", LCD_W - 24, COL_DIM);
            kci_draw_softkeys("HOME", "LOG", "", "RETRY", "EXIT", 3);
        } else {
            kci_draw_ui_px(12, 100, "Disk NOT modified. Press [5] LOG for output.", LCD_W - 24, COL_YELLOW);
            kci_draw_ui_px(12, 113, "Tip: [6] SOURCE toggles Local/Cached archive.", LCD_W - 24, COL_CYAN);
            kci_draw_mono_px(12, 126, "Saved log: /tmp/kali-cyberdeck-installer.log", LCD_W - 24, COL_DIM);
            kci_draw_softkeys("HOME", "LOG", "SOURCE", "RETRY", "EXIT", 3);
        }
        return;
    }

    /* 4-step pipeline pills tailored to the active operation */
    static const char * const steps_inst[4] = { "1.Verify", "2.Download", "3.SHA256", "4.Initrd" };
    static const int starts_inst[4] = { 0, 10, 76, 88 };
    static const char * const steps_rem[4]  = { "1.BootCfg", "2.Wipe p3", "3.PartTbl", "4.Grow p2" };
    static const int starts_rem[4]  = { 0, 25, 55, 80 };
    static const char * const steps_boot[4] = { "1.Verify", "2.BootCfg", "3.Sync", "4.Reboot" };
    static const int starts_boot[4] = { 0, 20, 60, 90 };

    const char * const *steps = is_rem ? steps_rem : (is_boot ? steps_boot : steps_inst);
    const int *starts = is_rem ? starts_rem : (is_boot ? starts_boot : starts_inst);
    int total_pw = 0;
    for (int i = 0; i < 4; i++)
        total_pw += kci_badge_width(steps[i]);
    int rem_gap = (LCD_W - 24) - total_pw;
    int px = 12;
    for (int i = 0; i < 4; i++) {
        int done = st->job_done || (i < 3 && st->job_pct >= starts[i + 1]);
        int act = !st->job_done && !st->job_failed && !done && (st->job_pct >= starts[i]);
        uint16_t bg = done ? rgb565(14, 58, 38) : (act ? COL_SEL_BG : COL_TAB_IDLE);
        uint16_t fg = done ? COL_GREEN : (act ? COL_WHITE : COL_DIM);
        uint16_t brd = done ? COL_GREEN :
                       (act ? ((st->job_pid > 0 && (st->anim_tick & 2)) ? COL_WHITE : COL_CYAN) : COL_BORDER);
        int pw = kci_badge_width(steps[i]);
        draw_badge_ex(px, 26, 14, 1, steps[i], bg, fg, brd);
        int g_i = ((rem_gap * (i + 1)) / 3) - ((rem_gap * i) / 3);
        px += pw + g_i;
    }

    kci_draw_big_pct(LCD_W - 12, 42, st->job_pct, st->job_done ? COL_GREEN : COL_WHITE);

    if (st->job_pid > 0) {
        int sw = kci_draw_spinner(12, 49, st->anim_tick, COL_CYAN);
        kci_draw_bold_px(12 + sw, 48, st->job_phase, 224 - sw, COL_WHITE);
    } else {
        kci_draw_bold_px(12, 48, st->job_phase, 224, COL_WHITE);
    }

    draw_bar_active(12, 66, LCD_W - 24, 16, st->job_pct,
                    st->job_done ? COL_GREEN : COL_TAB_ACT,
                    (st->job_pid > 0 && !st->job_done) ? st->anim_tick : -1);
    if (st->job_pid > 0 && st->job_started_at > 0.0) {
        int el = (int)(kci_mono_sec() - st->job_started_at);
        if (el < 0) el = 0;
        char el_s[16];
        snprintf(el_s, sizeof(el_s), "%02d:%02d", el / 60, el % 60);
        int ew = kci_text_width(&KCI_FONT_MONO, el_s);
        kci_draw_font_n(&KCI_FONT_MONO, LCD_W - 12 - ew, 88, el_s, strlen(el_s), COL_DIM);
        kci_draw_mono_px(12, 88, st->job_detail, (LCD_W - 24) - ew - 8, COL_CYAN);
    } else {
        kci_draw_mono_px(12, 88, st->job_detail, LCD_W - 24, COL_CYAN);
    }

    if (st->job_done) {
        if (is_rem) {
            kci_draw_ui_px(12, 110, "Done! Full SD space restored to Stock OS online.", LCD_W - 24, COL_GREEN);
            kci_draw_ui_px(12, 124, "No reboot required. Press [7] DONE to continue.", LCD_W - 24, COL_CYAN);
        } else if (is_boot) {
            kci_draw_ui_px(12, 110, "Boot target switched! Restarting into Kali...", LCD_W - 24, COL_GREEN);
            kci_draw_ui_px(12, 124, "Keep CardputerZero powered during restart.", LCD_W - 24, COL_YELLOW);
        } else {
            kci_draw_ui_px(12, 110, "Staged! Restarting into RAMdisk installer...", LCD_W - 24, COL_GREEN);
            kci_draw_ui_px(12, 124, "Keep CardputerZero powered until install ends.", LCD_W - 24, COL_YELLOW);
        }
        kci_draw_softkeys("HOME", "LOG", "", "DONE", "EXIT", 3);
    } else if (is_rem) {
        kci_draw_ui_px(12, 110, "Reclaiming Kali partition & growing Stock p2...", LCD_W - 24, COL_DIM);
        kci_draw_ui_px(12, 124, "Online resize; no reboot required when finished.", LCD_W - 24, COL_CYAN);
        kci_draw_softkeys("", "LOG", "", "", "", -1);
    } else if (is_boot) {
        kci_draw_ui_px(12, 110, "Updating /boot/firmware/config.txt...", LCD_W - 24, COL_DIM);
        kci_draw_ui_px(12, 124, "CardputerZero will reboot into Kali shortly.", LCD_W - 24, COL_YELLOW);
        kci_draw_softkeys("", "LOG", "", "", "", -1);
    } else if (st->cancel_arm_until > 0.0 && kci_mono_sec() < st->cancel_arm_until) {
        kci_draw_ui_px(12, 110, "Abort active job? Partial download is saved.", LCD_W - 24, COL_YELLOW);
        kci_draw_ui_px(12, 124, "Press [8] SURE? within 3 seconds to cancel.", LCD_W - 24, COL_RED);
        kci_draw_softkeys("", "LOG", "", "", "SURE?", -1);
    } else {
        kci_draw_ui_px(12, 110, "Downloads resume automatically if interrupted.", LCD_W - 24, COL_DIM);
        kci_draw_ui_px(12, 124, "Keep CardputerZero powered until reboot.", LCD_W - 24, COL_YELLOW);
        kci_draw_softkeys("", "LOG", "", "", "CANCEL", -1);
    }
}

static void draw_log_screen(const struct app_state *st)
{
    fill_rect(0, 0, LCD_W, LCD_H, COL_BG);
    char sub[48] = "TRACE";
    int max_sc = (st->job_log_count > KCI_LOG_VIEW) ? (st->job_log_count - KCI_LOG_VIEW) : 0;
    int start = st->log_scroll;
    if (start < 0) start = 0;
    if (start > max_sc) start = max_sc;
    int vis = st->job_log_count - start;
    if (vis > KCI_LOG_VIEW) vis = KCI_LOG_VIEW;
    if (st->job_log_count > 0) {
        if (st->job_pid > 0 && !st->job_done && !st->job_failed)
            snprintf(sub, sizeof(sub), "%d%% | %d-%d/%d", st->job_pct, start + 1, start + vis, st->job_log_count);
        else
            snprintf(sub, sizeof(sub), "%d-%d / %d", start + 1, start + vis, st->job_log_count);
    }

    kci_draw_topbar("HELPER LOG", sub);

    fill_rect(4, 18, LCD_W - 8, 130, COL_PANEL);
    draw_rect(4, 18, LCD_W - 8, 130, COL_BORDER);

    if (st->job_log_count == 0) {
        kci_draw_ui_px(10, 28, "(No helper output recorded yet)", LCD_W - 20, COL_DIM);
    } else {
        for (int i = 0; i < vis; i++) {
            int idx = start + i;
            int slot = (st->job_log_head + idx) % KCI_LOG_CAP;
            const char *rtxt = st->job_log[slot];
            uint16_t col = COL_TEXT;
            switch ((enum app_log_kind)st->job_log_kind[slot]) {
                case ALOG_STAGE: col = COL_CYAN;  break;
                case ALOG_OK:    col = COL_GREEN; break;
                case ALOG_ERR:   col = COL_RED;   break;
                case ALOG_DIM:   col = COL_DIM;   break;
                default:         col = COL_TEXT;  break;
            }
            kci_draw_mono_px(9, 21 + i * 12, rtxt, LCD_W - 20, col);
        }
        if (st->job_log_count > KCI_LOG_VIEW) {
            int track_y = 21, track_h = 124;
            fill_rect(LCD_W - 8, track_y, 2, track_h, COL_BAR_BG);
            int thumb_h = (track_h * KCI_LOG_VIEW) / st->job_log_count;
            if (thumb_h < 10) thumb_h = 10;
            int thumb_y = track_y + ((track_h - thumb_h) * start) / (max_sc > 0 ? max_sc : 1);
            fill_rect(LCD_W - 8, thumb_y, 2, thumb_h, COL_CYAN);
        }
    }
    if (st->job_log_count > KCI_LOG_VIEW)
        kci_draw_softkeys("BACK", "UP", "DOWN", "", "", 0);
    else
        kci_draw_softkeys("BACK", "", "", "", "", 0);
}

#ifndef KCI_VERSION
#define KCI_VERSION "dev"
#endif

static void draw_help_screen(const struct app_state *st)
{
    (void)st;
    fill_rect(0, 0, LCD_W, LCD_H, COL_BG);
    kci_draw_topbar("HELP & ABOUT", "v" KCI_VERSION);

    fill_rect(6, 20, LCD_W - 12, 127, COL_PANEL);
    draw_rect(6, 20, LCD_W - 12, 127, COL_BORDER);

    kci_draw_ui_px(12, 23, "Dual-Boot: Shrinks Stock p2, adds Kali p3 (6GB+)", LCD_W - 24, COL_CYAN);
    kci_draw_ui_px(12, 35, "Full Replace: Stages ~1GB .img.xz to SD tail", LCD_W - 24, COL_YELLOW);
    kci_draw_ui_px(18, 47, "& flashes ~4.2GB Kali image in RAMdisk.", LCD_W - 30, COL_TEXT);
    kci_draw_ui_px(12, 60, "Boot Memory: Remembers the OS you shut down", LCD_W - 24, COL_GREEN);
    kci_draw_ui_px(18, 72, "from across power-offs until you switch.", LCD_W - 30, COL_TEXT);
    kci_draw_ui_px(12, 85, "Source [5]: Use local .img.xz in ~/Downloads or USB", LCD_W - 24, COL_ORANGE);

    /* Highlighted About / Repository inset card */
    fill_rect(10, 100, LCD_W - 20, 43, COL_BG);
    draw_rect(10, 100, LCD_W - 20, 43, COL_TAB_ACT);
    kci_draw_bold_px(16, 104, "Project & Docs (MIT License):", LCD_W - 32, COL_WHITE);
    kci_draw_mono_px(16, 116, "github.com/on-my-machine-works", LCD_W - 32, COL_CYAN);
    kci_draw_mono_px(16, 128, "  /kali-on-cardputerzero", LCD_W - 32, COL_GREEN);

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

static void scroll_log_by(struct app_state *st, int delta)
{
    int max_sc = (st->job_log_count > KCI_LOG_VIEW) ? (st->job_log_count - KCI_LOG_VIEW) : 0;
    st->log_scroll += delta;
    if (st->log_scroll < 0) st->log_scroll = 0;
    if (st->log_scroll > max_sc) st->log_scroll = max_sc;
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
    st.probe.net_has_route = 1;
    st.net_state = NET_ONLINE;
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
    snprintf(st.job_detail, sizeof(st.job_detail), "698 / 1038 MiB (11.4 MiB/s, ETA 30s)");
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
    st.probe.net_has_route = 1;
    st.net_state = NET_ONLINE;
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
    append_job_log_kind(&st, st.job_err_full, 1, ALOG_ERR);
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

    /* 14: 200 GB SD Card Split Screen (Smart 65G/121G Split vs Heavy Relocation) */
    memset(&st, 0, sizeof(st));
    setenv("KCI_SIM_BATTERY", "+92", 1);
    snprintf(st.probe.disk, sizeof(st.probe.disk), "/dev/mmcblk0");
    st.probe.disk_mb = 190734; /* 200 GB microSD */
    st.probe.root_total_mb = 190200;
    st.probe.root_used_mb = 6200;
    st.probe.cache_xz_mb = 1080;
    st.probe.mbg_valid = 1;
    st.probe.mbg_span_mb = 190208;
    st.probe.mbg_buckets[0] = 4200;
    st.probe.mbg_buckets[1] = 920;
    clamp_split_mb(&st);
    st.screen = SCR_SPLIT;
    render_app(&st);
    snprintf(path, sizeof(path), "%s/14-split-200gb-safe.ppm", out_dir);
    if (kci_dump_ppm(path) != 0) return 1;

    /* 15: 200 GB Heavy Relocation ("USE PC!" Not Recommended Confirm Screen) */
    st.probe.root_used_mb = 48000;
    st.probe.root_used_inodes = 420000;
    for (int b = 4; b < 40; b++) st.probe.mbg_buckets[b] = 850;
    st.stock_split_mb = 52224;
    st.pending_action = ACT_DUALBOOT;
    st.screen = SCR_CONFIRM;
    render_app(&st);
    snprintf(path, sizeof(path), "%s/15-confirm-not-recommended.ppm", out_dir);
    if (kci_dump_ppm(path) != 0) return 1;

    /* 16: >512 GiB SD Card Hard-Blocked OOM Safety Screen */
    st.probe.disk_mb = 976762; /* 1 TB microSD */
    st.stock_split_mb = 327680;
    st.screen = SCR_CONFIRM;
    render_app(&st);
    snprintf(path, sizeof(path), "%s/16-confirm-blocked-1tb.ppm", out_dir);
    if (kci_dump_ppm(path) != 0) return 1;

    /* 17: Dual-Boot Removed Online (100% Complete, No Reboot Required) */
    memset(&st, 0, sizeof(st));
    setenv("KCI_SIM_BATTERY", "+88", 1);
    setenv("KCI_SIM_CLOCK", "21:22", 1);
    snprintf(st.probe.disk, sizeof(st.probe.disk), "/dev/mmcblk0");
    st.probe.disk_mb = 190734;
    st.probe.root_free_mb = 183420;
    st.pending_action = ACT_REMOVE_DUALBOOT;
    st.screen = SCR_PROGRESS;
    st.job_done = 1;
    st.job_pct = 100;
    snprintf(st.job_phase, sizeof(st.job_phase), "Kali Dual-Boot removed!");
    snprintf(st.job_detail, sizeof(st.job_detail), "Stock p2 free: 179.1 GiB (no reboot needed)");
    render_app(&st);
    snprintf(path, sizeof(path), "%s/17-remove-dualboot-done.ppm", out_dir);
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
    st.net_probe_pid = -1;
    st.net_probe_fd = -1;
    st.check_pid = -1;
    st.check_fd = -1;
    run_probe(&st);

    const char *env_ppm = getenv("KCI_DUMP_PPM");
    if (env_ppm && *env_ppm) {
        render_app(&st);
        return kci_dump_ppm(env_ppm);
    }

    refresh_local_network(&st, 1);
    if (st.net_state == NET_CHECKING)
        start_net_probe(&st);

    struct kci_fb fb;
    if (kci_fb_open(&fb) != 0) {
        stop_net_probe(&st);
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
        double now = kci_mono_sec();
        st.anim_tick++;

        if (st.cancel_arm_until > 0.0 && now >= st.cancel_arm_until)
            st.cancel_arm_until = 0.0;

        if (st.net_probe_pid > 0 || st.net_probe_fd >= 0)
            poll_net_probe(&st);

        if (st.job_pid <= 0 && (now - st.last_route_poll) >= 2.5)
            refresh_local_network(&st, 1);

        if (st.check_pid > 0 || st.check_fd >= 0)
            poll_check_release(&st);

        if (st.job_pid > 0 || st.job_out_fd >= 0)
            poll_job(&st);

        if (esc_down_at > 0.0 && (now - esc_down_at) >= 2.2) {
            if (st.job_pid > 0) cancel_job(&st);
            break;
        }

        struct pollfd pfds[KCI_MAX_INPUT_FDS + 3];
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
        if (st.check_fd >= 0) {
            pfds[np].fd = st.check_fd;
            pfds[np].events = POLLIN;
            pfds[np].revents = 0;
            np++;
        }
        if (st.net_probe_fd >= 0) {
            pfds[np].fd = st.net_probe_fd;
            pfds[np].events = POLLIN;
            pfds[np].revents = 0;
            np++;
        }

        int busy_anim = (st.job_pid > 0 || st.check_pid > 0 || st.net_state == NET_CHECKING);
        int r = poll(pfds, (nfds_t)np, busy_anim ? 120 : 250);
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
                    if (ev.code == KEY_ESC || ev.code == KEY_F4) {
                        memset(st.sudo_pass, 0, sizeof(st.sudo_pass));
                        st.sudo_pass_len = 0;
                        st.screen = st.return_screen;
                    } else if (ev.code == KEY_BACKSPACE) {
                        if (st.sudo_pass_len > 0)
                            st.sudo_pass[--st.sudo_pass_len] = '\0';
                    } else if (ev.code == KEY_ENTER || ev.code == KEY_KPENTER || ev.code == KEY_F7) {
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

                /* Non-text screens: normalize Fn/Sym softkeys and WASD/JK/Space shortcuts */
                int raw_code = ev.code;
                int code = kci_normalize_menu_key(raw_code, in_tca[i]);
                if (st.screen == SCR_HOME) {
                    int max_items = st.probe.dualboot_installed ? 3 : 2;
                    if (code == KEY_UP || code == KEY_F || code == KEY_PAGEUP) {
                        st.home_sel = (st.home_sel + max_items - 1) % max_items;
                    } else if (code == KEY_DOWN || code == KEY_X || code == KEY_PAGEDOWN) {
                        st.home_sel = (st.home_sel + 1) % max_items;
                    } else if (code == KEY_4) {
                        if (st.check_pid > 0) {
                            cancel_check_release(&st, 1);
                        } else {
                            refresh_local_network(&st, 1);
                            if (!st.probe.net_ip[0] || !st.probe.net_has_route) {
                                snprintf(st.status_toast, sizeof(st.status_toast),
                                         "Offline: connect Wi-Fi or Ethernet first");
                            } else {
                                start_async_check_release(&st);
                            }
                        }
                    } else if (code == KEY_ESC && st.check_pid > 0) {
                        cancel_check_release(&st, 1);
                    } else if (code == KEY_5) {
                        if (!st.source_local && !st.probe.local_xz[0])
                            run_probe(&st);
                        if (!st.source_local && !st.probe.local_xz[0]) {
                            snprintf(st.status_toast, sizeof(st.status_toast),
                                      "No local .img.xz in ~/Downloads or /media");
                        } else {
                            st.source_local = !st.source_local;
                            snprintf(st.status_toast, sizeof(st.status_toast),
                                     st.source_local ? "Source: Local .img.xz" : "Source: Online GitHub Release");
                        }
                    } else if (code == KEY_L) {
                        st.log_scroll = (st.job_log_count > KCI_LOG_VIEW) ? (st.job_log_count - KCI_LOG_VIEW) : 0;
                        st.return_screen = SCR_HOME;
                        st.screen = SCR_LOG;
                    } else if (code == KEY_H) {
                        st.return_screen = SCR_HOME;
                        st.screen = SCR_HELP;
                    } else if (code == KEY_6) {
                        if (!st.probe.dualboot_installed && st.home_sel == 0) {
                            st.screen = SCR_SPLIT;
                        } else {
                            st.return_screen = SCR_HOME;
                            st.screen = SCR_HELP;
                        }
                    } else if (code == KEY_7 || code == KEY_ENTER) {
                        int needs_dl = (!st.source_local && !st.probe.local_xz[0]);
                        int is_install_pick = (!st.probe.dualboot_installed) || (st.home_sel == 1);
                        if (is_install_pick && needs_dl &&
                            (st.net_state == NET_OFFLINE || !st.probe.net_has_route)) {
                            snprintf(st.status_toast, sizeof(st.status_toast),
                                     "Offline: connect a network or copy .img.xz");
                        } else if (st.probe.dualboot_installed) {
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
                    long step = shift_down ? 1024 : split_step_mb(st.probe.disk_mb);
                    if (code == KEY_LEFT || code == KEY_Z || code == KEY_4) {
                        st.stock_split_mb -= step;
                        st.dualboot_armed = 0;
                        clamp_split_mb(&st);
                    } else if (code == KEY_RIGHT || code == KEY_C || code == KEY_6) {
                        st.stock_split_mb += step;
                        st.dualboot_armed = 0;
                        clamp_split_mb(&st);
                    } else if (code == KEY_5) {
                        st.stock_split_mb = 0;
                        st.dualboot_armed = 0;
                        clamp_split_mb(&st);
                    } else if (code == KEY_7 || code == KEY_ENTER) {
                        st.pending_action = ACT_DUALBOOT;
                        st.dualboot_armed = 0;
                        st.screen = SCR_CONFIRM;
                    } else if (code == KEY_L) {
                        st.log_scroll = (st.job_log_count > KCI_LOG_VIEW) ? (st.job_log_count - KCI_LOG_VIEW) : 0;
                        st.return_screen = SCR_SPLIT;
                        st.screen = SCR_LOG;
                    } else if (code == KEY_H) {
                        st.return_screen = SCR_SPLIT;
                        st.screen = SCR_HELP;
                    } else if (code == KEY_8 || code == KEY_ESC || code == KEY_BACKSPACE) {
                        st.dualboot_armed = 0;
                        st.screen = SCR_HOME;
                    }
                } else if (st.screen == SCR_CONFIRM) {
                    struct install_eval db_ev;
                    evaluate_dualboot(&st, st.stock_split_mb, &db_ev);
                    if (code == KEY_4 || code == KEY_8 || code == KEY_ESC || code == KEY_BACKSPACE) {
                        st.replace_armed = 0;
                        st.dualboot_armed = 0;
                        st.screen = SCR_HOME;
                    } else if (code == KEY_L) {
                        st.log_scroll = (st.job_log_count > KCI_LOG_VIEW) ? (st.job_log_count - KCI_LOG_VIEW) : 0;
                        st.return_screen = SCR_CONFIRM;
                        st.screen = SCR_LOG;
                    } else if (code == KEY_H) {
                        st.return_screen = SCR_CONFIRM;
                        st.screen = SCR_HELP;
                    } else if (code == KEY_5) {
                        if (st.pending_action == ACT_REPLACE) {
                            st.replace_armed = !st.replace_armed;
                        } else if (st.pending_action == ACT_DUALBOOT) {
                            st.dualboot_armed = 0;
                            st.screen = SCR_SPLIT;
                        }
                    } else if (code == KEY_6 && st.pending_action == ACT_DUALBOOT &&
                               (db_ev.tier == RISK_CAUTION || db_ev.tier == RISK_NOT_REC)) {
                        int chg = 0;
                        int bat = kci_battery_info(&chg);
                        int pwr_blocked = (bat >= 0) &&
                                          ((db_ev.require_charger && !chg) ||
                                           (!chg && bat < db_ev.min_battery_pct));
                        if (!pwr_blocked)
                            st.dualboot_armed = !st.dualboot_armed;
                    } else if (code == KEY_7 || code == KEY_ENTER) {
                        if (st.pending_action == ACT_REPLACE && !st.replace_armed) {
                            /* Require explicit [5] ARM step first */
                        } else if (st.pending_action == ACT_DUALBOOT) {
                            int chg = 0;
                            int bat = kci_battery_info(&chg);
                            int pwr_blocked = (bat >= 0) &&
                                              ((db_ev.require_charger && !chg) ||
                                               (!chg && bat < db_ev.min_battery_pct));
                            if (db_ev.tier == RISK_BLOCKED || pwr_blocked) {
                                /* Hard-blocked OOM/FS-error or insufficient power */
                            } else if ((db_ev.tier == RISK_CAUTION || db_ev.tier == RISK_NOT_REC) &&
                                       !st.dualboot_armed) {
                                /* Require explicit [6] ARM step first */
                            } else {
                                request_privileged_start(&st);
                            }
                        } else {
                            request_privileged_start(&st);
                        }
                    }
                } else if (st.screen == SCR_PROGRESS) {
                    if (code == KEY_5 || code == KEY_L) {
                        st.log_scroll = (st.job_log_count > KCI_LOG_VIEW) ? (st.job_log_count - KCI_LOG_VIEW) : 0;
                        st.return_screen = SCR_PROGRESS;
                        st.screen = SCR_LOG;
                    } else if (st.job_pid > 0) {
                        if (st.pending_action != ACT_REMOVE_DUALBOOT &&
                            st.pending_action != ACT_BOOT_KALI &&
                            (code == KEY_8 || code == KEY_ESC) && ev.value == 1) {
                            double t_now = kci_mono_sec();
                            if (st.cancel_arm_until > 0.0 && t_now < st.cancel_arm_until) {
                                cancel_job(&st);
                            } else {
                                st.cancel_arm_until = t_now + 3.0;
                            }
                        }
                    } else {
                        if (code == KEY_4 || (st.job_done && (code == KEY_7 || code == KEY_ENTER))) {
                            st.screen = SCR_HOME;
                        } else if (st.job_failed && code == KEY_6 &&
                                   st.pending_action != ACT_REMOVE_DUALBOOT &&
                                   st.pending_action != ACT_BOOT_KALI &&
                                   st.probe.local_xz[0]) {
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
                    if (code == KEY_UP || code == KEY_F ||
                        (code == KEY_5 && st.job_log_count > KCI_LOG_VIEW)) {
                        scroll_log_by(&st, -1);
                    } else if (code == KEY_DOWN || code == KEY_X ||
                               (code == KEY_6 && st.job_log_count > KCI_LOG_VIEW)) {
                        scroll_log_by(&st, 1);
                    } else if (code == KEY_PAGEUP) {
                        scroll_log_by(&st, -5);
                    } else if (code == KEY_PAGEDOWN) {
                        scroll_log_by(&st, 5);
                    } else if (code == KEY_HOME) {
                        st.log_scroll = 0;
                    } else if (code == KEY_END) {
                        scroll_log_by(&st, KCI_LOG_CAP);
                    } else if (code == KEY_4 || code == KEY_5 || code == KEY_7 ||
                               code == KEY_8 || code == KEY_L || code == KEY_ESC ||
                               code == KEY_BACKSPACE || code == KEY_ENTER) {
                        st.screen = st.return_screen;
                    }
                } else if (st.screen == SCR_HELP) {
                    if (code == KEY_4 || code == KEY_6 || code == KEY_7 || code == KEY_8 ||
                        code == KEY_H || code == KEY_ESC || code == KEY_BACKSPACE ||
                        code == KEY_ENTER) {
                        st.screen = (st.return_screen == SCR_SPLIT || st.return_screen == SCR_CONFIRM)
                                    ? st.return_screen : SCR_HOME;
                    }
                }
            }
        }

        render_app(&st);
        kci_fb_blit(&fb);
    }

    if (st.job_pid > 0) cancel_job(&st);
    cancel_check_release(&st, 0);
    stop_net_probe(&st);
    kci_inputs_close(in_fds, nfds);
    kci_fb_close(&fb, 1);
    return 0;
}
