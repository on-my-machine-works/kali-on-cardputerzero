/*
 * cz-splash.c — Zero-DRM early 320x170 RGB565 boot splash for CardputerZero
 *
 * Runs directly from sysinit.target (cz-splash.service) immediately after
 * systemd-modules-load.service probes panel_mipi_dbi_m. With fbcon=map:99 on
 * cmdline.txt, the kernel console never calls fb_set_par(), leaving the
 * ST7789v3 DRM CRTC disabled at cold boot. Writing pixels into drm_fbdev_dma's
 * mmap buffer and issuing FBIOPUT_VSCREENINFO (FB_ACTIVATE_FORCE) +
 * FBIOBLANK(FB_BLANK_UNBLANK) triggers drm_fb_helper_set_par() ->
 * mipi_dbi_pipe_enable(), waking the ST7789v3 controller and DMA-flushing the
 * splash into panel GRAM without holding DRM master.
 */
#define _GNU_SOURCE
#include <ctype.h>
#include <dirent.h>
#include <fcntl.h>
#include <linux/fb.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <time.h>
#include <unistd.h>

#define SPLASH_W            320
#define SPLASH_H            170
#define SPLASH_BYTES        (SPLASH_W * SPLASH_H * 2)
#define SPLASH_DEFAULT_PATH "/usr/share/czctl/assets/splash.rgb565"
#define SPLASH_DONE_PATH    "/run/cz-splash.done"
#define SPLASH_LOCK_PATH    "/run/cz-splash.lock"

static uint16_t g_pixels[SPLASH_W * SPLASH_H];

static int read_file_bytes(const char *path, void *buf, size_t cap, ssize_t *out_len)
{
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0)
        return -1;
    size_t got = 0;
    while (got < cap) {
        ssize_t n = read(fd, (uint8_t *)buf + got, cap - got);
        if (n < 0) {
            close(fd);
            return -1;
        }
        if (n == 0)
            break;
        got += (size_t)n;
    }
    close(fd);
    if (out_len)
        *out_len = (ssize_t)got;
    return 0;
}

static int is_st7789_fb(const char *fb_name)
{
    char path[256];
    char buf[256];
    ssize_t n = 0;

    snprintf(path, sizeof(path), "/sys/class/graphics/%.32s/device/of_node/compatible", fb_name);
    if (read_file_bytes(path, buf, sizeof(buf), &n) == 0 && n > 0) {
        if (memmem(buf, (size_t)n, "st7789v", 7) != NULL ||
            memmem(buf, (size_t)n, "panel-mipi-dbi", 14) != NULL)
            return 1;
    }

    snprintf(path, sizeof(path), "/sys/class/graphics/%.32s/name", fb_name);
    if (read_file_bytes(path, buf, sizeof(buf) - 1, &n) == 0 && n > 0) {
        buf[n] = '\0';
        if (strstr(buf, "panel-mipi-dbi") != NULL || strstr(buf, "st7789") != NULL)
            return 1;
    }
    return 0;
}

static int open_st7789_fb(void)
{
    for (int attempt = 0; attempt < 50; attempt++) {
        DIR *d = opendir("/sys/class/graphics");
        if (d) {
            struct dirent *de;
            while ((de = readdir(d)) != NULL) {
                if (strncmp(de->d_name, "fb", 2) != 0 || !isdigit((unsigned char)de->d_name[2]))
                    continue;
                if (!is_st7789_fb(de->d_name))
                    continue;

                char dev_path[64];
                snprintf(dev_path, sizeof(dev_path), "/dev/%.32s", de->d_name);
                if (access(dev_path, F_OK) != 0) {
                    char sys_dev[256], dev_num[32];
                    ssize_t n = 0;
                    unsigned int maj = 0, min = 0;
                    snprintf(sys_dev, sizeof(sys_dev), "/sys/class/graphics/%.32s/dev", de->d_name);
                    if (read_file_bytes(sys_dev, dev_num, sizeof(dev_num) - 1, &n) == 0 && n > 0) {
                        dev_num[n] = '\0';
                        if (sscanf(dev_num, "%u:%u", &maj, &min) == 2)
                            (void)mknod(dev_path, S_IFCHR | 0660, makedev(maj, min));
                    }
                }

                int fd = open(dev_path, O_RDWR | O_CLOEXEC);
                if (fd >= 0) {
                    closedir(d);
                    return fd;
                }
            }
            closedir(d);
        }
        struct timespec ts = { .tv_sec = 0, .tv_nsec = 5 * 1000 * 1000 };
        nanosleep(&ts, NULL);
    }
    return -1;
}

static int dump_ppm_frame(const char *path)
{
    FILE *fp = fopen(path, "wb");
    if (!fp)
        return -1;
    if (fprintf(fp, "P6\n%d %d\n255\n", SPLASH_W, SPLASH_H) < 0) {
        fclose(fp);
        return -1;
    }
    uint8_t row[SPLASH_W * 3];
    for (int y = 0; y < SPLASH_H; y++) {
        const uint16_t *src = &g_pixels[y * SPLASH_W];
        for (int x = 0; x < SPLASH_W; x++) {
            uint16_t p = src[x];
            row[x * 3 + 0] = (uint8_t)(((p >> 11) & 0x1FU) * 255U / 31U);
            row[x * 3 + 1] = (uint8_t)(((p >> 5) & 0x3FU) * 255U / 63U);
            row[x * 3 + 2] = (uint8_t)((p & 0x1FU) * 255U / 31U);
        }
        if (fwrite(row, 1, sizeof(row), fp) != sizeof(row)) {
            fclose(fp);
            return -1;
        }
    }
    return fclose(fp) == 0 ? 0 : -1;
}

