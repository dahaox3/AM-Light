#include "AudioCoreRuntime.h"
#include "OutputVisualizer.h"
#include "SharedRenderRecovery.h"
#include "../AudioErrors.h"
#include "../AudioFormatPolicy.h"

#include <algorithm>
#include <cmath>

namespace ammod::audio_v2 {
namespace {

static_assert(ammod::audio::BitPerfectFormatCandidates{}.values.size() <=
              kMaxFormatCandidates,
              "The sink must hold every source-depth format candidate");

constexpr std::uint32_t kAlac = 0x616C6163u; // 'alac'
constexpr std::uint32_t kQlac = 0x716C6163u; // 'qlac'
constexpr std::uint32_t kQaac = 0x71616163u; // 'qaac'
constexpr std::uint32_t kReferenceTimePerSecond = 10000000u;
// Apple can return several large P0 fills while WASAPI is still negotiating
// the replacement endpoint. One P0 fill is commonly 19,200 frames at 96 kHz
// (ten queue blocks); 64 slots were therefore exhausted before OpenEndpoint
// could mark the generation prebuffered. Keep enough bounded storage for the
// observed cold-start burst without making the decoder callback wait.
constexpr std::size_t kProductionQueueCapacity = 256;

constexpr std::uint64_t NativePumpLowWaterFrames(std::uint32_t sampleRate) noexcept {
    return (static_cast<std::uint64_t>(sampleRate) * 3u) / 10u;
}

bool IsLossyAacFormat(std::uint32_t formatId) noexcept {
    return formatId == kQaac;
}

bool IsCandidateEncodedFormat(std::uint32_t formatId) noexcept {
    return formatId == kAlac || formatId == kQlac || IsLossyAacFormat(formatId) ||
        formatId == kAppleLinearPcm;
}

} // namespace

AudioCoreRuntime::AudioCoreRuntime() noexcept
    : coordinator_(coordinatorOwner_.Get()), tap_(coordinator_) {}

AudioCoreRuntime::~AudioCoreRuntime() {
    Stop();
}

bool AudioCoreRuntime::Start(const AudioCoreRuntimeCallbacks& callbacks) noexcept {
    ControlScope lock(*this);
    if (running_.load(std::memory_order_acquire)) return true;
    callbacks_ = callbacks;
    tailStatus_ = tailReset_ = ManualClockStatus::None;
    acknowledgedOffContext_ = 0;
    AdvanceEventEpochLocked();
    rawFillCalls_.store(0, std::memory_order_release);
    fillSuccessWithData_.store(0, std::memory_order_release);
    fillSuccessZeroPackets_.store(0, std::memory_order_release);
    fillErrors_.store(0, std::memory_order_release);
    producedPackets_.store(0, std::memory_order_release);
    rejectUiOff_.store(0, std::memory_order_release);
    rejectNoOutputData_.store(0, std::memory_order_release);
    rejectNoOutputPackets_.store(0, std::memory_order_release);
    rejectZeroPackets_.store(0, std::memory_order_release);
    rejectNoDestinationFormat_.store(0, std::memory_order_release);
    rejectInvalidBufferList_.store(0, std::memory_order_release);
    rejectRegistryMissing_.store(0, std::memory_order_release);
    rejectRegistryUnbound_.store(0, std::memory_order_release);
    rejectRateMismatch_.store(0, std::memory_order_release);
    rejectChannelMismatch_.store(0, std::memory_order_release);
    rejectParse_.store(0, std::memory_order_release);
    rejectClaimFrames_.store(0, std::memory_order_release);
    rejectTap_.store(0, std::memory_order_release);
    acceptedCalls_.store(0, std::memory_order_release);
    acceptedFrames_.store(0, std::memory_order_release);
    lastFillResult_.store(0, std::memory_order_release);
    lastProducedPackets_.store(0, std::memory_order_release);
    nativePumpSampleRate_.store(0, std::memory_order_release);
    nativePumpBufferedFrames_.store(0, std::memory_order_release);
    userPauseIntent_ = false;
    resumePrebufferPending_ = false;
    resumeProducerPending_ = false;
    resumeProducerFrames_ = 0;
    nativeStartedAfterUserPause_ = false;
    latestPlaybackStateRevision_ = 0;
    playbackStateAvailable_ = false;
    observedPlaybackPlaying_ = false;
    observedPlaybackItem_ = pausedPlaybackItem_ = pausedPlaybackGeneration_ = 0;
    startupItem_ = 0;
    initialDepth_ = {};
    startupStatus_ = InitialDepthStatus::Ready;
    startupSeek_ = {};
    seekFence_ = false;
    seekRebuild_ = {};
    seekQueueBaseline_ = {};
    latestSeekEpoch_ = 0;
    seekFenceReleaseTick_ = 0;
    streamingProducerDrainPending_ = false;
    streamingProducerDrainConverter_ = nullptr;
    streamingEofCandidateConverter_.store(nullptr, std::memory_order_release);
    endOfStreamDrainPending_ = false;
    endOfStreamDrainConverter_ = nullptr;
    directSelectionArmEpoch_.store(0, std::memory_order_release);
    directSelectionArmGeneration_.store(0, std::memory_order_release);
    transportSkipArmEpoch_.store(0, std::memory_order_release);
    transportSkipArmGeneration_.store(0, std::memory_order_release);
    transportSkipMeterDeadlineTick_.store(0, std::memory_order_release);
    directSelectionSkipEpoch_.store(0, std::memory_order_release);
    directSelectionArmDeadlineTick_.store(0, std::memory_order_release);
    pendingLocalSuccessor_ = nullptr;
    pendingLocalRebindConverter_.store(nullptr, std::memory_order_release);
    wakeEvent_ = CreateEventW(nullptr, FALSE, FALSE, nullptr);
    if (!wakeEvent_) return false;
    workerStop_.store(false, std::memory_order_release);
    running_.store(true, std::memory_order_release);
    workerThread_ = CreateThread(nullptr, 0, &AudioCoreRuntime::WorkerThunk, this, 0, nullptr);
    if (!workerThread_) {
        running_.store(false, std::memory_order_release);
        CloseHandle(wakeEvent_);
        wakeEvent_ = nullptr;
        return false;
    }
    return true;
}

void AudioCoreRuntime::AbandonForProcessExit() noexcept {
    abandoned_.store(true, std::memory_order_release);
    workerStop_.store(true, std::memory_order_release);
    uiEnabled_.store(false, std::memory_order_release);
    coordinatorOwner_.Abandon();
    // The production runtime's whole owner is abandoned as well. Releasing
    // this optional reservoir also makes a standalone abandoned runtime safe
    // from freeing a queue still reachable by a killed producer.
    (void)pendingCaptureOwner_.release();
}

void AudioCoreRuntime::Stop() noexcept {
    if (abandoned_.load(std::memory_order_acquire)) return;
    cancelOutput_.store(true, std::memory_order_release);
    workerStop_.store(true, std::memory_order_release);
    if (wakeEvent_) SetEvent(wakeEvent_);
    if (workerThread_) {
        WaitForSingleObject(workerThread_, INFINITE);
        CloseHandle(workerThread_);
        workerThread_ = nullptr;
    }
    {
        ControlScope lock(*this);
        uiEnabled_.store(false, std::memory_order_release);
        AdvanceEventEpochLocked();
        RetireCaptureLocked(false);
        handoff::SetWindow(handoff::Window::Released);
        registry_.RetireAll();
        nativeClient_.store(nullptr, std::memory_order_release);
        nativeHandoffPending_.store(false, std::memory_order_release);
        nativeGraphHandoffPending_.store(false, std::memory_order_release);
        if (wakeEvent_) {
            CloseHandle(wakeEvent_);
            wakeEvent_ = nullptr;
        }
        running_.store(false, std::memory_order_release);
    }
    // The worker is gone; deliver whatever it did not get to.
    FlushPendingEvents();
}

void AudioCoreRuntime::ResetTransportSession() noexcept {
    if (abandoned_.load(std::memory_order_acquire)) return;
    ControlScope lock(*this);
    // A new broker starts its own revision sequence. Discard only transport
    // evidence after the old output has been disabled, never issue a Play.
    if (UiEnabled() || graphBound_) return;
    AdvanceEventEpochLocked();
    acknowledgedOffContext_ = 0;
    latestPlaybackStateRevision_ = 0;
    startupItem_ = 0;
    initialDepth_ = {};
    startupStatus_ = InitialDepthStatus::Ready;
    startupSeek_ = {};
    playbackStateAvailable_ = observedPlaybackPlaying_ = false;
    observedPlaybackItem_ = pausedPlaybackItem_ = pausedPlaybackGeneration_ = 0;
    boundPlaybackItem_ = retiredPlaybackItem_ = retiredOutputGeneration_ = 0;
    retiredSourceRate_ = 0;
    playbackItemConflict_ = activeItemReported_ = false;
    userPauseIntent_ = nativeStartedAfterUserPause_ = false;
    resumePrebufferPending_ = resumeProducerPending_ = false;
    resumeProducerFrames_ = 0;
    seekFence_ = false;
    seekRebuild_ = {};
    seekQueueBaseline_ = {};
    latestSeekEpoch_ = seekFenceReleaseTick_ = 0;
    directSelectionArmEpoch_.store(0, std::memory_order_release);
    directSelectionArmGeneration_.store(0, std::memory_order_release);
    transportSkipArmEpoch_.store(0, std::memory_order_release);
    transportSkipArmGeneration_.store(0, std::memory_order_release);
    transportSkipMeterDeadlineTick_.store(0, std::memory_order_release);
    directSelectionSkipEpoch_.store(0, std::memory_order_release);
    directSelectionArmDeadlineTick_.store(0, std::memory_order_release);
}

void AudioCoreRuntime::SetUiEnabled(bool enabled, bool notifyOff, bool acknowledgeIdleOff) noexcept {
    if (abandoned_.load(std::memory_order_acquire)) return;
    if (!enabled) cancelOutput_.store(true, std::memory_order_release);
    ControlScope lock(*this);
    // A token change may have invalidated a pending failure notice. Reissue
    // the sticky failure in the current context before considering an ACK.
    if (FAILED(coordinator_.ReleaseError()) && !graphBound_) {
        uiEnabled_.store(false, std::memory_order_release);
        AdvanceEventEpochLocked();
        Emit(AudioCoreRuntimeEvent::Faulted, coordinator_.ReleaseError());
        return;
    }
    const bool wasEnabled = uiEnabled_.exchange(enabled, std::memory_order_acq_rel);
    if (!enabled) handoff::SetWindow(handoff::Window::Released);
    if (enabled) {
        cancelOutput_.store(false, std::memory_order_release);
        if (!wasEnabled) {
            AdvanceEventEpochLocked();
            // State is observed even while AME is Off. Enabling exclusive
            // output must not turn a known paused Apple player into Play.
            if (playbackStateAvailable_)
                userPauseIntent_ = !observedPlaybackPlaying_;
        }
        Wake();
        return;
    }

    // The UI boundary invalidates capture before the coordinator clears its
    // queue. The short wait is on the control/pipe thread; the Apple callback
    // itself never waits for this path.
    // The broker can coalesce On and Off before the worker ever sees On.
    // Only an explicit DisablePending waits for an idle acknowledgement.
    // Initial Off and repeated same-intent settings snapshots stay silent.
    const auto pendingContext = notifyOff && acknowledgeIdleOff && callbacks_.captureEventContext
        ? callbacks_.captureEventContext(callbacks_.context) : 0;
    const bool hasLiveState = wasEnabled || graphUnit_ || graphConverter_ || graphBound_ ||
        graphStarted_ || nativeInitialized_ || nativeStarted_ ||
        boundConverter_.load(std::memory_order_acquire) != nullptr ||
        coordinator_.Phase() != AudioCoreGatePhase::Off;
    if (!hasLiveState) {
        if (pendingContext && pendingContext != acknowledgedOffContext_ &&
            coordinator_.SinkState() == WasapiSinkState::Closed &&
            SUCCEEDED(coordinator_.ReleaseError())) {
            AdvanceEventEpochLocked();
            acknowledgedOffContext_ = pendingContext;
            Emit(AudioCoreRuntimeEvent::Disabled, S_OK);
        }
        return;
    }
    AdvanceEventEpochLocked();
    RetireCaptureLocked(false);
    registry_.RetireAll();
    graphUnit_ = nullptr;
    graphOutputUnit_ = nullptr;
    graphConverter_ = nullptr;
    graphRate_ = 0;
    graphChannels_ = 0;
    graphSourceBits_ = 0;
    graphObservationId_ = 0;
    graphStarted_ = false;
    userPauseIntent_ = false;
    nativeStartedAfterUserPause_ = false;
    seekFence_ = false;
    seekRebuild_ = {};
    streamingProducerDrainPending_ = false;
    streamingProducerDrainConverter_ = nullptr;
    streamingEofCandidateConverter_.store(nullptr, std::memory_order_release);
    endOfStreamDrainPending_ = false;
    endOfStreamDrainConverter_ = nullptr;
    directSelectionArmEpoch_.store(0, std::memory_order_release);
    directSelectionArmGeneration_.store(0, std::memory_order_release);
    transportSkipArmEpoch_.store(0, std::memory_order_release);
    transportSkipArmGeneration_.store(0, std::memory_order_release);
    transportSkipMeterDeadlineTick_.store(0, std::memory_order_release);
    directSelectionSkipEpoch_.store(0, std::memory_order_release);
    directSelectionArmDeadlineTick_.store(0, std::memory_order_release);
    pendingLocalSuccessor_ = nullptr;
    pendingLocalRebindConverter_.store(nullptr, std::memory_order_release);
    seekQueueBaseline_ = {};
    initialDepth_ = {};
    startupSeek_ = {};
    if (startupStatus_ != InitialDepthStatus::Ready) startupStatus_ = InitialDepthStatus::Invalidated;
    latestSeekEpoch_ = 0;
    seekFenceReleaseTick_ = 0;
    nativeInitialized_ = false;
    nativeStarted_ = false;
    nativeClient_.store(nullptr, std::memory_order_release);
    nativeHandoffPending_.store(false, std::memory_order_release);
    nativeGraphHandoffPending_.store(false, std::memory_order_release);
    nextTelemetryTick_ = 0;
    if (notifyOff && SUCCEEDED(coordinator_.ReleaseError())) {
        if (pendingContext) acknowledgedOffContext_ = pendingContext;
        Emit(AudioCoreRuntimeEvent::Disabled, S_OK);
    }
}

HRESULT AudioCoreRuntime::SetOutputDevice(const GUID& selected) noexcept {
    ControlScope lock(*this);
    if (IsEqualGUID(selected, asioDriver_)) return S_OK;
    if (UiEnabled() || coordinator_.Phase() != AudioCoreGatePhase::Off)
        return HRESULT_FROM_WIN32(ERROR_BUSY);
    asioDriver_ = selected;
    return S_OK;
}

void AudioCoreRuntime::SetHardwareBufferMilliseconds(std::uint32_t milliseconds) noexcept {
    if (milliseconds < 1 || milliseconds > 100) return;
    // Match the exclusive-enable lifecycle: persist/arm the new value now, but
    // never disturb the current song's tap, queue, converter or endpoint. The
    // next naturally created sink reads this value through PeriodFrames().
    hardwareBufferMs_.store(milliseconds, std::memory_order_release);
}

void AudioCoreRuntime::SetAllowResampling(bool enabled) noexcept {
    // Applied when the next generation is bound; never replace a live stream.
    allowResampling_.store(enabled, std::memory_order_release);
}

void AudioCoreRuntime::SetOutputOverrides(audio::OutputOverrides overrides) noexcept {
    // Like the hardware buffer setting, changes apply on the next bind.
    outputOverrides_.store(overrides, std::memory_order_release);
}

void AudioCoreRuntime::OnTransportPlayPause(std::uint64_t revision) noexcept {
    if (!UiEnabled()) return;
    ControlScope lock(*this);
    // An intervening click before the successor is observed makes an
    // otherwise natural Reset ambiguous. Never change playback ownership.
    earlyTail_ = {};
    if (gaplessTail_.token && (!gaplessTail_.successor ||
        (gaplessTail_.early && !gaplessTail_.resetBridged))) gaplessTail_ = {};
    // A delayed legacy click must not toggle a newer declarative snapshot.
    if (playbackStateAvailable_) return;
    if (latestPlaybackStateRevision_ != 0 &&
        (revision == 0 || revision <= latestPlaybackStateRevision_)) return;
    if (revision != 0) latestPlaybackStateRevision_ = revision;
    if (!userPauseIntent_ && (coordinator_.Phase() == AudioCoreGatePhase::Active ||
        coordinator_.Phase() == AudioCoreGatePhase::Capturing)) {
        userPauseIntent_ = true;
        resumePrebufferPending_ = false;
        resumeProducerPending_ = false;
        nativeStartedAfterUserPause_ = false;
        endpointRetry_ = {};
        UpdateHandoffWindowLocked();
        Wake();
        return;
    }

    userPauseIntent_ = false;
    nativeStartedAfterUserPause_ = false;
    UpdateHandoffWindowLocked();
    TryResumePausedSinkLocked(true);
    Wake();
}

void AudioCoreRuntime::OnTransportPlaybackUnavailable(std::uint64_t revision) noexcept {
    if (revision == 0) return;
    ControlScope lock(*this);
    if (revision <= latestPlaybackStateRevision_) return;
    latestPlaybackStateRevision_ = revision;
    seekQueueBaseline_.item = 0;
    EndAlignmentLocked();
    seekOrigin_ = {};
    CancelPauseCaptureLocked();
    lyricResume_ = {};
    gaplessTail_ = {};
    earlyTail_ = {};
    skippedOutput_ = {};
    lateDepth_ = {};
    retiredSourceRate_ = 0;
    initialDepth_ = {};
    if (startupStatus_ != InitialDepthStatus::Ready) startupStatus_ = InitialDepthStatus::Invalidated;
    playbackStateAvailable_ = false;
    activeItemReported_ = false;
    handoff::SetWindow(handoff::Window::Released);
}

void AudioCoreRuntime::OnTransportPlaybackState(std::uint64_t revision, bool playing,
                                               std::uint64_t queueItem, ManualClockStatus* diagnostic) noexcept {
    if (revision == 0) return;
    ControlScope lock(*this);
    if (revision <= latestPlaybackStateRevision_) return;
    // Sample before replacing the Playing revision or clearing seekOrigin_.
    if (earlyTail_.token) {
        if (!playing || queueItem != earlyTail_.successor) earlyTail_ = {};
    } else if (playing && queueItem && queueItem != observedPlaybackItem_ && !gaplessTail_.token) {
        StageEarlyTailLocked(queueItem);
    }
    if (gaplessTail_.token) {
        auto& tail = gaplessTail_;
        const bool selection = (tail.resetBridged || tail.early) &&
            (directSelectionArmGeneration_.load(std::memory_order_acquire) == tail.generation ||
             transportSkipArmGeneration_.load(std::memory_order_acquire) == tail.generation);
        if (selection || !queueItem || (tail.successor && queueItem != tail.successor) ||
            (!tail.successor && !playing)) {
            tail = {};
        } else if (playing && queueItem != tail.predecessor) {
            tail.successor = queueItem;
        }
    }
    if (queueItem != lyricResume_.item) {
        CancelPauseCaptureLocked();
        lyricResume_ = {};
    }
    if (!playing && observedPlaybackPlaying_) RememberLyricPauseLocked(queueItem);
    if (tailStatus_ != ManualClockStatus::None || tailReset_ != ManualClockStatus::None) {
        if (diagnostic) *diagnostic = tailReset_ != ManualClockStatus::None ? tailReset_ : tailStatus_;
        tailStatus_ = tailReset_ = ManualClockStatus::None;
    }
    latestPlaybackStateRevision_ = revision;
    if (queueItem && queueItem != startupItem_) {
        // seekEpoch is process-wide and can still refer to the previous
        // item. Only an observed new queue item can earn another first open.
        if (startupItem_) {
            // This affects measurement only. TryActivateLocked still waits
            // for the full quiet window, including all later extensions.
            const bool blocked = startupSeek_.active &&
                (startupSeek_.item ? queueItem == startupSeek_.item : seekFence_);
            startupStatus_ = blocked ? InitialDepthStatus::Seek : InitialDepthStatus::Ready;
        }
        startupItem_ = queueItem;
        if (initialDepth_.item != queueItem) {
            // A fresh endpoint can open before Apple announces the next
            // item. Only the same still-bound initial queue can be claimed.
            if (playing && !initialDepth_.item && initialDepth_.frames && !seekFence_ && !playbackItemConflict_ &&
                graphBound_ && initialDepth_.generation == coordinator_.MediaGeneration()) {
                initialDepth_.item = queueItem;
                startupStatus_ = initialDepth_.packet > 1
                    ? InitialDepthStatus::Measured : InitialDepthStatus::MissingPacket;
            } else {
                initialDepth_ = {};
            }
        }
    }
    if (lateDepth_.sample.frames) ResolveLateDepthLocked(playing, queueItem, diagnostic);
    if (!playing || queueItem != skippedOutput_.item) skippedOutput_ = {};
    if (!playing) retiredSourceRate_ = 0;
    if (!playing && (graphBound_ || initialDepth_.frames)) {
        // Resume restarts the device clock. Only keep a previously measured
        // queue size for a later, independently proven seek of this item.
        ConverterRegistrationSnapshot decoder{};
        std::uint32_t packet{};
        const bool retain = queueItem && initialDepth_.item == queueItem && initialDepth_.frames &&
            initialDepth_.packet > 1 && playbackStateAvailable_ && observedPlaybackItem_ == queueItem &&
            graphBound_ && boundPlaybackItem_ == queueItem && !playbackItemConflict_ && !seekFence_ &&
            !streamingTailFrame_ && !streamingProducerDrainPending_ && !endOfStreamDrainPending_ &&
            coordinator_.Phase() == AudioCoreGatePhase::Active &&
            coordinator_.SourceFormat().sampleRate == initialDepth_.rate &&
            registry_.Snapshot(BoundConverter(), decoder) && registry_.SameRateDecoder(decoder, &packet) &&
            packet == initialDepth_.packet;
        if (!retain) initialDepth_ = {};
        startupStatus_ = retain ? InitialDepthStatus::RetainedOnPause : InitialDepthStatus::Paused;
    }
    if (!playing || !observedPlaybackPlaying_ || queueItem != observedPlaybackItem_) {
        seekQueueBaseline_.item = 0;
        EndAlignmentLocked();
        // A first Playing may arrive just after Start. It still has to earn
        // normal bound-item attribution when the endpoint actually submits.
        if (playing && queueItem && !boundPlaybackItem_ && seekOrigin_.initial && !seekOrigin_.item)
            seekOrigin_.item = queueItem;
        else
            seekOrigin_ = {};
        outputVisualizer.Break();
    }
    playbackStateAvailable_ = true;
    observedPlaybackPlaying_ = playing;
    observedPlaybackItem_ = queueItem;
    if (graphBound_ && queueItem) {
        // An item change cannot rename the generation currently draining.
        if (boundPlaybackItem_ && boundPlaybackItem_ != queueItem) playbackItemConflict_ = true;
        if (!boundPlaybackItem_) {
            boundPlaybackItem_ = queueItem;
            if (queueItem == retiredPlaybackItem_ || endOfStreamDrainPending_ ||
                streamingProducerDrainPending_ || pendingGraphBind_.converter ||
                pendingLocalSuccessor_ || streamingEofCandidateConverter_.load(std::memory_order_acquire))
                playbackItemConflict_ = true;
        }
    }
    if (!playing) {
        activeItemReported_ = false;
        if (queueItem != 0 || !userPauseIntent_) pausedPlaybackItem_ = queueItem;
        pausedPlaybackGeneration_ = boundMediaGeneration_.load(std::memory_order_acquire);
    }
    if (!UiEnabled()) return;
    if (!playing) {
        if (!userPauseIntent_) nativeStartedAfterUserPause_ = false;
        userPauseIntent_ = true;
        resumePrebufferPending_ = false;
        resumeProducerPending_ = false;
        endpointRetry_ = {};
        // Seek may already have closed the only running endpoint. There
        // will be no second Close to arrange recovery in that case.
        UpdateHandoffWindowLocked();
        Wake();
        return;
    }
    // Apple's logical state covers every playback entry point. Native graph
    // creation/Start/seek alone still cannot revoke an outstanding pause.
    const bool sameItem = queueItem != 0 && queueItem == pausedPlaybackItem_;
    const bool freshNativeStart = nativeStartedAfterUserPause_;
    const bool resumeExisting = userPauseIntent_ && (freshNativeStart || sameItem);
    const auto generation = boundMediaGeneration_.load(std::memory_order_acquire);
    const bool changedPausedItem = pausedPlaybackGeneration_ != 0 &&
        pausedPlaybackGeneration_ == generation && pausedPlaybackItem_ != 0 &&
        queueItem != 0 && queueItem != pausedPlaybackItem_;
    if (changedPausedItem && coordinator_.Phase() == AudioCoreGatePhase::Active &&
        (userPauseIntent_ || (!nativeStarted_ && streamingProducerDrainPending_)) &&
        !endOfStreamDrainPending_) {
        // Play can cross IPC before Apple's old Stop/Uninitialize. Use the
        // existing generation-scoped selection window so that Stop abandons
        // the paused item instead of waiting for its natural producer EOF.
        // A replacement already Capturing is never armed as the old item.
        directSelectionArmGeneration_.store(
            generation, std::memory_order_release);
        directSelectionArmEpoch_.store(revision, std::memory_order_release);
        directSelectionSkipEpoch_.store(revision, std::memory_order_release);
        directSelectionArmDeadlineTick_.store(GetTickCount64() + 750,
                                              std::memory_order_release);
        // The item notification can cross IPC after the old native Stop.
        if (!nativeStarted_ && !graphControlPending_ && !graphPaused_)
            (void)RetireDirectSelectionLocked();
    }
    const bool wasPaused = userPauseIntent_;
    userPauseIntent_ = false;
    if (wasPaused) UpdateHandoffWindowLocked();
    // A short same-item pause retains Apple's running native graph and emits
    // no new Start on Play. Request its resume here. Other item transitions
    // still need the owning native Start; TryResume checks graph/client state
    // and rejects the old paused generation after a queue-item change.
    if (resumeExisting) TryResumePausedSinkLocked(true);
    if (freshNativeStart && sameItem &&
        coordinator_.SinkState() == WasapiSinkState::Running)
        pausedPlaybackGeneration_ = 0;
    // The endpoint may precede the first declarative Playing observation.
    // Publish that association once, only if this is still the same graph.
    if (!activeItemReported_ && CanAttributePlaybackLocked())
        Emit(AudioCoreRuntimeEvent::Active, S_OK);
    Wake();
}

void AudioCoreRuntime::OnTransportSelectionArm(std::uint64_t epoch) noexcept {
    if (!UiEnabled() || epoch == 0) return;
    directSelectionSkipEpoch_.store(0, std::memory_order_release);
    directSelectionArmGeneration_.store(
        boundMediaGeneration_.load(std::memory_order_acquire), std::memory_order_release);
    directSelectionArmEpoch_.store(epoch, std::memory_order_release);
    directSelectionArmDeadlineTick_.store(GetTickCount64() + 750, std::memory_order_release);
}

void AudioCoreRuntime::OnTransportSkipArm(std::uint64_t epoch) noexcept {
    if (!UiEnabled() || epoch == 0) return;
    // A rejected Previous/Next sends no matching Skip. Give the meter the
    // same guard interval as a row selection, without expiring the command.
    transportSkipMeterDeadlineTick_.store(GetTickCount64() + 750, std::memory_order_release);
    transportSkipArmGeneration_.store(
        boundMediaGeneration_.load(std::memory_order_acquire), std::memory_order_release);
    transportSkipArmEpoch_.store(epoch, std::memory_order_release);
}

void AudioCoreRuntime::OnTransportSkip(std::uint64_t epoch, ManualClockStatus* diagnostic) noexcept {
    if (!UiEnabled()) return;
    const bool directSelection =
        epoch != 0 && directSelectionArmEpoch_.load(std::memory_order_acquire) == epoch;
    const bool transportSkip =
        epoch != 0 && transportSkipArmEpoch_.load(std::memory_order_acquire) == epoch;
    if (directSelection) {
        directSelectionSkipEpoch_.store(epoch, std::memory_order_release);
    }
    ControlScope lock(*this);
    if (transportSkip) {
        const auto armedGeneration =
            transportSkipArmGeneration_.load(std::memory_order_acquire);
        transportSkipArmEpoch_.store(0, std::memory_order_release);
        transportSkipArmGeneration_.store(0, std::memory_order_release);
        transportSkipMeterDeadlineTick_.store(0, std::memory_order_release);
        const auto currentGeneration = boundMediaGeneration_.load(std::memory_order_acquire);
        if (armedGeneration == 0 || currentGeneration != armedGeneration) {
            // The successor can have opened before this acknowledgement.
            // Correlate only the observed, adjacent handoff. Its decoder
            // and complete queue must still pass the next Playing check.
            if (diagnostic) *diagnostic = ManualClockStatus::NoCandidate;
            if (armedGeneration && currentGeneration == armedGeneration + 1 &&
                lateDepth_.manualEpoch == epoch && lateDepth_.sample.generation == currentGeneration) {
                lateDepth_.confirmed = true;
                if (diagnostic) *diagnostic = ManualClockStatus::Confirmed;
            }
            Wake();
            return;
        }
    }
    if (directSelection) {
        // The legacy double-click gesture starts its target even when the
        // old item was paused. A declarative pause still takes precedence.
        if (!playbackStateAvailable_) {
            userPauseIntent_ = false;
            nativeStartedAfterUserPause_ = false;
        }
        // A new graph can bind before the confirmation crosses IPC.
        const auto armed = directSelectionArmGeneration_.load(std::memory_order_acquire);
        if (!armed || armed != boundMediaGeneration_.load(std::memory_order_acquire)) {
            Wake();
            return;
        }
    }
    // Do not invalidate a successor's timing or EOF candidate for a stale
    // confirmation targeting a generation that has already retired.
    CancelPauseCaptureLocked();
    lyricResume_ = {};
    gaplessTail_ = {};
    skippedOutput_ = {};
    streamingEofCandidateConverter_.store(nullptr, std::memory_order_release);
    seekQueueBaseline_.item = 0;
    EndAlignmentLocked();
    seekOrigin_ = {};
    lateDepth_ = {};
    retiredSourceRate_ = 0;
    initialDepth_ = {};
    if (startupStatus_ != InitialDepthStatus::Ready) startupStatus_ = InitialDepthStatus::Invalidated;
    seekRebuild_ = {};
    if (directSelection) {
        // The row pointer gesture is only an intent. Apple can reject it or
        // leave the old item selected, so keep that item's output until an
        // owning native Stop/Dispose or a replacement graph actually arrives.
        // A Stop may already have crossed IPC before the confirmation did.
        if ((!nativeStarted_ || !graphStarted_ || streamingProducerDrainPending_ ||
             endOfStreamDrainPending_) &&
            !graphControlPending_ && !graphPaused_) {
            (void)RetireDirectSelectionLocked();
        }
        Wake();
        return;
    }
    // Previous/Next cancels the armed generation. Native Stop can leave
    // that owner awaiting EOF while the replacement graph has already
    // started and staged its first PCM. No second Start is guaranteed.
    AdvanceEventEpochLocked();
    if (transportSkip && pendingGraphBind_.converter &&
        (streamingProducerDrainPending_ || endOfStreamDrainPending_)) {
        // Only the worker may take the producer lease and promote the
        // selected registration. Never poll the old graph or guess by rate.
        RetireCompletedCaptureLocked(BoundConverter());
        retiredSourceRate_ = 0;
    } else {
        RetireCaptureLocked(true);
    }
    startupSeek_ = {};
    seekFence_ = true;
    seekFenceReleaseTick_ = GetTickCount64() + 500;
    UpdateHandoffWindowLocked();
    Wake();
}

bool AudioCoreRuntime::DirectSelectionPending() const noexcept {
    const auto epoch = directSelectionArmEpoch_.load(std::memory_order_acquire);
    const auto generation = boundMediaGeneration_.load(std::memory_order_acquire);
    return epoch != 0 && generation != 0 &&
        directSelectionSkipEpoch_.load(std::memory_order_acquire) == epoch &&
        directSelectionArmGeneration_.load(std::memory_order_acquire) == generation &&
        GetTickCount64() <= directSelectionArmDeadlineTick_.load(std::memory_order_acquire);
}

bool AudioCoreRuntime::RetireDirectSelectionLocked() noexcept {
    if (!DirectSelectionPending()) return false;
    seekRebuild_ = {};
    AdvanceEventEpochLocked();
    const auto converter = boundConverter_.load(std::memory_order_acquire);
    // Preserve only an already selected, identity-checked successor. Never
    // poll/rebind the retained old graph after retiring it.
    RetireCompletedCaptureLocked(converter);
    startupSeek_ = {};
    seekFence_ = true;
    seekFenceReleaseTick_ = GetTickCount64() + 500;
    UpdateHandoffWindowLocked();
    return true;
}

void AudioCoreRuntime::OnTransportSeekBegin(std::uint64_t epoch) noexcept {
    if (!UiEnabled() || epoch == 0) return;
    streamingEofCandidateConverter_.store(nullptr, std::memory_order_release);
    ControlScope lock(*this);
    if (epoch < latestSeekEpoch_) return;
    // The automatic restore seek can precede even the first periodic
    // heartbeat. Take exactly the same validated measurement under this
    // lock, before retiring the old generation, without delaying playback.
    PlaybackProgress outgoingClock{};
    if (seekOrigin_.frames && epoch > latestSeekEpoch_)
        ReadPlaybackProgressLocked(latestPlaybackStateRevision_, observedPlaybackItem_, outgoingClock);
    AdvanceEventEpochLocked();
    const auto initialStatus = startupStatus_;
    startupStatus_ = InitialDepthStatus::Seek;
    startupSeek_ = {true};
    retiredSourceRate_ = 0;
    // A repeated begin leaves the original interval ambiguous. Preserve the
    // existing transport behavior but invalidate its diagnostic pairing.
    seekQueueBaseline_ = epoch > latestSeekEpoch_
        ? SeekQueueBaseline{epoch, nextMediaGeneration_, registry_.LatestRegistrationId()}
        : SeekQueueBaseline{};
    seekQueueBaseline_.initialStatus = initialStatus;
    EndAlignmentLocked();
    if (seekQueueBaseline_.epoch && playbackStateAvailable_ && observedPlaybackPlaying_ &&
        !userPauseIntent_ && IsAsioDriver(asioDriver_)) {
        seekQueueBaseline_.item = observedPlaybackItem_;
        if (observedPlaybackItem_) alignment_.Begin(epoch, seekQueueBaseline_.registration);
        seekQueueBaseline_.prefill = outgoingClock.seekPrefillFrames;
        seekQueueBaseline_.rate = outgoingClock.rate;
        seekQueueBaseline_.packet = outgoingClock.seekPacketFrames;
        if (!seekQueueBaseline_.prefill && initialDepth_.item &&
            initialDepth_.item == observedPlaybackItem_ && initialDepth_.packet > 1) {
            seekQueueBaseline_.prefill = initialDepth_.frames;
            seekQueueBaseline_.rate = initialDepth_.rate;
            seekQueueBaseline_.packet = initialDepth_.packet;
        }
    }
    // A late item's provisional depth has one opportunity to be paired.
    // Only a validated prefix can propagate it beyond this seek.
    if (initialStatus == InitialDepthStatus::LateItemDepth) initialDepth_ = {};
    latestSeekEpoch_ = epoch;
    seekFence_ = true;
    seekFenceReleaseTick_ = 0;
    seekRebuild_ = {};
    ConverterRegistrationSnapshot outgoing{};
    if (graphUnit_ && registry_.Snapshot(BoundConverter(), outgoing) && outgoing.bound &&
        (outgoing.registration.encodedFormat == kAlac || outgoing.registration.encodedFormat == kQlac)) {
        seekRebuild_ = {graphUnit_, outgoing.registration.outputFormat.sampleRate};
    }
    // Silence the currently audible generation as soon as the user grabs the
    // scrubber. Apple may rebuild several transient graphs while the pointer
    // moves; those graphs may capture P0, but they are not allowed to own the
    // endpoint until the matching commit settles.
    RetireCaptureLocked(true);
    UpdateHandoffWindowLocked();
    Wake();
}

AudioCoreRuntime::SeekQueueStats AudioCoreRuntime::OnTransportSeekCommit(std::uint64_t epoch) noexcept {
    if (!UiEnabled() || epoch == 0) return {};
    ControlScope lock(*this);
    if (epoch != latestSeekEpoch_) return {};
    AdvanceEventEpochLocked();
    const auto baseline = seekQueueBaseline_;
    seekQueueBaseline_ = {};
    SeekQueueStats stats{};
    stats.initialFrames = baseline.prefill;
    stats.initialStatus = baseline.initialStatus;
    stats.paired = baseline.epoch == epoch && seekFence_ && !seekFenceReleaseTick_;
    if (startupSeek_.active) {
        // Unknown, duplicated or interrupted seeks cannot grant an early
        // item transition. Do not treat the commit's own rebind as fresh.
        startupSeek_.item = stats.paired ? baseline.item : 0;
        startupSeek_.registration = registry_.LatestRegistrationId();
    }
    const auto generation = boundMediaGeneration_.load(std::memory_order_acquire);
    stats.multipleGenerations = stats.paired && nextMediaGeneration_ > baseline.generation &&
        nextMediaGeneration_ - baseline.generation > 1;
    ConverterRegistrationSnapshot before{};
    const bool candidate = stats.paired && graphBound_ && generation > baseline.generation &&
        generation == coordinator_.MediaGeneration() && graphConverter_ == BoundConverter() &&
        !pendingGraphBind_.converter && !pendingCaptureOwner_ &&
        registry_.Snapshot(graphConverter_, before) && before.bound &&
        before.registration.mediaGeneration == generation;
    stats.newRegistration = candidate && before.registrationId > baseline.registration;
    // Earlier transient converters do not matter. The final decoder must be
    // on its very first capture since creation, with one known playing item.
    const auto codec = before.registration.encodedFormat;
    const bool prefixCandidate = stats.newRegistration && baseline.item &&
        (codec == kAlac || codec == kQlac) && generation == nextMediaGeneration_ &&
        playbackStateAvailable_ && observedPlaybackPlaying_ && !userPauseIntent_ &&
        boundPlaybackItem_ == baseline.item && observedPlaybackItem_ == baseline.item &&
        !playbackItemConflict_ && !pendingLocalSuccessor_ && !streamingTailFrame_ &&
        !streamingProducerDrainPending_ && !endOfStreamDrainPending_ &&
        !graphPaused_ && !graphControlPending_ && !before.discontinuity && before.nextFrame &&
        registry_.SeekPrefixIntact(before, generation);
    // Drop any transient generation accumulated during the drag, then require
    // a genuinely quiet control-plane window before endpoint activation. Any
    // subsequent Apple graph/client mutation extends this deadline, and a new
    // seek epoch cancels it entirely until that later epoch commits.
    RetireCaptureLocked(true, false, candidate ? &stats : nullptr);
    TryBindGraphLocked();
    seekFence_ = true;
    seekFenceReleaseTick_ = GetTickCount64() + 500;
    UpdateHandoffWindowLocked();
    Wake();
    ConverterRegistrationSnapshot after{};
    stats.sameRegistrationAfterCommit = candidate && graphBound_ &&
        registry_.Snapshot(BoundConverter(), after) && after.bound &&
        after.registrationId == before.registrationId;
    std::uint32_t packet{};
    if (prefixCandidate && stats.measured && stats.sameRegistrationAfterCommit &&
        stats.discardedFrames == before.nextFrame &&
        after.registration.mediaGeneration == generation + 1 &&
        after.registration.mediaGeneration == coordinator_.MediaGeneration() &&
        registry_.SeekPrefixIntact(after, generation, &packet)) {
        stats.prefixMatched = true;
        seekOrigin_ = {epoch, after.registration.mediaGeneration, after.registrationId,
                       baseline.item, stats.discardedFrames, stats.sampleRate};
        if (baseline.rate == stats.sampleRate && packet > 1 && baseline.packet == packet)
            seekOrigin_.priorPrefill = baseline.prefill;
    }
    // A decoder may be staged but not bound at commit. Only a *first*
    // binding of a fresh registration can prove a zero discarded prefix.
    const bool unbound = !candidate && !generation && !stats.multipleGenerations;
    if (stats.paired && baseline.item && (stats.prefixMatched || unbound)) {
        const auto expected = stats.prefixMatched ? seekOrigin_.generation : baseline.generation + 1;
        pendingAlignment_ = {epoch, baseline.item, expected, baseline.registration, stats.prefixMatched};
    } else {
        EndAlignmentLocked();
    }
    return stats;
}

void AudioCoreRuntime::OnConverterCreated(void* converter,
                                           const ApplePcmFormatView& source,
                                           const ApplePcmFormatView& destination,
                                           std::uint64_t observationId,
                                           ConverterDiscovery discovery) noexcept {
    if (!UiEnabled() || !converter || destination.formatId != kAppleLinearPcm ||
        (destination.formatFlags & kAppleFormatFlagIsFloat) == 0 ||
        destination.bitsPerChannel != 32 || destination.channelsPerFrame != 2 ||
        destination.framesPerPacket != 1 || destination.sampleRate < 8000 ||
        destination.sampleRate > 768000 || !IsCandidateEncodedFormat(source.formatId)) {
        return;
    }

    const auto sourceBits = (source.bitsPerChannel == 16 ||
                             source.bitsPerChannel == 24 || source.bitsPerChannel == 32)
        ? source.bitsPerChannel : 0u;
    const bool localPcm = source.formatId == kAppleLinearPcm;
    const bool decodedLossyAac = IsLossyAacFormat(source.formatId);
    // AAC is lossy before P0, so the compressed stream has no source integer
    // bit depth to recover from a cookie. Apple exposes decoded stereo float32;
    // AME deterministically maps that work format back to signed PCM32 for the
    // exclusive endpoint, while ALAC/QLAC keep their source-lattice depth.
    const auto mappingSourceBits = decodedLossyAac ? 32u : sourceBits;
    // Local PCM is captured before Apple's local-file SRC. Register local
    // signed int32 long enough for the worker to reject it explicitly and
    // surface the dedicated playback error; it must never reach the float
    // canonical mapping path.
    constexpr std::uint32_t kAppleFormatFlagIsSignedInteger = 1u << 2;
    const bool localFloat32 = localPcm &&
        (source.formatFlags & kAppleFormatFlagIsFloat) != 0 &&
        source.bitsPerChannel == 32 && source.bytesPerFrame == 8;
    const bool localExactInteger = localPcm &&
        (source.formatFlags & kAppleFormatFlagIsFloat) == 0 &&
        (source.formatFlags & kAppleFormatFlagIsSignedInteger) != 0 &&
        sourceBits != 0 && sourceBits <= 32;
    if (localPcm && ((!localFloat32 && !localExactInteger) ||
                     source.sampleRate < 8000 || source.sampleRate > 768000 ||
                     source.channelsPerFrame != 2 || source.framesPerPacket != 1 ||
                     source.bytesPerFrame == 0 ||
                     (source.formatFlags & kAppleFormatFlagIsNonInterleaved) != 0)) {
        return;
    }
    const auto endpointBits = localFloat32 || mappingSourceBits == 32
        ? std::uint16_t{32} : std::uint16_t{24};
    const auto captureRate = localPcm ? source.sampleRate : destination.sampleRate;
    const auto captureChannels = localPcm ? source.channelsPerFrame : destination.channelsPerFrame;
    const PcmFormat outputFormat{
        captureRate, static_cast<std::uint16_t>(captureChannels),
        endpointBits, 32, PcmEncoding::SignedInteger, true,
        static_cast<std::uint16_t>(mappingSourceBits)};
    ConverterRegistration registration{};
    registration.converter = converter;
    registration.outputFormat = outputFormat;
    registration.sourceBitDepth = mappingSourceBits;
    registration.encodedFormat = source.formatId;
    registration.observationId = observationId;
    registration.mediaGeneration = 1;
    const auto& capturedAppleFormat = localPcm ? source : destination;
    registration.appleFormatFlags = capturedAppleFormat.formatFlags;
    registration.appleBytesPerPacket = capturedAppleFormat.bytesPerPacket;
    registration.appleFramesPerPacket = capturedAppleFormat.framesPerPacket;
    registration.appleBytesPerFrame = capturedAppleFormat.bytesPerFrame;
    registration.appleBitsPerChannel = capturedAppleFormat.bitsPerChannel;
    registration.appleChannelsPerFrame = capturedAppleFormat.channelsPerFrame;
    // Serialize registration/refresh with pending handoff validation. Dispose
    // invalidates the request before a reused address can be registered again.
    ControlScope lock(*this);
    if (!UiEnabled() || !registry_.Register(registration, discovery,
                                            source.sampleRate, source.framesPerPacket)) return;
    if (pendingCaptureOwner_ && pendingCaptureOwner_->paused &&
        pendingCaptureOwner_->converter == converter) {
        ConverterRegistrationSnapshot current{};
        if (!registry_.Snapshot(converter, current) ||
            current.registrationId != pendingCaptureOwner_->registrationId)
            CancelPauseCaptureLocked();
    }
    if (pendingGraphBind_.converter == converter) {
        pendingGraphBind_.observationId = observationId;
        ConverterRegistrationSnapshot refreshed{};
        if (registry_.Snapshot(converter, refreshed)) {
            pendingGraphBind_.registrationId = refreshed.registrationId;
            ArmPendingCaptureLocked(refreshed);
        }
    }
    const auto pendingRate = pendingCompressedRate_.load(std::memory_order_acquire);
    const auto pendingChannels = pendingCompressedChannels_.load(std::memory_order_acquire);
    const auto pendingBits = pendingCompressedBits_.load(std::memory_order_acquire);
    if (source.formatId == kAlac || source.formatId == kQlac) {
        if (pendingRate == destination.sampleRate && pendingChannels == destination.channelsPerFrame &&
            IsSupportedSourceDepth(static_cast<std::uint16_t>(pendingBits))) {
            registry_.UpdateSourcePrecision(converter, pendingBits, pendingRate, pendingChannels);
        }
    }
}

bool AudioCoreRuntime::IsConverterRegistered(void* converter) const noexcept {
    ConverterRegistrationSnapshot snapshot{};
    return registry_.Snapshot(converter, snapshot);
}

bool AudioCoreRuntime::IsP0Converter(void* converter) const noexcept {
    ConverterRegistrationSnapshot snapshot{};
    if (!converter || !registry_.Snapshot(converter, snapshot)) return false;
    return snapshot.registration.encodedFormat == kAlac ||
           snapshot.registration.encodedFormat == kQlac ||
           IsLossyAacFormat(snapshot.registration.encodedFormat);
}

bool AudioCoreRuntime::IsConverterBound(void* converter) const noexcept {
    ConverterRegistrationSnapshot snapshot{};
    return converter && boundConverter_.load(std::memory_order_acquire) == converter &&
           registry_.Snapshot(converter, snapshot) && snapshot.bound &&
           snapshot.registration.mediaGeneration == coordinator_.MediaGeneration() &&
           coordinator_.IsEnabled();
}

void AudioCoreRuntime::OnConverterSourcePrecision(void* converter,
                                                  std::uint32_t sourceBitDepth,
                                                  std::uint32_t sampleRate,
                                                  std::uint32_t channels) noexcept {
    if (!UiEnabled()) return;
    pendingCompressedRate_.store(sampleRate, std::memory_order_release);
    pendingCompressedChannels_.store(channels, std::memory_order_release);
    pendingCompressedBits_.store(sourceBitDepth, std::memory_order_release);
    void* matchedConverter = nullptr;
    const bool direct = registry_.UpdateSourcePrecision(
        converter, sourceBitDepth, sampleRate, channels);
    if (!direct) {
        registry_.UpdateCompressedPrecision(sourceBitDepth, sampleRate, channels, 0,
                                             matchedConverter);
    } else {
        matchedConverter = converter;
    }
    ControlScope lock(*this);
    if (!graphConverter_ && graphUnit_ && graphRate_ == sampleRate &&
        graphChannels_ == channels) {
        void* candidate = matchedConverter;
        if (!candidate && registry_.FindCandidate(sampleRate, channels, sourceBitDepth,
                                                  graphObservationId_, candidate)) {
            graphConverter_ = candidate;
        } else if (candidate) {
            graphConverter_ = candidate;
        }
    }
    TryBindGraphLocked();
    Wake();
}

bool AudioCoreRuntime::BridgeTailResetLocked(void* converter,
                                             AudioCoreConverterRegistry::TailReset previous,
                                             std::uint64_t nonce) noexcept {
    auto& tail = gaplessTail_;
    // The new item is eligible only when it was independently observed and
    // verified *before* the EOF. A switch during the Reset is ambiguous.
    const bool identity = tail.early
        ? tail.successor && tail.successor == observedPlaybackItem_ && playbackItemConflict_
        : !tail.successor && tail.predecessor == observedPlaybackItem_ && !playbackItemConflict_;
    if (!nonce || !previous.prior || previous.prior != tail.token || tail.resetBridged ||
        !tail.frame || previous.frames != tail.frame || streamingTailFrame_ != tail.frame ||
        !tail.predecessor || !identity ||
        !UiEnabled() || !playbackStateAvailable_ || !observedPlaybackPlaying_ ||
        !graphBound_ || graphConverter_ != converter || graphPaused_ || graphControlPending_ ||
        tail.generation != boundMediaGeneration_.load(std::memory_order_acquire) ||
        tail.generation != coordinator_.MediaGeneration() ||
        boundPlaybackItem_ != tail.predecessor ||
        directSelectionArmGeneration_.load(std::memory_order_acquire) == tail.generation ||
        transportSkipArmGeneration_.load(std::memory_order_acquire) == tail.generation ||
        userPauseIntent_ || seekFence_ || resumePrebufferPending_ || resumeProducerPending_ ||
        endOfStreamDrainPending_ || streamingProducerDrainPending_ || pendingGraphBind_.converter ||
        pendingLocalSuccessor_ || coordinator_.Phase() != AudioCoreGatePhase::Active ||
        coordinator_.SinkState() != WasapiSinkState::Running || !coordinator_.Sink().UsesAsio() ||
        coordinator_.IsResampling() || !coordinator_.IsSourceMappingExact() ||
        FAILED(coordinator_.ProducerError()) || FAILED(coordinator_.ReleaseError())) return false;
    const auto source = coordinator_.Stats();
    ConverterRegistrationSnapshot current{};
    std::uint32_t packet{};
    if (source.capturedFrames != tail.frame || source.droppedFrames || source.source.mappingFailures ||
        !registry_.Snapshot(converter, current) || !current.discontinuity || current.nextFrame ||
        current.registration.mediaGeneration != tail.generation ||
        (current.registration.encodedFormat != kAlac && current.registration.encodedFormat != kQlac) ||
        !registry_.TailIntact(current, nonce, &packet) || packet <= 1 ||
        callbackDepth_.load(std::memory_order_acquire) ||
        streamingEofCandidateConverter_.load(std::memory_order_acquire) != converter) return false;
    // Only this runtime's matching tail witness changes. No source data,
    // prefix, ownership or playback state is restored by the Reset itself.
    tail.token = nonce;
    tail.resetBridged = true;
    return true;
}

void AudioCoreRuntime::OnConverterCursorChanged(void* converter) noexcept {
    // A successful cursor change can occur without Reset. The decoder
    // address alone no longer proves that the paused audio is adjacent.
    if (!converter || pendingDeferredConverter_.load(std::memory_order_acquire) != converter) return;
    ControlScope lock(*this);
    if (pendingCaptureOwner_ && pendingCaptureOwner_->converter == converter)
        CancelPauseCaptureLocked();
}

void AudioCoreRuntime::OnConverterReset(void* converter, bool forceTimelineRetire) noexcept {
    if (!UiEnabled()) return;
    const bool atEof = converter && streamingEofCandidateConverter_.load(std::memory_order_acquire) == converter;
    AudioCoreConverterRegistry::TailReset previous{};
    std::uint64_t nonce{};
    if (atEof && !forceTimelineRetire && !callbackDepth_.load(std::memory_order_acquire)) {
        nonce = ++nextTailToken_;
        previous = registry_.ResetAtEof(converter, nonce);
    } else {
        registry_.Reset(converter);
    }
    ControlScope lock(*this);
    const bool bound = boundConverter_.load(std::memory_order_acquire) == converter;
    if (nonce && bound && BridgeTailResetLocked(converter, previous, nonce)) {
        tailReset_ = gaplessTail_.early ? ManualClockStatus::TailEarlyResetBridged :
                                         ManualClockStatus::TailResetBridged;
    } else if (!forceTimelineRetire && (gaplessTail_.token || lyricResume_.tailToken)) {
        ConverterRegistrationSnapshot d{};
        if (bound || (lyricResume_.awaitingBind && registry_.Snapshot(converter, d) &&
                      d.registrationId == lyricResume_.registration)) {
            tailReset_ = userPauseIntent_ ? ManualClockStatus::TailResetDuringPause :
                atEof ? ManualClockStatus::TailResetAtEof : ManualClockStatus::TailResetAfterEof;
        }
    }
    if (pendingCaptureOwner_ && pendingCaptureOwner_->converter == converter)
        CancelPauseCaptureLocked();
    if (forceTimelineRetire) {
        // Ordinary local-file seeking has a version-locked Reset fingerprint.
        // Unlike the streaming natural-repeat Reset, its eager-decoded staging
        // and already-captured ACv2 frames belong to the old media position and
        // must not survive into the new timeline.
        if (bound) RetireCaptureLocked(true);
        if (graphConverter_ == converter) TryBindGraphLocked();
        Wake();
        return;
    }
    if (bound) {
        // A non-seek Reset is not, by itself, permission to discard captured
        // media. Apple issues ordinary Reset during natural repeat/gapless and
        // local EOF handoff, and its control flags can already be changing by
        // the time the Reset callback reaches us. Retiring based on that
        // transient graph state can drop a valid short terminal tail before
        // converter Dispose has a chance to seal/drain it. Preserve the bound
        // generation here; an explicit seek uses forceTimelineRetire above,
        // while subsequent Dispose/Stop lifecycle decides EOS vs retirement.
    }
    Wake();
}

bool AudioCoreRuntime::BeginEndOfStreamDrainLocked(void* converter,
                                                   bool requireShortTail) noexcept {
    if (!converter || endOfStreamDrainPending_ || !graphBound_ ||
        boundConverter_.load(std::memory_order_acquire) != converter ||
        coordinator_.Phase() != AudioCoreGatePhase::Active) {
        return false;
    }
    if (requireShortTail) {
        const auto pendingSourceFrames = coordinator_.PendingSourceFrames();
        const auto period = requiredPrebufferFrames_ != 0
            ? requiredPrebufferFrames_ : PeriodFrames(graphRate_);
        if (period == 0 || !coordinator_.HasPendingAudio() || pendingSourceFrames > period) return false;
    }
    if (!coordinator_.SealEndOfStream()) return false;
    endOfStreamDrainPending_ = true;
    endOfStreamDrainConverter_ = converter;
    endOfStreamDrainUnit_ = graphUnit_;
    return true;
}

bool AudioCoreRuntime::OnLocalEndOfStream(void* converter) noexcept {
    if (!UiEnabled() || !converter) return false;

    // Direct playlist activation is a double-press gesture. The first press
    // arms a short control-plane epoch; Apple can dispose the local converter
    // only ~3 ms after the second press, faster than UI->Broker->Agent IPC can
    // deliver the confirming skip. If an armed epoch is still live, allow a
    // bounded confirmation window before classifying Dispose as natural EOS.
    const auto armedEpoch = directSelectionArmEpoch_.load(std::memory_order_acquire);
    const auto armedDeadline = directSelectionArmDeadlineTick_.load(std::memory_order_acquire);
    const bool selectionArmLive = armedEpoch != 0 && GetTickCount64() <= armedDeadline;
    if (selectionArmLive) {
        const auto waitDeadline = std::min<ULONGLONG>(armedDeadline, GetTickCount64() + 120);
        while (GetTickCount64() <= waitDeadline &&
               directSelectionSkipEpoch_.load(std::memory_order_acquire) != armedEpoch) {
            Sleep(2);
        }
        if (directSelectionSkipEpoch_.load(std::memory_order_acquire) == armedEpoch) {
            return false;
        }
    } else if (armedEpoch != 0) {
        // A completed direct-selection gesture must not poison later natural
        // EOF classification. Expired arm/skip epochs are cleared before any
        // later converter retirement is classified.
        std::uint64_t expected = armedEpoch;
        if (directSelectionArmEpoch_.compare_exchange_strong(
                expected, 0, std::memory_order_acq_rel, std::memory_order_acquire)) {
            directSelectionArmGeneration_.store(0, std::memory_order_release);
            directSelectionSkipEpoch_.store(0, std::memory_order_release);
            directSelectionArmDeadlineTick_.store(0, std::memory_order_release);
        }
    }

    ControlScope lock(*this);
    if (selectionArmLive &&
        directSelectionSkipEpoch_.load(std::memory_order_acquire) == armedEpoch) {
        return false;
    }
    // A non-seek Reset may have already sealed this exact local generation
    // before AudioConverterDispose enters. Treat that state as success so the
    // Dispose hook knows to queue any prefetched successor behind the terminal
    // drain instead of attempting an immediate rebind and losing the successor.
    if (endOfStreamDrainPending_ && endOfStreamDrainConverter_ == converter) {
        return true;
    }
    ConverterRegistrationSnapshot snapshot{};
    if (!registry_.Snapshot(converter, snapshot) ||
        snapshot.registration.encodedFormat != kAppleLinearPcm) {
        return false;
    }
    // Pending audio includes submitted device frames. An empty sealed source
    // carries EOS without acquiring another silence period, so both native
    // and converted output can finish their hardware-clock drain here.
    if (!coordinator_.HasPendingAudio()) return false;
    const bool sealed = BeginEndOfStreamDrainLocked(converter, false);
    if (sealed) Wake();
    return sealed;
}

void AudioCoreRuntime::SetPendingLocalSuccessor(void* converter) noexcept {
    if (!UiEnabled() || !converter) return;
    ControlScope lock(*this);
    pendingLocalSuccessor_ = converter;
    Wake();
}

void AudioCoreRuntime::RequestLocalSuccessorBind(void* converter) noexcept {
    if (!UiEnabled() || !converter) return;
    if (boundConverter_.load(std::memory_order_acquire) != nullptr) return;
    pendingLocalRebindConverter_.store(converter, std::memory_order_release);
    Wake();
}

void AudioCoreRuntime::OnConverterDisposed(void* converter) noexcept {
    if (!UiEnabled() || !converter) return;
    ControlScope lock(*this);
    registry_.Retire(converter);
    if (boundConverter_.load(std::memory_order_acquire) == converter &&
        RetireDirectSelectionLocked()) {
        Wake();
        return;
    }
    // A prefetched successor can itself be disposed before becoming bound.
    // Cancel it even in that case, before this address can be reused.
    if (pendingCaptureOwner_ && pendingCaptureOwner_->converter == converter)
        CancelPauseCaptureLocked();
    if (pendingGraphBind_.converter == converter) {
        pendingGraphBind_ = {};
        ClearPendingCaptureLocked();
    }
    if (graphConverter_ == converter) graphConverter_ = nullptr;
    if (boundConverter_.load(std::memory_order_acquire) == converter) {
        // A sealed generation retains its mapped terminal tail until the sink
        // reports completion (the device-clock drain applies to every output format).
        if (!endOfStreamDrainPending_ || endOfStreamDrainConverter_ != converter) {
            RetireCompletedCaptureLocked(converter);
        }
    }
    Wake();
}

bool AudioCoreRuntime::TryBindLocalSuccessor(void* converter) noexcept {
    if (!UiEnabled() || !converter) return false;
    ControlScope lock(*this);
    ConverterRegistrationSnapshot snapshot{};
    if (!registry_.Snapshot(converter, snapshot) ||
        snapshot.registration.encodedFormat != kAppleLinearPcm ||
        !graphUnit_ || !graphStarted_ || graphBound_) {
        return false;
    }
    graphConverter_ = converter;
    graphRate_ = snapshot.registration.outputFormat.sampleRate;
    graphChannels_ = snapshot.registration.outputFormat.channels;
    graphSourceBits_ = snapshot.registration.sourceBitDepth;
    graphObservationId_ = snapshot.registration.observationId;
    TryBindGraphLocked();
    const bool bound = graphBound_ &&
        boundConverter_.load(std::memory_order_acquire) == converter;
    if (bound) Wake();
    return bound;
}

void AudioCoreRuntime::ClearPendingCaptureLocked() noexcept {
    pendingDeferredConverter_.store(nullptr, std::memory_order_release);
    pendingCapture_.store(nullptr, std::memory_order_release);
    while (callbackDepth_.load(std::memory_order_acquire) != 0) SwitchToThread();
    pendingCaptureOwner_.reset();
    pendingCaptureAllocationFailed_ = false;
}

void AudioCoreRuntime::CancelPauseCaptureLocked() noexcept {
    if (!pendingCaptureOwner_ || !pendingCaptureOwner_->paused) return;
    ClearPendingCaptureLocked();
    lyricResume_ = {};
}

void AudioCoreRuntime::ArmPendingCaptureLocked(const ConverterRegistrationSnapshot& snapshot,
                                             bool pause) noexcept {
    // Local/pre-SRC PCM already has its own source-side staging reservoir.
    // Only the exact graph-selected compressed decoder is admitted here.
    if (snapshot.registration.encodedFormat == kAppleLinearPcm) return;
    if (pendingCaptureOwner_ && pendingCaptureOwner_->converter == snapshot.registration.converter &&
        pendingCaptureOwner_->registrationId == snapshot.registrationId) return;
    ClearPendingCaptureLocked();
    pendingDeferredConverter_.store(snapshot.registration.converter, std::memory_order_release);
    try {
        auto capture = std::make_unique<PendingCapture>();
        capture->converter = snapshot.registration.converter;
        capture->registrationId = snapshot.registrationId;
        capture->format = snapshot.registration.outputFormat;
        capture->paused = pause;
        if (pause) capture->reservedBlocks = coordinator_.BufferedBlocks();
        pendingCaptureOwner_ = std::move(capture);
        pendingCapture_.store(pendingCaptureOwner_.get(), std::memory_order_release);
    } catch (...) {
        pendingCaptureAllocationFailed_ = true;
    }
}

bool AudioCoreRuntime::ShouldDeferPcmPull(void* converter, std::uint32_t requestedFrames) noexcept {
    callbackDepth_.fetch_add(1, std::memory_order_acq_rel);
    bool defer{};
    if (UiEnabled() && pendingDeferredConverter_.load(std::memory_order_acquire) == converter) {
        const auto* capture = pendingCapture_.load(std::memory_order_acquire);
        const auto blocks = 1u + (std::max(1u, requestedFrames) - 1u) / kMaxBlockFrames;
        defer = !capture || capture->failed.load(std::memory_order_acquire) ||
            capture->reservedBlocks + capture->queue.Size() + blocks > kProductionQueueCapacity ||
            !capture->queue.CanAccept(std::max(1u, requestedFrames));
    }
    callbackDepth_.fetch_sub(1, std::memory_order_acq_rel);
    return defer;
}

bool AudioCoreRuntime::StagePendingPcm(const ConverterRegistrationSnapshot& snapshot,
                                      const ApplePcmFormatView& format,
                                      const ApplePcmBufferListView& list,
                                      std::uint32_t packets) noexcept {
    auto* capture = pendingCapture_.load(std::memory_order_acquire);
    if (!capture || capture->converter != snapshot.registration.converter ||
        capture->registrationId != snapshot.registrationId ||
        capture->failed.load(std::memory_order_acquire) ||
        snapshot.registration.outputFormat.sampleRate != format.sampleRate ||
        snapshot.registration.outputFormat.channels != format.channelsPerFrame) return false;
    ApplePcmOutputView output{};
    if (!ParseApplePcmOutput(format, list, packets, output)) return false;
    const auto firstFrame = capture->nextFrame;
    const bool pushed = output.layout == ApplePcmLayout::InterleavedFloat32
        ? capture->queue.TryPush(capture->format, 1, capture->sequence, firstFrame,
                                 output.interleaved, output.frames, firstFrame == 0, false)
        : capture->queue.TryPushPlanar(capture->format, 1, capture->sequence, firstFrame,
                                       output.left, output.right, output.frames, firstFrame == 0, false);
    if (!pushed) {
        capture->failed.store(true, std::memory_order_release);
        return false;
    }
    capture->nextFrame += output.frames;
    if (callbacks_.deepDiagnostics) {
        acceptedCalls_.fetch_add(1, std::memory_order_relaxed);
        acceptedFrames_.fetch_add(output.frames, std::memory_order_relaxed);
    }
    return true;
}

bool AudioCoreRuntime::PromotePendingPcmLocked(void* converter) noexcept {
    if (pendingDeferredConverter_.load(std::memory_order_acquire) != converter) {
        ClearPendingCaptureLocked();
        return true;
    }
    pendingCapture_.store(nullptr, std::memory_order_release);
    while (callbackDepth_.load(std::memory_order_acquire) != 0) SwitchToThread();
    auto* capture = pendingCaptureOwner_.get();
    ConverterRegistrationSnapshot snapshot{};
    bool good = !pendingCaptureAllocationFailed_ && capture &&
        registry_.Snapshot(converter, snapshot) && capture->registrationId == snapshot.registrationId &&
        !capture->failed.load(std::memory_order_acquire);
    std::uint64_t restored{};
    if (capture && capture->paused) {
        // BindLyricSourceLocked checked decoder lifetime, track, generation,
        // seek epoch and reset history. A failed proof forbids replay, even
        // when the converter address happens to be identical.
        if (!good || !lyricResume_.source.packet || lyricResume_.awaitingBind ||
            !LyricDecoderMatchesLocked(snapshot) || capture->format != snapshot.registration.outputFormat) {
            CancelPauseCaptureLocked();
            return true;
        }
        if (auto* old = capture->unread.get()) {
            const auto remaining = old->QueuedFrames() - capture->firstOffset;
            if (remaining > lyricResume_.source.carried ||
                old->Size() + capture->queue.Size() > kProductionQueueCapacity) {
                CancelPauseCaptureLocked();
                return true;
            }
            // The first block may have already been partly sent to the DAC.
            // Restore the rest before any Fill that beat AudioUnitInitialize.
            // These frames have already passed the tap exactly once.
            auto skip = capture->firstOffset;
            while (auto* block = old->Front()) {
                std::uint64_t first{};
                bool discontinuity{};
                const auto count = block->frames - skip;
                if (block->format != coordinator_.SourceFormat() || skip >= block->frames ||
                    !registry_.ClaimFrames(converter, count, first, discontinuity) ||
                    first != restored || !coordinator_.PushP0Interleaved(first,
                        block->samples.data() + skip * kSupportedChannels, count, discontinuity, false)) {
                    good = false;
                    break;
                }
                restored += count;
                skip = 0;
                old->Pop();
            }
            good = good && restored == remaining;
            if (good) lyricResume_.source.carried -= restored;
        }
    }
    while (good) {
        auto* block = capture->queue.Front();
        if (!block) break;
        std::uint64_t firstFrame{};
        bool discontinuity{};
        good = registry_.ClaimFrames(converter, block->frames, firstFrame, discontinuity) &&
            firstFrame == restored + block->firstFrame &&
            tap_.OnInterleaved(converter, firstFrame, block->samples.data(), block->frames,
                               discontinuity, false);
        if (good) capture->queue.Pop();
    }
    ClearPendingCaptureLocked();
    return good;
}

void AudioCoreRuntime::OnAudioUnitInitialized(void* unit, void* candidateConverter,
                                               std::uint32_t sampleRate,
                                               std::uint32_t channels,
                                               std::uint32_t sourceBitDepth,
                                               std::uint64_t observationId,
                                               bool advisorySourcePrecision) noexcept {
    if (!UiEnabled() || !unit) return;
    ControlScope lock(*this);
    ExtendSeekQuietPeriodLocked();
    if (!candidateConverter && sampleRate != 0 && channels != 0) {
        if (advisorySourcePrecision) {
            // A historical cookie can describe an already disposed decoder.
            // Only the exact observation or a unique newer live lossless
            // source can supply precision for this cross-thread AudioUnit.
            const auto hintedDepth = sourceBitDepth;
            if (!registry_.FindCandidateAnyPrecision(sampleRate, channels, observationId,
                                                       candidateConverter, sourceBitDepth)) {
                // After a sealed streaming EOF and Uninitialize of the same child,
                // the old source can still be draining at a different source depth.
                // Exclude only that bound registration from the usual uniqueness check.
                const auto& previousSource = coordinator_.SourceFormat();
                ConverterRegistrationSnapshot predecessor{};
                std::uint64_t ignoredRegistrationId{};
                if (endOfStreamDrainPending_ && !graphUnit_ && unit == endOfStreamDrainUnit_ &&
                    !seekFence_ && !userPauseIntent_ && !DirectSelectionPending() &&
                    hintedDepth != 0 && previousSource.sampleRate == sampleRate &&
                    previousSource.channels == channels && previousSource.sourceValidBits != hintedDepth &&
                    registry_.Snapshot(endOfStreamDrainConverter_, predecessor) && predecessor.bound &&
                    predecessor.registration.mediaGeneration == coordinator_.MediaGeneration() &&
                    predecessor.registration.observationId < observationId &&
                    (predecessor.registration.encodedFormat == kAlac ||
                     predecessor.registration.encodedFormat == kQlac)) {
                    ignoredRegistrationId = predecessor.registrationId;
                }

                void* liveConverter{};
                std::uint32_t liveBits{};
                const bool uniqueLive = registry_.FindCandidateAnyPrecision(
                    sampleRate, channels, 0, liveConverter, liveBits, true, ignoredRegistrationId);
                // A seek can leave transient decoders registered after the child
                // is torn down. Retry the uniqueness check only for the same child
                // with a fresh cookie and decoder registration after its teardown.
                const bool uniqueAfterSeek = !uniqueLive && seekFence_ && !graphUnit_ &&
                    !userPauseIntent_ && !DirectSelectionPending() && seekRebuild_.unit == unit &&
                    seekRebuild_.sampleRate == sampleRate && seekRebuild_.lastRegistration != 0 &&
                    observationId > seekRebuild_.lastObservation &&
                    registry_.FindCandidateAnyPrecision(sampleRate, channels, 0, liveConverter,
                                                        liveBits, true, 0, seekRebuild_.lastRegistration);
                ConverterRegistrationSnapshot live{};
                if ((uniqueLive || uniqueAfterSeek) && liveBits != 0 &&
                    ((ignoredRegistrationId == 0 && !uniqueAfterSeek) || liveBits == hintedDepth) &&
                    registry_.Snapshot(liveConverter, live) &&
                    (live.registration.encodedFormat == kAlac ||
                     live.registration.encodedFormat == kQlac) &&
                    live.registration.observationId > observationId) {
                    candidateConverter = liveConverter;
                    sourceBitDepth = liveBits;
                    observationId = live.registration.observationId;
                }
            }
        } else if (sourceBitDepth != 0) {
            registry_.FindCandidate(sampleRate, channels, sourceBitDepth, observationId,
                                    candidateConverter);
        } else {
            registry_.FindCandidateAnyPrecision(sampleRate, channels, observationId,
                                                 candidateConverter, sourceBitDepth);
        }
    }
    // Apple initializes the hardware-output parent AudioUnit after the child
    // graph unit that owns the P0 converter (the inverse order of the parent
    // Start edge OnAudioUnitStarted already handles). That parent init exposes
    // no LPCM input format and resolves no candidate; treating it as a graph
    // identity change retired the bind created milliseconds earlier, so capture
    // died below the prebuffer threshold and no attempt ever activated (ENG-1).
    // A formatless, candidate-less init while a bind is live or pending belongs
    // to the current graph: leave the graph identity alone.
    if (!candidateConverter && sampleRate == 0 && channels == 0 &&
        (graphBound_ || pendingGraphBind_.converter ||
         (pendingCaptureOwner_ && pendingCaptureOwner_->paused))) {
        return;
    }
    const bool graphIdentityChanged =
        graphUnit_ != unit || graphConverter_ != candidateConverter;
    if (graphIdentityChanged) (void)RetireDirectSelectionLocked();
    pendingGraphBind_ = {};
    if (pendingDeferredConverter_.load(std::memory_order_acquire) &&
        pendingDeferredConverter_.load(std::memory_order_acquire) != candidateConverter) {
        // An unknown or different selected graph cancels the previous
        // successor's reservoir, even while the old endpoint still drains.
        if (pendingCaptureOwner_ && pendingCaptureOwner_->paused) CancelPauseCaptureLocked();
        else ClearPendingCaptureLocked();
    }
    if (graphIdentityChanged && !endOfStreamDrainPending_ &&
        !streamingProducerDrainPending_) {
        if (graphBound_) RetireCaptureLocked(true);
        // The parent/output AudioUnit is generation-scoped. Forget the old
        // pointer at the graph-identity boundary so a late Stop from the prior
        // graph cannot retire the successor. A Start belonging to the new graph
        // will repopulate graphOutputUnit_.
        graphOutputUnit_ = nullptr;
    }
    endOfStreamDrainUnit_ = nullptr;
    seekRebuild_ = {};
    graphUnit_ = unit;
    graphConverter_ = candidateConverter;
    graphRate_ = sampleRate;
    graphChannels_ = channels;
    graphSourceBits_ = sourceBitDepth;
    graphObservationId_ = observationId;
    graphStarted_ = false;
    TryBindGraphLocked();
    Wake();
}

void AudioCoreRuntime::OnAudioUnitStarted(void* unit) noexcept {
    if (!UiEnabled()) return;
    ControlScope lock(*this);
    ExtendSeekQuietPeriodLocked();
    graphPaused_ = false;
    graphControlPending_ = false;
    coordinator_.SetSinkResumeBlocked(false);
    if (graphUnit_ == unit) {
        graphStarted_ = true;
        TryBindGraphLocked();
    } else if ((graphBound_ || pendingGraphBind_.converter) && graphUnit_ && unit) {
        // Apple starts the hardware-output parent AudioUnit (for example
        // auou/7820) after initializing the child graph AudioUnit that owns
        // the P0 converter (7823). The child identity is already fixed by
        // the stream-format commit and bound converter, so this first parent
        // start is the graph-start edge for activation purposes.
        graphStarted_ = true;
        graphOutputUnit_ = unit;
    }
    if (!userPauseIntent_) TryResumePausedSinkLocked();
    Wake();
}

void AudioCoreRuntime::OnAudioUnitStopped(void* unit) noexcept {
    if (!UiEnabled()) return;
    if (nativeGraphHandoffPending_.load(std::memory_order_acquire)) return;
    ControlScope lock(*this);
    // A late Stop from an older graph must not arm a drain on the successor.
    if (graphUnit_ != unit && graphOutputUnit_ != unit) return;
    ExtendSeekQuietPeriodLocked();
    if (graphControlPending_ || graphPaused_ || userPauseIntent_) {
        // A graph stop issued by the runtime worker is an intentional media
        // timeline pause for a P0/network wait.  It must not retire the v2
        // generation the way a user/Apple lifecycle stop does.
        if (graphUnit_ == unit) graphStarted_ = false;
        return;
    }

    if (RetireDirectSelectionLocked()) {
        graphStarted_ = false;
        if (graphOutputUnit_ == unit) graphOutputUnit_ = nullptr;
        Wake();
        return;
    }

    const auto converter = boundConverter_.load(std::memory_order_acquire);
    if (!endOfStreamDrainPending_ && !streamingProducerDrainPending_ &&
        !seekFence_ && converter && IsP0Converter(converter)) {
        // Native-client identity can already point at a prefetched successor
        // by the time the old output AudioUnit stops. Do not guess EOS from
        // the current queue depth. Preserve the old streaming generation until
        // HookDll flushes the still-live P0 converter to producedPackets==0.
        streamingProducerDrainPending_ = true;
        streamingProducerDrainConverter_ = converter;
    } else if (!endOfStreamDrainPending_ && !streamingProducerDrainPending_ &&
               !seekFence_) {
        // Local EOF normally seals from Reset/Dispose. Keep the historical
        // short-tail fallback only for non-streaming generations.
        (void)BeginEndOfStreamDrainLocked(converter, true);
    }

    if (graphOutputUnit_ == unit) {
        graphOutputUnit_ = nullptr;
        graphStarted_ = false;
        if (!endOfStreamDrainPending_ && !streamingProducerDrainPending_) {
            RetireCaptureLocked(true);
        }
    } else if (graphUnit_ == unit) {
        graphStarted_ = false;
        if (!endOfStreamDrainPending_ && !streamingProducerDrainPending_) {
            RetireCaptureLocked(true);
        }
    }
    Wake();
}

void AudioCoreRuntime::OnAudioUnitUninitialized(void* unit, std::uint64_t lastObservation) noexcept {
    if (!UiEnabled()) return;
    ControlScope lock(*this);
    if (graphUnit_ != unit) return;
    ExtendSeekQuietPeriodLocked();
    (void)RetireDirectSelectionLocked();
    if (seekFence_ && seekRebuild_.unit == unit && lastObservation != 0) {
        seekRebuild_.lastObservation = lastObservation;
        seekRebuild_.lastRegistration = registry_.LatestRegistrationId();
    }
    pendingGraphBind_ = {};
    if (pendingCaptureOwner_ && pendingCaptureOwner_->paused) lyricResume_ = {};
    ClearPendingCaptureLocked();
    graphPaused_ = false;
    graphControlPending_ = false;
    if (!endOfStreamDrainPending_ && !streamingProducerDrainPending_) {
        // A long pause destroys Apple's graph even though the decoder may
        // continue in the next one. Publish staging BEFORE unbinding it.
        ConverterRegistrationSnapshot retiring{};
        if (userPauseIntent_ && !seekFence_ && !DirectSelectionPending() &&
            lyricResume_.source.packet && coordinator_.EndpointReleased() &&
            registry_.Snapshot(BoundConverter(), retiring) && LyricDecoderMatchesLocked(retiring))
            ArmPendingCaptureLocked(retiring, true);
        RetireCaptureLocked(false, pendingCaptureOwner_ && pendingCaptureOwner_->paused);
    }
    graphUnit_ = nullptr;
    graphOutputUnit_ = nullptr;
    graphConverter_ = nullptr;
    graphRate_ = 0;
    graphChannels_ = 0;
    graphSourceBits_ = 0;
    graphObservationId_ = 0;
    graphStarted_ = false;
    Wake();
}

void AudioCoreRuntime::OnNativeClientInitialized(void* client, const wchar_t* endpoint,
                                                  AUDCLNT_SHAREMODE, DWORD,
                                                  const WAVEFORMATEX*, HRESULT result,
                                                  std::uint32_t stereoFloatRate) noexcept {
    if (!UiEnabled() || FAILED(result) || !client) return;
    ControlScope lock(*this);
    alignment_.Initialize(client, stereoFloatRate);
    ExtendSeekQuietPeriodLocked();
    nativeClient_.store(client, std::memory_order_release);
    nativeInitialized_ = true;
    nativeStarted_ = false;
    nativeEndpoint_ = endpoint ? endpoint : L"";
    Wake();
}

void AudioCoreRuntime::OnNativeClientStarted(void* client, HRESULT result,
                                             std::optional<std::uint32_t> initialPadding) noexcept {
    if (!UiEnabled() || FAILED(result) || !client) return;
    ControlScope lock(*this);
    alignment_.Start(client, initialPadding);
    ExtendSeekQuietPeriodLocked();
    nativeClient_.store(client, std::memory_order_release);
    nativeInitialized_ = true;
    nativeStarted_ = true;
    if (userPauseIntent_ || resumeProducerPending_) nativeStartedAfterUserPause_ = true;
    TryBindGraphLocked();
    if (!userPauseIntent_) TryResumePausedSinkLocked();
    if (!userPauseIntent_ && playbackStateAvailable_ && observedPlaybackItem_ != 0 &&
        observedPlaybackItem_ == pausedPlaybackItem_ &&
        coordinator_.SinkState() == WasapiSinkState::Running)
        pausedPlaybackGeneration_ = 0;
    Wake();
}

bool AudioCoreRuntime::BeforeNativeClientStop(void* client) noexcept {
    if (!UiEnabled() || !client) return false;
    if (nativeHandoffPending_.load(std::memory_order_acquire)) return false;

    void* converter{};
    {
        ControlScope lock(*this);
        if (nativeClient_.load(std::memory_order_acquire) != client) return false;
        if (DirectSelectionPending()) return false;
        if (graphControlPending_ || graphPaused_ || userPauseIntent_ || seekFence_ ||
            endOfStreamDrainPending_ || coordinator_.Phase() != AudioCoreGatePhase::Active) {
            return false;
        }
        converter = boundConverter_.load(std::memory_order_acquire);
        if (!converter || !IsP0Converter(converter)) return false;
        if (streamingEofCandidateConverter_.load(std::memory_order_acquire) == converter) {
            return true;
        }
    }

    // Keep the existing software native scheduler alive while waiting. This
    // does not call AudioConverterFillComplexBuffer directly and therefore
    // preserves Apple's queue-head advance/release transaction. The window is
    // intentionally bounded to the same order as the normal 250-400 ms P0
    // reservoir; in the observed failing run the missing producer tail was
    // 12,800 frames / 133.3 ms at 96 kHz.
    constexpr ULONGLONG kProducerEofWaitMs = 500;
    const auto deadline = GetTickCount64() + kProducerEofWaitMs;
    while (GetTickCount64() < deadline) {
        if (!UiEnabled() ||
            boundConverter_.load(std::memory_order_acquire) != converter ||
            DirectSelectionPending()) {
            return false;
        }
        if (streamingEofCandidateConverter_.load(std::memory_order_acquire) == converter) {
            return true;
        }
        Sleep(2);
    }
    return streamingEofCandidateConverter_.load(std::memory_order_acquire) == converter;
}

void* AudioCoreRuntime::OnNativeClientStopped(void* client, HRESULT result) noexcept {
    if (!UiEnabled() || FAILED(result)) return nullptr;
    if (nativeHandoffPending_.load(std::memory_order_acquire)) return nullptr;
    ControlScope lock(*this);
    if (nativeClient_.load(std::memory_order_acquire) != client) return nullptr;
    ExtendSeekQuietPeriodLocked();
    nativeStarted_ = false;
    if (graphControlPending_ || graphPaused_ || userPauseIntent_) {
        // Stopping the Apple AudioUnit can synchronously stop its native
        // client as well. Keep the v2 generation alive until the matching
        // graph resume or a real lifecycle retirement arrives.
        return nullptr;
    }
    if (RetireDirectSelectionLocked()) {
        Wake();
        return nullptr;
    }
    if (endOfStreamDrainPending_) return nullptr;

    const auto converter = boundConverter_.load(std::memory_order_acquire);
    if (!seekFence_ && converter && IsP0Converter(converter) &&
        coordinator_.Phase() == AudioCoreGatePhase::Active) {
        // A successful zero-packet P0 Fill is only an EOF candidate. Repeat One
        // can resume the *same* converter immediately afterwards, in which case
        // sealing here earlier would reject the first ~1 s of the next loop.
        // Native Stop is the second half of the natural-EOF handshake: if the
        // candidate is still armed now, no loop PCM resumed, so all real media
        // has already reached the P0 queue and it is finally safe to seal.
        void* expected = converter;
        if (streamingEofCandidateConverter_.compare_exchange_strong(
                expected, nullptr, std::memory_order_acq_rel,
                std::memory_order_acquire)) {
            streamingProducerDrainPending_ = false;
            streamingProducerDrainConverter_ = nullptr;
            if (!coordinator_.HasPendingAudio()) {
                RetireCompletedCaptureLocked(converter);
                Wake();
                return nullptr;
            }
            if (BeginEndOfStreamDrainLocked(converter, false)) {
                Wake();
                return nullptr;
            }
            RetireCompletedCaptureLocked(converter);
            Wake();
            return nullptr;
        }

        // Stop without a preceding zero-packet Fill is only a scheduler edge.
        // Preserve the generation across AudioUnit teardown; if a late producer
        // EOF arrives, OnStreamingProducerEndOfStream will seal at that point.
        streamingProducerDrainPending_ = true;
        streamingProducerDrainConverter_ = converter;
        Wake();
        return converter;
    }

    // Non-streaming/local generations retain the bounded fallback. Explicit
    // seek/skip/direct-selection paths are already fenced/retired.
    if (!seekFence_ && BeginEndOfStreamDrainLocked(converter, true)) {
        Wake();
        return nullptr;
    }
    RetireCaptureLocked(true);
    Wake();
    return nullptr;
}

void AudioCoreRuntime::StageEarlyTailLocked(std::uint64_t successor) noexcept {
    // This is a control-plane observation, never a change to the graph's
    // owner. A missing sample simply leaves the late-Playing path unchanged.
    if (!observedPlaybackItem_ || streamingTailFrame_ || lyricResume_.tailToken ||
        !CanAttributePlaybackLocked() || !coordinator_.Sink().UsesAsio()) return;
    PlaybackProgress p{};
    if (!ReadPlaybackProgressLocked(latestPlaybackStateRevision_, observedPlaybackItem_, p) ||
        p.continuity != 1 || !p.submitted || coordinator_.DeliveredSourceFrames() < p.submitted) return;
    const auto source = coordinator_.Stats();
    ConverterRegistrationSnapshot decoder{};
    std::uint32_t packet{};
    if (source.capturedFrames < p.submitted || !registry_.Snapshot(BoundConverter(), decoder) ||
        decoder.discontinuity || decoder.registration.mediaGeneration != p.media ||
        decoder.nextFrame != source.capturedFrames ||
        (decoder.registration.encodedFormat != kAlac && decoder.registration.encodedFormat != kQlac) ||
        !registry_.SameRateDecoder(decoder, &packet) || packet <= 1) return;
    const auto token = ++nextTailToken_;
    if (!registry_.ArmEarlyTail(decoder, token)) return;
    earlyTail_ = {token, p.media, decoder.registrationId, p.seekEpoch, source.capturedFrames,
                  observedPlaybackItem_, successor, p.rate, packet, GetTickCount64()};
}

bool AudioCoreRuntime::MatchEarlyTailLocked(void* converter, std::uint64_t previousToken,
                                           std::uint64_t currentToken) const noexcept {
    const auto& hint = earlyTail_;
    // Within a single normal timing poll, allow one burst of queued PCM.
    // The producer already holds the control lock; do not query the device.
    if (!hint.token || previousToken != hint.token || GetTickCount64() - hint.observed > 250 ||
        hint.generation != coordinator_.MediaGeneration() || hint.seekEpoch != latestSeekEpoch_ ||
        hint.predecessor != boundPlaybackItem_ || hint.successor != observedPlaybackItem_ ||
        !playbackItemConflict_ || graphConverter_ != converter ||
        directSelectionArmGeneration_.load(std::memory_order_acquire) == hint.generation ||
        transportSkipArmGeneration_.load(std::memory_order_acquire) == hint.generation ||
        hint.rate != coordinator_.SourceFormat().sampleRate || streamingTailFrame_ < hint.captured ||
        streamingTailFrame_ - hint.captured > hint.rate / 2) return false;
    ConverterRegistrationSnapshot decoder{};
    std::uint32_t packet{};
    return registry_.Snapshot(converter, decoder) && decoder.registrationId == hint.registration &&
        decoder.registration.mediaGeneration == hint.generation && !decoder.discontinuity &&
        decoder.nextFrame == streamingTailFrame_ &&
        registry_.TailIntact(decoder, currentToken, &packet) && packet == hint.packet;
}

bool AudioCoreRuntime::OnStreamingProducerEndOfStream(void* converter) noexcept {
    if (!UiEnabled() || !converter) return false;
    ControlScope lock(*this);
    const auto token = ++nextTailToken_;
    const auto previous = registry_.InterruptSeekPrefix(converter, token);
    if (endOfStreamDrainPending_ && endOfStreamDrainConverter_ == converter) {
        streamingProducerDrainPending_ = false;
        streamingProducerDrainConverter_ = nullptr;
        streamingEofCandidateConverter_.store(nullptr, std::memory_order_release);
        return true;
    }
    const bool wasStopPending = streamingProducerDrainPending_ &&
        streamingProducerDrainConverter_ == converter;
    if ((streamingProducerDrainPending_ && !wasStopPending) ||
        boundConverter_.load(std::memory_order_acquire) != converter ||
        !IsP0Converter(converter) || seekFence_ || userPauseIntent_ ||
        graphControlPending_ || graphPaused_ ||
        coordinator_.Phase() != AudioCoreGatePhase::Active) {
        return false;
    }

    // A confirmed decoder EOF is a natural tail, not a delayed selection of
    // the formerly paused item. Do not let a later queue-item update cancel it.
    pausedPlaybackGeneration_ = 0;

    // Zero packets alone are not enough to distinguish a natural track end
    // from Repeat One. If the native scheduler already stopped, this is a late
    // producer EOF and can be sealed immediately. Otherwise arm a lock-free
    // candidate and keep the queue open. A subsequent nonzero P0 callback on
    // the same converter cancels the candidate, resets its media-frame cursor
    // to zero and appends the next loop directly after the old tail.
    if (wasStopPending) {
        streamingProducerDrainPending_ = false;
        streamingProducerDrainConverter_ = nullptr;
        streamingEofCandidateConverter_.store(nullptr, std::memory_order_release);
        if (!coordinator_.HasPendingAudio()) {
            RetireCompletedCaptureLocked(converter);
            Wake();
            return true;
        }
        const bool sealed = BeginEndOfStreamDrainLocked(converter, false);
        Wake();
        return sealed;
    }

    // This is a candidate, never a timer. Count only source frames already
    // accepted by this generation. An actual continuation requires more PCM
    // on the same open queue, output advancement and a distinct queue item.
    streamingTailFrame_ = coordinator_.Stats().capturedFrames;
    gaplessTail_ = {};
    if (streamingTailFrame_ && playbackStateAvailable_ && observedPlaybackPlaying_ &&
        observedPlaybackItem_ && !DirectSelectionPending() &&
        transportSkipArmGeneration_.load(std::memory_order_acquire) != coordinator_.MediaGeneration()) {
        if (earlyTail_.token) {
            if (MatchEarlyTailLocked(converter, previous, token)) {
                gaplessTail_ = {token, earlyTail_.generation, streamingTailFrame_, earlyTail_.predecessor,
                                earlyTail_.successor, false, true};
            }
        } else {
            gaplessTail_ = {token, coordinator_.MediaGeneration(), streamingTailFrame_, observedPlaybackItem_};
        }
    }
    earlyTail_ = {};
    streamingEofCandidateConverter_.store(converter, std::memory_order_release);
    Wake();
    return true;
}

void AudioCoreRuntime::OnNativeClientReset(void* client, HRESULT result) noexcept {
    if (!UiEnabled() || FAILED(result)) return;
    if (nativeHandoffPending_.load(std::memory_order_acquire)) return;
    ControlScope lock(*this);
    if (nativeClient_.load(std::memory_order_acquire) != client) return;
    lyricResume_ = {};
    gaplessTail_ = {};
    registry_.InterruptSeekPrefix(BoundConverter());
    ExtendSeekQuietPeriodLocked();
    Wake();
}

void AudioCoreRuntime::OnPcmFillResult(std::int32_t result,
                                       std::uint32_t producedPackets,
                                       bool outputDataPresent,
                                       bool outputPacketsPresent) noexcept {
    if (!callbacks_.deepDiagnostics) return;
    rawFillCalls_.fetch_add(1, std::memory_order_relaxed);
    lastFillResult_.store(result, std::memory_order_relaxed);
    lastProducedPackets_.store(producedPackets, std::memory_order_relaxed);
    producedPackets_.fetch_add(producedPackets, std::memory_order_relaxed);
    if (result != 0) {
        fillErrors_.fetch_add(1, std::memory_order_relaxed);
    } else if (producedPackets != 0) {
        fillSuccessWithData_.fetch_add(1, std::memory_order_relaxed);
    } else {
        fillSuccessZeroPackets_.fetch_add(1, std::memory_order_relaxed);
    }

    if (!UiEnabled()) rejectUiOff_.fetch_add(1, std::memory_order_relaxed);
    if (result == 0) {
        if (!outputDataPresent) {
            rejectNoOutputData_.fetch_add(1, std::memory_order_relaxed);
        }
        if (!outputPacketsPresent) {
            rejectNoOutputPackets_.fetch_add(1, std::memory_order_relaxed);
        }
        if (producedPackets == 0) {
            rejectZeroPackets_.fetch_add(1, std::memory_order_relaxed);
        }
    }
}

void AudioCoreRuntime::RecordPcmReject(AudioCorePcmRejectReason reason, void* converter) noexcept {
    registry_.InterruptSeekPrefix(converter);
    if (!callbacks_.deepDiagnostics) return;
    switch (reason) {
    case AudioCorePcmRejectReason::NoDestinationFormat:
        rejectNoDestinationFormat_.fetch_add(1, std::memory_order_relaxed);
        break;
    case AudioCorePcmRejectReason::InvalidBufferList:
        rejectInvalidBufferList_.fetch_add(1, std::memory_order_relaxed);
        break;
    case AudioCorePcmRejectReason::RegistryMissing:
        rejectRegistryMissing_.fetch_add(1, std::memory_order_relaxed);
        break;
    case AudioCorePcmRejectReason::RegistryUnbound:
        rejectRegistryUnbound_.fetch_add(1, std::memory_order_relaxed);
        break;
    case AudioCorePcmRejectReason::RateMismatch:
        rejectRateMismatch_.fetch_add(1, std::memory_order_relaxed);
        break;
    case AudioCorePcmRejectReason::ChannelMismatch:
        rejectChannelMismatch_.fetch_add(1, std::memory_order_relaxed);
        break;
    case AudioCorePcmRejectReason::Parse:
        rejectParse_.fetch_add(1, std::memory_order_relaxed);
        break;
    case AudioCorePcmRejectReason::ClaimFrames:
        rejectClaimFrames_.fetch_add(1, std::memory_order_relaxed);
        break;
    case AudioCorePcmRejectReason::Tap:
        rejectTap_.fetch_add(1, std::memory_order_relaxed);
        break;
    }
}

bool AudioCoreRuntime::OnPcmOutput(void* converter, const ApplePcmFormatView& format,
                                   const ApplePcmBufferListView& list,
                                   std::uint32_t producedPackets) noexcept {
    if (!UiEnabled()) return false;
    callbackDepth_.fetch_add(1, std::memory_order_acq_rel);
    bool accepted = false;
    if (UiEnabled()) {
        // Repeat One can reuse the exact streaming P0 converter after a
        // successful zero-packet Fill. If PCM resumes before native Stop, the
        // zero-packet event was a loop boundary rather than a natural EOF.
        // Cancel the candidate and restart only the diagnostic/source-frame
        // cursor; the current unsealed coordinator queue deliberately remains
        // intact so the new loop is appended sample-contiguously after the old
        // media tail.
        void* expectedEofConverter = converter;
        if (streamingEofCandidateConverter_.compare_exchange_strong(
                expectedEofConverter, nullptr, std::memory_order_acq_rel,
                std::memory_order_acquire)) {
            registry_.Reset(converter, true);
        }

        ConverterRegistrationSnapshot snapshot{};
        const bool registered = registry_.Snapshot(converter, snapshot);
        if (registered && (snapshot.registration.encodedFormat == kAlac ||
                           snapshot.registration.encodedFormat == kQlac))
            alignment_.Source(snapshot.registrationId, format, list, producedPackets);
        if (!registered) {
            RecordPcmReject(AudioCorePcmRejectReason::RegistryMissing);
        } else if (!snapshot.bound ||
                   boundConverter_.load(std::memory_order_acquire) != converter ||
                   snapshot.registration.mediaGeneration !=
                       boundMediaGeneration_.load(std::memory_order_acquire)) {
            accepted = StagePendingPcm(snapshot, format, list, producedPackets);
            if (!accepted) {
                unstagedRegistration_.store(snapshot.registrationId, std::memory_order_release);
                RecordPcmReject(AudioCorePcmRejectReason::RegistryUnbound, converter);
            }
        } else {
            const bool rateMatches =
                snapshot.registration.outputFormat.sampleRate == format.sampleRate;
            const bool channelMatches =
                snapshot.registration.outputFormat.channels == format.channelsPerFrame;
            if (!rateMatches) RecordPcmReject(AudioCorePcmRejectReason::RateMismatch, converter);
            if (!channelMatches) RecordPcmReject(AudioCorePcmRejectReason::ChannelMismatch, converter);
            if (!rateMatches || !channelMatches) {
                callbackDepth_.fetch_sub(1, std::memory_order_acq_rel);
                return false;
            }
            ApplePcmOutputView output{};
            if (ParseApplePcmOutput(format, list, producedPackets, output)) {
                std::uint64_t firstFrame{};
                bool discontinuity{};
                if (registry_.ClaimFrames(converter, output.frames, firstFrame, discontinuity)) {
                    if (output.layout == ApplePcmLayout::InterleavedFloat32) {
                        accepted = tap_.OnInterleaved(converter, firstFrame,
                                                      output.interleaved, output.frames,
                                                      discontinuity, false);
                    } else if (output.layout == ApplePcmLayout::PlanarFloat32) {
                        accepted = tap_.OnPlanar(converter, firstFrame, output.left,
                                                 output.right, output.frames,
                                                 discontinuity, false);
                    }
                    if (accepted) {
                        if (callbacks_.deepDiagnostics) {
                            acceptedCalls_.fetch_add(1, std::memory_order_relaxed);
                            acceptedFrames_.fetch_add(output.frames, std::memory_order_relaxed);
                        }
                        Wake();
                    } else {
                        RecordPcmReject(AudioCorePcmRejectReason::Tap, converter);
                    }
                } else {
                    RecordPcmReject(AudioCorePcmRejectReason::ClaimFrames, converter);
                }
            } else {
                RecordPcmReject(AudioCorePcmRejectReason::Parse, converter);
            }
        }
    }
    callbackDepth_.fetch_sub(1, std::memory_order_acq_rel);
    return accepted;
}

bool AudioCoreRuntime::DestinationFormat(void* converter,
                                         ApplePcmFormatView& format) const noexcept {
    ConverterRegistrationSnapshot snapshot{};
    if (!registry_.Snapshot(converter, snapshot)) return false;
    const auto& registration = snapshot.registration;
    format.formatId = kAppleLinearPcm;
    format.formatFlags = registration.appleFormatFlags;
    format.bytesPerPacket = registration.appleBytesPerPacket;
    format.framesPerPacket = registration.appleFramesPerPacket;
    format.bytesPerFrame = registration.appleBytesPerFrame;
    format.channelsPerFrame = registration.appleChannelsPerFrame;
    format.bitsPerChannel = registration.appleBitsPerChannel;
    format.sampleRate = registration.outputFormat.sampleRate;
    return format.formatFlags != 0 && format.bytesPerPacket != 0 &&
           format.framesPerPacket != 0 && format.bytesPerFrame != 0 &&
           format.channelsPerFrame != 0 && format.bitsPerChannel != 0;
}

bool AudioCoreRuntime::ResolveCandidate(std::uint32_t sampleRate,
                                        std::uint32_t channels,
                                        std::uint32_t& sourceBitDepth,
                                        std::uint64_t observationId,
                                        void*& converter) const noexcept {
    if (sourceBitDepth != 0) {
        return registry_.FindCandidate(sampleRate, channels, sourceBitDepth,
                                       observationId, converter);
    }
    return registry_.FindCandidateAnyPrecision(sampleRate, channels, observationId,
                                               converter, sourceBitDepth);
}

bool AudioCoreRuntime::ShouldSuppressNative(void* client) const noexcept {
    return UiEnabled() && client && nativeClient_.load(std::memory_order_acquire) == client &&
           coordinator_.ShouldSuppressNative();
}

bool AudioCoreRuntime::IsNativeP0CutoverActive(void* converter) const noexcept {
    if (!UiEnabled() || !converter ||
        boundConverter_.load(std::memory_order_acquire) != converter ||
        boundMediaGeneration_.load(std::memory_order_acquire) == 0 ||
        coordinator_.Phase() != AudioCoreGatePhase::Active ||
        !coordinator_.ShouldSuppressNative()) {
        return false;
    }
    return IsConverterBound(converter);
}

DWORD WINAPI AudioCoreRuntime::WorkerThunk(void* context) noexcept {
    return static_cast<AudioCoreRuntime*>(context)->WorkerMain();
}

DWORD AudioCoreRuntime::WorkerMain() noexcept {
    constexpr DWORD pollMs = 50;
    DWORD waitMs = pollMs;
    while (!workerStop_.load(std::memory_order_acquire)) {
        if (wakeEvent_) WaitForSingleObject(wakeEvent_, waitMs);
        waitMs = pollMs;
        if (workerStop_.load(std::memory_order_acquire)) break;
        // The only event dispatcher while the worker runs (see Emit).
        FlushPendingEvents();
        if (!UiEnabled()) {
            // Keep the classifier observable in the control group without
            // activating any v2 graph, queue, sink or native-output gate.
            // The lock also keeps the Stats() snapshot consistent with the
            // control-thread retirement path.
            ControlScope lock(*this);
            if (UiEnabled()) continue;
            const auto now = GetTickCount64();
            if (nextDiagnosticTelemetryTick_ == 0 || now >= nextDiagnosticTelemetryTick_) {
                nextDiagnosticTelemetryTick_ = now + 5000;
                Emit(AudioCoreRuntimeEvent::Telemetry, S_OK);
            }
            continue;
        }
        {
            ControlScope lock(*this);
            nextDiagnosticTelemetryTick_ = 0;
            if (graphBound_ && coordinator_.Phase() == AudioCoreGatePhase::Faulted) {
                const auto producer = coordinator_.ProducerError();
                const auto sink = coordinator_.Sink().Stats().lastError;
                FailEndpointLocked(FAILED(producer) ? producer : FAILED(sink) ? sink : E_UNEXPECTED);
                continue;
            }
            if (graphBound_ && coordinator_.SinkState() == WasapiSinkState::Faulted) {
                const auto sink = coordinator_.Sink().Stats();
                HRESULT sinkError = sink.lastError;
                const bool terminalDrainTimedOut =
                    sinkError == ammod::audio::kEndpointDrainTimeout &&
                    coordinator_.Phase() == AudioCoreGatePhase::Active &&
                    endOfStreamDrainPending_ && endOfStreamDrainConverter_ &&
                    endOfStreamDrainConverter_ == BoundConverter() &&
                    sink.clientStarts != 0 && sink.submittedFrames != 0 &&
                    sink.endOfStreamSubmitted && !sink.endOfStreamComplete &&
                    SUCCEEDED(sink.clockReadResult);
                if (terminalDrainTimedOut) {
                    sinkError = FinalizeEndOfStreamDrainLocked(sinkError);
                    if (FAILED(coordinator_.ReleaseError())) continue;
                }
                if (!terminalDrainTimedOut || FAILED(sinkError)) {
                    if (SUCCEEDED(sinkError)) sinkError = E_UNEXPECTED;
                    uiEnabled_.store(false, std::memory_order_release);
                    Emit(AudioCoreRuntimeEvent::Faulted, sinkError);
                    RetireCaptureLocked(false);
                    registry_.RetireAll();
                    continue;
                }
            } else {
                if (FAILED(FinalizeEndOfStreamDrainLocked())) continue;
            }
            TryBindPendingGraphLocked();
            if (!graphBound_) {
                if (void* pendingLocal =
                        pendingLocalRebindConverter_.exchange(nullptr, std::memory_order_acq_rel)) {
                    ConverterRegistrationSnapshot snapshot{};
                    if (registry_.Snapshot(pendingLocal, snapshot) &&
                        snapshot.registration.encodedFormat == kAppleLinearPcm &&
                        graphUnit_ && graphStarted_) {
                        graphConverter_ = pendingLocal;
                        graphRate_ = snapshot.registration.outputFormat.sampleRate;
                        graphChannels_ = snapshot.registration.outputFormat.channels;
                        graphSourceBits_ = snapshot.registration.sourceBitDepth;
                        graphObservationId_ = snapshot.registration.observationId;
                        TryBindGraphLocked();
                    } else if (registry_.Snapshot(pendingLocal, snapshot) &&
                               snapshot.registration.encodedFormat == kAppleLinearPcm) {
                        pendingLocalRebindConverter_.store(pendingLocal,
                                                           std::memory_order_release);
                    }
                }
            }
            if (graphBound_ && coordinator_.Phase() == AudioCoreGatePhase::Active &&
                coordinator_.SinkState() == WasapiSinkState::Running) {
                const bool reset = coordinator_.Sink().ReconfigurationRequested();
                if (reset || userPauseIntent_) {
                    const ULONGLONG now = GetTickCount64();
                    if (now - resetWindow_ >= 10000) {
                        resetWindow_ = now;
                        resetAttempts_ = 0;
                    }
                    if (reset && (++resetAttempts_ > 2 || coordinator_.EndOfStreamSubmitted())) {
                        FailEndpointLocked(AUDCLNT_E_DEVICE_INVALIDATED);
                        continue;
                    }
                    // A reset may mean the driver stopped generating callbacks.
                    // A normal pause drains the final device periods first.
                    const auto released = coordinator_.PauseEndpoint(!reset);
                    if (FAILED(released)) {
                        FailEndpointLocked(released);
                        continue;
                    }
                    if (released == S_OK) {
                        EndAlignmentLocked();
                        seekOrigin_ = {};
                        if (reset || !userPauseIntent_) {
                            lyricResume_ = {};
                            gaplessTail_ = {};
                        }
                        lateDepth_ = {};
                        // The media queue survives pause; the endpoint's counters
                        // restart at zero. Take the delivery cursor only after the
                        // consumer has stopped, not two snapshots of a live queue.
                        endpointSourceBase_ = coordinator_.DeliveredSourceFrames();
                        resumePrebufferPending_ = !userPauseIntent_;
                        UpdateHandoffWindowLocked();
                        if (reset && !userPauseIntent_) endpointRetry_.due = now + 150;
                        Emit(AudioCoreRuntimeEvent::EndpointReleased, S_OK);
                    }
                }
            }
            if (resumePrebufferPending_) TryResumePausedSinkLocked(false, true);
            TryActivateLocked();
            if (handoffPollUntil_ && GetTickCount64() < handoffPollUntil_) waitMs = 10;
            // Keep the full quiet window. If it ends before our next ordinary
            // poll, wake for it. No timer while dragging and no spin after
            // expiry when the graph still lacks data or playback is paused.
            if (seekFence_ && seekFenceReleaseTick_ && !userPauseIntent_) {
                const auto now = GetTickCount64();
                if (seekFenceReleaseTick_ > now)
                    waitMs = static_cast<DWORD>(std::min<ULONGLONG>(pollMs, seekFenceReleaseTick_ - now));
            }
            nativePumpBufferedFrames_.store(
                graphBound_ ? static_cast<std::uint64_t>(coordinator_.BufferedFrames()) : 0,
                std::memory_order_release);
            if (coordinator_.Phase() == AudioCoreGatePhase::Active) {
                const auto now = GetTickCount64();
                if (nextTelemetryTick_ == 0 || now >= nextTelemetryTick_) {
                    nextTelemetryTick_ = now + 5000;
                    Emit(AudioCoreRuntimeEvent::Telemetry, S_OK);
                }
            } else {
                nextTelemetryTick_ = 0;
            }
        }
    }
    return 0;
}

void AudioCoreRuntime::Wake() const noexcept {
    if (wakeEvent_) SetEvent(wakeEvent_);
}

void AudioCoreRuntime::WakeIfEventsPending() const noexcept {
    bool pending{};
    {
        std::lock_guard lock(pendingEventMutex_);
        pending = pendingEventCount_ != 0 || overflowFault_.has_value();
    }
    if (pending) Wake();
}

void AudioCoreRuntime::AdvanceEventEpochLocked(bool binding) noexcept {
    if (!binding && pendingAlignment_.epoch) EndAlignmentLocked();
    seekOrigin_ = {};
    gaplessTail_ = {};
    earlyTail_ = {};
    if (!binding) skippedOutput_ = {};
    if (!binding || !lyricResume_.awaitingBind) lyricResume_ = {};
    lateDepth_ = {};
    outputVisualizer.Break();
    ++eventEpoch_;
    {
        std::lock_guard lock(pendingEventMutex_);
        pendingEventCount_ = 0;
        overflowFault_.reset();
    }
    if (callbacks_.onEventBoundary) callbacks_.onEventBoundary(callbacks_.context, eventEpoch_);
}

bool AudioCoreRuntime::CanAttributePlaybackLocked() const noexcept {
    // Quality attribution stays strict even when a selection timed out.
    return observedPlaybackItem_ == boundPlaybackItem_ && !playbackItemConflict_ &&
        directSelectionArmGeneration_.load(std::memory_order_acquire) !=
            boundMediaGeneration_.load(std::memory_order_acquire) &&
        RunningOutputLocked();
}

bool AudioCoreRuntime::ReadPlaybackProgress(std::uint64_t revision, std::uint64_t item,
                                            PlaybackProgress& result) noexcept {
    ControlScope lock(*this);
    if (!ReadPlaybackProgressLocked(revision, item, result)) return false;
    if (pendingAlignment_.epoch) AlignSeekLocked(item, result);
    return true;
}

void AudioCoreRuntime::AlignSeekLocked(std::uint64_t item, PlaybackProgress& p) noexcept {
    const auto a = pendingAlignment_;
    if (a.epoch != p.seekEpoch || a.item != item || a.generation != p.media ||
        !coordinator_.Sink().UsesAsio() || !CanAttributePlaybackLocked() ||
        endpointSourceBase_ || streamingTailFrame_ || streamingProducerDrainPending_ ||
        endOfStreamDrainPending_ || p.continuity != 1 || p.submitted > p.rate * 3u / 4u ||
        coordinator_.DeliveredSourceFrames() < p.submitted ||
        (a.prefix && (!seekOrigin_.frames || seekOrigin_.initial)) ||
        (!a.prefix && seekOrigin_.frames)) return EndAlignmentLocked();

    ConverterRegistrationSnapshot d{};
    std::uint32_t packet{};
    if (!registry_.Snapshot(BoundConverter(), d) || !d.bound || d.registrationId <= a.baseline ||
        d.registration.mediaGeneration != p.media || d.registration.outputFormat.sampleRate != p.rate ||
        d.discontinuity || (a.prefix && d.registrationId != seekOrigin_.registration) ||
        !registry_.SeekPrefixIntact(d, a.prefix ? p.media - 1 : p.media, &packet) ||
        packet < 1024 || packet > 8192 || (packet & (packet - 1))) return EndAlignmentLocked();

    // While waiting, keep lc1 unmodified, but never announce a provisional
    // sq1 that would lock the broker to a different origin for this run.
    std::uint32_t trim{};
    const auto status = d.nextFrame != coordinator_.Stats().capturedFrames ||
        (a.prefix && !p.seekPrefixFrames) ? SeekAlignment::Result::Waiting :
        alignment_.Measure(a.epoch, d.registrationId, p.rate,
                           nativeClient_.load(std::memory_order_acquire), trim);
    if (status == SeekAlignment::Result::Waiting) {
        p.seekPrefixFrames = p.seekPrefillFrames = p.seekPacketFrames = 0;
        return;
    }
    if (status == SeekAlignment::Result::Measured) {
        seekOrigin_ = {a.epoch, p.media, d.registrationId, item, p.seekPrefixFrames,
                       p.rate, false, 0, trim};
        p.seekPacketFrames = packet;
        p.seekPrefillFrames = 0;
        p.seekTrim = trim;
    }
    EndAlignmentLocked();
}

void AudioCoreRuntime::RememberLyricPauseLocked(std::uint64_t item) noexcept {
    if (streamingTailFrame_ && !gaplessTail_.token) tailStatus_ = ManualClockStatus::TailMissing;
    if (!lyricResume_.source.packet && !seekOrigin_.frames && !seekOrigin_.trim &&
        !gaplessTail_.token && !pendingAlignment_.epoch) return;
    PlaybackProgress p{};
    if (!item || !ReadPlaybackProgressLocked(latestPlaybackStateRevision_, item, p, ProgressRead::PauseCandidate)) {
        if (gaplessTail_.token || lyricResume_.tailToken) tailStatus_ = ManualClockStatus::TailNoOutput;
        lyricResume_ = {};
        gaplessTail_ = {};
        return;
    }
    // The final envelope can arrive after the last IPC poll but before
    // pause. Apply the same proof (including withholding a provisional
    // prefix while waiting) before the pause retires the measurement.
    if (pendingAlignment_.epoch) AlignSeekLocked(item, p);
    if (p.lyric.packet || p.gapless.carried) return; // Never re-add this generation.
    lyricResume_ = {};
    if (gaplessTail_.token) {
        // A pause after a natural same-rate handoff can follow other short
        // pauses. The endpoint may have stopped reporting the old boundary,
        // but its media cursor and decoder must still prove the exact split.
        const auto& tail = gaplessTail_;
        const auto captured = coordinator_.Stats().capturedFrames;
        ConverterRegistrationSnapshot decoder{};
        std::uint32_t packet{};
        // ClaimFrames advances nextFrame *before* the block is copied into
        // the queue. Never require two live snapshots to be simultaneous.
        // This is only a candidate. RetireLyricSourceLocked still requires
        // exact equality after all callbacks have stopped, before any carry.
        if (tail.successor != item || tail.generation != p.media || tail.frame != streamingTailFrame_ ||
            p.continuity != 1 || p.submitted <= tail.frame || captured < p.submitted ||
            !coordinator_.Sink().UsesAsio() || coordinator_.DeliveredSourceFrames() < p.submitted) {
            tailStatus_ = ManualClockStatus::TailNotCrossed;
        } else if (!registry_.Snapshot(BoundConverter(), decoder) || decoder.discontinuity ||
                   decoder.registration.mediaGeneration != p.media ||
                   (decoder.registration.encodedFormat != kAlac && decoder.registration.encodedFormat != kQlac) ||
                   decoder.nextFrame < captured - tail.frame) {
            tailStatus_ = ManualClockStatus::TailDecoder;
        } else if (!registry_.TailIntact(decoder, tail.token, &packet) || packet <= 1) {
            tailStatus_ = ManualClockStatus::TailInterrupted;
        } else {
            lyricResume_ = {{0, 0, 0, packet}, item, boundPlaybackItem_, decoder.registrationId,
                            p.media, p.media, p.seekEpoch, p.rate, false, tail.token, tail.frame};
            tailStatus_ = ManualClockStatus::TailPending;
            return;
        }
        gaplessTail_ = {};
        return;
    }
    if (p.seekPacketFrames <= 1 || (!p.seekPrefixFrames && !p.seekPrefillFrames && !p.seekTrim)) return;
    // A confirmed seek starts with the fenced queue of the preceding
    // generation. Its prefix travels separately, never as carried audio.
    const auto first = p.seekPrefixFrames ? p.media - 1 : p.media;
    lyricResume_ = {{p.seekPrefixFrames, p.seekPrefillFrames, 0, p.seekPacketFrames, p.seekTrim},
                    item, boundPlaybackItem_, seekOrigin_.registration, first,
                    p.media, p.seekEpoch, p.rate};
}

bool AudioCoreRuntime::LyricDecoderMatchesLocked(const ConverterRegistrationSnapshot& d) const noexcept {
    const auto& r = lyricResume_;
    std::uint32_t packet{};
    return r.source.packet > 1 && d.bound && d.registrationId == r.registration &&
        d.registration.mediaGeneration == r.generation &&
        d.registration.outputFormat.sampleRate == r.rate &&
        (r.tailToken ? registry_.TailIntact(d, r.tailToken, &packet)
                     : registry_.SeekPrefixIntact(d, r.firstGeneration, &packet)) &&
        packet == r.source.packet;
}

void AudioCoreRuntime::RetireLyricSourceLocked(const ConverterRegistrationSnapshot& decoder) noexcept {
    // The endpoint is drained, the producer unbound and its callbacks idle.
    // A source block may have been partly consumed, so neither the device
    // count nor the whole-block queue size gives the next decoded frame.
    auto& r = lyricResume_;
    const auto source = coordinator_.Stats();
    const auto delivered = coordinator_.DeliveredSourceFrames();
    const auto offset = r.generation == r.firstGeneration ? r.usedTail : 0;
    if (!userPauseIntent_ || !playbackStateAvailable_ || observedPlaybackPlaying_ ||
        observedPlaybackItem_ != r.item || pausedPlaybackItem_ != r.item ||
        pausedPlaybackGeneration_ != r.generation || latestSeekEpoch_ != r.seekEpoch ||
        !coordinator_.EndpointReleased() || coordinator_.Phase() != AudioCoreGatePhase::Active ||
        delivered <= offset || delivered != endpointSourceBase_ || delivered > source.capturedFrames ||
        source.capturedFrames - offset != decoder.nextFrame || decoder.discontinuity ||
        source.droppedFrames || source.source.mappingFailures ||
        FAILED(coordinator_.ProducerError()) || FAILED(coordinator_.ReleaseError()) ||
        !LyricDecoderMatchesLocked(decoder) ||
        source.capturedFrames - offset > UINT64_MAX - r.source.carried) {
        if (r.tailToken) tailStatus_ = ManualClockStatus::TailRetireFailed;
        r = {};
        return;
    }
    if (r.tailToken) tailStatus_ = ManualClockStatus::TailRetired;
    r.source.carried += source.capturedFrames - offset;
    r.awaitingBind = true;
}

void AudioCoreRuntime::BindLyricSourceLocked(std::uint64_t generation) noexcept {
    auto& r = lyricResume_;
    using Status = ManualClockStatus;
    ConverterRegistrationSnapshot current{};
    if (!r.awaitingBind || generation != r.generation + 1 || playbackItemConflict_ ||
        boundPlaybackItem_ != r.item || !playbackStateAvailable_ || observedPlaybackItem_ != r.item ||
        latestSeekEpoch_ != r.seekEpoch || seekFence_ || !registry_.Snapshot(BoundConverter(), current)) {
        if (!r.awaitingBind) tailStatus_ = Status::RebindNotRetired;
        else if (generation != r.generation + 1) tailStatus_ = Status::RebindGeneration;
        else if (playbackItemConflict_) tailStatus_ = Status::RebindConflict;
        else if (boundPlaybackItem_ != r.item || !playbackStateAvailable_ || observedPlaybackItem_ != r.item)
            tailStatus_ = Status::RebindItem;
        else if (latestSeekEpoch_ != r.seekEpoch || seekFence_) tailStatus_ = Status::RebindSeek;
        else tailStatus_ = Status::RebindSnapshot;
        r = {};
        return;
    }
    r.awaitingBind = false;
    r.boundItem = boundPlaybackItem_;
    r.generation = generation;
    if (!LyricDecoderMatchesLocked(current)) {
        const auto evidence = registry_.InspectRebind(current);
        std::uint32_t packet{};
        if (!current.bound || current.registrationId != r.registration) tailStatus_ = Status::RebindRegistration;
        else if (current.registration.mediaGeneration != generation) tailStatus_ = Status::RebindGeneration;
        else if (r.source.packet <= 1 || current.registration.outputFormat.sampleRate != r.rate ||
                 !registry_.SameRateDecoder(current, &packet) || packet != r.source.packet)
            tailStatus_ = Status::RebindFormat;
        else if (r.tailToken && !evidence.known) tailStatus_ = Status::RebindUnknownDecoder;
        else if (unstagedRegistration_.load(std::memory_order_acquire) == r.registration)
            tailStatus_ = Status::RebindUnstaged;
        else if (r.tailToken && !evidence.tailToken) tailStatus_ = Status::RebindTokenCleared;
        else if (r.tailToken && evidence.tailToken != r.tailToken) tailStatus_ = Status::RebindTokenChanged;
        else if (!r.tailToken && (!r.firstGeneration || evidence.firstGeneration != r.firstGeneration))
            tailStatus_ = Status::RebindFirstGeneration;
        else if (!r.tailToken && evidence.interrupted) tailStatus_ = Status::RebindInterrupted;
        else tailStatus_ = Status::TailRebindFailed;
        r = {};
        return;
    }
    if (r.tailToken) tailStatus_ = Status::TailRebound;
}

bool AudioCoreRuntime::ReadPlaybackProgressLocked(std::uint64_t revision, std::uint64_t item,
                                                  PlaybackProgress& result, ProgressRead read) const noexcept {
    result = {};
    if (revision != latestPlaybackStateRevision_ || item != observedPlaybackItem_ ||
        !RunningOutputLocked() || coordinator_.IsResampling() ||
        !coordinator_.IsSourceMappingExact() || resumePrebufferPending_ || resumeProducerPending_)
        return false;
    const auto sink = coordinator_.Sink().Stats();
    LARGE_INTEGER tick{};
    if (!QueryPerformanceCounter(&tick)) return false;
    const auto source = coordinator_.Stats();
    const auto rate = coordinator_.OutputFormat().sampleRate;
    // ASIO reports real media frames. WASAPI includes silent priming in
    // its submission count. Never apply padding to the media timeline.
    const std::uint64_t padding = coordinator_.Sink().UsesAsio() ? 0 : sink.controlledSilenceFrames;
    if (!rate || sink.submittedFrames <= padding || !sink.clientStarts || sink.endOfStreamSubmitted ||
        endpointSourceBase_ > source.capturedFrames ||
        sink.submittedFrames - padding > source.capturedFrames - endpointSourceBase_ ||
        sink.getBufferFailures ||
        sink.releaseBufferFailures || FAILED(sink.lastError) || source.droppedFrames ||
        source.source.mappingFailures) return false;

    result.epoch = eventEpoch_;
    result.seekEpoch = latestSeekEpoch_;
    result.media = coordinator_.MediaGeneration();
    // All four counters are monotonic within a media generation. A change
    // invalidates the broker's previous boundary proof. A past source wait
    // must not permanently disable timing for every subsequent clean song.
    result.continuity = sink.clientStarts + sink.controlledSilenceFrames +
                        sink.sourceWaits + sink.underruns;
    result.submitted = endpointSourceBase_ + (sink.submittedFrames - padding);
    // ASIO advances on the driver callback. A concurrent update may have
    // no coherent timestamp. Skip that poll instead of dating an older
    // buffer with IPC time. The private pause probe only checks ownership.
    if (coordinator_.Sink().UsesAsio() && read == ProgressRead::Live) {
        // During a wait the last QPC belongs to the previous run. Do not
        // publish that old timestamp with a new continuity counter.
        if (sink.sourceWaits && coordinator_.Sink().WaitingForSource()) return false;
        if (!sink.submittedQpc || sink.submittedQpc > static_cast<std::uint64_t>(tick.QuadPart))
            return false;
        result.qpc = static_cast<std::int64_t>(sink.submittedQpc);
    } else {
        result.qpc = tick.QuadPart;
    }
    result.rate = rate;
    result.latency = sink.outputLatencyFrames;
    if (streamingTailFrame_ > endpointSourceBase_ && source.capturedFrames > streamingTailFrame_ &&
        result.submitted >= streamingTailFrame_) {
        result.boundary = streamingTailFrame_;
    }
    // A prefix never advances submitted or the gapless boundary. Prove the
    // second queue independently against the actual endpoint delivery cursor.
    // ClaimFrames can race the pause callback while the queue copy is in
    // flight. Only the private pause candidate may survive this discrepancy.
    // RetireLyricSourceLocked requires equality again with callbacks idle.
    const auto matchesCapture = [&](std::uint64_t next) {
        return next == source.capturedFrames ||
            (read == ProgressRead::PauseCandidate && next > source.capturedFrames);
    };
    const auto& origin = seekOrigin_;
    if ((origin.frames || origin.trim) && origin.epoch == result.seekEpoch && origin.item == item &&
        origin.generation == result.media && origin.rate == rate &&
        coordinator_.Sink().UsesAsio() && !endpointSourceBase_ && !streamingTailFrame_ &&
        result.continuity == 1 && CanAttributePlaybackLocked() &&
        coordinator_.DeliveredSourceFrames() >= result.submitted) {
        ConverterRegistrationSnapshot current{};
        if (registry_.Snapshot(BoundConverter(), current) &&
            current.registrationId == origin.registration &&
            current.registration.mediaGeneration == result.media &&
            !current.discontinuity && matchesCapture(current.nextFrame) &&
            registry_.SeekPrefixIntact(current, origin.initial || !origin.frames ? result.media : result.media - 1,
                                       &result.seekPacketFrames)) {
            result.seekTrim = origin.trim;
            result.seekPrefillFrames = origin.initial ? origin.frames : origin.priorPrefill;
            if (!origin.initial) result.seekPrefixFrames = origin.frames;
        }
    }
    // A resumed clock is additive only within its verified decoder. Never
    // reinterpret an EOF, media boundary or new decoder as progress on
    // the previous song. lc1 still starts a fresh run after any wait.
    const auto& r = lyricResume_;
    // Re-attest the original seek only after an entirely zero-read wait.
    // Unlike a wall-clock boundary, the decoder's measured trim and the
    // previous generation's frame count are unaffected by silent periods.
    const auto delivered = coordinator_.DeliveredSourceFrames();
    const bool recoveredSeek = !r.tailToken && r.source.trim && r.seekEpoch &&
        sink.asioWaitRecovered && sink.clientStarts == 1 && sink.sourceWaits && !sink.underruns &&
        sink.endpointPeriodFrames && sink.controlledSilenceFrames &&
        sink.controlledSilenceFrames % sink.endpointPeriodFrames == 0 &&
        delivered == result.submitted && SUCCEEDED(coordinator_.ProducerError()) &&
        SUCCEEDED(coordinator_.ReleaseError());
    if (r.source.packet && !r.awaitingBind && r.item == item && r.boundItem == boundPlaybackItem_ &&
        r.generation == result.media && r.seekEpoch == result.seekEpoch && r.rate == rate &&
        (r.boundItem != r.item ? playbackItemConflict_ : CanAttributePlaybackLocked()) &&
        coordinator_.Sink().UsesAsio() && (result.continuity == 1 || recoveredSeek) &&
        !streamingTailFrame_ && !streamingProducerDrainPending_ && !endOfStreamDrainPending_ &&
        delivered >= result.submitted) {
        ConverterRegistrationSnapshot current{};
        if (registry_.Snapshot(BoundConverter(), current) && !current.discontinuity &&
            matchesCapture(current.nextFrame) && LyricDecoderMatchesLocked(current)) {
            if (r.tailToken) {
                if (r.generation > r.firstGeneration && r.source.carried && r.usedTail)
                    result.gapless = {r.firstGeneration, r.usedTail, r.source.carried};
            } else {
                result.lyric = r.source;
            }
        }
    }
    return true;
}

bool AudioCoreRuntime::TryVisualizerFormat(std::uint32_t& rate, std::uint32_t& outputBits,
                                           std::uint32_t& sourceRate,
                                           std::uint32_t& sourceBits) const noexcept {
    rate = outputBits = sourceRate = sourceBits = 0;
    // A contended control path wins. No analysis or IPC under this lock.
    std::unique_lock lock(controlMutex_, std::try_to_lock);
    if (!lock.owns_lock() || !RunningOutputLocked(false) || resumePrebufferPending_ ||
        resumeProducerPending_ || coordinator_.Sink().WaitingForSource()) return false;
    const auto& output = coordinator_.OutputFormat();
    const auto& source = coordinator_.SourceFormat();
    if (source.channels != 2 || output.channels != 2) return false;
    rate = output.sampleRate;
    outputBits = output.validBits;
    // Subscription identity describes the listener, not ownership of the
    // samples. An early Playing may still overlap the old item's tail. The
    // meter follows the device, but only a provably bound item can claim
    // source metadata. A shared gapless queue needs a new proof after EOF.
    if (!streamingTailFrame_ && CanAttributePlaybackLocked() &&
        source.sampleRate >= 8000 && source.sampleRate <= 768000) {
        sourceRate = source.sampleRate;
        // Float/AAC work widths do not establish source integer precision.
        if (coordinator_.IsSourceMappingExact() &&
            (source.sourceValidBits == 16 || source.sourceValidBits == 24 ||
             source.sourceValidBits == 32)) {
            sourceBits = source.sourceValidBits;
        }
    }
    return rate && OutputVisualizer::IsOutputPrecision(outputBits);
}

bool AudioCoreRuntime::RunningOutputLocked(bool requirePlayingItem) const noexcept {
    const auto generation = boundMediaGeneration_.load(std::memory_order_acquire);
    // The visualizer observes submitted output without attributing it to a
    // queue item. A broker attaching mid-song may have no transport snapshot.
    const bool playing = requirePlayingItem
        ? playbackStateAvailable_ && observedPlaybackPlaying_ && latestPlaybackStateRevision_ && observedPlaybackItem_
        : !playbackStateAvailable_ || observedPlaybackPlaying_;
    return UiEnabled() && graphBound_ && generation && playing &&
        !userPauseIntent_ && !seekFence_ && !graphPaused_ && !graphControlPending_ &&
        !endOfStreamDrainPending_ && !streamingProducerDrainPending_ &&
        !streamingEofCandidateConverter_.load(std::memory_order_acquire) &&
        !pendingGraphBind_.converter && !pendingLocalSuccessor_ &&
        graphConverter_ == BoundConverter() && graphConverter_ &&
        coordinator_.Phase() == AudioCoreGatePhase::Active &&
        coordinator_.SinkState() == WasapiSinkState::Running &&
        // A cancelled selection can leave an arm behind until the next
        // dispose. Apply the same deadline as the graph's selection guard.
        (directSelectionArmGeneration_.load(std::memory_order_acquire) != generation ||
         GetTickCount64() > directSelectionArmDeadlineTick_.load(std::memory_order_acquire)) &&
        // Only an unattributed meter can resume on fresh device periods.
        // Timing and source format still require a resolved transport.
        (transportSkipArmGeneration_.load(std::memory_order_acquire) != generation ||
         (!requirePlayingItem &&
          GetTickCount64() > transportSkipMeterDeadlineTick_.load(std::memory_order_acquire)));
}

bool AudioCoreRuntime::EventCurrentLocked(const AudioCoreRuntimeEventSnapshot& event) const noexcept {
    if (event.epoch != eventEpoch_) return false;
    if (event.event == AudioCoreRuntimeEvent::EndpointReleased && !graphBound_)
        return UiEnabled() && event.mediaGeneration != 0 &&
            event.mediaGeneration == retiredOutputGeneration_ &&
            coordinator_.Phase() == AudioCoreGatePhase::Off && SUCCEEDED(coordinator_.ReleaseError());
    if (event.event == AudioCoreRuntimeEvent::Bound || event.event == AudioCoreRuntimeEvent::Active ||
        event.event == AudioCoreRuntimeEvent::EndpointWaiting ||
        event.event == AudioCoreRuntimeEvent::EndpointReleased) {
        if (!UiEnabled() || !graphBound_ || event.converter != BoundConverter() ||
            event.mediaGeneration != boundMediaGeneration_.load(std::memory_order_acquire)) return false;
        if (event.event == AudioCoreRuntimeEvent::Active &&
            (coordinator_.Phase() != AudioCoreGatePhase::Active || userPauseIntent_ ||
             coordinator_.SinkState() != WasapiSinkState::Running)) return false;
        if (event.event == AudioCoreRuntimeEvent::EndpointWaiting &&
            (!endpointRetry_.attempts || userPauseIntent_)) return false;
        if (event.event == AudioCoreRuntimeEvent::EndpointReleased &&
            !coordinator_.EndpointReleased()) return false;
    }
    return event.event != AudioCoreRuntimeEvent::Disabled ||
        (!UiEnabled() && coordinator_.Phase() == AudioCoreGatePhase::Off &&
         coordinator_.SinkState() == WasapiSinkState::Closed &&
         SUCCEEDED(coordinator_.ReleaseError()));
}

void AudioCoreRuntime::Emit(AudioCoreRuntimeEvent event, HRESULT result) noexcept {
    if (event == AudioCoreRuntimeEvent::Faulted) {
        retiredOutputGeneration_ = 0;
        endpointFaultEpoch_ = eventEpoch_;
    }
    if (!callbacks_.onEvent && !callbacks_.onEventSnapshot) return;
    AudioCoreRuntimeEventSnapshot snapshot{};
    snapshot.event = event;
    snapshot.result = result;
    snapshot.epoch = eventEpoch_;
    snapshot.contextToken = callbacks_.captureEventContext
        ? callbacks_.captureEventContext(callbacks_.context) : 0;
    snapshot.mediaGeneration = boundMediaGeneration_.load(std::memory_order_acquire);
    snapshot.converter = BoundConverter();
    snapshot.outputFormat = coordinator_.OutputFormat();
    snapshot.sourceFormat = coordinator_.SourceFormat();
    snapshot.asio = IsAsioDriver(asioDriver_);
    if (event == AudioCoreRuntimeEvent::Active) {
        snapshot.initialStatus = startupStatus_;
        snapshot.initialFrames = initialDepth_.frames;
        if (CanAttributePlaybackLocked()) {
            snapshot.playbackItem = observedPlaybackItem_;
            snapshot.playbackRevision = latestPlaybackStateRevision_;
            activeItemReported_ = true;
        }
        if (snapshot.asio) {
            wcscpy_s(snapshot.endpointId, L"asio:");
            StringFromGUID2(asioDriver_, snapshot.endpointId + 5, 39);
        } else {
            wcsncpy_s(snapshot.endpointId, nativeEndpoint_.c_str(), _TRUNCATE);
        }
        snapshot.stats.sink = coordinator_.Sink().Stats();
    }
    snapshot.resampled = coordinator_.IsResampling();
    snapshot.reducingBitDepth = coordinator_.IsReducingBitDepth();
    snapshot.sourceMappingExact = coordinator_.IsSourceMappingExact();
    snapshot.converting = coordinator_.IsConverting();
    if (event == AudioCoreRuntimeEvent::EndpointReleased) {
        snapshot.stats.sink = coordinator_.Sink().Stats();
    } else if (event == AudioCoreRuntimeEvent::Telemetry) {
        snapshot.stats = Stats();
    } else if (event == AudioCoreRuntimeEvent::Faulted) {
        snapshot.stats.sink = coordinator_.Sink().Stats();
        // Captured on the runtime thread so the fault dump gets a coherent
        // teardown/EOF/seek state instead of a cross-thread read of live fields.
        auto& diagnostics = snapshot.diagnostics;
        diagnostics.eventEpoch = eventEpoch_;
        diagnostics.mediaGeneration = snapshot.mediaGeneration;
        diagnostics.boundConverter = BoundConverter();
        diagnostics.graphConverter = graphConverter_;
        diagnostics.graphUnit = graphUnit_;
        diagnostics.graphOutputUnit = graphOutputUnit_;
        diagnostics.nativeClient = nativeClient_.load(std::memory_order_acquire);
        diagnostics.latestSeekEpoch = latestSeekEpoch_;
        diagnostics.callbackDepth = callbackDepth_.load(std::memory_order_acquire);
        diagnostics.graphBound = graphBound_;
        diagnostics.graphStarted = graphStarted_;
        diagnostics.graphPaused = graphPaused_;
        diagnostics.graphControlPending = graphControlPending_;
        diagnostics.userPauseIntent = userPauseIntent_;
        diagnostics.resumePrebufferPending = resumePrebufferPending_;
        diagnostics.resumeProducerPending = resumeProducerPending_;
        diagnostics.nativeInitialized = nativeInitialized_;
        diagnostics.nativeStarted = nativeStarted_;
        diagnostics.playbackStateAvailable = playbackStateAvailable_;
        diagnostics.observedPlaybackPlaying = observedPlaybackPlaying_;
        diagnostics.observedPlaybackItem = observedPlaybackItem_;
        diagnostics.seekFence = seekFence_;
        diagnostics.streamingProducerDrainPending = streamingProducerDrainPending_;
        diagnostics.streamingProducerDrainConverter = streamingProducerDrainConverter_;
        diagnostics.endOfStreamDrainPending = endOfStreamDrainPending_;
        diagnostics.endOfStreamDrainConverter = endOfStreamDrainConverter_;
    }
    std::lock_guard lock(pendingEventMutex_);
    if (pendingEventCount_ < pendingEvents_.size()) {
        pendingEvents_[pendingEventCount_++] = snapshot;
    } else if (event == AudioCoreRuntimeEvent::Faulted) {
        // Fixed emergency storage retains the same immutable identity even
        // when diagnostics fill the queue. Neither branch allocates on P0.
        overflowFault_ = snapshot;
    } else {
        for (std::size_t i = pendingEventCount_; i != 0; --i) {
            if (pendingEvents_[i - 1].event == event) {
                pendingEvents_[i - 1] = snapshot;
                break;
            }
        }
    }
}

void AudioCoreRuntime::FlushPendingEvents() const noexcept {
    if (!callbacks_.onEvent && !callbacks_.onEventSnapshot) return;
    static thread_local bool dispatching = false;
    if (dispatching) return;
    std::lock_guard dispatch(dispatchMutex_);
    dispatching = true;
    for (;;) {
        std::array<AudioCoreRuntimeEventSnapshot, 65> events{};
        std::size_t count{};
        {
            std::lock_guard lock(pendingEventMutex_);
            count = pendingEventCount_;
            std::copy_n(pendingEvents_.begin(), count, events.begin());
            pendingEventCount_ = 0;
            if (overflowFault_) {
                events[count++] = *overflowFault_;
                overflowFault_.reset();
            }
        }
        if (count == 0) break;
        for (std::size_t i = 0; i < count; ++i) {
            auto& pending = events[i];
            {
                std::lock_guard lock(controlMutex_);
                if (!EventCurrentLocked(pending)) continue;
                if (pending.playbackItem &&
                    (!CanAttributePlaybackLocked() || pending.playbackItem != observedPlaybackItem_)) {
                    // Preserve a valid physical endpoint report when the
                    // queue-item evidence alone went stale before dispatch.
                    pending.playbackItem = pending.playbackRevision = 0;
                }
                // Legacy internal observers may inspect coordinator state.
                // Fault observers must never run with the control lock.
                if (callbacks_.onEvent && pending.event != AudioCoreRuntimeEvent::Faulted)
                    callbacks_.onEvent(callbacks_.context, pending.event, pending.result);
            }
            // Production receives only immutable state. Its outbound FIFO
            // atomically checks the epoch and captured IPC context at enqueue.
            if (callbacks_.onEventSnapshot) callbacks_.onEventSnapshot(callbacks_.context, pending);
            if (callbacks_.onEvent && pending.event == AudioCoreRuntimeEvent::Faulted)
                callbacks_.onEvent(callbacks_.context, pending.event, pending.result);
        }
    }
    dispatching = false;
}
AudioCoreRuntimeStats AudioCoreRuntime::Stats() const noexcept {
    const auto& coordinator = coordinator_;
    AudioCorePcmFillStats pcmFill{};
    pcmFill.rawFillCalls = rawFillCalls_.load(std::memory_order_acquire);
    pcmFill.fillSuccessWithData = fillSuccessWithData_.load(std::memory_order_acquire);
    pcmFill.fillSuccessZeroPackets = fillSuccessZeroPackets_.load(std::memory_order_acquire);
    pcmFill.fillErrors = fillErrors_.load(std::memory_order_acquire);
    pcmFill.producedPackets = producedPackets_.load(std::memory_order_acquire);
    pcmFill.rejectUiOff = rejectUiOff_.load(std::memory_order_acquire);
    pcmFill.rejectNoOutputData = rejectNoOutputData_.load(std::memory_order_acquire);
    pcmFill.rejectNoOutputPackets = rejectNoOutputPackets_.load(std::memory_order_acquire);
    pcmFill.rejectZeroPackets = rejectZeroPackets_.load(std::memory_order_acquire);
    pcmFill.rejectNoDestinationFormat =
        rejectNoDestinationFormat_.load(std::memory_order_acquire);
    pcmFill.rejectInvalidBufferList = rejectInvalidBufferList_.load(std::memory_order_acquire);
    pcmFill.rejectRegistryMissing = rejectRegistryMissing_.load(std::memory_order_acquire);
    pcmFill.rejectRegistryUnbound = rejectRegistryUnbound_.load(std::memory_order_acquire);
    pcmFill.rejectRateMismatch = rejectRateMismatch_.load(std::memory_order_acquire);
    pcmFill.rejectChannelMismatch = rejectChannelMismatch_.load(std::memory_order_acquire);
    pcmFill.rejectParse = rejectParse_.load(std::memory_order_acquire);
    pcmFill.rejectClaimFrames = rejectClaimFrames_.load(std::memory_order_acquire);
    pcmFill.rejectTap = rejectTap_.load(std::memory_order_acquire);
    pcmFill.acceptedCalls = acceptedCalls_.load(std::memory_order_acquire);
    pcmFill.acceptedFrames = acceptedFrames_.load(std::memory_order_acquire);
    pcmFill.lastResult = lastFillResult_.load(std::memory_order_acquire);
    pcmFill.lastProducedPackets = lastProducedPackets_.load(std::memory_order_acquire);
    return AudioCoreRuntimeStats{
        coordinator.BufferedFrames(), coordinator.Stats(), tap_.Stats(), coordinator.Sink().Stats(),
        pcmFill,
    };
}

void AudioCoreRuntime::TryBindGraphLocked() noexcept {
    if (!UiEnabled() || !graphUnit_ || graphRate_ < 8000 || graphRate_ > 768000 ||
        graphChannels_ != 2) return;
    if (!graphConverter_ && graphSourceBits_ != 0) {
        registry_.FindCandidate(graphRate_, graphChannels_, graphSourceBits_,
                                graphObservationId_, graphConverter_);
    }
    if (!graphConverter_) return;

    ConverterRegistrationSnapshot snapshot{};
    if (!registry_.Snapshot(graphConverter_, snapshot)) return;
    // Remember the exact observed successor, not a general permission to retry
    // any unbound graph. Keep the old queue/sink until its own drain completes.
    if ((endOfStreamDrainPending_ || streamingProducerDrainPending_) && graphBound_) {
        if (graphConverter_ != boundConverter_.load(std::memory_order_acquire)) {
            pendingGraphBind_ = {graphUnit_, graphConverter_, snapshot.registration.observationId,
                                 snapshot.registrationId};
            ArmPendingCaptureLocked(snapshot);
        }
        return;
    }
    if (snapshot.registration.outputFormat.sampleRate != graphRate_ ||
        snapshot.registration.outputFormat.channels != graphChannels_ ||
        snapshot.registration.sourceBitDepth == 0 ||
        !IsSupportedSourceDepth(static_cast<std::uint16_t>(
            snapshot.registration.sourceBitDepth)) ||
        (graphSourceBits_ != 0 && graphSourceBits_ != snapshot.registration.sourceBitDepth)) {
        CancelPauseCaptureLocked();
        return;
    }

    if (graphBound_ && boundConverter_.load(std::memory_order_acquire) == graphConverter_) {
        return;
    }

    if (pendingCaptureOwner_ && callbacks_.tryAcquireProducer && !pendingProducerLeaseHeld_) {
        // A native Fill/Dispose may already own the producer. The worker takes
        // a nonblocking lease before publishing the new queue and moving PCM.
        if (pendingCaptureOwner_->paused)
            pendingGraphBind_ = {graphUnit_, graphConverter_, snapshot.registration.observationId,
                                 snapshot.registrationId};
        Wake();
        return;
    }

    AdvanceEventEpochLocked(true);
    if (graphBound_) RetireCaptureLocked(true);
    if (!UiEnabled() || FAILED(coordinator_.ReleaseError())) return;
    pendingGraphBind_ = {};

    const bool localSignedInt32 = ammod::audio::IsUnsupportedLocalInt32(
        snapshot.registration.encodedFormat, snapshot.registration.appleFormatFlags,
        snapshot.registration.sourceBitDepth);
    const bool allowConversion = allowResampling_.load(std::memory_order_acquire);
    if (localSignedInt32 && !allowConversion) {
        // Reject this media item, not the user's AME intent. Keeping the runtime
        // armed guarantees that replaying the same int32 item is rejected again
        // instead of falling through to Apple's shared renderer.
        RetireCaptureLocked(true);
        Emit(AudioCoreRuntimeEvent::Faulted, ammod::audio::kUnsupportedLocalInt32);
        return;
    }

    const auto generation = ++nextMediaGeneration_;
    registry_.UpdateMediaGeneration(graphConverter_, generation);
    if (!registry_.Snapshot(graphConverter_, snapshot)) return;

    PcmFormat format{};
    if (!BuildFormat(snapshot, format)) return;
    AudioCoreCoordinatorConfig config{};
    config.cancelOutput = &cancelOutput_;
    config.sink.format = format;
    config.sink.allowResampling = allowConversion;
    // A new generation after a known pause reopens the physical stream. Keep
    // its first period silent before submitting the unchanged music samples;
    // same-graph Pause/Start and ordinary EOF handoffs do not use this path.
    config.sink.primeWithSilence = pausedPlaybackGeneration_ != 0 &&
        pausedPlaybackGeneration_ != generation;
    const bool localFloat32 = snapshot.registration.encodedFormat == kAppleLinearPcm &&
        (snapshot.registration.appleFormatFlags & kAppleFormatFlagIsFloat) != 0 &&
        snapshot.registration.sourceBitDepth == 32;
    const bool decodedLossyAac = IsLossyAacFormat(snapshot.registration.encodedFormat);
    const auto sourceBits = snapshot.registration.sourceBitDepth;
    auto candidates = audio::SelectBitPerfectFormatCandidates(sourceBits, localFloat32);
    config.sink.asioDriver = asioDriver_;
    const auto overrideCode = IsAsioDriver(asioDriver_) ? 0 :
        audio::OverrideForSource(outputOverrides_.load(), sourceBits);
    if (overrideCode) {
        candidates.values[0] = audio::kOutputOverrides[overrideCode].format;
        candidates.count = 1;
        config.sink.fixedOutputDepth = true;
    }
    config.sink.formatCandidateCount = static_cast<std::uint32_t>(candidates.count);
    for (std::size_t index = 0; index < candidates.count; ++index) {
        config.sink.formatCandidates[index] = {
            format.sampleRate, format.channels,
            candidates.values[index].validBits, candidates.values[index].containerBits,
            PcmEncoding::SignedInteger, true,
            static_cast<std::uint16_t>(snapshot.registration.sourceBitDepth)};
    }
    config.sink.endpointId = nativeEndpoint_;
    // ASIO supplies its own period at open. A saved WASAPI buffer duration
    // must not inflate ASIO startup or resume prebuffering.
    config.sink.periodFrames = IsAsioDriver(asioDriver_) ? 0 : PeriodFrames(format.sampleRate);
    config.sink.alignmentRetries = 3;
    config.sink.lifecycleContext = callbacks_.context;
    config.sink.onLifecycle = callbacks_.onSinkLifecycle;
    config.queueCapacity = kProductionQueueCapacity;
    config.mediaGeneration = generation;
    // Local int32 has already passed through Apple's float32 P0 output. In
    // compatibility mode accept that decoded stream via the bounded float
    // mapper; never claim recovery of the original 32-bit integer lattice.
    config.mappingPolicy = (localFloat32 || localSignedInt32)
        ? PcmMappingPolicy::LocalFloat32ToPcm32
        : decodedLossyAac
            ? PcmMappingPolicy::DecodedLossyFloat32ToPcm32
            : PcmMappingPolicy::ExactSourceInteger;
    config.verifyBitPerfect = callbacks_.deepDiagnostics && !decodedLossyAac && !localSignedInt32;
    const HRESULT enable = coordinator_.Enable(config);
    if (FAILED(enable) || !tap_.BindActive(graphConverter_, format, generation) ||
        !registry_.Bind(graphConverter_, generation)) {
        const auto close = coordinator_.Disable();
        const auto error = FAILED(close) ? close : FAILED(enable) ? enable : E_UNEXPECTED;
        uiEnabled_.store(false, std::memory_order_release);
        Emit(AudioCoreRuntimeEvent::Faulted, error);
        registry_.RetireAll();
        return;
    }
    boundConverter_.store(graphConverter_, std::memory_order_release);
    streamingTailFrame_ = 0;
    endpointSourceBase_ = 0;
    boundMediaGeneration_.store(generation, std::memory_order_release);
    graphBound_ = true;
    boundPlaybackItem_ = playbackStateAvailable_ ? observedPlaybackItem_ : 0;
    playbackItemConflict_ = boundPlaybackItem_ && boundPlaybackItem_ == retiredPlaybackItem_;
    if (lyricResume_.source.packet) BindLyricSourceLocked(generation);
    activeItemReported_ = false;
    if (!PromotePendingPcmLocked(graphConverter_)) {
        const HRESULT error = E_OUTOFMEMORY;
        Emit(AudioCoreRuntimeEvent::Faulted, error);
        RetireCaptureLocked(true);
        return;
    }
    // Cut over only after roughly 100 ms is already captured. A single 20 ms
    // device period was too easy to drain during transient CPU scheduling load;
    // this remains far below the old second-scale reservoir that hurt controls.
    requiredPrebufferFrames_ = std::max<std::uint32_t>(
        config.sink.periodFrames ? config.sink.periodFrames * 5u : 0u,
        std::max<std::uint32_t>(1u, format.sampleRate / 10u));
    nativePumpSampleRate_.store(format.sampleRate, std::memory_order_release);
    nativePumpBufferedFrames_.store(
        static_cast<std::uint64_t>(coordinator_.BufferedFrames()),
        std::memory_order_release);
    if (callbacks_.onConverterBound) callbacks_.onConverterBound(callbacks_.context, graphConverter_);
    Emit(AudioCoreRuntimeEvent::Bound, S_OK);
}

void AudioCoreRuntime::ExtendSeekQuietPeriodLocked() noexcept {
    if (!seekFence_ || seekFenceReleaseTick_ == 0) return;
    seekFenceReleaseTick_ = GetTickCount64() + 500;
    UpdateHandoffWindowLocked();
}

void AudioCoreRuntime::UpdateHandoffWindowLocked() const noexcept {
    handoff::SetWindow(!UiEnabled() || userPauseIntent_ ? handoff::Window::Released :
        seekFence_ && !seekFenceReleaseTick_ ? handoff::Window::Seeking : handoff::Window::Switching);
}

bool AudioCoreRuntime::HandoffReadyLocked() noexcept {
    // An already-running probe may still be releasing COM objects. Cancel
    // it before touching the native scheduler or spending a driver retry.
    // Never block this thread. A stuck helper falls back to normal bounded
    // device contention handling through PlaybackSink::Open.
    if (handoff::SetWindow(handoff::Window::Switching)) {
        handoffPollUntil_ = 0;
        return true;
    }
    const auto now = GetTickCount64();
    if (!handoffPollUntil_) handoffPollUntil_ = now + 500;
    return now >= handoffPollUntil_;
}

bool AudioCoreRuntime::RetryEndpointLocked(HRESULT hr) noexcept {
    EndAlignmentLocked();
    seekOrigin_ = {};
    lyricResume_ = {};
    gaplessTail_ = {};
    lateDepth_ = {};
    if (!UiEnabled() || userPauseIntent_ || !endpointRetry_.Schedule(hr, GetTickCount64()))
        return false;
    Emit(AudioCoreRuntimeEvent::EndpointWaiting, hr);
    return true;
}

void AudioCoreRuntime::FailEndpointLocked(HRESULT hr) noexcept {
    const bool rejected = ammod::audio::IsPlaybackRejection(hr);
    if (!rejected) uiEnabled_.store(false, std::memory_order_release);
    Emit(AudioCoreRuntimeEvent::Faulted, hr);
    RetireCaptureLocked(rejected);
    if (!rejected) registry_.RetireAll();
}

void AudioCoreRuntime::TryResumePausedSinkLocked(bool requireFreshProducer, bool worker) noexcept {
    if (cancelOutput_.load(std::memory_order_acquire) || userPauseIntent_ || seekFence_ ||
        coordinator_.Phase() != AudioCoreGatePhase::Active ||
        !coordinator_.EndpointReleased()) {
        return;
    }
    const auto generation = boundMediaGeneration_.load(std::memory_order_acquire);
    if (playbackStateAvailable_ && generation != 0 && generation == pausedPlaybackGeneration_ &&
        observedPlaybackItem_ != 0 && pausedPlaybackItem_ != 0 &&
        observedPlaybackItem_ != pausedPlaybackItem_) {
        resumePrebufferPending_ = false;
        resumeProducerPending_ = false;
        return;
    }
    if (requireFreshProducer) {
        // Apple's graph can stay Started while the paused media producer is
        // idle. Cached PCM alone must not start the device before that source
        // actually resumes. The tap counter advances only for the bound source;
        // it needs no new callback work or timing estimate. Local eager PCM
        // may have no later callback and does not use this compressed-P0 fence.
        resumeProducerPending_ = IsP0Converter(boundConverter_.load(std::memory_order_acquire));
        resumeProducerFrames_ = tap_.Stats().acceptedFrames;
    }
    if (!worker) {
        resumePrebufferPending_ = true;
        Wake();
        return;
    }
    if (!endpointRetry_.Ready(GetTickCount64())) return;
    const bool terminal = endOfStreamDrainPending_ || coordinator_.EndOfStreamSubmitted();
    if (!terminal && (!graphStarted_ || !nativeStarted_)) return;
    const auto reserve = std::max<std::uint64_t>(requiredPrebufferFrames_,
        NativePumpLowWaterFrames(graphRate_));
    // A known producer tail must still run without waiting for more media;
    // the provisional streaming EOF can precede the native Stop that seals it.
    if (!terminal &&
        streamingEofCandidateConverter_.load(std::memory_order_acquire) !=
            boundConverter_.load(std::memory_order_acquire) &&
        ((resumeProducerPending_ && tap_.Stats().acceptedFrames == resumeProducerFrames_ &&
          coordinator_.BufferedBlocks() < kProductionQueueCapacity) ||
         coordinator_.PendingSourceFrames() < reserve)) {
        resumePrebufferPending_ = true;
        return;
    }
    if (!HandoffReadyLocked()) return;
    resumePrebufferPending_ = false;
    resumeProducerPending_ = false;
    const HRESULT resume = coordinator_.ResumeEndpoint();
    if (cancelOutput_.load(std::memory_order_acquire)) return;
    if (FAILED(resume)) {
        if (coordinator_.EndpointReleased() && RetryEndpointLocked(resume)) {
            resumePrebufferPending_ = true;
            return;
        }
        FailEndpointLocked(resume);
    } else {
        endpointRetry_ = {};
        Emit(AudioCoreRuntimeEvent::Active, S_OK);
        if (nativeStartedAfterUserPause_ && playbackStateAvailable_ &&
            observedPlaybackItem_ != 0 && observedPlaybackItem_ == pausedPlaybackItem_)
            pausedPlaybackGeneration_ = 0;
        nativeStartedAfterUserPause_ = false;
    }
}

void AudioCoreRuntime::StageManualDepthLocked() noexcept {
    const auto old = skippedOutput_;
    skippedOutput_ = {};
    const auto generation = coordinator_.MediaGeneration();
    if (lateDepth_.sample.frames || !old.epoch || !old.item ||
        old.epoch != transportSkipArmEpoch_.load(std::memory_order_acquire) ||
        retiredOutputGeneration_ != transportSkipArmGeneration_.load(std::memory_order_acquire) ||
        !retiredOutputGeneration_ || generation != retiredOutputGeneration_ + 1 ||
        !playbackStateAvailable_ || !observedPlaybackPlaying_ || old.item != observedPlaybackItem_ ||
        boundPlaybackItem_ != old.item || coordinator_.SourceFormat().sampleRate != old.rate ||
        !graphUnit_ || graphConverter_ != BoundConverter() || seekFence_ || userPauseIntent_ ||
        !coordinator_.Sink().UsesAsio() || coordinator_.IsResampling() ||
        !coordinator_.IsSourceMappingExact() || endpointRetry_.attempts ||
        endpointSourceBase_ || streamingTailFrame_ || coordinator_.DeliveredSourceFrames()) return;
    const auto source = coordinator_.Stats();
    ConverterRegistrationSnapshot current{};
    std::uint32_t packet{};
    if (!source.capturedFrames || source.droppedFrames || source.source.mappingFailures ||
        source.capturedFrames != coordinator_.PendingSourceFrames() ||
        source.capturedFrames != coordinator_.BufferedFrames() ||
        !registry_.Snapshot(BoundConverter(), current) || current.discontinuity ||
        (current.registration.encodedFormat != kAlac && current.registration.encodedFormat != kQlac) ||
        current.registration.mediaGeneration != generation || current.nextFrame != source.capturedFrames ||
        !registry_.SeekPrefixIntact(current, generation, &packet) || packet <= 1) return;
    // Stage independently of the ordinary first-open eligibility. A
    // missing acknowledgement or consumed frame invalidates only this hint.
    lateDepth_ = {{old.item, generation, source.capturedFrames, old.rate, packet},
                  current.registrationId, graphUnit_, GetTickCount64(), old.epoch};
}

void AudioCoreRuntime::ResolveLateDepthLocked(bool playing, std::uint64_t item,
                                             ManualClockStatus* diagnostic) noexcept {
    const auto pending = lateDepth_;
    lateDepth_ = {};
    const auto note = [&](ManualClockStatus status) {
        if (pending.manualEpoch && diagnostic) *diagnostic = status;
    };
    if (!pending.manualEpoch) startupStatus_ = InitialDepthStatus::Invalidated;
    else if (!pending.confirmed) {
        note(ManualClockStatus::NotConfirmed);
        return;
    }
    // Only the very next observation may resolve an old-item binding.
    // A time limit alone is insufficient: the consumer must still be at
    // frame zero and the complete measured queue must remain intact.
    const auto& d = pending.sample;
    note(ManualClockStatus::Changed);
    if (!playing || !item || item == d.item || observedPlaybackItem_ != d.item ||
        boundPlaybackItem_ != d.item || (!pending.manualEpoch && !playbackItemConflict_) ||
        !RunningOutputLocked() ||
        GetTickCount64() - pending.opened > 250 || pending.unit != graphUnit_ ||
        d.generation != coordinator_.MediaGeneration() || d.generation != nextMediaGeneration_ ||
        d.rate != coordinator_.SourceFormat().sampleRate || endpointSourceBase_ ||
        streamingTailFrame_ || resumePrebufferPending_ || resumeProducerPending_) return;
    note(ManualClockStatus::Consumed);
    if (coordinator_.DeliveredSourceFrames()) return;
    const auto sink = coordinator_.Sink().Stats();
    const auto source = coordinator_.Stats();
    ConverterRegistrationSnapshot decoder{};
    std::uint32_t packet{};
    if (sink.clientStarts != 1 || sink.submittedFrames || sink.controlledSilenceFrames ||
        sink.sourceWaits || sink.underruns || FAILED(sink.lastError) ||
        source.droppedFrames || source.source.mappingFailures ||
        source.capturedFrames != d.frames || coordinator_.PendingSourceFrames() != d.frames ||
        coordinator_.BufferedFrames() != d.frames) return;
    note(ManualClockStatus::Decoder);
    if (!registry_.Snapshot(BoundConverter(), decoder) || decoder.registrationId != pending.registration ||
        decoder.registration.mediaGeneration != d.generation || decoder.discontinuity ||
        decoder.nextFrame != d.frames || !registry_.SeekPrefixIntact(decoder, d.generation, &packet) ||
        packet != d.packet || coordinator_.DeliveredSourceFrames()) return;
    if (!pending.manualEpoch) {
        initialDepth_ = d;
        initialDepth_.item = item;
        startupStatus_ = InitialDepthStatus::LateItemDepth;
        startupSeek_ = {};
    }
    note(ManualClockStatus::Accepted);
    lyricResume_ = {{0, d.frames, 0, packet}, item, d.item, pending.registration,
                    d.generation, d.generation, latestSeekEpoch_, d.rate};
    // Never rename the current output, repair its conflict or set seekOrigin_.
}

void AudioCoreRuntime::MeasureInitialPrefillLocked() noexcept {
    const auto generation = coordinator_.MediaGeneration();
    const auto rate = coordinator_.SourceFormat().sampleRate;
    const bool lateItem = retiredSourceRate_ && retiredSourceRate_ != rate &&
        retiredOutputGeneration_ && generation == retiredOutputGeneration_ + 1 &&
        retiredPlaybackItem_ && boundPlaybackItem_ == retiredPlaybackItem_ && playbackItemConflict_ &&
        observedPlaybackItem_ == retiredPlaybackItem_ && playbackStateAvailable_ && observedPlaybackPlaying_ &&
        graphUnit_ && graphConverter_ == BoundConverter() && !seekFence_ && !userPauseIntent_ &&
        (!startupSeek_.active || startupSeek_.item == retiredPlaybackItem_);
    retiredSourceRate_ = 0;
    if (lateItem) initialDepth_ = {};
    else if (startupStatus_ != InitialDepthStatus::Ready) return;
    startupStatus_ = InitialDepthStatus::Unsupported;
    if (!coordinator_.Sink().UsesAsio() || coordinator_.IsResampling() ||
        !coordinator_.IsSourceMappingExact()) return;
    startupStatus_ = InitialDepthStatus::Reopened;
    if (endpointRetry_.attempts || endpointSourceBase_ || streamingTailFrame_ ||
        coordinator_.DeliveredSourceFrames()) return;

    startupStatus_ = InitialDepthStatus::Decoder;
    ConverterRegistrationSnapshot current{};
    if (!registry_.Snapshot(BoundConverter(), current) || !current.bound ||
        (current.registration.encodedFormat != kAlac && current.registration.encodedFormat != kQlac) ||
        current.registration.mediaGeneration != generation) return;
    if (!lateItem && startupSeek_.active && startupSeek_.item) {
        startupStatus_ = InitialDepthStatus::Conflict;
        if (playbackItemConflict_ || !boundPlaybackItem_ || boundPlaybackItem_ != startupItem_ ||
            boundPlaybackItem_ == startupSeek_.item) return;
        startupStatus_ = InitialDepthStatus::PreviousDecoder;
        if (current.registrationId <= startupSeek_.registration) return;
        startupSeek_ = {};
    }

    // Open has succeeded, but Start has not handed the source to the sink.
    // If the producer is mid-push, skip this sample rather than waiting.
    startupStatus_ = InitialDepthStatus::Queue;
    const auto source = coordinator_.Stats();
    if (!source.capturedFrames || source.droppedFrames || source.source.mappingFailures ||
        source.capturedFrames != coordinator_.PendingSourceFrames() ||
        source.capturedFrames != coordinator_.BufferedFrames()) return;
    std::uint32_t packet{};
    // A depth describes how many frames are waiting right now. It can
    // survive a decoder rebind, but a media position must not.
    startupStatus_ = InitialDepthStatus::Decoder;
    if (!registry_.SameRateDecoder(current, &packet)) return;
    if (lateItem) {
        startupStatus_ = InitialDepthStatus::PreviousDecoder;
        if ((startupSeek_.active && current.registrationId <= startupSeek_.registration) ||
            current.discontinuity || current.nextFrame != source.capturedFrames ||
            !registry_.SeekPrefixIntact(current, generation)) return;
        startupStatus_ = InitialDepthStatus::MissingPacket;
        if (packet <= 1) return;
        lateDepth_ = {{retiredPlaybackItem_, generation, source.capturedFrames, rate, packet},
                      current.registrationId, graphUnit_, GetTickCount64()};
        startupStatus_ = InitialDepthStatus::AwaitingNewItem;
        return;
    }
    startupStatus_ = playbackItemConflict_ ? InitialDepthStatus::Conflict :
        packet > 1 ? InitialDepthStatus::Measured : InitialDepthStatus::MissingPacket;
    initialDepth_ = {playbackItemConflict_ ? 0 : boundPlaybackItem_, generation,
                     source.capturedFrames, rate, packet};
    if (playbackItemConflict_ || current.discontinuity ||
        source.capturedFrames != current.nextFrame || !registry_.SeekPrefixIntact(current, generation)) return;
    seekOrigin_ = {latestSeekEpoch_, generation, current.registrationId, boundPlaybackItem_,
                   source.capturedFrames, coordinator_.SourceFormat().sampleRate, true};
}

void AudioCoreRuntime::TryActivateLocked() noexcept {
    if (cancelOutput_.load(std::memory_order_acquire) ||
        userPauseIntent_ || !endpointRetry_.Ready(GetTickCount64())) return;
    if (seekFence_) {
        if (seekFenceReleaseTick_ == 0 || GetTickCount64() < seekFenceReleaseTick_) return;
        seekFence_ = false;
        seekFenceReleaseTick_ = 0;
        seekRebuild_ = {};
    }
    if (!UiEnabled() || !graphBound_ || !graphStarted_ || !nativeInitialized_ ||
        !nativeStarted_ || coordinator_.Phase() != AudioCoreGatePhase::Capturing ||
        coordinator_.BufferedFrames() < requiredPrebufferFrames_) {
        return;
    }

    void* nativeClient = nativeClient_.load(std::memory_order_acquire);
    if (!nativeClient || !callbacks_.prepareNativeHandoff || !HandoffReadyLocked()) return;
    void* nativeOutputUnit = graphOutputUnit_;

    // Apple has already initialized and started its scheduler by the time the
    // P0 queue reaches a complete device period. Historical handoffs could
    // stop/reset that scheduler before v2 opened the endpoint; the current
    // passthrough handoff preserves the AudioUnit/software-client scheduling
    // state and only removes physical endpoint ownership. Keep the bookkeeping
    // aligned with whichever handoff contract the callback declares.
    const bool retry = endpointRetry_.attempts != 0;
    nativeHandoffPending_.store(!retry, std::memory_order_release);
    HRESULT graphHandoff = S_OK;
    if (!retry && nativeOutputUnit && callbacks_.prepareNativeGraphHandoff) {
        nativeGraphHandoffPending_.store(true, std::memory_order_release);
        graphHandoff = callbacks_.prepareNativeGraphHandoff(callbacks_.context,
                                                             nativeOutputUnit);
        nativeGraphHandoffPending_.store(false, std::memory_order_release);
        if (SUCCEEDED(graphHandoff) && !callbacks_.nativeHandoffPreservesScheduling) {
            graphStarted_ = false;
        }
    }
    if (FAILED(graphHandoff)) {
        if (!callbacks_.nativeHandoffPreservesScheduling &&
            callbacks_.resumeNativeGraphAfterFailedHandoff) {
            nativeGraphHandoffPending_.store(true, std::memory_order_release);
            (void)callbacks_.resumeNativeGraphAfterFailedHandoff(
                callbacks_.context, nativeOutputUnit);
            nativeGraphHandoffPending_.store(false, std::memory_order_release);
        }
        nativeHandoffPending_.store(false, std::memory_order_release);
        uiEnabled_.store(false, std::memory_order_release);
        Emit(AudioCoreRuntimeEvent::Faulted, graphHandoff);
        RetireCaptureLocked(false);
        registry_.RetireAll();
        return;
    }
    const HRESULT handoff = retry ? S_OK : callbacks_.prepareNativeHandoff(callbacks_.context,
                                                              nativeClient);
    nativeHandoffPending_.store(false, std::memory_order_release);
    if (FAILED(handoff)) {
        if (!callbacks_.nativeHandoffPreservesScheduling && nativeOutputUnit &&
            callbacks_.resumeNativeGraphAfterFailedHandoff) {
            nativeGraphHandoffPending_.store(true, std::memory_order_release);
            const HRESULT resume = callbacks_.resumeNativeGraphAfterFailedHandoff(
                callbacks_.context, nativeOutputUnit);
            nativeGraphHandoffPending_.store(false, std::memory_order_release);
            if (SUCCEEDED(resume)) graphStarted_ = true;
        }
        uiEnabled_.store(false, std::memory_order_release);
        Emit(AudioCoreRuntimeEvent::Faulted, handoff);
        RetireCaptureLocked(false);
        registry_.RetireAll();
        return;
    }
    if (!callbacks_.nativeHandoffPreservesScheduling) nativeStarted_ = false;

    HRESULT open = coordinator_.OpenEndpoint();
    if (FAILED(coordinator_.ProducerError())) open = coordinator_.ProducerError();
    if (FAILED(coordinator_.ReleaseError())) open = coordinator_.ReleaseError();
    if (cancelOutput_.load(std::memory_order_acquire)) return;
    if (FAILED(open)) {
        if (callbacks_.nativeHandoffPreservesScheduling &&
            coordinator_.Phase() == AudioCoreGatePhase::Capturing &&
            RetryEndpointLocked(open)) return;
        if (!callbacks_.nativeHandoffPreservesScheduling &&
            callbacks_.resumeNativeAfterFailedHandoff) {
            nativeHandoffPending_.store(true, std::memory_order_release);
            const HRESULT resume = callbacks_.resumeNativeAfterFailedHandoff(
                callbacks_.context, nativeClient);
            nativeHandoffPending_.store(false, std::memory_order_release);
            if (SUCCEEDED(resume)) nativeStarted_ = true;
        }
        if (!callbacks_.nativeHandoffPreservesScheduling && nativeOutputUnit &&
            callbacks_.resumeNativeGraphAfterFailedHandoff) {
            nativeGraphHandoffPending_.store(true, std::memory_order_release);
            const HRESULT resume = callbacks_.resumeNativeGraphAfterFailedHandoff(
                callbacks_.context, nativeOutputUnit);
            nativeGraphHandoffPending_.store(false, std::memory_order_release);
            if (SUCCEEDED(resume)) graphStarted_ = true;
        }
        const bool playbackRejected = ammod::audio::IsPlaybackRejection(open);
        if (!playbackRejected) uiEnabled_.store(false, std::memory_order_release);
        Emit(AudioCoreRuntimeEvent::Faulted, open);
        RetireCaptureLocked(playbackRejected);
        if (!playbackRejected) registry_.RetireAll();
        return;
    }
    MeasureInitialPrefillLocked();
    if (skippedOutput_.epoch) StageManualDepthLocked();
    HRESULT start = coordinator_.Start();
    if (FAILED(coordinator_.ProducerError())) start = coordinator_.ProducerError();
    if (FAILED(coordinator_.ReleaseError())) start = coordinator_.ReleaseError();
    if (cancelOutput_.load(std::memory_order_acquire)) return;
    if (FAILED(start)) {
        if (callbacks_.nativeHandoffPreservesScheduling &&
            coordinator_.Phase() == AudioCoreGatePhase::Capturing &&
            RetryEndpointLocked(start)) return;
        if (!callbacks_.nativeHandoffPreservesScheduling &&
            callbacks_.resumeNativeAfterFailedHandoff) {
            nativeHandoffPending_.store(true, std::memory_order_release);
            const HRESULT resume = callbacks_.resumeNativeAfterFailedHandoff(
                callbacks_.context, nativeClient);
            nativeHandoffPending_.store(false, std::memory_order_release);
            if (SUCCEEDED(resume)) nativeStarted_ = true;
        }
        if (!callbacks_.nativeHandoffPreservesScheduling && nativeOutputUnit &&
            callbacks_.resumeNativeGraphAfterFailedHandoff) {
            nativeGraphHandoffPending_.store(true, std::memory_order_release);
            const HRESULT resume = callbacks_.resumeNativeGraphAfterFailedHandoff(
                callbacks_.context, nativeOutputUnit);
            nativeGraphHandoffPending_.store(false, std::memory_order_release);
            if (SUCCEEDED(resume)) graphStarted_ = true;
        }
        uiEnabled_.store(false, std::memory_order_release);
        Emit(AudioCoreRuntimeEvent::Faulted, start);
        RetireCaptureLocked(false);
        registry_.RetireAll();
        return;
    }
    endpointRetry_ = {};
    if (callbacks_.finalizeNativeHandoff) {
        callbacks_.finalizeNativeHandoff(callbacks_.context, nativeClient);
    }
    Emit(AudioCoreRuntimeEvent::Active, S_OK);
}

HRESULT AudioCoreRuntime::FinalizeEndOfStreamDrainLocked(HRESULT drainResult) noexcept {
    if (!endOfStreamDrainPending_ ||
        (SUCCEEDED(drainResult) && !coordinator_.EndOfStreamComplete())) return S_OK;

    const auto drainedConverter = endOfStreamDrainConverter_;
    const auto localSuccessor = pendingLocalSuccessor_;
    endOfStreamDrainPending_ = false;
    endOfStreamDrainConverter_ = nullptr;
    pendingLocalSuccessor_ = nullptr;

    // A watchdog timeout ends this stream with its original error still logged
    // by CloseExit. It leaves the selected successor eligible for handoff.
    RetireCompletedCaptureLocked(drainedConverter);
    if (FAILED(coordinator_.ReleaseError())) return coordinator_.ReleaseError();
    // A real EOS closes the measurement lifetime even if the next
    // Playing message is delivered just after the next endpoint opens.
    if (!seekFence_ && SUCCEEDED(drainResult)) {
        initialDepth_ = {};
        startupStatus_ = InitialDepthStatus::Ready;
        startupSeek_ = {};
    }

    if (localSuccessor) {
        ConverterRegistrationSnapshot snapshot{};
        if (registry_.Snapshot(localSuccessor, snapshot) &&
            snapshot.registration.encodedFormat == kAppleLinearPcm &&
            graphUnit_ && graphStarted_) {
            graphConverter_ = localSuccessor;
            graphRate_ = snapshot.registration.outputFormat.sampleRate;
            graphChannels_ = snapshot.registration.outputFormat.channels;
            graphSourceBits_ = snapshot.registration.sourceBitDepth;
            graphObservationId_ = snapshot.registration.observationId;
            TryBindGraphLocked();
        }
    }
    TryBindPendingGraphLocked();
    return S_OK;
}

void AudioCoreRuntime::RetireCompletedCaptureLocked(void* converter) noexcept {
    const auto successor = pendingGraphBind_;
    // After same-rate gapless playback the original binding can be two
    // items behind. Keep only the last observed identity for a separately
    // armed manual transition. It cannot certify natural EOF or format.
    SkippedOutput skipped{};
    const auto armed = transportSkipArmGeneration_.load(std::memory_order_acquire);
    if (armed && armed == coordinator_.MediaGeneration() && graphBound_ &&
        playbackStateAvailable_ && observedPlaybackPlaying_ && observedPlaybackItem_ &&
        !userPauseIntent_ && !seekFence_ && !DirectSelectionPending() &&
        coordinator_.Phase() == AudioCoreGatePhase::Active && !coordinator_.EndpointReleased() &&
        coordinator_.Sink().UsesAsio() && coordinator_.IsSourceMappingExact() &&
        !coordinator_.IsResampling() && coordinator_.DeliveredSourceFrames() &&
        ((!playbackItemConflict_ && observedPlaybackItem_ == boundPlaybackItem_) ||
         (streamingTailFrame_ && coordinator_.DeliveredSourceFrames() > streamingTailFrame_))) {
        skipped = {transportSkipArmEpoch_.load(std::memory_order_acquire),
                   observedPlaybackItem_, coordinator_.SourceFormat().sampleRate};
    }
    // Only a complete change of active output is eligible. A pause/reopen,
    // seek, abandoned selection or unattributed old sink proves no boundary.
    const auto previousRate = graphBound_ && observedPlaybackItem_ &&
        observedPlaybackItem_ == boundPlaybackItem_ && !playbackItemConflict_ &&
        playbackStateAvailable_ && observedPlaybackPlaying_ && !DirectSelectionPending() &&
        coordinator_.Phase() == AudioCoreGatePhase::Active && !coordinator_.EndpointReleased() &&
        coordinator_.Sink().UsesAsio() && coordinator_.IsSourceMappingExact() &&
        !coordinator_.IsResampling() && coordinator_.DeliveredSourceFrames()
        ? coordinator_.SourceFormat().sampleRate : 0u;
    RetireCaptureLocked(true, true);
    if (FAILED(coordinator_.ReleaseError())) return;
    if (armed && retiredOutputGeneration_ == armed) skippedOutput_ = skipped;
    if (retiredPlaybackItem_ && retiredOutputGeneration_) retiredSourceRate_ = previousRate;
    if (graphConverter_ == converter) graphConverter_ = nullptr;
    // Keep only the selected successor across a handoff retirement.
    // Unpaired skip, seek, rejection and UI Off use plain retirement.
    if (successor.converter && successor.converter != converter &&
        successor.unit == graphUnit_ && successor.converter == graphConverter_) {
        pendingGraphBind_ = successor;
    } else {
        ClearPendingCaptureLocked();
    }
}

void AudioCoreRuntime::TryBindPendingGraphLocked() noexcept {
    if (graphBound_ || !pendingGraphBind_.converter) return;
    const auto successor = pendingGraphBind_;
    ConverterRegistrationSnapshot snapshot{};
    if (UiEnabled() && successor.unit == graphUnit_ &&
        successor.converter == graphConverter_ &&
        registry_.Snapshot(successor.converter, snapshot) &&
        snapshot.registration.observationId == successor.observationId &&
        snapshot.registrationId == successor.registrationId) {
        if (snapshot.registration.sourceBitDepth == 0) return;
        if (callbacks_.tryAcquireProducer && !callbacks_.tryAcquireProducer(callbacks_.context)) return;
        struct Lease final {
            AudioCoreRuntime& runtime;
            ~Lease() {
                runtime.pendingProducerLeaseHeld_ = false;
                if (runtime.callbacks_.releaseProducer)
                    runtime.callbacks_.releaseProducer(runtime.callbacks_.context);
            }
        } lease{*this};
        pendingProducerLeaseHeld_ = true;
        // One attempt only. Missing precision is retried by its existing
        // observation callback; a rejected item must not fault every tick.
        TryBindGraphLocked();
    } else {
        pendingGraphBind_ = {};
        ClearPendingCaptureLocked();
    }
}

void AudioCoreRuntime::RetireCaptureLocked(bool keepGraph, bool keepPendingCapture,
                                          SeekQueueStats* seekQueue) noexcept {
    lateDepth_ = {};
    gaplessTail_ = {};
    earlyTail_ = {};
    skippedOutput_ = {};
    retiredSourceRate_ = 0;
    endpointRetry_ = {};
    handoffPollUntil_ = 0;
    resetWindow_ = 0;
    resetAttempts_ = 0;
    resumePrebufferPending_ = false;
    resumeProducerPending_ = false;
    resumeProducerFrames_ = 0;
    nativeStartedAfterUserPause_ = false;
    pendingGraphBind_ = {};
    if (!keepPendingCapture) ClearPendingCaptureLocked();
    graphPaused_ = false;
    graphControlPending_ = false;
    streamingProducerDrainPending_ = false;
    streamingProducerDrainConverter_ = nullptr;
    streamingEofCandidateConverter_.store(nullptr, std::memory_order_release);
    endOfStreamDrainPending_ = false;
    endOfStreamDrainConverter_ = nullptr;
    endOfStreamDrainUnit_ = nullptr;
    pendingLocalSuccessor_ = nullptr;
    pendingLocalRebindConverter_.store(nullptr, std::memory_order_release);
    const bool hasCapture = graphBound_ ||
        boundConverter_.load(std::memory_order_acquire) != nullptr ||
        coordinator_.Phase() != AudioCoreGatePhase::Off;
    if (hasCapture) {
        const bool active = coordinator_.Phase() == AudioCoreGatePhase::Active;
        const auto generation = boundMediaGeneration_.load(std::memory_order_acquire);
        retiredPlaybackItem_ = active && keepGraph && !seekFence_ && !userPauseIntent_
            ? boundPlaybackItem_ : 0;
        boundPlaybackItem_ = 0;
        activeItemReported_ = playbackItemConflict_ = false;
        coordinator_.SetSinkResumeBlocked(false);
        const auto converter = boundConverter_.exchange(nullptr, std::memory_order_acq_rel);
        ConverterRegistrationSnapshot retiring{};
        if (lyricResume_.source.packet && converter && userPauseIntent_)
            registry_.Snapshot(converter, retiring);
        if (converter) {
            tap_.Retire(converter);
            registry_.Unbind(converter);
        }
        while (callbackDepth_.load(std::memory_order_acquire) != 0) SwitchToThread();
        if (lyricResume_.source.packet) RetireLyricSourceLocked(retiring);
        if (pendingCaptureOwner_ && pendingCaptureOwner_->paused) {
            if (!lyricResume_.awaitingBind) {
                CancelPauseCaptureLocked();
            } else if (auto unread = coordinator_.TakePausedQueue()) {
                pendingCaptureOwner_->firstOffset = static_cast<std::uint32_t>(
                    endpointSourceBase_ - unread->RetiredFrames());
                pendingCaptureOwner_->unread = std::move(unread);
            }
        }
        // Both ends must be idle. Only the fenced, never-delivered source
        // queue can be measured here. Clear() below is separate from a failed
        // queue push and from the submitted-frame cursor used by the clock.
        if (seekQueue && coordinator_.Phase() == AudioCoreGatePhase::Capturing &&
            coordinator_.SinkState() == WasapiSinkState::Closed &&
            coordinator_.IsSourceMappingExact() && !coordinator_.DeliveredSourceFrames() &&
            SUCCEEDED(coordinator_.ProducerError()) && SUCCEEDED(coordinator_.ReleaseError())) {
            const auto source = coordinator_.Stats();
            const auto rate = coordinator_.SourceFormat().sampleRate;
            if (rate && !source.droppedFrames && !source.source.mappingFailures &&
                source.capturedFrames == coordinator_.PendingSourceFrames() &&
                source.capturedFrames == coordinator_.BufferedFrames()) {
                seekQueue->measured = true;
                seekQueue->sampleRate = rate;
                seekQueue->discardedFrames = source.capturedFrames;
            }
        }
        const auto release = coordinator_.Disable();
        retiredOutputGeneration_ = 0;
        if (FAILED(release)) {
            // Never report Off or start another owner after a failed close.
            // A new epoch invalidates any pending Active/Released events.
            keepGraph = false;
            uiEnabled_.store(false, std::memory_order_release);
            ClearPendingCaptureLocked();
            AdvanceEventEpochLocked();
            Emit(AudioCoreRuntimeEvent::Faulted, release);
        } else if (UiEnabled() && active && generation && endpointFaultEpoch_ != eventEpoch_) {
            // The next sample rate may bind before the next Playing notice.
            UpdateHandoffWindowLocked();
            retiredOutputGeneration_ = generation;
            Emit(AudioCoreRuntimeEvent::EndpointReleased, S_OK);
        }
        graphBound_ = false;
        boundMediaGeneration_.store(0, std::memory_order_release);
        nativePumpBufferedFrames_.store(0, std::memory_order_release);
        nativePumpSampleRate_.store(0, std::memory_order_release);
        requiredPrebufferFrames_ = 0;
        nextTelemetryTick_ = 0;
    }
    if (!keepGraph) {
        graphUnit_ = nullptr;
        graphConverter_ = nullptr;
        graphRate_ = 0;
        graphChannels_ = 0;
        graphSourceBits_ = 0;
        graphStarted_ = false;
    }
}

bool AudioCoreRuntime::BuildFormat(const ConverterRegistrationSnapshot& snapshot,
                                   PcmFormat& output) const noexcept {
    const auto sourceBits = snapshot.registration.sourceBitDepth;
    if (sourceBits == 0 || sourceBits > UINT16_MAX ||
        !IsSupportedSourceDepth(static_cast<std::uint16_t>(sourceBits))) return false;
    const auto candidates = ammod::audio::SelectBitPerfectFormatCandidates(
        sourceBits,
        snapshot.registration.encodedFormat == kAppleLinearPcm &&
            (snapshot.registration.appleFormatFlags & kAppleFormatFlagIsFloat) != 0);
    if (candidates.count == 0) return false;
    output = {snapshot.registration.outputFormat.sampleRate, 2,
              candidates.values[0].validBits, candidates.values[0].containerBits,
              PcmEncoding::SignedInteger, true, static_cast<std::uint16_t>(sourceBits)};
    return IsValidFormat(output);
}

std::uint32_t AudioCoreRuntime::NativePumpPeriodMs() const noexcept {
    constexpr std::uint32_t kNominalMs = 10;
    constexpr std::uint32_t kCatchUpMs = 9;
    constexpr std::uint32_t kBackOffMs = 11;

    const auto sampleRate = nativePumpSampleRate_.load(std::memory_order_acquire);
    const auto bufferedFrames = nativePumpBufferedFrames_.load(std::memory_order_acquire);
    if (!UiEnabled() || sampleRate < 8000 || sampleRate > 768000) return kNominalMs;

    // Keep a modest load-jitter reservoir without returning to the old 1+ s
    // pause-latency buffer. 300-500 ms gives the producer substantially more
    // scheduling headroom while the 9/10/11 ms loop still corrects clock drift.
    const std::uint64_t lowWaterFrames = NativePumpLowWaterFrames(sampleRate);
    const std::uint64_t highWaterFrames = sampleRate / 2u;
    if (bufferedFrames < lowWaterFrames) return kCatchUpMs;
    if (bufferedFrames > highWaterFrames) return kBackOffMs;
    return kNominalMs;
}

std::uint32_t AudioCoreRuntime::PeriodFrames(std::uint32_t sampleRate) const noexcept {
    if (!sampleRate) return 0;
    const auto period100ns =
        static_cast<std::uint64_t>(hardwareBufferMs_.load(std::memory_order_acquire)) * 10000u;
    const auto frames = (static_cast<std::uint64_t>(sampleRate) * period100ns +
                         kReferenceTimePerSecond / 2u) / kReferenceTimePerSecond;
    return static_cast<std::uint32_t>(std::max<std::uint64_t>(1u, frames));
}

} // namespace ammod::audio_v2
