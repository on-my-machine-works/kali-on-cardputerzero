#pragma once

#include <cstddef>
#include <cstdint>
#include <vector>

namespace qr {

// A successful decode stops the worker. Every fourth frame it accepts
// therefore follows three misses and comes directly from the camera.
constexpr bool use_full_resolution(unsigned attempt)
{
    return attempt % 4 == 0;
}

// The capture loop has already removed DMA padding and corrected orientation.
// Average each 2x2 block to preserve narrow edges while reducing aliasing.
inline void half_luma(const uint8_t *src, unsigned width, unsigned height,
                      std::vector<uint8_t> &out)
{
    const unsigned half_w = width / 2, half_h = height / 2;
    out.resize(static_cast<std::size_t>(half_w) * half_h);
    for (unsigned y = 0; y < half_h; ++y) {
        const auto *top = src + static_cast<std::size_t>(2 * y) * width;
        const auto *bottom = top + width;
        auto *dst = out.data() + static_cast<std::size_t>(y) * half_w;
        for (unsigned x = 0; x < half_w; ++x) {
            const unsigned i = 2 * x;
            dst[x] = (top[i] + top[i + 1] + bottom[i] + bottom[i + 1] + 2) / 4;
        }
    }
}

} // namespace qr
