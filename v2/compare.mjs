import {prepareInk} from './test-ink.mjs';
import {official} from './official.mjs';
import {start} from './harness.mjs';
import {lyrics} from './fixture.mjs';
import {PNG} from 'pngjs';
import fs from 'node:fs';
import {createHash} from 'node:crypto';
import path from 'node:path';
const pluginPath=path.join(process.env.PLUGIN_DIR||'dist2','index.html');
const digestEntry=()=>createHash('sha256').update(fs.readFileSync(pluginPath)).digest('hex');
const entrySha256=digestEntry();
const tapeSha256=createHash('sha256').update(fs.readFileSync('v2/tape.mjs')).digest('hex');
import {before,step,wall} from './tape.mjs';
const variant=process.argv[2]||'live',frames=Number(process.argv[3]||100),fps=Number(process.argv[4]||60),every=Number(process.argv[5]||1),startMs=Number(process.argv[6]||0);
const w=Number(process.env.WIDTH||960),height=Math.round(w*9/16),noBG=variant.toLowerCase().includes('type'),source=variant.includes('src');
if(!/^[a-zA-Z0-9_-]+$/.test(variant))throw Error('Invalid capture set name');
const dir='checks/v2/take-'+variant;
fs.mkdirSync(dir,{recursive:true});
const hand=variant.startsWith('hand'),kai=variant.includes('Kai'),offset=500;
const timed={...lyrics,lines:lyrics.lines.map(r=>({...r,startMs:r.startMs+offset,endMs:r.endMs+offset,
 words:r.words.map(w=>({...w,startMs:w.startMs+offset,endMs:w.endMs+offset})),bgWords:r.bgWords.map(w=>({...w,startMs:w.startMs+offset,endMs:w.endMs+offset}))}))};
