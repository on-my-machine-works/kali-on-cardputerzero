/*
 * cz-qr-scan.cpp — Native 30 FPS Raspberry Pi libcamera 0.8 + libzbar QR/Barcode
 *                  scanner & frame grabber for Kali Linux on CardputerZero (IMX219).
 *
 * Architecture:
 *   - Links directly against `/opt/rpi-libcamera/usr/lib/aarch64-linux-gnu/libcamera.so.0.8`
 *     via DT_RPATH and dlopens `libzbar.so.0` (zero Boost/Abseil/ImageMagick conflicts).
 *   - Configures `libcamera::Orientation::Rotate180` to match CardputerZero's upright
 *     IMX219_PLCC mounting (cancelling the standard RPi imx219 DT 180-deg property in
 *     sensor hardware with software fallback), plus full-FOV 1640x1232 YUV420 capture.
 *   - Decodes at 820x616 by default, periodically using the full luma plane on misses.
 *   - Publishes 160x120 RGB or luma viewfinder frames via a lock-free seqlock shared-memory
 *     file (`.shm` / `.bin`) while running `zbar` asynchronously on a background thread.
 */

#include "qr-resolution.h"

#include <algorithm>
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <csignal>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <dlfcn.h>
#include <fcntl.h>
#include <linux/dma-buf.h>
#include <memory>
#include <mutex>
#include <queue>
#include <span>
#include <string>
#include <strings.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <thread>
#include <unistd.h>
#include <vector>

#include <libcamera/camera.h>
#include <libcamera/camera_manager.h>
#include <libcamera/control_ids.h>
#include <libcamera/formats.h>
#include <libcamera/framebuffer.h>
#include <libcamera/framebuffer_allocator.h>
#include <libcamera/orientation.h>
#include <libcamera/request.h>
#include <libcamera/stream.h>

namespace {

constexpr uint32_t PREVIEW_MAGIC = 0x5A325A50U; /* shared-memory frame header magic */
constexpr uint32_t PREVIEW_W = 160;
constexpr uint32_t PREVIEW_H = 120;

struct PreviewShmLayout {
    uint32_t magic;
    uint32_t seq; /* odd = write in progress, non-zero even = valid frame */
    uint16_t width;
    uint16_t height;
    uint8_t rgb;       // RGB888 follows the header instead of Y8
    uint8_t zoom;      // UI writes 0 for 1x or 2 for 2x
    uint8_t can_zoom;
    uint8_t extensions; // 0 on legacy helpers, otherwise 1 + number of 10s extensions
};

static_assert(sizeof(PreviewShmLayout) == 16);

std::atomic<bool> g_stop{false};

void on_signal(int)
{
    g_stop.store(true);
}

struct DmaBufReadGuard {
    int fd;
    explicit DmaBufReadGuard(int dmabuf_fd) : fd(dmabuf_fd)
    {
        if (fd >= 0) {
            struct dma_buf_sync s = { DMA_BUF_SYNC_START | DMA_BUF_SYNC_READ };
            (void)ioctl(fd, DMA_BUF_IOCTL_SYNC, &s);
        }
    }
    ~DmaBufReadGuard()
    {
        if (fd >= 0) {
            struct dma_buf_sync s = { DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ };
            (void)ioctl(fd, DMA_BUF_IOCTL_SYNC, &s);
        }
    }
};

struct ZbarApi {
    void *handle = nullptr;
    void *(*scanner_create)() = nullptr;
    void (*scanner_destroy)(void *) = nullptr;
    int (*scanner_set_config)(void *, int, int, int) = nullptr;
    void *(*image_create)() = nullptr;
    void (*image_destroy)(void *) = nullptr;
    void (*image_set_format)(void *, unsigned long) = nullptr;
    void (*image_set_size)(void *, unsigned int, unsigned int) = nullptr;
    void (*image_set_data)(void *, const void *, unsigned long, void (*)(void *)) = nullptr;
    int (*scan_image)(void *, void *) = nullptr;
    const void *(*image_first_symbol)(const void *) = nullptr;
    const void *(*symbol_next)(const void *) = nullptr;
    int (*symbol_get_type)(const void *) = nullptr;
    const char *(*symbol_get_type_name)(int) = nullptr;
    const char *(*symbol_get_data)(const void *) = nullptr;

