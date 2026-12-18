#pragma once

#include "qr-resolution.h"
#include <algorithm>
#include <cstring>
#include <dlfcn.h>
#include <string>
#include <strings.h>
#include <type_traits>

namespace qr {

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

inline bool configure_scanner(ZbarApi &zb, void *scanner, bool qr_only, bool all_barcodes)
{
    constexpr int enable = 0, qr_code = 64; // ZBAR_CFG_ENABLE, ZBAR_QRCODE
    if (!qr_only && all_barcodes)
        return zb.scanner_set_config(scanner, 0, enable, 1) == 0;

    zb.scanner_set_config(scanner, 0, enable, 0);
    if (zb.scanner_set_config(scanner, qr_code, enable, 1) != 0) return false;
    if (!qr_only) {
        // EAN-13, UPC-A, Code 128 and Code 39. Avoid weak 1D hits on QR grids.
        for (int type : {13, 12, 128, 39})
            zb.scanner_set_config(scanner, type, enable, 1);
    }
    return true;
}

inline bool is_tunnel_qr_payload(const char *raw)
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
        "vmess://", "tuic://", "wireguard://", "wg://",
        "ssh://", "ligolo://", "tailscale://", nullptr
    };
    for (int i = 0; schemes[i]; i++) {
        if (strncasecmp(p, schemes[i], std::strlen(schemes[i])) == 0) return true;
    }
    return false;
}

inline bool try_zbar_scan(ZbarApi &zb, void *scanner, const uint8_t *luma, uint32_t w, uint32_t h,
                          bool wifi_only, bool tunnel_only, std::string &sym_out,
                          std::string &data_out)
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

// Note on optical limits: the stock fixed-focus IMX219 (~40-50 cm sharp working
// distance) reliably resolves monitor, smartphone, and printed QRs, plus low-density
// codes at 2x ScalerCrop. Dense QRs rendered on ~20 mm handheld LCDs (320x170) sit
// below the close-range optical blur circle; use local RF/wired transport instead of DSP.
//
// The camera hands over one owned buffer, either pre-sampled or full size.
// The decoder alone touches zbar, scan counters and retry scratch space.
struct AdaptiveDecoder {
    unsigned attempts = 0, full_scans = 0, centre_scans = 0, fast_misses = 0;
    unsigned inversions = 0, stretches = 0;
    std::vector<uint8_t> reduced, retry;

    bool scan(ZbarApi &zb, void *scanner, const std::vector<uint8_t> &frame,
              unsigned width, unsigned height, Pass pass, bool prepared,
              bool wifi_only, bool tunnel_only, std::string &sym, std::string &data)
    {
        ++attempts;
        const auto decode = [&](const std::vector<uint8_t> &pixels) {
            return try_zbar_scan(zb, scanner, pixels.data(), width, height,
                                 wifi_only, tunnel_only, sym, data);
        };
        if (pass == Pass::Full) {
            ++full_scans;
            auto density = [&](int step) {
                // ZBAR_CFG_X_DENSITY and ZBAR_CFG_Y_DENSITY.
                for (int axis : {0x100, 0x101}) zb.scanner_set_config(scanner, 0, axis, step);
            };
            density(2);
            const bool found = decode(frame);
            density(1);
            return found;
        }

        if (pass == Pass::Centre) ++centre_scans;
        if (!prepared) fast_luma(frame.data(), width, height, width, pass, reduced);
        width /= 2;
        height /= 2;
        const auto &input = prepared ? frame : reduced;
        if (decode(input)) return true;
        ++fast_misses;
        if (fast_misses % 4 == 0) {
            ++inversions;
            retry.resize(input.size());
            std::transform(input.begin(), input.end(), retry.begin(),
                           [](uint8_t pixel) { return pixel ^ 0xff; });
            return decode(retry);
        }
        if (fast_misses % 2 == 0 || !stretch_centre(input.data(), width, height, retry)) return false;
        ++stretches;
        return decode(retry);
    }
};

} // namespace qr
