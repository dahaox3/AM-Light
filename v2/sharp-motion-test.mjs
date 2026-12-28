// node v2/sharp-motion-test.mjs. All fonts and fixture paths are local.
// The fixture uses Folia's actual Classic, Framer Motion, and SVG stroke writer.
// A synthetic stroke replaces inference. No installed plugins or model files are needed.
import assert from 'node:assert/strict';
import {existsSync,mkdirSync,readFileSync,writeFileSync} from 'node:fs';
import {fileURLToPath} from 'node:url';
import path from 'node:path';
import {build} from 'vite';
import {chromium} from 'playwright-core';
import {PNG} from 'pngjs';
import {sharpMotionTransform} from './sharp-motion.mjs';

const root=path.resolve(path.dirname(fileURLToPath(import.meta.url)),'..').replaceAll('\\','/');
const folia=existsSync(root+'/upstream/src')?root+'/upstream/src':root+'/../folia/src';
const qa=root+'/checks/v2/word-qa';
mkdirSync(qa,{recursive:true});
const styles=`
body{margin:0;color:#fff;background:black;font:700 16px/1.2 'Segoe UI','Microsoft YaHei UI',sans-serif}
*{box-sizing:border-box}
section{height:268px;overflow:hidden;display:flex;justify-content:center;align-items:center}
.flex{display:flex}.inline-block{display:inline-block}.block{display:block}
.relative{position:relative}.absolute{position:absolute}.inset-0{inset:0}
.items-center{align-items:center}.justify-center{justify-content:center}.content-center{align-content:center}
.flex-wrap{flex-wrap:wrap}.whitespace-nowrap{white-space:nowrap}.will-change-transform{will-change:transform}
.w-full{width:100%}.origin-center{transform-origin:center}
section>div>div{justify-content:center;align-items:center}
.measure [aria-hidden=true]{visibility:hidden}
`;
const fixture=`
import React from 'react';
import {createRoot} from 'react-dom/client';
import {flushSync} from 'react-dom';
import {motionValue} from 'framer-motion';
import Classic from '@folia/components/visualizer/classic/Visualizer';
const words=['Edges','明澈','一'];
const theme={fontStyle:'sans',primaryColor:'#ffffff',accentColor:'#ffffff',wordColors:[],animationIntensity:'normal'};
const t=motionValue(1.0);
const data=words.map(text=>[{fullText:text,startTime:1,endTime:3,words:[{text,startTime:1,endTime:2.5}]}]);
const root=createRoot(document.getElementById('app'));
function render(){
 flushSync(()=>root.render(words.map((text,i)=><section key={i}><Classic
    currentLineIndex={0} currentTime={t} theme={theme} lines={data[i]} lyricsFontScale={1.15}
    classicTuning={{handwriting:i===2,enableWordRotation:true,breathingFloatMultiplier:1}} /></section>)));
}
window.mountFixture=render;
window.move=v=>flushSync(()=>t.set(v));
`;
const strokes=`
const pen={pens:[Int16Array.of(-945,-735,945,-735)],outlines:[[Int16Array.of(-1040,-1980,1040,-1980,1040,520,-1040,520)]],brush:Uint8Array.of(253)};
const source={getStrokes:()=>pen,decisions:new Map()};
export const useStrokeWriteSource=enabled=>enabled?source:null;
`;
async function bundle(patched){
 const input=root+'/v2/word-fixture.tsx';
 const {output}=await build({root,cacheDir:qa+'/cache',configFile:false,publicDir:false,logLevel:'error',
   resolve:{dedupe:Object.keys(JSON.parse(readFileSync(root+'/package.json','utf8')).devDependencies),
     alias:[{find:'@folia',replacement:folia},{find:'@',replacement:folia}]},
   define:{'process.env.NODE_ENV':'"production"'},
   plugins:[{name:'isolated-word-test',enforce:'pre',
    resolveId(id){if(id===input)return input},
    load(id){if(id===input)return fixture},
    transform(code,id){
      if(id.endsWith('/visualizer/VisualizerShell.tsx'))return 'export default ({children})=>children;';
      if(id.endsWith('/visualizer/VisualizerSubtitleOverlay.tsx'))return 'export default ()=>null;';
      if(id.endsWith('/fontStrokes/useStrokeWriteSource.ts'))return strokes;
      if(patched)code=sharpMotionTransform(code,id);
      return {code,map:null};
    }}],build:{write:false,target:'chrome120',minify:false,rolldownOptions:{input,output:{format:'es',codeSplitting:false}}}});
 return output.find(x=>x.type==='chunk').code;
}

