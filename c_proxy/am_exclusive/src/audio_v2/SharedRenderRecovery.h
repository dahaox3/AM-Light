// Adapted from AMExclusive SharedRenderRecovery, Copyright (c) 2026
// AMExclusive contributors. MIT license in THIRD_PARTY_NOTICES.md.
#pragma once

#include <windows.h>
#include <atomic>
#include <cstdint>
#include <string>
#include <string_view>

namespace ammod::handoff {

using Logger = void (*)(const std::wstring&);

struct Ticket final {
    const std::atomic<std::uint64_t>& current;
    std::uint64_t expected;
    bool Cancelled() const noexcept { return current.load() != expected; }
    bool Wait(DWORD milliseconds) const noexcept;
};

// Windows may prefix an interface name with its device instance number.
// Never accept partial model names, default-device fallback or a fuzzy match.
inline std::wstring_view DeviceName(std::wstring_view name) noexcept {
    const auto n = name.find_first_not_of(L"0123456789");
    if (n && n != name.npos && name.substr(n, 2) == L"- ") name.remove_prefix(n + 2);
    return name;
}

enum class Progress { Moving, Stalled, Unknown, Cancelled };
struct Sample final {
    Progress result{Progress::Unknown};
    HRESULT error{S_OK};
    unsigned rate{}, observations{}, refills{};
    std::uint64_t elapsed{}, ticks{}, frequency{};
};

inline Progress Classify(const Sample& s) noexcept {
    if (FAILED(s.error) || !s.rate || !s.frequency || s.observations < 4 || s.elapsed > 550)
        return Progress::Unknown;
    const auto playedMs = s.ticks * 1000.0 / s.frequency;
    if (s.elapsed >= 100 && s.refills >= 3 && playedMs >= s.elapsed * 0.5 &&
        playedMs <= s.elapsed * 1.5) return Progress::Moving;
    // A failed API, a long scheduling gap, a partial advance or a consumption
    // reading without a reliable clock is not evidence of a frozen device.
    if (!s.ticks && !s.refills && s.elapsed >= 350 && s.observations >= 15)
        return Progress::Stalled;
    return Progress::Unknown;
}

enum class Outcome { Healthy, Recovered, Unverified, Cancelled, RecoveryFailed };

// Each observation owns a fresh shared client. Release both clients before
// requesting one silent exclusive period, then verify on a third shared client.
template<class Probe, class Restore>
Outcome Check(const Ticket& ticket, Probe&& probe, Restore&& restore) {
    unsigned rate{};
    for (unsigned i = 0; i < 2; ++i) {
        if (ticket.Cancelled()) return Outcome::Cancelled;
        const auto sample = probe();
        if (ticket.Cancelled() || sample.result == Progress::Cancelled) return Outcome::Cancelled;
        if (sample.result == Progress::Moving) return Outcome::Healthy;
        if (sample.result != Progress::Stalled || !sample.rate || (i && sample.rate != rate))
            return Outcome::Unverified;
        rate = sample.rate;
    }
    if (ticket.Cancelled()) return Outcome::Cancelled;
    const HRESULT hr = restore(rate);
    if (ticket.Cancelled()) return Outcome::Cancelled;
    if (FAILED(hr)) return Outcome::RecoveryFailed;
    const auto after = probe();
    if (ticket.Cancelled() || after.result == Progress::Cancelled) return Outcome::Cancelled;
    return after.result == Progress::Moving && after.rate == rate
        ? Outcome::Recovered : Outcome::RecoveryFailed;
}

// Initialize once in the pinned helper. PlaybackSink serializes Schedule and
// BeforeOpen. Never wait under a playback lock for a probe or a COM call.
void SetLogger(Logger log) noexcept;
void Schedule(const GUID& driver) noexcept;
// Adjust only a handoff already earned by a clean ASIO close. Released
// restores the original pause deadline, even when no graph remains.
enum class Window { Released, Switching, Seeking };
bool SetWindow(Window window) noexcept;
bool BeforeOpen() noexcept;

} // namespace ammod::handoff
