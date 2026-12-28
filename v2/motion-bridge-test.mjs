// Run from any working directory with node v2/motion-bridge-test.mjs.
// Real local release + host bridge in a disposable, silent, loopback-only Edge.
import {existsSync, readFileSync, mkdirSync, writeFileSync} from 'node:fs';
import {dirname, resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import {createHash} from 'node:crypto';
import assert from 'node:assert/strict';
import {PNG} from 'pngjs';
import {frame} from './fixture.mjs';

process.chdir(resolve(dirname(fileURLToPath(import.meta.url)), '..'));
const root='dist2', out='checks/v2/motion-bridge';
mkdirSync(out,{recursive:true});
process.env.PLUGIN_DIR=root;
const edge=process.env.EDGE_PATH||['C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
  'C:/Program Files/Microsoft/Edge/Application/msedge.exe','/usr/bin/microsoft-edge'].find(existsSync);
assert.ok(edge,'Headless Edge is required');
process.env.CHROME_PATH=edge;
assert.ok(existsSync('v2/bridge-main.js'),'Use the checked host bridge, never regenerate it in a test');
const version=JSON.parse(readFileSync(root+'/plugin.json','utf8')).version;
assert.equal(version,'0.5.3');
const digest=path=>createHash('sha256').update(readFileSync(path)).digest('hex');
const release=digest(root+'/index.html'), bridge=digest('v2/bridge-main.js');
// Source archives contain the exact MIT bridge from the host, not its whole Rust tree.
const hostFile=process.env.AM_LIGHT_BRIDGE_SOURCE||'../hd/am-next/src/plugins/lyrics_webview.rs';
if (existsSync(hostFile)||process.env.AM_LIGHT_BRIDGE_SOURCE) {
  const hostJs=readFileSync(hostFile,'utf8')
    .split('pub const AM_LYRICS_BRIDGE_JS: &str = r####"')[1].split('"####;')[0];
  const normalized=s=>s.replaceAll('\r','').trim();
  assert.equal(normalized(readFileSync('v2/bridge-main.js','utf8')),normalized(hostJs),'stale host bridge');
} else {
  assert.equal(bridge,'ee1ca727c3bb554f4dbc4f1a5ecc3632d8ab730f51159d467cefaab941c7c9e8','archived bridge differs');
}
const {start}=await import('./harness.mjs');

const width=1380,height=664,dpr=2.25;
const row=(startMs,endMs,parts,translation='',extra={})=>({
  text:parts.join(''),startMs,endMs,translation,vocalPart:'primary',...extra,
  words:parts.map((text,i)=>({text,startMs:startMs+i*1000,
    endMs:i===parts.length-1?endMs:startMs+(i+1)*1000})),
});
// No fabricated interlude row. The real Folia parser inserts it at 7.85–12.95.
const lyrics={type:'lyrics',sourceName:'Apple Music 逐词歌词',hasWordSync:true,lines:[
  row(0,3990,['Wake ','each ','morning'],'让晨光醒来'),
  row(4000,7800,['Follow ','the ','light']),
  row(13000,17990,['风','过','云','间'],'A breeze among clouds.',{
    romaji:'Fēng guò yún jiān',bgText:'远方回声',
    bgWords:[{text:'远方回声',startMs:14800,endMs:15800}]}),
  row(18000,23990,['Across ','a ','silver ','sky'],'飞过银色天空'),
]};
const host={displayFps:60,foliaHandwriting:false};
const workers=[],blocked=[],checks=[],shots=[],traces=[];
const h=await start(width,height,{dpr,physical:true,ms:1550,play:false,initial:host,
  wall:Date.now()-1500,lyrics,before:async page=>{
    await page.addInitScript(observe);
    page.on('worker',worker=>workers.push(new URL(worker.url()).pathname));
    await page.route(/\/(?:private\/|stroke-engine\.js|nebbia-strokes\.json)/,route=>{
      blocked.push(new URL(route.request().url()).pathname);return route.abort();
    });
  }});
const p=h.page;
p.setDefaultTimeout(7000);

// Word status is React state, not a DOM class. Follow only committed fibers
// associated with the visible test nodes. No replacement of RAF or page clocks.
function observe(){
  const events=[],samples=[];
  const wordInfo=node=>{
    let f=node[Object.keys(node).find(k=>k.startsWith('__reactFiber$'))];
    if(!f)return null;
    let root=f;
    while(root.return)root=root.return;
    if(root.stateNode?.current!==root&&f.alternate)f=f.alternate;
    for(;f;f=f.return){
      const props=f.memoizedProps;
      if(!props?.word||!props?.currentTime?.get||!props.renderProfile)continue;
      const {word,currentTime,renderProfile}=props;
      return {word:word.text.trim(),start:word.startTime,end:word.endTime,
        state:f.memoizedState?.memoizedState,lookahead:renderProfile.wordLookahead,
        ms:Math.round(currentTime.get()*1000)};
    }
    return null;
  };
  const read=()=>{
    const main=document.querySelector('main.scene');
    const words=Array.from(document.querySelectorAll('main .origin-center.whitespace-nowrap'),wordInfo).filter(Boolean);
    return {wall:Date.now(),active:Number(main?.dataset.active),paused:main?.dataset.paused==='true',
      words,dots:words.filter(x=>/^\.+$/.test(x.word)).length};
  };
  let last='';
  const sample=()=>{
    if(!document.querySelector('main.scene'))return;
    const info=read(),key=[info.active,info.paused,info.dots,...info.words.map(w=>w.word+w.state)].join(':');
    if(key!==last){samples.push({...info,event:events.length});last=key}
  };
  new MutationObserver(sample).observe(document,{
    subtree:true,childList:true,attributes:true,attributeFilter:['data-active','data-paused']});
  const subscribe=()=>{
    window.AMLyrics.onClock(c=>events.push({type:'clock',ms:c.anchorPosMs,stamp:c.anchorUnixMs,wall:Date.now()}));
    window.AMLyrics.onAudioFrame(f=>{
      if(f?.seq)events.push({type:'binary',ms:f.positionMs,seq:f.seq,stamp:f.sampleUnixMs,flags:f.flags,wall:Date.now()});
    });
  };
  window.__motionTest={read,events,samples,subscribe};
}
const inspect=()=>p.evaluate(()=>window.__motionTest.read());
const settle=()=>p.evaluate(()=>new Promise(done=>requestAnimationFrame(()=>requestAnimationFrame(()=>done()))));
const waitLine=(index,paused)=>p.waitForFunction(([i,s])=>{
  const main=document.querySelector('main.scene');
  return Number(main?.dataset.active)===i&&main.dataset.paused===String(s);
},[index,paused]);
async function push(fn){
  const before=await p.evaluate(()=>window.__motionTest.events.length);
  fn();
  await p.waitForFunction(n=>window.__motionTest.events.length>n,before);
  return p.evaluate(n=>window.__motionTest.events[n],before);
}
const binary=(pos,play,stamp)=>push(()=>h.binary(pos,play,stamp));
const anchor=(pos,play,stamp=Date.now())=>push(()=>h.send({...frame(pos,play),...host,anchorUnixMs:stamp}));
const target=(info,word)=>info.words.find(w=>w.word===word&&w.state==='active');
async function firstWord(i,word,source){
  const first=await p.evaluate(([index,word])=>window.__motionTest.samples.find(s=>
    s.active===index&&s.words.some(w=>w.word===word)),[i,word]);
  assert.ok(first,source+' has no matching first row commit');
  const glyph=first.words.find(w=>w.word===word);
  assert.equal(glyph.state,'active',source+' first committed word at '+glyph.ms+' ms');
  assert.ok(glyph.ms>=(glyph.start-glyph.lookahead)*1000&&glyph.ms<=glyph.end*1000);
  checks.push(source+' first committed word is active');
  return {ms:glyph.ms,wall:first.wall};
}
async function verifyWord(name,i,paused,word,position){
  await waitLine(i,paused);
  await p.waitForFunction(w=>window.__motionTest.read().words.some(x=>x.word===w&&x.state==='active'),word);
  const info=await inspect(), part=target(info,word);
  assert.ok(part&&part.state==='active',name+': missing active word '+word);
  if(position!=null)assert.equal(part.ms,position,name);
  traces.push({name,i,paused,word,ms:part.ms});checks.push(name);
  return info;
}
async function shot(name){
  const file=out+'/'+name+'.png';
  const image=PNG.sync.read(await p.screenshot({path:file,scale:'device',timeout:10000}));
  assert.deepEqual([image.width,image.height],[width*dpr,height*dpr]);
  shots.push({name,width:image.width,height:image.height});
  return image;
}
async function report(error){
  const probe=await p.evaluate(()=>{const q=window.__motionTest;return q&&{events:q.events,samples:q.samples,current:q.read()}}).catch(()=>null);
  const data={version,release,bridge,width,height,dpr,checks,traces,shots,workers,blocked,probe,
    hostCommands:h.out,external:h.external,errors:h.err,error:error?.message};
  writeFileSync(out+'/motion.json',JSON.stringify(data,null,2));
  return data;
}
try {
  await waitLine(0,true);
  await p.evaluate(()=>window.__motionTest.subscribe());
  await verifyWord('paused first snapshot',0,true,'each',1550);
  await firstWord(0,'each','paused');
  assert.deepEqual(await p.evaluate(()=>{
    const a=document.querySelector('main.scene');
    return [innerWidth,innerHeight,devicePixelRatio,a.dataset.mode,a.hasAttribute("data-preset"),a.dataset.fps];
  }),[width,height,dpr,'classic',false,'60']);
  let stamp;
  const first=await push(()=>{stamp=Date.now()-165;h.binary(3930,true,stamp)});
  assert.equal(first.stamp,stamp);
  await verifyWord('AMT1 advances across the next line',1,false,'Follow');
  const committed=await firstWord(1,'Follow','AMT1');
  // Delivery and commit times bound the first visible playhead, allowing
  // a few milliseconds for wall/monotonic clock quantization in Edge.
  assert.ok(first.wall-stamp>=150&&first.wall-stamp<=360);
  assert.ok(committed.ms>=3930+first.wall-stamp-4&&committed.ms<=3930+committed.wall-stamp+4);
  traces.push({name:'AMT1 delivery and first row commit',raw:3930,age:first.wall-stamp,ms:committed.ms});
  checks.push('AMT1 compensates measured delivery delay exactly once');
  const pause=await binary(5550,false,Date.now());
  await verifyWord('pause inside an English word',1,true,'the',5550);
  await anchor(18120,false,pause.stamp-4);await settle();
  await verifyWord('earlier JSON seek cannot override AMT1 pause',1,true,'the',5550);
  await p.waitForTimeout(480);await verifyWord('pause holds',1,true,'the',5550);
  const expired=await binary(18050,true,Date.now()-390);await settle();
  assert.ok(expired.stamp>pause.stamp&&expired.wall-expired.stamp>360);
  await verifyWord('expired playing packet cannot override pause',1,true,'the',5550);
  const seek=await anchor(14500,false);
  await verifyWord('forward seek while paused',3,true,'过',14500);
  await firstWord(3,'过','Chinese seek');
  await binary(1050,false,seek.stamp-4);await settle();
  await verifyWord('earlier paused AMT1 ignored after JSON seek',3,true,'过',14500);
  await binary(320,false,Date.now());await verifyWord('backward seek while paused',0,true,'Wake',320);
  await binary(350,true,Date.now());await verifyWord('resume',0,false,'Wake');
  const before=await p.evaluate(()=>window.__motionTest.events.length);
  const t=Date.now();
  h.binary(6340,true,t);
  h.binary(4370,true,t-4);
  await p.waitForFunction(n=>window.__motionTest.events.length>=n+2,before);
  await settle();
  const [current,stale]=await p.evaluate(n=>window.__motionTest.events.slice(n),before);
  assert.equal(current.stamp-stale.stamp,4);
  assert.ok(stale.wall-stale.stamp<360,'late sample should be fresh enough to test ordering');
  const resumed=await inspect();
  assert.equal(resumed.active,1);
  assert.ok(target(resumed,'light')?.ms>=6340,'fresh but superseded frame rewound playhead');
  checks.push('AMT1 frame only 4 ms older cannot rewind to an earlier word on the same row');
  const legacy=await binary(6150,false);
  assert.equal(legacy.stamp,0);
  await verifyWord('legacy binary with zero padding',1,true,'light',6150);
  await binary(18600,true);await verifyWord('legacy binary forward seek',4,false,'Across');
  await firstWord(4,'Across','legacy');
  await binary(680,false);await verifyWord('legacy binary pause and backward seek',0,true,'Wake',680);
  await binary(5620,false,Date.now());await verifyWord('clear English row',1,true,'the',5620);
  await p.waitForTimeout(740);
  assert.ok(!(await p.locator('main').innerText()).includes('A breeze among clouds.'));
  await shot('clear-english-225');
  await binary(10100,false,Date.now());await waitLine(2,true);
  await p.waitForTimeout(740);
  const interlude = await p.locator('main .whitespace-nowrap').evaluateAll(nodes=>nodes.map(n=>{
    const box=n.getBoundingClientRect();
    return {text:n.innerText.trim(),width:box.width,height:box.height,opacity:Number(getComputedStyle(n).opacity)};
  }));
  const visibleDots=interlude.filter(w=>w.width>0&&w.height>0&&w.opacity>0);
  assert.ok(visibleDots.length && visibleDots.map(d=>d.text).join('').replace(/\s/g,'').match(/^\.{6,}$/),
    'Folia interlude must use the original timed words '+JSON.stringify(interlude));
  assert.equal(await p.locator('.interlude').count(),0);
  checks.push('original animated interlude, no substitute');
  await shot('interlude-225');
  await binary(16100,false,Date.now());
  await verifyWord('clear Chinese row',3,true,'间',16100);
  await p.waitForTimeout(740);
  await p.getByText('A breeze among clouds.',{exact:true}).first().waitFor();
  await shot('clear-chinese-225');
  await p.locator('.chip').click();
  assert.equal(await p.locator('.provenance').innerText(),'Apple Music · 逐字');
  assert.equal(await p.locator('[data-hand=on]').isChecked(),false);
  checks.push('Apple Music exact-word source and handwriting off');
  await shot('apple-source-225');
  assert.equal(await p.locator('audio,video,.recovery').count(),0);
  assert.deepEqual([workers,blocked,h.err,h.out,h.external],[[],[],[],[],[]]);
  assert.equal(release,digest(root+'/index.html'),'rebuild during test');
  assert.equal(bridge,digest('v2/bridge-main.js'),'bridge changed during test');
  checks.push('no worker, model, media, remote connection, host command or page error');
  await report();
  console.log(JSON.stringify({version,checks:checks.length,shots,workers,dots:visibleDots.length}));
}catch(error){
  const data=await report(error);
  console.error(JSON.stringify({checks,err:h.err,probe:data.probe?.current}));
  throw error;
}finally{await h.close()}
