// Local build. Ports the WebView boundary; Folia sources stay untouched on disk.
import path from 'node:path';
import fs from 'node:fs';
import {fileURLToPath} from 'node:url';
import {build} from 'vite';
import {splitAssets} from './lazy-assets.mjs';
import {sharpMotionTransform} from './sharp-motion.mjs';
import {clearBackgroundTransform,latentControlsTransform} from './clear-background.mjs';
import tailwind from '@tailwindcss/postcss';
import {createHash} from 'node:crypto';
const unix=p=>p.replaceAll('\\','/'),base=unix(path.resolve(path.dirname(fileURLToPath(import.meta.url)),'..'));
process.chdir(base);
const own=base+'/v2',out=base+'/dist2',upstream=unix(path.resolve(fs.existsSync('./upstream/src')?'./upstream':'../folia'));
const src=upstream+'/src',ref=process.argv.includes('ref'),test=process.argv.includes('test'),buildAll=process.argv.includes('all'),key=ref?'ref':test?'test':'plugin';
const lab=base+'/checks/v2',deps=Object.keys(JSON.parse(fs.readFileSync('package.json')).devDependencies);
const paths=new Set(),libs=new Set(['tailwindcss','@fontsource/noto-serif-sc']),warn=new Set(),graph=[];
const host=new Set([
 'components/visualizer/usePlayerChrome','components/visualizer/videoLayer/VideoLayer',
 'mods/folium/registries/stageLayers','mods/folium/registries/tunings',
 'stores/usePlayerChromeSettingsStore','stores/useBottomDockStore','stores/useVideoLayerSettingsStore','stores/useAppViewStore',
 'stores/useAudioSettingsStore','stores/usePlaybackStore',
 'services/prefetchService','components/obs/useObsSourceLanguage','services/db',
 'services/analysis/drumHits','services/analysis/vocalEnvelope',
 ...(!ref?['utils/appSurface']:[])
]);
const remap=new Map([...host].map(x=>[x,'host.tsx']));
remap.set('port/quality','quality.ts');
remap.set('i18n/config','locale.ts');for(const d of [out,lab])fs.mkdirSync(d,{recursive:true});
const use=pathname=>{const id=unix(pathname.split('?')[0]);if(id.startsWith(upstream+'/'))paths.add(id.slice(upstream.length+1))};
function plugin(worker=false){return {name:'am-host',enforce:'pre',resolveId(id,parent){
 if(!parent)return null;
 const p=unix(parent);let target='';
 if(id.startsWith('@/'))target=id.slice(2);
 if(id.startsWith('@folia/'))target=id.slice(7);
 if(p.startsWith(src+'/')&&id.startsWith('.'))target=path.posix.normalize(path.posix.join(path.posix.dirname(p),id)).slice(src.length+1).replace(/\.tsx?$/,'');
 if(target){
  graph.push([p.slice(p.startsWith(src+'/')?src.length+1:own.length+1),target]);if(remap.has(target))return own+'/'+remap.get(target)
 }
},load(id){use(id)},transform(code,id){
 const at=unix(id);
 if(at===src+'/index.css'){
   // No remote access. Fonts are resolved from the identical pinned Fontsource package.
   return {code:code.replace('@import "tailwindcss";','@import "tailwindcss" source(none);\n@source "./components/visualizer";\n@source "./components/obs";\n@source "./components/shared";\n@source "./components/modal/settings/kit";').replaceAll('https://cdn.jsdmirror.cn/npm/@fontsource/noto-serif-sc@5.2.9/files/', '@fontsource/noto-serif-sc/files/'),map:null}
 }
 if(!ref&&at.endsWith('/services/analysis/beatThisGpu.ts')){
   // Only the independent stroke model is run by this WebView. Invalidate queued work and
   // stale asynchronous weight loads, including an off/on toggle during compilation.
   const patch=(a,b)=>{if(!code.includes(a))throw Error('GPU binding missing '+a);code=code.replace(a,b)};
   patch("const startStrokes = async (): Promise<boolean> => {","const startStrokes = async (): Promise<boolean> => { const epoch=inkEpoch;");
   patch("if (!found || !spawn()) return false;","if (!inkAllowed || epoch!==inkEpoch || !found || !spawn()) return false;");
   patch("if (reply.error) {\\n        console.warn(`[beat-this-gpu] strokes unavailable".replace('\\n','\n'),"if (!inkAllowed || epoch!==inkEpoch) return false;\n    if (reply.error) {\n        console.warn(`[beat-this-gpu] strokes unavailable");
   patch("if (unsupported || failedModels.has('strokes') || typeof window", "const epoch=inkEpoch; if (!inkAllowed || unsupported || failedModels.has('strokes') || typeof window");
   patch("if (unsupported || failedModels.has('strokes') || !(await ensureLoaded('strokes')))","if (!inkAllowed || epoch!==inkEpoch || unsupported || failedModels.has('strokes') || !(await ensureLoaded('strokes')) || epoch!==inkEpoch)");
   patch("used('strokes');\n        if (reply.error)", "if (!inkAllowed || epoch!==inkEpoch) return null;\n        used('strokes');\n        if (reply.error)");
   code+='\nlet inkAllowed=true, inkEpoch=0;export function setStrokeSession(on:boolean){ if(inkAllowed===on)return;inkAllowed=on;++inkEpoch;if(!on)drop(); }';
 }
 if(at.endsWith('/services/analysis/beatThisGpu.ts')||at.endsWith('/visualizer/monet/monetBackgroundPipeline.ts')){
    const file=at.includes('beatThis')?'stroke-engine.js':'paint.js';
    return {code:code.replace(/new URL\('[^']*\.worker\.ts', import\.meta\.url\)/g,'(window.AMLyrics?.assetUrl("'+file+'")??window.foliaSampleAssets?.["'+file+'"])'),map:null};
 }
 if(at.endsWith('/visualizer/nebbia/nebbiaStrokes.ts')&&!ref)return {code:code.replace(/const STROKES_URL = [^\n]+/,'const STROKES_URL = window.AMLyrics?.assetUrl("nebbia-strokes.json")??window.foliaSampleAssets?.["nebbia-strokes.json"];'),map:null};
 if(ref)return;
 if(at.endsWith('/visualizer/VisualizerRenderer.tsx')){
   // The host waits for a fresh foreground before exposing a resumed page.
   // Reset the style (including any exit animation) without recompiling the
   // two background programs on the synthetic-to-real handoff.
   const layer='<VisualizerStyleTransition styleSwitch={styleSwitch}';
   if(code.split(layer).length!==2)throw Error('Folia foreground component changed');
   return {code:code.replace(layer,'<VisualizerStyleTransition key={props.seed} styleSwitch={styleSwitch}'),map:null};
 }
 const sharp=sharpMotionTransform(code,at);
 if(sharp!==code&&!at.endsWith('/visualizer/GlowWord.tsx'))return {code:sharp,map:null};
 code=sharp;
 if(at.endsWith('/backgrounds/latent/LatentBackgroundSettingsCard.tsx'))return {code:latentControlsTransform(code),map:null};
 if(at.endsWith('/backgrounds/latent/LatentBackground.tsx')){
    code=clearBackgroundTransform(code,at);
    if((code.match(/maxPixelCount=\{MAX_SHADER_PIXELS\}/g)||[]).length!==2)throw Error('Latent layer count');
    const start="const ditheringRef = useRef<PaperShaderElement | null>(null);";
    if(!code.includes(start))throw Error('Latent shader ref');
    return {code:"import {ShaderBudget} from '@/port/quality';\n"+code.replace(start,"const budget=React.useContext(ShaderBudget); "+start)
     .replace('maxPixelCount={MAX_SHADER_PIXELS}',"maxPixelCount={budget.mesh}")
     .replace('maxPixelCount={MAX_SHADER_PIXELS}',"maxPixelCount={budget.detail}"),map:null};
 }
 if(at.endsWith('/visualizer/GlowWord.tsx')){
   // Preserve the upstream waiting -> active entrance on every continuous line.
   // A paused page or a discontinuity can mount without any following clock tick.
   const old="useState<'waiting' | 'active' | 'passed'>('waiting')";
   if(!code.includes(old))throw Error('Check Folia GlowWord');
   return {code:code.replace(old,"useState<'waiting'|'active'|'passed'>(()=>{if(!currentTime.amPrime)return 'waiting';const t=currentTime.get();return t>getGlowWordActiveEndTime(word,renderProfile)?'passed':t>=word.startTime-renderProfile.wordLookahead?'active':'waiting'})"),map:null};
 }
 // In the WebView all calls operate under AM-Light's unmodified CSP.
 if(at.endsWith('/visualizer/tune/runtime.ts')){
    const a=code.indexOf('fetch(fontUrl, { signal })'), b=code.indexOf(']);',a);
    if(a<0||b<0)throw Error('Tune source changed');
    return {code:code.slice(0,a)+"Uint8Array.from(atob(fontUrl.split(',')[1]),c=>c.charCodeAt(0)).buffer"+code.slice(b),map:null}
 }
 if(at.endsWith('/visualizer/sonnet/sonnetTexturePool.ts')){
    const a=code.indexOf('const pool = new SonnetTexturePool'),b=code.indexOf('pixiPools.set',a);
    const shim=fs.readFileSync(own+'/sonnet.txt','utf8');
    if(a<0||b<0)throw Error('Sonnet source changed');
    return {code:code.slice(0,a)+shim+code.slice(b),map:null}
 }
}}}
async function compile(entry,worker=false){
 const result=await build({configFile:false,root:base,publicDir:false,logLevel:'error',base:'./',
 define:{'process.env.NODE_ENV':'"production"'},
 resolve:{dedupe:deps,alias:[...Array.from(remap,([k,v])=>({find:'@/'+k,replacement:own+'/'+v})),{find:'@',replacement:src},{find:'@folia',replacement:src}]},
 plugins:[plugin(worker)],
 css:{postcss:{plugins:[tailwind({base,optimize:true})]}},
 build:{write:false,target:'chrome120',minify:'oxc',cssMinify:true,cssCodeSplit:false,modulePreload:false,assetsInlineLimit:20*1024*1024,
 rolldownOptions:{input:entry,output:{format:'es',codeSplitting:false,entryFileNames:'lyrics.js',assetFileNames:'[name][extname]'},
 onwarn(w){if(w.code!=='MODULE_LEVEL_DIRECTIVE')warn.add(w.code+': '+w.message.replace(/\u001b\[[0-9;]*m/g,'').slice(0,199))}}}});
 let js='',css='';
 for(const file of (Array.isArray(result)?result:[result]).flatMap(bundle=>bundle.output)){
  if(file.type==='chunk'){
   for(const id of file.moduleIds||[]){
     const parts=unix(id).split('/node_modules/');if(parts.length>1){const dep=parts.at(-1).match(/^(@[^/]+\/)?[\w.\-]+/);if(dep)libs.add(dep[0])}
   }
   js+=file.code+'\n';
  }else if(file.fileName.endsWith('.css'))css+=file.source;else throw Error('extra '+file.fileName)
 }
 return {js,css}
}
try{
 if(buildAll||!fs.existsSync(out+'/stroke-engine.js')){
   for(const [file,entry] of [['stroke-engine.js','workers/beatThisGpu.worker.ts'],['paint.js','components/visualizer/monet/monetBackground.worker.ts']]){
    const {js}=await compile(src+'/'+entry,true);
    fs.writeFileSync(out+'/'+file,js);console.log('v2: '+file+' bytes',js.length)
   }
 }
 const {js,css}=await compile(own+(ref?'/reference.tsx':'/entry.tsx'));
 if(!css||!js||js.includes('am-lyrics-bridge.js'))throw Error('invalid HTML content');
 const header='<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><title>Folia · 流光</title><meta name="viewport" content="width=device-width,initial-scale=1"><style>'+css.replace(/<\/style/gi,'<\\/style')+'</style></head>';
 const raw=header+'<body><div id="root"></div><script type="module">'+js.replace(/<\/script/gi,'<\\/script')+'</script></body></html>';
 const html=ref?raw:splitAssets(raw,out);
 const len=Buffer.byteLength(html);
 console.log('v2: bytes',len,'files',paths.size,'css',css.length,'warnings',warn.size);
 if(warn.size&&!ref)throw Error('Review warnings');
 if(!ref&&len>16*1024*1024)throw Error('entry too large for WebView');
 fs.writeFileSync((ref?lab+'/reference.html':out+'/index.html'),html);
 if(!ref){
   fs.copyFileSync('v2/plugin.json',out+'/plugin.json');
   fs.cpSync('v2/assets',out,{recursive:true});
   // Keep strokes opt-in. The Rust host restores deliberate choices on a new WebView origin.
   const local=html;
   if(Buffer.byteLength(local)>16777216)throw Error('Local entry exceeds the host limit');
   fs.writeFileSync(lab+'/personal.html',local);
 }
}finally{
 for(const [file,obj] of Object.entries({sources:[...paths].sort(),libs:[...libs].sort(),graph})){
  fs.writeFileSync(lab+'/'+key+'-'+file+'.json',JSON.stringify(obj,null,1));
 }
 for(const w of warn)console.log('WARN '+w.split('\n')[0]);
}
