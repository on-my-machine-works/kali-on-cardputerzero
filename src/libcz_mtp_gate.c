/*
 * libcz_mtp_gate.c — Hold umtprd between USB transfers while the panel is locked
 *
 * czctl keeps an exclusive flock on CZ_MTP_PERMIT while the panel permits MTP.
 * Stopping umtprd with a signal instead cancels the transfer it is waiting on,
 * and the part not sent yet is lost: the file arrives short with no error. Here
 * the transfer on the wire always finishes, and the next one waits.
 *
 * Anything but a lock held by czctl counts as locked, so a dead panel or a
 * missing file keeps the share closed. ep0 is not held: it carries no file data,
 * and the USB link needs its answers.
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

static ssize_t (*real_read)(int, void *, size_t);
static ssize_t (*real_write)(int, const void *, size_t);
static int permit = -1;

/* If the loader ignores LD_PRELOAD, systemd never gets READY=1. */
static int notify_ready(const char *path)
{
    struct sockaddr_un addr = { .sun_family = AF_UNIX };
    size_t len = strlen(path);
    if (len < 2 || len >= sizeof addr.sun_path || (*path != '/' && *path != '@'))
        return 0;
    memcpy(addr.sun_path, path, len);
    if (*path == '@')
        addr.sun_path[0] = '\0';
    int fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC, 0);
    if (fd < 0)
        return 0;
    ssize_t sent = sendto(fd, "READY=1", 7, MSG_NOSIGNAL, (struct sockaddr *)&addr,
                          offsetof(struct sockaddr_un, sun_path) + len);
    close(fd);
    return sent == 7;
}

__attribute__((constructor)) static void start(void)
{
    *(void **)&real_read = dlsym(RTLD_NEXT, "read");
    *(void **)&real_write = dlsym(RTLD_NEXT, "write");
    const char *path = getenv("CZ_MTP_PERMIT");
    if (path)
        permit = open(path, O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK);
    if (!real_read || !real_write)
        _exit(1);
    if (getenv("CZ_MTP_PROBE"))
        _exit(permit < 0 ? 1 : 0);
    const char *notify = getenv("NOTIFY_SOCKET");
    if (notify && (permit < 0 || !notify_ready(notify)))
        _exit(1);
}

static int is_data_endpoint(int fd)
{
    char link[32], path[PATH_MAX + 1];
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    ssize_t n = readlink(link, path, sizeof path - 1);
    if (n < 0 || (size_t)n == sizeof path - 1)
        return -1;
    path[n] = '\0';
    const char *ep = strstr(path, "/ffs-mtp/ep");
    return ep && strcmp(ep, "/ffs-mtp/ep0") != 0;
}

static int permitted(void)
{
    if (flock(permit, LOCK_SH | LOCK_NB) == 0) {
        flock(permit, LOCK_UN);
        return 0;
    }
    return errno == EWOULDBLOCK;
}

static void wait_for_permit(void)
{
    int saved = errno;
    while (!permitted())
        usleep(100000);
    errno = saved;
}

ssize_t read(int fd, void *buf, size_t size)
{
    ssize_t n = real_read(fd, buf, size);
    /* A request that arrives while locked is not acted on until the unlock. */
    if (n > 0) {
        int data = is_data_endpoint(fd);
        if (data < 0) {
            errno = EIO;
            return -1;
        }
        if (data)
            wait_for_permit();
    }
    return n;
}

ssize_t write(int fd, const void *buf, size_t size)
{
    int data = is_data_endpoint(fd);
    if (data < 0) {
        errno = EIO;
        return -1;
    }
    if (data)
        wait_for_permit();
    return real_write(fd, buf, size);
}
