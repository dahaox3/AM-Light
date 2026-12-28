#pragma once

#include "AudioCoreGate.h"
#include "AppleOutputGate.h"
#include "BitPerfectVerifier.h"
#include "PcmQueue.h"
#include "QueuedPcmSource.h"
#include "ResampledPcmSource.h"
#include "PlaybackSink.h"

#include <atomic>
#include <cstddef>
#include <cstdint>
#include <memory>
#include <optional>
#include <windows.h>

namespace ammod::audio_v2 {

struct AudioCoreCoordinatorConfig final {
    WasapiSinkConfig sink{};
    std::size_t queueCapacity{8};
    std::uint64_t mediaGeneration{1};
    PcmMappingPolicy mappingPolicy{PcmMappingPolicy::ExactSourceInteger};
    bool verifyBitPerfect{};
    // Owned by the runtime and valid through Disable. The UI can cancel
    // while a synchronous vendor Open/Start is holding the control lock.
    const std::atomic<bool>* cancelOutput{};
};

struct AudioCoreCoordinatorStats final {
    std::uint64_t capturedFrames{};
    std::uint64_t droppedFrames{};
    QueuedPcmSourceStats source{};
};

// Owns the Apple-facing generation boundary around the reusable endpoint
// sink. Enable/Disable/OpenEndpoint/Start run on the coordinator thread. The
// P0 push methods are the only methods intended for Apple's decoder callback;
// they use a preallocated queue and never wait or allocate.
class AudioCoreCoordinator final {
public:
    AudioCoreCoordinator() noexcept;
    ~AudioCoreCoordinator();

    AudioCoreCoordinator(const AudioCoreCoordinator&) = delete;
    AudioCoreCoordinator& operator=(const AudioCoreCoordinator&) = delete;

    HRESULT Enable(const AudioCoreCoordinatorConfig& config) noexcept;
    HRESULT Disable() noexcept;
    HRESULT ReleaseError() const noexcept { return sink_.ReleaseError(); }
    HRESULT ProducerError() const noexcept { return producerError_.load(std::memory_order_acquire); }

    bool PushP0Interleaved(std::uint64_t firstFrame,
                           const float* interleaved,
                           std::uint32_t frames,
                           bool discontinuity,
                           bool endOfStream) noexcept;
    bool PushP0Planar(std::uint64_t firstFrame,
                      const float* left,
                      const float* right,
                      std::uint32_t frames,
                      bool discontinuity,
                      bool endOfStream) noexcept;

    // Opening is allowed only while the generation is Capturing and at least
    // one P0 block has been prebuffered. Native output is still not suppressed
    // until Start succeeds and CommitCutover runs.
    HRESULT OpenEndpoint() noexcept;
    HRESULT Start() noexcept;
    HRESULT PauseEndpoint(bool drain = true) noexcept;
    bool EndpointReleased() const noexcept { return endpointReleased_; }
    HRESULT ResumeEndpoint() noexcept;
    // Control thread only, after producer quiescence and immediately before
    // Disable. Save DeliveredSourceFrames() first. On success the caller
    // owns the whole front block, including its already delivered prefix.
    std::unique_ptr<PcmQueue> TakePausedQueue() noexcept;

    bool ShouldSuppressNative() const noexcept;
    bool IsEnabled() const noexcept { return gate_.UiEnabled(); }
    AudioCoreGatePhase Phase() const noexcept { return gate_.Phase(); }
    // Requested output until the endpoint opens, then its negotiated format.
    const PcmFormat& OutputFormat() const noexcept {
        return sink_.State() == WasapiSinkState::Closed ? config_.sink.format : sink_.Format();
    }
    const PcmFormat& SourceFormat() const noexcept { return sourceFormat_; }
    bool IsSourceMappingExact() const noexcept {
        return config_.mappingPolicy == PcmMappingPolicy::ExactSourceInteger;
    }
    bool IsResampling() const noexcept {
        return sink_.State() != WasapiSinkState::Closed &&
               sink_.Format().sampleRate != sourceFormat_.sampleRate;
    }
    bool IsReducingBitDepth() const noexcept {
        return sink_.State() != WasapiSinkState::Closed &&
            sink_.Format().validBits < EffectiveSourceValidBits(sourceFormat_);
    }
    bool IsConverting() const noexcept {
        return sink_.State() != WasapiSinkState::Closed &&
            RequiresPcmConversion(sourceFormat_, sink_.Format());
    }
    std::uint64_t MediaGeneration() const noexcept { return config_.mediaGeneration; }
    const AudioCoreCoordinatorStats Stats() const noexcept;
    const PlaybackSink& Sink() const noexcept { return sink_; }
    WasapiSinkState SinkState() const noexcept { return sink_.State(); }
    void SetSinkResumeBlocked(bool blocked) noexcept { sink_.SetResumeBlocked(blocked); }
    std::size_t BufferedBlocks() const noexcept { return queue_ ? queue_->Size() : 0; }
    std::size_t BufferedFrames() const noexcept {
        return queue_ ? queue_->QueuedFrames() : 0;
    }
    std::uint64_t DeliveredSourceFrames() const noexcept {
        return source_ ? source_->DeliveredFrames() : 0;
    }
    std::size_t PendingSourceFrames() const noexcept {
        // Control-plane EOS checks are in source frames and must include the
        // resampler's lookahead and staged output, even when the queue is empty.
        return source_ ? source_->PendingSourceFrames() : 0;
    }
    bool HasPendingAudio() const noexcept {
        // The first packet can be in flight between Fill and device submission
        // before the sink publishes any submitted frames. Always deliver the
        // seal to a running sink and let that sink certify completion.
        return PendingSourceFrames() != 0 ||
            (sink_.State() == WasapiSinkState::Running &&
             !sink_.EndOfStreamComplete());
    }
    bool SealEndOfStream() noexcept {
        if (!queue_) return false;
        queue_->SealEndOfStream();
        if (sourceReadyEvent_) SetEvent(sourceReadyEvent_);
        return true;
    }
    bool EndOfStreamSubmitted() const noexcept { return sink_.EndOfStreamSubmitted(); }
    bool EndOfStreamComplete() const noexcept { return sink_.EndOfStreamComplete(); }

private:
    bool PushResult(bool pushed, std::uint32_t frames) noexcept;
    IIntegerPcmSource& ActiveSource() noexcept;
    HRESULT StartUnlessCancelled() noexcept;

    AudioCoreGate gate_{};
    AppleOutputGate outputGate_;
    AudioCoreCoordinatorConfig config_{};
    PcmFormat sourceFormat_{};
    AudioCoreGateToken token_{};
    std::unique_ptr<PcmQueue> queue_;
    std::optional<QueuedPcmSource> source_;
    ResampledPcmSource resampledSource_;
    BitPerfectVerifier verifier_{};
    PlaybackSink sink_{};
    bool endpointReleased_{};
    bool pausedAfterDrain_{};
    std::uint64_t endpointDeliveryBase_{};
    PcmFormat resumeFormat_{};
    HANDLE sourceReadyEvent_{};
    std::uint64_t nextSequence_{};
    std::atomic<std::uint64_t> capturedFrames_{};
    std::atomic<std::uint64_t> droppedFrames_{};
    std::atomic<bool> terminalBlockQueued_{};
    std::atomic<HRESULT> producerError_{S_OK};
};

} // namespace ammod::audio_v2
