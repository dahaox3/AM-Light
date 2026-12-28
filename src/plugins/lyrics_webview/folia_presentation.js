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
  }
  /* The canvas stays full-bleed. Move only the panel and subtitle, so
     entering fullscreen never remounts or scales the chosen visualizer. */
  html:not([data-am-fullscreen=true]) main.scene {
    --am-bar-clearance: calc(92px + var(--am-clipped-bottom, 0px));
  }
  html:not([data-am-fullscreen=true]) main.scene .panelAnchor {
    top: var(--am-control-top, 10px);
    right: var(--am-chip-right, 190px);
    width: max-content;
    pointer-events: none;
  }
  html:not([data-am-fullscreen=true]) main.scene .panelAnchor > * {
    pointer-events: auto;
  }
  html:not([data-am-fullscreen=true]) main.scene .panelAnchor .tools {
    position: absolute;
    top: calc(var(--am-control-size, 34px) + 10px);
    right: var(--am-tools-right, -180px);
    max-height: calc(100vh - var(--am-control-top, 10px) - var(--am-control-size, 34px) - 18px - var(--am-bar-clearance));
  }
  html:not([data-am-fullscreen=true]) main.scene .demoStrip {
    top: 60px;
    max-width: calc(100vw - 60px);
  }
  html:not([data-am-fullscreen=true]) main.scene .absolute.left-0.right-0.z-20.text-center[style*="bottom"] {
    bottom: var(--am-bar-clearance) !important;
  }
  /* The style picker is a real Folia button. Give it the same live optical
     surface as the native controls, without filtering the label or menu. */
  html main.scene .panelAnchor .chip, body > [data-am-folia-glass] {
    backdrop-filter: var(--am-optics, blur(1.2px) saturate(1.26) url("#am-glass-light"));
  }
  html main.scene .panelAnchor .chip {
    position: relative;
    box-sizing: border-box;
    height: var(--am-control-size, 34px);
    min-height: 0;
    padding: 0 calc(var(--am-control-size, 34px) * .38);
    gap: calc(var(--am-control-size, 34px) * .19);
    font-size: calc(var(--am-control-size, 34px) * .39);
    line-height: 1;
    font-weight: 500;
    white-space: nowrap;
    justify-content: center;
    border: 0;
    border-radius: 999px;
    color: #f6f6f8;
    text-shadow: 0 1px 2px #0003;
    background-color: rgb(21 22 29 / 12%);
    box-shadow: inset 0 .9px .65px #ffffff60, inset 0 -.8px .7px #ffffff40,
      inset 0 0 0 .6px #ffffff17, 0 0 0 .5px #0003, 0 2px 5px #0003;
  }
  html main.scene .panelAnchor .chip svg {
    width: calc(var(--am-control-size, 34px) * .47);
    height: calc(var(--am-control-size, 34px) * .47);
    filter: drop-shadow(0 1px 1px #0002);
  }
  html main.scene .panelAnchor .chip::after {
    content: "";
    position: absolute;
    pointer-events: none;
    inset: 0;
    border-radius: inherit;
    background: radial-gradient(ellipse 80% 150% at var(--am-x, 50%) var(--am-y, 25%), #ffffff29, transparent);
    opacity: 0;
    transition: opacity .18s ease;
  }
  html main.scene .panelAnchor .chip:is(:hover, [aria-expanded=true]) {
    background-color: rgb(21 22 29 / 7%);
  }
  html main.scene .panelAnchor .chip:is(:hover, [aria-expanded=true])::after { opacity: 1; }
  html main.scene .panelAnchor .chip:active { opacity: 1; background-color: #15161d30; }
  html[data-am-solid] main.scene .panelAnchor .chip,
  html[data-am-solid] main.scene .panelAnchor .chip:is(:hover, [aria-expanded=true], :active) {
    backdrop-filter: none;
    background: #292a30;
  }
  /* Native lenses own their tint, specular rim and pointer effects. */
  body > [data-am-folia-glass] {
    position: fixed;
    z-index: 2147483646;
    pointer-events: none;
  }
  html[data-am-fullscreen=true] body > [data-am-folia-glass] {
    display: none;
  }
  @media (max-width: 555px) {
    html:not([data-am-fullscreen=true]) main.scene .panelAnchor { top: 54px; right: 12px; }
    html:not([data-am-fullscreen=true]) main.scene .panelAnchor .tools {
      right: 0;
      max-height: calc(100vh - 112px - var(--am-bar-clearance));
    }
  }`;
  document.head.append(style);

  const svg = (tag, attrs = {}) => {
    const node = document.createElementNS("http://www.w3.org/2000/svg", tag);
    for (const [attr, value] of Object.entries(attrs)) node.setAttribute(attr, value);
    return node;
  };
  const defs = svg("svg", {"aria-hidden": true});
  defs.style.cssText = "position:fixed;width:0;height:0;pointer-events:none";
  const filter = id => svg("filter", {id, x:0, y:0, width:"100%", height:"100%",
    "color-interpolation-filters":"sRGB"});
  // A displacement texture stores the capsule's sampling coordinates, never
  // a screenshot. The compositor keeps sampling live art under moving glass.
  // Match the two inward bends and center magnification of liquid_glass_gpu.
  const lenses = new Map();
  const defaults = {
    player: {blur:1.6, refr:66, reach:.15, edge:.22, saturation:1.26},
    button: {blur:1.2, refr:56*34/62, reach:.145, edge:.24, saturation:1.26}
  };
  let optics = defaults;
  function warp(kind, w, h, {refr, reach, edge}) {
    if (!(w >= h && h > 1 && (refr > 0 || reach > 0))) return "";
    const id = "am-glass-warp-" + kind;
    const dpr = Math.min(2.5, window.devicePixelRatio || 1);
    const width = Math.min(2048, Math.ceil(w * dpr)), height = Math.min(192, Math.ceil(h * dpr));
    const key = [width, height, refr.toFixed(5), reach.toFixed(5), edge.toFixed(5)].join("/");
    const existing = lenses.get(kind);
    if (existing?.key === key) return "url(#" + id + ")";
    const canvas = document.createElement("canvas");
    canvas.width = width;
    canvas.height = height;
    const ctx = canvas.getContext("2d", {alpha:false});
    if (!ctx) return "";
    const image = ctx.createImageData(width, height);
    const r = h / 2, cap = w / 2 - r, radius = Math.min(r, 40);
    const shallow = Math.max(12, radius * .52);
    const capture = Math.max(7, radius * edge);
    const depth = Math.max(12, radius * .62);
    const amplitude = 2 * (refr * .32 + radius * 2 * reach * 1.24);
    // The straight section shares a normal and a depth all the way across.
    // Evaluate the expensive power curves only on the two round ends.
    for (let j = 0; j < height; ++j) {
      const y = (j + .5) * h / height - r;
      let bend, zoom;
      for (let i = 0; i < width; ++i) {
        const x = (i + .5) * w / width - w / 2;
        const nx = x - Math.max(-cap, Math.min(cap, x));
        if (nx || !i || x < -cap + w / width) {
          const len = Math.sqrt(nx * nx + y * y);
          const t = Math.max(0, r - len);
          const u = Math.max(0, Math.min(1, (t / depth - .16) / .76));
          zoom = refr * .028 * u * u * (3 - 2 * u);
          bend = (refr * .32 * Math.max(0, 1 - t / shallow) ** 2.2 +
            radius * 2 * reach * 1.24 * Math.max(0, 1 - t / capture) ** 1.64) / (len || 1);
        }
        const p = (j * width + i) * 4;
        image.data[p] = 127.5 - (nx * bend + x * zoom * 2 / w) * 255 / amplitude;
        image.data[p + 1] = 127.5 - (y * bend + y * zoom / r) * 255 / amplitude;
        image.data[p + 3] = 255;
      }
    }
    ctx.putImageData(image, 0, 0);
    const lens = filter(id);
    // Absolute feImage dimensions matter: percentages resolve to zero inside
    // an invisible SVG in WebView2, shifting the whole bar by half the scale.
    lens.append(svg("feImage", {href:canvas.toDataURL(), x:0, y:0, width:w, height:h,
      preserveAspectRatio:"none", result:"map"}), svg("feDisplacementMap", {
      in:"SourceGraphic", in2:"map", xChannelSelector:"R", yChannelSelector:"G", scale:amplitude}));
    if (existing) existing.lens.replaceWith(lens);
    else defs.append(lens);
    lenses.set(kind, {key, lens});
    return "url(#" + id + ")";
  }
  function setLens(node, kind, w, h) {
    const o = kind === "player" ? optics.player : optics.button;
    const distortion = warp(kind, w, h, o);
    const value = "blur(" + o.blur + "px) " + distortion + " saturate(" +
      o.saturation + ') url("#am-glass-light")';
    if (node.style.getPropertyValue("--am-optics") !== value)
      node.style.setProperty("--am-optics", value);
  }
  let picker;
  const observePicker = new ResizeObserver(entries => {
    for (const {target, borderBoxSize:[box]} of entries) {
      if (target === picker) setLens(target, "picker", box.inlineSize, box.blockSize);
    }
  });
  function syncPicker() {
    const chip = document.querySelector("main.scene .panelAnchor .chip");
    if (chip !== picker) {
      observePicker.disconnect();
      picker = chip;
      if (chip) observePicker.observe(chip);
    }
    if (chip) {
      const box = chip.getBoundingClientRect();
      setLens(chip, "picker", box.width, box.height);
    }
  }
  document.addEventListener("DOMContentLoaded", () => {
    // Match the dark player shader: dim bright regions in proportion to
    // luminance. A saturated red cover shouldn't become a flat brown veil.
    const light = filter("am-glass-light");
    const dim = svg("feComponentTransfer", {result:"shade"});
    dim.append(svg("feFuncA", {type:"table", tableValues:
      "0 0 0 0 0 0 0 0 0 .001 .031 .091 .157 .214 .24 .24 .24"}));
    light.append(svg("feColorMatrix", {type:"matrix",
      values:"0 0 0 0 .063  0 0 0 0 .071  0 0 0 0 .094  .2126 .7152 .0722 0 0"}),
      dim, svg("feComposite", {in:"shade", in2:"SourceGraphic", operator:"over"}));
    defs.append(light);
    document.body.append(defs);
    syncPicker();
  }, {once:true});
  document.addEventListener("pointerover", e => {
    const chip = e.target.closest?.(".panelAnchor .chip");
    if (!chip || (e.relatedTarget instanceof Node && chip.contains(e.relatedTarget))) return;
    const follow = p => {
      const box = chip.getBoundingClientRect();
      chip.style.setProperty("--am-x", p.clientX - box.left + "px");
      chip.style.setProperty("--am-y", p.clientY - box.top + "px");
    };
    follow(e);
    chip.addEventListener("pointermove", follow);
    chip.addEventListener("pointerleave", () => chip.removeEventListener("pointermove", follow), {once: true});
  }, {passive: true});

  const syncWorkArea = () => {
    const clipped = Math.max(0, Math.min(76, window.innerHeight - screen.availHeight));
    document.documentElement.style.setProperty("--am-clipped-bottom", clipped + "px");
  };
  syncWorkArea();
  window.addEventListener("resize", syncWorkArea);

  // These siblings sit outside React's scene. Coordinates are physical
  // WebView client pixels, so use the actual page DPR, including zoom.
  const filters = [];
  let glassRects = [], glassGeneration = 0;
  function syncGlass() {
    const ratio = window.devicePixelRatio || 1;
    // Derive the picker position from the four right-hand window buttons.
    // Keep the last measurements while they fade out or menus take focus.
    const buttons = glassRects.filter(([x,, w, h]) => w === h && x > innerWidth * ratio / 2);
    if (buttons.length === 4) {
      const [x, y,, h] = buttons.reduce((a, b) => a[0] < b[0] ? a : b);
      const end = Math.max(...buttons.map(([left,, w]) => left + w));
      const root = document.documentElement.style;
      root.setProperty("--am-control-top", y / ratio + "px");
      root.setProperty("--am-control-size", h / ratio + "px");
      // innerWidth is rounded to a CSS pixel. Resolve against the fractional
      // containing block to keep the 14 DIP section gap at noninteger DPI.
      const right = (x - 14 * h / 34) / ratio;
      root.setProperty("--am-chip-right", "calc(100% - " + right + "px)");
      root.setProperty("--am-tools-right", right - end / ratio + "px");
    }
    while (filters.length > glassRects.length) filters.pop().remove();
    glassRects.forEach(([x, y, width, height, radius], i) => {
      let node = filters[i];
      if (!node) {
        node = document.createElement("div");
        node.setAttribute("aria-hidden", "true");
        filters.push(node);
        document.body.append(node);
      }
      node.dataset.amFoliaGlass = width > height * 2 ? "player" : "button";
      setLens(node, node.dataset.amFoliaGlass, width / ratio, height / ratio);
      Object.assign(node.style, {
        left: x / ratio + "px", top: y / ratio + "px",
        width: width / ratio + "px", height: height / ratio + "px",
        borderRadius: radius / ratio + "px"
      });
    });
  }
  function clearGlass() {
    glassRects = [];
    syncGlass();
  }
  window.addEventListener("resize", syncGlass);
  window.addEventListener("pagehide", clearGlass, {once: true});
  host.addEventListener("message", ({data}) => {
    if (data?.type === "am-fullscreen" && data.value === true) {
      clearGlass();
    } else if (data?.type === "am-folia-park" || data?.type === "am-folia-wake") {
      if (!Number.isSafeInteger(data.generation) || data.generation <= glassGeneration) return;
      glassGeneration = data.generation;
      clearGlass();
    } else if (data?.type === "am-folia-glass" && data.generation === glassGeneration &&
               !(glassGeneration & 1) && document.body && Array.isArray(data.rects) &&
               document.documentElement.dataset.amFullscreen !== "true") {
      const next = data.optics?.button && data.optics?.player ? data.optics : defaults;
      const changed = !picker?.isConnected || next.solid !== optics.solid ||
        Object.keys(defaults.button).some(k => Math.abs(next.button[k] - optics.button[k]) > 1e-5);
      optics = next;
      if (changed) {
        document.documentElement.toggleAttribute("data-am-solid", !!optics.solid);
        syncPicker();
      }
      glassRects = data.rects.slice(0, 6).filter(r => Array.isArray(r) && r.length === 5 &&
        r.every(Number.isFinite) && r[2] > 0 && r[3] > 0 && r[4] >= 0);
      syncGlass();
    }
  });

  function followLyrics(mark) {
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
      mark(track, 1);
    });
    const offLyrics = window.AMLyrics?.onLyrics?.(doc => {
      root.toggleAttribute(emptyAttr, doc?.loading !== true && Array.isArray(doc?.lines) && !doc.lines.length);
      mark(doc, 2);
    });
    const offClock = window.AMLyrics?.onClock?.(c => mark(c, 4));
    // The first-paint observer stops at ready. Subsequent opens use these
    // three bridge subscriptions, without polling for changes.
    window.addEventListener("pagehide", () => {
      offTrack?.();
      offLyrics?.();
      offClock?.();
    }, {once: true});
  }

  document.addEventListener("DOMContentLoaded", () => {
    let finished = true, candidate, frame, fallback, deadline, probe, sawFrame = false;
    let generation = 0, received = 0, parked = 0, title = "", hasLines = false;
    let priming = false, warmLayer;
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
      if (silence) {
        if (hasLines) return;
        if (title && silence.querySelector("h1")?.textContent !== title) return;
        if (document.documentElement.hasAttribute(emptyAttr)) return silence;
        const image = silence.querySelector("img");
        if (title && image?.complete && image.naturalWidth > 0) return silence;
        return;
      }
      if (generation && !hasLines) return;
      const layer = main.querySelector('[data-visualizer-style="' + mode + '"]:not([inert])');
      if (priming && layer?.firstElementChild) {
        warmLayer = layer;
        return layer;
      }
      if (warmLayer === layer && warmLayer?.isConnected && (title || layer.textContent.includes("\u200b"))) return;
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
      candidate = watching = drawn = null;
    }
    function ready() {
      if (finished || priming) return;
      // A deadline may relax the shader wait, never the replacement of the
      // hidden priming scene or the arrival of the new document.
      if (generation && (!candidate || warmLayer?.isConnected)) {
        const main = document.querySelector("main.scene");
        if (warmLayer?.isConnected && (title || warmLayer.textContent.includes("\u200b"))) return;
        if (hasLines) {
          if (!main?.querySelector("[data-visualizer-style]:not([inert]), .recovery")) return;
        } else {
          const silence = main?.querySelector(".silence");
          if (!silence || (title && silence.querySelector("h1")?.textContent !== title)) return;
        }
      }
      stop();
      warmLayer = null;
      const full = document.documentElement.dataset.amFullscreen === "true";
      if (generation) post({amFolia:"frame", generation, full});
      else post(full ? "am-folia-presentation-ready-full" : "am-folia-presentation-ready");
    }
    function confirm() {
      if (finished) return;
      if (surface() === candidate) {
        if (!priming) return ready();
        stop();
        post({amFolia:"primed", generation:1});
        return;
      }
      clearTimeout(fallback);
      cancelAnimationFrame(frame);
      candidate = null;
      inspect();
    }
    function waitForPaint(frames) {
      frame = requestAnimationFrame(() => {
        if (frames > 1) waitForPaint(frames - 1);
        else confirm();
      });
    }
    function inspect() {
      if (finished || candidate) return;
      candidate = surface();
      if (!candidate) return;
      // Mounting the synthetic layer starts lazy shader and font work. Let
      // it draw behind the hidden HWND. A real wake cancels this immediately.
      waitForPaint(priming ? 3 : 2);
      // An offscreen parent may suspend rAF. Still recheck that the same
      // surface is attached, and never leave the stage waiting on a shader.
      fallback = setTimeout(confirm, priming ? 600 : 120);
    }
    const observer = new MutationObserver(inspect);
    function start() {
      stop();
      finished = sawFrame = false;
      probe = requestAnimationFrame(() => { sawFrame = true; });
      observer.observe(document.documentElement, {subtree: true, childList: true, attributes: true,
        attributeFilter: [emptyAttr, "data-mode", "data-active", "data-engine", "data-picture-wait", "data-picture-arriving", "width", "height", "inert"]});
      deadline = setTimeout(() => {
        // Nebbia compiles its first shaders while explicitly reporting a pending picture.
        if (sawFrame && document.querySelector("[data-visualizer-style] [data-picture-arriving], [data-visualizer-style=machi], [data-visualizer-style=diorama]")) {
          deadline = setTimeout(ready, 3800);
        } else {
          ready();
        }
      }, 2200);
      inspect();
    }
    // The three watch channels can coalesce or reconnect in any order. A
    // cached snapshot from the previous open cannot unlock this presentation.
    function mark(packet, bit) {
      const id = packet?.foliaWake || 0;
      if (id < generation || (parked && id < parked)) return;
      if (bit === 1) title = packet?.title || "";
      if (bit === 2) {
        priming = packet?.foliaPrime === true;
        hasLines = !!packet?.lines?.length;
      }
      if (!id) return;
      if (id > generation) {
        stop();
        priming = false;
        generation = id;
        received = parked = 0;
      }
      if (received === 7) return;
      received |= bit;
      if (received === 7) start();
    }
    function hidden() {
      if (!parked || !document.hidden) return;
      const id = parked;
      // Complete this visibilitychange first. Folia releases stroke jobs in
      // its own listener, and pagehide would permanently disconnect its clock.
      const channel = new MessageChannel();
      channel.port1.onmessage = () => {
        channel.port1.close();
        channel.port2.close();
        if (parked !== id || !document.hidden) return;
        post({amFolia:document.querySelector(".demoStrip") ? "discard" : "hidden", generation:id});
      };
      channel.port2.postMessage(null);
    }
    host.addEventListener("message", ({data}) => {
      if (data?.type === "am-folia-park" && data.generation > generation) {
        stop();
        parked = data.generation;
        hidden();
      } else if (data?.type === "am-fullscreen" && data.confirm === true &&
                 generation && !parked && received === 7) {
        start();
      }
    });
    window.addEventListener("load", event => {
      if (!finished && event.target?.matches?.(".silence img")) inspect();
    }, true);
    window.addEventListener("pagehide", stop, {once: true});
    document.addEventListener("visibilitychange", hidden);
    followLyrics(mark);
    if (!generation) start();
  }, {once: true});
})(__AM_FOLIA_PREFS__, __AM_FOLIA_SCHEMA__);
