import assert from 'node:assert/strict';
import {existsSync,readFileSync,writeFileSync as write,mkdirSync} from 'node:fs';
import {runInNewContext} from 'node:vm';
import {mapLines,trackIdentity,coverFor,bands} from './adapter.mjs';
import {frame,track,lyrics} from './fixture.mjs';
// Bundle real upstream sources for node tests using the same @folia alias as Vite.
import {rolldown} from 'rolldown';
import path from 'node:path';
const root=path.resolve(existsSync('upstream/src')?'upstream/src':'../folia/src');
const bundle=await rolldown({input:'test-entry',resolve:{alias:{'@folia':root}},
  plugins:[{
    name:'clock-test',
    resolveId(id){
      if(id==='test-entry')return path.resolve('v2/__test_clock.ts');
      if(id.endsWith('/i18n/config'))return path.resolve('v2/__test_locale.ts');
    },
    load(id){
      if(id.endsWith('__test_clock.ts'))return `
        export {FoliaTransport} from './folia-clock';
        export {createExternalClock} from '@folia/services/onlineMusic/externalClock';
        export {readIncomingLyricClock} from '@folia/components/app/playback/bridges/incomingLyricClock';`;
      if(id.endsWith('__test_locale.ts'))return 'export default {t:(s)=>s}';
    }
  }]});
const {output:[result]}=await bundle.generate({format:'es'});
await bundle.close();
for(const file of ['externalClock.ts','hifiClock.ts','incomingLyricClock.ts','appPlaybackHelpers.ts'])
 assert.ok(Object.keys(result.modules).some(id=>path.basename(id)===file),file);
const {FoliaTransport,createExternalClock,readIncomingLyricClock}=await import(
  'data:text/javascript;base64,'+Buffer.from(result.code).toString('base64'));
