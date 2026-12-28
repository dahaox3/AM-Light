#pragma once

#include "BitPerfectVerifier.h"
#include "ExactSampleMapper.h"
#include "IntegerPcmSource.h"
#include "LocalFloatIntegerizer.h"
#include "PcmQueue.h"

#include <atomic>
#include <cstdint>

namespace ammod::audio_v2 {

enum class PcmMappingPolicy : std::uint8_t {
    ExactSourceInteger = 0,
    LocalFloat32ToPcm32 = 1,
    DecodedLossyFloat32ToPcm32 = 2,
};

struct QueuedPcmSourceStats final {
    std::uint64_t mappingFailures{};
    std::uint64_t integerizedSamples{};
    std::uint64_t clippedSamples{};
    std::uint64_t nonFiniteSamples{};
};

// Bridges the project-owned P0 queue to the endpoint-facing integer source
// contract. It never waits for a producer and never allocates from Fill().
class QueuedPcmSource final : public IIntegerPcmSource {
public:
    QueuedPcmSource(PcmQueue& queue, const PcmFormat& format,
                    std::uint64_t mediaGeneration,
                    BitPerfectVerifier* verifier = nullptr,
                    PcmMappingPolicy mappingPolicy = PcmMappingPolicy::ExactSourceInteger) noexcept
        : queue_(queue), format_(format), mediaGeneration_(mediaGeneration),
          verifier_(verifier), mappingPolicy_(mappingPolicy),
          consumedFrames_(queue.RetiredFrames()), deliveredFrames_(queue.RetiredFrames()) {}

    // Only the consumer inspects the front block, partial cursor and end
    // marker. Other threads use the snapshots below.
    bool CanProvide(std::uint32_t capacityFrames) const noexcept override {
        if (capacityFrames == 0 || ended_) return true;
        const auto queued = queue_.QueuedFrames();
        if (queued >= static_cast<std::size_t>(blockOffsetFrames_) + capacityFrames) {
            return true;
        }
        // A terminal block or a producer-sealed local queue may be shorter than
        // the device period. It is safe to acquire one buffer for the remaining
        // media frames because Fill() will mark that submission terminal; a
        // non-terminal short queue still means recoverable producer wait.
        if (queue_.EndOfStreamSealed() && queued > blockOffsetFrames_) return true;
        const auto* block = queue_.Front();
        return block && block->endOfStream && block->frames > blockOffsetFrames_;
    }

    HRESULT Prepare(std::uint32_t capacityFrames) noexcept override {
        if (capacityFrames == 0) return E_INVALIDARG;
        if ((ended_ || queue_.EndOfStreamSealed()) &&
            AvailableFrames() == 0) return S_FALSE;
        return CanProvide(capacityFrames) ? S_OK : kAudioSourceWouldBlock;
    }

    std::size_t AvailableFrames() const noexcept override {
        return RemainingAfter(consumedFrames_);
    }

    // Includes converter lookahead and any staged output. Moving a queue
    // block into the converter cannot turn a non-empty stream into zero.
    std::size_t PendingSourceFrames() const noexcept {
        return RemainingAfter(deliveredFrames_);
    }

    std::uint64_t DeliveredFrames() const noexcept {
        return deliveredFrames_.load(std::memory_order_acquire);
    }

    void CommitDelivery(std::size_t stagedSourceFrames) noexcept {
        const auto consumed = consumedFrames_.load(std::memory_order_relaxed);
        // Fractional SRC rounding may represent one extra source frame.
        const auto delivered = consumed > stagedSourceFrames ? consumed - stagedSourceFrames : 0;
        if (delivered > deliveredFrames_.load(std::memory_order_relaxed))
            deliveredFrames_.store(delivered, std::memory_order_release);
    }

    HRESULT Fill(std::int32_t* destination, std::uint32_t capacityFrames,
                 std::uint32_t& writtenFrames, bool& endOfStream) noexcept override {
        const auto hr = FillInternal(destination, capacityFrames, writtenFrames, endOfStream, false);
        if (SUCCEEDED(hr)) CommitDelivery(0);
        return hr;
    }

