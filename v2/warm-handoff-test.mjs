// Run from port with node v2/warm-handoff-test.mjs. Only the local test
// bridge and generated fixtures are used. WebView2 suspension is tested in Rust.
import assert from 'node:assert/strict';
import {start} from './harness.mjs';
import {track, lyrics, frame} from './fixture.mjs';

const synthetic = {
  type:'lyrics', loading:true, foliaPrime:true,
  lines:[{text:'\u200b',startMs:0,endMs:1}]
};
for (const mode of ['classic','partita']) {
  const h = await start(1280,720,{
    noCover:true, ms:0, lyrics:synthetic,
    before:p=>p.addInitScript(mode=>localStorage.setItem('local-folia-display-2',
      JSON.stringify({mode,opts:{bg:'latent',background:true}})),mode),
  });
  const p=h.page;
  p.setDefaultTimeout(8000);
  try {
    await p.waitForFunction(mode=>document.querySelector('main')?.dataset.mode===mode &&
      document.querySelector('[data-visualizer-style]:not([inert])')?.firstElementChild &&
      document.querySelectorAll('[data-paper-shader] canvas').length===2,mode);
    await p.evaluate(()=>{
      const s=window.__warmCheck={
        before:document.querySelector('[data-visualizer-style]:not([inert])'),
        layers:[...document.querySelectorAll('[data-paper-shader] canvas')],
        sawTrack:false,
      };
      window.AMLyrics.onTrack(t=>{ if(t.foliaWake===2)s.sawTrack=true; });
    });
    const first={...track, title:'First', coverUrl:'/cover?v=2', foliaWake:2};
    h.send({...frame(5450,false),foliaWake:2});
    h.send(first);
    // Split the messages across React commits instead of relying on batching.
    await p.waitForFunction(()=>window.__warmCheck.sawTrack);
    await p.evaluate(()=>new Promise(done=>requestAnimationFrame(()=>requestAnimationFrame(done))));
    assert.ok(await p.evaluate(()=>window.__warmCheck.before.isConnected));
    h.send({...lyrics,foliaWake:2});
    await p.waitForFunction(()=>!window.__warmCheck.before.isConnected &&
      document.querySelector('main')?.dataset.active==='1' &&
      document.querySelector('[data-visualizer-style]:not([inert])')?.textContent.includes('沿'));
    const retained=()=>p.evaluate(()=>{
      const layers=[...document.querySelectorAll('[data-paper-shader] canvas')];
      return layers.length===2 && layers.every((c,i)=>window.__warmCheck.layers[i]===c &&
        !c.getContext('webgl2').isContextLost());
    });
    assert.ok(await retained(),'The original two contexts must still be live');
    await p.evaluate(()=>{
      const s=window.__warmCheck;
      s.first=document.querySelector('[data-visualizer-style]:not([inert])');
      window.AMLyrics.onTrack(t=>{if(t.album==='Metadata')s.enriched=true;});
    });
    h.send({...first,album:'Metadata'});
    await p.waitForFunction(()=>window.__warmCheck.enriched);
    assert.ok(await retained());
    assert.ok(await p.evaluate(()=>window.__warmCheck.first.isConnected));
    h.send({...first,title:'Second'});
    await p.waitForFunction(()=>document.querySelector('.silence h1')?.textContent==='Second');
    assert.ok(await p.evaluate(()=>!window.__warmCheck.first.isConnected &&
      window.__warmCheck.layers.every(c=>!c.isConnected)));
    h.send({type:'lyrics',foliaWake:2,lines:[{text:'Fresh',startMs:0,endMs:12000}]});
    await p.waitForFunction(()=>document.querySelector('[data-visualizer-style]:not([inert])')?.textContent.includes('Fresh'));
    assert.equal(await p.locator('.recovery').count(),0);
    assert.deepEqual(h.requests.filter(path=>path.startsWith('/private/')||path==='/stroke-engine.js'),[]);
    assert.deepEqual(h.err,[]);
    assert.deepEqual(h.external,[]);
    assert.deepEqual(h.out,[]);
    console.log(mode,'retained both shaders, replaced foreground, isolated next track');
  } finally {
    await h.close();
  }
}