    bool load()
    {
        const char *cands[] = {
            "libzbar.so.0",
            "/usr/lib/aarch64-linux-gnu/libzbar.so.0",
            "/lib/aarch64-linux-gnu/libzbar.so.0",
            nullptr
        };
        for (int i = 0; cands[i] && !handle; i++) {
            handle = dlopen(cands[i], RTLD_LAZY);
        }
        if (!handle) return false;

        auto sym = [&](auto &fn, const char *name) -> bool {
            fn = reinterpret_cast<std::decay_t<decltype(fn)>>(dlsym(handle, name));
            return fn != nullptr;
        };

        return sym(scanner_create, "zbar_image_scanner_create") &&
               sym(scanner_destroy, "zbar_image_scanner_destroy") &&
               sym(scanner_set_config, "zbar_image_scanner_set_config") &&
               sym(image_create, "zbar_image_create") &&
               sym(image_destroy, "zbar_image_destroy") &&
               sym(image_set_format, "zbar_image_set_format") &&
               sym(image_set_size, "zbar_image_set_size") &&
               sym(image_set_data, "zbar_image_set_data") &&
               sym(scan_image, "zbar_scan_image") &&
               sym(image_first_symbol, "zbar_image_first_symbol") &&
               sym(symbol_next, "zbar_symbol_next") &&
               sym(symbol_get_type, "zbar_symbol_get_type") &&
               sym(symbol_get_type_name, "zbar_get_symbol_name") &&
               sym(symbol_get_data, "zbar_symbol_get_data");
    }

