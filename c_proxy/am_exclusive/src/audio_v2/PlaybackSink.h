#pragma once

#include "WasapiExclusiveSink.h"
#include "../../rust_audio/aml_asio.h"
#include <string_view>

namespace ammod::audio_v2 {

inline bool IsAsioDriver(const GUID& value) noexcept {
    return !IsEqualGUID(value, GUID{});
}

// Retry only before consumption. The runtime schedules attempts on its worker
// and invalidates them on pause, a new generation, or UI disable.
struct EndpointRetry final {
    unsigned attempts{};
    ULONGLONG due{};
    ULONGLONG firstFailure{};
    bool Ready(ULONGLONG now) const noexcept { return now >= due; }
    bool Schedule(HRESULT error, ULONGLONG now) noexcept {
        constexpr unsigned delays[] = {150, 400, 900};
        if (error != AUDCLNT_E_DEVICE_IN_USE || attempts >= std::size(delays)) return false;
        if (!attempts) firstFailure = now;
        if (now - firstFailure >= 8000) return false;
        due = now + delays[attempts++];
        return true;
    }
};

// The coordinator controls the lifetime. Producer-side state queries never
// take a lock and the ASIO handle outlives all in-flight callbacks.
class PlaybackSink final {
public:
    PlaybackSink() noexcept = default;
    ~PlaybackSink();
    PlaybackSink(const PlaybackSink&) = delete;
    PlaybackSink& operator=(const PlaybackSink&) = delete;

    static HRESULT ParseRoute(std::wstring_view id, GUID& driver) noexcept;
    static bool RegisteredDriver(const GUID& driver) noexcept;
    static HRESULT ResolveRoute(std::wstring_view id, GUID& driver) noexcept;
    HRESULT Open(const WasapiSinkConfig& config) noexcept;
    HRESULT Start(IIntegerPcmSource& source) noexcept;
    HRESULT DrainAndClose() noexcept;
    HRESULT Close() noexcept;
    HRESULT ReleaseError() const noexcept {
        return FAILED(asioReleaseError_) ? asioReleaseError_ : wasapi_.ReleaseError();
    }
    void SetResumeBlocked(bool blocked) noexcept;

    bool UsesAsio() const noexcept { return useAsio_.load(std::memory_order_acquire); }
    WasapiSinkState State() const noexcept;
    WasapiSinkStats Stats() const noexcept;
    const PcmFormat& Format() const noexcept { return UsesAsio() ? format_ : wasapi_.Format(); }
    std::uint32_t BufferFrames() const noexcept {
        return UsesAsio() ? AsioStats().period_frames : wasapi_.BufferFrames();
    }
    bool WaitingForSource() const noexcept {
        return UsesAsio() ? AsioStats().waiting != 0 : wasapi_.WaitingForSource();
    }
    bool ReconfigurationRequested() const noexcept {
        return UsesAsio() && AsioStats().reopen != 0;
    }
    bool EndOfStreamSubmitted() const noexcept {
        return UsesAsio() ? AsioStats().eos != 0 : wasapi_.EndOfStreamSubmitted();
    }
    bool EndOfStreamComplete() const noexcept {
        return UsesAsio() ? AsioStats().complete != 0 : wasapi_.EndOfStreamComplete();
    }

private:
    AmlAsioStats AsioStats() const noexcept;
    HRESULT AsioResult(HRESULT result) noexcept;
    HRESULT CloseAsio(bool drain) noexcept;
    HRESULT asioReleaseError_{S_OK};
    GUID asioDriver_{};
    WasapiExclusiveSink wasapi_{};
    PcmFormat format_{};
    AmlAsio* asio_{};
    std::atomic<bool> useAsio_{};
};

} // namespace ammod::audio_v2
