/*
 * cz-camera-engine: the pixels of Field Camera. It owns the IMX219 stream, the JPEG
 * files and the barcode decoder, so the app's own process stays small and all of this
 * memory goes back when the camera closes.
 *
 *   cz-camera-engine <frame-fd> <width> <height>
 *
 * It draws the viewfinder or the opened photo into the shared memory <frame-fd>. One
 * command a line comes in on stdin, and one event a line goes out on stdout:
 *
 *   live ZOOM EV SPOT          run the viewfinder (zoom 1, 2 or 4)
 *   pause                      give the camera back
 *   snap ID std|doc|bst PATH   save a photo to the new file PATH
 *   open ID PATH               decode a photo and show all of it
 *   view fit | view 1 CX CY    all of it, or its own pixels around a point
 *   scan ID                    look for a barcode in the opened photo
 *   close                      forget the opened photo
 *
 *   ready W H full|binned   busy   nocamera   failed
 *   f SCORE                          a viewfinder frame is in the shared memory
 *   saved ID W H SCORE FRAMES        the file is written and synced
 *   code ID TYPE HEX | nocode ID     what the decoder read, after `saved` or `scan`
 *   image ID W H   shown X Y   bad ID   lost ID WHY
 *
 * The end of stdin ends the engine.
 */

#include "camera-image.h"
#include "qr-decoder.h"

#include <atomic>
#include <cerrno>
#include <chrono>
#include <condition_variable>
#include <csignal>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <deque>
#include <fcntl.h>
#include <functional>
#include <iostream>
#include <malloc.h>
#include <memory>
#include <mutex>
#include <optional>
#include <sstream>
#include <string>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <thread>
#include <unistd.h>

#include "camera-source.h"

