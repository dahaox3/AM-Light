// MSVC link and ABI smoke test. Does not invoke a driver or initialize COM.
#include "../aml_asio.h"
#include <cassert>
#include <cstddef>
#include <array>
#include <cstring>

static_assert(offsetof(AmlAsioStats, state) == 56);
static_assert(offsetof(AmlAsioStats, last_error) == 84);
static_assert(offsetof(AmlAsioStats, remaining_refs) == 96);
static_assert(offsetof(AmlAsioStats, wait_recovered) == 100);
static_assert(offsetof(AmlAsioStats, submitted_qpc) == 104);

// Normally provided by the DLL. Opening an invalid ID must not render.
extern "C" uint64_t aml_viz_asio_ticket() noexcept { assert(false); return 0; }
extern "C" void aml_viz_asio_period(uint64_t, const int32_t*, uint32_t) noexcept { assert(false); }
extern "C" int32_t aml_viz_analyze(const int32_t*, uint32_t, uint32_t, uint8_t*, uint32_t);

int main() {
    auto* s = aml_asio_create();
    assert(s);
    AmlAsioFormat format{};
    GUID bad{};
    assert(aml_asio_open(s, &bad, 48000, 24, 0, &format) < 0);
    assert(aml_asio_start(s, nullptr, nullptr) < 0);
    aml_asio_set_blocked(s, 1);
    AmlAsioStats info{};
    info.submitted_qpc = UINT64_MAX;
    aml_asio_stats(s, &info);
    assert(info.state == AML_ASIO_CLOSED && info.last_error == 0);
    assert(info.submitted_frames == 0 && info.submitted_qpc == 0);
    assert(aml_asio_stop(s, 0) == 0);
    assert(aml_asio_close(s, 0) == 0);
    aml_asio_destroy(s);

    std::array<int32_t, 8192 * 2> lr{};
    for (int32_t i = 0; i < 8192; ++i) {
        lr[2 * i] = (i % 64 - 32) * 0x1000000;
        lr[2 * i + 1] = -lr[2 * i];
    }
    const auto original = lr;
    std::array<uint8_t, 1601> features{};
    features.back() = 0xee;
    assert(!aml_viz_analyze(lr.data(), 2048, 48000, features.data(), 1599));
    for (uint32_t frames : {2048u, 4096u, 8192u}) {
        const uint32_t rate = 48000 * (frames / 2048);
        assert(aml_viz_analyze(lr.data(), frames, rate, features.data(), 1600) == 1);
        assert(!std::memcmp(features.data(), "AVZ1", 4));
        assert(features.back() == 0xee && lr == original);
    }
}
