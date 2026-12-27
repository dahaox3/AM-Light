// MSVC link and ABI smoke test. Does not invoke a driver or initialize COM.
#include "../aml_asio.h"
#include <cassert>
#include <cstddef>

static_assert(offsetof(AmlAsioStats, state) == 56);
static_assert(offsetof(AmlAsioStats, last_error) == 84);
static_assert(offsetof(AmlAsioStats, remaining_refs) == 96);

int main() {
    auto* s = aml_asio_create();
    assert(s);
    AmlAsioFormat format{};
    GUID bad{};
    assert(aml_asio_open(s, &bad, 48000, 24, 0, &format) < 0);
    assert(aml_asio_start(s, nullptr, nullptr) < 0);
    aml_asio_set_blocked(s, 1);
    AmlAsioStats info{};
    aml_asio_stats(s, &info);
    assert(info.state == AML_ASIO_CLOSED && info.last_error == 0);
    assert(aml_asio_stop(s, 0) == 0);
    assert(aml_asio_close(s, 0) == 0);
    aml_asio_destroy(s);
}
