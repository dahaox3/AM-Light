#include "AudioCoreCoordinator.h"

#include <new>

namespace ammod::audio_v2 {

AudioCoreCoordinator::AudioCoreCoordinator() noexcept
    : outputGate_(gate_) {}

AudioCoreCoordinator::~AudioCoreCoordinator() {
    Disable();
}

HRESULT AudioCoreCoordinator::Enable(const AudioCoreCoordinatorConfig& config) noexcept {
    // Enable may follow a runtime-side retirement that already closed this
    // coordinator. Keep Disable() as the safety boundary, but make the no-op
    // case cheap so one Apple graph transition cannot multiply Stop/Close
    // work through Runtime -> Coordinator -> Sink layers.
    const auto close = Disable();
    if (FAILED(close)) return close;
    if (!IsValidFormat(config.sink.format) || config.queueCapacity == 0 ||
        config.mediaGeneration == 0) {
        return E_INVALIDARG;
    }

    sourceReadyEvent_ = CreateEventW(nullptr, FALSE, FALSE, nullptr);
    if (!sourceReadyEvent_) return HRESULT_FROM_WIN32(GetLastError());

    gate_.SetUiEnabled(true);
    const auto token = gate_.BeginCapture();
    if (!token) {
        gate_.SetUiEnabled(false);
        CloseHandle(sourceReadyEvent_);
        sourceReadyEvent_ = nullptr;
        return E_UNEXPECTED;
    }

    try {
        queue_ = std::make_unique<PcmQueue>(config.queueCapacity);
    } catch (const std::bad_alloc&) {
        gate_.SetUiEnabled(false);
        CloseHandle(sourceReadyEvent_);
        sourceReadyEvent_ = nullptr;
        return E_OUTOFMEMORY;
    }

    config_ = config;
    sourceFormat_ = config.sink.format;
    config_.sink.sourceReadyEvent = sourceReadyEvent_;
    token_ = *token;
    nextSequence_ = 0;
    verifier_.Reset(sourceFormat_, config_.mediaGeneration);
    BitPerfectVerifier* verifier =
        config_.verifyBitPerfect &&
        config_.mappingPolicy == PcmMappingPolicy::ExactSourceInteger
            ? &verifier_ : nullptr;
    source_.emplace(*queue_, sourceFormat_, config_.mediaGeneration,
                    verifier, config_.mappingPolicy);
    capturedFrames_.store(0, std::memory_order_release);
    droppedFrames_.store(0, std::memory_order_release);
    producerError_.store(S_OK, std::memory_order_release);
    return S_OK;
}

HRESULT AudioCoreCoordinator::Disable() noexcept {
    if (!gate_.UiEnabled() && !queue_ && !source_ && !sourceReadyEvent_ &&
        sink_.State() == WasapiSinkState::Closed) {
        return ReleaseError();
    }

    // Invalidate the callback token first. The hook owner must quiesce the P0
    // callback before this method is called; only then is consumer-side Clear
    // safe under the SPSC contract.
    outputGate_.Reset();
    gate_.SetUiEnabled(false);
    if (sourceReadyEvent_) SetEvent(sourceReadyEvent_);
    sink_.Close();
    endpointReleased_ = false;
    resumeFormat_ = {};
    resampledSource_.Reset();
    source_.reset();
    if (queue_) queue_->Clear();
    queue_.reset();
    if (sourceReadyEvent_) {
        CloseHandle(sourceReadyEvent_);
        sourceReadyEvent_ = nullptr;
    }
    token_ = {};
    nextSequence_ = 0;
    return ReleaseError();
}

bool AudioCoreCoordinator::PushResult(bool pushed, std::uint32_t frames) noexcept {
    if (pushed) {
        capturedFrames_.fetch_add(frames, std::memory_order_relaxed);
        // The producer notification exists only to restart a sink that had to
        // stop for source starvation. Signaling it for every healthy P0 block
        // needlessly wakes the real-time render thread at producer cadence.
        if (sourceReadyEvent_ && sink_.WaitingForSource()) SetEvent(sourceReadyEvent_);
    } else {
        droppedFrames_.fetch_add(frames, std::memory_order_relaxed);
        // Single producer publishes the first failure before it faults the
        // gate. Teardown, diagnostics and IPC stay on the control worker.
        if (SUCCEEDED(producerError_.load(std::memory_order_relaxed)))
            producerError_.store(HRESULT_FROM_WIN32(ERROR_BUFFER_OVERFLOW),
                                 std::memory_order_release);
        gate_.Fail(token_);
    }
    return pushed;
}

bool AudioCoreCoordinator::PushP0Interleaved(std::uint64_t firstFrame,
                                             const float* interleaved,
                                             std::uint32_t frames,
                                             bool discontinuity,
                                             bool endOfStream) noexcept {
    if (!queue_ || !gate_.CanCapture(token_)) {
        droppedFrames_.fetch_add(frames, std::memory_order_relaxed);
        return false;
    }
    const bool pushed = queue_->TryPush(sourceFormat_, config_.mediaGeneration,
                                        nextSequence_, firstFrame, interleaved, frames,
                                        discontinuity, endOfStream);
    return PushResult(pushed, frames);
}

bool AudioCoreCoordinator::PushP0Planar(std::uint64_t firstFrame,
                                        const float* left,
                                        const float* right,
                                        std::uint32_t frames,
                                        bool discontinuity,
                                        bool endOfStream) noexcept {
    if (!queue_ || !gate_.CanCapture(token_)) {
        droppedFrames_.fetch_add(frames, std::memory_order_relaxed);
        return false;
    }
    const bool pushed = queue_->TryPushPlanar(sourceFormat_, config_.mediaGeneration,
                                              nextSequence_, firstFrame, left, right, frames,
                                              discontinuity, endOfStream);
    return PushResult(pushed, frames);
}

HRESULT AudioCoreCoordinator::OpenEndpoint() noexcept {
    if (!queue_ || !source_ || !gate_.CanOpenEndpoint(token_)) return E_UNEXPECTED;
    if (queue_->Size() == 0) return E_PENDING;

    HRESULT hr = sink_.Open(config_.sink);
    if (SUCCEEDED(hr) && IsConverting()) {
        hr = resampledSource_.Configure(*source_, sourceFormat_, sink_.Format(),
                                         sink_.BufferFrames());
    }
    if (FAILED(hr)) {
        sink_.Close();
        resampledSource_.Reset();
        if (hr == AUDCLNT_E_DEVICE_IN_USE) return hr;
        outputGate_.Reset();
        gate_.Fail(token_);
        return hr;
    }
    if (!gate_.MarkPrebuffered(token_)) {
        sink_.Close();
        outputGate_.Reset();
        gate_.Fail(token_);
        return E_UNEXPECTED;
    }
    return S_OK;
}

HRESULT AudioCoreCoordinator::StartUnlessCancelled() noexcept {
    const auto cancelled = [this]() noexcept {
        return config_.cancelOutput && config_.cancelOutput->load(std::memory_order_acquire);
    };
    if (cancelled()) return HRESULT_FROM_WIN32(ERROR_CANCELLED);
    const HRESULT hr = sink_.Start(ActiveSource());
    return cancelled() ? HRESULT_FROM_WIN32(ERROR_CANCELLED) : hr;
}

HRESULT AudioCoreCoordinator::Start() noexcept {
    if (!source_ || !gate_.CanMutateAudio(token_) ||
        gate_.Phase() != AudioCoreGatePhase::Prebuffered) {
        return E_UNEXPECTED;
    }
    const HRESULT hr = StartUnlessCancelled();
    if (FAILED(hr)) {
        const auto close = sink_.Close();
        if (hr == AUDCLNT_E_DEVICE_IN_USE && sink_.UsesAsio() &&
            (SUCCEEDED(close) || close == hr) && gate_.RetryBeforeCutover(token_)) {
            resampledSource_.Reset();
            return hr;
        }
        outputGate_.Reset();
        gate_.Fail(token_);
        return FAILED(close) ? close : hr;
    }
    if (!outputGate_.CommitCutover(token_)) {
        sink_.Close();
        outputGate_.Rollback(token_);
        return E_UNEXPECTED;
    }
    return S_OK;
}

HRESULT AudioCoreCoordinator::PauseEndpoint(bool drain) noexcept {
    if (gate_.Phase() != AudioCoreGatePhase::Active ||
        sink_.State() != WasapiSinkState::Running) return S_FALSE;
    resumeFormat_ = sink_.Format();
    const auto hr = drain ? sink_.DrainAndClose() : sink_.Close();
    endpointReleased_ = SUCCEEDED(hr);
    return hr;
}

HRESULT AudioCoreCoordinator::ResumeEndpoint() noexcept {
    if (!source_ || gate_.Phase() != AudioCoreGatePhase::Active) return E_UNEXPECTED;
    if (sink_.State() == WasapiSinkState::Running) return S_OK;
    if (!endpointReleased_ || sink_.State() != WasapiSinkState::Closed) return E_UNEXPECTED;
    config_.sink.primeWithSilence = false;
    HRESULT hr = sink_.Open(config_.sink);
    if (FAILED(hr)) {
        sink_.Close();
        return hr;
    }
    // A converter may hold both input history and staged output. Never
    // reinterpret it after a clock/depth change, or throw it away mid-song.
    const bool converting = RequiresPcmConversion(sourceFormat_, resumeFormat_);
    if (converting && resumeFormat_ != sink_.Format()) {
        hr = AUDCLNT_E_UNSUPPORTED_FORMAT;
    } else if (converting) {
        hr = resampledSource_.ReservePeriod(sink_.BufferFrames());
    } else if (IsConverting()) {
        hr = resampledSource_.Configure(*source_, sourceFormat_, sink_.Format(),
                                        sink_.BufferFrames());
    }
    if (SUCCEEDED(hr)) {
        hr = StartUnlessCancelled();
        // WASAPI primes from the source before Start. Its failed Start
        // cannot safely be retried at the current queue position.
        if (FAILED(hr) && !sink_.UsesAsio()) endpointReleased_ = false;
    }
    if (FAILED(hr)) {
        const auto close = sink_.Close();
        return FAILED(close) ? close : hr;
    }
    endpointReleased_ = false;
    return S_OK;
}

IIntegerPcmSource& AudioCoreCoordinator::ActiveSource() noexcept {
    return IsConverting()
        ? static_cast<IIntegerPcmSource&>(resampledSource_)
        : static_cast<IIntegerPcmSource&>(*source_);
}

bool AudioCoreCoordinator::ShouldSuppressNative() const noexcept {
    // The exclusive client remains the sole endpoint owner during a recoverable
    // P0/network wait.  It is stopped without acquiring a buffer and resumed
    // only after a complete source buffer is available.  Reopening Apple's
    // native path here would create a second owner while the exclusive client
    // is still initialized, and would advance Apple's timeline past the P0
    // frames waiting in this generation.
    return outputGate_.ShouldSuppress(token_);
}

const AudioCoreCoordinatorStats AudioCoreCoordinator::Stats() const noexcept {
    AudioCoreCoordinatorStats stats{};
    stats.capturedFrames = capturedFrames_.load(std::memory_order_acquire);
    stats.droppedFrames = droppedFrames_.load(std::memory_order_acquire);
    if (source_) stats.source = source_->Stats();
    return stats;
}

} // namespace ammod::audio_v2
