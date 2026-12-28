#pragma once

#include "ApplePcmOutput.h"

#include <algorithm>
#include <array>
#include <atomic>
#include <cmath>
#include <cstdint>
#include <optional>

namespace ammod::audio_v2 {

// A seek can start decoding *before* the requested sample. The software
// render stream skips this lead-in, but the ASIO path receives whole decoder
// packets. Compare short RMS envelopes, never alter or retain sample buffers.
// Begin, Initialize, Start and Measure run on the serialized control path.
// Each producer publishes an immutable prefix. Neither waits for the other
// producer or for the control thread, and neither runs the lag search.
class SeekAlignment final {
    static constexpr int maxTrimMs = 750;
    static constexpr int nativeMs = 560;

    template<int Limit>
    struct Envelope {
        std::atomic_flag writing = ATOMIC_FLAG_INIT;
        std::atomic<unsigned> published{};
        std::array<float, Limit> level{};
        unsigned frames{}, last{};
        float power{};

        void Reset() noexcept {
            frames = last = 0;
            power = 0;
            published.store(0, std::memory_order_relaxed);
        }

        void Append(unsigned rate, const float* l, const float* r, unsigned step,
                    unsigned count) noexcept {
            auto n = published.load(std::memory_order_relaxed);
            for (unsigned i = 0; i < count && n < Limit; ++i) {
                if (l) {
                    const float x = l[i * step], y = r[i * step];
                    power += x * x + y * y;
                }
                if (++frames >= (n + 1) * rate / 1000u) {
                    level[n++] = std::sqrt(power / static_cast<float>(frames - last));
                    last = frames;
                    power = 0;
                }
            }
            published.store(n, std::memory_order_release);
        }
    };

    // A producer that raced a new Begin must not write into the next seek.
    // An overlapping write invalidates this measurement instead of dropping
    // a chunk and making the remaining envelope look shorter.
    struct Guard {
        std::atomic_flag& flag;
        bool entered;
        explicit Guard(std::atomic_flag& f) noexcept
            : flag(f), entered(!flag.test_and_set(std::memory_order_acquire)) {}
        ~Guard() { if (entered) flag.clear(std::memory_order_release); }
    };
    std::atomic<std::uint64_t> active_{};
    Envelope<nativeMs + maxTrimMs> source_;
    Envelope<nativeMs> software_;
    std::uint64_t baseline_{}, registration_{};
    unsigned rate_{}, mix_{}, primed_{};
    std::atomic<void*> client_{};
    bool started_{}, tried_{};

    bool Writable(std::uint64_t epoch, const Guard& gate) noexcept {
        if (!gate.entered) active_.compare_exchange_strong(epoch, 0);
        return gate.entered && active_.load(std::memory_order_acquire) == epoch;
    }

    bool Match(int begin, int end, int& peak) const noexcept {
        // Normalized correlation tolerates different volume, sample rates
        // and stereo layout. Reject silence, steady tones and repeated peaks.
        constexpr int minLag = -80;
        std::array<double, maxTrimMs - minLag + 1> scores{};
        double y = 0, yy = 0;
        const int n = end - begin;
        for (int j = begin; j < end; ++j) {
            const double b = software_.level[j];
            y += b;
            yy += b * b;
        }
        const double varY = n * yy - y * y;
        if (!(varY > 1.e-10 * n * n)) return false;
        double best = 0;
        for (int lag = minLag; lag <= maxTrimMs; ++lag) {
            double x = 0, xx = 0, xy = 0;
            for (int j = begin; j < end; ++j) {
                const double a = source_.level[j + lag];
                x += a;
                xx += a * a;
                xy += a * software_.level[j];
            }
            const double varX = n * xx - x * x;
            if (!(varX > 1.e-10 * n * n)) continue;
            const double score = (n * xy - x * y) / std::sqrt(varX * varY);
            scores[lag - minLag] = score;
            if (score > best) { best = score; peak = lag; }
        }
        if (best < .65) return false;
        for (int lag = minLag; lag <= maxTrimMs; ++lag)
            if (std::abs(lag - peak) > 6 && scores[lag - minLag] > best - .05) return false;
        return true;
    }

public:
    enum class Result { Waiting, Rejected, Measured };

    void Stop() noexcept { active_.store(0, std::memory_order_release); }