const base={ms:0,play:true,wall,lyrics:timed};
const kaiTheme={name:'Midnight Default',backgroundColor:'#09090b',primaryColor:'#f4f4f5',accentColor:'#f4f4f5',secondaryColor:'#71717a',fontStyle:'sans',fontFamily:'KaiTi',animationIntensity:'normal'};
let h,r;
const stats=[],table=[];
try{
 r=await official(w,height,{...base,source,before:async(p,c)=>{await before(p,c);if(hand)await prepareInk(p,true)},config:{...(kai?{theme:kaiTheme,subtitleTheme:kaiTheme}:{}),...(hand?{handwriting:true}:{}),...(noBG?{background:{mode:'latent',transparent:true}}:{})}});
 h=await start(w,height,{...base,personal:hand&&!process.env.PLUGIN_DIR,before:async(p,c)=>{await before(p,c,{opts:{...(noBG?{background:false}:{}),...(kai?{theme:kaiTheme}:{})}});if(hand)await prepareInk(p);await p.addInitScript(x=>localStorage.setItem('classic_tuning',JSON.stringify({handwriting:x})),hand)}});
 // The chip belongs to the WebView, not the lyric scene. Nothing in the renderer is hidden.
 if(noBG)await r.page.addStyleTag({content:'html{background:#09090b!important}'});await h.page.addStyleTag({content:'.panelAnchor{display:none!important}'});
 const pages=[r.page,h.page];for(const p of pages)p.setDefaultTimeout(8500);
 await new Promise(x=>setTimeout(x,650));
 await Promise.all(pages.map(p=>p.evaluate(()=>document.fonts.ready.then(()=>true))));
 for(let i=0;i<14;i++)await step(pages,0,h,false,20);
 let inkStats;
 if(hand){
   const expected=new Set(Array.from(timed.lines.map(l=>l.text).join('')).filter(c=>/[一-龥]/.test(c))).size;
   for(let j=0;j<190;j++){
     await step(pages,0,h,false,60);
     inkStats=await Promise.all(pages.map(p=>p.evaluate(()=>({...window.__penTest,ink:document.querySelector('main')?.dataset.ink}))));
     if(j===0||j===45)console.log('loading',j,JSON.stringify(inkStats),r.err.slice(0,3),r.messages.filter(x=>/gpu|404|rror/i.test(x)).slice(0,5),await r.page.evaluate(()=>[document.body?.innerText?.slice(0,80),Object.keys(window.electron||{}),location.search.includes('obs')]));
     if(inkStats.every(o=>o.done>=expected)&&+inkStats[1].ink>=expected)break;
   }
   console.log('ink',JSON.stringify(inkStats));
   if(!inkStats.every(o=>o.done>=expected)||+inkStats[1].ink!==expected)throw Error('missing reference or port ink');
   for(let i=0;i<10;i++)await step(pages,0,h,false,25);
 }
 console.log('start',r.version,r.digest,'errors',r.err.slice(0,2),h.err.slice(0,2));
 const maxDelta=(a,b)=>Math.max(0,...a.map((x,i)=>Math.abs(x-b[i])));
 for(let i=0;i<frames;i++){
  const t=startMs+Math.round(i*1000/fps);
  const [a,b]=await step(pages,t,h,true,9,r);
  const same=a.words.map(v=>v[0]).join('')===b.words.map(v=>v[0]).join('');
  const xy=same?Math.max(0,...a.words.map((q,k)=>maxDelta(q.slice(1,5),b.words[k].slice(1,5)))):null;
  let delta=null;
  if(i%every===0){
   const buffers=await Promise.all(pages.map(p=>p.screenshot({type:'png',timeout:20000})));
   const imgs=buffers.map(buf=>PNG.sync.read(buf));
   const x=imgs[0].data,y=imgs[1].data;
   let total=0,st=0,ma=0,any=0,out=0,litA=0,litB=0,litDiff=0;
   for(let k=0;k<x.length;k+=4){
    let mx=0;for(let c=0;c<3;c++){const d=Math.abs(x[k+c]-y[k+c]);total+=d;st+=d*d;mx=Math.max(mx,d)}
    if(mx>ma)ma=mx;if(mx)any++;if(mx>8)out++;
    const v=x[k]>165&&x[k+1]>165&&x[k+2]>165,u=y[k]>165&&y[k+1]>165&&y[k+2]>165;
    if(v)litA++;if(u)litB++;if(u!==v)litDiff++;
   }
   const n=x.length/4;
   delta={mae:total/(3*n),rmse:Math.sqrt(st/(3*n)),max:ma,any,gt8:out,litA,litB,litDiff,n};
   for(let j=0;j<2;j++)fs.writeFileSync(dir+'/'+String(i).padStart(4,'0')+(j?'-b.png':'-a.png'),buffers[j]);
  }
  const glowA=a.glow.flat(),glowB=b.glow.flat();
  const glow=glowA.length===glowB.length?maxDelta(glowA,glowB):null;
  const ramp=glowA.some(x=>x>0&&x<1);
  stats.push({i,t,same,box:xy,glow,ramp,masks:[a.masks,b.masks],inkMatch:a.maskSig===b.maskSig&&a.maskSize===b.maskSize,a:a.words.length,b:b.words.length,delta});table.push({i,t,a,b});
  if(i%30===0||i===frames-1)console.log(i,Math.round(t),a.words.length,b.words.length,same,xy?.toFixed(2),delta?.mae.toFixed(3),delta?.litA,delta?.litB, 'canv',a.canvas,b.canvas);
 }
 if(digestEntry()!==entrySha256)throw Error('Plugin changed during capture');
 fs.writeFileSync(dir+'/release.sha256',entrySha256+'\n');
 fs.writeFileSync(dir+'/summary.json',JSON.stringify({entrySha256,tapeSha256,variant,w,height,fps,startMs,frames,every,inkStats,version:r.version,digest:r.digest,refErr:r.err,err:h.err,commands:h.out.length,external:h.external.length+r.external.length,stats},null,1));
 fs.writeFileSync(dir+'/table.json',JSON.stringify(table));
 if(h.err.length||r.err.length)console.log('errors',h.err.slice(0,2),r.err.slice(0,2));
}finally{if(h)await h.close();if(r)await r.close()}