namespace {

constexpr uint32_t FRAME_MAGIC = 0x315A4343; // "CCZ1"

struct FrameHeader {
    uint32_t magic, seq, width, height; // seq is odd while a frame is being written
};

std::mutex g_out_lock;

template <class... A> void say(const char *fmt, A... args)
{
    std::lock_guard<std::mutex> hold(g_out_lock);
    if constexpr (sizeof...(args) == 0) std::fputs(fmt, stdout);
    else std::printf(fmt, args...);
    std::fputc('\n', stdout);
    std::fflush(stdout);
}

class Screen {
public:
    bool map(int fd, unsigned w, unsigned h)
    {
        const std::size_t len = sizeof(FrameHeader) + static_cast<std::size_t>(w) * h * 3;
        struct stat st{};
        if (fstat(fd, &st) || static_cast<std::size_t>(st.st_size) < len) return false;
        void *m = mmap(nullptr, len, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        if (m == MAP_FAILED) return false;
        head_ = static_cast<FrameHeader *>(m);
        head_->width = w;
        head_->height = h;
        head_->magic = FRAME_MAGIC;
        return true;
    }

    // After live(false), a viewfinder frame still on its way cannot cover a photo.
    void live(bool on)
    {
        std::lock_guard<std::mutex> hold(lock_);
        live_ = on;
    }

    void draw(const cam::Yuv &picture, cam::Rect from, bool finder)
    {
        std::lock_guard<std::mutex> hold(lock_);
        if (finder != live_) return;
        const uint32_t seq = head_->seq;
        __atomic_store_n(&head_->seq, seq + 1, __ATOMIC_RELAXED);
        __atomic_thread_fence(__ATOMIC_SEQ_CST);
        cam::render(picture, from, reinterpret_cast<uint8_t *>(head_ + 1), head_->width, head_->height);
        __atomic_store_n(&head_->seq, seq + 2, __ATOMIC_RELEASE);
    }

    unsigned w() const { return head_->width; }
    unsigned h() const { return head_->height; }

private:
    std::mutex lock_;
    bool live_ = false;
    FrameHeader *head_ = nullptr;
};

Screen g_screen;

// The file being written. At the end, an unfinished photo does not stay.
std::mutex g_writing;
std::string g_unfinished;
bool g_ending = false;

void drop_unfinished()
{
    std::lock_guard<std::mutex> hold(g_writing);
    g_ending = true;
    if (!g_unfinished.empty()) unlink(g_unfinished.c_str());
}

bool write_new(const std::string &path, const uint8_t *data, std::size_t len, std::string &why)
{
    int fd = -1;
    {
        std::lock_guard<std::mutex> hold(g_writing);
        errno = ECANCELED;
        if (!g_ending) fd = open(path.c_str(), O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0600);
        if (fd < 0) {
            why = std::strerror(errno);
            return false;
        }
        g_unfinished = path;
    }
    bool ok = true;
    while (ok && len) {
        const ssize_t n = write(fd, data, len);
        if (n < 0 && errno == EINTR) continue;
        ok = n > 0;
        if (ok) data += n, len -= n;
    }
    ok = ok && fsync(fd) == 0;
    if (!ok) why = std::strerror(errno);
    close(fd);
    std::lock_guard<std::mutex> hold(g_writing);
    if (!ok) unlink(path.c_str());
    g_unfinished.clear();
    return ok;
}

class Barcodes {
public:
    // Half size reads most labels. The middle at full size finds small ones.
    bool read(const uint8_t *y, unsigned w, unsigned h, unsigned stride, std::string &type, std::string &text)
    {
        if (!ready()) return false;
        qr::AdaptiveDecoder decoder;
        std::vector<uint8_t> half;
        unsigned dw = w, dh = h, dstride = stride;
        const uint8_t *from = y;
        if (w > 2000) {
            qr::fast_luma(y, w, h, stride, qr::Pass::Half, half);
            if (scan(half, w / 2, h / 2, type, text)) return true;
            // The decoder's own passes expect a picture of the binned size.
            dw = w / 2;
            dh = h / 2;
            from = y + static_cast<std::size_t>((h - dh) / 2) * stride + (w - dw) / 2;
        }
        std::vector<uint8_t> tight(static_cast<std::size_t>(dw) * dh);
        for (unsigned r = 0; r < dh; ++r)
            std::memcpy(&tight[static_cast<std::size_t>(r) * dw], from + static_cast<std::size_t>(r) * dstride, dw);
        half.clear();
        half.shrink_to_fit();
        return scan(tight, dw, dh, type, text);
    }

private:
    bool scan(const std::vector<uint8_t> &luma, unsigned w, unsigned h, std::string &type, std::string &text)
    {
        if (qr::try_zbar_scan(zbar_, scanner_, luma.data(), w, h, false, false, type, text)) return true;
        std::vector<uint8_t> other;
        if (qr::stretch_centre(luma.data(), w, h, other) &&
            qr::try_zbar_scan(zbar_, scanner_, other.data(), w, h, false, false, type, text))
            return true;
        other.resize(luma.size());
        std::transform(luma.begin(), luma.end(), other.begin(), [](uint8_t p) { return p ^ 0xff; });
        return qr::try_zbar_scan(zbar_, scanner_, other.data(), w, h, false, false, type, text);
    }

    bool ready()
    {
        if (!scanner_ && zbar_.load()) {
            scanner_ = zbar_.scanner_create();
            if (scanner_ && !qr::configure_scanner(zbar_, scanner_, false, false)) scanner_ = nullptr;
        }
        return scanner_;
    }

    qr::ZbarApi zbar_;
    void *scanner_ = nullptr;
};

enum class Shot { Std, Doc, Burst };

struct Snap {
    unsigned id = 0;
    Shot kind = Shot::Std;
    std::string path;
};

// A frame copied out of the camera's memory, which goes straight back to the stream.
struct Photo {
    std::vector<uint8_t> pixels;
    cam::Yuv view;

    void keep(const cam::Yuv &from)
    {
        const std::size_t luma = static_cast<std::size_t>(from.stride) * from.h;
        const std::size_t chroma = static_cast<std::size_t>(from.cstride) * (from.h / 2);
        pixels.resize(luma + 2 * chroma);
        std::memcpy(pixels.data(), from.y, luma);
        std::memcpy(pixels.data() + luma, from.u, chroma);
        std::memcpy(pixels.data() + luma + chroma, from.v, chroma);
        view = from;
        view.y = pixels.data();
        view.u = pixels.data() + luma;
        view.v = pixels.data() + luma + chroma;
    }
};

std::string hex(const std::string &text)
{
    static const char digits[] = "0123456789abcdef";
    std::string out;
    for (const unsigned char c : text.substr(0, 4096)) {
        out += digits[c >> 4];
        out += digits[c & 15];
    }
    return out;
}

// One thread for the slow work: JPEG files, the opened photo and the decoder.
class Worker {
public:
    static constexpr unsigned MOST_SAVES = 2; // each holds a 12 MB frame