const findActive=(lines,sec)=>readIncomingLyricClock(sec,0,lines).lineIndex;
// Existing test fixtures express the bridge protocol in milliseconds.
const readMs=(clock,t)=>Math.round(clock.read(t)*1e9)/1e6;
let tests=0;
const check=(cond,msg)=>{assert.ok(cond,msg);tests++};
const eq=(actual,expected)=>{assert.deepEqual(actual,expected);tests++};
const c=new FoliaTransport(),epoch=1700000000000;
const snap=(p,t,play=true,age=0,extra={})=>c.clock({...frame(p,play),anchorUnixMs:epoch+t-age,acousticLatencyMs:37,...extra},t,epoch+t);
const push=(p,t,play=true)=>c.frame({positionMs:p,flags:play?1:0,durationMs:24000,sampleUnixMs:epoch+t},t,epoch+t);
snap(6000,0,false);eq(readMs(c,1200),6000);
snap(6000,100,true);eq(readMs(c,180),6080);
push(6200,300);eq(readMs(c,302),6202);
push(19123,316);eq(readMs(c,316),19123);push(420,332);eq(readMs(c,332),420);
push(437,348,false);eq(readMs(c,990),437);push(7982,1000,false);eq(readMs(c,1350),7982);
push(8000,1360);eq(readMs(c,5000),9000);
push(9100,5001);eq(readMs(c,5001),9100);
for(const t of [5017,5033,5049,5065])push(9100,t);
eq(readMs(c,5600),9699);eq(readMs(c,6100),10100);
push(9160,5081);eq(readMs(c,5085),9180);
snap(100,5081,true,225);eq(readMs(c,5085),9180);
push(23990,5200);eq(readMs(c,5230),24000);
c.reset();eq(readMs(c,0),0);snap(5220,200,true,12);eq(readMs(c,200),5232);
snap(4300,202,true,21);eq(readMs(c,203),5235);
snap(6200,233,true,0,{playbackRate:1.25});eq(readMs(c,333),6325);
push(-5,540);push(NaN,550);eq(readMs(c,333),6325);
// Distinguish an old binary packet from a genuine new anchor, including
// the first rendered frame after a busy UI thread, seek or clock correction.
{
 const a=new FoliaTransport();
 const stamped=(ms,t,age=0,play=true)=>a.frame({flags:play?1:0,positionMs:ms,
   durationMs:24000,sampleUnixMs:epoch+t-age},t,epoch+t);
 stamped(6000,130,130);eq(readMs(a,135),6135);
 stamped(6140,153,13);eq(readMs(a,155),6155);
 stamped(6200,300,218);eq(readMs(a,300),6300);
 a.clock({...frame(15000,false),anchorUnixMs:epoch+305},310,epoch+310);
 stamped(6310,324,34);eq(readMs(a,410),15000);eq(a.playing,false);
 stamped(1200,415,55,false);eq(readMs(a,525),1200);
 stamped(7000,535,70);eq(readMs(a,536),7071);
 stamped(90,1000,551);eq(readMs(a,1000),7535); // older than the accepted sample
 stamped(0,1100,80);eq(readMs(a,1100),80);
 stamped(0,1170,65);eq(readMs(a,1200),180);
 a.frame({flags:1,positionMs:4080,sampleUnixMs:epoch-10050},1300,epoch-10000);
 eq(readMs(a,1300),4130);
}
// A real seek must land on the first stamped binary even if a small step
// would otherwise be smoothed. The clock and audio watches can race.
for(const hz of [60,120,160,240])for(const binaryFirst of [false,true]){
 const a=new FoliaTransport();
 a.track(track,0);
 const send=(p,t,serial,play=true,age=0)=>{
   const sampleUnixMs=epoch+t-age;
   const binary=()=>a.frame({flags:play?1:0,positionMs:p,durationMs:24000,sampleUnixMs,seekSerial:serial},t,epoch+t);
   const json=()=>a.clock({...frame(p,play),anchorUnixMs:sampleUnixMs,displayFps:hz},t,epoch+t);
   if(binaryFirst){binary();json()}else{json();binary()}
 };
 const at=i=>Math.round(i*1000/hz);
 send(7975,0,0);
 send(8006,at(1),1);eq(readMs(a,at(1)),8006);
 send(7980,at(2),2);eq(readMs(a,at(2)),7980);
 send(7994,at(3),5,true,2);eq(readMs(a,at(3)),7996); // coalesced, 2 ms delivery
 send(7994,at(4),6,true,1);eq(readMs(a,at(4)),7995); // same target, new jump
 send(8003,at(5),7,false);eq(a.playing,false);eq(readMs(a,at(6)),8003);
 send(7999,at(6),8,false);eq(readMs(a,at(7)),7999);
 send(8000,at(7),8);eq(readMs(a,at(8)),8000+at(8)-at(7));
 eq(a.seekSerial,8);
 eq(a.track({...track,title:'Another'},at(9)),true);eq(a.seekSerial,0);
}
{
 const a=new FoliaTransport();
 const put=(p,t,serial,age=0,play=true)=>a.frame({flags:play?1:0,positionMs:p,seekSerial:serial,
   sampleUnixMs:epoch+t-age,durationMs:24000},t,epoch+t);
 put(4000,0,0);put(4050,20,0);eq(readMs(a,20),4050); // pre-extension AMT1
 put(4051,21,0xfffffffe);eq(readMs(a,21),4051);
 put(4101,41,0xfffffffe);eq(readMs(a,41),4101); // no second interpolation stage
 put(4065,42,0xffffffff);put(4054,43,1);eq(readMs(a,43),4054); // wrap skips zero
 put(1000,44,0xffffffff,1,false);eq(readMs(a,44),4055); // equal stamp, old seek
 put(1000,45,0);eq(readMs(a,45),4056);
 put(1000,46,2,8);eq(a.seekSerial,1); // stale stamp cannot consume a new serial
 put(1000,47,2,-33);eq(a.seekSerial,1);
 put(1000,48,2,NaN);eq(a.seekSerial,1);
 put(1000,49,1.5);eq(a.seekSerial,1);
 put(1000,500,2,401);eq(a.seekSerial,1);
 put(1000,501,2,401,false);eq(a.playing,true);eq(a.seekSerial,1);
 put(4054,502,2);eq(readMs(a,502),4054);eq(a.seekSerial,2);
 put(4054,560,2);eq(readMs(a,560),4112);
 put(4054,561,3);eq(readMs(a,564),4057);
 a.reset();put(500,0,0);put(550,20,0);eq(readMs(a,20),550);
}
// Exercise the host's real subscribe/replay behavior in memory. No HTTP.
// browser or sockets. The faux socket only receives events from this test.
{
 const window={location:{search:'?token=fixture',host:'fixture.invalid',protocol:'http:'},addEventListener(){}};
 let socket;
 class LocalSocket{constructor(){socket=this}}
 const source=new URL('../../hd/am-next/src/plugins/lyrics_webview.rs',import.meta.url);
 const bridge=existsSync(source)
   ?readFileSync(source,'utf8').split('pub const AM_LYRICS_BRIDGE_JS: &str = r####"')[1].split('"####;')[0]
   :readFileSync(new URL('./bridge-main.js',import.meta.url),'utf8');
 runInNewContext(bridge,{
   window,WebSocket:LocalSocket,URLSearchParams,ArrayBuffer,Date:{now:()=>epoch+1500}
 });
 const api=window.AMLyrics,send=m=>socket.onmessage({data:JSON.stringify(m)});
 const received=[],changes=[];
 c.reset();
 api.onTrack(tr=>{received.push('track');changes.push(c.track(tr,1500))});
 api.onLyrics(()=>{received.push('lyrics');c.beforeTrack=null});
 api.onClock(v=>{received.push(v.type||'placeholder');c.clock(v,1500,epoch+1500)});
 api.onTheme(()=>received.push('theme'));
 eq(c.have,false);
 const snapshot=(title,pos,at)=>{
   send({...frame(pos,false),anchorUnixMs:epoch+at});
   send({...track,title});send({type:'theme'});send(lyrics);
 };
 snapshot(track.title,8450,0);
 eq(received,['placeholder','clock','track','theme','lyrics']);eq(readMs(c,1600),8450);
 send({...track,album:''});send({...track,artist:' folia ',album:'补全专辑',title:' '+track.title});
 eq(changes,[true,false,false]);eq(readMs(c,1700),8450);
 snapshot('新歌',10200,120);
 eq(changes.at(-1),true);eq(readMs(c,1900),10200);eq(c.playing,false);
 send({...track,title:'第三首'});eq(c.have,false);
 const samples=[];
 api.onAudioFrame(f=>samples.push([f.sampleUnixMs,f.seekSerial,f.spectrum[0],f.waveform[13]]));
 const data=new ArrayBuffer(256),d=new DataView(data);
 d.setUint32(0,0x414d4c4b);d.setUint16(4,1,true);
 d.setFloat64(56,epoch+500,true);d.setUint32(64,0x31544d41,true);
 d.setFloat32(72,.25,true);d.setFloat32(252,-.5,true);
 for(const serial of [0,0x1234abcd,0xffffffff]){
   d.setUint32(68,serial,true);socket.onmessage({data});
   eq(samples.at(-1),[epoch+500,serial,.25,-.5]);
 }
 d.setUint32(64,0,true);socket.onmessage({data});
 eq(samples.at(-1),[0,0,.25,-.5]); // reused object must not retain AMT1 fields
}
// Host selection prefers a waiting clock over a waiting track. A different
// duration, intervening audio or old event must not leak into the next song.
c.reset();c.track(track,0);snap(15000,150,false);
eq(c.track({...track,title:'A',durationMs:19000},151),true);eq(c.have,false);
snap(11000,160,false);push(12000,162,false);
eq(c.track({...track,title:'B'},164),true);eq(c.have,false);
snap(6000,200,false);eq(c.track({...track,title:'C'},400),true);eq(c.have,false);
snap(6000,401,false);eq(readMs(c,500),6000);
// New hosts report the exact stopped position. Before the first paused
// binary, the anchor must win even if it looks like a legacy extrapolation.
for(const binaryFirst of [false,true]){
 c.reset();snap(7900,0,true,0,{displayFps:120,acousticLatencyMs:0});push(7985,100);
 if(binaryFirst)push(8017,118,false);
 snap(8020,120,false,0,{displayFps:120,acousticLatencyMs:0});
 eq(readMs(c,121),8020);eq(readMs(c,280),8020);eq(c.playing,false);
}
// A legacy host may report a different pause position. Only the original
// external clock holds a late sample. Never subtract latency again.
for(const binaryFirst of [true,false]){
 c.reset();snap(7900,0,true,0,{acousticLatencyMs:190});push(8000,100);
 if(binaryFirst)push(8010,110,false);
 snap(7830,120,false,0,{acousticLatencyMs:0});
 eq(c.playing,false);eq(readMs(c,120),binaryFirst?7830:8020);
 push(8010,121,false);eq(readMs(c,500),8010);
 snap(7985,125,false);eq(readMs(c,500),7985); // small paused seek crosses the 8s line
 snap(16500,130,false);eq(readMs(c,500),16500);
 snap(16600,140,true);eq(readMs(c,141),16601);
}
c.reset();snap(7900,0,true,0,{acousticLatencyMs:190});push(8000,100);
snap(1900,120,false);eq(c.playing,false);eq(readMs(c,300),1900); // real seek and pause together
c.reset();snap(7900,0,true,0,{acousticLatencyMs:190});snap(7830,120,false);
eq(c.playing,false);eq(readMs(c,300),8020); // Folia holds the last visible position at pause
const a=mapLines(lyrics);
eq(a.length,6);eq(a[1].fullText,'沿着微光出发');eq(a[1].words.length,6);
eq(a[1].words[2].emphasized,true);
eq(a[1].translation,lyrics.lines[1].translation);eq(a[1].romanization,lyrics.lines[1].romaji);
eq(a[3].agentId,'v2');eq(a[4].backgroundVocal.text,'轻一点');eq(a[4].backgroundVocal.words.length,1);
eq(findActive(a,7.2),1);eq(findActive(a,8),2);eq(findActive(a,23.999),-1);
const b=mapLines({lines:[null,{text:'Later',startMs:3000,endMs:4800},{text:'',startMs:2000},{text:'First',startMs:1000,endMs:3900},{text:'Late',startMs:NaN}]});
eq(b.length,2);eq(b[0].fullText,'First');eq(b[1].words.length,1);check(b[0].estimatedWordTiming,'line timing only');eq(findActive(b,3.1),1);eq(findActive(b,.5),-1);
eq(mapLines(null),[]);eq(mapLines({lines:[{startMs:1,words:[{text:'Hello',startMs:1,endMs:3}]}]})[0].fullText,'Hello');
eq(trackIdentity(track),trackIdentity({...track,coverUrl:'/cover?v=2'}));check(trackIdentity(track)!==trackIdentity({...track,album:'Alternate'}),'album identity');
const url='http://127.0.0.1:3377/';
eq(coverFor({coverUrl:'/cover?v=2'},url),url+'cover?v=2');
for(const coverUrl of ['https://www.example.org/x','javascript:1','/other','data:text/html,test','//127.0.0.1:999/cover'])eq(coverFor({coverUrl},url),'');
// Replay the two transports through Folia itself as the oracle. Include
// duplicate progress, a small backwards seek, long stall and pause/resume.
for(const useFrame of [true,false]){
  const input=new FoliaTransport(),native=createExternalClock();
  let last=0;
  for(const [t,p,serial,playing,age] of [
    [0,220,0,true,0],[200,420,0,true,0],[250,430,0,true,4],[400,430,0,true,2],
    [1300,430,0,true,0],[2100,1800,0,false,0],[4600,1300,1,false,0],
    [7700,1300,1,true,2],[8100,1699,1,true,1],[8200,1430,2,true,1],
    [8360,1370,3,true,8],[8560,1600,3,true,0],[8650,1900,3,false,0],
  ]){
    const stamp=epoch+t-age;
    if(useFrame) input.frame({positionMs:p,seekSerial:serial,flags:+playing,durationMs:24000,sampleUnixMs:stamp},t,epoch+t);
    else input.clock({...frame(p,playing),anchorUnixMs:stamp,seekSerial:serial,acousticLatencyMs:1100},t,epoch+t);
    native.sync({positionSec:p/1000+(playing?age/1000:0),samplePositionSec:p/1000,
      paused:!playing,durationSec:24,nowMs:t,holdBackward:t>0&&serial===last});
    for(const dt of [0,3,45,250,1010,2700])eq(input.read(t+dt),native.read(t+dt));
    last=serial;
  }
}
const report=[];
for(const hz of [60,120]){
 for(const binary of [true,false]){
  c.reset();let events=[];const errors=[];const length=20000;
  // A controllable reference clock, known numeric offsets and 1-5 ms of delivery jitter.
  for(let i=0;i<=length;i+=120)events.push([i+2+(i/120*17)%4,'c',i]);
  if(binary)for(let i=0;i<=length;i+=16)events.push([i+1+(i/16*3)%5,'b',i]);
  for(let i=0;i<hz*length/1000;i++)events.push([1000*i/hz,'r',i]);
  events.sort((a,b)=>a[0]-b[0]);
  for(const [t,k,v] of events){
   if(k==='c')snap(1000+v,t,true,t-v);
   if(k==='b')c.frame({positionMs:1000+v,flags:1,durationMs:24000,sampleUnixMs:epoch+v},t,epoch+t);
   if(k==='r'&&t>500)errors.push(Math.abs(readMs(c,t)-t-1000));
  }
  errors.sort((a,b)=>a-b);
  const metric=q=>+errors[Math.round(q*(errors.length-1))].toFixed(3);
  report.push({hz,binary,n:errors.length,medianMs:metric(.5),p95Ms:metric(.95),maxMs:metric(1)});
  check(metric(.95)<=5,'simulated p95');
 }
}
const output={kind:'simulated input only, no audio or physical device',tests,report};
if(!process.argv.includes('--no-write')){
 mkdirSync('checks/v2',{recursive:true});write('checks/v2/clock.json',JSON.stringify(output,null,2));
}
console.log(output);
