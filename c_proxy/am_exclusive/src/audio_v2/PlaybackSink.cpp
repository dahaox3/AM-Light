#include "PlaybackSink.h"
#include "OutputVisualizer.h"
#include "SharedRenderRecovery.h"
#include "../AudioErrors.h"

#include <objbase.h>
#include <winreg.h>

namespace ammod::audio_v2 {
namespace {

bool ParseClsid(std::wstring_view text, GUID& value) noexcept {
    if (text.size() != 38 || text.front() != L'{' || text.back() != L'}') return false;
    for (size_t i = 1; i < 37; ++i) {
        const wchar_t c = text[i];
        if (i == 9 || i == 14 || i == 19 || i == 24) {
            if (c != L'-') return false;
        } else if (!(c >= L'0' && c <= L'9') && !(c >= L'a' && c <= L'f') &&
                   !(c >= L'A' && c <= L'F')) {
            return false;
        }
    }
    wchar_t bounded[39]{};
    text.copy(bounded, text.size());
    return SUCCEEDED(CLSIDFromString(bounded, &value)) && IsAsioDriver(value);
}

std::int32_t ReadPcm(void* context, std::int32_t* pcm, std::uint32_t capacity,
                     std::uint32_t* written, std::uint32_t* end) noexcept {
    auto& source = *static_cast<IIntegerPcmSource*>(context);
    *written = *end = 0;
    const auto prepared = source.Prepare(capacity);
    if (prepared != S_OK) return prepared;
    bool eos = false;
    const auto hr = source.Fill(pcm, capacity, *written, eos);
    *end = eos;
    return hr;
}

} // namespace

// Internal call from the ASIO renderer, after packing both driver planes.
// Only the accepted stereo frames count. A silent period breaks continuity.
extern "C" std::uint64_t aml_viz_asio_ticket() noexcept {
    return outputVisualizer.Ticket();
}

extern "C" void aml_viz_asio_period(std::uint64_t ticket, const std::int32_t* lr,
                                    std::uint32_t frames) noexcept {
    if (ticket) outputVisualizer.Finish(outputVisualizer.Stage(ticket, lr, frames), true);
}

PlaybackSink::~PlaybackSink() {
    Close();
    if (asio_) aml_asio_destroy(asio_);
}

HRESULT PlaybackSink::ParseRoute(std::wstring_view id, GUID& driver) noexcept {
    driver = {};
    if (id.empty()) return S_OK;
    return id.starts_with(L"asio:") && ParseClsid(id.substr(5), driver) ? S_OK : E_INVALIDARG;
}

bool PlaybackSink::RegisteredDriver(const GUID& driver) noexcept {
    if (!IsAsioDriver(driver)) return false;
    HKEY root{};
    if (RegOpenKeyExW(HKEY_LOCAL_MACHINE, L"SOFTWARE\\ASIO", 0,
                      KEY_READ | KEY_WOW64_64KEY, &root) != ERROR_SUCCESS) return false;
    bool found = false;
    for (DWORD i = 0; !found; ++i) {
        wchar_t name[256]{};
        DWORD length = static_cast<DWORD>(std::size(name));
        if (RegEnumKeyExW(root, i, name, &length, nullptr, nullptr, nullptr, nullptr)
            != ERROR_SUCCESS) break;
        wchar_t clsid[40]{};
        DWORD bytes = sizeof(clsid);
        GUID registered{};
        found = RegGetValueW(root, name, L"CLSID", RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
                             nullptr, clsid, &bytes) == ERROR_SUCCESS &&
                bytes == sizeof(wchar_t) * 39 && ParseClsid(clsid, registered) &&
                IsEqualGUID(registered, driver);
    }
    RegCloseKey(root);
    return found;
}

HRESULT PlaybackSink::ResolveRoute(std::wstring_view id, GUID& driver) noexcept {
    const auto parsed = ParseRoute(id, driver);
    if (FAILED(parsed) || id.empty()) return parsed;
    return RegisteredDriver(driver) ? S_OK : REGDB_E_CLASSNOTREG;
}

HRESULT PlaybackSink::Open(const WasapiSinkConfig& config) noexcept {
    if (FAILED(ReleaseError())) return ReleaseError();
    if (State() != WasapiSinkState::Closed) return E_UNEXPECTED;
    // Never race the shared clock probe with either output path. A probe
    // already in a device call unwinds on cancellation. The runtime's normal
    // busy retry keeps all queued media intact in the meantime.
    if (!handoff::BeforeOpen()) return AUDCLNT_E_DEVICE_IN_USE;
    outputVisualizer.Break();
    if (!IsAsioDriver(config.asioDriver)) {
        useAsio_.store(false, std::memory_order_release);
        return wasapi_.Open(config);
    }
    // Recheck on the worker even for a previously authorized selection.
    if (!RegisteredDriver(config.asioDriver)) return REGDB_E_CLASSNOTREG;
    if (!IsValidFormat(config.format)) return E_INVALIDARG;
    if (!asio_) asio_ = aml_asio_create();
    if (!asio_) return E_OUTOFMEMORY;
    useAsio_.store(true, std::memory_order_release);
    AmlAsioFormat negotiated{};
    const auto bits = EffectiveSourceValidBits(config.format);
    const HRESULT hr = aml_asio_open(asio_, &config.asioDriver, config.format.sampleRate,
                                     bits, config.allowResampling, &negotiated);
    const auto unsupported = config.allowResampling ? audio::kExclusiveFormatUnavailable
                                                   : audio::kBitPerfectFormatUnavailable;
    if (hr == AUDCLNT_E_UNSUPPORTED_FORMAT) return unsupported;
    if (FAILED(hr)) return AsioResult(hr);
    asioDriver_ = config.asioDriver;
    format_ = {negotiated.sample_rate, kSupportedChannels,
               static_cast<std::uint16_t>(negotiated.valid_bits),
               static_cast<std::uint16_t>(negotiated.container_bits),
               negotiated.is_float ? PcmEncoding::IeeeFloat : PcmEncoding::SignedInteger,
               true, bits};
    // ASIO also has exact 18/20-in-32 slots. The converter does not support
    // these widths. Widening without sample-rate conversion is lossless.
    const bool exactWideSlot = (format_.validBits == 18 || format_.validBits == 20) &&
        format_.containerBits == 32 && !RequiresPcmConversion(config.format, format_);
    if (!negotiated.period_frames ||
        (!exactWideSlot && !IsValidEndpointFormat(format_, config.allowResampling)) ||
        (!config.allowResampling && RequiresPcmConversion(config.format, format_))) {
        Close();
        return unsupported;
    }
    return S_OK;
}

HRESULT PlaybackSink::Start(IIntegerPcmSource& source) noexcept {
    return UsesAsio() ? aml_asio_start(asio_, &source, ReadPcm) : wasapi_.Start(source);
}

HRESULT PlaybackSink::AsioResult(HRESULT result) noexcept {
    if (result == audio::kEndpointStopFailed || result == audio::kEndpointDisposeFailed)
        asioReleaseError_ = result;
    return result;
}

HRESULT PlaybackSink::CloseAsio(bool drain) noexcept {
    const bool running = State() == WasapiSinkState::Running;
    const auto hr = AsioResult(aml_asio_close(asio_, drain));
    if (running && SUCCEEDED(hr)) {
        const auto a = AsioStats();
        if (a.state == AML_ASIO_CLOSED && !a.stop_result && !a.dispose_result && !a.remaining_refs)
            handoff::Schedule(asioDriver_);
    }
    return hr;
}

HRESULT PlaybackSink::DrainAndClose() noexcept {
    outputVisualizer.Break();
    return UsesAsio() ? CloseAsio(true) : wasapi_.DrainAndClose();
}

HRESULT PlaybackSink::Close() noexcept {
    outputVisualizer.Break();
    if (UsesAsio()) return CloseAsio(false);
    wasapi_.Close();
    return wasapi_.Stats().lastError;
}

void PlaybackSink::SetResumeBlocked(bool blocked) noexcept {
    if (UsesAsio()) aml_asio_set_blocked(asio_, blocked);
    else wasapi_.SetResumeBlocked(blocked);
}

AmlAsioStats PlaybackSink::AsioStats() const noexcept {
    AmlAsioStats stats{};
    aml_asio_stats(asio_, &stats);
    return stats;
}

WasapiSinkState PlaybackSink::State() const noexcept {
    static_assert(static_cast<unsigned>(WasapiSinkState::Closed) == AML_ASIO_CLOSED &&
                  static_cast<unsigned>(WasapiSinkState::Open) == AML_ASIO_OPEN &&
                  static_cast<unsigned>(WasapiSinkState::Running) == AML_ASIO_RUNNING &&
                  static_cast<unsigned>(WasapiSinkState::Faulted) == AML_ASIO_FAULTED);
    return UsesAsio() ? static_cast<WasapiSinkState>(AsioStats().state) : wasapi_.State();
}

WasapiSinkStats PlaybackSink::Stats() const noexcept {
    if (!UsesAsio()) return wasapi_.Stats();
    const auto a = AsioStats();
    WasapiSinkStats s{};
    s.submittedFrames = a.submitted_frames;
    s.submittedQpc = a.submitted_qpc;
    s.submittedBuffers = a.submitted_buffers;
    s.controlledSilenceFrames = a.silence_frames;
    s.sourceWaits = a.source_waits;
    s.asioWaitRecovered = a.wait_recovered == 1 && !a.waiting && !a.reopen;
    s.clientStarts = a.client_starts;
    s.underruns = a.underruns;
    s.drainElapsedMs = a.drain_ms;
    s.endOfStreamSubmitted = a.eos != 0;
    s.endOfStreamComplete = a.complete != 0;
    s.endpointPeriodFrames = a.period_frames;
    s.outputLatencyFrames = a.output_latency_frames;
    s.asioStop = a.stop_result;
    s.asioDispose = a.dispose_result;
    s.asioReferences = a.remaining_refs;
    s.lastError = a.last_error;
    return s;
}

} // namespace ammod::audio_v2
