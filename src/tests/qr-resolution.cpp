#include "../qr-resolution.h"

#include <cassert>

int main()
{
    using namespace qr;
    for (unsigned i = 1; i <= 9; ++i) {
        assert(select_pass(i, true) == Pass::Half);
        assert(select_pass(i, false) == (i % 2 ? Pass::Half : i % 4 ? Pass::Centre : Pass::Full));
    }

    // Padding must never leak into either fast view.
    const uint8_t pixels[] = {
        0, 0, 255, 255, 99, 99,
        0, 2, 255, 255, 99, 99,
        4, 8, 0, 255, 99, 99,
        4, 8, 255, 0, 99, 99,
    };
    std::vector<uint8_t> reduced;
    fast_luma(pixels, 4, 4, 6, Pass::Half, reduced);
    assert((reduced == std::vector<uint8_t>{1, 255, 6, 128}));
    fast_luma(pixels, 4, 4, 6, Pass::Centre, reduced);
    assert((reduced == std::vector<uint8_t>{2, 255, 8, 0}));

    std::vector<uint8_t> frame(1640 * 1232, 42);
    fast_luma(frame.data(), 1640, 1232, 1640, Pass::Half, reduced);
    assert(reduced.size() == 820 * 616);
    assert(reduced.front() == 42 && reduced.back() == 42);
    assert(!stretch_centre(reduced.data(), 820, 616, frame));
    for (unsigned i = 0; i < reduced.size(); ++i) reduced[i] = i % 2 ? 140 : 210;
    reduced.front() = 0;
    reduced.back() = 255;
    reduced[154 * 820 + 205] = 255;
    assert(stretch_centre(reduced.data(), 820, 616, frame));
    assert(frame[1] == 0 && frame[2] == 255);
    assert(!stretch_centre(frame.data(), 820, 616, reduced));
}
