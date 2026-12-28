import {start} from './harness.mjs';
import {lyrics,frame,track} from './fixture.mjs';
import {PNG} from 'pngjs';
import assert from 'node:assert/strict';
import fs from 'node:fs';
const before=async page=>page.addInitScript(()=>{
 window.chrome??={};
 // Fullscreen and suspend/resume register independent WebView listeners.
 const native=window.chrome.webview=new EventTarget();
 window.outputs=[];
 native.postMessage=data=>window.outputs.push(data);
 window.immersive=value=>native.dispatchEvent(new MessageEvent('message',{data:{type:'am-fullscreen',value}}));
 window.stats={spawn:0,terminate:0,sent:0,live:0};
 const NativeWorker=Worker;
 window.Worker=class extends NativeWorker {
  constructor(url,opts){super(url,opts);this.stroke=String(url).includes('stroke-engine');if(this.stroke){++stats.spawn;++stats.live}}
  terminate(){if(this.stroke){++stats.terminate;--stats.live;this.stroke=false}super.terminate()}
  postMessage(...args){if(this.stroke)++stats.sent;return super.postMessage(...args)}
 };
 if(location.search.includes('test-stale'))localStorage.setItem('classic_tuning','{"handwriting":true}');
});
const results=[];
const run=async(opts)=>{
 const h=await start(opts.w,opts.h,{ms:5820,dpr:opts.dpr,physical:true,before,initial:{displayFps:60,foliaHandwriting:false}});
 const p=h.page;p.setDefaultTimeout(15000);
 const check=async(fps)=>{await p.waitForSelector('main[data-fps="'+fps+'"]');};
 const snapshot=()=>p.evaluate(()=>({...stats}));
 const requests=()=>h.requests.filter(s=>/private\/|stroke-engine/.test(s)).length;
 try{
  await check(60);
  await p.waitForTimeout(420);assert.equal(requests(),0);assert.equal(p.workers().length,0);
  await p.locator('.chip').click();assert.equal(await p.locator('[data-hand]').isChecked(),false);
  await p.evaluate(()=>window.immersive(true));
  await p.waitForSelector('.panelAnchor[hidden][inert]',{state:'attached'});
  const data=await p.evaluate(()=>{const main=document.querySelector('main');const r=main.getBoundingClientRect();
    return {rect:[r.left,r.top,r.width,r.height],active:main.dataset.active,txt:main.innerText.slice(0,65),
      ctrl:[...document.querySelectorAll('button,input,select,.panelAnchor,.demoStrip')].filter(e=>e.getClientRects().length).length}});
  assert.deepEqual(data.rect,[0,0,opts.w,opts.h]);assert.equal(data.ctrl,0);assert.equal(data.active,'1');
  assert.ok(data.txt.includes('沿')||data.txt.includes('Follow'));
  if(opts.capture){
   const png=PNG.sync.read(await p.screenshot({path:'checks/v2/full4k.png',scale:'device'}));
   assert.equal(png.width,3840);assert.equal(png.height,2160);
  }
  for(const k of ['Escape','F11','Shift+F11'])await p.keyboard.press(k);
  await p.mouse.dblclick(405,212);await p.mouse.move(100,55);
  assert.equal(await p.locator('.chip').isVisible(),false);
  assert.equal((await p.evaluate(()=>outputs)).filter(x=>x==='am-exit-fullscreen').length,3);
  await p.evaluate(()=>window.immersive(false));await p.waitForSelector('.panelAnchor:not([hidden])');
  for(const displayFps of [30,60,120,144,30]){
    h.send({...frame(5620,false),displayFps,foliaHandwriting:false});await check(displayFps);
  }
  h.send({...frame(5620,false),displayFps:30});
  const rate=await p.evaluate(()=>new Promise(resolve=>{const times=[];function loop(t){times.push(t);
   if(t-times[0]>=800)resolve(1000*(times.length-1)/(t-times[0]));else requestAnimationFrame(loop)}requestAnimationFrame(loop)}));
  assert.ok(rate<=31.6,'rAF '+rate);
  const result={...opts,data,rate};results.push(result);
  if(opts.gpu){
    await p.mouse.move(91,81);await p.locator('.chip').click();
    await p.locator('[data-hand]').check();
    await p.waitForFunction(()=>document.querySelector('main')?.dataset.ink==='31',null,{timeout:70000});
    result.enabled=await snapshot(); assert.ok(result.enabled.sent>0&&result.enabled.live===1);
    await p.locator('[data-hand]').uncheck();
    await p.waitForFunction(()=>document.querySelector('main')?.dataset.ink==='0'&&stats.live===0);
    result.disabled=await snapshot();const n=requests();
    for(let i=0;i<24;++i){h.binary(1000+i*180,true);await p.waitForTimeout(26)}
    h.send({...track,title:'不同曲目'});h.send(lyrics);h.send({...frame(8820,false),displayFps:60,foliaHandwriting:true});
    await p.waitForTimeout(830);
    assert.deepEqual(await snapshot(),result.disabled);
    assert.equal(requests(),n);assert.equal(p.workers().length,0);
    result.changes=(await p.evaluate(()=>outputs)).filter(e=>e.cmd==='folia_handwriting').map(e=>e.enabled);
    assert.deepEqual(result.changes,[true,false]);
    await p.goto(p.url()+'&test-stale=1');await check(60);await p.waitForTimeout(950);
    result.reload=await snapshot();assert.equal(result.reload.spawn,0);assert.equal(requests(),n);
    await p.locator('.chip').click();assert.equal(await p.locator('[data-hand]').isChecked(),false);
  }
  assert.deepEqual(h.err,[]);assert.deepEqual(h.external,[]);assert.deepEqual(h.out,[]);
 }finally{console.log('data',JSON.stringify(results.at(-1)),h.requests,await snapshot().catch(()=>null),h.err.slice(0,3));await h.close()}
};
await run({w:1380,h:664,dpr:2.25,gpu:true});
await run({w:1920,h:1080,dpr:2,capture:true});
fs.writeFileSync('checks/v2/immersive.json',JSON.stringify(results,null,2));