    Worker()
    {
        if (!jpeg_.load()) say("failed libturbojpeg.so.0");
        std::thread([this] { run(); }).detach();
    }

    bool room() const { return saves_ < MOST_SAVES; }

    void save(Snap snap, Photo photo, unsigned score, unsigned frames)
    {
        ++saves_;
        auto held = std::make_shared<Photo>(std::move(photo));
        add([this, snap, held, score, frames] {
            cam::Yuv v = held->view;
            if (snap.kind == Shot::Doc) {
                cam::contrast(held->pixels.data(), v.w, v.h, v.stride);
                v.u = v.v = nullptr;
            }
            std::string why = "JPEG";
            const bool ok = jpeg_.encode(v, 90, [&](const uint8_t *data, std::size_t len) {
                return write_new(snap.path, data, len, why);
            });
            if (ok) say("saved %u %u %u %u %u", snap.id, v.w, v.h, score, frames);
            else say("lost %u %s", snap.id, why.c_str());
            if (ok && snap.kind == Shot::Doc) tell_code(snap.id, v);
            held->pixels = {};
            --saves_;
        });
    }

    void open(unsigned id, std::string path)
    {
        forget();
        const unsigned mine = opened_;
        add([this, id, path, mine] {
            if (mine != opened_) return;
            file_.clear();
            pixels_ = {};
            shrink_ = 0;
            width_ = height_ = 0;
            if (!read_file(path) || !jpeg_.size(file_, width_, height_) || !decode(fitting())) {
                file_.clear();
                say("bad %u", id);
                return;
            }
            say("image %u %u %u", id, width_, height_);
            show(false, 0, 0);
        });
    }

    // Only the newest of these matters, so keys held down do not queue up.
    void view(bool actual, int cx, int cy)
    {
        const unsigned mine = ++viewed_;
        add([this, actual, cx, cy, mine] {
            if (mine != viewed_ || file_.empty()) return;
            if (decode(actual ? 1 : shrink_)) show(actual, cx, cy);
        });
    }

    void scan(unsigned id)
    {
        const unsigned mine = opened_;
        add([this, id, mine] {
            if (mine != opened_ || file_.empty()) return;
            // Full size is 12 MB more, so it lives only for the scan.
            std::vector<uint8_t> pixels;
            cam::Yuv v;
            if (!jpeg_.decode(file_, 1, pixels, v)) return say("nocode %u", id);
            tell_code(id, v);
        });
    }

    void close()
    {
        forget();
        add([this] {
            file_ = {};
            pixels_ = {};
            shrink_ = 0;
        });
    }

private:
    void forget() { ++opened_, ++viewed_; }

    void add(std::function<void()> job)
    {
        std::lock_guard<std::mutex> hold(lock_);
        jobs_.push_back(std::move(job));
        wake_.notify_one();
    }

    void run()
    {
        for (;;) {
            std::function<void()> job;
            {
                std::unique_lock<std::mutex> hold(lock_);
                wake_.wait(hold, [this] { return !jobs_.empty(); });
                job = std::move(jobs_.front());
                jobs_.pop_front();
            }
            job();
        }
    }

    void tell_code(unsigned id, const cam::Yuv &v)
    {
        std::string type, text;
        if (barcodes_.read(v.y, v.w, v.h, v.stride, type, text))
            say("code %u %s %s", id, type.c_str(), hex(text).c_str());
        else say("nocode %u", id);
    }

    bool read_file(const std::string &path)
    {
        const int fd = ::open(path.c_str(), O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC);
        struct stat st{};
        bool ok = fd >= 0 && fstat(fd, &st) == 0 && S_ISREG(st.st_mode) && st.st_size > 0 && st.st_size < (24 << 20);
        if (ok) {
            file_.resize(st.st_size);
            std::size_t at = 0;
            while (at < file_.size()) {
                const ssize_t n = ::read(fd, &file_[at], file_.size() - at);
                if (n < 0 && errno == EINTR) continue;
                if (n <= 0) break;
                at += n;
            }
            ok = at == file_.size();
        }
        if (fd >= 0) ::close(fd);
        return ok;
    }

