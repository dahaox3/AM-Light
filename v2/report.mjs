import fs from 'node:fs';
import path from 'node:path';
import {createHash} from 'node:crypto';
import {PNG} from 'pngjs';
import {createCanvas,loadImage} from '@napi-rs/canvas';
import {zipSync} from 'fflate';
const out=process.env.FOLIA_OUT||'export';
fs.mkdirSync(out,{recursive:true});
const lab='checks/v2/';
const suffix=process.env.FOLIA_TAKE_SUFFIX||'';
if(!/^[a-zA-Z0-9-]*$/.test(suffix))throw Error('Invalid capture set name');
const sources=['normalFinal','handFinal','handType','handKai'].map(x=>x+suffix);
const titles=['普通流光','逐笔手写','手写文字层','楷体手写'];
const variants=[],snaps=[],all={};
const hash=b=>createHash('sha256').update(b).digest('hex');
const forWeb=(file,mime='image/png')=>'data:'+mime+';base64,'+file.toString('base64');
const entry=hash(fs.readFileSync('dist2/index.html'));
const tapeSha256=hash(fs.readFileSync('v2/tape.mjs'));
const pack=JSON.parse(fs.readFileSync('dist2/plugin.json','utf8'));
function save(name,data){all[name]=Buffer.from(data)}
const refs=new Map();
function material(img){
 const key=hash(img);
 if(!refs.has(key)){refs.set(key,snaps.length);snaps.push(forWeb(img))}
 return refs.get(key);
}
let officialDigest;
for(let k=0;k<sources.length;k++){
 const key=sources[k],root=lab+'take-'+key+'/';
 const js=JSON.parse(fs.readFileSync(root+'summary.json')),stats=js.stats;
 if(js.every!==1||js.err.length||js.refErr.length||js.commands||js.external||stats.length!==js.frames||!stats.every(s=>s.delta))throw Error(key+' invalid');
 officialDigest??=js.digest;
 if(!/^[\da-f]{64}$/.test(officialDigest)||js.digest!==officialDigest)throw Error('Inconsistent Folia reference');
 const proof=root+'release.sha256';
 if(!fs.existsSync(proof)&&!js.entrySha256)throw Error('No build fingerprint for '+key);
 if((fs.existsSync(proof)&&fs.readFileSync(proof,'utf8').trim()!==entry)||js.frames!==(k===3?269:1440)||js.w!==960||js.height!==540||js.fps!==60||js.version!=='0.8.6'||js.startMs!==0)throw Error('Incompatible captures for '+key);
 if(js.entrySha256&&js.entrySha256!==entry)throw Error('Capture from a different plugin');
 if(js.tapeSha256!==tapeSha256||stats.some(s=>s.glow===undefined)||!stats.some(s=>s.ramp))throw Error('Recapture '+key+' with the current virtual timeline');
 if(!stats.every(row=>row.same&&row.box!==null&&row.inkMatch))throw Error(key+' has mismatched text or ink signatures');
 js.entrySha256=entry;js.pluginVersion=pack.version;
 const diff=stats.filter(s=>s.delta.any>0),max=Math.max(...stats.map(s=>s.delta.max));
 const table=JSON.parse(fs.readFileSync(root+'table.json'));
 const selected=[...new Set([39,68,102,155,241,270,493,793,981,1110,1248,1378,...diff.slice().sort((a,b)=>b.delta.mae-a.delta.mae).slice(0,3).map(d=>d.i)])].filter(i=>i<stats.length).sort((a,b)=>a-b);
 const keys=selected.map(i=>{
  const s=stats[i];
  const a=fs.readFileSync(root+String(i).padStart(4,'0')+'-a.png'),b=fs.readFileSync(root+String(i).padStart(4,'0')+'-b.png');
  const x=PNG.sync.read(a).data,y=PNG.sync.read(b).data;
  let count=0;
  for(let j=0;j<x.length;j+=4)if(x[j]!==y[j]||x[j+1]!==y[j+1]||x[j+2]!==y[j+2])count++;
  if(count!==s.delta.any)throw Error('capture/metrics mismatch');
  return {i,a:material(a),b:material(b)};
 });
 let overlap=0;
 let scanned=0;
 const boxes=diff.map(s=>{
  const i=s.i;
  const [x,y]=['a','b'].map(f=>PNG.sync.read(fs.readFileSync(root+String(i).padStart(4,'0')+'-'+f+'.png')).data);
  const rects=table[i].a.words;
  let x0=js.w,x1=-1,y0=js.height,y1=-1,changed=0;
  for(let m=0;m<x.length;m+=4){
   if(x[m]===y[m]&&x[m+1]===y[m+1]&&x[m+2]===y[m+2])continue;
   const a=m/4%js.w,b=Math.floor(m/(4*js.w));
   if(rects.some(w=>a>=w[1]&&a<w[1]+w[3]&&b>=w[2]&&b<w[2]+w[4]))overlap++;
   x0=Math.min(a,x0);x1=Math.max(a,x1);y0=Math.min(b,y0);y1=Math.max(b,y1);changed++;
  }
  if(changed!==s.delta.any)throw Error(key+' changed on frame '+i);
  if(++scanned%240===0)console.log(key,'verified differing screenshots',scanned);
  return [i,changed,[x0,y0,x1,y1]];
 });
 const csv=['frame,time_ms,identical,changed_pixels,max_channel_delta,RGB_MAE,pixels_gt8,active_word_boxes,box_max_error_px,same_text,svg_masks_reference,svg_masks_port,svg_signatures_match,glow_alpha_max_error,glow_in_transition'];
 for(const row of stats)csv.push([row.i,row.t,!row.delta.any,row.delta.any,row.delta.max,row.delta.mae,row.delta.gt8,row.a,row.box,row.same,row.masks[0],row.masks[1],row.inkMatch,row.glow,row.ramp].join(','));
 save(key+'.csv',csv.join('\r\n')+'\r\n');save(key+'.json',JSON.stringify({...js,boxes,overlap},null,1));
 const result={title:titles[k],key,keys,frames:js.frames,exact:stats.length-diff.length,changed:diff.reduce((n,s)=>n+s.delta.any,0),max,overlap,maskFrames:stats.filter(s=>s.masks[0]>0).length,maskMismatch:stats.filter(s=>!s.inkMatch).length,boxMax:Math.max(...stats.map(s=>s.box)),boxes,series:stats.map(s=>[s.t,s.delta.any,s.delta.max,s.box,s.masks[0],s.inkMatch,s.glow])};
 result.glowRampFrames=stats.filter(s=>s.ramp).length;
 result.glowDiff=stats.filter(s=>s.glow!==0).length;
 result.glowMax=stats.every(s=>s.glow!==null)?+Math.max(...stats.map(s=>s.glow)).toFixed(4):null;
 result.mean=stats.reduce((n,s)=>n+s.delta.mae,0)/js.frames;
 result.largePct=stats.reduce((n,s)=>n+s.delta.gt8,0)*100/(js.frames*js.w*js.height);
 result.nonEmpty=stats.filter(s=>s.a>0).length;
 result.same=stats.filter(s=>s.same).length;
 result.opacityMax=Math.max(...table.flatMap(s=>s.a.words.map((w,i)=>Math.abs(w[5]-s.b.words[i][5]))));
 result.fontMismatch=table.filter(s=>s.a.words.some((w,i)=>w.slice(6).join('|')!==s.b.words[i].slice(6).join('|'))).length;
 save(key+'-words.json',JSON.stringify(table.map(f=>({frame:f.i,ms:f.t,reference:f.a.words,plugin:f.b.words,referenceGlow:f.a.glow,pluginGlow:f.b.glow}))));
 save(key+'-metrics.json',JSON.stringify({...result,keys:undefined,series:undefined,boxes:undefined},null,2));
 variants.push(result);
 console.log(key,result.frames,result.exact,result.changed,result.maskFrames,result.boxMax,result.overlap);
}
const modeNames='流光 云阶 倾诉 莫奈 绘光 回环 群唱 商籁 时计 镜台 凝彩 花火 静止 隐喻 町景 调谐 心象 浮名 米偌 雾笺'.split(' ');
const modeKeys='classic partita tilt monet lumiere claddagh cappella sonnet pendolo diorama tempera hanabi still metaphor machi tune cadenza fume miro nebbia'.split(' ');
const modes=[];
for(let i=0;i<modeNames.length;i++){
 const input=await loadImage(fs.readFileSync(lab+'m-'+modeKeys[i]+'.png'));
 const c=createCanvas(520,296),g=c.getContext('2d');
 g.imageSmoothingQuality='high';g.drawImage(input,0,0,520,296);
 const key=modeKeys[i],root=lab+'style-audit/'+key;
 const raw=fs.readFileSync(root+'.json'),audit=JSON.parse(raw);
 if(audit.entry!==entry||audit.ref!==officialDigest||audit.tapeSha256!==tapeSha256||audit.mode!==key||audit.active[0]!==key||audit.active[2]||audit.errors.some(a=>a.length)||audit.external||audit.cmds)throw Error('Invalid style capture '+key);
 if(audit.width!==800||audit.height!==450||audit.fps!==30||audit.frames.map(f=>f.i).join()!=='18,33,52,68,84,100,112')throw Error('Incomplete sample '+key);
 save('style-'+key+'.json',raw);
 const frames=audit.frames.map(f=>{
  const imgs=[0,1].map(n=>fs.readFileSync(root+'-'+f.i+'-'+n+'.png'));
  const [a,b]=imgs.map(buf=>PNG.sync.read(buf));
  if([a,b].some(p=>p.width!==800||p.height!==450))throw Error('Wrong size '+key);
  let total=0,changed=0;
  for(let p=0;p<a.data.length;p+=4){
   const r=Math.abs(a.data[p]-b.data[p]),g=Math.abs(a.data[p+1]-b.data[p+1]),v=Math.abs(a.data[p+2]-b.data[p+2]);
   total+=r+g+v;
   if(Math.max(r,g,v)>8)changed++;
  }
  if(f.ms!==Math.round(f.i*1000/30)||+((total/(3*800*450)).toFixed(4))!==f.mae||changed!==f.pixels)throw Error('Check style data '+key+' '+f.i);
  return {i:f.i,ms:f.ms,mae:f.mae,large:changed,exact:total===0,a:material(imgs[0]),b:material(imgs[1])};
 });
 modes.push({name:modeNames[i],key,preview:forWeb(c.toBuffer('image/webp',90),'image/webp'),frames});
}
// The ungated startup run is a separate diagnostic, not a measurement of
// elapsed real time or frame-by-frame visual alignment after shader warm-up.
let cold;
const coldKey=lab+'style-cold/nebbia';
if(fs.existsSync(coldKey+'.json')){
 const raw=fs.readFileSync(coldKey+'.json'),cs=JSON.parse(raw);
 if(cs.entry===entry&&cs.ref===officialDigest&&cs.tapeSha256===tapeSha256&&cs.mode==='nebbia'&&!cs.readyAt&&!cs.active[2]&&!cs.errors.some(e=>e.length)&&!cs.external&&!cs.cmds&&cs.frames.length===7){
  save('cold-nebbia.json',raw);
  const peak=cs.frames.reduce((a,b)=>b.mae>a.mae?b:a);
  if(![18,33,52,68,84,100,112].includes(peak.i))throw Error('Wrong cold sample index');
  cold={ms:peak.ms,mae:peak.mae,a:material(fs.readFileSync(coldKey+'-'+peak.i+'-0.png')),b:material(fs.readFileSync(coldKey+'-'+peak.i+'-1.png'))};
 }
}
const read=(name,source=name)=>{
 const path=lab+source+'.json';
 if(!fs.existsSync(path))return null;
 const raw=fs.readFileSync(path), parsed=JSON.parse(raw);
 if(['preflight','installed'].includes(name)&&parsed.entrySha256!==entry)return null;
 if(name==='motion'&&parsed.release!==entry)return null;
 if(name==='startup'&&parsed.meta.builds.current.sha256!==entry)return null;
 save(name+'.json',raw);
 return parsed;
};
for(const name of ['panels','results','ink','preflight','installed','immersive','quality'])read(name);
const clock=read('clock'),bridge=read('bridge');
const motion=read('motion','motion-bridge/motion'), startup=read('startup','startup-qa/startup');
const sharp=read('sharp','word-qa/result');
let cadence;
const cdir=lab+'cadence-samples/';
if(fs.existsSync(cdir+'summary.json')){
 const sum=JSON.parse(fs.readFileSync(cdir+'summary.json'));
 if(sum.entry===entry&&sum.ref===officialDigest&&sum.tape===tapeSha256&&sum.cadence===hash(fs.readFileSync('v2/cadence.mjs'))){
  const modes=['30-30','60-60','120-120','60-30'];
  if(sum.report.map(q=>q.mode).join()!==modes.join())throw Error('Missing cadence group');
  for(const group of sum.report){
   const raw=fs.readFileSync(cdir+group.mode+'.json'),cap=JSON.parse(raw);
   if(cap.entry!==entry||cap.ref!==officialDigest||cap.tape!==tapeSha256||cap.cadence!==sum.cadence||cap.errors||cap.external||cap.commands||cap.rows.length!==group.inputs||Object.values(group.delta).some(v=>v!==0))throw Error('Invalid cadence proof');
   save('cadence-'+group.mode+'.json',raw);
  }
  save('cadence-summary.json',fs.readFileSync(cdir+'summary.json'));
  cadence=sum.report;
 }
}
const data={variants,modes,cold,officialDigest,cadence,clock,bridge,entry,tapeSha256,version:pack.version,sharp:sharp?.summary,snaps,motion:motion?.checks.length,startup:startup?.summary};
const html=fs.readFileSync('v2/report-template.html','utf8').replace('/*CAPTURES*/',()=>JSON.stringify(data).replace(/</g,'\\u003c'));
fs.writeFileSync(path.join(out,'Folia-流光逐帧报告.html'),html);
fs.writeFileSync(path.join(out,'Folia-逐帧原始数据.zip'),zipSync(all,{level:7}));
console.log('images',snaps.length,'bytes',Buffer.byteLength(html));
