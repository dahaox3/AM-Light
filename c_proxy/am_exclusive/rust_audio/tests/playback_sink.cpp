// Synthetic host integration. Build separately as documented in README.md.
// Both the registry and the two endpoints are replaced in this translation unit.
#include "../../src/audio_v2/AudioCoreCoordinator.h"
#include "../../src/audio_v2/AudioCoreRuntime.h"
#include "../../src/IpcProtocol.h"
#include <cassert>
#include <cstdio>
#include <thread>
#include <objbase.h>
#include <winreg.h>

using namespace ammod::audio_v2;
namespace {
constexpr wchar_t fakeId[] = L"{01010101-0101-0101-0101-010101010101}";
constexpr wchar_t device[] = L"asio:{01010101-0101-0101-0101-010101010101}";
GUID fakeDriver{};
bool installed = true;
unsigned registryReads{}, registryCloses{};
LSTATUS OpenRoot(HKEY root, LPCWSTR key, DWORD, REGSAM access, PHKEY result) {
    assert(root == HKEY_LOCAL_MACHINE && wcscmp(key, L"SOFTWARE\\ASIO") == 0);
    assert((access & KEY_WOW64_64KEY) != 0);
    ++registryReads;
    *result = HKEY_LOCAL_MACHINE;
    return ERROR_SUCCESS;
}
LSTATUS EnumChild(HKEY, DWORD i, LPWSTR name, LPDWORD length, void*, void*, void*, void*) {
    if (i != 0 || !installed) return ERROR_NO_MORE_ITEMS;
    wcscpy_s(name, *length, L"Mock");
    return ERROR_SUCCESS;
}
LSTATUS ReadId(HKEY, LPCWSTR key, LPCWSTR value, DWORD flags, void*, LPVOID data, LPDWORD length) {
    assert(wcscmp(key, L"Mock") == 0 && wcscmp(value, L"CLSID") == 0);
    assert(flags == (RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY));
    assert(*length >= sizeof(fakeId));
    memcpy(data, fakeId, sizeof(fakeId));
    *length = sizeof(fakeId);
    return ERROR_SUCCESS;
}
LSTATUS CloseRoot(HKEY) { ++registryCloses; return ERROR_SUCCESS; }
}

#define RegOpenKeyExW OpenRoot
#define RegEnumKeyExW EnumChild
#define RegGetValueW ReadId
#define RegCloseKey CloseRoot
#include "../../src/audio_v2/PlaybackSink.cpp"
#undef RegOpenKeyExW
#undef RegEnumKeyExW
#undef RegGetValueW
#undef RegCloseKey

struct AmlAsio {
    AmlAsioStats stats{};
    AmlAsioRead read{};
    void* ctx{};
    AmlAsioFormat format{48000, 24, 32, 0, 4, 7};
    HRESULT open{}, start{}, close{};
    unsigned opens{}, drains{}, closes{};
    ULONGLONG openedAt{};
    std::atomic<bool>* cancelDuringOpen{};
    bool blocked{};
};

static AmlAsio mock;
static std::atomic<bool> mockEos{};
static std::atomic<std::uint64_t> mockSubmitted{}, mockSilence{};
static unsigned wasapiOpens{};
extern "C" {
AmlAsio* aml_asio_create() { return &mock; }
void aml_asio_destroy(AmlAsio* p) { assert(p == &mock && p->stats.state == AML_ASIO_CLOSED); }
int32_t aml_asio_open(AmlAsio* p, const GUID* selected, uint32_t, uint32_t, uint32_t, AmlAsioFormat* out) {
    assert(IsEqualGUID(*selected, fakeDriver));
    assert(p->stats.state == AML_ASIO_CLOSED);
    p->openedAt = GetTickCount64();
    ++p->opens;
    p->stats = {};
    mockSubmitted.store(0);
    mockSilence.store(0);
    if (FAILED(p->open)) return p->open;
    p->stats.state = AML_ASIO_OPEN;
    p->stats.period_frames = p->format.period_frames;
    p->stats.output_latency_frames = p->format.output_latency_frames;
    *out = p->format;
    if (p->cancelDuringOpen) p->cancelDuringOpen->store(true);
    return S_OK;
}
int32_t aml_asio_start(AmlAsio* p, void* ctx, AmlAsioRead read) {
    assert(p->stats.state == AML_ASIO_OPEN);
    if (FAILED(p->start)) return p->start;
    p->stats.state = AML_ASIO_RUNNING;
    ++p->stats.client_starts;
    p->read = read;
    p->ctx = ctx;
    return S_OK;
}
void aml_asio_set_blocked(AmlAsio* p, uint32_t blocked) { p->blocked = blocked != 0; }
void aml_asio_stats(const AmlAsio* p, AmlAsioStats* out) {
    *out = p->stats;
    out->submitted_frames = mockSubmitted.load();
    out->silence_frames = mockSilence.load();
    if (mockEos.load()) out->complete = out->eos = 1;
}
int32_t aml_asio_close(AmlAsio* p, uint32_t drain) {
    if (p->stats.state == AML_ASIO_CLOSED) return S_OK;
    if (drain) ++p->drains;
    ++p->closes;
    p->read = nullptr;
    p->ctx = nullptr;
    p->stats.state = AML_ASIO_CLOSED;
    return p->close;
}
}

