#pragma once

#include "IpcProtocol.h"
#include "audio_v2/OutputVisualizer.h"
#include <cwchar>

namespace ammod::ipc {

// Owned by the existing pipe thread. Nothing on this optional channel may
// change playback, persist a setting, or enter the outbound control queue.
class VisualizerSession final {
public:
    void Negotiate(const Message& ack) noexcept {
        negotiated_ = IsAudioBrokerMessage(ack, false) &&
                      std::wmemcmp(ack.format, L"viz1", 5) == 0;
    }

    void Status(const Message& status) noexcept {
        if (!negotiated_) return;
        if (!status.enabledIntent || !IsEqualGUID(intent_, status.requestId)) {
            Disarm();
            if (status.enabledIntent) intent_ = status.requestId;
        }
    }

    void Disarm() noexcept {
        intent_ = {};
        generation_ = 0;
        subscribed_ = false;
        audio_v2::outputVisualizer.Subscribe(false);
    }

    void Subscribe(const Message& subscription) noexcept {
        if (!negotiated_ || !IsAudioBrokerMessage(subscription, true) ||
            subscription.type != MessageType::VisualizerSubscription ||
            subscription.agentPid != GetCurrentProcessId() ||
            subscription.enabledIntent > 1 || IsEqualGUID(intent_, GUID{}) ||
            !IsEqualGUID(subscription.requestId, intent_) ||
            subscription.generation <= generation_) return;
        generation_ = subscription.generation;
        subscribed_ = subscription.enabledIntent != 0;
        audio_v2::outputVisualizer.Subscribe(subscribed_);
    }

    bool Subscribed() const noexcept { return subscribed_; }

    bool Frame(Message& frame, std::uint64_t ticket, std::uint32_t rate,
               std::uint32_t outputBits, std::uint32_t sourceRate, std::uint32_t sourceBits,
               audio_v2::OutputVisualizer::Analyze analyze) const noexcept {
        if (!subscribed_ || !ticket || !audio_v2::OutputVisualizer::IsOutputPrecision(outputBits))
            return false;
        frame = {};
        constexpr auto offset = offsetof(Message, endpointId);
        constexpr auto bytes = static_cast<std::uint32_t>(sizeof(Message) - offset);
        static_assert(bytes == 1600);
        auto* payload = reinterpret_cast<std::uint8_t*>(&frame) + offset;
        if (!audio_v2::outputVisualizer.AnalyzeLatest(ticket, rate, analyze, payload, bytes) ||
            std::memcmp(payload, "AVZ1", 4) != 0) {
            frame = {};
            return false;
        }
        frame.type = MessageType::VisualizerFrame;
        frame.role = Role::Agent;
        frame.requestId = intent_;
        frame.agentPid = frame.senderPid = GetCurrentProcessId();
        GetSystemTimeAsFileTime(&frame.timestampUtc);
        frame.generation = generation_;
        frame.state = RuntimeState::Active;
        frame.enabledIntent = 1;
        // For type 16 only, uiPid carries the verified decoded sample rate.
        frame.uiPid = sourceRate;
        frame.activeSampleRate = rate;
        frame.hardwareBufferMs = outputBits;
        frame.hresult = IsSourcePrecision(sourceBits) ? static_cast<HRESULT>(sourceBits) : 0;
        return true;
    }

private:
    static constexpr bool IsSourcePrecision(std::uint32_t bits) noexcept {
        return bits == 16 || bits == 24 || bits == 32;
    }
    bool negotiated_{};
    bool subscribed_{};
    GUID intent_{};
    std::uint64_t generation_{};
};

} // namespace ammod::ipc
