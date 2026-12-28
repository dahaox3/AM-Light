// No account, audio, installed-app access or product changes. Observe virtual
// display callbacks going through each renderer's actual animation dispatcher.
import {official} from './official.mjs';
import {start} from './harness.mjs';
import {before,step,wall} from './tape.mjs';
import {lyrics,frame} from './fixture.mjs';
import {createHash} from 'node:crypto';
import fs from 'node:fs';
const folder='checks/v2/cadence-samples/';
fs.mkdirSync(folder,{recursive:true});
const modes=['30-30','60-60','120-120','60-30'];
const sha=file=>createHash('sha256').update(fs.readFileSync(file)).digest('hex');
const entry=sha('dist2/index.html'),tape=sha('v2/tape.mjs'),cadence=sha('v2/cadence.mjs');
if(process.env.PLUGIN_DIR)throw Error('Must use the local build');
const offset=500;
const shifted={...lyrics,lines:lyrics.lines.map(r=>({...r,startMs:r.startMs+offset,endMs:r.endMs+offset,words:r.words.map(w=>({...w,startMs:w.startMs+offset,endMs:w.endMs+offset})),bgWords:r.bgWords.map(w=>({...w,startMs:w.startMs+offset,endMs:w.endMs+offset}))}))};
const base={ms:0,play:true,wall,lyrics:shifted};
for (const arg of modes) {
 const [rate,limit]=arg.split('-'),quality='adaptive';
 const fps=Number(rate),hz=Number(limit),name=arg;
 const phase=fps===60?1:2;
 const target=folder+name+'.json';
 const init=async(p,c,isPort)=>{
  await before(p,c,isPort?{mode:'classic',opts:{quality}}:{});
 };
 let h,r;
 try{
  r=await official(800,450,{...base,before:async(p,c)=>init(p,c,false),config:{visualizerMode:'classic'}});
  h=await start(800,450,{...base,before:async(p,c)=>init(p,c,true)});
  await h.page.addStyleTag({content:'.panelAnchor{display:none!important}'});
  const pages=[r.page,h.page];
  await new Promise(resolve=>setTimeout(resolve,455));
  await Promise.all(pages.map(p=>p.evaluate(()=>document.fonts.ready.then(()=>true))));
  for(let i=0;i<20;i++)await step(pages,0,h,false,25);
  // Configure the host's optional ceiling only after the warm-up at frozen t=0.
  if(hz){h.send({...frame(0,true),anchorUnixMs:wall,displayFps:hz});await h.page.waitForSelector('main[data-fps="'+hz+'"]')}
  await Promise.all(pages.map(p=>p.evaluate(()=>{
    const seen=[];
    function tick(t){seen.push(t-2000);requestAnimationFrame(tick)}requestAnimationFrame(tick);
    const summary=window.__frameSummary;
    window.__frameSummary=()=>{
      const s=summary(),m=document.querySelector('main');
      const glyphs=[...document.querySelectorAll('div.will-change-transform.origin-center.whitespace-nowrap')];
      const states=glyphs.map(el=>{
        const g=el.children[0]?.firstElementChild;
        let current=el[Object.keys(el).find(k=>k.startsWith('__reactFiber$'))],top=current;
        while(top?.return)top=top.return;
        if(top?.stateNode?.current!==top&&current?.alternate)current=current.alternate;
        const d={glow:+getComputedStyle(g).opacity,native:g.getAnimations().length};
        for(let j=0;j<8&&current;j++,current=current.return){
          const q=current.memoizedProps;
          if(q?.word&&q.currentTime?.get){d.t=q.currentTime.get();d.status=current.memoizedState?.memoizedState;break}
        }
        return d;
      });
      return {...s,states,quality:m?.dataset.quality,limit:m?.dataset.fps,timeline:document.timeline.currentTime,now:performance.now(),count:seen.length,last:seen.at(-1)};
    };
  })));
  const rows=[];
  for(let i=0;i<=Math.round(2.6*fps);i++){
   // Start on an upward-rounded phase. 30Hz starts at 66.6667ms, 60Hz and
   // 120Hz at 16.6667ms. Normalize the rounded origin to media time 0.
   const ms=Math.round((i+phase)*1000/fps)-Math.round(phase*1000/fps);
   const [a,b]=await step(pages,ms,h,true,6,r);
   rows.push({i,ms,a,b});
  }
  if(sha('dist2/index.html')!==entry||sha('v2/tape.mjs')!==tape||sha('v2/cadence.mjs')!==cadence)throw Error('Inputs changed');
  const errors=r.err.length+h.err.length,external=r.external.length+h.external.length,commands=h.out.length;
  if(errors||external||commands)throw Error('Unexpected browser error or request');
  fs.writeFileSync(target,JSON.stringify({name,fps,hz,phase,entry,tape,cadence,ref:r.digest,errors,external,commands,rows}));
  const peak=s=>s.states.reduce((best,d,i)=>d.glow>(s.states[best]?.glow||0)?i:best,-1);
  const unique=rows.filter((r,i)=>!i||r.b.count!==rows[i-1].b.count);
  const lit=unique.filter(v=>v.ms>=500);
  const status=lit.filter(({a,b})=>a.states.some((d,j)=>d.status!==b.states[j]?.status));
  const time=lit.filter(({a,b})=>a.states.some((d,j)=>d.t!==b.states[j]?.t));
  const p=rows.find(v=>Math.abs(v.ms-2267)<=1)||rows.at(-1);
  const fmt=s=>s.states.map(v=>+v.glow.toFixed(3)).slice(0,4);
  console.log(name,rows.length,'accepted',p.b.limit,rows.at(-1).b.count,'quality',rows.find(v=>v.b.quality==='economy')?.ms,
   'miss',unique.filter(v=>v.b.last!==v.ms).length,'time/status',time.length,status.length,'peakDiff',lit.filter(v=>peak(v.a)!==peak(v.b)).length,'glow',fmt(p.a),fmt(p.b),
   'native',p.a.ani,p.b.ani,'timelineOffset',Math.round(p.a.timeline-p.a.now),Math.round(p.b.timeline-p.b.now),'err',h.err.length+r.err.length);
 }finally{if(h)await h.close();if(r)await r.close()}
}



