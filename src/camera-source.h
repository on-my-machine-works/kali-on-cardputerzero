#pragma once

// Where frames come from: the IMX219 through libcamera, or with CZ_CAMERA_FAKE a
// drawn scene, so the tests run the whole engine on a computer with no camera.

#include "camera-image.h"

#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <memory>

namespace cam {

struct Look {
    unsigned zoom = 1;
    float ev = 0;
    bool spot = false;
};

enum class Opened { Ready, Busy, None, Failed };

} // namespace cam

#ifdef CZ_CAMERA_FAKE

#include <string>
#include <thread>

namespace cam {

// $CZ_CAMERA_FAKE names a raw 3280x2464 luma file. Each frame in turn is blurred, as
// by a moving hand, but for every third one. "busy" and "none" stand for those errors.
class Source {
public:
    Opened open(unsigned zoom)
    {
        const char *scene = std::getenv("CZ_CAMERA_FAKE");
        const std::string name = scene ? scene : "";
        if (name == "busy") return Opened::Busy;
        if (name == "none") return Opened::None;
        luma_.assign(FULL_W * FULL_H, 128);
        if (FILE *f = std::fopen(name.c_str(), "rb")) {
            const auto n = std::fread(luma_.data(), 1, luma_.size(), f);
            std::fclose(f);
            if (n != luma_.size()) return Opened::Failed;
        }
        w_ = FULL_W / zoom;
        h_ = FULL_H / zoom;
        chroma_.assign(w_ * h_ / 4, 128);
        return Opened::Ready;
    }
    void close() { luma_ = {}; }
    void look(const Look &) {}
    unsigned width() const { return w_; }
    unsigned height() const { return h_; }
    bool binned() const { return false; }

    template <class F> bool frame(F &&use)
    {
        std::this_thread::sleep_for(std::chrono::milliseconds(60));
        const uint8_t *at = &luma_[(FULL_H - h_) / 2 * FULL_W + (FULL_W - w_) / 2];
        std::vector<uint8_t> y(w_ * h_);
        const unsigned smear = count_++ % 3 == 1 ? 1 : 12;
        for (unsigned r = 0; r < h_; ++r) {
            unsigned sum = 0;
            for (unsigned x = 0; x < w_; ++x) {
                sum += at[r * FULL_W + x];
                if (x >= smear) sum -= at[r * FULL_W + x - smear];
                y[r * w_ + x] = sum / std::min(x + 1, smear);
            }
        }
        use(Yuv{y.data(), chroma_.data(), chroma_.data(), w_, h_, w_, w_ / 2, 1, 1});
        return true;
    }

private:
    static constexpr unsigned FULL_W = 3280, FULL_H = 2464;
    std::vector<uint8_t> luma_, chroma_;
    unsigned w_ = 0, h_ = 0, count_ = 0;
};

} // namespace cam

#else

#include <condition_variable>
#include <deque>
#include <fcntl.h>
#include <linux/dma-buf.h>
#include <linux/dma-heap.h>
#include <mutex>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>

#include <libcamera/libcamera.h>

namespace cam {

class Source {
public:
    ~Source() { close(); }

    Opened open(unsigned zoom)
    {
        if (!manager_) {
            environment();
            manager_ = std::make_unique<libcamera::CameraManager>();
            if (manager_->start()) {
                manager_.reset();
                return Opened::Failed;
            }
        }
        if (manager_->cameras().empty()) return Opened::None;
        camera_ = manager_->cameras()[0];
        if (camera_->acquire()) {
            camera_.reset();
            return Opened::Busy;
        }
        // Every sensor pixel, if 64 MB of CMA still has room next to the HDMI desktop's
        // framebuffers. The binned sensor mode needs a quarter of it. Other memory in CMA
        // moves away only when asked, and not always the first time.
        for (const bool binned : {false, false, true}) {
            if (start(zoom, binned)) return Opened::Ready;
            stop();
        }
        close();
        return Opened::Failed;
    }

    void close()
    {
        stop();
        if (camera_) camera_->release();
        camera_.reset();
    }

    void look(const Look &want)
    {
        if (applied_ && want.ev == look_.ev && want.spot == look_.spot) return;
        look_ = want;
        applied_ = false;
    }

