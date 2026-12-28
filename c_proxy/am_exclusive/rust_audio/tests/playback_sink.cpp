// Synthetic host integration. Build separately as documented in README.md.
// Both the registry and the two endpoints are replaced in this translation unit.
#include "../../src/audio_v2/AudioCoreCoordinator.h"
#include "../../src/audio_v2/AudioCoreRuntime.h"
#include "../../src/IpcProtocol.h"
#include "../../src/VisualizerSession.h"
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

std::int32_t InspectWindow(const std::int32_t* lr, std::uint32_t frames,
                           std::uint32_t rate, std::uint8_t* payload, std::uint32_t bytes) {
    assert(frames == (rate <= 48000 ? 2048u : rate <= 96000 ? 4096u : 8192u));
    assert(bytes == 1600);
    for (std::uint32_t i = 0; i < frames; ++i) {
        assert(lr[2 * i] == lr[0] + static_cast<std::int32_t>(i) * 256);
        assert(lr[2 * i + 1] == -lr[2 * i]);
    }
    std::memcpy(payload, "AVZ1", 4);
    return 1;
}

void TestVisualizer() {
    using namespace ammod::ipc;
    const auto period = [](const std::int32_t* lr, std::uint32_t frames) {
        aml_viz_asio_period(aml_viz_asio_ticket(), lr, frames);
    };
    VisualizerSession viz;
    Message ack{}, status{}, frame{};
    ack.role = Role::Broker;
    ack.type = MessageType::HelloAck;
    wcscpy_s(ack.detail, kAudioContract);
    status.role = Role::Broker;
    status.type = MessageType::StatusChanged;
    status.enabledIntent = 1;
    status.requestId.Data1 = 8;
    Message sub = status;
    sub.type = MessageType::VisualizerSubscription;
    sub.agentPid = GetCurrentProcessId();
    sub.generation = 1;
    viz.Negotiate(ack); // Old broker has no optional capabilities.
    viz.Status(status);
    viz.Subscribe(sub);
    assert(!viz.Subscribed() && !outputVisualizer.Ticket());
    wcscpy_s(ack.format, L"viz1");
    viz.Negotiate(ack);
    viz.Subscribe(sub);
    assert(!viz.Subscribed()); // Waiting for status, even on a new broker.
    viz.Status(status);
    sub.requestId.Data1 = 7;
    viz.Subscribe(sub);
    assert(!viz.Subscribed());
    sub.requestId = status.requestId;
    sub.agentPid = 0;
    viz.Subscribe(sub);
    assert(!viz.Subscribed());
    sub.agentPid = GetCurrentProcessId() ^ 1u;
    viz.Subscribe(sub);
    assert(!viz.Subscribed());
    sub.agentPid = GetCurrentProcessId();
    viz.Subscribe(sub);
    assert(viz.Subscribed());

    std::array<std::int32_t, 16384> lr{};
    for (std::int32_t i = 0; i < 8192; ++i) {
        lr[2 * i] = (i + 1) * 256;
        lr[2 * i + 1] = -lr[2 * i];
    }
    const auto before = lr;
    const auto next = [&](std::uint32_t rate = 48000u,
                          OutputVisualizer::Analyze analyzer = InspectWindow) {
        return viz.Frame(frame, outputVisualizer.Ticket(), rate, 24, 44100, 16, analyzer);
    };
    period(lr.data(), 1024);
    assert(!next());
    period(lr.data() + 2048, 1024);
    assert(next());
    assert(frame.type == MessageType::VisualizerFrame && frame.role == Role::Agent);
    assert(frame.state == RuntimeState::Active && frame.enabledIntent && frame.generation == 1);
    assert(IsEqualGUID(frame.requestId, sub.requestId) && frame.agentPid == GetCurrentProcessId());
    assert(frame.agentPid == frame.senderPid && frame.uiPid == 44100 && frame.activeSampleRate == 48000);
    assert(frame.hardwareBufferMs == 24 && frame.hresult == 16);
    auto* bytes = reinterpret_cast<const std::uint8_t*>(&frame);
    assert(std::memcmp(bytes + 80, "AVZ1", 4) == 0);
    for (size_t i = 84; i < sizeof(frame); ++i) assert(bytes[i] == 0);
    assert(!next()); // No duplicated output without a new device period.
    period(lr.data() + 4096, 512);
    assert(next()); // Previous 1536 frames plus the new 512.
    for (auto rate : {96000u, 192000u}) {
        outputVisualizer.Break();
        const auto length = rate == 96000 ? 4096u : 8192u;
        period(lr.data(), length - 1);
        assert(!next(rate));
        period(lr.data() + 2 * (length - 1), 1);
        assert(next(rate));
    }
    const auto previous = aml_viz_asio_ticket();
    period(nullptr, 0); // underrun
    aml_viz_asio_period(previous, lr.data(), 2048); // callback spanning a seek
    period(lr.data(), 1024);
    assert(!next());
    const auto ticket = outputVisualizer.Ticket();
    const auto pending = outputVisualizer.Stage(ticket, lr.data() + 2048, 1024);
    assert(!next()); // A WASAPI buffer has not yet been accepted.
    outputVisualizer.Finish(pending, false);
    assert(!next());
    for (unsigned i = 0; i < 12; ++i) period(lr.data(), 8192);
    assert(lr == before && !next()); // Overflow invalidates only the analysis.
    period(lr.data(), 2048);
    assert(next());
    period(lr.data(), 2048);
    assert(!next(48000, [](auto, auto, auto, auto p, auto) {
        std::memcpy(p, "AVZ1", 4); return 0;
    }));
    assert(frame.type == MessageType::Invalid);
    period(lr.data(), 2048);
    assert(!next(48000, [](auto, auto, auto, auto, auto) { return 1; })); // Bad header.
    period(lr.data(), 2048);
    assert(!next(48000, [](auto, auto, auto, auto p, auto) {
        outputVisualizer.Break(); // Seek during DSP discards the result.
        std::memcpy(p, "AVZ1", 4); return 1;
    }));

    const auto cancelled = outputVisualizer.Stage(outputVisualizer.Ticket(), lr.data(), 2048);
    sub.enabledIntent = 0;
    sub.generation = 2;
    sub.agentPid ^= 1u;
    viz.Subscribe(sub);
    assert(viz.Subscribed()); // Wrong recipient cannot cancel or consume generation 2.
    sub.agentPid = GetCurrentProcessId();
    viz.Subscribe(sub);
    outputVisualizer.Finish(cancelled, true);
    sub.enabledIntent = 1;
    sub.generation = 1;
    viz.Subscribe(sub);
    assert(!viz.Subscribed() && !next());
    sub.generation = 3;
    viz.Subscribe(sub);
    period(lr.data(), 1024);
    assert(!next());
    status.requestId.Data1 = 9;
    viz.Status(status);
    viz.Subscribe(sub);
    assert(!viz.Subscribed());
    sub.requestId = status.requestId;
    viz.Subscribe(sub);
    period(lr.data(), 2048);
    assert(viz.Frame(frame, outputVisualizer.Ticket(), 48000, 32, 0, 0, InspectWindow));
    assert(!frame.hresult && !frame.uiPid && frame.generation == 3);
    for (const auto slot : {18u, 20u}) {
        period(lr.data(), 2048);
        assert(viz.Frame(frame, outputVisualizer.Ticket(), 48000, slot, 48000, 16, InspectWindow));
        assert(frame.hardwareBufferMs == slot && frame.hresult == 16);
        period(lr.data(), 2048);
        assert(viz.Frame(frame, outputVisualizer.Ticket(), 48000, slot, 48000, slot, InspectWindow));
        assert(frame.hardwareBufferMs == slot && !frame.hresult);
    }

    // A stalled DSP must neither block the producer nor let it overwrite
    // the window being read. Synchronization here is test-only.
    static std::atomic<bool> analyzing{}, producerDone{};
    period(lr.data(), 2048);
    std::thread writer([&] {
        while (!analyzing.load()) std::this_thread::yield();
        for (int i = 0; i < 200; ++i) period(lr.data(), 2048);
        producerDone.store(true);
    });
    assert(!next(48000, [](auto data, auto count, auto rate, auto payload, auto length) {
        analyzing.store(true);
        const auto start = GetTickCount64();
        while (!producerDone.load() && GetTickCount64() - start < 2000) std::this_thread::yield();
        assert(producerDone.load());
        return InspectWindow(data, count, rate, payload, length);
    }));
    writer.join();
    outputVisualizer.DiscardInactive();
    assert(!next());
    period(lr.data(), 2048);
    assert(next());
    viz.Disarm();
    period(lr.data(), 2048);
    assert(!viz.Subscribed() && !outputVisualizer.Ticket() && !next() && lr == before);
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
    bool PushBlock(const ApplePcmFormatView& format = output) {
        std::array<float, 4096> pcm{};
        ApplePcmBufferView buf{2, sizeof(pcm), pcm.data()};
        return runtime.OnPcmOutput(&converter, format, {1, &buf}, 2048);
    }
    void Bind(bool streaming = false, std::uint32_t sourceBits = 24) {
        runtime.SetUiEnabled(true);
        auto input = source;
        if (streaming) {
            input.formatId = 0x616C6163u; // simulated ALAC
            input.bitsPerChannel = sourceBits;
        }
        runtime.OnConverterCreated(&converter, input, output, 1);
        runtime.OnAudioUnitInitialized(&unit, &converter, 48000, 2, sourceBits, 1);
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
    void CheckMeter(bool attributed, std::uint32_t expectedSourceBits = 24) {
        std::uint32_t rate{}, bits{}, sourceRate = 1, sourceBits = 1;
        const auto start = GetTickCount64();
        // A concurrent control update is allowed to skip an entire poll.
        while (!runtime.TryVisualizerFormat(rate, bits, sourceRate, sourceBits)) {
            assert(GetTickCount64() - start < 1000);
            Sleep(1);
        }
        assert(rate == 48000 && bits == mock.format.valid_bits);
        assert(sourceRate == (attributed ? 48000u : 0u));
        assert(sourceBits == (attributed ? expectedSourceBits : 0u));
    }
};

void TestVisualizerWideAsioSlots() {
    for (const auto slot : {18u, 20u}) {
        RuntimeProbe p;
        p.Start();
        mock.format.valid_bits = slot;
        p.Bind(true, 16);
        p.runtime.OnTransportPlaybackState(1, true, 101);
        p.CheckMeter(true, 16);
        p.runtime.SetUiEnabled(false);
        p.runtime.Stop();
    }
}

void TestVisualizerEarlyPlaying() {
    RuntimeProbe p;
    p.Start();
    p.Bind(true);
    p.CheckMeter(false); // No Playing item yet.
    p.runtime.OnTransportPlaybackState(1, true, 101);
    p.CheckMeter(true);
    // No selection, EOF or client restart. The new queue notification alone
    // must not transfer the still-running graph's source metadata.
    p.runtime.OnTransportPlaybackState(2, true, 102);
    p.CheckMeter(false);
    p.runtime.OnTransportPlaybackState(3, true, 101);
    p.CheckMeter(false); // A delayed duplicate cannot clear this conflict.
    p.runtime.SetUiEnabled(false);
    p.runtime.Stop();
}

void TestVisualizerAbandonedSkip() {
    RuntimeProbe p;
    p.Start();
    mock.format.period_frames = 1024;
    p.Bind(true);
    p.runtime.OnTransportPlaybackState(1, true, 101);
    p.Wait(p.active, 2);
    p.CheckMeter(true);
    outputVisualizer.Subscribe(true);
    const auto submit = [] {
        std::int32_t pcm[2048]{};
        for (int i = 0; i < 2; ++i) {
            std::uint32_t frames{}, end{};
            assert(mock.read && mock.read(mock.ctx, pcm, 1024, &frames, &end) == S_OK);
            assert(frames == 1024 && !end);
            mockSubmitted.fetch_add(frames);
            aml_viz_asio_period(aml_viz_asio_ticket(), pcm, frames);
        }
    };
    const auto analyze = [] {
        std::uint8_t payload[1600]{};
        return outputVisualizer.AnalyzeLatest(outputVisualizer.Ticket(), 48000,
            [](auto, auto count, auto, auto, auto) -> std::int32_t { return count == 2048; },
            payload, sizeof(payload));
    };
    AudioCoreRuntime::PlaybackProgress clock{};
    submit();
    assert(p.runtime.ReadPlaybackProgress(1, 101, clock));
    outputVisualizer.Break(); // PipeClientLoop receives skip_arm.
    p.runtime.OnTransportSkipArm(2);
    std::uint32_t rate{}, bits{}, sourceRate{}, sourceBits{};
    assert(!p.runtime.TryVisualizerFormat(rate, bits, sourceRate, sourceBits));
    assert(!p.runtime.ReadPlaybackProgress(1, 101, clock));
    Sleep(780); // Command rejected, same device still running.
    assert(!analyze()); // No replay of the last pre-command window.
    submit();
    p.CheckMeter(false);
    assert(analyze());
    assert(!p.runtime.ReadPlaybackProgress(1, 101, clock));
    // A late success must still retire the old stream.
    p.runtime.OnTransportSkip(2);
    assert(!p.runtime.TryVisualizerFormat(rate, bits, sourceRate, sourceBits));
    assert(!p.runtime.ReadPlaybackProgress(1, 101, clock));
    outputVisualizer.Subscribe(false);
    p.runtime.SetUiEnabled(false);
    p.runtime.Stop();
}

void TestPlaybackProgress() {
    RuntimeProbe p;
    p.Start();
    p.Bind(true);
    using Progress = AudioCoreRuntime::PlaybackProgress;
    Progress clock{};
    p.runtime.OnTransportPlaybackState(21, true, 101);
    p.Wait(p.active, 2);
    p.CheckMeter(true);
    assert(!p.runtime.ReadPlaybackProgress(21, 101, clock)); // no submitted data
    mockSubmitted.store(2048);
    assert(p.runtime.ReadPlaybackProgress(21, 101, clock));
    assert(clock.rate == 48000 && clock.qpc > 0 && clock.latency == 7);
    assert(clock.media && clock.submitted == 2048 && !clock.boundary);
    const auto media = clock.media;
    p.runtime.OnTransportSelectionArm(91);
    std::uint32_t rate = 1, bits = 1, sourceRate = 1, sourceBits = 1;
    assert(!p.runtime.TryVisualizerFormat(rate, bits, sourceRate, sourceBits));
    assert(!rate && !bits && !sourceRate && !sourceBits);
    assert(!p.runtime.ReadPlaybackProgress(21, 101, clock));
    Sleep(780); // abandoned selection, same running output
    assert(p.runtime.ReadPlaybackProgress(21, 101, clock) && clock.media == media);
    p.CheckMeter(false); // A timed out selection is not evidence of ownership.
    assert(p.runtime.OnStreamingProducerEndOfStream(&p.converter));
    assert(!p.runtime.ReadPlaybackProgress(21, 101, clock)); // EOF alone is not proof
    assert(p.PushBlock());
    p.runtime.OnTransportPlaybackState(22, true, 102);
    p.CheckMeter(false); // New Playing, still submitting the old queue item.
    assert(!p.runtime.ReadPlaybackProgress(21, 101, clock));
    assert(!p.runtime.ReadPlaybackProgress(22, 101, clock));
    assert(p.runtime.ReadPlaybackProgress(22, 102, clock) && !clock.boundary);
    mockSubmitted.store(6144);
    assert(p.runtime.ReadPlaybackProgress(22, 102, clock));
    assert(clock.media == media && clock.boundary == 6144 && clock.submitted == 6144);
    mockSubmitted.store(7168);
    assert(p.runtime.ReadPlaybackProgress(22, 102, clock) && clock.boundary == 6144);
    p.CheckMeter(false); // A possible mixed window is still useful for the output meter.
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
    p.CheckMeter(false); // The queue crossed EOF before receiving the next Playing.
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
    const auto transient = p.runtime.OnTransportSeekCommit(11);
    assert(transient.paired && transient.measured && transient.discardedFrames == frames);
    assert(transient.sampleRate == 48000 && !transient.multipleGenerations);
    assert(!transient.newRegistration && transient.sameRegistrationAfterCommit);
    enqueue(30000);
    verify(2, firstCommit, 30000, 11);
    const auto firstGeneration = p.generation.load();
    assert(firstGeneration > original);

    // A newer drag cancels the pending release. A late commit cannot arm
    // an uncommitted drag, even when the producer has filled its queue.
    p.runtime.OnTransportSeekBegin(12);
    const auto unbound = p.runtime.OnTransportSeekCommit(12);
    assert(unbound.paired && !unbound.measured && !unbound.sampleRate);
    assert(p.PushBlock());
    p.runtime.OnTransportSeekBegin(13);
    p.runtime.OnAudioUnitStarted(&p.unit);
    const auto stale = p.runtime.OnTransportSeekCommit(12);
    assert(!stale.paired && !stale.measured);
    enqueue(40000);
    Sleep(600);
    assert(p.active == 2 && !p.failed);

    const auto lastCommit = GetTickCount64();
    const auto latest = p.runtime.OnTransportSeekCommit(13);
    assert(latest.paired && latest.measured && latest.discardedFrames == frames);
    enqueue(50000);
    p.runtime.OnTransportSeekBegin(12);
    p.runtime.OnTransportSeekCommit(12);
    p.runtime.OnTransportSeekCommit(14); // no matching begin
    verify(3, lastCommit, 50000, 13);
    assert(p.generation > firstGeneration);
    p.runtime.Stop();
}

void TestSeekQueueStats() {
    RuntimeProbe p;
    p.Start();
    p.runtime.SetUiEnabled(true);
    auto source = p.source;
    auto output = p.output;
    source.formatId = 0x616C6163u;
    source.sampleRate = output.sampleRate = 96000;

    // A new registration can still be a transient graph. The measured
    // frames must stay out of the output cursor even if the handle survives.
    p.runtime.OnTransportSeekBegin(1);
    p.runtime.OnConverterCreated(&p.converter, source, output, 1);
    p.runtime.OnAudioUnitInitialized(&p.unit, &p.converter, 96000, 2, 24, 1);
    assert(p.PushBlock(output) && p.PushBlock(output));
    const auto first = p.runtime.OnTransportSeekCommit(1);
    assert(first.paired && first.measured && first.sampleRate == 96000);
    assert(first.discardedFrames == 4096 && !first.multipleGenerations);
    assert(first.newRegistration && first.sameRegistrationAfterCommit);
    assert(p.PushBlock(output));
    const auto repeated = p.runtime.OnTransportSeekCommit(1);
    assert(!repeated.paired && !repeated.measured && !repeated.discardedFrames);

    // An empty bound queue is a measured zero. Refreshing source metadata
    // does not mint a registration, even if the observation ID advances.
    p.runtime.OnTransportSeekBegin(2);
    p.runtime.OnAudioUnitStarted(&p.unit);
    p.runtime.OnConverterCreated(&p.converter, source, output, 2, true);
    const auto empty = p.runtime.OnTransportSeekCommit(2);
    assert(empty.paired && empty.measured && !empty.discardedFrames);
    assert(empty.sampleRate == 96000 && !empty.newRegistration && empty.sameRegistrationAfterCommit);

    // A graph retired before commit is excluded from the final queue count.
    p.runtime.OnTransportSeekBegin(3);
    p.runtime.OnAudioUnitStarted(&p.unit);
    assert(p.PushBlock(output) && p.PushBlock(output));
    p.runtime.OnAudioUnitStopped(&p.unit);
    p.runtime.OnAudioUnitStarted(&p.unit);
    assert(p.PushBlock(output));
    const auto multiple = p.runtime.OnTransportSeekCommit(3);
    assert(multiple.paired && multiple.measured && multiple.multipleGenerations);
    assert(multiple.discardedFrames == 2048 && multiple.sampleRate == 96000);

    p.runtime.OnTransportSeekBegin(4);
    p.runtime.OnTransportSeekBegin(4);
    p.runtime.OnAudioUnitStarted(&p.unit);
    assert(p.PushBlock(output));
    const auto ambiguous = p.runtime.OnTransportSeekCommit(4);
    assert(!ambiguous.paired && !ambiguous.measured && !ambiguous.discardedFrames);

    // The diagnostics must not infer a source interval from a non-exact
    // mapping or a queue inherited across a transport session change.
    p.runtime.OnTransportSeekBegin(5);
    p.runtime.OnConverterCreated(&p.converter, output, output, 3);
    p.runtime.OnAudioUnitInitialized(&p.unit, &p.converter, 96000, 2, 32, 3);
    assert(p.PushBlock(output));
    const auto inexact = p.runtime.OnTransportSeekCommit(5);
    assert(inexact.paired && !inexact.measured && !inexact.discardedFrames);
    p.runtime.OnTransportSeekBegin(6);
    p.runtime.SetUiEnabled(false);
    p.runtime.ResetTransportSession();
    p.runtime.SetUiEnabled(true);
    assert(!p.runtime.OnTransportSeekCommit(6).paired);
    p.runtime.Stop();
    assert(!mock.opens && !p.failed);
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
    TestVisualizer();
    TestRoutes();
    TestRetry();
    TestConcurrentQueue();
    TestPauseAndResume();
    TestCancellation();
    TestPrecisionAndFaults();
    TestVisualizerWideAsioSlots();
    TestVisualizerEarlyPlaying();
    TestVisualizerAbandonedSkip();
    TestPlaybackProgress();
    TestPlaybackProgressAfterReopen();
    TestSeekFence();
    TestSeekQueueStats();
    TestRuntime();
    assert(Converted(true) == Converted(false));
    assert(registryReads == registryCloses && wasapiOpens == 2);
    std::puts("PASS: protocol, viz1 windows, routes, queue concurrency, runtime events, release faults, converter continuity");
}
