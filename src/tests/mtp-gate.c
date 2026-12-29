/* Plays umtprd 1.3.10 with libcz_mtp_gate.so in front of libc, in an empty folder: mtp-gate GATE */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/stat.h>
#include <unistd.h>
#include <sys/resource.h>
#include <sys/syscall.h>


static int disk_error;
int fstatat(int fd, const char *name, struct stat *st, int flags)
{
    if (disk_error) {
        errno = EIO;
        return -1;
    }
    return syscall(SYS_newfstatat, fd, name, st, flags);
}

#define CHECK(ok) do { if (!(ok)) { \
    fprintf(stderr, "[FAIL] mtp-gate.c:%d: %s\n", __LINE__, #ok); exit(1); } } while (0)

enum { COMMAND = 1, DATA, RESPONSE };
static const uint32_t ALL = 0xffffffff, PUBLIC = 0xffff0001;
static int in, out;
static pthread_mutex_t lock;

static size_t packet(uint32_t *p, int type, int code, int count, uint32_t first, uint32_t second)
{
    uint32_t words[] = { 12 + 4 * count, type | code << 16, 7, first, second, ALL };
    memcpy(p, words, sizeof words);
    return p[0];
}

static void answer(int type, int code, int count, uint32_t first, uint32_t second)
{
    uint32_t p[6], sent[6] = { 0 };
    size_t size = packet(p, type, code, count, first, second);
    CHECK(write(in, p, size) == (ssize_t)size);
    CHECK(read(in, sent, sizeof sent) == (ssize_t)size && !memcmp(p, sent, size));
}

/* Returns the storage that umtprd sees. */
static uint32_t request(int code, int count, uint32_t storage)
{
    uint32_t p[6], got[6] = { 0 };
    size_t size = packet(p, COMMAND, code, count, storage, 0);
    CHECK(write(out, p, size) == (ssize_t)size);
    CHECK(read(out, got, sizeof got) == (ssize_t)size);
    uint32_t seen = got[3];
    got[3] = p[3];
    CHECK(!memcmp(p, got, size));
    return seen;
}

static int is_free(void)
{
    int error = pthread_mutex_trylock(&lock);
    if (!error)
        pthread_mutex_unlock(&lock);
    return !error;
}

static void test_a_refusal_gives_the_lock_back(void)
{
    request(0x1007, 3, ALL);
    CHECK(!pthread_mutex_lock(&lock));
    answer(DATA, 0x1007, 1, 0, 0);
    CHECK(!is_free());
    answer(RESPONSE, 0x2008, 0, 0, 0);
    CHECK(is_free());
    answer(RESPONSE, 0x2001, 0, 0, 0);
    CHECK(is_free());
}

static void test_all_storages_are_the_only_one(void)
{
    CHECK(request(0x1007, 3, ALL) == ALL);
    request(0x1004, 0, 0);
    answer(DATA, 0x1004, 2, 1, PUBLIC);
    CHECK(request(0x1007, 3, ALL) == PUBLIC);
    CHECK(request(0x1007, 3, 5) == 5);
    CHECK(request(0x1005, 1, ALL) == ALL);

    /* A file can hold the bytes of a request. */
    CHECK(!pthread_mutex_lock(&lock));
    CHECK(request(0x1007, 3, ALL) == ALL);
    pthread_mutex_unlock(&lock);

    request(0x1004, 0, 0);
    answer(DATA, 0x1004, 3, 2, PUBLIC);
    CHECK(request(0x1007, 3, ALL) == ALL);
}

/* The names in the folder, one letter each, in the order of the alphabet. */
static const char *list(const char *path)
{
    static char names[27];
    int seen[26] = { 0 }, n = 0;
    DIR *dir = opendir(path);
    CHECK(dir);
    errno = 0;
    for (struct dirent64 *e; (e = readdir64(dir)); )
        if (e->d_name[0] != '.')
            seen[e->d_name[0] - 'a']++;
    CHECK(errno == 0);
    rewinddir(dir);
    int again = 0;
    for (struct dirent *e; (e = readdir(dir)); )
        again += e->d_name[0] != '.';
    closedir(dir);
    for (int i = 0; i < 26; i++)
        if (seen[i])
            names[n++] = 'a' + i;
    names[n] = '\0';
    CHECK(again == n);
    return names;
}

static void test_a_dangling_link_does_not_hide_the_rest(void)
{
    CHECK(!mkdir("share", 0700) && !mkdir("share/d", 0700));
    CHECK(!close(creat("share/a", 0600)) && !close(creat("share/z", 0600)));
    CHECK(!symlink("/nonexistent/.bashrc", "share/b") && !symlink("c", "share/c"));
    CHECK(!symlink("a", "share/l") && !symlink("d", "share/m"));
    CHECK(!strcmp(list("share"), "adlmz"));

    DIR *d = opendir("share");
    CHECK(d);
    disk_error = 1;
    CHECK(!readdir64(d) && errno == EIO);
    disk_error = 0;
    closedir(d);
    request(0x100b, 2, 9);
    CHECK(!strcmp(list("share"), "abcdlmz"));
    request(0x1007, 3, PUBLIC);
    CHECK(!strcmp(list("share"), "adlmz"));
}

static int endpoint(const char *path)
{
    CHECK(!mkfifo(path, 0600));
    int fd = open(path, O_RDWR);
    CHECK(fd >= 0);
    return fd;
}

static void transactions(void)
{
    pthread_mutex_t other;
    CHECK(!pthread_mutex_init(&other, NULL));
    request(0x1007, 3, ALL);
    CHECK(!pthread_mutex_lock(&lock));
    uint32_t p[6], copy[6];
    packet(p, RESPONSE, 0x2008, 0, 0, 0);
    uint32_t stub[] = {8, RESPONSE | 0x2008 << 16};
    CHECK(write(in, stub, 8) == 8 && read(in, copy, 8) == 8 && !is_free());
    answer(RESPONSE, 0x1007, 0, 0, 0);
    CHECK(!is_free());
    p[2]++;
    CHECK(write(in, p, 12) == 12 && read(in, copy, 12) == 12 && !is_free());
    p[2]--;
    uint32_t header[] = {24, DATA | 0x1007 << 16, 7};
    CHECK(write(in, header, 12) == 12 && read(in, copy, 12) == 12);
    answer(RESPONSE, 0x2008, 0, 0, 0);
    CHECK(!is_free());
    int bad = open("ffs-mtp/ep1", O_RDONLY | O_NONBLOCK);
    CHECK(bad >= 0 && write(bad, p, 12) == -1 && !is_free());
    close(bad);
    answer(RESPONSE, 0x2008, 0, 0, 0);
    CHECK(is_free());
    CHECK(!pthread_mutex_destroy(&lock));
    CHECK(!pthread_mutex_init(&lock, NULL));
    request(0x1007, 3, ALL);
    request(0x1004, 0, 0);
    CHECK(!pthread_mutex_lock(&lock));
    answer(RESPONSE, 0x2008, 0, 0, 0);
    CHECK(!is_free());
    CHECK(!pthread_mutex_unlock(&lock));
    request(0x1007, 3, ALL);
    CHECK(!pthread_mutex_lock(&lock));
    CHECK(!pthread_mutex_lock(&other));
    answer(RESPONSE, 0x2008, 0, 0, 0);
    CHECK(!is_free() && pthread_mutex_trylock(&other) == EBUSY);
    CHECK(!pthread_mutex_unlock(&lock));
    CHECK(!pthread_mutex_unlock(&other));
    CHECK(!pthread_mutex_destroy(&other));
    request(0x1007, 3, ALL);
    CHECK(!pthread_mutex_lock(&lock));
    struct rlimit limit;
    CHECK(!getrlimit(RLIMIT_FSIZE, &limit));
    int fd = creat("ffs-mtp/ep3", 0600);
    CHECK(fd >= 0 && !setrlimit(RLIMIT_FSIZE, &(struct rlimit){6, limit.rlim_max}));
    CHECK(write(fd, p, 12) == 6 && !is_free());
    CHECK(!setrlimit(RLIMIT_FSIZE, &limit));
    close(fd);
    answer(RESPONSE, 0x2008, 0, 0, 0);
    CHECK(!is_free());
    CHECK(!pthread_mutex_unlock(&lock));
}

int main(int argc, char **argv)
{
    char gate[PATH_MAX];
    if (!getenv("CZ_MTP_PERMIT")) {
        CHECK(argc == 2 && realpath(argv[1], gate));
        /* The panel is unlocked: this lock stays with the open file over the exec. */
        int permit = open("permit", O_CREAT | O_RDWR, 0600);
        CHECK(permit >= 0 && !flock(permit, LOCK_EX));
        CHECK(!setenv("LD_PRELOAD", gate, 1) && !setenv("CZ_MTP_PERMIT", "permit", 1));
        execv("/proc/self/exe", argv);
        CHECK(!"exec");
    }
    alarm(20);
    CHECK(!mkdir("ffs-mtp", 0700));
    in = endpoint("ffs-mtp/ep1");
    out = endpoint("ffs-mtp/ep2");
    CHECK(!pthread_mutex_init(&lock, NULL));
    transactions();
    test_a_refusal_gives_the_lock_back();
    test_all_storages_are_the_only_one();
    test_a_dangling_link_does_not_hide_the_rest();
    puts("[OK] MTP gate: storages, locks and links");
    return 0;
}