    unsigned width() const { return w_; }
    unsigned height() const { return h_; }
    bool binned() const { return binned_; }

    // Pass the next frame to `use`. False when none came in 100 ms.
    template <class F> bool frame(F &&use)
    {
        libcamera::Request *done = nullptr;
        {
            std::unique_lock<std::mutex> hold(lock_);
            if (!came_.wait_for(hold, std::chrono::milliseconds(100), [this] { return !done_.empty(); })) return false;
            done = done_.front();
            done_.pop_front();
        }
        const Buffer &b = buffers_[done->cookie()];
        sync(b.fd, DMA_BUF_SYNC_START);
        use(Yuv{b.at, b.at + luma_, b.at + luma_ + luma_ / 4, w_, h_, stride_, stride_ / 2, 1, 1});
        sync(b.fd, DMA_BUF_SYNC_END);
        done->reuse(libcamera::Request::ReuseBuffers);
        if (!applied_) {
            controls(done->controls());
            applied_ = true;
        }
        camera_->queueRequest(done);
        return true;
    }

private:
    struct Buffer {
        int fd = -1;
        uint8_t *at = nullptr;
        std::size_t len = 0;
        std::unique_ptr<libcamera::FrameBuffer> frame;
    };

    static void environment()
    {
        const std::string root = "/opt/rpi-libcamera/usr", lib = root + "/lib/aarch64-linux-gnu";
        setenv("LIBCAMERA_IPA_MODULE_PATH", (lib + "/libcamera/ipa").c_str(), 0);
        setenv("LIBCAMERA_IPA_PROXY_PATH", (root + "/libexec/aarch64-linux-gnu/libcamera").c_str(), 0);
        setenv("LIBCAMERA_IPA_CONFIG_PATH", (root + "/share/libcamera/ipa").c_str(), 0);
        setenv("LIBCAMERA_LOG_LEVELS", "*:ERROR", 0);
        // The stock file asks for four raw buffers, 40 MB at full size. Two are enough here.
        static const char lean[] = "{ \"version\": 1.0, \"target\": \"bcm2835\", \"pipeline_handler\": {"
                                   " \"min_unicam_buffers\": 2, \"min_total_unicam_buffers\": 2,"
                                   " \"raw_mandatory_stream\": true, \"output0_mandatory_stream\": true } }\n";
        const int fd = memfd_create("cz-camera-pipeline", 0);
        if (fd >= 0 && write(fd, lean, sizeof(lean) - 1) == static_cast<ssize_t>(sizeof(lean) - 1))
            setenv("LIBCAMERA_RPI_CONFIG_FILE", ("/proc/self/fd/" + std::to_string(fd)).c_str(), 1);
    }

    bool start(unsigned zoom, bool binned)
    {
        const unsigned bin = binned ? 2 : 1;
        auto config = camera_->generateConfiguration({libcamera::StreamRole::Viewfinder});
        if (!config || config->empty()) return false;
        config->orientation = libcamera::Orientation::Rotate180; // how the sensor is mounted
        auto &out = config->at(0);
        // As many pixels as the sensor has in the crop, so none is made up.
        const libcamera::Size size(3280 / bin / zoom, 2464 / bin / zoom);
        out.size = size;
        out.pixelFormat = libcamera::formats::YUV420;
        out.colorSpace = libcamera::ColorSpace::Sycc;
        out.bufferCount = !binned && zoom == 1 ? 1 : 2; // leaves CMA for the HDMI desktop
        auto &sensor = config->sensorConfig.emplace();
        sensor.outputSize = libcamera::Size(3280 / bin, 2464 / bin);
        sensor.bitDepth = 10;
        if (config->validate() == libcamera::CameraConfiguration::Invalid || out.size != size ||
            out.pixelFormat != libcamera::formats::YUV420 ||
            config->orientation != libcamera::Orientation::Rotate180 || camera_->configure(config.get()))
            return false;
        w_ = size.width;
        h_ = size.height;
        stride_ = out.stride;
        luma_ = static_cast<std::size_t>(stride_) * h_;
        binned_ = binned;

        camera_->requestCompleted.connect(this, &Source::completed);
        connected_ = true;
        // Buffers the driver exports are not cached: one 8 MP frame takes 80 ms to read.
        const int heap = ::open("/dev/dma_heap/vidbuf_cached", O_RDWR | O_CLOEXEC);
        if (heap < 0) return false;
        bool ok = true;
        for (unsigned i = 0; ok && i < out.bufferCount; ++i) ok = add(heap, out.frameSize, out.stream());
        ::close(heap);
        if (!ok) return false;

        crop_ = {};
        if (const auto whole = camera_->properties().get(libcamera::properties::ScalerCropMaximum); whole && zoom > 1)
            crop_ = whole->size().boundedTo({3280 / zoom, 2464 / zoom}).centeredTo(whole->center());
        libcamera::ControlList first(camera_->controls());
        controls(first);
        // The full sensor gives 21 frames a second at most. In the dark, 10.
        const int64_t limits[2] = {binned ? 33333 : 47619, 100000};
        first.set(libcamera::controls::FrameDurationLimits, limits);
        if (!crop_.isNull()) first.set(libcamera::controls::ScalerCrop, crop_);
        if (camera_->start(&first)) return false;
        running_ = true;
        for (auto &r : requests_) camera_->queueRequest(r.get());
        return true;
    }

