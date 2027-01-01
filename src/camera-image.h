#pragma once

#include <algorithm>
#include <array>
#include <cstddef>
#include <cstdint>
#include <dlfcn.h>
#include <type_traits>
#include <vector>

namespace cam {

// Planar 8-bit YUV. Without chroma (`u` is null) the picture is grey.
struct Yuv {
    const uint8_t *y = nullptr, *u = nullptr, *v = nullptr;
    unsigned w = 0, h = 0, stride = 0, cstride = 0;
    unsigned sx = 1, sy = 1; // log2 of the chroma subsampling
};

struct Rect {
    int x = 0, y = 0;
    unsigned w = 0, h = 0;
};

// The largest part of a w x h picture around (cx, cy) with the shape of dw x dh:
// all of it to fit, or dw x dh of its own pixels at 1:1. It never leaves the picture.
inline Rect window(unsigned w, unsigned h, unsigned dw, unsigned dh, bool actual, int cx, int cy)
{
    if (!actual) return {0, 0, w, h};
    const unsigned rw = std::min(w, dw), rh = std::min(h, dh);
    cx = std::clamp(cx, 0, static_cast<int>(w));
    cy = std::clamp(cy, 0, static_cast<int>(h));
    return {std::clamp(cx - static_cast<int>(rw / 2), 0, static_cast<int>(w - rw)),
            std::clamp(cy - static_cast<int>(rh / 2), 0, static_cast<int>(h - rh)), rw, rh};
}

// Draw `from` into an RGB888 picture, keeping its shape and centring it on black.
inline void render(const Yuv &src, Rect from, uint8_t *rgb, unsigned dw, unsigned dh)
{
    std::fill_n(rgb, static_cast<std::size_t>(dw) * dh * 3, uint8_t{0});
    if (!from.w || !from.h) return;
    unsigned w = dw, h = static_cast<unsigned>(static_cast<uint64_t>(dw) * from.h / from.w);
    if (h > dh) {
        h = dh;
        w = static_cast<unsigned>(static_cast<uint64_t>(dh) * from.w / from.h);
    }
    if (from.w <= dw && from.h <= dh) { // never enlarge
        w = from.w;
        h = from.h;
    }
    const unsigned left = (dw - w) / 2, top = (dh - h) / 2;
    const auto channel = [](int v) { return static_cast<uint8_t>(std::clamp(v, 0, 255)); };
    for (unsigned py = 0; py < h; ++py) {
        uint8_t *dst = rgb + (static_cast<std::size_t>(top + py) * dw + left) * 3;
        // Four luma samples a pixel keep small print from flickering.
        const unsigned y0 = from.y + (4 * py + 1) * from.h / (4 * h);
        const unsigned y1 = from.y + (4 * py + 3) * from.h / (4 * h);
        const uint8_t *a = src.y + static_cast<std::size_t>(y0) * src.stride;
        const uint8_t *b = src.y + static_cast<std::size_t>(y1) * src.stride;
        for (unsigned px = 0; px < w; ++px) {
            const unsigned x0 = from.x + (4 * px + 1) * from.w / (4 * w);
            const unsigned x1 = from.x + (4 * px + 3) * from.w / (4 * w);
            const int l = (a[x0] + a[x1] + b[x0] + b[x1] + 2) / 4;
            if (!src.u) {
                *dst++ = l, *dst++ = l, *dst++ = l;
                continue;
            }
            const std::size_t c = static_cast<std::size_t>(y1 >> src.sy) * src.cstride + (x1 >> src.sx);
            const int u = src.u[c] - 128, v = src.v[c] - 128;
            *dst++ = channel(l + ((359 * v + 128) >> 8)); // full-range BT.601
            *dst++ = channel(l - ((88 * u + 183 * v + 128) >> 8));
            *dst++ = channel(l + ((454 * u + 128) >> 8));
        }
    }
}

// How much edge there is in the middle of the picture, against its own brightness,
// so more light alone does not look like better focus.
inline unsigned sharpness(const uint8_t *y, unsigned w, unsigned h, unsigned stride)
{
    const unsigned rw = w / 4, rh = h / 4;
    if (rw < 8 || rh < 8) return 0;
    const uint8_t *row = y + static_cast<std::size_t>((h - rh) / 2) * stride + (w - rw) / 2;
    uint64_t edges = 0, light = 0;
    unsigned n = 0;
    for (unsigned r = 0; r + 2 < rh; r += 2, row += 2 * stride) {
        const uint8_t *below = row + 2 * stride;
        uint32_t e = 0, l = 0;
        for (unsigned x = 0; x < rw - 2; ++x) {
            const int dx = row[x + 2] - row[x], dy = below[x] - row[x];
            e += static_cast<uint32_t>(dx * dx + dy * dy);
            l += row[x];
        }
        edges += e;
        light += l;
        n += rw - 2;
    }
    const uint64_t mean = light / n + 8;
    return static_cast<unsigned>(edges * 4096 / n / (mean * mean));
}

// Spread the greys of a document from black to white, leaving out the darkest and
// the brightest hundredth.
inline void contrast(uint8_t *y, unsigned w, unsigned h, unsigned stride)
{
    std::array<unsigned, 256> hist{};
    unsigned n = 0;
    for (unsigned r = 0; r < h; r += 4) {
        for (unsigned x = 0; x < w; x += 4, ++n) ++hist[y[static_cast<std::size_t>(r) * stride + x]];
    }
    int lo = 0, hi = 255;
    for (unsigned sum = hist[0]; lo < 255 && sum < n / 100; sum += hist[++lo]) {}
    for (unsigned sum = hist[255]; hi > 0 && sum < n / 100; sum += hist[--hi]) {}
    if (hi - lo < 24) return; // an empty page: only noise to spread
    std::array<uint8_t, 256> lut{};
    for (int i = 0; i < 256; ++i) lut[i] = static_cast<uint8_t>(std::clamp((i - lo) * 255 / (hi - lo), 0, 255));
    for (unsigned r = 0; r < h; ++r) {
        uint8_t *p = y + static_cast<std::size_t>(r) * stride;
        for (unsigned x = 0; x < w; ++x) p[x] = lut[p[x]];
    }
}

// Keeps the sharpest of a few frames, with memory for one.
class Burst {
public:
    // True when this frame is the best so far and must replace the kept one.
    bool offer(unsigned score)
    {
        const bool better = !seen_++ || score > best_;
        if (better) best_ = score;
        return better;
    }
    unsigned seen() const { return seen_; }
    unsigned best() const { return best_; }

private:
    unsigned seen_ = 0, best_ = 0;
};

// libturbojpeg writes JFIF with no EXIF block, so no name, model or date gets in.
class Jpeg {
public:
    bool load()
    {
        lib_ = dlopen("libturbojpeg.so.0", RTLD_LAZY);
        if (!lib_) return false;
        const auto sym = [&](auto &fn, const char *name) {
            fn = reinterpret_cast<std::decay_t<decltype(fn)>>(dlsym(lib_, name));
            return fn != nullptr;
        };
        if (!(sym(init_compress_, "tjInitCompress") && sym(init_decompress_, "tjInitDecompress") &&
              sym(compress_, "tjCompressFromYUVPlanes") && sym(header_, "tjDecompressHeader3") &&
              sym(decompress_, "tjDecompressToYUVPlanes") && sym(destroy_, "tjDestroy") && sym(free_, "tjFree")))
            return false;
        enc_ = init_compress_();
        dec_ = init_decompress_();
        return enc_ && dec_;
    }