    // The SRC consumes one queue block at a time so it can finish a filter
    // segment before a repeat/seek marker, without joining unrelated history.
    // A successful short read here is intentional and is not the endpoint
    // IIntegerPcmSource::Fill contract. With stopAtDiscontinuity, S_FALSE means
    // a boundary was found and left unconsumed. Check and read share one front
    // observation so a concurrently arriving marker cannot bypass the reset.
    HRESULT ReadForResampling(std::int32_t* destination, std::uint32_t capacityFrames,
                              std::uint32_t& writtenFrames, bool& endOfStream,
                              bool stopAtDiscontinuity) noexcept {
        return FillInternal(destination, capacityFrames, writtenFrames, endOfStream,
                            true, stopAtDiscontinuity);
    }

    QueuedPcmSourceStats Stats() const noexcept {
        QueuedPcmSourceStats stats{};
        stats.mappingFailures = mappingFailures_.load(std::memory_order_acquire);
        stats.clippedSamples = clippedSamples_.load(std::memory_order_acquire);
        stats.nonFiniteSamples = nonFiniteSamples_.load(std::memory_order_acquire);
        stats.integerizedSamples = integerizedSamples_.load(std::memory_order_acquire);
        return stats;
    }

private:
    std::size_t RemainingAfter(const std::atomic<std::uint64_t>& counter) const noexcept {
        // Read the single consumer's lower bound first. A racing producer
        // can add work to this observation, but it cannot subtract it twice.
        const auto position = counter.load(std::memory_order_acquire);
        return static_cast<std::size_t>(queue_.PublishedFrames() - position);
    }

    static void Advance(std::atomic<std::uint64_t>& total, std::uint64_t delta) noexcept {
        // Single consumer. A plain release store avoids locked RMW operations.
        if (delta) total.store(total.load(std::memory_order_relaxed) + delta,
                               std::memory_order_release);
    }

