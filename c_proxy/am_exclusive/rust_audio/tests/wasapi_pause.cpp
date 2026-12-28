// This file exercises the real endpoint state machine against fake Windows
// interfaces. COM activation and MMCSS calls are replaced at compile time.
#include "../../src/audio_v2/WasapiExclusiveSink.h"
#include "../../src/audio_v2/NativeRenderGateProxy.h"
#include "../../src/AudioErrors.h"
#include <functiondiscoverykeys_devpkey.h>
#include <wrl/client.h>
#include <avrt.h>
#include <cassert>
#include <cstdio>

using namespace ammod::audio_v2;
namespace {
constexpr UINT32 kTestFrames = 48;
struct Endpoint final : IMMDeviceEnumerator, IMMDevice, IAudioClient, IAudioRenderClient,
                        IAudioClock, IMMDeviceCollection, IPropertyStore {
    std::atomic<unsigned> refs{}, writes{}, starts{}, stops{}, resets{}, polls{};
    std::atomic<UINT64> position{};
    HANDLE event{};
    alignas(4) BYTE storage[kTestFrames * 2 * 4]{};
    unsigned inits{}, leases{};
    HRESULT initResult{}, clockResult{}, stopResult{}, releaseResult{};
    bool checkBuffer{};
    bool align{};
    bool handoff{}, frozen{}, restoring{};
    UINT matches{1};
    unsigned sharedProbes{}, recoveries{};
    ULONGLONG startTick{};

    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID, void**) override { return E_NOINTERFACE; }
    ULONG STDMETHODCALLTYPE AddRef() override { return ++refs; }
    ULONG STDMETHODCALLTYPE Release() override { assert(refs); return --refs; }
    HRESULT STDMETHODCALLTYPE EnumAudioEndpoints(EDataFlow flow, DWORD states, IMMDeviceCollection** out) override {
        assert(handoff && flow == eRender && states == DEVICE_STATE_ACTIVE);
        *out = this;
        AddRef();
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE GetCount(UINT* count) override { *count = matches; return S_OK; }
    HRESULT STDMETHODCALLTYPE Item(UINT i, IMMDevice** out) override {
        assert(i < matches);
        return GetDevice(nullptr, out);
    }
    HRESULT STDMETHODCALLTYPE GetCount(DWORD*) override { return E_NOTIMPL; }
    HRESULT STDMETHODCALLTYPE GetAt(DWORD, PROPERTYKEY*) override { return E_NOTIMPL; }
    HRESULT STDMETHODCALLTYPE SetValue(REFPROPERTYKEY, REFPROPVARIANT) override { return E_NOTIMPL; }
    HRESULT STDMETHODCALLTYPE Commit() override { return E_NOTIMPL; }
    HRESULT STDMETHODCALLTYPE GetValue(REFPROPERTYKEY key, PROPVARIANT* out) override {
        assert(IsEqualPropertyKey(key, PKEY_DeviceInterface_FriendlyName));
        out->vt = VT_LPWSTR;
        return GetId(&out->pwszVal);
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
        assert(IsEqualIID(iid, __uuidof(IAudioClient)) && NativeProxyBypassed());
        *out = static_cast<IAudioClient*>(this);
        AddRef();
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE OpenPropertyStore(DWORD mode, IPropertyStore** out) override {
        assert(handoff && mode == STGM_READ);
        *out = this;
        AddRef();
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE GetId(LPWSTR* out) override {
        constexpr wchar_t name[] = L"12- Synthetic DAC";
        *out = static_cast<LPWSTR>(CoTaskMemAlloc(sizeof(name)));
        assert(*out);
        std::memcpy(*out, name, sizeof(name));
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE GetState(DWORD*) override { return E_NOTIMPL; }

    HRESULT STDMETHODCALLTYPE Initialize(AUDCLNT_SHAREMODE mode, DWORD flags, REFERENCE_TIME a,
                                         REFERENCE_TIME b, const WAVEFORMATEX* w, LPCGUID) override {
        ++inits;
        if (handoff) {
            assert(w->nSamplesPerSec == 48000 && w->nChannels == 2);
            restoring = mode == AUDCLNT_SHAREMODE_EXCLUSIVE;
            if (restoring) {
                assert(!flags && a == b && a == 200000);
                ++recoveries;
            } else {
                assert(flags == AUDCLNT_STREAMFLAGS_NOPERSIST && !b);
                ++sharedProbes;
            }
            return initResult;
        }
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
    HRESULT STDMETHODCALLTYPE GetCurrentPadding(UINT32* out) override {
        *out = frozen && !restoring ? kTestFrames : 0;
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE IsFormatSupported(AUDCLNT_SHAREMODE mode, const WAVEFORMATEX* w,
                                                WAVEFORMATEX** closest) override {
        assert(mode == AUDCLNT_SHAREMODE_EXCLUSIVE && closest == nullptr);
        if (handoff && w->wBitsPerSample != 32) return AUDCLNT_E_UNSUPPORTED_FORMAT;
        assert(w->wBitsPerSample == 32);
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE GetMixFormat(WAVEFORMATEX** out) override {
        if (!handoff) return E_NOTIMPL;
        *out = static_cast<WAVEFORMATEX*>(CoTaskMemAlloc(sizeof(WAVEFORMATEX)));
        assert(*out);
        **out = {WAVE_FORMAT_IEEE_FLOAT, 2, 48000, 384000, 8, 32, 0};
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE GetDevicePeriod(REFERENCE_TIME*, REFERENCE_TIME*) override {
        return E_NOTIMPL;
    }
    HRESULT STDMETHODCALLTYPE Start() override { startTick = GetTickCount64(); ++starts; return S_OK; }
    HRESULT STDMETHODCALLTYPE Stop() override {
        if (restoring) frozen = false;
        ++stops;
        return stopResult;
    }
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
    HRESULT STDMETHODCALLTYPE ReleaseBuffer(UINT32 n, DWORD flags) override {
        assert(n == kTestFrames);
        if (handoff) {
            assert(flags == AUDCLNT_BUFFERFLAGS_SILENT);
            for (auto byte : storage) assert(!byte);
            std::memset(storage, 0xcc, sizeof(storage));
        }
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
        *p = handoff ? (frozen ? 0 : (GetTickCount64() - startTick) * 48) : position.load();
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

constexpr wchar_t mockClsid[] = L"{01010101-0101-0101-0101-010101010101}";
LSTATUS OpenRegistry(HKEY root, LPCWSTR key, DWORD, REGSAM flags, PHKEY out) {
    assert(root == HKEY_LOCAL_MACHINE && !wcscmp(key, L"SOFTWARE\\ASIO"));
    assert(flags == (KEY_READ | KEY_WOW64_64KEY));
    *out = root;
    return ERROR_SUCCESS;
}
LSTATUS NextDriver(HKEY, DWORD i, LPWSTR key, LPDWORD length, void*, void*, void*, void*) {
    if (i) return ERROR_NO_MORE_ITEMS;
    wcscpy_s(key, *length, L"fake");
    return ERROR_SUCCESS;
}
LSTATUS DriverProperty(HKEY, LPCWSTR, LPCWSTR value, DWORD, void*, LPVOID out, LPDWORD length) {
    const auto text = !wcscmp(value, L"CLSID") ? mockClsid : L"Synthetic DAC";
    wcscpy_s(static_cast<wchar_t*>(out), *length / sizeof(wchar_t), text);
    *length = static_cast<DWORD>((wcslen(text) + 1) * sizeof(wchar_t));
    return ERROR_SUCCESS;
}
LSTATUS CloseRegistry(HKEY) { return ERROR_SUCCESS; }
}

#define CoCreateInstance FakeCoCreateInstance
#define CoIncrementMTAUsage FakeLease
#define CoDecrementMTAUsage FakeRelease
#define CoInitializeEx FakeInit
#define CoUninitialize FakeUninit
#define AvSetMmThreadCharacteristicsW FakeMmcss
#include "../../src/audio_v2/WasapiExclusiveSink.cpp"
#define RegOpenKeyExW OpenRegistry
#define RegEnumKeyExW NextDriver
#define RegGetValueW DriverProperty
#define RegCloseKey CloseRegistry
#include "../../src/audio_v2/SharedRenderRecovery.cpp"
#undef RegOpenKeyExW
#undef RegEnumKeyExW
#undef RegGetValueW
#undef RegCloseKey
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
void TestSharedHandoff() {
    using namespace ammod::handoff;
    assert(DeviceName(L"12- Synthetic DAC") == L"Synthetic DAC");
    assert(DeviceName(L"X- Synthetic DAC") != L"Synthetic DAC");
    assert(DeviceName(L"Synthetic DAC 2") != L"Synthetic DAC");
    const Sample flat{Progress::Stalled, S_OK, 44100, 26, 0, 400, 0, 352800};
    const Sample moving{Progress::Moving, S_OK, 44100, 10, 8, 130, 45864, 352800};
    assert(Classify(flat) == Progress::Stalled && Classify(moving) == Progress::Moving);
    for (unsigned i = 0; i < 6; ++i) {
        auto sample = flat;
        if (i == 0) ++sample.refills;
        if (i == 1) ++sample.ticks;
        if (i == 2) sample.observations = 10;
        if (i == 3) sample.elapsed = 200;
        if (i == 4) sample.elapsed = 2000;
        if (i == 5) sample.error = AUDCLNT_E_DEVICE_INVALIDATED;
        assert(Classify(sample) == Progress::Unknown);
    }
    endpoint.handoff = true;
    endpoint.stopResult = S_OK;
    GUID driver{};
    assert(SUCCEEDED(CLSIDFromString(mockClsid, &driver)));
    const auto log = [](const std::wstring&) {};
    std::atomic<std::uint64_t> generation{1};
    Ticket ticket{generation, 1};
    const auto trace = [&](Sample second, HRESULT recover, Sample verify,
                           unsigned attempts, Outcome expected) {
        const Sample samples[] = {flat, second, verify};
        unsigned reads{}, restores{};
        const auto result = Check(ticket, [&] {
            assert(reads < 3);
            return samples[reads++];
        }, [&](unsigned rate) {
            assert(rate == 44100 && reads == 2);
            ++restores;
            return recover;
        });
        assert(result == expected && restores == attempts);
    };
    auto changed = flat;
    changed.rate = 48000;
    trace(moving, S_OK, {}, 0, Outcome::Healthy);
    trace(changed, S_OK, {}, 0, Outcome::Unverified);
    trace({}, S_OK, {}, 0, Outcome::Unverified);
    trace(flat, S_OK, moving, 1, Outcome::Recovered);
    trace(flat, S_OK, flat, 1, Outcome::RecoveryFailed);
    trace(flat, AUDCLNT_E_DEVICE_IN_USE, moving, 1, Outcome::RecoveryFailed);
    {
        ScopedNativeProxyBypass bypass;
        endpoint.matches = 2;
        assert(ammod::handoff::Run(driver, ticket, log) == Outcome::Unverified);
        assert(!endpoint.refs && !endpoint.sharedProbes && !endpoint.recoveries);
        endpoint.matches = 1;
        endpoint.initResult = AUDCLNT_E_DEVICE_IN_USE;
        assert(ammod::handoff::Run(driver, ticket, log) == Outcome::Unverified);
        assert(!endpoint.refs && endpoint.sharedProbes == 1 && !endpoint.recoveries);
        endpoint.initResult = S_OK;
        assert(ammod::handoff::Run(driver, ticket, log) == Outcome::Healthy);
        assert(!endpoint.refs && endpoint.sharedProbes == 2 && !endpoint.recoveries);
        endpoint.frozen = true;
        assert(ammod::handoff::Run(driver, ticket, log) == Outcome::Recovered);
        assert(!endpoint.refs && endpoint.sharedProbes == 5 && endpoint.recoveries == 1);
        assert(!endpoint.frozen);
    }
    assert(!NativeProxyBypassed());
    // Opening again during the seek quiet window cancels the pending job.
    // If a probe has started, wait for the synchronous caller's next retry.
    SetLogger(log);
    Schedule(driver);
    assert(BeforeOpen());
    const auto waitFor = [](auto done) {
        const auto start = GetTickCount64();
        while (!done()) {
            assert(GetTickCount64() - start < 3000);
            Sleep(1);
        }
    };
    const auto idle = [] {
        AcquireSRWLockShared(&queue.lock);
        const auto stopped = !queue.running;
        ReleaseSRWLockShared(&queue.lock);
        return stopped;
    };
    waitFor(idle);
    assert(endpoint.sharedProbes == 5);
    endpoint.frozen = true;
    const auto before = endpoint.starts.load();
    Schedule(driver);
    waitFor([&] { return endpoint.starts > before; });
    assert(!BeforeOpen());
    waitFor(idle);
    assert(BeforeOpen() && !endpoint.refs && endpoint.sharedProbes == 6);
    assert(endpoint.recoveries == 1 && endpoint.frozen);

    // A 311 ms drag and a late graph start used to cross the original
    // 700 ms deadline. The new sink gets first claim without a shared open.
    const auto starts = endpoint.starts.load();
    Schedule(driver);
    assert(SetWindow(Window::Seeking));
    Sleep(311);
    assert(SetWindow(Window::Switching));
    Sleep(60);
    assert(SetWindow(Window::Switching));
    Sleep(510);
    assert(BeforeOpen());
    waitFor(idle);
    assert(endpoint.starts == starts && endpoint.sharedProbes == 6 && !endpoint.refs);

    // Real pause during a drag. No running ASIO sink is left to close.
    // Reuse the same pending job, including the stalled-clock repair.
    Schedule(driver);
    assert(SetWindow(Window::Seeking));
    Sleep(810);
    assert(endpoint.starts == starts);
    assert(SetWindow(Window::Released));
    waitFor(idle);
    assert(endpoint.sharedProbes == 9 && endpoint.recoveries == 2 && !endpoint.frozen && !endpoint.refs);

    // The user resumed and paused again while a shared call was in flight.
    // Cancellation must leave the pending job available for the pause.
    endpoint.frozen = true;
    const auto active = endpoint.starts.load();
    Schedule(driver);
    waitFor([&] { return endpoint.starts > active; });
    assert(!SetWindow(Window::Switching));
    (void)SetWindow(Window::Released);
    waitFor(idle);
    assert(endpoint.sharedProbes == 13 && endpoint.recoveries == 3 && !endpoint.frozen && !endpoint.refs);
}
} // namespace

int main() {
    Run();
    TestSharedHandoff();
    std::puts("PASS: shared clock, exact device match, contention, silent recovery and cancellation");
    std::puts("PASS: WASAPI exclusive busy, alignment, paused tail, starvation, EOS, stall, invalidation");
}