namespace ammod::audio_v2 {
WasapiExclusiveSink::~WasapiExclusiveSink() = default;
HRESULT WasapiExclusiveSink::Open(const WasapiSinkConfig& config) noexcept {
    assert(!IsAsioDriver(config.asioDriver));
    ++wasapiOpens;
    config_ = config;
    state_ = WasapiSinkState::Open;
    return S_OK;
}
HRESULT WasapiExclusiveSink::Start(IIntegerPcmSource&) noexcept {
    state_ = WasapiSinkState::Running;
    return S_OK;
}
HRESULT WasapiExclusiveSink::DrainAndClose() noexcept { Close(); return S_OK; }
void WasapiExclusiveSink::Close() noexcept { state_ = WasapiSinkState::Closed; }
void WasapiExclusiveSink::SetResumeBlocked(bool) noexcept {}
WasapiSinkStats WasapiExclusiveSink::Stats() const noexcept { return {}; }
}

namespace {
void TestProtocol() {
    using namespace ammod::ipc;
    static_assert(sizeof(Message) == 1680 && kProtocolMinor == 4);
    static_assert(static_cast<unsigned>(ErrorCategory::EndpointReleaseFailed) == 26);
    Message ack{};
    ack.type = MessageType::HelloAck;
    ack.role = Role::Broker;
    assert(!IsAudioBrokerMessage(ack, false));
    wcscpy_s(ack.detail, kAudioContract);
    assert(IsAudioBrokerMessage(ack, false) && !IsAudioBrokerMessage(ack, true));
    ack.type = MessageType::StatusChanged;
    assert(IsAudioBrokerMessage(ack, true) && !IsAudioBrokerMessage(ack, false));
    ack.minor = 3;
    assert(!IsAudioBrokerMessage(ack, true));
    ack.minor = 4;
    ack.role = Role::Ui;
    assert(!IsAudioBrokerMessage(ack, true));
    ack.role = Role::Broker;
    ack.detail[kDetailChars - 1] = L'x';
    assert(!IsAudioBrokerMessage(ack, true));
    assert(CategorizeAudioError(ammod::audio::kEndpointStopFailed) == ErrorCategory::EndpointReleaseFailed);
    assert(CategorizeAudioError(ammod::audio::kEndpointDisposeFailed) == ErrorCategory::EndpointReleaseFailed);
    assert(CategorizeAudioError(AUDCLNT_E_DEVICE_IN_USE) == ErrorCategory::DeviceInUse);
    assert(CategorizeAudioError(REGDB_E_CLASSNOTREG) == ErrorCategory::EndpointUnavailable);
}

void TestRoutes() {
    GUID selected{};
    assert(PlaybackSink::ResolveRoute({}, selected) == S_OK && !IsAsioDriver(selected));
    for (const auto* invalid : {L"asio:", L"asio:Prog.ID", L"ASIO:{01010101-0101-0101-0101-010101010101}",
            L"asio:{01010101-0101-0101-0101-010101010101}x", L"asio:{01010101-0101-0101-0101-01010101010Z}",
            L"asio:{00000000-0000-0000-0000-000000000000}", L"{01010101-0101-0101-0101-010101010101}"}) {
        assert(PlaybackSink::ResolveRoute(invalid, selected) == E_INVALIDARG);
    }
    assert(!registryReads);
    assert(PlaybackSink::ResolveRoute(device, fakeDriver) == S_OK);
    assert(PlaybackSink::ResolveRoute(L"asio:{01010102-0101-0101-0101-010101010101}",
                                     selected) == REGDB_E_CLASSNOTREG);
    WasapiSinkConfig cfg{};
    cfg.asioDriver = fakeDriver;
    PlaybackSink sink;
    installed = false;
    assert(sink.Open(cfg) == REGDB_E_CLASSNOTREG);
    installed = true;
    assert(!mock.opens && !wasapiOpens && registryReads == registryCloses);
}

void TestRetry() {
    EndpointRetry retry;
    assert(retry.Ready(100));
    assert(!retry.Schedule(AUDCLNT_E_DEVICE_INVALIDATED, 100));
    assert(!retry.Schedule(AUDCLNT_E_UNSUPPORTED_FORMAT, 100));
    assert(retry.Schedule(AUDCLNT_E_DEVICE_IN_USE, 100));
    assert(!retry.Ready(249) && retry.Ready(250));
    assert(retry.Schedule(AUDCLNT_E_DEVICE_IN_USE, 250));
    assert(!retry.Ready(649) && retry.Ready(650));
    assert(retry.Schedule(AUDCLNT_E_DEVICE_IN_USE, 650));
    assert(!retry.Ready(1549) && retry.Ready(1550));
    assert(!retry.Schedule(AUDCLNT_E_DEVICE_IN_USE, 1550));
    retry = {};
    assert(retry.Schedule(AUDCLNT_E_DEVICE_IN_USE, 100));
    assert(!retry.Schedule(AUDCLNT_E_DEVICE_IN_USE, 8100));
}

AudioCoreCoordinatorConfig Config() {
    AudioCoreCoordinatorConfig config{};
    config.sink.asioDriver = fakeDriver;
    config.sink.format = {48000, 2, 24, 32};
    config.verifyBitPerfect = true;
    return config;
}
void Push(AudioCoreCoordinator& c, unsigned first, unsigned count) {
    std::array<float, 1024> samples{};
    for (unsigned i = 0; i != count; ++i) {
        samples[2 * i] = static_cast<float>(first + i + 1) / 8388608.0f;
        samples[2 * i + 1] = -samples[2 * i];
    }
    assert(c.PushP0Interleaved(first, samples.data(), count, false, false));
}
void CheckPacket(unsigned first, unsigned requested, unsigned expected, bool terminal = false) {
    assert(mock.read);
    int32_t pcm[32]{};
    uint32_t frames = 0, end = 0;
    assert(mock.read(mock.ctx, pcm, requested, &frames, &end) == S_OK);
    assert(frames == expected && (end != 0) == terminal);
    for (unsigned i = 0; i < frames; ++i) {
        const auto value = static_cast<int32_t>(first + i + 1) * 256;
        assert(pcm[2 * i] == value && pcm[2 * i + 1] == -value);
    }
}

void TestConcurrentQueue() {
    // One producer, one audio consumer and the observing control thread.
    // Use coprime block/period sizes to traverse every partial block offset.
    constexpr unsigned block = 43, period = 13, blocks = 16000;
    constexpr unsigned total = block * blocks;
    const PcmFormat format{48000, 2, 32, 32};
    PcmQueue queue(11);
    QueuedPcmSource source(queue, format, 91, nullptr, PcmMappingPolicy::LocalFloat32ToPcm32);
    std::atomic<unsigned> started{}, completed{};
    std::atomic<bool> done{};
    std::thread producer([&] {
        std::uint64_t sequence{};
        for (unsigned packet = 0; packet < blocks; ++packet) {
            float pcm[block * 2]{};
            for (unsigned i = 0; i < block; ++i) {
                pcm[2 * i] = static_cast<float>(packet * block + i + 1) / 8388608.0f;
                pcm[2 * i + 1] = 1.0f;
            }
            while (!queue.TryPush(format, 91, sequence, packet * block, pcm, block, false, false))
                std::this_thread::yield();
        }
        queue.SealEndOfStream();
    });
    std::thread consumer([&] {
        unsigned count{};
        for (;;) {
            const HRESULT ready = source.Prepare(period);
            if (ready == kAudioSourceWouldBlock) { std::this_thread::yield(); continue; }
            if (ready == S_FALSE) break;
            assert(ready == S_OK);
            int32_t pcm[period * 2]{};
            uint32_t written{};
            bool end{};
            started.store(count + period);
            assert(source.Fill(pcm, period, written, end) == S_OK);
            for (unsigned i = 0; i < written; ++i) {
                assert(pcm[2 * i] == static_cast<std::int32_t>((count + i + 1) * 256));
                assert(pcm[2 * i + 1] == INT32_MAX);
            }
            count += written;
            completed.store(count);
            if (end) break;
        }
        assert(count == total);
        done.store(true);
    });
    unsigned observations{};
    std::uint64_t lastSamples{};
    while (!done.load()) {
        const auto lower = completed.load();
        const auto before = queue.PublishedFrames();
        const auto available = source.AvailableFrames();
        const auto pending = source.PendingSourceFrames();
        const auto stats = source.Stats();
        const auto upper = started.load();
        const auto after = queue.PublishedFrames();
        assert(available + upper >= before && pending + upper >= before);
        assert(available + lower <= after && pending + lower <= after);
        assert(stats.integerizedSamples >= lastSamples);
        assert(stats.clippedSamples * 2 <= stats.integerizedSamples && !stats.mappingFailures);
        lastSamples = stats.integerizedSamples;
        ++observations;
    }
    producer.join();
    consumer.join();
    const auto stats = source.Stats();
    assert(observations && !queue.QueuedFrames() && !source.AvailableFrames());
    assert(!source.PendingSourceFrames() && stats.integerizedSamples == 2 * total);
    assert(stats.clippedSamples == total && queue.PublishedFrames() == queue.RetiredFrames());
}

void TestPauseAndResume() {
    mock = {};
    AudioCoreCoordinator c;
    assert(c.Enable(Config()) == S_OK);
    Push(c, 0, 10);
    mock.open = AUDCLNT_E_DEVICE_IN_USE;
    assert(c.OpenEndpoint() == mock.open);
    assert(c.Phase() == AudioCoreGatePhase::Capturing && !c.ShouldSuppressNative());
    mock.open = S_OK;
    assert(c.OpenEndpoint() == S_OK);
    mock.start = AUDCLNT_E_DEVICE_IN_USE;
    assert(c.Start() == mock.start && c.PendingSourceFrames() == 10);
    assert(c.Phase() == AudioCoreGatePhase::Capturing);
    mock.start = S_OK;
    assert(c.OpenEndpoint() == S_OK && c.Start() == S_OK);
    assert(c.ShouldSuppressNative() && !wasapiOpens);
    assert(c.Sink().Stats().endpointPeriodFrames == 4 && c.Sink().Stats().outputLatencyFrames == 7);
    c.SetSinkResumeBlocked(true);
    assert(mock.blocked);
    c.SetSinkResumeBlocked(false);
    assert(!mock.blocked);
    CheckPacket(0, 4, 4);
    assert(c.PauseEndpoint() == S_OK && !mock.read && c.EndpointReleased());
    assert(c.PauseEndpoint() == S_FALSE && mock.drains == 1 && c.ShouldSuppressNative());
    mock.open = AUDCLNT_E_DEVICE_IN_USE;
    assert(c.ResumeEndpoint() == mock.open && c.EndpointReleased());
    assert(c.PendingSourceFrames() == 6);
    mock.open = S_OK;
    assert(c.ResumeEndpoint() == S_OK && !c.EndpointReleased());
    CheckPacket(4, 4, 4);
    int32_t pcm[8]{};
    uint32_t frames = 99, end = 99;
    assert(mock.read(mock.ctx, pcm, 4, &frames, &end) == kAudioSourceWouldBlock);
    assert(!frames && !end && c.PendingSourceFrames() == 2);
    assert(c.SealEndOfStream());
    CheckPacket(8, 4, 2, true);
    assert(mock.read(mock.ctx, pcm, 4, &frames, &end) == S_FALSE && !frames);
    mock.stats.reopen = 1;
    assert(c.Sink().ReconfigurationRequested());
    assert(c.PauseEndpoint(false) == S_OK && mock.drains == 1);
    c.Disable();
    assert(!c.ShouldSuppressNative() && !mock.ctx && !wasapiOpens);
    auto config = Config();
    config.sink.asioDriver = {};
    assert(c.Enable(config) == S_OK);
    Push(c, 0, 4);
    assert(c.OpenEndpoint() == S_OK && c.Start() == S_OK);
    assert(wasapiOpens == 1 && !c.Sink().UsesAsio());
    assert(c.PauseEndpoint() == S_OK && c.ResumeEndpoint() == S_OK && wasapiOpens == 2);
    c.Disable();
}

void TestCancellation() {
    std::atomic<bool> cancelled{};
    auto config = Config();
    config.cancelOutput = &cancelled;
    mock = {};
    AudioCoreCoordinator c;
    assert(c.Enable(config) == S_OK);
    Push(c, 0, 12);
    mock.cancelDuringOpen = &cancelled;
    assert(c.OpenEndpoint() == S_OK);
    assert(c.Start() == HRESULT_FROM_WIN32(ERROR_CANCELLED));
    assert(!mock.read && !mock.stats.client_starts && c.PendingSourceFrames() == 12);
    c.Disable();
    mock.cancelDuringOpen = nullptr;
    cancelled.store(false);
    assert(c.Enable(config) == S_OK);
    Push(c, 0, 12);
    assert(c.OpenEndpoint() == S_OK && c.Start() == S_OK);
    assert(c.PauseEndpoint() == S_OK);
    mock.cancelDuringOpen = &cancelled;
    assert(c.ResumeEndpoint() == HRESULT_FROM_WIN32(ERROR_CANCELLED));
    assert(!mock.read && !mock.stats.client_starts && c.PendingSourceFrames() == 12);
    c.Disable();
}

void TestPrecisionAndFaults() {
    auto config = Config();
    mock = {};
    AudioCoreCoordinator c;
    assert(c.Enable(config) == S_OK);
    Push(c, 0, 12);
    mock.format.valid_bits = 16;
    assert(c.OpenEndpoint() == ammod::audio::kBitPerfectFormatUnavailable);
    assert(c.Phase() == AudioCoreGatePhase::Faulted && !c.ShouldSuppressNative());
    c.Disable();
    mock.format = {48000, 32, 32, 0, 4, 7};
    assert(c.Enable(config) == S_OK);
    Push(c, 0, 12);
    assert(c.OpenEndpoint() == S_OK && c.Start() == S_OK);
    assert(!c.IsConverting() && !c.IsReducingBitDepth() && c.IsSourceMappingExact());
    CheckPacket(0, 4, 4);
    mock.close = ammod::audio::kEndpointStopFailed;
    assert(c.PauseEndpoint() == mock.close && !c.EndpointReleased());
    c.Disable();
}

struct RuntimeProbe {
    std::atomic<unsigned> active{}, released{}, off{}, failed{};
    std::atomic<std::uint64_t> generation{}, releaseGeneration{}, item{}, revision{};
    std::atomic<std::uint64_t> intent{1}, offContext{}, faultContext{};
    std::atomic<HRESULT> error{};
    AudioCoreRuntime runtime;
    int converter{}, unit{}, client{};
    static constexpr ApplePcmFormatView source{kAppleLinearPcm, 4, 6, 1, 6, 2, 24, 48000};
    static constexpr ApplePcmFormatView output{kAppleLinearPcm, 1, 8, 1, 8, 2, 32, 48000};