    HRESULT FillInternal(std::int32_t* destination, std::uint32_t capacityFrames,
                         std::uint32_t& writtenFrames, bool& endOfStream,
                         bool singleBlock, bool stopAtDiscontinuity = false) noexcept {
        writtenFrames = 0;
        endOfStream = false;
        if (!destination || capacityFrames == 0) return E_INVALIDARG;
        if (!IsValidFormat(format_)) return E_INVALIDARG;

        if (ended_) {
            endOfStream = true;
            return S_OK;
        }

        while (writtenFrames < capacityFrames) {
            PcmBlock* block = queue_.Front();
            if (!block) {
                if (queue_.EndOfStreamSealed()) {
                    // A final producer block can land after the first empty
                    // observation. Acquire the seal before deciding EOF.
                    if (queue_.Front()) continue;
                    ended_ = true;
                    endOfStream = true;
                    return S_OK;
                }
                // Preserve the recoverable-wait status. The sink preflights
                // availability before GetBuffer, so this path is only a
                // producer/consumer race or a direct source diagnostic call.
                return kAudioSourceWouldBlock;
            }
            if (!ValidateBlock(*block)) {
                return E_FAIL;
            }
            if (stopAtDiscontinuity && blockOffsetFrames_ == 0 && block->discontinuity) {
                return S_FALSE;
            }

            const std::uint32_t available = block->frames - blockOffsetFrames_;
            if (available == 0) {
                // A malformed block must never make the consumer spin.
                return E_FAIL;
            }

            const std::uint32_t take = (available < (capacityFrames - writtenFrames))
                ? available
                : (capacityFrames - writtenFrames);
            const auto inputOffset = static_cast<std::size_t>(blockOffsetFrames_) *
                                     kSupportedChannels;
            const auto outputOffset = static_cast<std::size_t>(writtenFrames) *
                                      kSupportedChannels;
            if (mappingPolicy_ == PcmMappingPolicy::LocalFloat32ToPcm32 ||
                mappingPolicy_ == PcmMappingPolicy::DecodedLossyFloat32ToPcm32) {
                LocalFloatIntegerizerStats integerizer{};
                const auto mapped = IntegerizeLocalFloatInterleaved(
                        block->samples.data() + inputOffset,
                        destination + outputOffset,
                        static_cast<std::size_t>(take) * kSupportedChannels,
                        integerizer);
                Advance(integerizedSamples_, integerizer.samples);
                Advance(clippedSamples_, integerizer.clippedSamples);
                Advance(nonFiniteSamples_, integerizer.nonFiniteSamples);
                if (!mapped) {
                    Advance(mappingFailures_, 1);
                    return E_FAIL;
                }
            } else {
                if (!MapP0Interleaved(block->samples.data() + inputOffset,
                                      destination + outputOffset,
                                      static_cast<std::size_t>(take) * kSupportedChannels,
                                      EffectiveSourceValidBits(block->format))) {
                    Advance(mappingFailures_, 1);
                    return E_FAIL;
                }
                if (verifier_ && !verifier_->VerifyBlockSpan(
                        *block, blockOffsetFrames_, destination + outputOffset, take)) {
                    return E_FAIL;
                }
            }

            blockOffsetFrames_ += take;
            writtenFrames += take;
            Advance(consumedFrames_, take);
            if (blockOffsetFrames_ != block->frames) continue;

            const bool blockEnd = block->endOfStream;
            expectedSequence_ = block->sequence + 1;
            expectedFrame_ = block->firstFrame + block->frames;
            queue_.Pop();
            blockOffsetFrames_ = 0;
            firstBlock_ = false;
            if (blockEnd) {
                if (queue_.Size() != 0) {
                    return E_FAIL;
                }
                ended_ = true;
                endOfStream = true;
                return S_OK;
            }
            if (singleBlock) break;
        }
        // If a producer seal landed exactly on a complete device period, the
        // loop exits at capacity before observing an empty queue. Mark that
        // just-released full buffer terminal as well, avoiding a synthetic
        // all-silence buffer on the next render event.
        if (queue_.EndOfStreamSealed() && queue_.Size() == 0 && blockOffsetFrames_ == 0) {
            ended_ = true;
            endOfStream = true;
        }
        return S_OK;
    }

    bool ValidateBlock(const PcmBlock& block) const noexcept {
        if (block.frames == 0 || block.frames > kMaxBlockFrames ||
            block.format != format_ || block.mediaGeneration != mediaGeneration_ ||
            blockOffsetFrames_ >= block.frames) {
            return false;
        }
        if (firstBlock_) {
            return true;
        }
        if (block.sequence != expectedSequence_) return false;
        // A converter reset at a natural repeat/gapless boundary preserves
        // queue order but restarts the source-local frame cursor at zero.  The
        // producer marks that first block discontinuous explicitly; accept the
        // cursor restart only on that marker.  Ordinary blocks remain subject
        // to exact firstFrame continuity.
        return block.discontinuity || block.firstFrame == expectedFrame_;
    }

    PcmQueue& queue_;
    PcmFormat format_{};
    std::uint64_t mediaGeneration_{};
    BitPerfectVerifier* verifier_{};
    PcmMappingPolicy mappingPolicy_{PcmMappingPolicy::ExactSourceInteger};
    std::uint64_t expectedSequence_{};
    std::uint64_t expectedFrame_{};
    std::uint32_t blockOffsetFrames_{};
    bool firstBlock_{true};
    bool ended_{};
    std::atomic<std::uint64_t> consumedFrames_{};
    std::atomic<std::uint64_t> deliveredFrames_{};
    std::atomic<std::uint64_t> mappingFailures_{}, integerizedSamples_{};
    std::atomic<std::uint64_t> clippedSamples_{}, nonFiniteSamples_{};
};

} // namespace ammod::audio_v2
