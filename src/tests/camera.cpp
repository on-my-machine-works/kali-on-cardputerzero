#include "../camera-image.h"

#include <cassert>
#include <cstdio>
#include <cstring>
#include <limits>
#include <string>

using namespace cam;

static std::vector<uint8_t> stripes(unsigned w, unsigned h, unsigned period, uint8_t dark, uint8_t light)
{
    std::vector<uint8_t> y(static_cast<std::size_t>(w) * h);
    for (std::size_t i = 0; i < y.size(); ++i) y[i] = i % w / period % 2 ? light : dark;
    return y;
}

static std::vector<uint8_t> blur(const std::vector<uint8_t> &y, unsigned n)
{
    std::vector<uint8_t> out(y);
    for (std::size_t i = n; i < y.size(); ++i) {
        unsigned sum = 0;
        for (unsigned k = 0; k < n; ++k) sum += y[i - k];
        out[i] = sum / n;
    }
    return out;
}

static void windows()
{
    const Rect all = window(3280, 2464, 188, 141, false, 9, 9);
    assert(all.x == 0 && all.y == 0 && all.w == 3280 && all.h == 2464);
    const Rect corner = window(3280, 2464, 188, 141, true, 0, 99999);
    assert(corner.x == 0 && corner.y == 2464 - 141 && corner.w == 188 && corner.h == 141);
    constexpr int LOW = std::numeric_limits<int>::min();
    const Rect far = window(3280, 2464, 188, 141, true, LOW, LOW);
    assert(far.x == 0 && far.y == 0 && far.w == 188 && far.h == 141);
    const Rect small = window(100, 80, 188, 141, true, 50, 40);
    assert(small.x == 0 && small.y == 0 && small.w == 100 && small.h == 80);
}

static void drawing()
{
    // Grey 200 in a 2:1 picture: bars above and below it, and no tint.
    std::vector<uint8_t> y(400 * 200, 200), c(200 * 100, 128);
    std::vector<uint8_t> rgb(188 * 141 * 3, 7);
    render({y.data(), c.data(), c.data(), 400, 200, 400, 200, 1, 1}, {0, 0, 400, 200}, rgb.data(), 188, 141);
    const auto at = [&](unsigned px, unsigned py) { return &rgb[(py * 188 + px) * 3]; };
    assert(at(94, 10)[0] == 0 && at(94, 135)[0] == 0);
    for (const unsigned i : {0U, 1U, 2U}) assert(at(0, 70)[i] == 200 && at(187, 70)[i] == 200);
    std::fill(c.begin(), c.end(), 220);
    render({y.data(), nullptr, nullptr, 400, 200, 400, 0, 1, 1}, {0, 0, 400, 200}, rgb.data(), 188, 141);
    assert(at(94, 70)[0] == 200 && at(94, 70)[2] == 200);
}

static void focus()
{
    const unsigned w = 640, h = 480;
    const auto sharp = stripes(w, h, 8, 40, 200), soft = blur(sharp, 6);
    const unsigned a = sharpness(sharp.data(), w, h, w), b = sharpness(soft.data(), w, h, w);
    assert(a > 2 * b && b > 0);
    // The same scene in half the light scores about the same.
    const auto dark = stripes(w, h, 8, 20, 100);
    const unsigned d = sharpness(dark.data(), w, h, w);
    assert(d > a * 7 / 10 && d < a * 13 / 10);
    assert(sharpness(std::vector<uint8_t>(w * h, 90).data(), w, h, w) == 0);

    // The burst keeps the sharpest frame, whichever it is.
    for (unsigned best = 0; best < 3; ++best) {
        Burst burst;
        unsigned kept = 9;
        for (unsigned i = 0; i < 3; ++i) {
            if (burst.offer(i == best ? a : b)) kept = i;
        }
        assert(kept == best && burst.seen() == 3 && burst.best() == a);
    }
    Burst black;
    assert(black.offer(0)); // a frame with no score is still a photo
}

static void documents()
{
    auto page = stripes(400, 300, 10, 90, 150);
    contrast(page.data(), 400, 300, 400);
    assert(page[0] == 0 && page[10] == 255);
    std::vector<uint8_t> empty(400 * 300, 120);
    contrast(empty.data(), 400, 300, 400);
    assert(empty[5] == 120);
}

static void no_library()
{
    Jpeg jpeg;
    const std::vector<uint8_t> file(500, 0xff);
    std::vector<uint8_t> pixels;
    unsigned w = 0, h = 0;
    Yuv back;
    assert(!jpeg.size(file, w, h) && !jpeg.decode(file, 1, pixels, back));
    assert(!jpeg.encode({file.data(), nullptr, nullptr, 20, 20, 20, 0, 1, 1}, 90,
                        [](const uint8_t *, std::size_t) { return true; }));
}

// A JPEG from this encoder holds no block that could name a person, a device or a date.
static void no_metadata()
{
    Jpeg jpeg;
    if (!jpeg.load()) {
        std::fprintf(stderr, "[SKIP] install libturbojpeg.so.0 for the JPEG tests\n");
        return;
    }
    const auto y = stripes(640, 480, 16, 30, 220);
    const std::vector<uint8_t> c(320 * 240, 100);
    for (const bool colour : {true, false}) {
        Yuv p{y.data(), colour ? c.data() : nullptr, colour ? c.data() : nullptr, 640, 480, 640, 320, 1, 1};
        std::vector<uint8_t> file;
        assert(jpeg.encode(p, 90, [&](const uint8_t *d, std::size_t n) {
            file.assign(d, d + n);
            return true;
        }));
        assert(file[0] == 0xff && file[1] == 0xd8);
        std::size_t at = 2;
        while (file[at + 1] != 0xda) {
            assert(file[at] == 0xff);
            const uint8_t marker = file[at + 1];
            assert(marker == 0xe0 || marker < 0xe0); // APP0 (JFIF) only, and no comment
            at += 2 + file[at + 2] * 256U + file[at + 3];
        }
        unsigned w = 0, h = 0;
        std::vector<uint8_t> pixels;
        Yuv back;
        assert(jpeg.size(file, w, h) && w == 640 && h == 480);
        assert(jpeg.decode(file, 2, pixels, back) && back.w == 320 && back.h == 240 && (back.u != nullptr) == colour);
        const std::vector<uint8_t> junk(500, 0xff);
        assert(!jpeg.size(junk, w, h) && !jpeg.decode(junk, 1, pixels, back));
        auto damaged = file;
        damaged[3] = 0xf8;
        assert(!jpeg.decode(damaged, 1, pixels, back) && jpeg.decode(file, 1, pixels, back));
    }
    assert(!jpeg.encode({y.data(), nullptr, nullptr, 640, 480, 640, 0, 1, 1}, 90,
                        [](const uint8_t *, std::size_t) { return false; }));
}

int main()
{
    windows();
    drawing();
    focus();
    documents();
    no_library();
    no_metadata();
    std::puts("[OK] camera image functions");
}