/* Whether cw x ch pixels at the panned position lie inside the mapping. */
static int fits(const struct fb_fix_screeninfo *fix, const struct fb_var_screeninfo *var,
                size_t map_len, uint32_t cw, uint32_t ch)
{
    uint32_t bpp = var->bits_per_pixel / 8;

    return fix->line_length % bpp == 0 &&
           ((uint64_t)var->xoffset + cw) * bpp <= fix->line_length &&
           ((uint64_t)var->yoffset + ch) * fix->line_length <= map_len;
}

int main(int argc, char **argv)
{
    int force = 0;
    const char *splash_path = SPLASH_DEFAULT_PATH;

    for (int i = 1; i < argc; i++) {
        if (strcmp(argv[i], "--force") == 0 || strcmp(argv[i], "-f") == 0) {
            force = 1;
        } else if (strcmp(argv[i], "--help") == 0 || strcmp(argv[i], "-h") == 0) {
            printf("Usage: cz-splash [--force] [splash.rgb565]\n");
            return 0;
        } else if (argv[i][0] != '-') {
            splash_path = argv[i];
        }
    }

    const char *dump_ppm = getenv("CZ_DUMP_PPM");
    if (dump_ppm && *dump_ppm) {
        ssize_t got = 0;
        if (read_file_bytes(splash_path, g_pixels, SPLASH_BYTES, &got) != 0 || got != SPLASH_BYTES)
            memset(g_pixels, 0, sizeof(g_pixels));
        return dump_ppm_frame(dump_ppm) == 0 ? 0 : 1;
    }

    int lock_fd = open(SPLASH_LOCK_PATH, O_CREAT | O_RDWR | O_CLOEXEC, 0644);
    if (lock_fd >= 0)
        (void)flock(lock_fd, LOCK_EX);

    if (!force && access(SPLASH_DONE_PATH, F_OK) == 0) {
        if (lock_fd >= 0)
            close(lock_fd);
        return 0;
    }

    ssize_t got = 0;
    if (read_file_bytes(splash_path, g_pixels, SPLASH_BYTES, &got) != 0 || got != SPLASH_BYTES) {
        if (lock_fd >= 0)
            close(lock_fd);
        return force ? 1 : 0;
    }

    int fb_fd = open_st7789_fb();
    if (fb_fd < 0) {
        if (lock_fd >= 0)
            close(lock_fd);
        return force ? 1 : 0;
    }

    struct fb_fix_screeninfo fix;
    struct fb_var_screeninfo var;
    if (ioctl(fb_fd, FBIOGET_FSCREENINFO, &fix) == 0 &&
        ioctl(fb_fd, FBIOGET_VSCREENINFO, &var) == 0 &&
        (var.bits_per_pixel == 16 || var.bits_per_pixel == 32)) {
        size_t map_len = fix.smem_len ? (size_t)fix.smem_len
                                      : (size_t)fix.line_length * (size_t)var.yres_virtual;
        int cw = var.xres < SPLASH_W ? (int)var.xres : SPLASH_W;
        int ch = var.yres < SPLASH_H ? (int)var.yres : SPLASH_H;
        uint8_t *map = MAP_FAILED;
        if (fits(&fix, &var, map_len, cw, ch))
            map = mmap(NULL, map_len, PROT_READ | PROT_WRITE, MAP_SHARED, fb_fd, 0);
        if (map != MAP_FAILED) {
            int bpp = (int)(var.bits_per_pixel / 8);

            for (int y = 0; y < ch; y++) {
                uint8_t *dst = map + ((size_t)var.yoffset + (size_t)y) * (size_t)fix.line_length
                                   + (size_t)var.xoffset * (size_t)bpp;
                const uint16_t *src = &g_pixels[y * SPLASH_W];
                if (bpp == 2) {
                    memcpy(dst, src, (size_t)cw * 2);
                } else {
                    uint32_t *d32 = (uint32_t *)dst;
                    for (int x = 0; x < cw; x++) {
                        uint16_t p = src[x];
                        uint32_t r = ((p >> 11) & 0x1FU) * 255U / 31U;
                        uint32_t g = ((p >> 5) & 0x3FU) * 255U / 63U;
                        uint32_t b = (p & 0x1FU) * 255U / 31U;
                        d32[x] = (0xFFU << 24) | (r << 16) | (g << 8) | b;
                    }
                }
            }

            /* Wake cold ST7789v3 CRTC under fbcon=map:99 without acquiring DRM master */
            var.activate = FB_ACTIVATE_NOW | FB_ACTIVATE_FORCE;
            (void)ioctl(fb_fd, FBIOPUT_VSCREENINFO, &var);
            (void)ioctl(fb_fd, FBIOBLANK, FB_BLANK_UNBLANK);
            munmap(map, map_len);

            int done_fd = open(SPLASH_DONE_PATH, O_CREAT | O_WRONLY | O_TRUNC | O_CLOEXEC, 0644);
            if (done_fd >= 0)
                close(done_fd);
        }
    }

    close(fb_fd);
    if (lock_fd >= 0)
        close(lock_fd);
    return 0;
}