    ~ZbarApi()
    {
        if (handle) dlclose(handle);
    }
};

void configure_rpi_env()
{
    struct stat st{};
    if (stat("/opt/rpi-libcamera/usr/lib/aarch64-linux-gnu", &st) == 0 && S_ISDIR(st.st_mode)) {
        setenv("LIBCAMERA_IPA_MODULE_PATH",
               "/opt/rpi-libcamera/usr/lib/aarch64-linux-gnu/libcamera/ipa", 0);
        setenv("LIBCAMERA_IPA_PROXY_PATH",
               "/opt/rpi-libcamera/usr/libexec/aarch64-linux-gnu/libcamera", 0);
        setenv("LIBCAMERA_IPA_CONFIG_PATH",
               "/opt/rpi-libcamera/usr/share/libcamera/ipa", 0);
        if (stat("/opt/rpi-libcamera/usr/share/libcamera/pipeline/rpi/vc4/rpi_apps.yaml", &st) == 0) {
            setenv("LIBCAMERA_RPI_CONFIG_FILE",
                   "/opt/rpi-libcamera/usr/share/libcamera/pipeline/rpi/vc4/rpi_apps.yaml", 0);
        }
    }
    setenv("LIBCAMERA_LOG_LEVELS", "*:ERROR", 0);
}

inline uint8_t sample_pixel_luma(const uint8_t *src, size_t src_len,
                                 uint32_t x, uint32_t y, uint32_t stride,
                                 const libcamera::PixelFormat &fmt)
{
    if (fmt == libcamera::formats::YUYV || fmt == libcamera::formats::YVYU) {
        size_t off = static_cast<size_t>(y) * stride + static_cast<size_t>(x) * 2U;
        return (off < src_len) ? src[off] : 0;
    }
    if (fmt == libcamera::formats::BGR888 || fmt == libcamera::formats::RGB888) {
        size_t off = static_cast<size_t>(y) * stride + static_cast<size_t>(x) * 3U;
        if (off + 2 >= src_len) return 0;
        bool is_bgr = (fmt == libcamera::formats::BGR888);
        uint32_t r = is_bgr ? src[off + 2] : src[off + 0];
        uint32_t g = src[off + 1];
        uint32_t b = is_bgr ? src[off + 0] : src[off + 2];
        return static_cast<uint8_t>((77U * r + 150U * g + 29U * b) >> 8);
    }
    size_t off = static_cast<size_t>(y) * stride + x;
    return (off < src_len) ? src[off] : 0;
}

void extract_luma(const uint8_t *src, size_t src_len,
                  uint32_t w, uint32_t h, uint32_t stride,
                  const libcamera::PixelFormat &fmt,
                  bool sw_rot180,
                  std::vector<uint8_t> &luma)
{
    luma.resize(static_cast<size_t>(w) * h);
    const bool planar_y = (fmt == libcamera::formats::YUV420 || fmt == libcamera::formats::NV12 ||
                           fmt == libcamera::formats::NV21 || fmt == libcamera::formats::R8);
    if (planar_y && !sw_rot180) {
        for (uint32_t y = 0; y < h; y++) {
            size_t off = static_cast<size_t>(y) * stride;
            if (off + w <= src_len)
                std::memcpy(&luma[static_cast<size_t>(y) * w], src + off, w);
        }
        return;
    }
    if (planar_y && sw_rot180) {
        for (uint32_t y = 0; y < h; y++) {
            size_t src_off = static_cast<size_t>(h - 1U - y) * stride;
            uint8_t *dst = &luma[static_cast<size_t>(y) * w];
            if (src_off + w <= src_len) {
                const uint8_t *srow = src + src_off;
                for (uint32_t x = 0; x < w; x++) {
                    dst[x] = srow[w - 1U - x];
                }
            }
        }
        return;
    }
    for (uint32_t y = 0; y < h; y++) {
        uint32_t sy = sw_rot180 ? (h - 1U - y) : y;
        uint8_t *dst = &luma[static_cast<size_t>(y) * w];
        for (uint32_t x = 0; x < w; x++) {
            uint32_t sx = sw_rot180 ? (w - 1U - x) : x;
            dst[x] = sample_pixel_luma(src, src_len, sx, sy, stride, fmt);
        }
    }
}

class PreviewWriter {
public:
    PreviewWriter(std::string path, bool color) : path_(std::move(path)), color_(color)
    {
        if (path_.empty()) return;
        is_shm_ = (path_.size() >= 4 &&
                   (path_.compare(path_.size() - 4, 4, ".shm") == 0 ||
                    path_.compare(path_.size() - 4, 4, ".bin") == 0));
        if (!is_shm_) return;

        map_size_ += (color_ ? 3 : 1) * PREVIEW_W * PREVIEW_H;
        std::string new_path = path_ + ".new";
        int fd = open(new_path.c_str(), O_CREAT | O_RDWR | O_TRUNC | O_CLOEXEC, 0644);
        if (fd < 0) return;
        (void)fchmod(fd, 0644);
        if (ftruncate(fd, static_cast<off_t>(map_size_)) != 0) {
            close(fd);
            unlink(new_path.c_str());
            return;
        }
        void *m = mmap(nullptr, map_size_, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        close(fd);
        if (m == MAP_FAILED) {
            unlink(new_path.c_str());
            return;
        }
        shm_ = static_cast<PreviewShmLayout *>(m);
        std::memset(shm_, 0, map_size_);
        shm_->magic = PREVIEW_MAGIC;
        shm_->width = PREVIEW_W;
        shm_->height = PREVIEW_H;
        shm_->extensions = 1;
        __atomic_store_n(&shm_->seq, 0U, __ATOMIC_RELEASE);
        if (std::rename(new_path.c_str(), path_.c_str()) != 0) {
            munmap(shm_, map_size_);
            shm_ = nullptr;
            unlink(new_path.c_str());
        }
    }

    ~PreviewWriter()
    {
        if (shm_) {
            munmap(shm_, map_size_);
            shm_ = nullptr;
        }
        if (!path_.empty()) {
            unlink(path_.c_str());
            unlink((path_ + ".new").c_str());
            unlink((path_ + ".tmp").c_str());
        }
    }

    // The UI owns this counter after publication. A cumulative count keeps
    // rapid presses between two camera frames from collapsing into one.
    unsigned extra_seconds() const
    {
        if (!shm_) return 0;
        const unsigned count = __atomic_load_n(&shm_->extensions, __ATOMIC_RELAXED);
        return count ? (count - 1) * 10 : 0;
    }

    // Use the first frame's actual field of view, in sensor coordinates.
    // Apply the crop before ISP scaling so zbar benefits from the zoom too.
    void observe_crop(const libcamera::Request &req, bool stats)
    {
        if (!shm_ || !color_) return;
        auto crop = req.metadata().get(libcamera::controls::ScalerCrop);
        if (!crop || crop->isNull()) return;
        if (full_.isNull()) full_ = *crop;
        if (stats && *crop != last_) {
            std::fprintf(stderr, "ScalerCrop %s\n", crop->toString().c_str());
            last_ = *crop;
        }
        shm_->can_zoom = 1;
    }

    void apply_zoom(libcamera::Request &req)
    {
        if (full_.isNull()) return;
        const bool zoomed = __atomic_load_n(&shm_->zoom, __ATOMIC_RELAXED) == 2;
        if (zoomed == zoomed_) return;
        zoomed_ = zoomed;
        const unsigned factor = zoomed ? 2 : 1;
        libcamera::Size size(full_.width / factor, full_.height / factor);
        req.controls().set(libcamera::controls::ScalerCrop, size.centeredTo(full_.center()));
    }

    void update(const uint8_t *src, size_t src_len,
                uint32_t w, uint32_t h, uint32_t stride,
                const libcamera::PixelFormat &fmt, bool sw_rot180)
    {
        if (path_.empty() || w == 0 || h == 0) return;

        // The IMX219 pipeline uses contiguous I420 with half-stride chroma.
        const size_t y_len = static_cast<size_t>(stride) * h;
        if (shm_ && color_ && fmt == libcamera::formats::YUV420 &&
            stride >= w && !(stride % 2) && !(h % 2) && src_len >= y_len + y_len / 2) {
            uint8_t rgb[PREVIEW_W * PREVIEW_H * 3];
            auto *dst = rgb;
            auto channel = [](int v) { return static_cast<uint8_t>(std::clamp(v, 0, 255)); };
            for (unsigned py = 0; py < PREVIEW_H; ++py) {
                unsigned y = (2 * py + 1) * h / (2 * PREVIEW_H);
                if (sw_rot180) y = h - 1 - y;
                for (unsigned px = 0; px < PREVIEW_W; ++px) {
                    unsigned x = (2 * px + 1) * w / (2 * PREVIEW_W);
                    if (sw_rot180) x = w - 1 - x;
                    const size_t uv = y_len + (y / 2) * (stride / 2) + x / 2;
                    int l = src[y * stride + x];
                    int u = src[uv] - 128, v = src[uv + y_len / 4] - 128;
                    // Full-range sYCC (BT.601).
                    *dst++ = channel(l + ((359 * v + 128) >> 8));
                    *dst++ = channel(l - ((88 * u + 183 * v + 128) >> 8));
                    *dst++ = channel(l + ((454 * u + 128) >> 8));
                }
            }
            publish(rgb, sizeof(rgb), true);
            return;
        }
        uint8_t small_buf[PREVIEW_W * PREVIEW_H];
        const bool planar_y = (fmt == libcamera::formats::YUV420 || fmt == libcamera::formats::NV12 ||
                               fmt == libcamera::formats::NV21 || fmt == libcamera::formats::R8);

        uint32_t frame_lo = 255, frame_hi = 0;
        for (uint32_t py = 0; py < PREVIEW_H; py++) {
            uint32_t sy = ((py * 2U + 1U) * h) / (PREVIEW_H * 2U);
            if (sw_rot180) sy = h - 1U - sy;
            uint8_t *drow = &small_buf[py * PREVIEW_W];

            if (planar_y && static_cast<size_t>(sy) * stride + w <= src_len) {
                const uint8_t *srow = src + static_cast<size_t>(sy) * stride;
                for (uint32_t px = 0; px < PREVIEW_W; px++) {
                    uint32_t sx = ((px * 2U + 1U) * w) / (PREVIEW_W * 2U);
                    if (sw_rot180) sx = w - 1U - sx;
                    uint8_t v = srow[sx];
                    drow[px] = v;
                    if (v < frame_lo) frame_lo = v;
                    if (v > frame_hi) frame_hi = v;
                }
            } else {
                for (uint32_t px = 0; px < PREVIEW_W; px++) {
                    uint32_t sx = ((px * 2U + 1U) * w) / (PREVIEW_W * 2U);
                    if (sw_rot180) sx = w - 1U - sx;
                    uint8_t v = sample_pixel_luma(src, src_len, sx, sy, stride, fmt);
                    drow[px] = v;
                    if (v < frame_lo) frame_lo = v;
                    if (v > frame_hi) frame_hi = v;
                }
            }
        }

        if (!ema_init_) {
            ema_lo_ = static_cast<int>(frame_lo);
            ema_hi_ = static_cast<int>(frame_hi);
            ema_init_ = true;
        } else {
            ema_lo_ = (ema_lo_ * 7 + static_cast<int>(frame_lo)) / 8;
            ema_hi_ = (ema_hi_ * 7 + static_cast<int>(frame_hi)) / 8;
        }

        if (ema_hi_ > ema_lo_ + 36) {
            int span = ema_hi_ - ema_lo_;
            for (size_t i = 0; i < sizeof(small_buf); i++) {
                int v = ((static_cast<int>(small_buf[i]) - ema_lo_) * 255) / span;
                small_buf[i] = static_cast<uint8_t>(std::clamp(v, 0, 255));
            }
        }

        if (shm_) {
            publish(small_buf, sizeof(small_buf), false);
            return;
        }

        std::string tmp_path = path_ + ".tmp";
        FILE *fp = std::fopen(tmp_path.c_str(), "wb");
        if (!fp) return;
        std::fprintf(fp, "P5\n%u %u\n255\n", PREVIEW_W, PREVIEW_H);
        std::fwrite(small_buf, 1, sizeof(small_buf), fp);
        std::fclose(fp);
        chmod(tmp_path.c_str(), 0644);
        std::rename(tmp_path.c_str(), path_.c_str());
    }

private:
    void publish(const uint8_t *pixels, size_t len, bool rgb)
    {
        __atomic_store_n(&shm_->seq, seq_ + 1U, __ATOMIC_RELAXED);
        __atomic_thread_fence(__ATOMIC_ACQ_REL);
        shm_->rgb = rgb;
        std::memcpy(reinterpret_cast<uint8_t *>(shm_) + sizeof(PreviewShmLayout), pixels, len);
        seq_ += 2U;
        __atomic_store_n(&shm_->seq, seq_, __ATOMIC_RELEASE);
    }

    std::string path_;
    bool color_;
    size_t map_size_ = sizeof(PreviewShmLayout);
    libcamera::Rectangle full_, last_;
    bool zoomed_ = false;
    bool is_shm_ = false;
    PreviewShmLayout *shm_ = nullptr;
    uint32_t seq_ = 0;
    bool ema_init_ = false;
    int ema_lo_ = 16;
    int ema_hi_ = 235;
};

bool write_full_pgm(const std::string &path, const uint8_t *luma, uint32_t w, uint32_t h)
{
    FILE *fp = std::fopen(path.c_str(), "wb");
    if (!fp) return false;
    std::fprintf(fp, "P5\n%u %u\n255\n", w, h);
    std::fwrite(luma, 1, static_cast<size_t>(w) * h, fp);
    std::fclose(fp);
    return true;
}

bool is_tunnel_qr_payload(const char *raw)
{
    if (!raw) return false;
    const unsigned char *u = reinterpret_cast<const unsigned char *>(raw);
    if (u[0] == 0xEF && u[1] == 0xBB && u[2] == 0xBF) u += 3;
    while (*u == ' ' || *u == '\t' || *u == '\r' || *u == '\n') u++;
    const char *p = reinterpret_cast<const char *>(u);
    if (*p == '{') return true;
    if (strncasecmp(p, "[interface]", 11) == 0) return true;
    if (strcasestr(p, "[Interface]") != nullptr && strcasestr(p, "[Peer]") != nullptr) return true;
    const char *schemes[] = {
        "socks5://", "socks5h://", "socks://", "http://", "https://",
        "ss://", "vless://", "trojan://", "hy2://", "hysteria2://",
        "ssh://", "ligolo://", "tailscale://", nullptr
    };
    for (int i = 0; schemes[i]; i++) {
        if (strncasecmp(p, schemes[i], std::strlen(schemes[i])) == 0) return true;
    }
    return false;
}

bool try_zbar_scan(ZbarApi &zb, void *scanner, const uint8_t *luma, uint32_t w, uint32_t h,
                   bool wifi_only, bool tunnel_only, std::string &sym_out, std::string &data_out)
{
    void *img = zb.image_create();
    if (!img) return false;
    unsigned long y800 = static_cast<unsigned long>('Y') |
                         (static_cast<unsigned long>('8') << 8) |
                         (static_cast<unsigned long>('0') << 16) |
                         (static_cast<unsigned long>('0') << 24);
    zb.image_set_format(img, y800);
    zb.image_set_size(img, w, h);
    zb.image_set_data(img, luma, static_cast<unsigned long>(w) * h, nullptr);

    int n = zb.scan_image(scanner, img);
    bool found = false;
    if (n > 0) {
        for (const void *s = zb.image_first_symbol(img); s; s = zb.symbol_next(s)) {
            int t = zb.symbol_get_type(s);
            const char *tname = zb.symbol_get_type_name(t);
            const char *d = zb.symbol_get_data(s);
            if (tname && d && *d) {
                if ((wifi_only || tunnel_only) && std::strcmp(tname, "QR-Code") != 0) {
                    continue;
                }
                if (wifi_only && strncasecmp(d, "WIFI:", 5) != 0) {
                    continue;
                }
                if (tunnel_only && !is_tunnel_qr_payload(d)) {
                    continue;
                }
                sym_out = tname;
                data_out = d;
                found = true;
                break;
            }
        }
    }
    zb.image_destroy(img);
    return found;
}

// Only the decoder thread uses these buffers. The original frame remains
// available for --out even when recognition succeeds at half resolution.
struct AdaptiveDecoder {
    unsigned attempts = 0, full_scans = 0;
    std::vector<uint8_t> reduced, stretched;