    // The smallest decode that still has the detail the screen can show.
    unsigned fitting() const
    {
        unsigned shrink = 8;
        while (shrink > 1 && (width_ / shrink < 2 * g_screen.w() || height_ / shrink < 2 * g_screen.h())) shrink /= 2;
        return shrink;
    }

    bool decode(unsigned shrink)
    {
        if (shrink_ == shrink) return true;
        shrink_ = jpeg_.decode(file_, shrink, pixels_, picture_) ? shrink : 0;
        return shrink_ != 0;
    }

    void show(bool actual, int cx, int cy)
    {
        const auto from = cam::window(picture_.w, picture_.h, g_screen.w(), g_screen.h(), actual, cx, cy);
        g_screen.draw(picture_, from, false);
        say("shown %d %d", from.x + static_cast<int>(from.w / 2), from.y + static_cast<int>(from.h / 2));
    }

    std::mutex lock_;
    std::condition_variable wake_;
    std::deque<std::function<void()>> jobs_;
    std::atomic<unsigned> saves_{0}, opened_{0}, viewed_{0};
    cam::Jpeg jpeg_;
    Barcodes barcodes_;
    std::vector<uint8_t> file_, pixels_;
    cam::Yuv picture_;
    unsigned width_ = 0, height_ = 0, shrink_ = 0;
};

// Runs the viewfinder, and takes photos out of the frames it already has.
class Viewfinder {
public:
    explicit Viewfinder(Worker &worker) : worker_(worker)
    {
        std::thread([this] { run(); }).detach();
    }

    void live(cam::Look look)
    {
        std::lock_guard<std::mutex> hold(lock_);
        if (!want_ || want_->zoom != look.zoom) announce_ = true;
        want_ = look;
        g_screen.live(true);
        wake_.notify_one();
    }

    void pause()
    {
        std::lock_guard<std::mutex> hold(lock_);
        want_.reset();
        g_screen.live(false);
        wake_.notify_one();
    }

    void snap(Snap snap)
    {
        std::lock_guard<std::mutex> hold(lock_);
        if (!want_ || snaps_.size() >= 3) return say("lost %u wait", snap.id);
        snaps_.push_back(std::move(snap));
    }

    // Stop the camera for good.
    void end()
    {
        std::unique_lock<std::mutex> hold(lock_);
        ending_ = true;
        want_.reset();
        snaps_.clear();
        wake_.notify_all();
        wake_.wait_for(hold, std::chrono::seconds(3), [this] { return ended_; });
    }

private:
    void run()
    {
        cam::Source camera;
        for (;;) {
            cam::Look look;
            {
                std::unique_lock<std::mutex> hold(lock_);
                wake_.wait(hold, [this] { return want_ || ending_; });
                if (ending_) {
                    ended_ = true;
                    wake_.notify_all();
                    return;
                }
                look = *want_;
            }
            const auto got = camera.open(look.zoom);
            if (got != cam::Opened::Ready) {
                announce_ = true;
                say(got == cam::Opened::Busy ? "busy" : got == cam::Opened::None ? "nocamera" : "failed camera");
                lose_snaps("camera");
                std::unique_lock<std::mutex> hold(lock_);
                wake_.wait_for(hold, std::chrono::seconds(1), [this] { return !want_; });
                continue;
            }
            stream(camera, look.zoom);
            camera.close();
        }
    }

    void stream(cam::Source &camera, unsigned zoom)
    {
        cam::Burst burst;
        Photo kept;
        unsigned stalls = 0;
        for (;;) {
            std::optional<cam::Look> want;
            std::optional<Snap> snap;
            {
                std::lock_guard<std::mutex> hold(lock_);
                want = want_;
                if (!snaps_.empty()) snap = snaps_.front();
            }
            // Photos asked for before the change belong to the old view.
            const bool leave = !want || want->zoom != zoom;
            if (leave && !snap) return;
            if (!leave) {
                camera.look(*want);
                if (announce_.exchange(false))
                    say("ready %u %u %s", camera.width(), camera.height(), camera.binned() ? "binned" : "full");
            }

            const bool ok = camera.frame([&](const cam::Yuv &picture) {
                const unsigned score = cam::sharpness(picture.y, picture.w, picture.h, picture.stride);
                if (!leave) {
                    g_screen.draw(picture, {0, 0, picture.w, picture.h}, true);
                    say("f %u", score);
                }
                if (!snap || !(burst.seen() || worker_.room())) return;
                if (burst.offer(score)) kept.keep(picture);
                if (burst.seen() < (snap->kind == Shot::Burst ? 3U : 1U)) return;
                worker_.save(*snap, std::move(kept), burst.best(), burst.seen());
                kept = {};
                burst = {};
                std::lock_guard<std::mutex> hold(lock_);
                if (!snaps_.empty()) snaps_.pop_front();
            });
            stalls = ok ? 0 : stalls + 1;
            if (stalls >= 20) { // two seconds
                lose_snaps("camera");
                return;
            }
        }
    }