    static void Observe(void* context, const AudioCoreRuntimeEventSnapshot& event) noexcept {
        auto& probe = *static_cast<RuntimeProbe*>(context);
        switch (event.event) {
        case AudioCoreRuntimeEvent::Active:
            probe.generation.store(event.mediaGeneration);
            probe.item.store(event.playbackItem);
            probe.revision.store(event.playbackRevision);
            ++probe.active;
            break;
        case AudioCoreRuntimeEvent::EndpointReleased:
            probe.releaseGeneration.store(event.mediaGeneration);
            ++probe.released;
            break;
        case AudioCoreRuntimeEvent::Disabled:
            probe.offContext.store(event.contextToken);
            ++probe.off;
            break;
        case AudioCoreRuntimeEvent::Faulted:
            probe.faultContext.store(event.contextToken);
            probe.error.store(event.result);
            ++probe.failed;
            break;
        default: break;
        }
    }

    void Start(HRESULT release = S_OK) {
        mock = {};
        mock.close = release;
        mockEos.store(false);
        AudioCoreRuntimeCallbacks callbacks{};
        callbacks.context = this;
        callbacks.captureEventContext = [](void* context) noexcept {
            return static_cast<RuntimeProbe*>(context)->intent.load();
        };
        callbacks.onEventSnapshot = Observe;
        callbacks.nativeHandoffPreservesScheduling = true;
        callbacks.prepareNativeHandoff = [](void*, void*) noexcept { return S_OK; };
        assert(runtime.Start(callbacks));
        assert(runtime.SetOutputDevice(fakeDriver) == S_OK);
    }
    bool PushBlock() {
        std::array<float, 4096> pcm{};
        ApplePcmBufferView buf{2, sizeof(pcm), pcm.data()};
        return runtime.OnPcmOutput(&converter, output, {1, &buf}, 2048);
    }
    void Bind(bool streaming = false) {
        runtime.SetUiEnabled(true);
        auto input = source;
        if (streaming) input.formatId = 0x616C6163u; // simulated ALAC
        runtime.OnConverterCreated(&converter, input, output, 1);
        runtime.OnAudioUnitInitialized(&unit, &converter, 48000, 2, 24, 1);
        runtime.OnAudioUnitStarted(&unit);
        runtime.OnNativeClientInitialized(&client, nullptr, AUDCLNT_SHAREMODE_EXCLUSIVE, 0, nullptr, S_OK);
        runtime.OnNativeClientStarted(&client, S_OK);
        assert(PushBlock() && PushBlock() && PushBlock());
        Wait(active);
    }
    static void Wait(const std::atomic<unsigned>& count, unsigned minimum = 1) {
        const auto start = GetTickCount64();
        while (count.load() < minimum && GetTickCount64() - start < 3000) Sleep(1);
        assert(count.load() >= minimum);
    }
    void Finish() {
        assert(runtime.OnLocalEndOfStream(&converter));
        mockEos.store(true);
    }
};

void TestPlaybackProgress() {
    RuntimeProbe p;
    p.Start();
    p.Bind(true);
    using Progress = AudioCoreRuntime::PlaybackProgress;
    Progress clock{};
    p.runtime.OnTransportPlaybackState(21, true, 101);
    p.Wait(p.active, 2);
    assert(!p.runtime.ReadPlaybackProgress(21, 101, clock)); // no submitted data
    mockSubmitted.store(2048);
    assert(p.runtime.ReadPlaybackProgress(21, 101, clock));
    assert(clock.rate == 48000 && clock.qpc > 0 && clock.latency == 7);
    assert(clock.media && clock.submitted == 2048 && !clock.boundary);
    const auto media = clock.media;
    p.runtime.OnTransportSelectionArm(91);
    assert(!p.runtime.ReadPlaybackProgress(21, 101, clock));
    Sleep(780); // abandoned selection, same running output
    assert(p.runtime.ReadPlaybackProgress(21, 101, clock) && clock.media == media);
    assert(p.runtime.OnStreamingProducerEndOfStream(&p.converter));
    assert(!p.runtime.ReadPlaybackProgress(21, 101, clock)); // EOF alone is not proof
    assert(p.PushBlock());
    p.runtime.OnTransportPlaybackState(22, true, 102);
    assert(!p.runtime.ReadPlaybackProgress(21, 101, clock));
    assert(!p.runtime.ReadPlaybackProgress(22, 101, clock));
    assert(p.runtime.ReadPlaybackProgress(22, 102, clock) && !clock.boundary);
    mockSubmitted.store(6144);
    assert(p.runtime.ReadPlaybackProgress(22, 102, clock));
    assert(clock.media == media && clock.boundary == 6144 && clock.submitted == 6144);
    mockSubmitted.store(7168);
    assert(p.runtime.ReadPlaybackProgress(22, 102, clock) && clock.boundary == 6144);
    assert(p.active == 2 && p.item == 101); // no quality-report reassignment
    const auto previousRun = clock.continuity;
    mockSilence.store(1);
    assert(p.runtime.ReadPlaybackProgress(22, 102, clock));
    assert(previousRun != clock.continuity && clock.submitted == 7168); // ASIO already excludes silence
    const auto recovered = clock.continuity;
    assert(p.runtime.ReadPlaybackProgress(22, 102, clock) && clock.continuity == recovered);
    p.runtime.OnTransportPlaybackState(23, false, 102);
    assert(!p.runtime.ReadPlaybackProgress(23, 102, clock));
    p.runtime.SetUiEnabled(false);
    p.runtime.Stop();
}

void TestPlaybackProgressAfterReopen() {
    RuntimeProbe p;
    p.Start();
    constexpr unsigned period = 1024;
    mock.format.period_frames = period;
    p.Bind(true); // three 2048-frame blocks
    p.runtime.OnTransportPlaybackState(31, true, 101);
    p.Wait(p.active, 2);
    const auto media = p.generation.load();
    AudioCoreRuntime::PlaybackProgress clock{};
    const auto submit = [](unsigned periods) {
        int32_t pcm[2 * period]{};
        for (unsigned i = 0; i < periods; ++i) {
            uint32_t frames{}, end{};
            assert(mock.read && mock.read(mock.ctx, pcm, period, &frames, &end) == S_OK);
            assert(frames == period && !end);
            mockSubmitted.fetch_add(frames);
        }
    };

    // Keep a consumed tail from a same-converter continuation. Pause in the
    // middle of a block, with seven periods still queued, after >2.3 seconds.
    assert(p.runtime.OnStreamingProducerEndOfStream(&p.converter));
    for (unsigned i = 0; i < 60; ++i) assert(p.PushBlock());
    constexpr unsigned before = 119;
    submit(before);
    assert(p.runtime.ReadPlaybackProgress(31, 101, clock));
    assert(clock.media == media && clock.submitted == before * period && clock.boundary == 6144);
    p.runtime.OnTransportPlaybackState(32, false, 101);
    p.Wait(p.released);
    assert(!p.runtime.ReadPlaybackProgress(32, 101, clock));

    p.runtime.OnTransportPlaybackState(33, true, 101);
    for (unsigned i = 0; i < 4; ++i) assert(p.PushBlock()); // eight more periods
    p.Wait(p.active, 3);
    assert(mock.opens == 2 && mockSubmitted == 0 && p.generation == media);
    assert(!p.runtime.ReadPlaybackProgress(33, 101, clock));
    submit(1);
    assert(p.runtime.ReadPlaybackProgress(33, 101, clock));
    assert(clock.submitted == (before + 1) * period && !clock.boundary);

    constexpr auto tail = (before + 7 + 8) * period;
    assert(p.runtime.OnStreamingProducerEndOfStream(&p.converter));
    assert(p.PushBlock());
    p.runtime.OnTransportPlaybackState(34, true, 102);
    submit(13);
    assert(p.runtime.ReadPlaybackProgress(34, 102, clock));
    assert(clock.submitted == tail - period && !clock.boundary);
    submit(1);
    assert(p.runtime.ReadPlaybackProgress(34, 102, clock));
    assert(mockSubmitted == 15 * period && clock.submitted == tail && clock.boundary == tail);
    submit(1);
    assert(p.runtime.ReadPlaybackProgress(34, 102, clock));
    assert(clock.media == media && clock.submitted == tail + period && clock.boundary == tail);
    p.runtime.Stop();
}

void TestSeekFence() {
    RuntimeProbe p;
    p.Start();
    p.runtime.OnTransportPlaybackState(1, true, 101);
    p.Bind(true);
    const auto original = p.generation.load();

    // Each marker spans more than the 100 ms prebuffer. Distinct ramps
    // expose lost prefixes, duplicated samples and leaked transient graphs.
    constexpr unsigned frames = 6144;
    const auto enqueue = [&](unsigned first) {
        std::array<float, 4096> pcm{};
        ApplePcmBufferView buf{2, sizeof(pcm), pcm.data()};
        for (unsigned offset = 0; offset < frames; offset += 2048) {
            for (unsigned i = 0; i < 2048; ++i) {
                pcm[2 * i] = static_cast<float>(first + offset + i + 1) / 8388608.0f;
                pcm[2 * i + 1] = -pcm[2 * i];
            }
            assert(p.runtime.OnPcmOutput(&p.converter, p.output, {1, &buf}, 2048));
        }
    };
    const auto verify = [&](unsigned activation, ULONGLONG commit, unsigned first, unsigned epoch) {
        p.Wait(p.active, activation);
        // Timestamp the open itself. The asynchronous Active event can be late.
        assert(mock.openedAt >= commit + 500 && mock.opens == activation);
        assert(p.active == activation && !p.failed);
        for (unsigned i = 0; i < frames; i += 4) CheckPacket(first + i, 4, 4);
        mockSubmitted.store(frames);
        AudioCoreRuntime::PlaybackProgress clock{};
        assert(p.runtime.ReadPlaybackProgress(1, 101, clock)); // no repeated Playing
        assert(clock.seekEpoch == epoch && clock.submitted == frames && !clock.boundary);
        int32_t pcm[8]{};
        uint32_t count{}, end{};
        assert(mock.read(mock.ctx, pcm, 4, &count, &end) == kAudioSourceWouldBlock);
    };

    enqueue(10000); // unconsumed audio from the original position
    p.runtime.OnTransportSeekBegin(11);
    p.runtime.OnAudioUnitStarted(&p.unit); // transient graph during the drag
    enqueue(20000);
    const auto firstCommit = GetTickCount64();
    p.runtime.OnTransportSeekCommit(11);
    enqueue(30000);
    verify(2, firstCommit, 30000, 11);
    const auto firstGeneration = p.generation.load();
    assert(firstGeneration > original);

    // A newer drag cancels the pending release. A late commit cannot arm
    // an uncommitted drag, even when the producer has filled its queue.
    p.runtime.OnTransportSeekBegin(12);
    p.runtime.OnTransportSeekCommit(12);
    assert(p.PushBlock());
    p.runtime.OnTransportSeekBegin(13);
    p.runtime.OnAudioUnitStarted(&p.unit);
    p.runtime.OnTransportSeekCommit(12);
    enqueue(40000);
    Sleep(600);
    assert(p.active == 2 && !p.failed);

    const auto lastCommit = GetTickCount64();
    p.runtime.OnTransportSeekCommit(13);
    enqueue(50000);
    p.runtime.OnTransportSeekBegin(12);
    p.runtime.OnTransportSeekCommit(12);
    p.runtime.OnTransportSeekCommit(14); // no matching begin
    verify(3, lastCommit, 50000, 13);
    assert(p.generation > firstGeneration);
    p.runtime.Stop();
}

void TestRuntime() {
    {
        RuntimeProbe p;
        p.Start();
        p.runtime.SetUiEnabled(false); // Initial broker Off, no ACK requested.
        Sleep(75);
        assert(!p.off && !p.failed);
        p.intent.store(2); // On and Off collapsed before the first delivery.
        p.runtime.SetUiEnabled(false, true, true);
        p.Wait(p.off);
        assert(p.off == 1 && p.offContext == 2);
        p.runtime.SetUiEnabled(false, true, true);
        p.runtime.SetUiEnabled(false);
        Sleep(75);
        assert(p.off == 1 && !p.active && !p.released && !p.failed);
        p.intent.store(3);
        p.runtime.SetUiEnabled(false, true, true);
        p.Wait(p.off, 2);
        assert(p.offContext == 3);
        p.runtime.SetUiEnabled(true);
        p.intent.store(4);
        p.runtime.SetUiEnabled(false, true, true);
        p.Wait(p.off, 3);
        p.runtime.SetUiEnabled(false, true, true);
        Sleep(75);
        assert(p.off == 3 && p.offContext == 4);
        assert(!mock.opens && !mock.read && !mock.ctx && !mock.stats.client_starts);
        p.runtime.Stop();
    }
    {
        RuntimeProbe p;
        p.Start();
        p.Bind();
        assert(!p.item.load() && !p.revision.load());
        p.runtime.OnTransportPlaybackState(50, true, 81);
        p.Wait(p.active, 2);
        assert(p.item == 81 && p.revision == 50);
        p.runtime.OnTransportPlaybackState(51, true, 81);
        p.runtime.OnTransportPlaybackState(52, true, 82);
        p.Finish();
        p.Wait(p.released);
        assert(p.active == 2 && p.released == 1 && !p.failed);
        assert(p.generation.load() == p.releaseGeneration.load() && p.generation.load());
        p.runtime.SetUiEnabled(false);
        p.Wait(p.off);
        p.runtime.OnTransportPlaybackState(64, false, 81);
        p.runtime.ResetTransportSession();
        p.runtime.OnTransportPlaybackState(1, true, 99);
        mockEos.store(false);
        p.active.store(0);
        p.Bind();
        assert(p.item == 99 && p.revision == 1 && p.generation != p.releaseGeneration);
        p.runtime.Stop();
    }
    for (bool terminal : {false, true}) {
        RuntimeProbe p;
        p.Start(ammod::audio::kEndpointDisposeFailed);
        p.Bind();
        if (terminal) p.Finish();
        else p.runtime.SetUiEnabled(false, true, true);
        p.Wait(p.failed);
        assert(!p.off && !p.released && p.error == ammod::audio::kEndpointDisposeFailed);
        assert(!p.runtime.UiEnabled());
        // The previous notification may have been dropped on token rotation.
        // The next idle request must see the sticky failure, never Off.
        assert(p.faultContext == 1);
        p.intent.store(2);
        p.runtime.SetUiEnabled(false, true, true);
        p.Wait(p.failed, 2);
        assert(p.faultContext == 2 && !p.off && !p.released);
        assert(p.error == ammod::audio::kEndpointDisposeFailed);
        p.runtime.SetUiEnabled(true);
        assert(!p.runtime.UiEnabled() && mock.opens == 1);
        p.runtime.Stop();
    }
    {
        RuntimeProbe p;
        p.Start();
        p.Bind();
        p.runtime.OnTransportSelectionArm(3);
        p.runtime.OnTransportPlaybackState(4, true, 99);
        Sleep(100);
        assert(p.active == 1 && !p.item && !p.revision);
        p.runtime.Stop();
    }
    {
        RuntimeProbe p;
        p.Start();
        p.Bind();
        for (unsigned i = 0; i < 300 && p.PushBlock(); ++i) {}
        p.Wait(p.failed);
        assert(p.error == HRESULT_FROM_WIN32(ERROR_BUFFER_OVERFLOW));
        assert(!p.runtime.UiEnabled() && !p.released && !p.off);
        p.runtime.Stop();
        assert(!mock.ctx && mock.closes == 1);
    }
}

std::vector<int32_t> Converted(bool pause) {
    auto config = Config();
    config.sink.allowResampling = true;
    mock = {};
    mock.format = {44100, 24, 32, 0, 4, 7};
    AudioCoreCoordinator c;
    assert(c.Enable(config) == S_OK);
    Push(c, 0, 360);
    assert(c.SealEndOfStream());
    assert(c.OpenEndpoint() == S_OK && c.Start() == S_OK && c.IsResampling());
    std::vector<int32_t> output;
    auto pending = c.PendingSourceFrames();
    assert(pending == 360);
    for (unsigned i = 0; i < 200; ++i) {
        uint32_t frames{}, end{};
        int32_t pcm[32]{};
        assert(mock.read(mock.ctx, pcm, mock.format.period_frames, &frames, &end) == S_OK);
        output.insert(output.end(), pcm, pcm + frames * 2);
        const auto remaining = c.PendingSourceFrames();
        assert(remaining <= pending && (remaining != 0 || end));
        pending = remaining;
        if (end) break;
        if (pause && i == 5) {
            assert(c.PauseEndpoint() == S_OK);
            assert(c.PendingSourceFrames() == pending && pending > 0);
            mock.format.period_frames = 13;
            assert(c.ResumeEndpoint() == S_OK);
            assert(c.PendingSourceFrames() == pending);
        }
    }
    c.Disable();
    assert(pending == 0);
    assert(output.size() >= 660 && output.size() <= 664);
    return output;
}
} // namespace

int main() {
    TestProtocol();
    TestRoutes();
    TestRetry();
    TestConcurrentQueue();
    TestPauseAndResume();
    TestCancellation();
    TestPrecisionAndFaults();
    TestPlaybackProgress();
    TestPlaybackProgressAfterReopen();
    TestSeekFence();
    TestRuntime();
    assert(Converted(true) == Converted(false));
    assert(registryReads == registryCloses && wasapiOpens == 2);
    std::puts("PASS: protocol, routes, queue concurrency, runtime events, release faults, converter continuity");
}
