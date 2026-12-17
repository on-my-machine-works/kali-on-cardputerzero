#include "../qr-resolution.h"

#include <cassert>

int main()
{
    for (unsigned attempt = 1; attempt <= 9; ++attempt)
        assert(qr::use_full_resolution(attempt) == (attempt == 4 || attempt == 8));

    // Verify block boundaries, rounding, and bright values without overflow.
    const uint8_t pixels[] = {
        0, 0, 255, 255,
        0, 2, 255, 255,
        4, 8, 0, 255,
        4, 8, 255, 0,
    };
    std::vector<uint8_t> reduced;
    qr::half_luma(pixels, 4, 4, reduced);
    assert((reduced == std::vector<uint8_t>{1, 255, 6, 128}));

    std::vector<uint8_t> frame(1640 * 1232, 42);
    qr::half_luma(frame.data(), 1640, 1232, reduced);
    assert(reduced.size() == 820 * 616);
    assert(reduced.front() == 42 && reduced.back() == 42);
}
