// Apply the port's settings and visibility fixes before the canvas pixel budgets.
export function latentControlsTransform(source) {
    // Hide only a layer's controls. The settings store keeps its values.
    for (const [name, inactive] of [['DITHERING_GROUP','mesh'],['MESH_GROUP','dithering']]) {
        const pattern = new RegExp('<Group def=\\{' + name + '\\}>([\\s\\S]*?)</Group>', 'g');
        if (source.match(pattern)?.length !== 1) throw Error('Latent settings changed: ' + name);
        source = source.replace(pattern, "{tuning.displayMode !== '" + inactive + "' && $&}");
    }
    return source;
}

export function clearBackgroundTransform(code, at) {
    const path = at.split('?')[0].replaceAll('\\', '/');
    if (!path.endsWith('/backgrounds/latent/LatentBackground.tsx')) return code;
    const replace = (find, value) => {
        const n = code.indexOf(find);
        if (n < 0 || code.lastIndexOf(find) !== n) throw Error('Folia Latent background changed near ' + find);
        code = code.slice(0, n) + value + code.slice(n + find.length);
    };
    code = "import {latentInk,useLatentLayers} from '/v2/latent-layers.ts';\n"+code;
    replace('const pausedRef = useRef(paused);', `const pausedRef = useRef(paused);
    const layers = useLatentLayers(meshRef,ditheringRef,staticMode);`);
    replace('className="absolute inset-0 z-0 overflow-hidden"', 'ref={layers.root} data-am-latent="2" className="absolute inset-0 z-0 overflow-hidden"');
    replace('ref={meshShaderRef}', 'key={layers.mesh.key} frame={layers.mesh.frame} ref={meshShaderRef}');
    replace('ref={ditheringShaderRef}', 'key={layers.detail.key} frame={layers.detail.frame} ref={ditheringShaderRef}');
    const end = '[blendedColors, ditheringBack, ditheringFront],\n    );';
    replace(end, end+`
    const ink = useMemo(()=>latentInk(shaderColors,showMesh&&showDithering),[shaderColors,showMesh,showDithering]);`);
    replace("mixBlendMode: showMesh ? 'soft-light' : 'normal',",'mixBlendMode: ink.blend,');
    replace('colorFront={shaderColors.ditheringFront}', 'colorFront={ink.front}');
    // The live loop mutates these styles directly. React may not rewrite an
    // unchanged prop when switching to static, e.g. during a strong bass note.
    replace('meshMount?.setSpeed(0);', `meshMount?.setSpeed(0);
            if (ditheringLayerRef.current) ditheringLayerRef.current.style.opacity = String(tuning.ditheringOpacity);
            if (meshLayerRef.current) meshLayerRef.current.style.removeProperty('filter');`);
    replace('opacity: showMesh ? tuning.ditheringOpacity : 1,', 'opacity: tuning.ditheringOpacity,');
    const alpha = code.match(/writeLayerStyle\(ditheringLayerRef.current, 'opacity', showMesh[^;]+;/g);
    if (alpha?.length !== 1 || !alpha[0].includes('tuning.ditheringOpacity')) throw Error('Latent layer opacity');
    // Respect the single-layer opacity and an explicit 0% in both modes.
    // Taper the bass lift below the default value. Keep its original response
    // above that value, including the entire default mixed animation.
    replace(alpha[0], `const alpha = tuning.ditheringOpacity;
                const lift = showMesh ? smoothedBass * .25 * Math.min(1, alpha / DEFAULT_LATENT_BACKGROUND_TUNING.ditheringOpacity) : 0;
                writeLayerStyle(ditheringLayerRef.current, 'opacity', String(Math.min(1, alpha + lift)));`);
    return code;
}
