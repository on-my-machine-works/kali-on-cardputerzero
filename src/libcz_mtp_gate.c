/*
 * libcz_mtp_gate.c - Hold umtprd between USB transfers while the panel is locked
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
#include <stdatomic.h>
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

/* The bulk worker owns a transaction. Other workers can initialize and retire locks. */
static pthread_mutex_t registry = PTHREAD_MUTEX_INITIALIZER;
static pthread_mutex_t *objects[16];
static _Atomic uint32_t only_storage;
static _Thread_local struct packet command;
static _Thread_local size_t remaining;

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
 * lock, a timed probe can distinguish ownership without blocking.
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
    int error = pthread_mutexattr_init(&checked);
    if (error)
        return error;
    error = pthread_mutexattr_settype(&checked, PTHREAD_MUTEX_ERRORCHECK);
    if (!error)
        error = real(mutex, &checked);
    pthread_mutexattr_destroy(&checked);
    if (!error) {
        pthread_mutex_lock(&registry);
        for (size_t i = 0; i < sizeof objects / sizeof *objects; i++)
            if (!objects[i]) {
                objects[i] = mutex;
                break;
            }
        pthread_mutex_unlock(&registry);
    }
    return error;
}

int pthread_mutex_destroy(pthread_mutex_t *mutex)
{
    int (*real)(pthread_mutex_t *);
    *(void **)&real = dlsym(RTLD_NEXT, "pthread_mutex_destroy");
    if (!real)
        return ENOSYS;
    pthread_mutex_lock(&registry);
    int error = real(mutex);
    if (!error)
        for (size_t i = 0; i < sizeof objects / sizeof *objects; i++)
            if (objects[i] == mutex)
                objects[i] = NULL;
    pthread_mutex_unlock(&registry);
    return error;
}

/* An expired deadline never waits for another thread. ERRORCHECK distinguishes our lock. */
static int owned(int release)
{
    pthread_mutex_t *held = NULL;
    int count = 0;
    pthread_mutex_lock(&registry);
    for (size_t i = 0; i < sizeof objects / sizeof *objects; i++) {
        pthread_mutex_t *m = objects[i];
        if (!m)
            continue;
        int error = pthread_mutex_timedlock(m, &(struct timespec){0});
        if (!error)
            pthread_mutex_unlock(m);
        else if (error == EDEADLK) {
            held = m;
            count++;
        }
    }
    if (release && count == 1)
        pthread_mutex_unlock(held);
    pthread_mutex_unlock(&registry);
    return count;
}

static struct packet packet(const void *buf, size_t size)
{
    struct packet p = { 0 };
    if (size < 12)
        return p;
    memcpy(&p, buf, size < sizeof p ? size : sizeof p);
    unsigned family = p.code >> 12;
    if (p.length < size || (p.type != DATA &&
        (p.length != size || size > 32 || size % 4)) ||
        ((p.type == COMMAND || p.type == DATA) && family != 1 && family != 9) ||
        (p.type == RESPONSE && family != 2 && family != 10) ||
        p.type < COMMAND || p.type > RESPONSE || !(p.code & 0xfff))
        p.type = 0;
    return p;
}

static void on_request(void *buf, size_t size)
{
    struct packet p = packet(buf, size);
    if (owned(0))
        return;
    if (p.type != COMMAND) {
        if (p.type != DATA || p.transaction != command.transaction || p.code != command.code)
            command.type = 0;
        return;
    }
    command = p;
    remaining = 0;
    uint32_t storage = only_storage;
    if (p.code == GET_OBJECT_HANDLES && p.first == ALL_STORAGES && storage)
        memcpy((char *)buf + offsetof(struct packet, first), &storage, sizeof storage);
}

static void on_answer(const void *buf, size_t size)
{
    if (!command.type)
        return;
    if (remaining) {
        remaining = size < remaining ? remaining - size : 0;
        return;
    }
    struct packet p = packet(buf, size);
    if (p.transaction != command.transaction)
        return;
    if (p.type == DATA && p.code == command.code) {
        remaining = p.length - size;
        if (p.code == GET_STORAGE_IDS)
            only_storage = size == 20 && !remaining && p.first == 1 ? p.second : 0;
    }
    if (p.type == RESPONSE) {
        /* Only the object operations that can leak the lock in 1.3.10. */
        if (p.code != 0x2001 && (command.code == GET_OBJECT_HANDLES || command.code == 0x100c ||
            command.code == 0x100d || command.code == 0x9808))
            owned(1);
        command.type = 0;
    }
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
    if (data)
        wait_for_permit();
    ssize_t n = real_write(fd, buf, size);
    if (data && n > 0) {
        if ((size_t)n == size)
            on_answer(buf, size);
        else
            command.type = 0;
    }
    return n;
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
    while ((entry = real_readdir(dir)) && !(command.type && command.code == DELETE_OBJECT)) {
        if (!fstatat(dirfd(dir), entry->d_name, &st, 0)) {
            errno = saved;
            break;
        }
        if (errno != ENOENT && errno != ELOOP && errno != ENOTDIR && errno != EACCES)
            return NULL;
        errno = saved;
    }
    return entry;
}

struct dirent *readdir(DIR *dir)
{
    return (struct dirent *)readdir64(dir);
}