    // `take` gets the finished file.
    template <class F> bool encode(const Yuv &p, int quality, F &&take)
    {
        if (!enc_) return false;
        const uint8_t *planes[3] = {p.y, p.u, p.v};
        const int strides[3] = {static_cast<int>(p.stride), static_cast<int>(p.cstride), static_cast<int>(p.cstride)};
        unsigned char *out = nullptr;
        unsigned long size = 0;
        const bool ok = compress_(enc_, planes, p.w, strides, p.h, p.u ? S420 : GRAY, &out, &size, quality, 0) == 0 &&
                        take(static_cast<const uint8_t *>(out), static_cast<std::size_t>(size));
        free_(out);
        return ok;
    }

    bool size(const std::vector<uint8_t> &file, unsigned &w, unsigned &h)
    {
        int jw = 0, jh = 0, samp = 0, space = 0;
        if (!dec_ || header_(dec_, file.data(), file.size(), &jw, &jh, &samp, &space) || jw <= 0 || jh <= 0) return renew();
        w = jw, h = jh;
        return true;
    }

    // Decode at 1/`shrink` (1, 2, 4 or 8) into `pixels`, which `out` points into.
    bool decode(const std::vector<uint8_t> &file, unsigned shrink, std::vector<uint8_t> &pixels, Yuv &out)
    {
        int jw = 0, jh = 0, samp = 0, space = 0;
        if (!dec_ || header_(dec_, file.data(), file.size(), &jw, &jh, &samp, &space) || (space != 1 && space != 2) || samp < 0 || samp > 4 ||
            static_cast<uint64_t>(jw) * jh > MAX_PIXELS)
            return renew();
        static constexpr unsigned SX[] = {0, 1, 1, 0, 0}, SY[] = {0, 0, 1, 0, 1};
        out = {};
        out.w = (jw + shrink - 1) / shrink;
        out.h = (jh + shrink - 1) / shrink;
        out.sx = SX[samp];
        out.sy = SY[samp];
        // Planes are padded to whole chroma samples.
        out.stride = (out.w + out.sx) >> out.sx << out.sx;
        const unsigned rows = (out.h + out.sy) >> out.sy << out.sy;
        const std::size_t luma = static_cast<std::size_t>(out.stride) * rows;
        out.cstride = samp == GRAY ? 0 : out.stride >> out.sx;
        const std::size_t chroma = static_cast<std::size_t>(out.cstride) * (rows >> out.sy);
        pixels.resize(luma + 2 * chroma);
        uint8_t *planes[3] = {pixels.data(), pixels.data() + luma, pixels.data() + luma + chroma};
        int strides[3] = {static_cast<int>(out.stride), static_cast<int>(out.cstride), static_cast<int>(out.cstride)};
        out.y = planes[0];
        if (chroma) out.u = planes[1], out.v = planes[2];
        return decompress_(dec_, file.data(), file.size(), planes, out.w, strides, out.h, 0) == 0 || renew();
    }

private:
    // After a damaged file, a decoder can refuse every good one.
    bool renew()
    {
        if (!dec_) return false;
        destroy_(dec_);
        dec_ = init_decompress_();
        return false;
    }

    static constexpr int S420 = 2, GRAY = 3;
    static constexpr uint64_t MAX_PIXELS = 16'000'000;
    void *lib_ = nullptr, *enc_ = nullptr, *dec_ = nullptr;
    void *(*init_compress_)() = nullptr;
    void *(*init_decompress_)() = nullptr;
    int (*compress_)(void *, const unsigned char *const *, int, const int *, int, int, unsigned char **,
                     unsigned long *, int, int) = nullptr;
    int (*header_)(void *, const unsigned char *, unsigned long, int *, int *, int *, int *) = nullptr;
    int (*decompress_)(void *, const unsigned char *, unsigned long, unsigned char **, int, int *, int, int) = nullptr;
    int (*destroy_)(void *) = nullptr;
    void (*free_)(unsigned char *) = nullptr;
};

} // namespace cam
