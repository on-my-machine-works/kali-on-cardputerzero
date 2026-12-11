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

#define KCI_LOG_CAP 128
#define KCI_LOG_VIEW 10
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
    char job_log[KCI_LOG_CAP][64];
    int job_log_count;
    int log_scroll;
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
    long min_stock = st->probe.root_used_mb + 1280;
    if (min_stock < 3584) min_stock = 3584;
    long max_stock = st->probe.disk_mb - 513 - 6144; /* Leave >= 6.0 GiB for Kali p3 */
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
    long min_stock = st->probe.root_used_mb + 1280;
    if (min_stock < 3584) min_stock = 3584;
    long avail_kali = st->probe.disk_mb - 513 - min_stock;
    return (avail_kali >= 6144) ? 1 : 0;
}

static int replace_fits(const struct app_state *st)
{
    return (st->probe.disk_mb >= 6144) ? 1 : 0;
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
            } else if (!st->rel.err[0]) {
                snprintf(st->rel.err, sizeof(st->rel.err), "Offline or GitHub unreachable");
                snprintf(st->status_toast, sizeof(st->status_toast), "%.60s", st->rel.err);
            } else {
                snprintf(st->status_toast, sizeof(st->status_toast), "%.60s", st->rel.err);
            }
        }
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

    /* Push word-wrapped 50-char chunks into the 128-line scrollable ProFont11 log buffer */
    int old_max = (st->job_log_count > KCI_LOG_VIEW) ? (st->job_log_count - KCI_LOG_VIEW) : 0;
    int follow_tail = (st->log_scroll >= old_max);
    const char *p = clean;
    while (*p) {
        while (*p == ' ') p++;
        if (!*p) break;
        int len = (int)strlen(p);
        int take = len;
        if (take > 50) {
            take = 50;
            for (int k = 50; k > 24; k--) {
                if (p[k] == ' ') {
                    take = k;
                    break;
                }
            }
        }
        char row[64];
        memcpy(row, p, (size_t)take);
        row[take] = '\0';
        if (st->job_log_count < KCI_LOG_CAP) {
            snprintf(st->job_log[st->job_log_count++], 64, "%s", row);
        } else {
            for (int k = 1; k < KCI_LOG_CAP; k++)
                memcpy(st->job_log[k - 1], st->job_log[k], 64);
            snprintf(st->job_log[KCI_LOG_CAP - 1], 64, "%s", row);
            if (!follow_tail && st->log_scroll > 0)
                st->log_scroll--;
        }
        p += take;
    }
    if (follow_tail) {
        st->log_scroll = (st->job_log_count > KCI_LOG_VIEW) ? (st->job_log_count - KCI_LOG_VIEW) : 0;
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
    st->job_started_at = kci_mono_sec();
    st->cancel_arm_until = 0.0;
    st->job_err_full[0] = '\0';
    st->job_log_count = 0;
    st->log_scroll = 0;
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

        /* Card 0: Dual-Boot */
        int sel0 = (st->home_sel == 0);
        const char *b0 = db_ok ? "RECOMMEND" : "NEED 16G+";
        fill_rect(4, 34, LCD_W - 8, 47, sel0 ? COL_SEL_BG : COL_PANEL);
        draw_rect(4, 34, LCD_W - 8, 47, sel0 ? COL_CYAN : COL_BORDER);
        kci_draw_bold_px(10, 37, "Dual-Boot (Keep Stock + Kali)",
                         LCD_W - 22 - kci_badge_width(b0), sel0 ? COL_WHITE : COL_TEXT);
        draw_badge_right(LCD_W - 7, 37, b0,
                         db_ok ? rgb565(14, 58, 38) : COL_RED_DARK,
                         db_ok ? COL_GREEN : COL_RED,
                         db_ok ? COL_GREEN : COL_RED);
        kci_draw_ui_px(10, 52, "Shrinks Stock p2 in RAMdisk & adds Kali on p3.",
                       LCD_W - 20, sel0 ? COL_TEXT : COL_DIM);
        long kali_gb_tenths = ((st->probe.disk_mb - 513 - st->stock_split_mb) * 10) / 1024;
        if (kali_gb_tenths < 0) kali_gb_tenths = 0;
        char split_line[64];
        snprintf(split_line, sizeof(split_line), "Split: Stock %.1fG | Kali %ld.%ldG (1-key switch)",
                 (double)st->stock_split_mb / 1024.0, kali_gb_tenths / 10, kali_gb_tenths % 10);
        kci_draw_ui_px(10, 65, split_line, LCD_W - 20, COL_CYAN);

        /* Card 1: Full In-Place Replace */
        int sel1 = (st->home_sel == 1);
        const char *b1 = rp_ok ? "16GB+ SD" : "TOO SMALL";
        fill_rect(4, 84, LCD_W - 8, 47, sel1 ? COL_SEL_BG : COL_PANEL);
        draw_rect(4, 84, LCD_W - 8, 47, sel1 ? COL_CYAN : COL_BORDER);
        kci_draw_bold_px(10, 87, "Full In-Place Replace (Single OS)",
                         LCD_W - 22 - kci_badge_width(b1), sel1 ? COL_WHITE : COL_TEXT);
        draw_badge_right(LCD_W - 7, 87, b1,
                         rp_ok ? COL_PANEL_ALT : COL_RED_DARK,
                         rp_ok ? COL_YELLOW : COL_RED,
                         rp_ok ? COL_YELLOW : COL_RED);
        kci_draw_ui_px(10, 102, "Stages verified .img.xz to SD tail & flashes.",
                       LCD_W - 20, sel1 ? COL_TEXT : COL_DIM);
        kci_draw_ui_px(10, 115, "Works on 16GB+ cards; erases Stock OS on SD.",
                       LCD_W - 20, COL_ORANGE);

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

    fill_rect(6, 20, LCD_W - 12, 127, COL_PANEL);
    draw_rect(6, 20, LCD_W - 12, 127, COL_BORDER);

    kci_draw_bold_px(12, 24, "Adjust microSD Split (Left/Right or 4/6):", LCD_W - 24, COL_WHITE);

    /* Visual stacked partition bar */
    int bx = 12, by = 39, bw = LCD_W - 24, bh = 21;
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
        kci_draw_bold_px(bx + w_boot + 5, by + 6, "STOCK", w_stock - 8, COL_WHITE);
    else if (w_stock >= 14)
        kci_draw_bold_px(bx + w_boot + 4, by + 6, "S", w_stock - 6, COL_WHITE);
    if (w_kali >= 38)
        kci_draw_bold_px(bx + w_boot + w_stock + 5, by + 6, "KALI", w_kali - 8, COL_BLACK);
    else if (w_kali >= 14)
        kci_draw_bold_px(bx + w_boot + w_stock + 4, by + 6, "K", w_kali - 6, COL_BLACK);

    char l1[64], l2[64], l3[64];
    snprintf(l1, sizeof(l1), "p1 /boot/firmware :  0.5 GiB (os_prefix=kali/)");
    snprintf(l2, sizeof(l2), "p2 Stock CP0 OS   : %4.1f GiB (used %.1f GiB)",
             (double)stock_mb / 1024.0, (double)st->probe.root_used_mb / 1024.0);
    snprintf(l3, sizeof(l3), "p3 Kali Cyberdeck : %4.1f GiB (czctl + tools)",
             (double)kali_mb / 1024.0);

    /* Aligned tabular layout in monospaced ProFont11 */
    fill_rect(12, 66, 7, 7, COL_PURPLE);  kci_draw_mono_px(23, 64, l1, LCD_W - 35, COL_DIM);
    fill_rect(12, 80, 7, 7, COL_TAB_ACT); kci_draw_mono_px(23, 78, l2, LCD_W - 35, COL_CYAN);
    fill_rect(12, 94, 7, 7, COL_GREEN);   kci_draw_mono_px(23, 92, l3, LCD_W - 35, COL_GREEN);

    kci_draw_ui_px(12, 113, "Stock PARTUUIDs & user files stay 100% intact.", LCD_W - 24, COL_TEXT);
    kci_draw_ui_px(12, 127, "Reclaim full SD anytime via Remove Dual-Boot.", LCD_W - 24, COL_DIM);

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

    fill_rect(6, 20, LCD_W - 12, 127, is_rep ? rgb565(28, 12, 20) : COL_PANEL);
    draw_rect(6, 20, LCD_W - 12, 127, is_rep ? COL_RED : COL_BORDER);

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
        const char *src_desc = st->source_local ? "Local .img.xz archive" :
                               ((st->probe.cached_tag[0] && st->probe.local_xz[0]) ?
                                "Cached release (.img.xz)" : "GitHub (Ed25519 + SHA-256)");
        kci_draw_bold_px(12, 25, "Ready to Stage Dual-Boot Installation:", LCD_W - 24, COL_WHITE);
        char b1[64], b2[64];
        snprintf(b1, sizeof(b1), "1. Source: %s", src_desc);
        snprintf(b2, sizeof(b2), "2. Split: Stock %.1fG (p2) + Kali %.1fG (p3)",
                 (double)st->stock_split_mb / 1024.0, (double)kali_mb / 1024.0);
        kci_draw_ui_px(12, 43, b1, LCD_W - 24, COL_CYAN);
        kci_draw_ui_px(12, 57, b2, LCD_W - 24, COL_GREEN);
        kci_draw_ui_px(12, 71, "3. Reboots to RAMdisk to shrink unmounted p2", LCD_W - 24, COL_TEXT);
        kci_draw_ui_px(12, 85, "4. Restores Stock boot if interrupted early", LCD_W - 24, COL_TEXT);
        kci_draw_ui_px(12, 106, "Plug in USB-C power if battery is below 50%.", LCD_W - 24, COL_YELLOW);
        kci_draw_softkeys("BACK", "SPLIT", "", "INSTALL", "CANCEL", 3);
    } else {
        fill_rect(10, 24, LCD_W - 20, 18, COL_RED_DARK);
        draw_rect(10, 24, LCD_W - 20, 18, COL_RED);
        kci_draw_font_center(&KCI_FONT_BOLD, LCD_W / 2, 28,
                             "WARNING: ERASES ENTIRE MICROSD CARD!", LCD_W - 28, COL_WHITE);

        char dline[160];
        snprintf(dline, sizeof(dline), "Target: %.18s (%.1f GiB) -> 100%% Kali",
                 st->probe.disk, (double)st->probe.disk_mb / 1024.0);
        kci_draw_ui_px(12, 48, dline, LCD_W - 24, COL_YELLOW);
        kci_draw_ui_px(12, 63, "- Verifies Ed25519 + SHA-256 before disk write", LCD_W - 24, COL_TEXT);
        kci_draw_ui_px(12, 77, "- Stages .img.xz to SD tail & flashes in RAM", LCD_W - 24, COL_TEXT);
        kci_draw_ui_px(12, 91, "- All Stock OS files & settings will be wiped!", LCD_W - 24, COL_RED);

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
    const char *m_base = (st->pending_action == ACT_DUALBOOT) ? "DUAL-BOOT" :
                         (st->pending_action == ACT_REPLACE)  ? "REPLACE" : "WORKING";
    kci_draw_topbar(st->job_failed ? "INSTALL ERROR" : "INSTALLING", m_base);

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

        kci_draw_ui_px(12, 100, "Disk NOT modified. Press [5] LOG for output.", LCD_W - 24, COL_YELLOW);
        kci_draw_ui_px(12, 113, "Tip: [6] SOURCE toggles Local/Cached archive.", LCD_W - 24, COL_CYAN);
        kci_draw_mono_px(12, 126, "Saved log: /tmp/kali-cyberdeck-installer.log", LCD_W - 24, COL_DIM);
        kci_draw_softkeys("HOME", "LOG", "SOURCE", "RETRY", "EXIT", 3);
        return;
    }

    /* 4-step pipeline pills aligned to stage start thresholds (0%, 10%, 76%, 88%) */
    const char *steps[4] = { "1.Verify", "2.Download", "3.SHA256", "4.Initrd" };
    const int starts[4] = { 0, 10, 76, 88 };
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
        kci_draw_ui_px(12, 112, "Completed! Device is restarting if staged...", LCD_W - 24, COL_GREEN);
        kci_draw_softkeys("HOME", "LOG", "", "DONE", "EXIT", 3);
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
    if (st->job_log_count > 0)
        snprintf(sub, sizeof(sub), "%d-%d / %d", start + 1, start + vis, st->job_log_count);

    kci_draw_topbar("HELPER LOG", sub);

    fill_rect(4, 18, LCD_W - 8, 130, COL_PANEL);
    draw_rect(4, 18, LCD_W - 8, 130, COL_BORDER);

    if (st->job_log_count == 0) {
        kci_draw_ui_px(10, 28, "(No helper output recorded yet)", LCD_W - 20, COL_DIM);
    } else {
        for (int i = 0; i < vis; i++) {
            int idx = start + i;
            uint16_t col = (idx == st->job_log_count - 1 && st->job_failed) ? COL_RED : COL_TEXT;
            kci_draw_mono_px(9, 21 + i * 12, st->job_log[idx], LCD_W - 20, col);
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
        kci_draw_softkeys("BACK", "UP", "DOWN", "OK", "", 3);
    else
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

    fill_rect(6, 20, LCD_W - 12, 127, COL_PANEL);
    draw_rect(6, 20, LCD_W - 12, 127, COL_BORDER);

    kci_draw_ui_px(12, 23, "Dual-Boot: Shrinks p2 in RAM, adds Kali p3 (6GB+)", LCD_W - 24, COL_CYAN);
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

/* Normalize Fn-latched (F4..F8, Help, Del), Sym-latched (TCA8418 keymap1), and WASD/JK/Space keys in menus */
static int normalize_menu_key(int code, int is_tca8418)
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

        if (st.screen == SCR_PROGRESS && (st.job_pid > 0 || st.job_out_fd >= 0))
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
                int code = normalize_menu_key(raw_code, in_tca[i]);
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
                                         "Offline: connect Wi-Fi before checking GitHub");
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
                                     "Offline: connect Wi-Fi or copy .img.xz to SD");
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
                    } else if (code == KEY_H) {
                        st.return_screen = SCR_SPLIT;
                        st.screen = SCR_HELP;
                    } else if (code == KEY_8 || code == KEY_ESC || code == KEY_BACKSPACE) {
                        st.screen = SCR_HOME;
                    }
                } else if (st.screen == SCR_CONFIRM) {
                    if (code == KEY_4 || code == KEY_8 || code == KEY_ESC || code == KEY_BACKSPACE) {
                        st.replace_armed = 0;
                        st.screen = SCR_HOME;
                    } else if (code == KEY_H) {
                        st.return_screen = SCR_CONFIRM;
                        st.screen = SCR_HELP;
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
                        st.log_scroll = (st.job_log_count > KCI_LOG_VIEW) ? (st.job_log_count - KCI_LOG_VIEW) : 0;
                        st.return_screen = SCR_PROGRESS;
                        st.screen = SCR_LOG;
                    } else if (st.job_pid > 0) {
                        if ((code == KEY_8 || code == KEY_ESC) && ev.value == 1) {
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
                               code == KEY_8 || code == KEY_ESC || code == KEY_BACKSPACE ||
                               code == KEY_ENTER) {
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
