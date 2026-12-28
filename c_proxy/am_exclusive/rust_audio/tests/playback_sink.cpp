// Synthetic host integration. Build separately as documented in README.md.
// Both the registry and the two endpoints are replaced in this translation unit.
#include "../../src/audio_v2/AudioCoreCoordinator.h"
#include "../../src/audio_v2/AudioCoreRuntime.h"
#include "../../src/audio_v2/SoftwareRenderBuffer.h"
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
static std::atomic<unsigned> mockSourceWait{};
static std::atomic<std::uint64_t> mockSubmitted{}, mockSilence{};
static std::atomic<std::uint64_t> mockSubmissionTime{UINT64_MAX};
static unsigned wasapiOpens{};
namespace ammod::handoff {
std::atomic<unsigned> handoffs{};
std::atomic<bool> probing{};
std::atomic<Window> window{Window::Released};
std::atomic<unsigned> deferred{}, collisions{};
bool SetWindow(Window next) noexcept {
    window.store(next);
    if (!probing.load()) return true;
    if (next != Window::Released) ++deferred;
    return false;
}
bool BeforeOpen() noexcept {
    if (!probing.load()) return true;
    ++collisions;
    return false;
}
void Schedule(const GUID& driver) noexcept {
    assert(IsEqualGUID(driver, fakeDriver));
    assert(mock.stats.state == AML_ASIO_CLOSED && !mock.read && !mock.ctx);
    assert(mock.stats.client_starts && !mock.stats.remaining_refs && SUCCEEDED(mock.close));
    ++handoffs;
}
}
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
    out->submitted_qpc = mockSubmissionTime.load();
    if (out->submitted_qpc == UINT64_MAX) {
        LARGE_INTEGER tick{};
        QueryPerformanceCounter(&tick);
        out->submitted_qpc = static_cast<std::uint64_t>(tick.QuadPart);
    }
    out->silence_frames = mockSilence.load();
    if (const auto phase = mockSourceWait.load()) {
        out->source_waits = 1;
        out->waiting = phase == 1;
        out->wait_recovered = phase >= 3;
        out->reopen = phase == 4;
        out->underruns = phase == 5;
    }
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
    using namespace ammod::handoff;
    mock = {};
    handoffs.store(0);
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
    assert(handoffs == 1 && c.PendingSourceFrames() == 6);
    const auto opens = mock.opens;
    probing.store(true);
    assert(c.ResumeEndpoint() == AUDCLNT_E_DEVICE_IN_USE && c.EndpointReleased());
    assert(mock.opens == opens && c.PendingSourceFrames() == 6);
    probing.store(false);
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
    assert(!c.ShouldSuppressNative() && !mock.ctx && !wasapiOpens && handoffs == 2);
    auto config = Config();
    config.sink.asioDriver = {};
    assert(c.Enable(config) == S_OK);
    Push(c, 0, 4);
    assert(c.OpenEndpoint() == S_OK && c.Start() == S_OK);
    assert(wasapiOpens == 1 && !c.Sink().UsesAsio());
    assert(c.PauseEndpoint() == S_OK && c.ResumeEndpoint() == S_OK && wasapiOpens == 2);
    c.Disable();
    assert(handoffs == 2);
}