import assert from 'node:assert/strict';
import {frameGovernor} from './cadence.mjs';
const root=folder;
const phaseChecks=[];
for(const mode of modes){
 const [rate,limit]=mode.split('-').map(Number),runs=[];
 for(let phase=0;phase<6;phase++){
   let seq=0;
   const callbacks=new Map(),seen=[];
   const dispatch=frameGovernor(fn=>{callbacks.set(++seq,fn);return seq},id=>callbacks.delete(id));
   dispatch.set(limit);
   const listener=t=>{seen.push(t);dispatch.request(listener)};
   dispatch.request(listener);
   for(let i=phase;i<phase+rate*10;i++){
     const current=[...callbacks.values()];callbacks.clear();
     const ts=Math.round(1000*i/rate);
     current.forEach(fn=>fn(ts));
   }
   runs.push(seen.length);
   assert.equal(seen.length,limit*10,mode+' phase '+phase);
 }
 phaseChecks.push({mode,runs})
}
console.log(phaseChecks);

const report=[];
const read=name=>JSON.parse(fs.readFileSync(root+name+'.json'));
for(const mode of modes){
 const info=read(mode),{rows,fps,hz,phase}=info,ratio=fps/hz;
 const reference=ratio===1?rows:read('30-30').rows;
 assert.equal(info.errors+info.external+info.commands,0);
 const shown=rows.filter((r,i)=>!i||r.b.count!==rows[i-1].b.count);
 assert.equal(shown.length,reference.length);
 assert.ok(rows.every((r,i)=>r.a.count===i+1&&r.b.count===1+Math.floor(i/ratio)));
 let text=0,count=0;
 const delta={word:0,box:0,opacity:0,font:0,status:0,lyricTime:0,glow:0};
 for(const [i,{ms,b}] of shown.entries()){
   const a=reference[i].a;
   assert.equal(ms,reference[i].ms);assert.equal(b.last,ms);assert.equal(Number(b.limit),hz);
   assert.equal(a.words.length,b.words.length);
   assert.equal(a.states.length,b.states.length);
   if(a.states.length)text++;
   for(const [j,src] of a.states.entries()){
     const dst=b.states[j],x=a.words[j],y=b.words[j];count++;
     assert.ok(['active','passed','waiting'].includes(src.status));
     delta.word+=Number(x[0]!==y[0]);
     delta.font+=Number(x.slice(6).join('|')!==y.slice(6).join('|'));
     delta.status+=Number(src.status!==dst.status);
     delta.lyricTime=Math.max(delta.lyricTime,Math.abs(src.t-dst.t));
     delta.opacity=Math.max(delta.opacity,Math.abs(x[5]-y[5]));
     delta.glow=Math.max(delta.glow,Math.abs(src.glow-dst.glow));
     for(let k=1;k<=4;k++)delta.box=Math.max(delta.box,Math.abs(x[k]-y[k]));
   }
 }
 const item={mode,phase,firstMs:rows[0].ms,lastMs:rows.at(-1).ms,inputs:rows.length,accepted:shown.length,framesWithLyrics:text,wordStates:count,delta};
 console.log(item);report.push(item);
}
const {ref}=read('30-30');
for(const name of modes)for(const [k,v] of Object.entries({entry,tape,cadence,ref}))assert.equal(read(name)[k],v);
fs.writeFileSync(root+'summary.json',JSON.stringify({entry,ref,tape,cadence,phaseChecks,report},null,2));
for(const row of report)assert.ok(Object.values(row.delta).every(d=>d===0));
