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
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <unistd.h>

static ssize_t (*real_read)(int, void *, size_t);
static ssize_t (*real_write)(int, const void *, size_t);
static int permit = -1;

__attribute__((constructor)) static void start(void)
{
    *(void **)&real_read = dlsym(RTLD_NEXT, "read");
    *(void **)&real_write = dlsym(RTLD_NEXT, "write");
    const char *path = getenv("CZ_MTP_PERMIT");
    if (path)
        permit = open(path, O_RDONLY | O_CLOEXEC);
}

static int is_data_endpoint(int fd)
{
    char link[32], path[64];
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    ssize_t n = readlink(link, path, sizeof path - 1);
    if (n < 0)
        return 0;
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
    if (n > 0 && is_data_endpoint(fd))
        wait_for_permit();
    return n;
}

ssize_t write(int fd, const void *buf, size_t size)
{
    if (is_data_endpoint(fd))
        wait_for_permit();
    return real_write(fd, buf, size);
}