void TestStarvedRelease() {
    using namespace ammod::handoff;
    mock = {};
    handoffs.store(0);
    AudioCoreCoordinator c;
    assert(c.Enable(Config()) == S_OK);
    Push(c, 0, 4);
    assert(c.OpenEndpoint() == S_OK && c.Start() == S_OK);
    for (unsigned i = 0; i < 3; ++i) {
        CheckPacket(i * 4, 4, 4);
        assert(!c.PendingSourceFrames());
        mock.stats.waiting = 1;
        assert(c.PauseEndpoint() == S_OK && c.EndpointReleased());
        assert(c.SinkState() == WasapiSinkState::Closed && !mock.ctx && !mock.read);
        assert(handoffs == i + 1 && mock.closes == i + 1);
        Push(c, (i + 1) * 4, 4);
        assert(c.ResumeEndpoint() == S_OK);
    }
    assert(c.Disable() == S_OK && handoffs == 4 && mock.closes == 4);
    assert(c.Disable() == S_OK && handoffs == 4);
    assert(c.Enable(Config()) == S_OK);
    Push(c, 0, 4);
    assert(c.OpenEndpoint() == S_OK && c.Start() == S_OK);
    mock.stats.remaining_refs = 1;
    assert(c.Disable() == S_OK && handoffs == 4);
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
    std::atomic<InitialDepthStatus> initialStatus{};
    std::atomic<std::uint64_t> initialFrames{};
    std::atomic<std::uint64_t> intent{1}, offContext{}, faultContext{};
    std::atomic<HRESULT> error{};
    std::atomic<bool> blockProducer{};
    std::atomic<unsigned> producerAttempts{}, producerReleases{};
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
            probe.initialStatus.store(event.initialStatus);
            probe.initialFrames.store(event.initialFrames);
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

    void Start(HRESULT release = S_OK, bool checkProducer = false) {
        mock = {};
        mock.close = release;
        mockEos.store(false);
        AudioCoreRuntimeCallbacks callbacks{};
        callbacks.context = this;
        callbacks.captureEventContext = [](void* context) noexcept {
            return static_cast<RuntimeProbe*>(context)->intent.load();
        };
        callbacks.onEventSnapshot = Observe;
        if (checkProducer) {
            callbacks.tryAcquireProducer = [](void* context) noexcept {
                auto& p = *static_cast<RuntimeProbe*>(context);
                const auto ready = !p.blockProducer.load();
                ++p.producerAttempts;
                return ready;
            };
            callbacks.releaseProducer = [](void* context) noexcept {
                ++static_cast<RuntimeProbe*>(context)->producerReleases;
            };
        }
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
    mockSubmissionTime.store(0);
    assert(!p.runtime.ReadPlaybackProgress(21, 101, clock));
    mockSubmissionTime.store(UINT64_MAX - 1);
    assert(!p.runtime.ReadPlaybackProgress(21, 101, clock));
    LARGE_INTEGER stamp{};
    assert(QueryPerformanceCounter(&stamp));
    mockSubmissionTime.store(stamp.QuadPart);
    assert(p.runtime.ReadPlaybackProgress(21, 101, clock));
    assert(clock.qpc == stamp.QuadPart);
    mockSubmissionTime.store(UINT64_MAX);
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

void TestGaplessAfterSeekAndColdResume(bool continued, bool early = false) {
    // ALAC cookie, seek committed before the child is bound, first native
    // start on the parent unit, then a non-period-aligned natural boundary.
    RuntimeProbe p;
    p.Start();
    auto& r = p.runtime;
    r.SetUiEnabled(true);
    constexpr std::uint32_t rate = 176400, period = 2048;
    // A long pause moves the unheard suffix into the next media generation.
    // Keep both source songs the same length, including the partial period.
    const auto restored = continued ? 5586936u - 5531648u : 0u;
    const auto periods = restored / period * period;
    const std::uint64_t tail = early ? 4820601 : continued ? 57706641 + restored : 6232201;
    const std::uint64_t captured = early ? 6246463 : continued ? 62820055 + restored : 8287563;
    const auto delivered = early ? 6189056u : continued ? 62765056 + periods : 8232960u;
    mock.format = {rate, 24, 32, 0, period, 2205};
    constexpr ApplePcmFormatView encoded{0x616C6163, 3, 0, 4096, 0, 2, 0, rate};
    constexpr ApplePcmFormatView decoded{kAppleLinearPcm, 0x29, 4, 1, 4, 2, 32, rate};
    int parent{}, initialClient{}, secondClient{};
    std::uint64_t input{};
    const auto pushTo = [&](std::uint64_t target) {
        float silence[period]{};
        while (input < target) {
            const auto n = static_cast<std::uint32_t>((std::min<std::uint64_t>)(period, target - input));
            ApplePcmBufferView channels[]{{1, n * 4, silence}, {1, n * 4, silence}};
            assert(r.OnPcmOutput(&p.converter, decoded, {2, channels}, n));
            input += n;
        }
    };
    const auto bind = [&](void* client) {
        r.OnAudioUnitInitialized(&p.unit, nullptr, rate, 2, 24, 0, true);
        r.OnAudioUnitStarted(&parent);
        if (client == &initialClient) pushTo(264600);
        r.OnNativeClientInitialized(client, nullptr, AUDCLNT_SHAREMODE_EXCLUSIVE, 0, nullptr, S_OK);
        r.OnNativeClientStarted(client, S_OK);
    };
    const auto submitTo = [&](std::uint64_t target) {
        int32_t pcm[period * 2]{};
        assert(target % period == 0);
        while (mockSubmitted.load() < target) {
            pushTo(mockSubmitted.load() + period);
            uint32_t frames{}, end{};
            assert(mock.read(mock.ctx, pcm, period, &frames, &end) == S_OK && frames == period && !end);
            mockSubmitted.fetch_add(frames);
        }
    };
    using Status = AudioCoreRuntime::ManualClockStatus;
    Status status{};
    AudioCoreRuntime::PlaybackProgress c{};
    r.OnTransportPlaybackState(119, true, 1140);
    if (!continued) r.OnTransportSeekBegin(120);
    r.OnConverterSourcePrecision(&p.converter, 24, rate, 2);
    r.OnConverterCreated(&p.converter, encoded, decoded, 19, ConverterDiscovery::AlacConfigured);
    if (continued) {
        // The old track itself had already survived a long pause. The next
        // song must never inherit these prior decoded frames in its carry.
        bind(&initialClient);
        p.Wait(p.active);
        assert(p.initialFrames == 264600);
        submitTo(5531648);
        pushTo(5586936);
        assert(r.ReadPlaybackProgress(119, 1140, c) && c.seekPrefillFrames == 264600);
        r.OnTransportPlaybackState(120, false, 1140);
        p.Wait(p.released);
        assert(!r.OnNativeClientStopped(&initialClient, S_OK));
        r.OnAudioUnitStopped(&parent);
        r.OnAudioUnitUninitialized(&p.unit, 19);
        input = restored;
    } else {
        assert(!r.OnTransportSeekCommit(120).prefixMatched);
    }
    bind(&p.client);
    if (continued) r.OnTransportPlaybackState(121, true, 1140);
    pushTo(389986);
    p.Wait(p.active, continued ? 2 : 1);
    const auto media = p.generation.load();
    r.OnTransportPlaybackState(early ? 150 : 159, true, 1140);
    submitTo(early ? 4751360 : continued ? 57702400 + periods : 6189056);
    if (early) {
        // The same successor was reported twice, 94 and 73 ms before EOF.
        pushTo(4800000);
        r.OnTransportPlaybackState(151, true, 1146);
        Sleep(21);
        r.OnTransportPlaybackState(152, true, 1146);
        Sleep(73);
    }
    pushTo(tail);
    if (continued) {
        assert(r.ReadPlaybackProgress(159, 1140, c) && c.lyric.carried == 5531648);
        assert(c.lyric.carried + tail == 63293577);
    }
    assert(r.OnStreamingProducerEndOfStream(&p.converter));
    r.OnConverterReset(&p.converter);
    if (continued) {
        // At high rates the native boundary may precede the PQI change.
        submitTo(57745408 + periods);
        r.OnTransportPlaybackState(160, true, 1140, &status);
        assert(r.ReadPlaybackProgress(160, 1140, c) && c.boundary == tail &&
               !c.gapless.carried && !c.lyric.packet && !c.seekPacketFrames);
    } else {
        r.OnTransportPlaybackState(160, true, 1146, &status);
        pushTo(early ? 4850000 : 6246417);
    }
    assert(status == (early ? Status::TailEarlyResetBridged : Status::TailResetBridged));
    r.OnTransportPlaybackState(161, true, 1146);
    submitTo(early ? 4837376 : continued ? 57923584 + periods : 6244352);
    assert(r.ReadPlaybackProgress(161, 1146, c) && c.boundary == tail && !c.gapless.carried);
    submitTo(delivered);
    pushTo(captured - period);
    r.OnTransportPlaybackState(172, true, 1146);
    r.OnTransportPlayPause(173);
    const auto releases = p.released.load();
    status = {};
    r.OnTransportPlaybackState(174, false, 1146, &status);
    assert(status == Status::TailPending);
    // A late decoder callback changes the total after the pause request.
    // Late data belongs to the next queue, never to the carried cursor.
    pushTo(captured);
    p.Wait(p.released, releases + 1);
    mockSilence.store(6144);
    assert(!r.BeforeNativeClientStop(&p.client));
    assert(!r.OnNativeClientStopped(&p.client, S_OK));
    r.OnAudioUnitStopped(&parent);
    r.OnAudioUnitUninitialized(&p.unit, 19);
    bind(&secondClient);
    r.OnTransportPlayPause(175);
    status = {};
    r.OnTransportPlaybackState(176, true, 1146, &status);
    assert(status == Status::TailRebound);
    status = {};
    r.OnTransportPlaybackState(177, true, 1146, &status);
    assert(status == Status::None);
    input = captured - delivered;
    pushTo(input + (continued ? 34428 : 28881));
    p.Wait(p.active, continued ? 3 : 2);
    assert(r.Coordinator().Stats().capturedFrames == input);
    submitTo(40960);
    assert(r.ReadPlaybackProgress(177, 1146, c));
    assert(c.media == media + 1 && c.seekEpoch == (continued ? 0u : 120u) &&
           c.submitted == 40960 && !c.boundary);
    assert(c.gapless.oldMedia == media && c.gapless.usedTail == tail &&
           c.gapless.carried == delivered - tail && !c.lyric.packet && !c.seekPacketFrames);
    assert(c.gapless.carried + (captured - delivered) == captured - tail);
    // A short pause reuses submitted. A subsequent long pause appends only
    // this new generation and still points back to the original boundary.
    const auto activations = p.active.load();
    const auto released = p.released.load();
    constexpr auto secondCapture = 40960 + rate * 3 / 10 + 2 * period;
    pushTo(secondCapture - period);
    r.OnTransportPlaybackState(178, false, 1146);
    p.Wait(p.released, released + 1);
    r.OnTransportPlaybackState(179, true, 1146);
    pushTo(secondCapture);
    p.Wait(p.active, activations + 1);
    submitTo(period);
    assert(r.ReadPlaybackProgress(179, 1146, c) && c.submitted == 40960 + period &&
           c.gapless.carried == delivered - tail);
    r.OnTransportPlaybackState(180, false, 1146);
    p.Wait(p.released, released + 2);
    assert(!r.OnNativeClientStopped(&secondClient, S_OK));
    r.OnAudioUnitStopped(&parent);
    r.OnAudioUnitUninitialized(&p.unit, 19);
    bind(&p.client);
    r.OnTransportPlaybackState(181, true, 1146);
    input = secondCapture - (40960 + period);
    pushTo(input + 34428);
    p.Wait(p.active, activations + 2);
    assert(r.Coordinator().Stats().capturedFrames == input);
    submitTo(period);
    assert(r.ReadPlaybackProgress(181, 1146, c) && c.submitted == period &&
           c.gapless.oldMedia == media && c.gapless.usedTail == tail &&
           c.gapless.carried == delivered - tail + 40960 + period);
    r.Stop();
}

void TestGaplessResetGuard() {
    using Status = AudioCoreRuntime::ManualClockStatus;
    enum class Path { Double, NewItem, FirstPcm, Reject, NewRegistration, Selection, Skip,
                      Forced, Seek, ClickBefore, ClickAfter, RejectAfter, ReplacedAfter, Good,
                      Early, Expired, OtherItem, EarlyReject, EarlyRegistration, EarlyReset,
                      EarlySeek, EarlySelection, EarlySkip, EarlyClick, EarlySilence, EarlyDouble };
    for (const auto path : {Path::Double, Path::NewItem, Path::FirstPcm, Path::Reject,
            Path::NewRegistration, Path::Selection, Path::Skip, Path::Forced, Path::Seek,
            Path::ClickBefore, Path::ClickAfter, Path::RejectAfter, Path::ReplacedAfter, Path::Good,
            Path::Early, Path::Expired, Path::OtherItem, Path::EarlyReject, Path::EarlyRegistration,
            Path::EarlyReset, Path::EarlySeek, Path::EarlySelection, Path::EarlySkip, Path::EarlyClick,
            Path::EarlySilence, Path::EarlyDouble}) {
        RuntimeProbe p;
        p.Start();
        auto& r = p.runtime;
        r.SetUiEnabled(true);
        mock.format = {44100, 24, 32, 0, 512, 551};
        auto encoded = p.source, decoded = p.output;
        encoded.formatId = 0x716C6163u;
        encoded.framesPerPacket = 4096;
        encoded.sampleRate = decoded.sampleRate = 44100;
        const auto create = [&] { r.OnConverterCreated(&p.converter, encoded, decoded, 1); };
        const auto bind = [&](unsigned revision, unsigned item, unsigned opens) {
            r.OnTransportPlaybackState(revision, true, item);
            r.OnAudioUnitInitialized(&p.unit, &p.converter, 44100, 2, 24, 1);
            r.OnAudioUnitStarted(&p.unit);
            assert(p.PushBlock(decoded) && p.PushBlock(decoded) && p.PushBlock(decoded));
            r.OnNativeClientInitialized(&p.client, nullptr, AUDCLNT_SHAREMODE_EXCLUSIVE, 0, nullptr, S_OK);
            r.OnNativeClientStarted(&p.client, S_OK);
            p.Wait(p.active, opens);
        };
        const auto submit = [](unsigned periods) {
            int32_t pcm[1024]{};
            while (periods--) {
                uint32_t frames{}, end{};
                assert(mock.read(mock.ctx, pcm, 512, &frames, &end) == S_OK && frames == 512 && !end);
                mockSubmitted.fetch_add(frames);
            }
        };
        create();
        bind(1, 101, 1);
        submit(10);
        if (path >= Path::Early) {
            if (path == Path::EarlySilence) mockSilence.store(512);
            r.OnTransportPlaybackState(2, true, 102);
            if (path == Path::Expired) {
                Sleep(300);
                r.OnTransportPlaybackState(3, true, 102); // cannot renew the first hint
            }
            if (path == Path::OtherItem) r.OnTransportPlaybackState(3, true, 103);
            if (path == Path::EarlyReject)
                r.RecordPcmReject(AudioCorePcmRejectReason::Tap, &p.converter);
            if (path == Path::EarlyRegistration) create();
            if (path == Path::EarlyReset) r.OnConverterReset(&p.converter);
            if (path == Path::EarlySelection) r.OnTransportSelectionArm(3);
            if (path == Path::EarlySkip) r.OnTransportSkipArm(3);
            if (path == Path::EarlyClick) r.OnTransportPlayPause(3);
            if (path == Path::EarlySeek) {
                r.OnTransportSeekBegin(3);
                assert(!r.OnStreamingProducerEndOfStream(&p.converter));
                r.Stop();
                continue;
            }
        }
        assert(r.OnStreamingProducerEndOfStream(&p.converter));
        if (path == Path::Double || path == Path::EarlyDouble) r.OnConverterReset(&p.converter);
        if (path == Path::NewItem) r.OnTransportPlaybackState(2, true, 102);
        if (path == Path::FirstPcm) assert(p.PushBlock(decoded));
        if (path == Path::Reject) r.RecordPcmReject(AudioCorePcmRejectReason::Tap, &p.converter);
        if (path == Path::NewRegistration) create();
        if (path == Path::Selection) r.OnTransportSelectionArm(2);
        if (path == Path::Skip) r.OnTransportSkipArm(2);
        if (path == Path::Seek) r.OnTransportSeekBegin(2);
        if (path == Path::ClickBefore) r.OnTransportPlayPause(2);
        r.OnConverterReset(&p.converter, path == Path::Forced);
        if (path == Path::ClickAfter) r.OnTransportPlayPause(3);
        if (path == Path::RejectAfter) r.RecordPcmReject(AudioCorePcmRejectReason::Tap, &p.converter);
        Status status{};
        r.OnTransportPlaybackState(4, true, 102, &status);
        const bool bridged = path == Path::ClickAfter || path == Path::RejectAfter ||
                             path == Path::ReplacedAfter || path == Path::Good;
        assert((status == Status::TailResetBridged) == bridged);
        assert((status == Status::TailEarlyResetBridged) == (path == Path::Early));
        if (path == Path::Forced || path == Path::Seek || path == Path::Selection ||
            path == Path::Skip || path == Path::NewRegistration || path == Path::EarlyRegistration ||
            path == Path::EarlySelection || path == Path::EarlySkip) {
            r.Stop();
            continue;
        }
        assert(p.PushBlock(decoded) && p.PushBlock(decoded));
        submit(4);
        AudioCoreRuntime::PlaybackProgress c{};
        assert(r.ReadPlaybackProgress(4, 102, c) && c.boundary == 6144 &&
               c.submitted == 7168 && !c.gapless.carried && !c.lyric.packet);
        r.OnTransportPlaybackState(5, false, 102);
        p.Wait(p.released);
        assert(!r.OnNativeClientStopped(&p.client, S_OK));
        r.OnAudioUnitStopped(&p.unit);
        r.OnAudioUnitUninitialized(&p.unit, 1);
        if (path == Path::ReplacedAfter) {
            r.OnConverterDisposed(&p.converter);
            create();
        }
        bind(6, 102, 2);
        submit(1);
        assert(r.ReadPlaybackProgress(6, 102, c) && !c.lyric.packet && !c.seekPacketFrames);
        assert(c.gapless.carried == (path == Path::Good || path == Path::Early ? 7168u - 6144u : 0u));
        r.Stop();
    }
}

void TestGaplessRetiredClock() {
    enum class Path { Good, ShortFirst, SameItem, EarlyItem, NotCrossed, Replaced, Reject,
                      ResetBeforeLoop, ResetAfterLoop, ResetBetween, PacketChanged, Seek,
                      Description, ItemChanged, InterruptedOutput };
    for (auto path : {Path::Good, Path::ShortFirst, Path::SameItem, Path::EarlyItem,
                      Path::NotCrossed, Path::Replaced, Path::Reject, Path::ResetBeforeLoop,
                      Path::ResetAfterLoop, Path::ResetBetween, Path::PacketChanged, Path::Seek,
                      Path::Description, Path::ItemChanged, Path::InterruptedOutput}) {
        RuntimeProbe p;
        p.Start();
        auto& r = p.runtime;
        r.SetUiEnabled(true);
        mock.format = {44100, 24, 32, 0, 512, 551};
        auto encoded = p.source, decoded = p.output;
        encoded.formatId = 0x716C6163u;
        encoded.framesPerPacket = 4096;
        encoded.sampleRate = decoded.sampleRate = 44100;
        unsigned revision{}, opens{}, item = 101;
        using Status = AudioCoreRuntime::ManualClockStatus;
        Status status{};
        const auto playing = [&] {
            status = {};
            r.OnTransportPlaybackState(++revision, true, item, &status);
        };
        const auto push = [&](unsigned blocks) {
            while (blocks--) assert(p.PushBlock(decoded));
        };
        const auto submit = [&](unsigned periods) {
            int32_t pcm[1024]{};
            while (periods--) {
                uint32_t frames{}, end{};
                assert(mock.read(mock.ctx, pcm, 512, &frames, &end) == S_OK && frames == 512 && !end);
                mockSubmitted.fetch_add(frames);
            }
            AudioCoreRuntime::PlaybackProgress clock{};
            assert(r.ReadPlaybackProgress(revision, item, clock));
            return clock;
        };
        const auto start = [&](unsigned blocks) {
            r.OnAudioUnitInitialized(&p.unit, &p.converter, 44100, 2, 24, 1);
            r.OnAudioUnitStarted(&p.unit);
            playing();
            push(blocks);
            r.OnNativeClientInitialized(&p.client, nullptr, AUDCLNT_SHAREMODE_EXCLUSIVE, 0, nullptr, S_OK);
            r.OnNativeClientStarted(&p.client, S_OK);
            p.Wait(p.active, ++opens);
        };
        const auto pause = [&](bool unload) {
            const auto releases = p.released.load();
            status = {};
            r.OnTransportPlaybackState(++revision, false, item, &status);
            p.Wait(p.released, releases + 1);
            if (unload) {
                assert(!r.OnNativeClientStopped(&p.client, S_OK));
                r.OnAudioUnitStopped(&p.unit);
                r.OnAudioUnitUninitialized(&p.unit, 1);
            }
        };
        const auto resumeShort = [&] {
            playing();
            push(1);
            p.Wait(p.active, ++opens);
            return submit(1);
        };
        r.OnConverterCreated(&p.converter, encoded, decoded, 1, path == Path::Description
            ? ConverterDiscovery::Description : ConverterDiscovery::Created);
        start(3);
        const auto media = p.generation.load();
        submit(10);
        assert(r.OnStreamingProducerEndOfStream(&p.converter));
        push(8);
        item = 102;
        playing();
        assert(submit(4).boundary == 6144);
        submit(28);

        // The second boundary, not the first one or the entire device
        // counter, determines the amount belonging to the paused song.
        constexpr unsigned tail = 11 * 2048;
        if (path == Path::EarlyItem) {
            item = 103;
            playing();
        }
        assert(r.OnStreamingProducerEndOfStream(&p.converter));
        if (path == Path::ResetBeforeLoop) r.OnConverterReset(&p.converter);
        push(9);
        if (path != Path::SameItem) item = 103;
        playing();
        if (path == Path::ResetBeforeLoop) assert(status == Status::TailResetAtEof);
        auto c = submit(path == Path::NotCrossed ? 1 : 3);
        assert(c.boundary == (path == Path::NotCrossed ? 0u : tail));
        assert(!c.gapless.carried && !c.lyric.packet && !c.seekPacketFrames);
        if (path == Path::ResetAfterLoop) r.OnConverterReset(&p.converter);
        if (path == Path::Reject)
            r.RecordPcmReject(AudioCorePcmRejectReason::InvalidBufferList, &p.converter);
        if (path == Path::InterruptedOutput) mockSilence.store(512);
        if (path == Path::ShortFirst) {
            pause(false);
            c = resumeShort();
            assert(c.media == media && c.submitted == tail + 1024 && !c.boundary &&
                   !c.gapless.carried && !c.lyric.packet);
        }
        pause(true);
        if (path == Path::ResetAfterLoop) assert(status == Status::TailResetAfterEof);
        if (path == Path::Reject) assert(status == Status::TailInterrupted);
        if (path == Path::NotCrossed) assert(status == Status::TailNotCrossed);
        if (path == Path::Replaced) {
            r.OnConverterDisposed(&p.converter);
            r.OnConverterCreated(&p.converter, encoded, decoded, 1);
        }
        if (path == Path::ResetBetween) r.OnConverterReset(&p.converter);
        if (path == Path::PacketChanged) {
            encoded.framesPerPacket = 2048;
            r.OnConverterCreated(&p.converter, encoded, decoded, 1, ConverterDiscovery::Description);
        }
        if (path == Path::Seek) {
            r.OnTransportSeekBegin(75);
            r.OnTransportSeekCommit(75);
        }
        if (path == Path::ItemChanged) {
            r.OnTransportPlaybackState(++revision, false, 104);
            r.OnTransportPlaybackState(++revision, false, item);
        }
        start(8);
        if (path == Path::ResetBetween) assert(status == Status::TailResetDuringPause);
        c = submit(1);
        assert(c.media == media + 1 && c.submitted == 512 && !c.boundary && !c.lyric.packet);
        if (path != Path::Good && path != Path::ShortFirst) {
            assert(!c.gapless.oldMedia && !c.gapless.usedTail && !c.gapless.carried);
            r.Stop();
            continue;
        }
        const auto carried = path == Path::Good ? 512u : 1024u;
        const auto remaining = (path == Path::Good ? 9u : 10u) * 2048 - carried;
        assert(c.gapless.oldMedia == media && c.gapless.usedTail == tail &&
               c.gapless.carried == carried && !c.seekPacketFrames);
        pause(false);
        c = resumeShort();
        assert(c.submitted == 1024 && c.gapless.carried == carried && !c.lyric.packet);
        pause(true);
        start(8);
        c = submit(1);
        assert(c.media == media + 2 && c.submitted == 512 && c.gapless.oldMedia == media &&
               c.gapless.usedTail == tail && c.gapless.carried == carried + 1024);
        // A newer tail cancels the prior continuation and retains the
        // independent, unshifted lc1 frame count for the next song.
        const auto nextTail = remaining + 9 * 2048 - 1024 + 8 * 2048;
        assert(r.Coordinator().Stats().capturedFrames == nextTail);
        assert(r.OnStreamingProducerEndOfStream(&p.converter));
        push(3);
        item = 104;
        playing();
        c = submit(nextTail / 512);
        assert(c.boundary == nextTail && !c.gapless.carried && !c.lyric.packet);
        pause(true);
        start(8);
        c = submit(1);
        assert(c.gapless.oldMedia == media + 2 && c.gapless.usedTail == nextTail &&
               c.gapless.carried == 512);
        r.Stop();
    }
}

void TestTransportRelease() {
    for (const auto mode : {0u, 1u, 2u}) {
        // An explicit UI click is paired with an authoritative snapshot.
        // A media key supplies just the snapshot. A legacy sender has none.
        RuntimeProbe p;
        p.Start();
        if (mode != 2) p.runtime.OnTransportPlaybackState(1, true, 878);
        p.Bind(true);
        const auto generation = p.generation.load();
        for (unsigned i = 0; i < 2; ++i) {
            const auto rev = 2 + 4 * i;
            if (mode != 1) p.runtime.OnTransportPlayPause(rev);
            if (mode != 2) p.runtime.OnTransportPlaybackState(rev + 1, false, 878);
            p.Wait(p.released, i + 1);
            assert(p.releaseGeneration == generation && !mock.read && !mock.ctx);
            assert(mock.drains == i + 1 && mock.closes == i + 1);
            if (mode != 2) {
                p.runtime.OnTransportPlaybackState(rev, true, 878); // stale
                p.runtime.OnTransportPlayPause(rev + 2); // delayed legacy
                p.runtime.OnTransportPlaybackState(rev + 3, true, 878);
            } else {
                p.runtime.OnTransportPlayPause(rev + 3);
            }
            for (unsigned j = 0; j < 6; ++j) assert(p.PushBlock());
            p.Wait(p.active, i + 2);
            assert(p.generation == generation && mock.opens == i + 2 && !p.failed);
        }
        p.runtime.SetUiEnabled(false);
        p.Wait(p.off);
        p.runtime.Stop();
        assert(mock.closes == 3 && !mock.ctx && !mock.read);
    }
}

void TestSkipDuringHandoff() {
    enum class Path { Late, SameRate, Early, BeforeStart, AlreadyActive, Paused, Seek, Disposed };
    for (auto path : {Path::Late, Path::SameRate, Path::Early, Path::BeforeStart,
                      Path::AlreadyActive, Path::Paused, Path::Seek, Path::Disposed}) {
        RuntimeProbe p;
        p.Start(S_OK, true);
        auto& r = p.runtime;
        r.SetUiEnabled(true);
        r.OnTransportPlaybackState(176, true, 915);
        int parent{}, next{}, client{};
        const unsigned rate = path == Path::SameRate ? 44100 : 48000;
        auto oldOutput = p.output, output = p.output;
        oldOutput.sampleRate = 44100;
        output.sampleRate = rate;
        const auto add = [&](int* converter, ApplePcmFormatView decoded, unsigned observation) {
            auto input = p.source;
            input.sampleRate = decoded.sampleRate;
            input.formatId = 0x616C6163u;
            input.framesPerPacket = 4096;
            r.OnConverterCreated(converter, input, decoded, observation);
        };
        const auto start = [&](int* owner) {
            r.OnAudioUnitStarted(&parent);
            r.OnNativeClientInitialized(owner, nullptr, AUDCLNT_SHAREMODE_EXCLUSIVE, 0, nullptr, S_OK);
            r.OnNativeClientStarted(owner, S_OK);
        };
        const auto enqueue = [&](unsigned first) {
            std::array<float, 4096> pcm{};
            ApplePcmBufferView buf{2, sizeof(pcm), pcm.data()};
            for (unsigned offset = 0; offset < 6144; offset += 2048) {
                for (unsigned i = 0; i < 2048; ++i) {
                    pcm[2 * i] = static_cast<float>(first + offset + i + 1) / 8388608.0f;
                    pcm[2 * i + 1] = -pcm[2 * i];
                }
                assert(r.OnPcmOutput(&next, output, {1, &buf}, 2048));
            }
        };

        // The prefetched decoder can be older than the active registration.
        // Both the child and parent AudioUnit addresses are reused.
        add(&next, output, 30);
        add(&p.converter, oldOutput, 32);
        mock.format = {44100, 24, 32, 0, 4, 7};
        r.OnAudioUnitInitialized(&p.unit, &p.converter, 44100, 2, 24, 32);
        start(&p.client);
        for (int i = 0; i < 3; ++i) assert(p.PushBlock(oldOutput));
        p.Wait(p.active);
        const auto old = p.generation.load();
        r.OnTransportSkipArm(177);
        assert(r.OnNativeClientStopped(&p.client, S_OK) == &p.converter);
        r.OnAudioUnitStopped(&parent);
        r.OnAudioUnitUninitialized(&p.unit, 32);
        if (path == Path::Early) r.OnTransportSkip(177);
        mock.format = {rate, 24, 32, 0, 4, 7};
        void* candidate{};
        std::uint32_t depth{};
        const unsigned hint = path == Path::SameRate ? 30 : 0;
        assert(r.ResolveCandidate(rate, 2, depth, hint, candidate) && candidate == &next);
        r.OnAudioUnitInitialized(&p.unit, candidate, rate, 2, depth, hint);
        if (path != Path::BeforeStart) start(&client);
        enqueue(10000);
        if (path == Path::AlreadyActive) {
            r.OnConverterDisposed(&p.converter);
            p.Wait(p.active, 2);
        }
        p.blockProducer = true;
        if (path != Path::Early) r.OnTransportSkip(177);
        r.OnTransportPlaybackState(178, path != Path::Paused, 916);
        if (path != Path::AlreadyActive) r.OnConverterDisposed(&p.converter);
        if (path == Path::BeforeStart) start(&client);
        if (path != Path::AlreadyActive && path != Path::Early) {
            p.Wait(p.producerAttempts);
            assert(!p.producerReleases && !mock.read);
        }
        unsigned expected = 10000;
        if (path == Path::Paused) {
            p.blockProducer = false;
            p.Wait(p.producerReleases);
            Sleep(550);
            assert(p.active == 1 && !mock.read);
            r.OnTransportPlaybackState(179, true, 916);
        } else if (path == Path::Seek) {
            r.OnTransportSeekBegin(179);
            assert(r.OnTransportSeekCommit(179).paired);
            expected = 20000;
            enqueue(expected);
        } else if (path == Path::Disposed) {
            r.OnConverterDisposed(&next);
            add(&next, output, 33);
            p.blockProducer = false;
            Sleep(550);
            assert(p.active == 1 && !mock.read && !r.IsConverterBound(&next));
            r.OnAudioUnitInitialized(&p.unit, &next, rate, 2, 24, 33);
            start(&client);
            expected = 30000;
            enqueue(expected);
        }
        p.blockProducer = false;
        p.Wait(p.active, 2);
        assert(p.generation > old && !p.failed && mock.opens == 2 && mock.closes == 1);
        assert(r.IsConverterBound(&next) && !r.IsConverterBound(&p.converter));
        // No replacement callback is needed after the late Skip. Every
        // staged sample must survive, unless a newer operation retired it.
        for (unsigned offset = 0; offset < 6144; offset += 4) CheckPacket(expected + offset, 4, 4);
        r.Stop();
    }
}

void TestRecoveryDuringSeek() {
    using namespace ammod::handoff;
    RuntimeProbe p;
    p.Start();
    p.runtime.OnTransportPlaybackState(1, true, 914);
    p.Bind(true);
    const auto closes = handoffs.load();
    const auto busy = collisions.load();

    // Reproduce the release -> 311 ms drag -> late native start -> 500 ms
    // quiet window. The original close timer expired before activation.
    p.runtime.OnTransportSeekBegin(101);
    assert(window == Window::Seeking && handoffs == closes + 1);
    Sleep(311);
    assert(p.runtime.OnTransportSeekCommit(101).paired);
    assert(window == Window::Switching);
    Sleep(60);
    p.runtime.OnNativeClientStarted(&p.client, S_OK);
    assert(p.PushBlock() && p.PushBlock() && p.PushBlock());
    p.Wait(p.active, 2);
    assert(mock.opens == 2 && !p.failed);

    // A pause while the dragged output has no sink still needs the
    // original close ticket. A later commit must not postpone it again.
    p.runtime.OnTransportSeekBegin(102);
    assert(window == Window::Seeking && handoffs == closes + 2);
    p.runtime.OnTransportPlaybackState(103, false, 914);
    assert(window == Window::Released);
    assert(p.runtime.OnTransportSeekCommit(102).paired);
    p.runtime.OnNativeClientStarted(&p.client, S_OK);
    assert(window == Window::Released && handoffs == closes + 2);
    assert(p.PushBlock() && p.PushBlock() && p.PushBlock());
    Sleep(550);
    assert(p.active == 2 && !mock.ctx);

    // A real probe is still releasing COM resources. Neither a fresh
    // graph nor a paused sink may call Open or spend a driver retry.
    for (unsigned round = 0; round < 2; ++round) {
        if (round) {
            const auto releases = p.released.load();
            p.runtime.OnTransportPlaybackState(105, false, 914);
            p.Wait(p.released, releases + 1);
            assert(window == Window::Released && handoffs == closes + 3);
        }
        deferred.store(0);
        probing.store(true);
        p.runtime.OnTransportPlaybackState(104 + 2 * round, true, 914);
        for (unsigned i = 0; i < 8; ++i) assert(p.PushBlock());
        p.Wait(deferred, 3);
        assert(mock.opens == 2 + round && collisions == busy);
        probing.store(false);
        p.Wait(p.active, 3 + round);
        assert(mock.opens == 3 + round && collisions == busy && !p.failed);
    }
    p.runtime.Stop();
    assert(window == Window::Released);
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
        assert(!clock.seekPrefixFrames && !clock.seekPacketFrames && !clock.seekPrefillFrames);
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

void TestInitialDepthAfterSeek() {
    enum class Path { NewItem, SameItem, ChangedDuringSeek, OldDecoder, ReturnedItem, NoPacket };
    for (auto path : {Path::NewItem, Path::SameItem, Path::ChangedDuringSeek,
                      Path::OldDecoder, Path::ReturnedItem, Path::NoPacket}) {
        RuntimeProbe p;
        p.Start();
        auto& runtime = p.runtime;
        runtime.SetUiEnabled(true);
        mock.format = {44100, 24, 32, 0, 4, 7};
        auto encoded = p.source;
        auto decoded = p.output;
        encoded.formatId = 0x616C6163u;
        encoded.framesPerPacket = path == Path::NoPacket ? 0u : 4096u;
        encoded.sampleRate = decoded.sampleRate = 44100;
        const auto bind = [&](unsigned id) {
            runtime.OnAudioUnitInitialized(&p.unit, &p.converter, 44100, 2, 24, id);
            runtime.OnAudioUnitStarted(&p.unit);
        };
        const auto enqueue = [&](unsigned frames) {
            std::array<float, 4096> pcm{};
            ApplePcmBufferView buf{2, sizeof(pcm), pcm.data()};
            while (frames) {
                const auto count = frames < 2048 ? frames : 2048u;
                buf.dataByteSize = decoded.bytesPerFrame * count;
                assert(runtime.OnPcmOutput(&p.converter, decoded, {1, &buf}, count));
                frames -= count;
            }
        };
        const auto read = [&](unsigned revision, unsigned item) {
            int32_t pcm[8]{};
            uint32_t frames{}, end{};
            assert(mock.read && mock.read(mock.ctx, pcm, 4, &frames, &end) == S_OK);
            assert(frames == 4 && !end);
            mockSubmitted.store(frames);
            AudioCoreRuntime::PlaybackProgress clock{};
            assert(runtime.ReadPlaybackProgress(revision, item, clock));
            return clock;
        };

        // The old item's automatic restore completed 87 ms before the new
        // Playing notice. Its quiet window must still delay the new sink.
        runtime.OnTransportPlaybackState(18, true, 780);
        runtime.OnTransportSeekBegin(19);
        if (path == Path::ChangedDuringSeek) runtime.OnTransportPlaybackState(20, true, 784);
        if (path == Path::OldDecoder) runtime.OnConverterCreated(&p.converter, encoded, decoded, 1);
        const auto commit = GetTickCount64();
        const auto old = runtime.OnTransportSeekCommit(19);
        assert(old.paired && !old.measured && !old.initialFrames);
        if (path == Path::NewItem) Sleep(87);
        const unsigned item = path == Path::SameItem || path == Path::ReturnedItem ? 780 : 784;
        if (path == Path::ReturnedItem) runtime.OnTransportPlaybackState(22, true, 784);
        runtime.OnTransportPlaybackState(23, true, item);
        if (path != Path::OldDecoder) runtime.OnConverterCreated(&p.converter, encoded, decoded, 1);
        bind(1);
        enqueue(66150);
        runtime.OnNativeClientInitialized(&p.client, nullptr, AUDCLNT_SHAREMODE_EXCLUSIVE, 0, nullptr, S_OK);
        runtime.OnNativeClientStarted(&p.client, S_OK);
        p.Wait(p.active);
        assert(mock.openedAt >= commit + 500 && mock.opens == 1 && !p.failed);
        auto clock = read(23, item);
        assert(clock.seekEpoch == 19 && clock.submitted == 4 && !clock.seekPrefixFrames);
        if (path != Path::NewItem && path != Path::NoPacket) {
            assert(p.initialStatus == (path == Path::OldDecoder
                ? InitialDepthStatus::PreviousDecoder : InitialDepthStatus::Seek));
            assert(!p.initialFrames && !clock.seekPrefillFrames && !clock.seekPacketFrames);
            runtime.Stop();
            continue;
        }
        assert(p.initialStatus == (path == Path::NewItem
            ? InitialDepthStatus::Measured : InitialDepthStatus::MissingPacket));
        assert(p.initialFrames == 66150 && clock.seekPrefillFrames == 66150);
        assert(clock.seekPacketFrames == encoded.framesPerPacket);

        // A true pause closes the hardware. Repeated snapshots must not
        // replace the measured depth with the larger queue at resume.
        runtime.OnTransportPlaybackState(24, false, item);
        p.Wait(p.released);
        runtime.OnTransportPlaybackState(25, false, item);
        runtime.OnTransportPlaybackState(26, true, item);
        enqueue(8192);
        p.Wait(p.active, 2);
        assert(mock.opens == 2 && mock.closes == 1 && p.active == 2);
        assert(p.initialStatus == (path == Path::NewItem
            ? InitialDepthStatus::RetainedOnPause : InitialDepthStatus::Paused));
        clock = read(26, item);
        assert(clock.submitted == 8 && !clock.seekPrefixFrames &&
               !clock.seekPrefillFrames && !clock.seekPacketFrames);
        assert(clock.lyric.packet == encoded.framesPerPacket && !clock.lyric.carried);
        assert(clock.lyric.prefill == (path == Path::NewItem ? 66150u : 0u));

        // A later seek still needs an independently captured decoder prefix.
        runtime.OnTransportSeekBegin(61);
        runtime.OnConverterCreated(&p.converter, encoded, decoded, 2);
        bind(2);
        enqueue(83790);
        const auto q = runtime.OnTransportSeekCommit(61);
        assert(q.prefixMatched && q.discardedFrames == 83790 && q.initialStatus == p.initialStatus);
        assert(q.initialFrames == (path == Path::NewItem ? 66150u : 0u));
        enqueue(8192);
        p.Wait(p.active, 3);
        clock = read(26, item);
        assert(clock.seekEpoch == 61 && clock.seekPrefixFrames == 83790 &&
               clock.seekPrefillFrames == q.initialFrames && clock.submitted == 4 &&
               !clock.lyric.packet);
        if (path == Path::NewItem) {
            // A seek's discarded prefix is distinct from the retained
            // decoded timeline. It must not be added a second time.
            const auto released = p.released.load();
            runtime.OnTransportPlaybackState(62, false, item);
            p.Wait(p.released, released + 1);
            runtime.OnTransportPlaybackState(63, true, item);
            enqueue(8192);
            p.Wait(p.active, 4);
            clock = read(63, item);
            assert(clock.submitted == 8 && !clock.seekPrefixFrames &&
                   clock.lyric.prefix == 83790 && clock.lyric.prefill == 66150 &&
                   clock.lyric.packet == 4096 && !clock.lyric.carried);
            runtime.OnTransportPlaybackState(64, false, item);
            p.Wait(p.released, released + 2);
            assert(!runtime.OnNativeClientStopped(&p.client, S_OK));
            runtime.OnAudioUnitStopped(&p.unit);
            runtime.OnAudioUnitUninitialized(&p.unit, 2);
            bind(2);
            runtime.OnTransportPlaybackState(65, true, item);
            enqueue(8192);
            runtime.OnNativeClientInitialized(&p.client, nullptr, AUDCLNT_SHAREMODE_EXCLUSIVE, 0, nullptr, S_OK);
            runtime.OnNativeClientStarted(&p.client, S_OK);
            p.Wait(p.active, 5);
            clock = read(65, item);
            assert(clock.submitted == 4 && clock.seekEpoch == 61 &&
                   clock.lyric.prefix == 83790 && clock.lyric.prefill == 66150 &&
                   clock.lyric.packet == 4096 && clock.lyric.carried == 8);
            runtime.OnNativeClientReset(&p.client, S_OK);
            assert(runtime.ReadPlaybackProgress(65, item, clock) && !clock.lyric.packet);
        }
        runtime.Stop();
    }
}

void TestManualLyricHandoff() {
    using Status = AudioCoreRuntime::ManualClockStatus;
    enum class Path { Good, Consumed, Reset, Repeated, EarlyItem, NoArm, Descriptor };
    for (auto path : {Path::Good, Path::Consumed, Path::Reset, Path::Repeated,
                      Path::EarlyItem, Path::NoArm, Path::Descriptor}) {
        RuntimeProbe p;
        p.Start();
        auto& r = p.runtime;
        r.SetUiEnabled(true);
        mock.format = {44100, 24, 32, 0, 512, 551};
        auto encoded = p.source, decoded = p.output;
        encoded.formatId = 0x716C6163u;
        encoded.framesPerPacket = 4096;
        encoded.sampleRate = decoded.sampleRate = 44100;
        const auto bind = [&](unsigned observation) {
            r.OnConverterCreated(&p.converter, encoded, decoded, observation,
                observation == 65 && path == Path::Descriptor
                    ? ConverterDiscovery::Description : ConverterDiscovery::Created);
            r.OnAudioUnitInitialized(&p.unit, &p.converter, 44100, 2, 24, observation);
            r.OnAudioUnitStarted(&p.unit);
        };
        const auto start = [&](unsigned opens) {
            r.OnNativeClientInitialized(&p.client, nullptr, AUDCLNT_SHAREMODE_EXCLUSIVE, 0, nullptr, S_OK);
            r.OnNativeClientStarted(&p.client, S_OK);
            p.Wait(p.active, opens);
        };
        const auto submit = [](unsigned periods) {
            int32_t pcm[1024]{};
            while (periods--) {
                uint32_t frames{}, end{};
                assert(mock.read(mock.ctx, pcm, 512, &frames, &end) == S_OK && frames == 512 && !end);
                mockSubmitted.fetch_add(frames);
            }
        };
        // The first binding stays 1515 while the old device crosses two
        // independently observed gapless tails. Then Skip targets 1517.
        r.OnTransportPlaybackState(1, true, 1515);
        bind(64);
        for (int i = 0; i < 3; ++i) assert(p.PushBlock(decoded));
        start(1);
        const auto old = p.generation.load();
        submit(11);
        for (unsigned i = 0; i < 2; ++i) {
            assert(r.OnStreamingProducerEndOfStream(&p.converter));
            assert(p.PushBlock(decoded));
            r.OnTransportPlaybackState(i + 2, true, 1516 + i);
            submit(4);
        }
        AudioCoreRuntime::PlaybackProgress progress{};
        assert(r.ReadPlaybackProgress(3, 1517, progress) && progress.boundary == 8192);
        if (path != Path::NoArm) r.OnTransportSkipArm(1068);
        assert(r.OnNativeClientStopped(&p.client, S_OK) == &p.converter);
        r.OnAudioUnitStopped(&p.unit);
        r.OnAudioUnitUninitialized(&p.unit, 64);
        r.OnConverterDisposed(&p.converter);
        bind(65);
        for (unsigned i = 0; i < 32; ++i) assert(p.PushBlock(decoded));
        std::array<float, 2 * 614> zeros{};
        ApplePcmBufferView b{2, sizeof(zeros), zeros.data()};
        assert(r.OnPcmOutput(&p.converter, decoded, {1, &b}, 614));
        start(2);
        assert(p.generation == old + 1 && p.initialStatus == InitialDepthStatus::Measured &&
               p.initialFrames == 66150 && p.item == 1517);
        if (path == Path::Consumed) submit(1);
        Status ack{}, next{};
        if (path == Path::EarlyItem) r.OnTransportPlaybackState(1069, true, 1519, &next);
        if (path != Path::NoArm) r.OnTransportSkip(1068, &ack);
        if (path == Path::Reset) r.OnNativeClientReset(&p.client, S_OK);
        if (path == Path::Repeated) r.OnTransportPlaybackState(1069, true, 1517, &next);
        if (path != Path::EarlyItem) r.OnTransportPlaybackState(1070, true, 1519, &next);
        else r.OnTransportPlaybackState(1070, true, 1519);
        if (path != Path::Consumed) submit(1);
        assert(r.ReadPlaybackProgress(1070, 1519, progress));
        assert(progress.submitted == 512 && !progress.boundary && !progress.seekPacketFrames &&
               p.item == 1517 && p.active == 2 && mock.opens == 2 && mock.closes == 1);
        if (path == Path::Good) {
            assert(ack == Status::Confirmed && next == Status::Accepted);
            assert(progress.lyric.packet == 4096 && progress.lyric.prefill == 66150 &&
                   !progress.lyric.carried && !progress.lyric.prefix);
        } else {
            assert(!progress.lyric.packet);
            if (path == Path::Consumed) assert(next == Status::Consumed);
            if (path == Path::Reset) assert(next == Status::Decoder);
            if (path == Path::Repeated) assert(next == Status::Changed);
            if (path == Path::EarlyItem) assert(next == Status::NotConfirmed);
            if (path == Path::Descriptor) assert(ack == Status::NoCandidate);
        }
        r.Stop();
    }
}

void TestLatePlayingDepth() {
    enum class Path { Clean, SameRate, Descriptor, Submitted, Reset, Expired, Repeated, Seek, Paused,
                      Resume, Replaced, Interrupted };
    for (auto path : {Path::Clean, Path::SameRate, Path::Descriptor, Path::Submitted,
                      Path::Reset, Path::Expired, Path::Repeated, Path::Seek, Path::Paused,
                      Path::Resume, Path::Replaced, Path::Interrupted}) {
        RuntimeProbe p;
        p.Start();
        auto& runtime = p.runtime;
        runtime.SetUiEnabled(true);
        runtime.OnTransportPlaybackState(1, true, 829);
        auto encoded = p.source;
        auto decoded = p.output;
        encoded.formatId = 0x616C6163u;
        encoded.framesPerPacket = 4096;
        const auto bind = [&](unsigned observation, unsigned rate, unsigned frames) {
            mock.format = {rate, 24, 32, 0, 4, 7};
            encoded.sampleRate = decoded.sampleRate = rate;
            runtime.OnConverterCreated(&p.converter, encoded, decoded, observation,
                path == Path::Descriptor && observation == 3
                    ? ConverterDiscovery::Description : ConverterDiscovery::Created);
            runtime.OnAudioUnitInitialized(&p.unit, &p.converter, rate, 2, 24, observation);
            runtime.OnAudioUnitStarted(&p.unit);
            std::array<float, 4096> pcm{};
            ApplePcmBufferView buf{2, sizeof(pcm), pcm.data()};
            while (frames) {
                const auto count = frames < 2048 ? frames : 2048u;
                buf.dataByteSize = decoded.bytesPerFrame * count;
                const bool accepted = runtime.OnPcmOutput(&p.converter, decoded, {1, &buf}, count);
                if (!accepted)
                    std::fprintf(stderr, "late depth: path=%u bind=%u remaining=%u\n",
                                 static_cast<unsigned>(path), observation, frames);
                assert(accepted);
                frames -= count;
            }
        };
        const auto start = [&](unsigned count) {
            runtime.OnNativeClientInitialized(&p.client, nullptr, AUDCLNT_SHAREMODE_EXCLUSIVE, 0, nullptr, S_OK);
            runtime.OnNativeClientStarted(&p.client, S_OK);
            p.Wait(p.active, count);
            assert(!p.failed && mock.opens == count);
        };
        const auto submit = [] {
            int32_t pcm[8]{};
            uint32_t frames{}, end{};
            assert(mock.read(mock.ctx, pcm, 4, &frames, &end) == S_OK && frames == 4 && !end);
            mockSubmitted.store(frames);
        };
        bind(1, 48000, 62400);
        start(1);
        assert(p.initialFrames == 62400);
        unsigned opens = 1;
        if (path == Path::Clean || path == Path::Resume) {
            // An automatic seek on the previous item was still the last
            // known transport when the next converter opened.
            runtime.OnTransportSeekBegin(62);
            assert(runtime.OnTransportSeekCommit(62).initialFrames == 62400);
            // Commit already rebound the surviving unit and converter.
            for (unsigned i = 0; i < 4; ++i) assert(p.PushBlock());
            p.Wait(p.active, ++opens);
            assert(p.initialStatus == InitialDepthStatus::Seek);
        }
        submit();
        const auto oldMedia = p.generation.load();
        if (path == Path::Clean) runtime.OnTransportSkipArm(80);
        // Native Stop waited for a missing producer EOF. Dispose, rather
        // than the successful-EOS path, then retired this generation.
        assert(runtime.OnNativeClientStopped(&p.client, S_OK) == &p.converter);
        runtime.OnAudioUnitStopped(&p.unit);
        runtime.OnAudioUnitUninitialized(&p.unit, 2);
        runtime.OnConverterDisposed(&p.converter);
        assert(ammod::handoff::window == ammod::handoff::Window::Switching);
        const unsigned rate = path == Path::SameRate ? 48000 : 44100;
        bind(3, rate, 66150);
        start(++opens);
        assert(p.generation == oldMedia + 1 && !p.item);
        if (path != Path::SameRate && path != Path::Descriptor)
            assert(p.initialStatus == InitialDepthStatus::AwaitingNewItem && !p.initialFrames);
        if (path == Path::Submitted) submit();
        if (path == Path::Reset) runtime.OnNativeClientReset(&p.client, S_OK);
        if (path == Path::Expired) Sleep(300);
        if (path == Path::Repeated) runtime.OnTransportPlaybackState(86, true, 829);
        if (path == Path::Paused) runtime.OnTransportPlaybackState(86, false, 829);
        if (path == Path::Seek) runtime.OnTransportSeekBegin(86);
        runtime.OnTransportPlaybackState(87, true, 914);
        // A stale confirmation after the new rate's verified Playing must
        // not erase the successor's independently proven lyric origin.
        if (path == Path::Clean) runtime.OnTransportSkip(80);
        const bool resume = path == Path::Resume || path == Path::Replaced || path == Path::Interrupted;
        if (path == Path::Clean || resume) {
            // A verified late item may time lyrics. It must never grant a
            // format identity or a regular sq1 origin to the old binding.
            submit();
            AudioCoreRuntime::PlaybackProgress clock{};
            assert(runtime.ReadPlaybackProgress(87, 914, clock));
            assert(clock.submitted == 4 && !clock.seekPrefillFrames &&
                   !clock.seekPrefixFrames && !clock.seekPacketFrames && !p.item);
            assert(clock.lyric.packet == 4096 && clock.lyric.prefill == 66150 &&
                   !clock.lyric.prefix && !clock.lyric.carried);
        }
        if (resume) {
            // Reproduce status 13 -> 4: late 48 -> 44.1 kHz item, long
            // pause (uninitialize), then a short pause and another long
            // pause. A change of registration or interrupted prefix fails
            // closed even when Apple reuses the converter address and PQI.
            auto pause = [&](unsigned revision, bool unload) {
                const auto released = p.released.load();
                runtime.OnTransportPlaybackState(revision, false, 914);
                p.Wait(p.released, released + 1);
                if (unload) {
                    assert(!runtime.OnNativeClientStopped(&p.client, S_OK));
                    runtime.OnAudioUnitStopped(&p.unit);
                    runtime.OnAudioUnitUninitialized(&p.unit, 3);
                }
            };
            auto reopen = [&](unsigned revision) {
                runtime.OnAudioUnitInitialized(&p.unit, &p.converter, rate, 2, 24, 3);
                runtime.OnAudioUnitStarted(&p.unit);
                runtime.OnTransportPlaybackState(revision, true, 914);
                for (unsigned i = 0; i < 8; ++i) assert(p.PushBlock(decoded));
                start(++opens);
                submit();
            };
            // Recreate the observed frame counts with synthetic silence,
            // including a partly consumed block at each unload. The mock
            // device count restarts at every Open, unlike the media cursor.
            const auto advance = [&](unsigned captured, unsigned submitted) {
                auto produced = runtime.Coordinator().Stats().capturedFrames;
                std::array<float, 4096> zero{};
                ApplePcmBufferView b{2, sizeof(zero), zero.data()};
                int32_t pcm[1024]{};
                while (produced < captured || mockSubmitted.load() < submitted) {
                    if (produced < captured && runtime.Coordinator().PendingSourceFrames() < 65536) {
                        auto n = static_cast<unsigned>(std::min<std::uint64_t>(2048, captured - produced));
                        b.dataByteSize = n * decoded.bytesPerFrame;
                        assert(runtime.OnPcmOutput(&p.converter, decoded, {1, &b}, n));
                        produced += n;
                    }
                    if (mockSubmitted.load() < submitted) {
                        const auto n = static_cast<unsigned>(
                            std::min<std::uint64_t>(512, submitted - mockSubmitted.load()));
                        uint32_t frames{}, end{};
                        assert(mock.read(mock.ctx, pcm, n, &frames, &end) == S_OK && frames == n && !end);
                        mockSubmitted.fetch_add(n);
                    } else {
                        assert(produced == captured || runtime.Coordinator().PendingSourceFrames() < 65536);
                    }
                }
                assert(runtime.Coordinator().Stats().capturedFrames == captured);
            };
            constexpr unsigned firstDelivered = 927232;
            constexpr unsigned firstPending = 943711 - firstDelivered;
            if (path == Path::Resume) advance(943711, firstDelivered);
            pause(88, true);
            if (path == Path::Replaced) {
                runtime.OnConverterDisposed(&p.converter);
                runtime.OnConverterCreated(&p.converter, encoded, decoded, 3);
            }
            if (path == Path::Interrupted) runtime.OnConverterReset(&p.converter);
            reopen(89);
            AudioCoreRuntime::PlaybackProgress clock{};
            assert(runtime.ReadPlaybackProgress(89, 914, clock));
            assert(clock.media == oldMedia + 2 && clock.submitted == 4 && !clock.seekPacketFrames);
            if (path != Path::Resume) {
                assert(!clock.lyric.packet);
                runtime.Stop();
                continue;
            }
            assert(p.initialStatus == InitialDepthStatus::Paused && !p.initialFrames);
            assert(clock.lyric.packet == 4096 && clock.lyric.prefill == 66150 &&
                   !clock.lyric.prefix && clock.lyric.carried == firstDelivered);
            assert(runtime.Coordinator().Stats().capturedFrames == firstPending + 8 * 2048);
            advance(firstPending + 969823, 953344);
            pause(90, false);
            runtime.OnTransportPlaybackState(91, true, 914);
            assert(p.PushBlock(decoded));
            p.Wait(p.active, ++opens);
            submit();
            assert(runtime.ReadPlaybackProgress(91, 914, clock));
            assert(clock.media == oldMedia + 2 && clock.submitted == 953344 + 4 &&
                   clock.lyric.carried == firstDelivered && clock.lyric.packet == 4096);
            constexpr unsigned secondDelivered = 953344 + 285184;
            constexpr unsigned secondPending = firstPending + 1247030 - secondDelivered;
            advance(firstPending + 1247030, 285184);
            assert(runtime.ReadPlaybackProgress(91, 914, clock));
            assert(clock.submitted == secondDelivered && clock.lyric.carried == firstDelivered);
            pause(92, true);
            reopen(93);
            assert(runtime.ReadPlaybackProgress(93, 914, clock));
            assert(clock.media == oldMedia + 3 && clock.submitted == 4 &&
                   clock.lyric.carried == firstDelivered + secondDelivered && clock.lyric.packet == 4096);
            assert(runtime.Coordinator().Stats().capturedFrames == secondPending + 8 * 2048);
            // The third generation ends mid-block. lc1 still describes its
            // own tail, including the replayable suffix of the second.
            constexpr unsigned thirdTail = secondPending + 8358164;
            advance(thirdTail, secondPending + 8357112);
            assert(runtime.ReadPlaybackProgress(93, 914, clock));
            assert(clock.lyric.carried + clock.submitted == 2190741 + 8357112);
            assert(runtime.OnStreamingProducerEndOfStream(&p.converter));
            assert(p.PushBlock(decoded));
            advance(thirdTail + 2048, thirdTail + 512);
            assert(runtime.ReadPlaybackProgress(93, 914, clock));
            assert(clock.boundary == thirdTail && !clock.lyric.packet);
            runtime.OnTransportPlaybackState(94, true, 915);
            assert(runtime.ReadPlaybackProgress(94, 915, clock) && !clock.lyric.packet &&
                   clock.boundary == thirdTail);
            runtime.OnTransportPlaybackState(95, true, 914);
            assert(runtime.ReadPlaybackProgress(95, 914, clock) && !clock.lyric.packet);
            runtime.Stop();
            continue;
        }
        if (path != Path::Clean && path != Path::Seek && path != Path::Paused) {
            if (path != Path::Submitted) submit();
            AudioCoreRuntime::PlaybackProgress clock{};
            assert(runtime.ReadPlaybackProgress(87, 914, clock) && !clock.lyric.packet);
        }
        runtime.OnTransportSeekBegin(102);
        bind(4, rate, 83790);
        const auto q = runtime.OnTransportSeekCommit(102);
        assert(q.paired && q.initialFrames == (path == Path::Clean ? 66150u : 0u));
        if (path == Path::Clean) {
            assert(q.initialStatus == InitialDepthStatus::LateItemDepth &&
                   q.prefixMatched && q.discardedFrames == 83790);
            // Without a proven running output a superseding seek cannot
            // borrow the delayed measurement again.
            runtime.OnTransportSeekBegin(113);
            assert(!runtime.OnTransportSeekCommit(113).initialFrames);
        }
        runtime.Stop();
    }
}

void TestSeekAlignment() {
    // Different sample rates, absolute volume and startup silence. The
    // synthetic envelope repeats only when explicitly testing ambiguity.
    enum class Input { Unique, DelayedStart, Repeating, Silent, Cut, WrongOwner, Stale, NewClient };
    auto sample = [](int ms, Input input) {
        if (input == Input::Silent || ms < 0) return 0.f;
        if (input == Input::Repeating) ms %= 35;
        auto x = 1664525u * static_cast<unsigned>(ms) + 1013904223u;
        x ^= x >> 13;
        x *= 2246822519u;
        return .04f + (x % 1000u) * .0004f;
    };
    for (const auto input : {Input::Unique, Input::DelayedStart, Input::Repeating, Input::Silent, Input::Cut,
                              Input::WrongOwner, Input::Stale, Input::NewClient}) {
        for (const int lag : {-29, 23, 303, 414, 460}) {
            SeekAlignment a;
            int client{}, other{};
            a.Begin(91, 15);
            a.Initialize(&client, 384000);
            std::array<float, 768> block{};
            const ApplePcmFormatView format{kAppleLinearPcm, kAppleFormatFlagIsFloat,
                                            8, 1, 8, 2, 32, 176400};
            // The shorter decoder window can already confirm the first
            // match even when the software side has produced all 560 ms.
            const int decodedMs = input == Input::DelayedStart ? 1150 : 1310;
            for (int ms = 0; ms < decodedMs; ++ms) {
                block.fill(sample(ms, input));
                const unsigned frames = (ms + 1) * 176400 / 1000 - ms * 176400 / 1000;
                ApplePcmBufferView b{2, frames * 8, block.data()};
                a.Source(15, format, {1, &b}, frames); // retired decoder
                a.Source(16, format, {1, &b}, frames);
            }
            std::uint32_t trim{};
            using Result = SeekAlignment::Result;
            UINT32 initialPadding{};
            for (int ms = 0; ms < 560; ++ms) {
                if (input == Input::DelayedStart) {
                    if (ms == 22) {
                        // The pump starts before the control notification.
                        // One refill must not change the saved start edge.
                        SoftwareRenderBuffer buffer(384000, 22 * 384);
                        const auto commit = [&](UINT32 frames) {
                            assert(buffer.Acquire(&client, frames) == S_OK);
                            assert(buffer.Commit(&client, frames, AUDCLNT_BUFFERFLAGS_SILENT) == S_OK);
                        };
                        commit(22 * 384);
                        assert(buffer.Start(&initialPadding) == S_OK);
                        buffer.Tick();
                        commit(10 * 384);
                        assert(initialPadding == 22 * 384 && buffer.Position() == 10 * 384);
                    }
                    if (ms == 32) a.Start(&client, initialPadding);
                } else if (ms == 22) a.Start(&client);
                if (ms == 200) assert(a.Measure(91, 16, 176400, &client, trim) == Result::Waiting);
                const auto shifted = lag + ms + (input == Input::Cut && ms >= 300 ? 50 : 0);
                block.fill(sample(shifted, input) * .17f);
                a.Software(&client, ms < 52 ? nullptr : block.data(), 384);
            }
            if (input == Input::NewClient) a.Initialize(&other, 384000);
            auto status = a.Measure(input == Input::Stale ? 92 : 91,
                                    input == Input::WrongOwner ? 17 : 16, 176400, &client, trim);
            if (input == Input::Unique || input == Input::DelayedStart) {
                assert(status == Result::Measured);
                assert(trim == static_cast<unsigned>(std::max(0, lag + 27) * 176.4 + .5));
            } else assert(status == Result::Rejected);
            a.Stop();
            assert(a.Measure(91, 16, 176400, &client, trim) == Result::Rejected);
        }
    }
}

// Preserve the millisecond envelope used by alignment and tag every sample
// within that millisecond so that a one-frame repeat or gap is observable.
int32_t SeekSample(unsigned frame) {
    const auto key = (frame / 48 + 8257u) * 1500450271u;
    return static_cast<int32_t>((1 + ((key ^ (key >> 15)) * 323837u) % 1024) * 2048 + frame % 48);
}

void ReadSeekSamples(unsigned first, unsigned count) {
    assert(count % 4 == 0);
    for (unsigned offset = 0; offset < count; offset += 4) {
        int32_t output[8]{};
        uint32_t frames{}, end{};
        assert(mock.read && mock.read(mock.ctx, output, 4, &frames, &end) == S_OK && frames == 4 && !end);
        for (unsigned i = 0; i < frames; ++i) {
            const auto code = SeekSample(first + offset + i) * 256;
            assert(output[2 * i] == code && output[2 * i + 1] == code);
        }
        mockSubmitted.fetch_add(frames);
    }
}

enum class SeekPause { None, BeforePoll, Reopen, Reset, Cursor, Replaced, Seek };

void CheckPausedSeekPackets(RuntimeProbe& p, const ApplePcmFormatView& encoded,
                            unsigned prefix, SeekPause path) {
    auto& r = p.runtime;
    constexpr unsigned packet = 4096, staged = 3 * packet;
    constexpr unsigned original = 48 * 1380, first = 10000;
    const auto media = p.generation.load();
    const auto enqueue = [&](unsigned start, unsigned count) {
        std::array<float, packet * 2> pcm{};
        ApplePcmBufferView buf{2, sizeof(pcm), pcm.data()};
        for (unsigned offset = 0; offset < count; offset += packet) {
            assert(!r.ShouldDeferPcmPull(&p.converter, packet));
            for (unsigned i = 0; i < packet; ++i) {
                pcm[2 * i] = static_cast<float>(start + offset + i + 1) / 8388608.f;
                pcm[2 * i + 1] = -pcm[2 * i];
            }
            assert(r.OnPcmOutput(&p.converter, p.output, {1, &buf}, packet));
        }
    };
    const auto read = [](unsigned start, unsigned count) {
        for (unsigned offset = 0; offset < count; offset += 4) {
            CheckPacket(start + offset, 4, 4);
            mockSubmitted.fetch_add(4);
        }
    };
    const auto pause = [&](unsigned revision) {
        const auto released = p.released.load();
        r.OnTransportPlaybackState(revision, false, 101);
        p.Wait(p.released, released + 1);
        assert(!r.OnNativeClientStopped(&p.client, S_OK));
        r.OnAudioUnitStopped(&p.unit);
        r.OnAudioUnitUninitialized(&p.unit, 1);
        assert(!r.IsConverterBound(&p.converter) && !mock.read);
    };
    const auto bind = [&](unsigned revision) {
        r.OnAudioUnitInitialized(&p.unit, &p.converter, 48000, 2, 24, 1);
        r.OnAudioUnitStarted(&p.unit);
        r.OnTransportPlaybackState(revision, true, 101);
        r.OnNativeClientInitialized(&p.client, nullptr, AUDCLNT_SHAREMODE_SHARED, 0, nullptr, S_OK, 48000);
        r.OnNativeClientStarted(&p.client, S_OK);
    };
    const auto check = [&](unsigned revision, unsigned carried, unsigned submitted) {
        AudioCoreRuntime::PlaybackProgress clock{};
        assert(r.ReadPlaybackProgress(revision, 101, clock));
        assert(clock.media == media + p.active.load() - 1 && clock.seekEpoch == 2 &&
               clock.submitted == submitted && !clock.boundary && !clock.gapless.carried);
        assert(clock.lyric.packet == packet && clock.lyric.trim == 330u * 48u &&
               clock.lyric.prefix == prefix && !clock.lyric.prefill && clock.lyric.carried == carried);
    };

    // Only 16 frames of the first retained block reached the old endpoint.
    // Three full decoder callbacks arrive before Initialize on the same unit.
    pause(3);
    p.blockProducer = true;
    enqueue(first, staged);
    if (path != SeekPause::Reopen) {
        if (path == SeekPause::Reset) r.OnConverterReset(&p.converter);
        if (path == SeekPause::Cursor) r.OnConverterCursorChanged(&p.converter);
        if (path == SeekPause::Replaced) {
            r.OnConverterDisposed(&p.converter);
            r.OnConverterCreated(&p.converter, encoded, p.output, 1);
        }
        if (path == SeekPause::Seek) {
            r.OnTransportSeekBegin(4);
            assert(r.OnTransportSeekCommit(4).paired);
        }
        p.blockProducer = false;
        bind(5);
        constexpr unsigned fresh = 50000;
        enqueue(fresh, staged);
        p.Wait(p.active, 2);
        read(fresh, staged);
        assert(r.Coordinator().Stats().capturedFrames == staged && !r.Coordinator().PendingSourceFrames());
        AudioCoreRuntime::PlaybackProgress clock{};
        assert(r.ReadPlaybackProgress(5, 101, clock) && clock.submitted == staged);
        assert(!clock.lyric.packet && !clock.lyric.carried && !clock.lyric.trim &&
               !clock.seekTrim && !clock.gapless.carried);
        return;
    }

    const auto attempts = p.producerAttempts.load(), releases = p.producerReleases.load();
    bind(4);
    p.Wait(p.producerAttempts, attempts + 1);
    assert(p.producerReleases == releases && !r.IsConverterBound(&p.converter) && !mock.read);
    p.blockProducer = false;
    p.Wait(p.active, 2);
    assert(p.producerAttempts > attempts + 1 && p.producerReleases == releases + 1);
    const auto unread = original - prefix - 16;
    assert(r.Coordinator().Stats().capturedFrames == unread + staged);
    // Activation needs no fresh callback. The next one must follow the
    // restored suffix and all three packets, even after one denied lease.
    enqueue(first + staged, packet);
    ReadSeekSamples(prefix + 16, 4);
    check(4, 16, 4);
    ReadSeekSamples(prefix + 20, unread - 4);
    read(first, 4);
    check(4, 16, unread + 4);

    // Unload again four frames into the first pre-initialize packet.
    // Do not re-add the old suffix or the rest of this packet to carried.
    pause(5);
    enqueue(first + staged + packet, staged);
    bind(6);
    p.Wait(p.active, 3);
    constexpr unsigned remaining = staged + packet - 4;
    assert(r.Coordinator().Stats().capturedFrames == remaining + staged);
    read(first + 4, remaining + staged);
    assert(!r.Coordinator().PendingSourceFrames() && !p.failed);
    check(6, original - prefix + 4, remaining + staged);
    // Simulate three device periods of waiting with the same decoder.
    // The generic continuity counter must still advance. Only a recovered
    // zero-read wait may re-attest the original trim and prior media.
    AudioCoreRuntime::PlaybackProgress pos{};
    mockSilence.store(12);
    mockSourceWait.store(1);
    assert(!r.ReadPlaybackProgress(6, 101, pos));
    for (const auto phase : {2u, 4u, 5u}) {
        mockSourceWait.store(phase);
        assert(r.ReadPlaybackProgress(6, 101, pos) && !pos.lyric.packet);
    }
    mockSourceWait.store(3);
    mockSubmitted.fetch_sub(4);
    assert(r.ReadPlaybackProgress(6, 101, pos) && !pos.lyric.packet);
    mockSubmitted.fetch_add(4);
    assert(r.ReadPlaybackProgress(6, 101, pos) && pos.continuity == 14);
    check(6, original - prefix + 4, remaining + staged);
    mockSourceWait.store(0);
    mockSilence.store(0);
}

void TestSeekAlignmentRuntime(bool prefix, SeekPause path = SeekPause::None) {
    RuntimeProbe p;
    p.Start(S_OK, path == SeekPause::Reopen);
    mock.format = {48000, 24, 32, 0, 4, 7};
    auto& r = p.runtime;
    r.SetUiEnabled(true);
    r.OnTransportPlaybackState(1, true, 101);
    r.OnTransportSeekBegin(2);
    auto encoded = p.source;
    encoded.formatId = 0x616C6163u;
    encoded.framesPerPacket = 4096;
    r.OnConverterCreated(&p.converter, encoded, p.output, 1);
    const auto bind = [&] {
        r.OnAudioUnitInitialized(&p.unit, &p.converter, 48000, 2, 24, 1);
        r.OnAudioUnitStarted(&p.unit);
    };
    std::array<float, 96> pcm{};
    // Generate exact 24-bit source codes. Decimal amplitudes can introduce
    // fractional PCM values that the bit-perfect mock correctly rejects.
    const auto synth = [&](unsigned t) {
        for (unsigned i = 0; i < 48; ++i)
            pcm[2 * i] = pcm[2 * i + 1] = static_cast<float>(SeekSample(48 * t + i)) / 8388608.f;
    };
    const auto emit = [&](unsigned begin, unsigned end) {
        std::array<float, 96 * 20> block{};
        ApplePcmBufferView packet{2, sizeof(block), block.data()};
        for (auto ms = begin; ms < end; ms += 20) {
            for (unsigned i = 0; i < 20; ++i) {
                synth(ms + i);
                std::copy(pcm.begin(), pcm.end(), block.begin() + i * pcm.size());
            }
            assert(r.OnPcmOutput(&p.converter, p.output, {1, &packet}, 960));
        }
    };
    const auto discarded = prefix ? 200u : 0u;
    if (prefix) {
        bind();
        emit(0, discarded);
    }
    const auto q = r.OnTransportSeekCommit(2);
    assert(q.paired && q.prefixMatched == prefix && q.discardedFrames == 48 * discarded);
    if (!prefix) bind();
    r.OnNativeClientInitialized(&p.client, nullptr, AUDCLNT_SHAREMODE_SHARED, 0, nullptr, S_OK, 48000);
    r.OnSoftwareFrames(&p.client, nullptr, 22 * 48);
    r.OnNativeClientStarted(&p.client, S_OK);
    emit(discarded, 1380);
    p.Wait(p.active);
    AudioCoreRuntime::PlaybackProgress clock{};
    const auto poll = [&](unsigned expected) {
        ReadSeekSamples(48 * discarded + expected - 4, 4);
        assert(r.ReadPlaybackProgress(1, 101, clock));
        assert(clock.seekEpoch == 2 && clock.media == p.generation.load() &&
               clock.submitted == expected && !clock.boundary && !clock.seekPrefillFrames);
    };
    const auto software = [&](unsigned begin, unsigned end) {
        for (auto ms = begin; ms < end; ++ms) {
            synth(ms + 303);
            r.OnSoftwareFrames(&p.client, pcm.data(), 48);
        }
    };
    poll(4);
    assert(!clock.seekTrim && !clock.seekPacketFrames && !clock.seekPrefixFrames);
    software(22, 399);
    poll(8);
    assert(!clock.seekTrim && !clock.seekPacketFrames && !clock.seekPrefixFrames);
    software(399, 400);
    if (path == SeekPause::BeforePoll) {
        // No intervening ReadPlaybackProgress: pause is the first consumer
        // to see the complete pair. Reopen the same decoder without a seek.
        const auto released = p.released.load();
        r.OnTransportPlaybackState(3, false, 101);
        p.Wait(p.released, released + 1);
        assert(!r.OnNativeClientStopped(&p.client, S_OK));
        r.OnAudioUnitStopped(&p.unit);
        r.OnAudioUnitUninitialized(&p.unit, 1);
        bind();
        r.OnTransportPlaybackState(4, true, 101);
        emit(1380, 1680);
        r.OnNativeClientInitialized(&p.client, nullptr, AUDCLNT_SHAREMODE_SHARED, 0, nullptr, S_OK, 48000);
        r.OnNativeClientStarted(&p.client, S_OK);
        p.Wait(p.active, 2);
        ReadSeekSamples(48 * discarded + 8, 4);
        assert(r.ReadPlaybackProgress(4, 101, clock));
        assert(clock.lyric.packet == 4096 && clock.lyric.trim == 330u * 48u);
        assert(clock.lyric.prefix == 48 * discarded && !clock.lyric.prefill);
        assert(clock.lyric.carried == 8);
        r.Stop();
        return;
    }
    for (int repeat = 0; repeat < 2; ++repeat) {
        if (repeat) software(400, 560);
        poll(repeat ? 16 : 12);
        assert(clock.seekTrim == 330u * 48u && clock.seekPacketFrames == 4096);
        assert(clock.seekPrefixFrames == 48 * discarded);
    }
    if (path == SeekPause::None) {
        r.OnConverterReset(&p.converter);
        poll(20);
        assert(!clock.seekTrim && !clock.seekPacketFrames && !clock.seekPrefixFrames);
    } else {
        CheckPausedSeekPackets(p, encoded, 48 * discarded, path);
    }
    r.Stop();
}

void TestSeekOrigin() {
    enum class Path {
        Continuous, NoPacketSize, ResetBefore, ResetAfter, ReusedBinding, Rejected,
        NativeReset, RefreshOnly, RateMismatch, ChangedItem, ChangedBinding, AlacConfigured,
        EarlyRestore
    };
    for (const auto path : {Path::Continuous, Path::NoPacketSize, Path::ResetBefore,
            Path::ResetAfter, Path::ReusedBinding, Path::Rejected, Path::NativeReset,
            Path::RefreshOnly, Path::RateMismatch, Path::ChangedItem, Path::ChangedBinding,
            Path::AlacConfigured, Path::EarlyRestore}) {
        RuntimeProbe p;
        p.Start();
        mock.format = {44100, 24, 32, 0, 4, 7};
        auto encoded = p.source;
        auto decoded = p.output;
        encoded.formatId = path == Path::NoPacketSize ? 0x716C6163u : 0x616C6163u;
        encoded.framesPerPacket = path == Path::NoPacketSize ? 0u : 4096u;
        encoded.sampleRate = decoded.sampleRate = 44100;
        auto& runtime = p.runtime;
        runtime.SetUiEnabled(true);
        const auto bind = [&](unsigned observation, bool refresh = false) {
            runtime.OnConverterCreated(&p.converter, encoded, decoded, observation,
                refresh ? ConverterDiscovery::Description :
                path == Path::AlacConfigured ? ConverterDiscovery::AlacConfigured : ConverterDiscovery::Created);
            runtime.OnAudioUnitInitialized(&p.unit, &p.converter, decoded.sampleRate, 2, 24, observation);
            runtime.OnAudioUnitStarted(&p.unit);
        };
        const auto enqueue = [&](unsigned frames) {
            std::array<float, 4096> pcm{};
            ApplePcmBufferView buf{2, sizeof(pcm), pcm.data()};
            while (frames) {
                const auto count = frames < 2048 ? frames : 2048u;
                buf.dataByteSize = decoded.bytesPerFrame * count;
                assert(runtime.OnPcmOutput(&p.converter, decoded, {1, &buf}, count));
                frames -= count;
            }
        };
        const auto submit = [] {
            int32_t pcm[8]{};
            uint32_t frames{}, end{};
            assert(mock.read && mock.read(mock.ctx, pcm, 4, &frames, &end) == S_OK);
            assert(frames == 4 && !end);
            mockSubmitted.store(frames);
        };
        const auto latePlaying = path == Path::NoPacketSize;
        if (!latePlaying) runtime.OnTransportPlaybackState(1, true, 101);
        bind(1);
        enqueue(9001); // deliberately distinct from device period and seek prefix
        runtime.OnNativeClientInitialized(&p.client, nullptr, AUDCLNT_SHAREMODE_EXCLUSIVE, 0, nullptr, S_OK);
        runtime.OnNativeClientStarted(&p.client, S_OK);
        p.Wait(p.active);
        if (latePlaying) {
            runtime.OnTransportPlaybackState(1, true, 101);
            p.Wait(p.active, 2);
        }
        AudioCoreRuntime::PlaybackProgress clock{};
        if (path == Path::EarlyRestore) {
            assert(!runtime.ReadPlaybackProgress(1, 101, clock));
            runtime.OnTransportSeekBegin(9);
            const auto unbound = runtime.OnTransportSeekCommit(9);
            assert(unbound.paired && !unbound.prefixMatched && unbound.initialFrames == 9001);
        } else {
            submit();
            assert(runtime.ReadPlaybackProgress(1, 101, clock));
            assert(clock.seekPrefillFrames == 9001 && !clock.seekPrefixFrames);
            assert(clock.seekPacketFrames == encoded.framesPerPacket);
        }

        runtime.OnTransportSeekBegin(11);
        bind(2);
        enqueue(2048);
        runtime.OnAudioUnitStopped(&p.unit);
        if (path == Path::RefreshOnly || path == Path::AlacConfigured) runtime.OnConverterDisposed(&p.converter);
        if (path == Path::RateMismatch) encoded.sampleRate = 48000;
        if (path == Path::ReusedBinding) runtime.OnAudioUnitStarted(&p.unit);
        else bind(3, path == Path::RefreshOnly);
        if (path == Path::ResetBefore) runtime.OnConverterReset(&p.converter);
        enqueue(66150);
        const auto q = runtime.OnTransportSeekCommit(11);
        assert(q.paired && q.measured && q.multipleGenerations && q.sameRegistrationAfterCommit);
        assert(q.newRegistration && q.discardedFrames == 66150 && q.sampleRate == 44100);
        if (path == Path::ResetAfter) runtime.OnConverterReset(&p.converter);
        if (path == Path::Rejected)
            runtime.RecordPcmReject(AudioCorePcmRejectReason::InvalidBufferList, &p.converter);
        if (path == Path::NativeReset) runtime.OnNativeClientReset(&p.client, S_OK);
        if (path == Path::ChangedBinding) {
            runtime.OnAudioUnitStopped(&p.unit);
            runtime.OnAudioUnitStarted(&p.unit);
        }
        if (path == Path::ChangedItem) runtime.OnTransportPlaybackState(2, true, 102);
        runtime.OnTransportPlaybackState(3, true, 101);
        enqueue(8192);
        p.Wait(p.active, latePlaying ? 3 : 2);
        assert(!runtime.ReadPlaybackProgress(3, 101, clock));
        mockSubmitted.store(4);
        assert(runtime.ReadPlaybackProgress(3, 101, clock) && !clock.seekPrefixFrames);
        submit();
        assert(runtime.ReadPlaybackProgress(3, 101, clock));
        assert(clock.submitted == 4 && clock.seekEpoch == 11 && !clock.boundary);
        const bool valid = path == Path::Continuous || path == Path::NoPacketSize ||
                           path == Path::AlacConfigured || path == Path::EarlyRestore;
        assert(clock.seekPrefillFrames == (valid && encoded.framesPerPacket ? 9001u : 0u));
        assert(clock.seekPrefixFrames == (valid ? q.discardedFrames : 0));
        assert(clock.seekPacketFrames == (valid ? encoded.framesPerPacket : 0));
        if (path == Path::NoPacketSize) {
            const auto releases = p.released.load();
            runtime.OnTransportPlaybackState(4, false, 101);
            p.Wait(p.released, releases + 1);
            runtime.OnTransportPlaybackState(5, true, 101);
            enqueue(8192);
            p.Wait(p.active, 4);
            submit();
            assert(runtime.ReadPlaybackProgress(5, 101, clock));
            assert(!clock.seekPrefixFrames && !clock.seekPrefillFrames && !clock.seekPacketFrames);
            runtime.Stop();
            continue;
        }
        mockSilence.store(4);
        assert(runtime.ReadPlaybackProgress(3, 101, clock));
        assert(!clock.seekPrefixFrames && !clock.seekPacketFrames && !clock.seekPrefillFrames);
        if (path == Path::Continuous) {
            // A genuinely new sink may inherit the last song's seekEpoch.
            runtime.OnTransportSkip();
            runtime.OnTransportPlaybackState(4, true, 103);
            mock.format = {48000, 24, 32, 0, 4, 7};
            encoded.sampleRate = decoded.sampleRate = 48000;
            bind(4);
            enqueue(7777);
            p.Wait(p.active, 3);
            submit();
            assert(runtime.ReadPlaybackProgress(4, 103, clock));
            assert(clock.seekEpoch == 11 && !clock.seekPrefixFrames && clock.seekPrefillFrames == 7777);
            assert(clock.rate == 48000 && clock.seekPacketFrames == 4096);
            // A gapless continuation has no independently observed opening.
            assert(runtime.OnStreamingProducerEndOfStream(&p.converter));
            enqueue(4096);
            runtime.OnTransportPlaybackState(5, true, 104);
            assert(runtime.ReadPlaybackProgress(5, 104, clock));
            assert(!clock.seekPrefixFrames && !clock.seekPrefillFrames && !clock.seekPacketFrames);
        }
        runtime.Stop();
    }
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
    p.runtime.OnConverterCreated(&p.converter, source, output, 2, ConverterDiscovery::Description);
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
    TestSeekAlignment();
    TestProtocol();
    TestVisualizer();
    TestRoutes();
    TestRetry();
    TestConcurrentQueue();
    TestPauseAndResume();
    TestStarvedRelease();
    TestCancellation();
    TestPrecisionAndFaults();
    TestVisualizerWideAsioSlots();
    TestVisualizerEarlyPlaying();
    TestVisualizerAbandonedSkip();
    TestPlaybackProgress();
    TestPlaybackProgressAfterReopen();
    TestGaplessAfterSeekAndColdResume(false);
    TestGaplessAfterSeekAndColdResume(true);
    TestGaplessAfterSeekAndColdResume(false, true);
    TestGaplessResetGuard();
    TestGaplessRetiredClock();
    TestTransportRelease();
    TestSkipDuringHandoff();
    TestRecoveryDuringSeek();
    TestSeekFence();
    TestSeekAlignmentRuntime(false);
    TestSeekAlignmentRuntime(true);
    TestSeekAlignmentRuntime(false, SeekPause::BeforePoll);
    TestSeekAlignmentRuntime(true, SeekPause::BeforePoll);
    TestSeekAlignmentRuntime(false, SeekPause::Reopen);
    TestSeekAlignmentRuntime(true, SeekPause::Reopen);
    TestSeekAlignmentRuntime(true, SeekPause::Reset);
    TestSeekAlignmentRuntime(true, SeekPause::Cursor);
    TestSeekAlignmentRuntime(true, SeekPause::Replaced);
    TestSeekAlignmentRuntime(true, SeekPause::Seek);
    TestSeekQueueStats();
    TestInitialDepthAfterSeek();
    TestManualLyricHandoff();
    TestLatePlayingDepth();
    TestSeekOrigin();
    TestRuntime();
    assert(Converted(true) == Converted(false));
    assert(registryReads == registryCloses && wasapiOpens == 2);
    std::puts("PASS: protocol, viz1 windows, routes, queue concurrency, runtime events, release faults, converter continuity");
}
