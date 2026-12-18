#include "../qr-decoder.h"
#include "qr-fixture.h"

#include <cassert>
#include <cstdio>

using namespace qr;

static constexpr unsigned width = 1640, height = 1232;

static std::vector<uint8_t> image(unsigned scale, uint8_t ink, uint8_t paper, int dx = 0)
{
    std::vector<uint8_t> frame(width * height, paper);
    const unsigned side = modules * scale;
    const unsigned left = (width - side) / 2 + dx;
    const unsigned top = (height - side) / 2;
    for (unsigned y = 0; y < side; ++y) {
        for (unsigned x = 0; x < side; ++x) {
            unsigned col = x / scale;
            unsigned byte = y / scale * ((modules + 7) / 8) + col / 8;
            if (matrix[byte] & (1 << (col % 8))) frame[(top + y) * width + left + x] = ink;
        }
    }
    return frame;
}

int main()
{
    assert(is_tunnel_qr_payload("\xef\xbb\xbf  [Interface]\n\n[Peer]"));
    assert(is_tunnel_qr_payload("# comment\n[Interface]\n\n[Peer]"));
    assert(is_tunnel_qr_payload("  {}"));
    for (const char *scheme : {"vmess", "vless", "tuic", "hy2", "wg", "ligolo", "wireguard",
                               "socks5", "socks5h", "socks", "http", "https", "ss", "trojan",
                               "hysteria2", "ssh", "tailscale"}) {
        assert(is_tunnel_qr_payload((std::string(scheme) + "://example.invalid").c_str()));
    }
    assert(!is_tunnel_qr_payload("WIFI:S:example;;"));
    assert(!is_tunnel_qr_payload(nullptr));

    ZbarApi zb;
    if (!zb.load()) {
        std::fprintf(stderr, "[SKIP] install libzbar.so.0 for decoder image tests\n");
        return 0;
    }
    auto *scanner = zb.scanner_create();
    assert(scanner);
    assert(configure_scanner(zb, scanner, false, true));
    assert(configure_scanner(zb, scanner, false, false));
    assert(configure_scanner(zb, scanner, true, false));

    std::string expected = "[Interface]\n# ";
    for (int i = 0; i < 26; ++i) expected += "0123456789";
    expected += "\n[Peer]\n";
    auto check = [&](const char *name, const std::vector<uint8_t> &frame, unsigned limit,
                     bool upscaled = false, bool keep_full = false) {
        AdaptiveDecoder decoder;
        std::string sym, data;
        std::vector<uint8_t> sampled;
        for (unsigned i = 1; i <= limit; ++i) {
            const auto pass = select_pass(i, upscaled);
            const bool prepared = !keep_full && pass != Pass::Full;
            if (prepared) fast_luma(frame.data(), width, height, width, pass, sampled);
            if (decoder.scan(zb, scanner, prepared ? sampled : frame, width, height,
                             pass, prepared, false, true, sym, data)) break;
        }
        std::printf("%s: attempts=%u centre=%u full=%u inverted=%u\n", name, decoder.attempts,
                    decoder.centre_scans, decoder.full_scans, decoder.inversions);
        assert(sym == "QR-Code" && data == expected);
        return decoder;
    };
    check("normal", image(8, 0, 255), 1);
    auto tiny = check("tiny", image(2, 0, 255), 2);
    assert(tiny.centre_scans == 1 && !tiny.full_scans);
    check("tiny with --out", image(2, 0, 255), 2, false, true);
    check("washed", image(8, 140, 210), 2);
    auto dark = check("inverted", image(8, 255, 0), 4, true);
    assert(dark.inversions == 1 && !dark.full_scans);
    auto edge = check("off-centre", image(3, 0, 255, 580), 4);
    assert(edge.full_scans == 1);
    // A full sweep must restore the scan density for the next tiny code.
    check("tiny after sweep", image(2, 0, 255), 2);
    zb.scanner_destroy(scanner);
}
