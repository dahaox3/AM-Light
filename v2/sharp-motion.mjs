// Classic and Partita apply two independent blurs on entrance. The line
// filter affects every child, even when the body has finished animating.
// Keep the separate halo, reveal timing, springs, masks and exit filters.
function replaceOnce(source, needle, replacement) {
  const i = source.indexOf(needle);
  if (i < 0 || i !== source.lastIndexOf(needle)) {
    throw new Error('Folia visualizer changed, check ' + needle);
  }
  return source.slice(0, i) + replacement + source.slice(i + needle.length);
}

export function sharpMotionTransform(code, id) {
  const path = id.split('?')[0].replaceAll('\\', '/');
  // Cadenza has its own line envelope and spring state. Its word blur
  // only runs on entrance. Leave both line exit ramps and the separate
  // glow spans intact, including the composited layer for moving shadows.
  if (path.endsWith('/visualizer/cadenza/cadenzaEnvelopes.ts')) {
    code = replaceOnce(code, 'let blur = mix(4, 0, enterProgress);', 'let blur = 0;');
    return replaceOnce(code, 'let blur = mix(10, 0, enterProgress);', 'let blur = 0;');
  }
  if (path.endsWith('/visualizer/cadenza/VisualizerCadenza.tsx')) {
    code = replaceOnce(code, "const targetBlur = status === 'waiting' && !isInstantWordReveal ? 10 : 0;", '');
    code = replaceOnce(code, 'blur: shouldInitializeAsActive ? targetBlur : 10,', 'blur: 0,');
    return replaceOnce(code, 'animatedState.blur = mix(animatedState.blur, targetBlur, visualTransitionAmount);', '');
  }
  // Remove the one-time soft focus on the ring container. Each glyph's
  // own distance-dependent focus and the ring's exit remain independent.
  if (path.endsWith('/visualizer/claddagh/VisualizerCladdagh.tsx')) {
    code = replaceOnce(code, "initial={{ opacity: 0, scale: 0.96, filter: 'blur(4px)' }}",
      "initial={{ opacity: 0, scale: 0.96, filter: 'none' }}");
    return replaceOnce(code, "animate={{ opacity: 1, scale: 1, filter: 'blur(0px)' }}",
      "animate={{ opacity: 1, scale: 1, filter: 'none' }}");
  }
  // Even a zero-duration Framer filter inherits the upcoming row's blur
  // until the next frame. Override focus at React commit, then release
  // it on deactivation or exit. Motion keeps its original depth curves.
  if (path.endsWith('/visualizer/monet/MonetRailLine.tsx')) {
    code = replaceOnce(code, "import { motion, MotionValue } from 'framer-motion';",
      "import { motion, MotionValue, useIsPresent } from 'framer-motion';");
    code = replaceOnce(code, "const isActiveLine = entry.status === 'active';",
      "const isActiveLine = entry.status === 'active'; const present = useIsPresent();");
    return replaceOnce(code, 'initial={disableEntryMotion ? false : {',
      'data-am-monet-focus={isActiveLine && present ? "" : undefined} initial={disableEntryMotion ? false : {');
  }
  if (path.endsWith('/visualizer/glowWordTiming.ts')) {
    code = replaceOnce(code, "initial: { opacity: 0, scale: 0.9, filter: 'blur(10px)' }",
      "initial: { opacity: 0, scale: 0.9, filter: 'none' }");
    code = replaceOnce(code, "initial: { opacity: 0.35, scale: 0.96, filter: 'blur(4px)' }",
      "initial: { opacity: 0.35, scale: 0.96, filter: 'none' }");
    const zero = "filter: 'blur(0px)'";
    if (code.split(zero).length !== 5) throw new Error('Check Folia line filter states');
    return code.replaceAll(zero, "filter: 'none'");
  }
  if (path.endsWith('/visualizer/glowWordVariants.ts')) {
    code = replaceOnce(code, 'filter: "blur(10px)"', 'filter: "none"');
    return replaceOnce(code, 'filter: "blur(0px)"', 'filter: "none"');
  }
  // Avoid pre-rasterizing both ancestors of every word as transform layers.
  // This lets Chromium paint the glyph at its displayed size.
  if (path.endsWith('/visualizer/GlowWord.tsx')) {
    return replaceOnce(code, 'lineHeight: GLOW_WORD_LINE_HEIGHT,',
      "lineHeight: GLOW_WORD_LINE_HEIGHT, willChange: 'auto',");
  }
  if (path.endsWith('/visualizer/classic/Visualizer.tsx') ||
      path.endsWith('/visualizer/partita/VisualizerPartita.tsx')) {
    return replaceOnce(code, 'ref={lyricAreaRef}', "ref={lyricAreaRef} style={{willChange:'auto'}}");
  }
  return code;
}
