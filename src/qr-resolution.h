#pragma once

#include <algorithm>
#include <array>
#include <cstddef>
#include <cstdint>
#include <cstring>
#include <vector>
#if defined(__aarch64__)
#include <arm_neon.h>
#endif

namespace qr {

enum class Pass { Half, Centre, Full };

// Count frames accepted by the decoder, not frames displayed by the viewfinder.
// A crop already enlarged by the ISP has no extra detail at full resolution.
constexpr Pass select_pass(unsigned attempt, bool upscaled)
{
    if (upscaled || attempt % 2) return Pass::Half;
    return attempt % 4 ? Pass::Centre : Pass::Full;
}

// Both fast passes produce the same tightly packed half-size output. Read
// directly from a padded Y plane while its DMA buffer is owned by the CPU.
inline void fast_luma(const uint8_t *src, unsigned width, unsigned height, unsigned stride,
                      Pass pass, std::vector<uint8_t> &out)
{
    const unsigned half_w = width / 2, half_h = height / 2;
    out.resize(static_cast<std::size_t>(half_w) * half_h);
    if (pass == Pass::Centre) {
        src += static_cast<std::size_t>((height - half_h) / 2) * stride + (width - half_w) / 2;
        for (unsigned y = 0; y < half_h; ++y)
            std::memcpy(out.data() + static_cast<std::size_t>(y) * half_w,
                        src + static_cast<std::size_t>(y) * stride, half_w);
        return;
    }
    for (unsigned y = 0; y < half_h; ++y) {
        const auto *top = src + static_cast<std::size_t>(2 * y) * stride;
        const auto *bottom = top + stride;
        auto *dst = out.data() + static_cast<std::size_t>(y) * half_w;
        unsigned x = 0;
#if defined(__aarch64__)
        // Wide sequential loads matter on the Pi's uncached camera mappings.
        for (; x + 8 <= half_w; x += 8) {
            auto sum = vpaddlq_u8(vld1q_u8(top + 2 * x));
            sum = vpadalq_u8(sum, vld1q_u8(bottom + 2 * x));
            vst1_u8(dst + x, vrshrn_n_u16(sum, 2));
        }
#endif
        for (; x < half_w; ++x) {
            const unsigned i = 2 * x;
            dst[x] = (top[i] + top[i + 1] + bottom[i] + bottom[i + 1] + 2) / 4;
        }
    }
}

// Ignore the surrounding room and isolated highlights when judging contrast.
// The lookup table stretches the entire frame so finder patterns stay intact.
inline bool stretch_centre(const uint8_t *src, unsigned w, unsigned h, std::vector<uint8_t> &out)
{
    std::array<unsigned, 256> hist{};
    unsigned samples = 0;
    for (unsigned y = h / 4; y < 3 * h / 4; y += 3) {
        for (unsigned x = w / 4; x < 3 * w / 4; x += 3) {
            ++hist[src[y * w + x]];
            ++samples;
        }
    }
    if (!samples) return false;
    const auto percentile = [&](unsigned rank) {
        unsigned sum = 0;
        for (int i = 0; i < 256; ++i) {
            sum += hist[i];
            if (sum >= rank) return i;
        }
        return 255;
    };
    const int lo = percentile((samples * 2 + 99) / 100);
    const int hi = percentile((samples * 98 + 99) / 100);
    if (hi - lo <= 15 || hi - lo >= 190) return false;
    std::array<uint8_t, 256> lut{};
    for (int i = 0; i < 256; ++i)
        lut[i] = static_cast<uint8_t>(std::clamp((i - lo) * 255 / (hi - lo), 0, 255));
    out.resize(static_cast<std::size_t>(w) * h);
    for (std::size_t i = 0; i < out.size(); ++i) out[i] = lut[src[i]];
    return true;
}

} // namespace qr