    bool scan(ZbarApi &zb, void *scanner, const std::vector<uint8_t> &frame,
              unsigned width, unsigned height, bool wifi_only, bool tunnel_only,
              std::string &sym, std::string &data)
    {
        ++attempts;
        const bool reduce = width >= 1640 && height >= 1232;
        const bool full = !reduce || qr::use_full_resolution(attempts);
        if (full) {
            ++full_scans;
        } else {
            qr::half_luma(frame.data(), width, height, reduced);
            width /= 2;
            height /= 2;
        }
        const auto &input = full ? frame : reduced;
        auto decode = [&](const std::vector<uint8_t> &pixels) {
            return try_zbar_scan(zb, scanner, pixels.data(), width, height,
                                 wifi_only, tunnel_only, sym, data);
        };
        if (decode(input)) return true;

        // Keep the contrast retry on alternate fast passes. Never double
        // the cost of a high-resolution fallback.
        if ((reduce && full) || attempts % 2 != 0) return false;
        uint8_t lo = 255, hi = 0;
        for (size_t i = 0; i < input.size(); i += 16) {
            lo = std::min(lo, input[i]);
            hi = std::max(hi, input[i]);
        }
        if (hi <= lo + 20) return false;
        stretched.resize(input.size());
        for (size_t i = 0; i < input.size(); ++i) {
            int v = (input[i] - lo) * 255 / (hi - lo);
            stretched[i] = static_cast<uint8_t>(std::clamp(v, 0, 255));
        }
        return decode(stretched);
    }
};

} /* namespace */

static std::string default_cancel_path()
{
    const char *rt = std::getenv("XDG_RUNTIME_DIR");
    std::string base = (rt && *rt) ? std::string(rt)
                                   : ("/run/user/" + std::to_string(geteuid()));
    struct stat st{};
    if (stat(base.c_str(), &st) != 0 || !S_ISDIR(st.st_mode)) {
        base = "/run/czctl-" + std::to_string(geteuid());
        mkdir(base.c_str(), 0700);
    }
    std::string sub = base + "/czctl";
    mkdir(sub.c_str(), 0700);
    return sub + "/cz_qr_cancel";
}

int main(int argc, char **argv)
{
    double scan_sec = 0.0;
    int burst_count = 4;
    bool print_stats = false, color = false;
    bool wifi_only = false;
    bool tunnel_only = false;
    std::string out_file;
    std::string preview_file;
    std::string cancel_file;

    for (int i = 1; i < argc; i++) {
        if (std::strcmp(argv[i], "--scan") == 0 && i + 1 < argc) {
            scan_sec = std::atof(argv[++i]);
        } else if (std::strcmp(argv[i], "--preview") == 0 && i + 1 < argc) {
            preview_file = argv[++i];
        } else if (std::strcmp(argv[i], "--cancel") == 0 && i + 1 < argc) {
            cancel_file = argv[++i];
        } else if (std::strcmp(argv[i], "--out") == 0 && i + 1 < argc) {
            out_file = argv[++i];
        } else if (std::strcmp(argv[i], "--burst") == 0 && i + 1 < argc) {
            burst_count = std::atoi(argv[++i]);
        } else if (std::strcmp(argv[i], "--wifi-only") == 0) {
            wifi_only = true;
        } else if (std::strcmp(argv[i], "--tunnel-only") == 0) {
            tunnel_only = true;
        } else if (std::strcmp(argv[i], "--color") == 0) {
            color = true;
        } else if (std::strcmp(argv[i], "--stats") == 0) {
            print_stats = true;
        }
    }

    if (scan_sec <= 0.0 && out_file.empty()) {
        std::fprintf(stderr,
                     "Usage: cz-qr-scan [--scan <sec> [--preview <file.shm|file.pgm>] [--color] "
                     "[--cancel <path>] [--wifi-only|--tunnel-only]] [--out <file.pgm> [--burst N]] [--stats]\n");
        return 2;
    }

    std::signal(SIGINT, on_signal);
    std::signal(SIGTERM, on_signal);
    if (cancel_file.empty())
        cancel_file = default_cancel_path();
    if (scan_sec > 0.0) {
        unlink(cancel_file.c_str());
    }
    configure_rpi_env();

    ZbarApi zb;
    void *zb_scanner = nullptr;
    if (scan_sec > 0.0) {
        if (!zb.load()) {
            std::fprintf(stderr, "libzbar.so.0 not found (install Kali package `libzbar0t64`)\n");
            return 3;
        }
        zb_scanner = zb.scanner_create();
        if (!zb_scanner) {
            std::fprintf(stderr, "Failed to initialize zbar scanner\n");
            return 3;
        }
        // The filtered modes only accept QR codes. Avoid searching the
        // larger frames for 1D barcodes that would be discarded anyway.
        constexpr int enable = 0, qr_code = 64; // ZBAR_CFG_ENABLE, ZBAR_QRCODE
        if (wifi_only || tunnel_only) {
            zb.scanner_set_config(zb_scanner, 0, enable, 0);
            if (zb.scanner_set_config(zb_scanner, qr_code, enable, 1) != 0)
                zb.scanner_set_config(zb_scanner, 0, enable, 1);
        } else {
            zb.scanner_set_config(zb_scanner, 0, enable, 1);
        }
    }

    PreviewWriter preview_writer(preview_file, color);

    libcamera::CameraManager cm;
    if (cm.start() != 0) {
        if (zb_scanner) zb.scanner_destroy(zb_scanner);
        std::fprintf(stderr, "Failed to start Raspberry Pi libcamera manager\n");
        return 1;
    }

    int exit_code = (scan_sec > 0.0) ? 4 : 0;
    std::string found_sym, found_data;
    std::vector<uint8_t> final_luma;
    uint32_t final_w = 0, final_h = 0;

    {
        auto cams = cm.cameras();
        if (cams.empty()) {
            std::fprintf(stderr, "No CSI camera (IMX219) detected by libcamera\n");
            exit_code = 1;
        } else {
            std::shared_ptr<libcamera::Camera> cam = cams[0];
            if (cam->acquire() != 0) {
                std::fprintf(stderr, "IMX219 camera is busy (close Camera app first)\n");
                exit_code = 1;
            } else {
                auto config = cam->generateConfiguration({ libcamera::StreamRole::Viewfinder });
                if (!config || config->empty()) {
                    cam->release();
                    std::fprintf(stderr, "Failed to generate IMX219 stream configuration\n");
                    exit_code = 1;
                } else {
                    config->orientation = libcamera::Orientation::Rotate180;
                    config->at(0).size = { 1640, 1232 };
                    config->at(0).pixelFormat = libcamera::formats::YUV420;
                    if (color) config->at(0).colorSpace = libcamera::ColorSpace::Sycc;
                    config->at(0).bufferCount = 4;

                    if (config->validate() == libcamera::CameraConfiguration::Invalid ||
                        cam->configure(config.get()) != 0) {
                        cam->release();
                        std::fprintf(stderr, "Failed to configure IMX219 stream\n");
                        exit_code = 1;
                    } else {
                        const bool need_sw_rot180 =
                            (config->orientation != libcamera::Orientation::Rotate180);
                        libcamera::Stream *stream = config->at(0).stream();
                        const uint32_t width = config->at(0).size.width;
                        const uint32_t height = config->at(0).size.height;
                        const uint32_t stride = config->at(0).stride;
                        const libcamera::PixelFormat pix_fmt = config->at(0).pixelFormat;
                        final_w = width;
                        final_h = height;

                        libcamera::FrameBufferAllocator allocator(cam);
                        if (allocator.allocate(stream) < 0) {
                            cam->release();
                            std::fprintf(stderr, "Failed to allocate IMX219 DMA framebuffers\n");
                            exit_code = 1;
                        } else {
                            const auto &buffers = allocator.buffers(stream);
                            struct MappedPlane {
                                void *base = MAP_FAILED;
                                size_t map_len = 0;
                                const uint8_t *addr = nullptr;
                                size_t len = 0;
                                int dmabuf_fd = -1;
                            };
                            std::vector<MappedPlane> mapped(buffers.size());
                            bool mmap_ok = true;
                            for (size_t i = 0; i < buffers.size(); i++) {
                                const auto &pl = buffers[i]->planes()[0];
                                size_t map_len = pl.offset + pl.length;
                                // libcamera can expose Y, U and V as separate spans of one fd.
                                if (color && pix_fmt == libcamera::formats::YUV420) {
                                    for (const auto &plane : buffers[i]->planes()) {
                                        if (plane.fd.get() == pl.fd.get() && plane.offset == map_len)
                                            map_len += plane.length;
                                    }
                                }
                                void *m = mmap(nullptr, map_len, PROT_READ, MAP_SHARED, pl.fd.get(), 0);
                                if (m == MAP_FAILED) {
                                    mmap_ok = false;
                                    break;
                                }
                                mapped[i] = {
                                    m,
                                    map_len,
                                    static_cast<const uint8_t *>(m) + pl.offset,
                                    map_len - pl.offset,
                                    pl.fd.get(),
                                };
                            }

                            if (!mmap_ok) {
                                for (auto &mp : mapped) {
                                    if (mp.base != MAP_FAILED) munmap(mp.base, mp.map_len);
                                }
                                allocator.free(stream);
                                cam->release();
                                std::fprintf(stderr, "mmap failed on IMX219 DMA buffer\n");
                                exit_code = 1;
                            } else {
                                std::mutex mtx;
                                std::condition_variable cv;
                                std::queue<libcamera::Request *> done_q;

                                cam->requestCompleted.connect(cam.get(), [&](libcamera::Request *req) {
                                    if (req->status() == libcamera::Request::RequestCancelled) return;
                                    std::lock_guard<std::mutex> lk(mtx);
                                    done_q.push(req);
                                    cv.notify_one();
                                });

                                std::vector<std::unique_ptr<libcamera::Request>> requests;
                                for (size_t i = 0; i < buffers.size(); i++) {
                                    auto req = cam->createRequest(i);
                                    if (!req || req->addBuffer(stream, buffers[i].get()) < 0) continue;
                                    requests.push_back(std::move(req));
                                }

                                libcamera::ControlList start_ctrls(cam->controls());
                                if (scan_sec > 0.0) {
                                    const int64_t frame_dur[2] = { 16666, 33333 };
                                    start_ctrls.set(libcamera::controls::FrameDurationLimits, frame_dur);
                                }

                                if (cam->start(&start_ctrls) != 0) {
                                    cam->requestCompleted.disconnect();
                                    requests.clear();
                                    for (auto &mp : mapped) {
                                        if (mp.base != MAP_FAILED) munmap(mp.base, mp.map_len);
                                    }
                                    allocator.free(stream);
                                    cam->release();
                                    std::fprintf(stderr, "Failed to start IMX219 capture stream\n");
                                    exit_code = 1;
                                } else {
                                    for (auto &req : requests) {
                                        cam->queueRequest(req.get());
                                    }

                                    std::mutex zb_mtx;
                                    std::condition_variable zb_cv;
                                    std::vector<uint8_t> zb_buf;
                                    bool zb_busy = false;
                                    bool zb_quit = false;
                                    std::atomic<bool> zb_found{false};
                                    AdaptiveDecoder decoder;

                                    std::thread zb_worker;
                                    if (scan_sec > 0.0 && zb_scanner) {
                                        zb_worker = std::thread([&]() {
                                            while (true) {
                                                {
                                                    std::unique_lock<std::mutex> zlk(zb_mtx);
                                                    zb_cv.wait(zlk, [&] { return zb_busy || zb_quit; });
                                                    if (zb_quit) break;
                                                }

                                                std::string sym, dat;
                                                const bool hit = decoder.scan(zb, zb_scanner, zb_buf,
                                                                              width, height, wifi_only,
                                                                              tunnel_only, sym, dat);

                                                bool notify_hit = false;
                                                {
                                                    std::lock_guard<std::mutex> zlk(zb_mtx);
                                                    if (hit && !zb_found.load()) {
                                                        found_sym = std::move(sym);
                                                        found_data = std::move(dat);
                                                        if (!out_file.empty()) final_luma = zb_buf;
                                                        zb_found.store(true);
                                                        zb_busy = false;
                                                        zb_quit = true;
                                                        notify_hit = true;
                                                    } else {
                                                        zb_busy = false;
                                                    }
                                                }
                                                if (notify_hit) {
                                                    {
                                                        std::lock_guard<std::mutex> lk(mtx);
                                                    }
                                                    cv.notify_all();
                                                    break;
                                                }
                                            }
                                        });
                                    }

                                    auto t_start = std::chrono::steady_clock::now();
                                    int frames_seen = 0;

                                    while (!g_stop.load()) {
                                        libcamera::Request *req = nullptr;
                                        {
                                            std::unique_lock<std::mutex> lk(mtx);
                                            cv.wait_for(lk, std::chrono::milliseconds(50), [&] {
                                                return !done_q.empty() || g_stop.load() || zb_found.load();
                                            });
                                            if (zb_found.load()) {
                                                exit_code = 0;
                                                break;
                                            }
                                            if (g_stop.load()) {
                                                exit_code = 130;
                                                break;
                                            }
                                            if (!done_q.empty()) {
                                                req = done_q.front();
                                                done_q.pop();
                                            }
                                        }

                                        if (req) {
                                            size_t idx = static_cast<size_t>(req->cookie());
                                            frames_seen++;
                                            if (idx < mapped.size()) {
                                                DmaBufReadGuard guard(mapped[idx].dmabuf_fd);
                                                if (scan_sec > 0.0) {
                                                    preview_writer.observe_crop(*req, print_stats);
                                                    preview_writer.update(mapped[idx].addr, mapped[idx].len,
                                                                          width, height, stride,
                                                                          pix_fmt, need_sw_rot180);
                                                    if (frames_seen >= 2) {
                                                        std::unique_lock<std::mutex> zlk(zb_mtx, std::try_to_lock);
                                                        if (zlk.owns_lock()) {
                                                            if (zb_found.load()) {
                                                                exit_code = 0;
                                                                break;
                                                            }
                                                            if (!zb_busy && !zb_quit) {
                                                                extract_luma(mapped[idx].addr, mapped[idx].len,
                                                                             width, height, stride, pix_fmt,
                                                                             need_sw_rot180, zb_buf);
                                                                zb_busy = true;
                                                                zlk.unlock();
                                                                zb_cv.notify_one();
                                                            }
                                                        }
                                                    }
                                                } else if (frames_seen >= burst_count) {
                                                    extract_luma(mapped[idx].addr, mapped[idx].len,
                                                                 width, height, stride, pix_fmt,
                                                                 need_sw_rot180, final_luma);
                                                    if (!write_full_pgm(out_file, final_luma.data(), width, height)) {
                                                        std::fprintf(stderr, "Failed to write %s\n", out_file.c_str());
                                                        exit_code = 1;
                                                    }
                                                    break;
                                                }
                                            }

                                            req->reuse(libcamera::Request::ReuseBuffers);
                                            preview_writer.apply_zoom(*req);
                                            cam->queueRequest(req);
                                        }

                                        if (scan_sec > 0.0) {
                                            if (access(cancel_file.c_str(), F_OK) == 0) {
                                                unlink(cancel_file.c_str());
                                                exit_code = 130;
                                                break;
                                            }
                                            double elapsed = std::chrono::duration<double>(
                                                std::chrono::steady_clock::now() - t_start).count();
                                            if (elapsed >= scan_sec + preview_writer.extra_seconds()) {
                                                exit_code = 4;
                                                break;
                                            }
                                        }
                                    }

                                    if (zb_worker.joinable()) {
                                        {
                                            std::lock_guard<std::mutex> zlk(zb_mtx);
                                            zb_quit = true;
                                        }
                                        zb_cv.notify_all();
                                        zb_worker.join();
                                        if (zb_found.load()) exit_code = 0;
                                    }

                                    double total_sec = std::chrono::duration<double>(
                                        std::chrono::steady_clock::now() - t_start).count();
                                    if (print_stats && total_sec > 0.0) {
                                        std::fprintf(stderr,
                                                     "cz-qr-scan stats: frames=%d fps=%.1f size=%ux%u "
                                                     "hw_rot180=%d zbar_scans=%u full_scans=%u\n",
                                                     frames_seen, frames_seen / total_sec,
                                                     width, height, need_sw_rot180 ? 0 : 1,
                                                     decoder.attempts, decoder.full_scans);
                                    }

                                    cam->stop();
                                    cam->requestCompleted.disconnect();
                                    requests.clear();
                                    for (auto &mp : mapped) {
                                        if (mp.base != MAP_FAILED) munmap(mp.base, mp.map_len);
                                    }
                                    allocator.free(stream);
                                    cam->release();
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    cm.stop();
    if (zb_scanner) zb.scanner_destroy(zb_scanner);

    if (exit_code == 0 && scan_sec > 0.0) {
        if (!out_file.empty() && !final_luma.empty())
            write_full_pgm(out_file, final_luma.data(), final_w, final_h);
        std::printf("%s\t%s\n", found_sym.c_str(), found_data.c_str());
        std::fflush(stdout);
    }
    return exit_code;
}
