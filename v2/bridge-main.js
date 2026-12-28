(function () {
  "use strict";

  function readToken() {
    try {
      var p = new URLSearchParams(window.location.search || "");
      var t = p.get("token");
      if (t) return t;
    } catch (_) {}
    try {
      var cs = document.currentScript;
      if (cs && cs.src) {
        var u = new URL(cs.src, window.location.href);
        var st = u.searchParams.get("token");
        if (st) return st;
      }
    } catch (_) {}
    return "";
  }

  var existing = window.AMLyrics;
  if (existing && existing.__initialized) {
    var lateToken = readToken();
    if (lateToken && !existing.__token) {
      existing.__attachToken(lateToken);
    }
    return;
  }

  // The initial HTML already carries this state before plugin styles run.
  // Ask again at DOM readiness to cover a native toggle during navigation.
  var nativeView = window.chrome && window.chrome.webview;
  if (nativeView && typeof nativeView.addEventListener === "function" &&
      typeof nativeView.postMessage === "function" && window === window.top) {
    function syncFullscreen() {
      nativeView.postMessage("am-fullscreen-ready");
      // Navigation acceptance is earlier than layout. Let the browser present a
      // frame first. A hidden parent HWND can suspend rAF, so keep a DOM-ready
      // fallback to avoid a circular wait for visibility.
      var sent = false;
      function ready() {
        if (sent) return;
        sent = true;
        nativeView.postMessage("am-stage-ready");
      }
      if (typeof window.requestAnimationFrame === "function") {
        window.requestAnimationFrame(function () { window.requestAnimationFrame(ready); });
      }
      window.setTimeout(ready, 160);
    }
    nativeView.addEventListener("message", function (event) {
      var msg = event.data;
      if (msg && msg.type === "am-fullscreen" && typeof msg.value === "boolean" &&
          document.documentElement) {
        document.documentElement.dataset.amFullscreen = String(msg.value);
        if (msg.confirm === true) {
          var confirmed = false;
          function confirmScene() {
            if (confirmed) return;
            confirmed = true;
            nativeView.postMessage(document.documentElement.dataset.amFullscreen === "true"
              ? "am-folia-presentation-ready-full" : "am-folia-presentation-ready");
          }
          window.requestAnimationFrame(function () { window.requestAnimationFrame(confirmScene); });
          window.setTimeout(confirmScene, 120);
        }
      }
    });
    if (document.readyState === "loading") {
      document.addEventListener("DOMContentLoaded", syncFullscreen, { once: true });
    } else {
      syncFullscreen();
    }
    function exitFullscreen(event) {
      if (!document.documentElement || document.documentElement.dataset.amFullscreen !== "true" ||
          event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
      if (event.type === "keydown") {
        if (event.key !== "Escape" && event.key !== "F11") return;
      } else if (event.button !== 0) return;
      event.preventDefault();
      event.stopImmediatePropagation();
      if (!event.repeat) nativeView.postMessage("am-exit-fullscreen");
    }
    window.addEventListener("keydown", exitFullscreen, true);
    window.addEventListener("dblclick", exitFullscreen, true);
  }

  var listeners = {
    clock: new Set(),
    lyrics: new Set(),
    track: new Set(),
    theme: new Set(),
    audio: new Set()
  };

  var state = {
    clock: {
      anchorPosMs: 0,
      anchorUnixMs: Date.now(),
      playing: false,
      paused: true,
      acousticLatencyMs: 0,
      durationMs: 0,
      playbackRate: 1
    },
    lyrics: null,
    track: null,
    theme: null,
    audio: null
  };

  var audioSpectrum = new Float32Array(32);
  var audioWaveform = new Float32Array(14);
  var audioFrameObj = {
    version: 1,
    flags: 0,
    seq: 0,
    positionMs: 0,
    durationMs: 0,
    bpm: 0,
    beat: 0,
    kiai: 0,
    rms: 0,
    peakL: 0,
    peakR: 0,
    spectrum: audioSpectrum,
    waveform: audioWaveform
  };

  var token = readToken();
  var ws = null;
  var reconnectTimer = null;
  var reconnectDelay = 250;
  var closedByPage = false;

  function emit(kind, payload) {
    listeners[kind].forEach(function (fn) {
      try {
        fn(payload);
      } catch (err) {
        if (typeof console !== "undefined" && console.error) {
          console.error("[AMLyrics]", kind, err);
        }
      }
    });
  }

  function parseBinaryAudio(buffer) {
    if (!(buffer instanceof ArrayBuffer) || buffer.byteLength < 256) return null;
    var dv = new DataView(buffer);
    if (
      dv.getUint8(0) !== 0x41 ||
      dv.getUint8(1) !== 0x4d ||
      dv.getUint8(2) !== 0x4c ||
      dv.getUint8(3) !== 0x4b
    ) {
      return null;
    }
    audioFrameObj.version = dv.getUint16(4, true);
    audioFrameObj.flags = dv.getUint16(6, true);
    var lo = dv.getUint32(8, true);
    var hi = dv.getUint32(12, true);
    audioFrameObj.seq = hi * 4294967296 + lo;
    audioFrameObj.positionMs = dv.getFloat64(16, true);
    audioFrameObj.durationMs = dv.getFloat64(24, true);
    // AMT1. Legacy frames leave these bytes zero.
    var stamped = dv.getUint32(64, true) === 0x31544d41;
    audioFrameObj.sampleUnixMs = stamped ? dv.getFloat64(56, true) : 0;
    audioFrameObj.seekSerial = stamped ? dv.getUint32(68, true) : 0;
    audioFrameObj.bpm = dv.getFloat32(32, true);
    audioFrameObj.beat = dv.getFloat32(36, true);
    audioFrameObj.kiai = dv.getFloat32(40, true);
    audioFrameObj.rms = dv.getFloat32(44, true);
    audioFrameObj.peakL = dv.getFloat32(48, true);
    audioFrameObj.peakR = dv.getFloat32(52, true);
    for (var i = 0; i < 32; i++) {
      audioSpectrum[i] = dv.getFloat32(72 + i * 4, true);
    }
    for (var j = 0; j < 14; j++) {
      audioWaveform[j] = dv.getFloat32(200 + j * 4, true);
    }
    return audioFrameObj;
  }

  var foliaGeneration = 0;
  // Chromium may sever a socket on TrySuspend. A deliberate park has its
  // own wake signal and should never pay a network-failure backoff.
  if (nativeView && typeof nativeView.addEventListener === "function" && window === window.top) {
    nativeView.addEventListener("message", function (event) {
      var m = event.data;
      if (!m || (m.type !== "am-folia-park" && m.type !== "am-folia-wake") ||
          !Number.isSafeInteger(m.generation) || m.generation <= foliaGeneration) return;
      foliaGeneration = m.generation;
      window.clearTimeout(reconnectTimer);
      reconnectTimer = null;
      reconnectDelay = 250;
      if (m.type === "am-folia-park") {
        var old = ws;
        ws = null;
        if (old) {
          old.onopen = old.onmessage = old.onerror = old.onclose = null;
          try { old.close(); } catch (_) {}
        }
      } else {
        connect();
      }
    });
  }

  function scheduleReconnect() {
    if (closedByPage || foliaGeneration % 2 || !token || reconnectTimer !== null) return;
    reconnectTimer = window.setTimeout(function () {
      reconnectTimer = null;
      connect();
    }, reconnectDelay);
    reconnectDelay = Math.min(reconnectDelay * 2, 2000);
  }

  function connect() {
    if (closedByPage || foliaGeneration % 2 || !token || !window.location.host) return;
    if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) {
      return;
    }
    var proto = window.location.protocol === "https:" ? "wss:" : "ws:";
    var url = proto + "//" + window.location.host + "/ws?token=" + encodeURIComponent(token);
    try {
      ws = new WebSocket(url);
    } catch (_) {
      scheduleReconnect();
      return;
    }
    ws.binaryType = "arraybuffer";
    ws.onopen = function () {
      reconnectDelay = 250;
    };
    ws.onmessage = function (ev) {
      if (ev.data instanceof ArrayBuffer) {
        var frame = parseBinaryAudio(ev.data);
        if (frame) {
          state.audio = frame;
          emit("audio", frame);
        }
        return;
      }
      if (typeof ev.data !== "string") return;
      var msg;
      try {
        msg = JSON.parse(ev.data);
      } catch (_) {
        return;
      }
      if (!msg || typeof msg.type !== "string") return;
      if (msg.type === "clock") {
        state.clock = msg;
        emit("clock", msg);
      } else if (msg.type === "lyrics") {
        state.lyrics = msg;
        emit("lyrics", msg);
      } else if (msg.type === "track") {
        state.track = msg;
        emit("track", msg);
      } else if (msg.type === "theme") {
        state.theme = msg;
        emit("theme", msg);
      }
    };
    ws.onclose = function () {
      ws = null;
      scheduleReconnect();
    };
    ws.onerror = function () {
      if (ws) {
        try { ws.close(); } catch (_) {}
      }
    };
  }

  function sendCommand(payload) {
    if (ws && ws.readyState === WebSocket.OPEN) {
      try {
        ws.send(JSON.stringify(payload));
        return true;
      } catch (_) {}
    }
    if (window.chrome && window.chrome.webview && typeof window.chrome.webview.postMessage === "function") {
      try {
        window.chrome.webview.postMessage(payload);
        return true;
      } catch (_) {}
    }
    return false;
  }

  function subscribe(kind, fn) {
    if (typeof fn !== "function") return function () {};
    listeners[kind].add(fn);
    if (state[kind] !== null) {
      try { fn(state[kind]); } catch (_) {}
    }
    return function () {
      listeners[kind].delete(fn);
    };
  }

  function nowMs() {
    var c = state.clock;
    if (!c) return 0;
    var anchor = Number.isFinite(c.anchorPosMs) && c.anchorPosMs > 0 ? c.anchorPosMs : 0;
    var dur = Number.isFinite(c.durationMs) && c.durationMs > 0 ? c.durationMs : 0;
    var pos;
    if (!c.playing || c.paused) {
      pos = anchor;
    } else {
      var elapsed = Number.isFinite(c.anchorUnixMs) ? Math.max(0, Date.now() - c.anchorUnixMs) : 0;
      var rate = Number.isFinite(c.playbackRate) && c.playbackRate > 0 ? c.playbackRate : 1;
      var latency = Number.isFinite(c.acousticLatencyMs) ? c.acousticLatencyMs : 0;
      pos = Math.max(0, anchor + elapsed * rate - latency);
    }
    return dur > 0 ? Math.min(pos, dur) : pos;
  }

  window.addEventListener("pagehide", function () {
    closedByPage = true;
    if (reconnectTimer !== null) {
      window.clearTimeout(reconnectTimer);
      reconnectTimer = null;
    }
    if (ws) {
      try { ws.close(); } catch (_) {}
      ws = null;
    }
  });

  var api = {
    __initialized: true,
    __token: token,
    __attachToken: function (nextToken) {
      token = nextToken || "";
      api.__token = token;
      connect();
    },
    assetUrl: function (relPath) {
      var clean = String(relPath || "").replace(/^\/+/, "");
      var sep = clean.indexOf("?") === -1 ? "?" : "&";
      return "/" + clean + sep + "token=" + encodeURIComponent(token);
    },
    onClock: function (fn) { return subscribe("clock", fn); },
    onLyrics: function (fn) { return subscribe("lyrics", fn); },
    onTrack: function (fn) { return subscribe("track", fn); },
    onTheme: function (fn) { return subscribe("theme", fn); },
    onAudioFrame: function (fn) { return subscribe("audio", fn); },
    nowMs: nowMs,
    play: function () { return sendCommand({ cmd: "play" }); },
    pause: function () { return sendCommand({ cmd: "pause" }); },
    togglePlay: function () { return sendCommand({ cmd: "toggle_play" }); },
    next: function () { return sendCommand({ cmd: "next" }); },
    prev: function () { return sendCommand({ cmd: "prev" }); },
    seek: function (ms) {
      var n = Number(ms);
      if (!Number.isFinite(n) || n < 0) return false;
      return sendCommand({ cmd: "seek", ms: n });
    }
  };

  window.AMLyrics = api;
  connect();
})();
