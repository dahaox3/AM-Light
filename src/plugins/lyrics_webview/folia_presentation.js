// Injected in the head, before Folia imports its settings stores.
(function (saved, schema) {
  "use strict";
  const host = window.chrome?.webview;
  if (!host || window !== window.top) return;
  const display = "local-folia-display-2";
  const modes = schema[display].mode;
  const values = Object.create(null);
  function post(message) {
    try { host.postMessage(message); } catch { /* Controller closed. */ }
  }

  // The schema only admits bounded numbers, switches, colors and fixed choices.
  // Rebuild objects from the schema so free text, assets and extra keys never cross.
  function pick(rule, value) {
    if (rule === "bool") return typeof value === "boolean" ? value : undefined;
    if (rule === "color") return typeof value === "string" && /^#[0-9a-f]{6}$/i.test(value) ? value : undefined;
    if (Array.isArray(rule)) {
      if (Array.isArray(rule[0])) {
        const options = rule[0];
        if (!Array.isArray(value) || value.length > options.length || value.some(v => !options.includes(v))) return;
        return options.filter(v => value.includes(v));
      }
      if (rule.length === 2 && rule.every(Number.isFinite)) {
        return Number.isFinite(value) && value >= rule[0] && value <= rule[1] ? value : undefined;
      }
      return rule.includes(value) ? value : undefined;
    }
    if (!value || typeof value !== "object" || Array.isArray(value)) return;
    const clean = {};
    for (const key of Object.keys(rule)) {
      if (!Object.hasOwn(value, key)) continue;
      const field = pick(rule[key], value[key]);
      if (field !== undefined) clean[key] = field;
    }
    if (Object.keys(clean).length) return clean;
  }
  function accept(key, raw, notify) {
    if (!Object.hasOwn(schema, key) || typeof raw !== "string" || raw.length > 65536) return;
    let parsed;
    try { parsed = JSON.parse(raw); } catch { return; }
    const value = pick(schema[key], parsed);
    if (value === undefined || (key === display && !value.mode)) return;
    // Folia merges opts shallowly. A partial theme would replace the entire
    // built-in palette, leaving the renderer without its required colors.
    const theme = key === display && value.opts?.theme;
    if (theme) {
      if (!["backgroundColor", "primaryColor", "accentColor", "secondaryColor"].every(k => theme[k])) {
        delete value.opts.theme;
      } else {
        theme.animationIntensity ??= "normal";
        theme.fontStyle ??= "sans";
      }
    }
    const encoded = JSON.stringify(value);
    if (encoded === values[key]) return;
    values[key] = encoded;
    if (notify) post({cmd: "folia_preferences", values});
  }
  try {
    const storage = window.localStorage;
    for (const key of Object.keys(schema)) {
      accept(key, saved[key], false);
      if (values[key] !== undefined) storage.setItem(key, values[key]);
    }
    // Same-document storage events don't fire. Folia writes both its initial
    // defaults and subsequent React settings with setItem. The first paint and
    // the host's handwriting restore must never save defaults over a selection.
    let editing = false;
    const arm = event => {
      if (event.target.closest?.(".tools, [data-visualizer-style]")) editing = true;
    };
    for (const type of ["pointerdown", "click", "input", "change"]) {
      document.addEventListener(type, arm, true);
    }
    const write = Storage.prototype.setItem;
    Storage.prototype.setItem = function (key, value) {
      write.apply(this, arguments);
      if (this === storage && typeof key === "string" && Object.hasOwn(schema, key)) {
        accept(key, storage.getItem(key), editing);
      }
    };
    // A user can close the stage before React's persistence effect runs.
    // Capture the accepted mode after React handles the click, in that same task.
    document.addEventListener("click", event => {
      const mode = event.target.closest?.(".tools button[data-pick]:enabled")?.dataset.pick;
      if (event.defaultPrevented || !modes.includes(mode)) return;
      const prior = JSON.parse(values[display] || "{}");
      if ((prior.mode || "classic") !== mode) {
        accept(display, JSON.stringify({...prior, mode}), true);
      }
    });
  } catch { /* Storage may be unavailable. Presentation can still complete. */ }

  // Folia renders the same empty scene while waiting and after a final empty
  // result. Leave its backdrop, cover and title visible through both states.
  const emptyAttr = "data-am-lyrics-empty";
  const style = document.createElement("style");
  style.textContent = `html:not([${emptyAttr}]) main.scene .silence > :is(small, .tryDemo) {
    visibility: hidden !important;
    pointer-events: none !important;
  }`;
  document.head.append(style);

  function followLyrics() {
    // Match Folia's lyric key. Cover, album and duration updates alone need
    // not be followed by another lyrics packet.
    const root = document.documentElement;
    const text = value => typeof value === "string" ? value : "";
    let key;
    const offTrack = window.AMLyrics?.onTrack?.(track => {
      const next = text(track?.catalogId) ? "apple:" + track.catalogId
        : [track?.title, track?.artist].map(v => text(v).trim().toLowerCase()).join("\u0001");
      if (key !== next) root.removeAttribute(emptyAttr);
      key = next;
    });
    const offLyrics = window.AMLyrics?.onLyrics?.(doc => {
      root.toggleAttribute(emptyAttr, doc?.loading !== true && Array.isArray(doc?.lines) && !doc.lines.length);
    });
    // The first-paint observer stops at ready. Keep just the two subscriptions
    // for subsequent track changes, without polling or retaining scene nodes.
    window.addEventListener("pagehide", () => {
      offTrack?.();
      offLyrics?.();
    }, {once: true});
  }

  document.addEventListener("DOMContentLoaded", () => {
    followLyrics();
    let finished = false, candidate, frame, fallback, deadline, sawFrame = false;
    const canvasModes = new Set("lumiere sonnet pendolo tempera hanabi metaphor machi tune fume miro nebbia".split(" "));
    // Three mounts Diorama's foreground before its shaders finish linking.
    // Observe just its initialized context until the first successful draw.
    // No context creation, pixel readback or change to shared GL prototypes.
    let watching, drawn, detach;
    function diorama(canvas) {
      if (!canvas || canvas === drawn) return canvas;
      if (watching === canvas) return;
      detach?.();
      const gl = canvas.getContext("webgl2");
      if (!gl) return;
      const methods = ["drawArrays", "drawElements", "drawArraysInstanced", "drawElementsInstanced"];
      if (!Object.isExtensible(gl) || methods.some(key => Object.hasOwn(gl, key))) return canvas;
      watching = canvas;
      detach = () => {
        for (const key of methods) delete gl[key];
        watching = detach = null;
      };
      for (const key of methods) {
        const draw = gl[key];
        gl[key] = function () {
          const result = draw.apply(this, arguments);
          drawn = canvas;
          detach?.();
          queueMicrotask(inspect);
          return result;
        };
      }
    }
    function surface() {
      const main = document.querySelector("main.scene");
      const mode = main?.dataset.mode;
      if (!modes.includes(mode)) return;
      const silence = main.querySelector(".silence");
      if (silence) return document.documentElement.hasAttribute(emptyAttr) ? silence : undefined;
      const layer = main.querySelector('[data-visualizer-style="' + mode + '"]:not([inert])');
      if (!layer?.firstElementChild || layer.querySelector("[data-picture-wait],[data-picture-arriving]")) return;
      if (mode === "classic" && Number(main.dataset.active) >= 0) {
        return layer.querySelector(".origin-center.whitespace-nowrap > span.relative.z-10.block, .interlude i");
      }
      if (mode === "cadenza" && Number(main.dataset.active) >= 0) {
        return layer.querySelector(".pointer-events-none.select-none > *");
      }
      if (mode === "diorama") return diorama(layer.querySelector('canvas[data-engine^="three.js"]'));
      if (canvasModes.has(mode)) {
        const canvas = layer.querySelector('canvas[width][height]:not([width="0"],[height="0"])');
        if (canvas?.style.visibility !== "hidden") return canvas;
        observer.observe(canvas, {attributes: true, attributeFilter: ["style"]});
        return;
      }
      return layer;
    }
    function stop() {
      finished = true;
      detach?.();
      observer.disconnect();
      clearTimeout(deadline);
      clearTimeout(fallback);
      cancelAnimationFrame(frame);
      cancelAnimationFrame(probe);
      window.removeEventListener("pagehide", stop);
    }
    function ready() {
      if (finished) return;
      stop();
      post(document.documentElement.dataset.amFullscreen === "true"
        ? "am-folia-presentation-ready-full" : "am-folia-presentation-ready");
    }
    function confirm() {
      if (finished) return;
      if (surface() === candidate) return ready();
      clearTimeout(fallback);
      cancelAnimationFrame(frame);
      candidate = null;
      inspect();
    }
    function inspect() {
      if (finished || candidate) return;
      candidate = surface();
      if (!candidate) return;
      frame = requestAnimationFrame(() => { frame = requestAnimationFrame(confirm); });
      // An offscreen parent may suspend rAF. Still recheck that the same
      // surface is attached, and never leave the stage waiting on a shader.
      fallback = setTimeout(confirm, 120);
    }
    const observer = new MutationObserver(inspect);
    const probe = requestAnimationFrame(() => { sawFrame = true; });
    observer.observe(document.documentElement, {subtree: true, childList: true, attributes: true,
      attributeFilter: [emptyAttr, "data-mode", "data-active", "data-engine", "data-picture-wait", "data-picture-arriving", "width", "height", "inert"]});
    window.addEventListener("pagehide", stop, {once: true});
    deadline = setTimeout(() => {
      // Nebbia compiles its first shaders while explicitly reporting a
      // pending picture. Give it time if the controller actually gets frames.
      if (sawFrame && document.querySelector("[data-visualizer-style] [data-picture-arriving], [data-visualizer-style=machi], [data-visualizer-style=diorama]")) {
        deadline = setTimeout(ready, 3800);
      } else {
        ready();
      }
    }, 2200);
    inspect();
  }, {once: true});
})(__AM_FOLIA_PREFS__, __AM_FOLIA_SCHEMA__);
