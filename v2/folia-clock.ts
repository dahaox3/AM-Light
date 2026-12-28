// Transport only. Folia owns extrapolation, backward holds, duration clamping
// and the stalled-sample limit. The host has already applied ASIO latency.
import { createExternalClock } from '@folia/services/onlineMusic/externalClock';
import { MAX_EXTRAPOLATION_SEC } from '@folia/services/hifi/hifiClock';
import { lyricKey } from './adapter.mjs';

type Snapshot = {
  type: string; anchorPosMs: number; anchorUnixMs: number;
  playing: boolean; paused: boolean; durationMs: number;
  playbackRate?: number; seekSerial?: number;
};
type AudioFrame = {
  positionMs: number; flags: number; durationMs?: number;
  sampleUnixMs?: number; seekSerial?: number;
};

export class FoliaTransport {
  private external = createExternalClock();
  private key: string | null = null;
  private stamp = -Infinity;
  private wallOrigin = NaN;
  private rate = 1;
  private lastMessage = -Infinity;
  beforeTrack: {c: Snapshot; t: number; wall: number} | null = null;
  duration = 0;
  playing = false;
  have = false;
  seekSerial = 0;

  reset() {
    this.external = createExternalClock();
    this.key = this.beforeTrack = null;
    this.stamp = -Infinity;
    this.wallOrigin = NaN;
    this.rate = 1;
    this.lastMessage = -Infinity;
    this.duration = this.seekSerial = 0;
    this.playing = this.have = false;
  }

  track(tr: {durationMs?: number}, t: number) {
    const key = lyricKey(tr), previous = this.beforeTrack;
    const changed = key !== this.key;
    if (changed && this.key !== null) {
      this.reset();
      // The WebSocket sends a cached clock just before the track snapshot.
      if (previous && t >= previous.t && t - previous.t < 65 &&
          previous.c.durationMs === tr?.durationMs) {
        this.clock(previous.c, previous.t, previous.wall);
      }
    }
    this.key = key;
    this.beforeTrack = null;
    return changed;
  }

  // Stop animating the spectrum when the bridge disconnects. This never
  // affects the read-head, which Folia itself caps at the last tick + 1s.
  hasSignal(nowMs: number) {
    return this.playing && nowMs - this.lastMessage <= MAX_EXTRAPOLATION_SEC * 1000;
  }

  // Non-unit playback speed is a conversion between media and elapsed seconds.
  read(nowMs: number) {
    return this.external.read(nowMs) * this.rate;
  }

  clock(c: Snapshot, t: number, wall: number) {
    if (c?.type !== 'clock' || !Number.isFinite(c.anchorUnixMs)) return;
    const rate = Number.isFinite(c.playbackRate) && c.playbackRate! > 0 ? c.playbackRate! : 1;
    if (this.receive(c.anchorPosMs, !!c.playing && !c.paused, c.durationMs,
                     t, wall, c.anchorUnixMs, c.seekSerial, rate)) {
      this.beforeTrack = {c, t, wall};
    }
  }

  frame(f: AudioFrame, t: number, wall = Date.now()) {
    if (!f || !Number.isFinite(f.flags)) return;
    const stamp = f.sampleUnixMs || undefined;
    if (f.seekSerial && !stamp) return;
    // Never allow a queued spectrum packet to restart paused transport.
    // JSON snapshots are the durable state and are not subject to this TTL.
    if (stamp && (f.flags & 1) && wall - stamp > 360) return;
    if (this.receive(f.positionMs, !!(f.flags & 1), f.durationMs, t, wall,
                     stamp, f.seekSerial ?? 0, this.rate)) this.beforeTrack = null;
  }

  private receive(ms: number, active: boolean, duration: number | undefined,
                  nowMs: number, wall: number, stamp: number | undefined,
                  serial: number | undefined, rate: number) {
    if (![ms, nowMs, wall].every(Number.isFinite) || ms < 0) return false;
    // The JSON and AMT1 watches can arrive in either order or skip updates.
    // Compare message stamps and explicit transport epochs, never playhead deltas.
    const id = serial ?? this.seekSerial;
    if (!Number.isInteger(id) || id < 0 || id > 0xffffffff) return false;
    const seek = id !== this.seekSerial;
    if (seek && this.seekSerial && (!id || ((id - this.seekSerial) >>> 0) >= 0x80000000)) return false;
    let ageSec = 0;
    if (stamp !== undefined) {
      const origin = wall - nowMs;
      if (Math.abs(origin - this.wallOrigin) > 1000) this.stamp = -Infinity;
      this.wallOrigin = origin;
      const age = wall - stamp;
      if (!Number.isFinite(stamp) || stamp < this.stamp || age < -32 || (seek && age > 360)) return false;
      this.stamp = stamp;
      // Folia externalPlayback.syncClock compensates only delivery age.
      if (active) ageSec = Math.min(Math.max(0, age / 1000), MAX_EXTRAPOLATION_SEC);
    }
    if (duration && Number.isFinite(duration) && duration > 0) this.duration = duration;
    const samplePositionSec = ms / (1000 * rate);
    this.external.sync({
      samplePositionSec, positionSec: samplePositionSec + ageSec,
      paused: !active, durationSec: this.duration ? this.duration / (1000 * rate) : null,
      // Legacy unstamped frames have no seek marker. In that protocol an
      // explicit paused position has to be treated as a paused seek.
      nowMs, holdBackward: this.have && !seek && rate === this.rate &&
        (active || (stamp !== undefined && (this.playing || id !== 0))),
    });
    this.lastMessage = nowMs;
    this.seekSerial = id;
    this.rate = rate;
    this.playing = active;
    this.have = true;
    return true;
  }
}