const exe=process.env.CHROME_PATH||['C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
 'C:/Program Files/Google/Chrome/Application/chrome.exe','/usr/bin/chromium'].find(existsSync);
const scripts=await Promise.all([bundle(false),bundle(true)]);
const browser=await chromium.launch({executablePath:exe,headless:true,args:['--disable-background-networking','--no-first-run','--no-default-browser-check']});
const dpr=2.25, width=1380,height=806;

// Count the mid-tone contour width in physical pixels. Total gradient
// normalizes for glyph perimeter, rotation, and size. Halo is tested separately.
function edge(png,row) {
 const w=png.width,h=268*dpr,y0=row*h,c=(x,y)=>png.data[4*(y*w+x)];
 let peak=0;
 for(let y=y0;y<y0+h;y++)for(let x=0;x<w;x++)peak=Math.max(peak,c(x,y));
 let grad=0,mid=0,power=0,area=0;
 const coverage=new Set();
 for(let y=y0+1;y<y0+h-1;y++)for(let x=1;x<w-1;x++){
   const a=c(x,y)/peak;
   const g=Math.hypot(c(x+1,y)-c(x-1,y),c(x,y+1)-c(x,y-1))/(2*peak);
   grad+=g;power+=g*g;area+=a;
   if(a>.1&&a<.9){mid++;coverage.add(a)}
 }
 return {peak,area:Math.round(area),edgePx:round(mid/grad),contrast:round(power/grad),midLevels:coverage.size};
}
const round=x=>+x.toFixed(3);