    void lose_snaps(const char *why)
    {
        std::lock_guard<std::mutex> hold(lock_);
        for (const auto &snap : snaps_) say("lost %u %s", snap.id, why);
        snaps_.clear();
    }

    Worker &worker_;
    std::mutex lock_;
    std::condition_variable wake_;
    std::optional<cam::Look> want_;
    std::atomic<bool> announce_{false}; // a `live` still waits for its `ready`
    std::deque<Snap> snaps_;
    bool ending_ = false, ended_ = false;
};

std::string rest(std::istringstream &in)
{
    std::string text;
    std::getline(in >> std::ws, text);
    return text;
}

} // namespace

int main(int argc, char **argv)
{
    if (argc != 4) {
        std::fprintf(stderr, "Usage: cz-camera-engine <frame-fd> <width> <height>   (started by cz-camera)\n");
        return argc == 2 && !std::strcmp(argv[1], "--help") ? 0 : 2;
    }
    // glibc raises this limit after the first freed frame, and then keeps 30 MB.
    mallopt(M_MMAP_THRESHOLD, 1 << 20);
    std::signal(SIGPIPE, SIG_IGN);
    // A process that dies while it streams can leave a thread in the ISP driver for ever,
    // and no camera until the next boot. So no signal may end it: a thread waits for them
    // (before libcamera starts its own, which inherit the mask), and a new session keeps
    // the SIGKILL away that czctl sends to the app's process group.
    sigset_t ends;
    sigemptyset(&ends);
    for (const int sig : {SIGTERM, SIGINT, SIGHUP}) sigaddset(&ends, sig);
    pthread_sigmask(SIG_BLOCK, &ends, nullptr);
    setsid();
    const pid_t parent = getppid();
    prctl(PR_SET_PDEATHSIG, SIGTERM);
    if (getppid() != parent) return 0;
    const int w = std::atoi(argv[2]), h = std::atoi(argv[3]);
    if (w < 16 || h < 16 || w > 1024 || h > 1024 || !g_screen.map(std::atoi(argv[1]), w, h)) {
        std::fprintf(stderr, "cz-camera-engine: bad frame memory\n");
        return 2;
    }

    Worker worker;
    Viewfinder finder(worker);
    const auto end = [&finder] {
        drop_unfinished();
        finder.end();
        _exit(0);
    };
    std::thread([&] {
        int sig = 0;
        sigwait(&ends, &sig);
        end();
    }).detach();
    std::string line;
    while (std::getline(std::cin, line)) {
        std::istringstream in(line);
        std::string verb;
        in >> verb;
        if (verb == "live") {
            cam::Look look;
            int spot = 0;
            in >> look.zoom >> look.ev >> spot;
            look.spot = spot;
            if (look.zoom == 1 || look.zoom == 2 || look.zoom == 4) finder.live(look);
        } else if (verb == "pause") {
            finder.pause();
        } else if (verb == "snap") {
            Snap snap;
            std::string kind;
            in >> snap.id >> kind;
            snap.kind = kind == "doc" ? Shot::Doc : kind == "bst" ? Shot::Burst : Shot::Std;
            snap.path = rest(in);
            finder.snap(std::move(snap));
        } else if (verb == "open") {
            unsigned id = 0;
            in >> id;
            worker.open(id, rest(in));
        } else if (verb == "view") {
            std::string how;
            int cx = 0, cy = 0;
            in >> how >> cx >> cy;
            worker.view(how == "1", cx, cy);
        } else if (verb == "scan") {
            unsigned id = 0;
            in >> id;
            worker.scan(id);
        } else if (verb == "close") {
            worker.close();
        }
    }
    end();
}