    void Begin(std::uint64_t epoch, std::uint64_t baseline) noexcept {
        Stop();
        Guard a(source_.writing), b(software_.writing);
        if (!a.entered || !b.entered) return;
        source_.Reset();
        software_.Reset();
        client_.store(nullptr, std::memory_order_relaxed);
        baseline_ = baseline;
        registration_ = 0;
        rate_ = mix_ = primed_ = 0;
        started_ = tried_ = false;
        active_.store(epoch, std::memory_order_release);
    }

    void Initialize(void* client, unsigned rate) noexcept {
        if (!active_.load(std::memory_order_acquire)) return;
        if (!client || client_.load() || rate < 8000 || rate > 480000) return Stop();
        mix_ = rate;
        client_.store(client, std::memory_order_release);
    }

    void Start(void* client, std::optional<std::uint32_t> initialPadding = std::nullopt) noexcept {
        if (!active_.load(std::memory_order_acquire)) return;
        Guard gate(software_.writing);
        if (!gate.entered || started_ || !mix_ || client_.load() != client) return Stop();
        // The pump can already have refilled before this callback acquires
        // the control lock. Only frames committed at Start count as priming.
        primed_ = initialPadding.value_or(software_.frames);
        if (primed_ > software_.frames) return Stop();
        started_ = true;
    }

    void Software(void* client, const float* stereo, unsigned frames) noexcept {
        auto epoch = active_.load(std::memory_order_acquire);
        if (!epoch || !client || client_.load(std::memory_order_acquire) != client) return;
        Guard gate(software_.writing);
        if (!Writable(epoch, gate) || client_.load(std::memory_order_acquire) != client) return;
        software_.Append(mix_, stereo, stereo ? stereo + 1 : nullptr, 2, frames);
    }

    void Source(std::uint64_t registration, const ApplePcmFormatView& format,
                const ApplePcmBufferListView& list, unsigned packets) noexcept {
        auto epoch = active_.load(std::memory_order_acquire);
        if (!epoch || !packets) return;
        Guard gate(source_.writing);
        if (!Writable(epoch, gate) || registration <= baseline_) return;
        ApplePcmOutputView v{};
        if ((registration_ && (registration_ != registration || rate_ != format.sampleRate)) ||
            format.sampleRate < 44100 || format.sampleRate > 192000 ||
            !ParseApplePcmOutput(format, list, packets, v)) return Stop();
        if (!registration_) {
            registration_ = registration;
            rate_ = format.sampleRate;
        }
        source_.Append(rate_, v.interleaved ? v.interleaved : v.left,
                       v.interleaved ? v.interleaved + 1 : v.right, v.interleaved ? 2 : 1, v.frames);
    }

    Result Measure(std::uint64_t epoch, std::uint64_t registration, unsigned rate, void* client,
                   std::uint32_t& trim) noexcept {
        if (!epoch || active_.load(std::memory_order_acquire) != epoch || !started_ ||
            client_.load() != client || !primed_ || primed_ > mix_ / 20) return Result::Rejected;
        const auto available = software_.published.load(std::memory_order_acquire);
        const auto decoded = source_.published.load(std::memory_order_acquire);
        const bool extended = available >= nativeMs && decoded >= nativeMs + maxTrimMs;
        const int end = extended ? nativeMs : 400;
        if ((!extended && tried_) || available < static_cast<unsigned>(end) ||
            decoded < static_cast<unsigned>(end + maxTrimMs))
            return Result::Waiting;
        if (registration_ != registration || rate != rate_) return Result::Rejected;
        tried_ = true;
        // Skip the startup ramp, then require two independent matches.
        const int middle = (100 + end) / 2;
        int first{}, second{};
        if (!Match(100, middle, first) || !Match(middle, end, second) || std::abs(first - second) > 2)
            return extended ? Result::Rejected : Result::Waiting;
        // Before Start the software stream has already filled its buffer.
        // Its next consumption is known only to one SoftwareRenderBuffer
        // tick (1/100 s). Use the midpoint before snapping to a packet on
        // the broker. This is NOT device latency or an audible frame count.
        const double lead = (first + second) * .5 + primed_ * 1000. / mix_ + 1000. / (2 * 100);
        if (lead < -10. || lead > maxTrimMs || active_.load(std::memory_order_acquire) != epoch)
            return Result::Rejected;
        trim = static_cast<std::uint32_t>(std::max(0., lead) * rate / 1000. + .5);
        return Result::Measured;
    }
};

} // namespace ammod::audio_v2