async function run(name,script) {
 const page=await browser.newPage({viewport:{width,height},deviceScaleFactor:dpr});
 const errors=[];
 page.on('pageerror',e=>{errors.push(e.message); console.log(e.message)});
 await page.route('**/*',r=>r.abort());
 await page.setContent('<meta charset="utf-8"><style>'+styles+'</style><body class="measure"><div id="app"></div></body>');
 await page.clock.install({time:new Date('2026-11-13T00:00:00Z')});
 await page.clock.pauseAt(new Date('2026-11-13T00:00:02Z'));
 await page.evaluate(()=>{
   // Drive browser-composited and JS animations with the same test clock.
   // Tie the compositor to the virtual rAF timeline as well. Motion
   // may call play() immediately after constructing a native animation.
   Object.defineProperty(document.timeline,'currentTime',{configurable:true,get:()=>performance.now()});
   const animate=Element.prototype.animate;
   window.animations=[];
   Element.prototype.animate=function(...args){
     const anim=animate.apply(this,args);
     anim.pause();anim.currentTime=0;window.animations.push({anim,time:performance.now()});
     return anim;
   };
 });
 await page.addScriptTag({type:'module',content:script});
 // Inline ES modules can finish evaluating after addScriptTag resolves.
 await page.waitForFunction(()=>typeof window.mountFixture==='function',null,{polling:20,timeout:6000});
 await page.evaluate(()=>{window.mountFixture();window.zero=performance.now()});
 await page.clock.runFor(16);
 await page.evaluate(()=>window.move(1.016));
 const samples=[];
 let last=16;
 for(const at of [112,176,256,400,576,832,1152,1376]){
   await page.clock.runFor(at-last);last=at;
   const state=await page.evaluate(at=>{
     window.move(1+at/1000);
     for(const {anim,time} of window.animations)if(anim.playState!=='idle') {
       if(anim.playState==='running')anim.pause();
       anim.currentTime=performance.now()-time;
       if(anim.currentTime>=anim.effect.getComputedTiming().endTime&&anim.playState!=='finished')anim.finish();
     }
     const root=document.querySelector('section'),word=root.querySelector('.whitespace-nowrap'),line=word.parentElement;
     const body=word.querySelector('.relative'),glow=word.querySelector('[aria-hidden]');
     const glyph=body.getBoundingClientRect(),m=new DOMMatrix(getComputedStyle(word).transform);
     return {scale:Math.hypot(m.a,m.b),pos:[glyph.x,glyph.y,glyph.width,glyph.height],
        bodyFilter:getComputedStyle(body).filter,lineFilter:getComputedStyle(line).filter,
        wordLayer:getComputedStyle(word).willChange,areaLayer:getComputedStyle(line.parentElement).willChange,
        glow:Math.max(...Array.from(glow.children,node=>Number(getComputedStyle(node).opacity))),
        masks:document.querySelectorAll('svg mask').length,masked:document.querySelectorAll('section [style*="mask:"]').length,
        dash:document.querySelector('svg [stroke-dashoffset]')?.getAttribute('stroke-dashoffset')};
   },at);
   const image=await page.screenshot({scale:'device'});
   const png=PNG.sync.read(image);
   assert.equal(png.width,width*dpr);
   assert.equal(png.height,Math.round(height*dpr));
   const en=edge(png,0),zh=edge(png,1);
   samples.push({at,...state,en,zh});
   if(at===400){
     writeFileSync(qa+'/'+name+'.png',image);
     await page.evaluate(()=>document.body.classList.remove('measure'));
     writeFileSync(qa+'/'+name+'-glow.png',await page.screenshot({scale:'device'}));
     await page.evaluate(()=>document.body.classList.add('measure'));
   }
   console.log(name,at,round(state.scale),state.lineFilter,state.bodyFilter,state.wordLayer,state.masks,en.edgePx,zh.edgePx);
 }
 await page.close();assert.deepEqual(errors,[]);
 return samples;
}
try{
 const results={};
 for(const [name,which] of [['upstream',0],['sharp',1]])
   results[name]=await run(name,scripts[which]);
 const summary={};
 for(const [name,frames] of Object.entries(results)){
   const clear=name==='sharp';
   const promoted=clear?'auto':'transform';
   assert(frames.some(f=>f.scale>1.7)&&frames.some(f=>f.scale<1.3));
   assert(frames.every(f=>f.wordLayer===promoted&&f.areaLayer===promoted));
   assert(frames.some(f=>f.glow>.3),'glyph halo must animate');
   assert(frames.some(f=>f.masked===2&&f.masks===2),'paired handwriting masks');
   assert(new Set(frames.map(f=>f.dash).filter(Boolean)).size>=3,'pen advances');
   assert.equal(frames.at(-1).masks+frames.at(-1).masked,0);
   assert.equal(frames.some(f=>f.bodyFilter!=='none' || f.lineFilter!=='none'),!clear,'entrance filter');
   for(const [i,frame] of frames.entries()){
     const baseline=results.upstream[i];
     if(clear && frame.at<256)for(const lang of ['zh','en']){
       assert(frame[lang].edgePx<2.5 && frame[lang].edgePx<baseline[lang].edgePx,'soft glyph during entrance');
     }
     assert(Math.abs(frame.glow-baseline.glow)<0.001,'halo timing');
     assert(Math.abs(frame.scale-baseline.scale)<0.001,'scale timing');
     assert.equal(frame.dash,results.upstream[i].dash);
     assert(frame.pos.every((n,k)=>Math.abs(n-results.upstream[i].pos[k])<.5),'glyph motion changed');
   }
   // Ignore the line entrance where intentional fading changes brightness.
   const stable=frames.filter(f=>f.at>=256);
   summary[name]={};
   for(const lang of ['en','zh']){
     const avg=key=>round(stable.reduce((sum,f)=>sum+f[lang][key],0)/stable.length);
     summary[name][lang]={edgePx:avg('edgePx'),contrast:avg('contrast')};
     assert(stable.every(f=>f[lang].midLevels>=3),'anti-alias coverage disappeared');
   }
 }
 console.log(summary);
 writeFileSync(qa+'/result.json',JSON.stringify({width,height,dpr,summary,results},null,2));
 for(const lang of ['en','zh']){
   const baseline=summary.upstream[lang];
   assert(summary.sharp[lang].edgePx<baseline.edgePx*.9,'excessive glyph interpolation');
   assert(summary.sharp[lang].contrast>baseline.contrast,'edge contrast decreased');
 }
}finally{await browser.close()}
