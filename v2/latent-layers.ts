import {useEffect, useRef, useState, type RefObject} from 'react';
import type {PaperShaderElement} from '@paper-design/shaders';

type Palette = {ditheringFront:string; ditheringBack:string; mesh:string[]};
const hex = /^#[0-9a-f]{6}$/i;
const channels = (s:string) => [1,3,5].map(i=>parseInt(s.slice(i,i+2),16));
const light = ([r,g,b]:number[]) => .2126*r+.7152*g+.0722*b;

// In mixed mode the shader selects between two colors, then soft-light
// attenuates their difference again. Dark covers can match the theme exactly.
// Correct just the dots. Neither the mesh palette nor the layer alpha changes.
export function latentInk({ditheringFront:front,ditheringBack:back,mesh}:Palette,mixed:boolean) {
    const original = {front,blend:mixed?'soft-light' as const:'normal' as const};
    if (!mixed || !hex.test(front) || !hex.test(back)) return original;
    const a = channels(front), b = channels(back);
    if (a.some((v,i)=>Math.abs(v-b[i])>=64)) return original;
    // Derive a tint/shade of the cover color, also in cover-only mode. On a
    // flat extreme (e.g. pure black) soft-light has zero gain for *any* ink.
    const flat = mesh.every(s=>hex.test(s)&&channels(s).every((v,i)=>
        Math.abs(v-b[i])<32 && (v<32 || v>223)));
    const base = light(b);
    const limit = base<128 ? 255 : 0;
    const target = base+(limit ? 1 : -1)*(flat?48:104);
    const amount = Math.max(0,(target-light(a))/(limit-light(a)));
    const rgb = a.map(v=>Math.round(v+(limit-v)*amount).toString(16).padStart(2,'0'));
    return {front:'#'+rgb.join(''),blend:flat?'normal' as const:'soft-light' as const};
}

type Layer = RefObject<PaperShaderElement|null>;
export function useLatentLayers(mesh:Layer, detail:Layer, still:boolean) {
    const root = useRef<HTMLDivElement>(null);
    const [epochs,setEpochs] = useState([{key:0,frame:0},{key:0,frame:0}]);
    useEffect(()=>{
        const node = root.current;
        if (!node) return;
        const doc = node.ownerDocument;
        const layers = [mesh,detail];
        const index = (e:Event)=>layers.findIndex(ref=>ref.current?.paperShaderMount?.canvasElement===e.target);
        // Restoration invalidates the program and uniform locations. Retire
        // only the affected mount and continue at its last animation time.
        const lost = (e:Event)=>{if(index(e)>=0)e.preventDefault()};
        const restored = (e:Event)=>{
            const i=index(e);
            if (i<0) return;
            const frame=layers[i].current?.paperShaderMount?.getCurrentFrame()??0;
            setEpochs(old=>old.map((v,k)=>k===i?{key:v.key+1,frame}:v));
        };
        // Paper resumes moving shaders itself. A paused canvas has no rAF
        // to replace a discarded surface after an occlusion or suspension.
        const visible = ()=>{
            if (doc.hidden || !still) return;
            for (const ref of layers) {
                const shader=ref.current?.paperShaderMount;
                if (shader) shader.setFrame(shader.getCurrentFrame());
            }
        };
        node.addEventListener('webglcontextlost',lost,true);
        node.addEventListener('webglcontextrestored',restored,true);
        doc.addEventListener('visibilitychange',visible);
        return ()=>{
            node.removeEventListener('webglcontextlost',lost,true);
            node.removeEventListener('webglcontextrestored',restored,true);
            doc.removeEventListener('visibilitychange',visible);
        };
    },[mesh,detail,still]);
    return {root,mesh:epochs[0],detail:epochs[1]};
}
