// Isolated synthetic checks. Compare startup and moving samples of every shipped style.
import {official} from './official.mjs';
import {start} from './harness.mjs';
import {before,step,wall} from './tape.mjs';
import {prepareInk} from './test-ink.mjs';
import {lyrics} from './fixture.mjs';
import {PNG} from 'pngjs';
import fs from 'node:fs';
import {createHash} from 'node:crypto';
const modes='classic partita tilt monet lumiere claddagh cappella sonnet pendolo diorama tempera hanabi still metaphor machi tune cadenza fume miro nebbia'.split(' ');
const cold=process.env.FOLIA_STYLE_COLD==='1';
const root=cold?'checks/v2/style-cold/':'checks/v2/style-audit/';
fs.mkdirSync(root,{recursive:true});
const entry=createHash('sha256').update(fs.readFileSync('dist2/index.html')).digest('hex');
const tapeSha256=createHash('sha256').update(fs.readFileSync(new URL('./tape.mjs',import.meta.url))).digest('hex');
const offset=500;
const shifted={...lyrics,lines:lyrics.lines.map(r=>({...r,startMs:r.startMs+offset,endMs:r.endMs+offset,words:r.words.map(w=>({...w,startMs:w.startMs+offset,endMs:w.endMs+offset})),bgWords:r.bgWords.map(w=>({...w,startMs:w.startMs+offset,endMs:w.endMs+offset}))}))};
const base={ms:0,play:true,wall,lyrics:shifted};
const selected=process.argv.length>2?process.argv.slice(2):modes;
const w=800,height=450;
for(const mode of selected){
 if(!modes.includes(mode))throw Error(mode);
 if(mode==='miro'&&createHash('sha256').update(fs.readFileSync('checks/v2/personal.html')).digest('hex')!==entry)throw Error('Different build of personal.html');
 let r,h;
 try{
  r=await official(w,height,{...base,before:async(p,c)=>{await before(p,c);if(mode==='miro')await prepareInk(p,true)},config:{visualizerMode:mode}});
  h=await start(w,height,{...base,personal:mode==='miro',before:async(p,c)=>{await before(p,c,{mode});if(mode==='miro')await prepareInk(p)}});
  await h.page.addStyleTag({content:'.panelAnchor{display:none!important}'});
  const pp=[r.page,h.page];
  await new Promise(resolve=>setTimeout(resolve,455));
  await Promise.all(pp.map(p=>p.evaluate(()=>document.fonts.ready.then(()=>true))));
  for(let i=0;i<(mode==='miro'?83:20);i++)await step(pp,0,h,false,25);
  // Nebbia's first frame is gated by asynchronous KHR_parallel_shader_compile.
  // Keep the lyric clock at zero until both renderers report a real canvas.
  // The cold-start trace can be captured separately via FOLIA_STYLE_COLD=1.
  let readyAt;
  if(mode==='nebbia'&&!cold){
   readyAt=[null,null];
   for(let j=0;j<320;j++){
    await step(pp,0,h,false,26);
    const ready=await Promise.all(pp.map(p=>p.evaluate(()=>!!document.querySelector('canvas')&&!document.querySelector('[data-picture-arriving]'))));
    ready.forEach((v,n)=>{if(v&&readyAt[n]===null)readyAt[n]=j+1});
    if(ready.every(Boolean))break;
   }
   if(readyAt.some(v=>v===null))throw Error('Shader warm-up failed');
   for(let j=0;j<3;j++)await step(pp,0,h,false,30);
  }
  const data={entry,tapeSha256,ref:r.digest,mode,width:w,height,fps:30,readyAt,frames:[]};
  for(let i=0;i<=112;i++){
   const ms=Math.round(i*1000/30);
   const frame=await step(pp,ms,h,true,6,r);
   if(![18,33,52,68,84,100,112].includes(i))continue;
   const pics=await Promise.all(pp.map(p=>p.screenshot({type:'png',timeout:10000})));
   const [x,y]=pics.map((a,j)=>{fs.writeFileSync(root+mode+'-'+i+'-'+j+'.png',a);return PNG.sync.read(a).data});
   let d=0,pixels=0,litA=0,litB=0;
   for(let k=0;k<x.length;k+=4){
    let peak=0;
    for(let j=0;j<3;j++){const a=Math.abs(x[k+j]-y[k+j]);d+=a;peak=Math.max(peak,a)}
    if(peak>8)pixels++;
    if(Math.min(x[k],x[k+1],x[k+2])>166)litA++;
    if(Math.min(y[k],y[k+1],y[k+2])>166)litB++;
   }
   data.frames.push({i,ms,mae:+(d/(3*w*height)).toFixed(4),pixels,litA,litB,samples:frame.map(f=>f.sample)});
  }
  data.errors=[r.err.slice(0,4),h.err.slice(0,4)];data.external=r.external.length+h.external.length;data.cmds=h.out.length;
  data.active=await h.page.evaluate(()=>[document.querySelector('main')?.dataset.mode,document.querySelector('main')?.dataset.active,!!document.querySelector('.recovery')]);
  fs.writeFileSync(root+mode+'.json',JSON.stringify(data,null,2));
  if(data.external||data.cmds||data.errors.some(a=>a.length)||data.active[0]!==mode||data.active[2]||data.frames.length!==7)throw Error('Unexpected host state in '+mode);
  console.log(mode,(data.frames.reduce((s,f)=>s+f.mae,0)/data.frames.length).toFixed(3),data.frames[3].litA,data.frames[3].litB,r.err.length,h.err.length,data.external,data.cmds,data.active.join('/'));
 }catch(e){process.exitCode=1;console.log('FAIL',mode,e.message.slice(0,96))}finally{if(h)await h.close();if(r)await r.close()}
}