    void stop()
    {
        if (running_) camera_->stop();
        running_ = false;
        if (connected_) camera_->requestCompleted.disconnect(this);
        connected_ = false;
        done_.clear();
        requests_.clear();
        for (auto &b : buffers_) {
            b.frame.reset();
            if (b.at) munmap(b.at, b.len);
            if (b.fd >= 0) ::close(b.fd);
        }
        buffers_.clear();
        applied_ = false;
    }

    bool add(int heap, std::size_t len, libcamera::Stream *stream)
    {
        dma_heap_allocation_data ask{};
        ask.len = len;
        ask.fd_flags = O_CLOEXEC | O_RDWR;
        if (ioctl(heap, DMA_HEAP_IOCTL_ALLOC, &ask)) return false;
        Buffer b;
        b.fd = ask.fd;
        b.len = len;
        void *at = mmap(nullptr, len, PROT_READ, MAP_SHARED, b.fd, 0);
        if (at != MAP_FAILED) b.at = static_cast<uint8_t *>(at);
        std::vector<libcamera::FrameBuffer::Plane> plane(1);
        plane[0].fd = libcamera::SharedFD(b.fd);
        plane[0].offset = 0;
        plane[0].length = len;
        b.frame = std::make_unique<libcamera::FrameBuffer>(plane);
        buffers_.push_back(std::move(b));
        auto request = camera_->createRequest(buffers_.size() - 1);
        if (!buffers_.back().at || !request || request->addBuffer(stream, buffers_.back().frame.get())) return false;
        requests_.push_back(std::move(request));
        return true;
    }

    void controls(libcamera::ControlList &list)
    {
        using namespace libcamera::controls;
        // A lit label in a dark cabinet sets the exposure, not the cabinet around it.
        list.set(AeMeteringMode, look_.spot ? AeMeteringModeSpot : AeMeteringModeCentreWeighted);
        list.set(ExposureValue, look_.ev);
    }

    void completed(libcamera::Request *request)
    {
        if (request->status() == libcamera::Request::RequestCancelled) return;
        std::lock_guard<std::mutex> hold(lock_);
        done_.push_back(request);
        came_.notify_one();
    }

    static void sync(int fd, unsigned edge)
    {
        dma_buf_sync s{};
        s.flags = edge | DMA_BUF_SYNC_READ;
        ioctl(fd, DMA_BUF_IOCTL_SYNC, &s);
    }

    std::unique_ptr<libcamera::CameraManager> manager_;
    std::shared_ptr<libcamera::Camera> camera_;
    std::vector<Buffer> buffers_;
    std::vector<std::unique_ptr<libcamera::Request>> requests_;
    std::mutex lock_;
    std::condition_variable came_;
    std::deque<libcamera::Request *> done_;
    libcamera::Rectangle crop_;
    Look look_;
    std::size_t luma_ = 0;
    unsigned w_ = 0, h_ = 0, stride_ = 0;
    bool binned_ = false, running_ = false, connected_ = false, applied_ = false;
};

} // namespace cam

#endif
