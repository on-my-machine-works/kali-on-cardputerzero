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
 *
 * It also works around two faults of umtprd 1.3.10, with nothing but the calls to
 * libc and the MTP packets: see pthread_mutex_init and readdir64.
 */
#define _GNU_SOURCE
#include <dirent.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <pthread.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>

static ssize_t (*real_read)(int, void *, size_t);
static ssize_t (*real_write)(int, const void *, size_t);
static struct dirent64 *(*real_readdir)(DIR *);
static int permit = -1;

/* The start of an MTP packet. The byte order is the one of ARM64 and x86-64. */
struct packet {
    uint32_t length;
    uint16_t type, code;
    uint32_t transaction, first, second;
};
enum { COMMAND = 1, DATA, RESPONSE };
enum { GET_STORAGE_IDS = 0x1004, GET_OBJECT_HANDLES = 0x1007, DELETE_OBJECT = 0x100b };
#define ALL_STORAGES 0xffffffffu

static pthread_mutex_t *objects;
static uint32_t only_storage;
static int deletes;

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
    *(void **)&real_readdir = dlsym(RTLD_NEXT, "readdir64");
    const char *path = getenv("CZ_MTP_PERMIT");
    if (path)
        permit = open(path, O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK);
    if (!real_read || !real_write || !real_readdir)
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

/*
 * umtprd 1.3.10 refuses a wrong storage, and some uploads, without giving back the
 * lock on its list of files. Its next request then waits forever. With this kind of
 * lock, unlocking is harmless when the caller does not hold it.
 */
int pthread_mutex_init(pthread_mutex_t *mutex, const pthread_mutexattr_t *attr)
{
    int (*real)(pthread_mutex_t *, const pthread_mutexattr_t *);
    *(void **)&real = dlsym(RTLD_NEXT, "pthread_mutex_init");
    if (!real)
        return ENOSYS;
    if (attr)
        return real(mutex, attr);
    pthread_mutexattr_t checked;
    pthread_mutexattr_init(&checked);
    pthread_mutexattr_settype(&checked, PTHREAD_MUTEX_ERRORCHECK);
    int error = real(mutex, &checked);
    pthread_mutexattr_destroy(&checked);
    if (!error)
        objects = mutex;
    return error;
}

/* Only a whole packet has a type here, not a piece of a larger one. */
static struct packet packet(const void *buf, size_t size)
{
    struct packet p = { 0 };
    memcpy(&p, buf, size < sizeof p ? size : sizeof p);
    if (p.length != size)
        p.type = 0;
    return p;
}

/* umtprd holds the lock while it reads the contents of a file, never for a command. */
static int is_upload(void)
{
    if (!objects)
        return 0;
    int error = pthread_mutex_lock(objects);
    if (!error)
        pthread_mutex_unlock(objects);
    return error == EDEADLK;
}

static void on_request(void *buf, size_t size)
{
    struct packet p = packet(buf, size);
    if (p.type != COMMAND || is_upload())
        return;
    deletes = p.code == DELETE_OBJECT;
    /* umtprd does not know "all storages", so ask it for the only one. */
    if (p.code == GET_OBJECT_HANDLES && p.first == ALL_STORAGES && only_storage)
        memcpy((char *)buf + offsetof(struct packet, first), &only_storage, sizeof only_storage);
}

static void on_answer(const void *buf, size_t size)
{
    struct packet p = packet(buf, size);
    if (p.type == DATA && p.code == GET_STORAGE_IDS)
        only_storage = p.first == 1 ? p.second : 0;
    if (p.type == RESPONSE && objects)
        pthread_mutex_unlock(objects);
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
        if (data) {
            wait_for_permit();
            on_request(buf, n);
        }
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
    if (data) {
        wait_for_permit();
        on_answer(buf, size);
    }
    return real_write(fd, buf, size);
}

/*
 * umtprd 1.3.10 ends the list of a folder at the first entry that stat refuses, such
 * as a link into the part of the home that its sandbox hides. To delete a folder it
 * needs every entry.
 */
struct dirent64 *readdir64(DIR *dir)
{
    int saved = errno;
    struct dirent64 *entry;
    struct stat st;
    while ((entry = real_readdir(dir)) && !deletes && fstatat(dirfd(dir), entry->d_name, &st, 0))
        errno = saved;
    return entry;
}

struct dirent *readdir(DIR *dir)
{
    return (struct dirent *)readdir64(dir);
}
