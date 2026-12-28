#pragma once

#include <windows.h>
#include <algorithm>
#include <array>
#include <atomic>
#include <cstdint>
#include <cstring>

namespace ammod::audio_v2 {

// Private to this DLL. The two mutually exclusive sinks are a single producer.
// Only the pipe consumer runs the analyzer. No file, shared mapping, driver
// handle, allocation, wait or logging is involved in producing a period.
class OutputVisualizer final {
public:
    // ASIO can widen 16-bit PCM losslessly into 18/20-in-32 slots.
    // The slot width is not evidence of decoded source precision.
    static constexpr bool IsOutputPrecision(std::uint32_t bits) noexcept {
        return bits == 16 || bits == 18 || bits == 20 || bits == 24 || bits == 32;
    }

    using Analyze = std::int32_t (*)(const std::int32_t*, std::uint32_t, std::uint32_t,
                                     std::uint8_t*, std::uint32_t);
    struct Pending {
        std::uint64_t token{}, start{};
        std::uint32_t frames{};
    };

    // Odd tokens denote a live subscription. Only the pipe thread changes
    // parity. Other threads can invalidate a discontinuous window at any time.
    std::uint64_t Ticket() const noexcept {
        const auto value = token_.load(std::memory_order_acquire);
        return (value & 1) ? value : 0;
    }
    void Break() noexcept {
        if (Ticket()) token_.fetch_add(2, std::memory_order_acq_rel);
    }
    void Subscribe(bool on) noexcept {
        if (Ticket()) token_.fetch_add(1, std::memory_order_acq_rel);
        ReleaseBefore(published_.load(std::memory_order_acquire));
        if (on) token_.fetch_add(1, std::memory_order_release);
    }

    // Pipe consumer only. Invalidating the token is immediate. Wipe any
    // published remnants off the audio thread, including during pause.
    void DiscardInactive() noexcept {
        const auto end = published_.load(std::memory_order_acquire);
        if (end == released_.load(std::memory_order_relaxed)) return;
        const auto token = Ticket();
        if (!token || stream_.load(std::memory_order_acquire) != token ||
            GetTickCount64() - tick_.load(std::memory_order_relaxed) > 160) ReleaseBefore(end);
    }

    // WASAPI's direct 32-bit buffer is readable only BEFORE ReleaseBuffer.
    // Stage into free ring space, then publish only on a successful release.
    Pending Stage(std::uint64_t token, const std::int32_t* lr, std::uint32_t frames) noexcept {
        if (!token || token != Ticket()) return {};
        if (!lr || !frames) {
            Break();
            return {};
        }
        if (frames > kWindow) {
            // The final window is contiguous even for an unusually long period.
            lr += static_cast<std::size_t>(frames - kWindow) * 2;
            frames = kWindow;
        }
        const auto start = published_.load(std::memory_order_relaxed);
        const auto free = released_.load(std::memory_order_acquire);
        if (start - free > kCapacity - frames) {
            Break(); // A slow consumer costs visualization only.
            return {};
        }
        const auto offset = start % kCapacity;
        const auto first = std::min<std::size_t>(frames, kCapacity - offset);
        std::memcpy(ring_.data() + offset * 2, lr, first * kFrameBytes);
        if (first < frames)
            std::memcpy(ring_.data(), lr + first * 2, (frames - first) * kFrameBytes);
        return {token, start, frames};
    }
    void Finish(Pending period, bool success) noexcept {
        if (!period.token) return;
        if (!success || period.token != Ticket()) {
            Erase(period.start, period.frames);
            if (!success) Break();
            return;
        }
        const auto now = GetTickCount64();
        if (stream_.load(std::memory_order_relaxed) != period.token ||
            now - tick_.load(std::memory_order_relaxed) > 160) {
            first_.store(period.start, std::memory_order_relaxed);
            stream_.store(period.token, std::memory_order_release);
        }
        tick_.store(now, std::memory_order_relaxed);
        published_.store(period.start + period.frames, std::memory_order_release);
    }

    // One fresh, overlapping window per poll. The consumer retains the
    // overlap in the ring and frees older slots before doing any DSP.
    bool AnalyzeLatest(std::uint64_t token, std::uint32_t rate, Analyze analyze,
                       std::uint8_t* features, std::uint32_t capacity) noexcept {
        if (!token || token != Ticket() || !rate || !analyze || !features) return false;
        const auto end = published_.load(std::memory_order_acquire);
        const auto frames = rate <= 48000 ? 2048u : rate <= 96000 ? 4096u : kWindow;
        const auto tick = tick_.load(std::memory_order_relaxed);
        if (stream_.load(std::memory_order_acquire) != token ||
            GetTickCount64() - tick > 160) {
            ReleaseBefore(end);
            return false;
        }
        const auto start = std::max(released_.load(std::memory_order_relaxed),
                                    first_.load(std::memory_order_acquire));
        if (end < start) return false;
        if (end - start < frames || end == lastRead_) {
            ReleaseBefore(start);
            return false;
        }
        const auto offset = (end - frames) % kCapacity;
        const auto first = std::min<std::size_t>(frames, kCapacity - offset);
        std::memcpy(window_.data(), ring_.data() + offset * 2, first * kFrameBytes);
        if (first < frames)
            std::memcpy(window_.data() + first * 2, ring_.data(), (frames - first) * kFrameBytes);
        ReleaseBefore(end - frames);
        lastRead_ = end;
        const bool ready = token == Ticket() &&
            analyze(window_.data(), frames, rate, features, capacity) == 1;
        SecureZeroMemory(window_.data(), frames * kFrameBytes);
        return ready && token == Ticket() && GetTickCount64() - tick <= 160;
    }

private:
    static constexpr std::uint32_t kWindow = 8192;
    static constexpr std::size_t kCapacity = 32768;
    static constexpr std::size_t kFrameBytes = 2 * sizeof(std::int32_t);
    static_assert(std::atomic<std::uint64_t>::is_always_lock_free);
    void Erase(std::uint64_t begin, std::size_t frames) noexcept {
        const auto offset = begin % kCapacity;
        const auto first = std::min(frames, kCapacity - offset);
        SecureZeroMemory(ring_.data() + offset * 2, first * kFrameBytes);
        if (first < frames) SecureZeroMemory(ring_.data(), (frames - first) * kFrameBytes);
    }
    void ReleaseBefore(std::uint64_t begin) noexcept {
        const auto old = released_.load(std::memory_order_relaxed);
        if (begin <= old) return;
        Erase(old, static_cast<std::size_t>(begin - old));
        released_.store(begin, std::memory_order_release);
    }
    alignas(64) std::atomic<std::uint64_t> token_{};
    alignas(64) std::atomic<std::uint64_t> published_{}, stream_{}, first_{}, tick_{};
    alignas(64) std::atomic<std::uint64_t> released_{};
    std::uint64_t lastRead_{};
    std::array<std::int32_t, kCapacity * 2> ring_{};
    std::array<std::int32_t, kWindow * 2> window_{};
};

// One process-lifetime allocation, established before either sink can run.
inline constinit OutputVisualizer outputVisualizer{};

} // namespace ammod::audio_v2
