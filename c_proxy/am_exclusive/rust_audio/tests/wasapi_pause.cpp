// This file exercises the real endpoint state machine against fake Windows
// interfaces. COM activation and MMCSS calls are replaced at compile time.
#include "../../src/audio_v2/WasapiExclusiveSink.h"
#include "../../src/audio_v2/NativeRenderGateProxy.h"
#include "../../src/AudioErrors.h"
#include <avrt.h>
#include <cassert>
#include <cstdio>

using namespace ammod::audio_v2;
namespace {
constexpr UINT32 kTestFrames = 48;
struct Endpoint final : IMMDeviceEnumerator, IMMDevice, IAudioClient, IAudioRenderClient, IAudioClock {
    std::atomic<unsigned> refs{}, writes{}, starts{}, stops{}, resets{}, polls{};
    std::atomic<UINT64> position{};
    HANDLE event{};
    alignas(4) BYTE storage[kTestFrames * 2 * 4]{};
    unsigned inits{}, leases{};
    HRESULT initResult{}, clockResult{}, stopResult{}, releaseResult{};
    bool checkBuffer{};
    bool align{};

    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID, void**) override { return E_NOINTERFACE; }
    ULONG STDMETHODCALLTYPE AddRef() override { return ++refs; }
    ULONG STDMETHODCALLTYPE Release() override { assert(refs); return --refs; }
    HRESULT STDMETHODCALLTYPE EnumAudioEndpoints(EDataFlow, DWORD, IMMDeviceCollection**) override {
        return E_NOTIMPL;
    }
    HRESULT STDMETHODCALLTYPE GetDefaultAudioEndpoint(EDataFlow, ERole, IMMDevice** out) override {
        *out = this;
        AddRef();
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE GetDevice(LPCWSTR, IMMDevice** out) override {
        return GetDefaultAudioEndpoint(eRender, eConsole, out);
    }
    HRESULT STDMETHODCALLTYPE RegisterEndpointNotificationCallback(IMMNotificationClient*) override {
        return E_NOTIMPL;
    }
    HRESULT STDMETHODCALLTYPE UnregisterEndpointNotificationCallback(IMMNotificationClient*) override {
        return E_NOTIMPL;
    }
    HRESULT STDMETHODCALLTYPE Activate(REFIID iid, DWORD, PROPVARIANT*, void** out) override {
        assert(IsEqualIID(iid, __uuidof(IAudioClient)));
        *out = static_cast<IAudioClient*>(this);
        AddRef();
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE OpenPropertyStore(DWORD, IPropertyStore**) override { return E_NOTIMPL; }
    HRESULT STDMETHODCALLTYPE GetId(LPWSTR*) override { return E_NOTIMPL; }
    HRESULT STDMETHODCALLTYPE GetState(DWORD*) override { return E_NOTIMPL; }

    HRESULT STDMETHODCALLTYPE Initialize(AUDCLNT_SHAREMODE mode, DWORD flags, REFERENCE_TIME a,
                                         REFERENCE_TIME b, const WAVEFORMATEX* w, LPCGUID) override {
        ++inits;
        assert(mode == AUDCLNT_SHAREMODE_EXCLUSIVE && (flags & AUDCLNT_STREAMFLAGS_EVENTCALLBACK));
        assert(a == b && w->nSamplesPerSec == 48000 && w->nChannels == 2);
        if (align) {
            align = false;
            return AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED;
        }
        return initResult;
    }
    HRESULT STDMETHODCALLTYPE GetBufferSize(UINT32* n) override { *n = kTestFrames; return S_OK; }
    HRESULT STDMETHODCALLTYPE GetStreamLatency(REFERENCE_TIME* latency) override {
        *latency = 10000;
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE GetCurrentPadding(UINT32* out) override { *out = 0; return S_OK; }
    HRESULT STDMETHODCALLTYPE IsFormatSupported(AUDCLNT_SHAREMODE mode, const WAVEFORMATEX* w,
                                                WAVEFORMATEX** closest) override {
        assert(mode == AUDCLNT_SHAREMODE_EXCLUSIVE && closest == nullptr && w->wBitsPerSample == 32);
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE GetMixFormat(WAVEFORMATEX**) override { return E_NOTIMPL; }
    HRESULT STDMETHODCALLTYPE GetDevicePeriod(REFERENCE_TIME*, REFERENCE_TIME*) override {
        return E_NOTIMPL;
    }
    HRESULT STDMETHODCALLTYPE Start() override { ++starts; return S_OK; }
    HRESULT STDMETHODCALLTYPE Stop() override { ++stops; return stopResult; }
    HRESULT STDMETHODCALLTYPE Reset() override { ++resets; return S_OK; }
    HRESULT STDMETHODCALLTYPE SetEventHandle(HANDLE h) override { event = h; return S_OK; }
    HRESULT STDMETHODCALLTYPE GetService(REFIID iid, void** out) override {
        if (IsEqualIID(iid, __uuidof(IAudioRenderClient))) *out = static_cast<IAudioRenderClient*>(this);
        else if (IsEqualIID(iid, __uuidof(IAudioClock))) *out = static_cast<IAudioClock*>(this);
        else return E_NOINTERFACE;
        AddRef();
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE GetBuffer(UINT32 n, BYTE** out) override {
        assert(n == kTestFrames);
        *out = storage;
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE ReleaseBuffer(UINT32 n, DWORD) override {
        assert(n == kTestFrames);
        if (checkBuffer) {
            for (auto i = 0u; i < n * 2; ++i)
                assert(reinterpret_cast<const std::int32_t*>(storage)[i] == 0x12345600);
            // A driver may immediately reuse the memory, even on success.
            std::memset(storage, 0xcc, sizeof(storage));
        }
        ++writes;
        return releaseResult;
    }
    HRESULT STDMETHODCALLTYPE GetFrequency(UINT64* f) override { *f = 48000; return S_OK; }
    HRESULT STDMETHODCALLTYPE GetPosition(UINT64* p, UINT64*) override {
        ++polls;
        *p = position.load();
        return clockResult;
    }
    HRESULT STDMETHODCALLTYPE GetCharacteristics(DWORD*) override { return E_NOTIMPL; }
} endpoint;

HRESULT FakeCoCreateInstance(REFCLSID, LPUNKNOWN, DWORD, REFIID iid, void** out) {
    assert(IsEqualIID(iid, __uuidof(IMMDeviceEnumerator)));
    *out = static_cast<IMMDeviceEnumerator*>(&endpoint);
    endpoint.AddRef();
    return S_OK;
}
HRESULT FakeLease(CO_MTA_USAGE_COOKIE* cookie) {
    ++endpoint.leases;
    *cookie = reinterpret_cast<CO_MTA_USAGE_COOKIE>(&endpoint);
    return S_OK;
}
HRESULT FakeRelease(CO_MTA_USAGE_COOKIE cookie) {
    assert(cookie == reinterpret_cast<CO_MTA_USAGE_COOKIE>(&endpoint) && endpoint.leases == 1);
    --endpoint.leases;
    return S_OK;
}
HRESULT FakeInit(void*, DWORD) { return S_OK; }
void FakeUninit() {}
HANDLE FakeMmcss(LPCWSTR, DWORD*) { return nullptr; }
}

#define CoCreateInstance FakeCoCreateInstance
#define CoIncrementMTAUsage FakeLease
#define CoDecrementMTAUsage FakeRelease
#define CoInitializeEx FakeInit
#define CoUninitialize FakeUninit
#define AvSetMmThreadCharacteristicsW FakeMmcss
#include "../../src/audio_v2/WasapiExclusiveSink.cpp"
#undef CoCreateInstance
#undef CoIncrementMTAUsage
#undef CoDecrementMTAUsage
#undef CoInitializeEx
#undef CoUninitialize
#undef AvSetMmThreadCharacteristicsW

namespace {
struct Source final : IIntegerPcmSource {
    bool tail{};
    std::atomic<unsigned> reads{};
    HRESULT Prepare(std::uint32_t) noexcept override {
        return reads.load() == 0 ? S_OK : kAudioSourceWouldBlock;
    }
    HRESULT Fill(std::int32_t* pcm, std::uint32_t count, std::uint32_t& n, bool& end) noexcept override {
        ++reads;
        assert(count == kTestFrames);
        n = tail ? count / 2 : count;
        end = tail;
        for (unsigned i = 0; i != n * 2; ++i) pcm[i] = 0x12345600;
        return S_OK;
    }
};
void AssertReleased(WasapiExclusiveSink& sink) {
    assert(!endpoint.refs && !endpoint.leases);
    assert(sink.State() == WasapiSinkState::Closed);
}

void CheckVisualizer(WasapiSinkConfig config) {
    constexpr auto prefix = 2048u - kTestFrames;
    std::array<std::int32_t, prefix * 2> prior{};
    std::uint8_t features[1600]{};
    const auto inspect = [](const std::int32_t* lr, std::uint32_t frames, std::uint32_t rate,
                            std::uint8_t*, std::uint32_t) {
        assert(frames == 2048 && rate == 48000);
        for (auto i = 0u; i < frames * 2; ++i)
            assert(lr[i] == (i < prefix * 2 ? 0 : 0x12345600));
        return 1;
    };
    endpoint.checkBuffer = true;
    for (auto result : {S_OK, E_FAIL}) {
        WasapiExclusiveSink sink;
        Source source;
        endpoint.releaseResult = result;
        endpoint.position = 0;
        assert(sink.Open(config) == S_OK);
        outputVisualizer.Subscribe(true);
        auto ticket = outputVisualizer.Ticket();
        outputVisualizer.Finish(outputVisualizer.Stage(ticket, prior.data(), prefix), true);
        assert(sink.Start(source) == result);
        assert(source.reads == 1);
        assert(outputVisualizer.AnalyzeLatest(outputVisualizer.Ticket(), 48000, inspect,
               features, sizeof(features)) == SUCCEEDED(result));
        outputVisualizer.Subscribe(false);
        sink.Close();
        AssertReleased(sink);
    }
    endpoint.checkBuffer = false;
    endpoint.releaseResult = S_OK;
}

void Run() {
    WasapiSinkConfig config{};
    config.format = {48000, 2, 24, 32};
    config.periodFrames = kTestFrames;
    WasapiExclusiveSink sink;
    const HANDLE borrowed = CreateEventW(nullptr, FALSE, FALSE, nullptr);
    assert(borrowed);
    config.sourceReadyEvent = borrowed;
    endpoint.initResult = AUDCLNT_E_DEVICE_IN_USE;
    assert(sink.Open(config) == AUDCLNT_E_DEVICE_IN_USE);
    sink.SetResumeBlocked(false);
    assert(WaitForSingleObject(borrowed, 0) == WAIT_TIMEOUT);
    AssertReleased(sink);
    endpoint.initResult = S_OK;
    endpoint.align = true;
    assert(sink.Open(config) == S_OK && endpoint.inits == 3);
    assert(sink.Stats().endpointPeriodFrames == kTestFrames &&
           sink.Stats().outputLatencyFrames == kTestFrames);
    Source source;
    assert(sink.Start(source) == S_OK);
    assert(source.reads == 1 && endpoint.writes == 1 && endpoint.starts == 1);
    assert(!sink.Stats().startsBeforeFirstBuffer);
    endpoint.position = kTestFrames;
    assert(sink.DrainAndClose() == S_OK && !sink.EndOfStreamComplete());
    sink.SetResumeBlocked(false);
    assert(WaitForSingleObject(borrowed, 0) == WAIT_TIMEOUT);
    config.sourceReadyEvent = nullptr;
    CloseHandle(borrowed);
    AssertReleased(sink);
    assert(endpoint.polls && endpoint.stops == 1 && endpoint.resets == 1);

    endpoint.position = 0;
    source.reads = 0;
    assert(sink.Open(config) == S_OK && sink.Start(source) == S_OK);
    SetEvent(endpoint.event);
    for (unsigned i = 0; i < 500 && endpoint.stops < 2; ++i) Sleep(1);
    assert(sink.WaitingForSource() && endpoint.stops == 2);
    endpoint.position = kTestFrames;
    assert(sink.DrainAndClose() == S_OK && source.reads == 1);
    AssertReleased(sink);

    source.reads = 0;
    source.tail = true;
    endpoint.position = 0;
    assert(sink.Open(config) == S_OK && sink.Start(source) == S_OK);
    assert(sink.EndOfStreamSubmitted() && !sink.EndOfStreamComplete());
    endpoint.position = kTestFrames;
    assert(sink.DrainAndClose() == S_OK && sink.EndOfStreamComplete());
    AssertReleased(sink);

    source.reads = 0;
    source.tail = false;
    endpoint.position = 0;
    assert(sink.Open(config) == S_OK && sink.Start(source) == S_OK);
    assert(sink.DrainAndClose() == ammod::audio::kEndpointDrainTimeout);
    assert(!sink.EndOfStreamComplete() && source.reads == 1);
    AssertReleased(sink);

    source.reads = 0;
    endpoint.clockResult = AUDCLNT_E_DEVICE_INVALIDATED;
    assert(sink.Open(config) == S_OK && sink.Start(source) == S_OK);
    assert(sink.DrainAndClose() == AUDCLNT_E_DEVICE_INVALIDATED);
    AssertReleased(sink);

    endpoint.clockResult = S_OK;
    source.reads = 0;
    config.sourceReadyEvent = CreateEventW(nullptr, FALSE, FALSE, nullptr);
    assert(config.sourceReadyEvent && sink.Open(config) == S_OK && sink.Start(source) == S_OK);
    const auto start = GetTickCount64();
    while (sink.State() == WasapiSinkState::Running && GetTickCount64() - start < 5000)
        Sleep(10);
    assert(sink.State() == WasapiSinkState::Faulted && sink.Stats().underruns == 1);
    assert(sink.Stats().lastError == HRESULT_FROM_WIN32(ERROR_TIMEOUT));
    sink.Close();
    CloseHandle(config.sourceReadyEvent);
    AssertReleased(sink);

    config.sourceReadyEvent = nullptr;
    CheckVisualizer(config);
    source.reads = 0;
    endpoint.stopResult = E_FAIL;
    assert(sink.Open(config) == S_OK && sink.Start(source) == S_OK);
    sink.Close();
    assert(sink.ReleaseError() == ammod::audio::kEndpointStopFailed);
    assert(sink.Stats().lastError == E_FAIL);
    assert(sink.Open(config) == ammod::audio::kEndpointStopFailed);
    AssertReleased(sink);
}
} // namespace

int main() {
    Run();
    std::puts("PASS: WASAPI exclusive busy, alignment, paused tail, starvation, EOS, stall, invalidation");
}
