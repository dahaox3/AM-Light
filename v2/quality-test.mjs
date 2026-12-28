// Synthetic 3840 × 2160 display, 200% scaling. Only the two backdrop
// canvases may change resolution. Shader instances and text stay in place.
import fs from 'node:fs';
import {start} from './harness.mjs';
import assert from 'node:assert/strict';

const budgets={economy:[1280*720,1280*720],native:[3840*2160,3840*2160],adaptive:[1920*1080,2560*1440]};
const h=await start(1920,1080,{dpr:2,physical:true,initial:{displayFps:60,foliaHandwriting:false}});
const p=h.page,rows=[];
try{
 const check=async name=>{
  await p.waitForSelector('main[data-quality="'+name+'"]');
  await p.waitForFunction(target=>{
   const canvases=[...document.querySelectorAll('div[data-paper-shader] canvas')];
   return canvases.length===2&&canvases.every((c,i)=>Math.abs(c.width*c.height/target[i]-1)<.02);
  },budgets[name],{timeout:8000});
  const v=await p.evaluate(()=>{
   const elements=[...document.querySelectorAll('div[data-paper-shader]')];
   const word=document.querySelector('[data-visualizer-style=classic] .origin-center.whitespace-nowrap');
   const area=word?.closest('.max-w-6xl')?.parentElement;
   const state=window.__qualityCheck??={layers:elements.map(e=>e.paperShaderMount),word};
   return {active:document.querySelector('main').dataset.active,dpr:devicePixelRatio,
    stable:elements.every((e,i)=>!!e.paperShaderMount&&e.paperShaderMount===state.layers[i]),
    wordStable:!!word&&state.word===word,
    promotion:[word,area].map(el=>el?getComputedStyle(el).willChange:null),
    canvases:elements.map(el=>{const c=el.querySelector('canvas');return [c.width,c.height]})};
  });
  rows.push([name,v]);console.log(name,JSON.stringify(v));
  assert.ok(v.stable&&v.wordStable,'Quality change must keep the playing layers and text mounted');
  assert.deepEqual(v.promotion,['auto','auto'],'The text and its parent must not force separate raster layers');
  assert.equal(v.active,'1');assert.equal(v.dpr,2);
 };
 await p.locator('.chip').click();
 assert.equal(await p.locator('[aria-label="显示风格"], main[data-preset]').count(),0);
 await p.locator('[data-section=perf] summary').click();
 await check('adaptive');
 for(const name of ['economy','native','adaptive']){
    await p.locator('[aria-label="流光背景精度"]').selectOption(name);await check(name);
 }
 assert.deepEqual(h.err,[]);assert.deepEqual(h.external,[]);
 fs.writeFileSync('checks/v2/quality.json',JSON.stringify(rows,null,2));
}finally{await h.close()}
