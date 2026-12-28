import {start} from './harness.mjs';
import {writeFileSync,existsSync} from 'node:fs';
import assert from 'node:assert/strict';
// The public build has no licensed local strokes. Miro probes for these
// resources on first use. Count only the exact expected loopback 404s, and
// keep the original strict checks on all other failures and personal builds.
const modelParts=['full6-0.dat','full6-1.dat','own2-0.dat'];
const missing=modelParts.filter(f=>!existsSync((process.env.PLUGIN_DIR||'dist2')+'/private/'+f));
assert.ok(missing.length===0||missing.length===modelParts.length,'Incomplete local stroke models');
const h=await start(1024,660),p=h.page;p.setDefaultTimeout(7500);
const notice=[],expectedMissing=[];
const origin=new URL(p.url()).origin;
const absent=new Set(missing.map(f=>'/private/'+f));
const is404=text=>/^Failed to load resource: .*\b404\b/.test(text);
p.on('console',m=>{
 if(m.text().includes('Panel error'))notice.push(m.text());
 if(m.type()==='error'&&is404(m.text())&&m.location().url){
   const url=new URL(m.location().url);
   if(url.origin===origin&&absent.has(url.pathname))expectedMissing.push(url.pathname);
 }
});
try{
 await p.waitForSelector('.chip');await p.locator('.chip').click();
 const names=await p.locator('[data-pick]').evaluateAll(es=>es.map(x=>x.dataset.pick));
 assert.equal(names.length,20);
 const go=async key=>{const e=p.locator('details[data-section="'+key+'"]');await e.locator('summary').click();await p.waitForTimeout(250);return e};
 const d=await go('style');await p.screenshot({path:'checks/v2/style.png'});await go('style');
 const status=[];
 for(const n of names){
  await p.locator('[data-pick="'+n+'"]').click();
  await p.waitForTimeout(180);
  assert.equal(await p.locator('main').getAttribute('data-mode'),n);
  assert.equal(await p.locator('.recovery').count(),0,n+' renderer failed');
  if(await d.count()){
    await go('style');
    const text=await d.innerText();
    status.push([n,text.length,text.includes('未能')]);console.log(n,text.length, text.includes('未能')?'failed':'');
    await go('style');
  }else status.push([n,'no panel']);
 }
 await p.locator('[data-pick="classic"]').click();
 const bb=await go('bg');
 for(const name of ['monet','common','nomand','sora','latent']){
   await p.locator('[aria-label="背景效果"]').selectOption(name);
   await p.waitForTimeout(name==='monet'?1730:770);await p.screenshot({path:'checks/v2/bg-'+name+'.png'});
   const text=await bb.innerText();status.push([name,text.length,text.includes('未能')]);console.log('bg',name,text.length);
 }
 await go('bg');for(const key of ['type','sub','perf']){const e=await go(key);console.log(key,(await e.innerText()).length);await go(key)}
 await p.locator('[aria-label="关闭"]').click();
 const check={status,notice,err:h.err,expectedMissing,external:h.external,commands:h.out};
 console.log('result',JSON.stringify(check).slice(-850));writeFileSync('checks/v2/panels.json',JSON.stringify(check,null,1));
 assert.ok(status.every(([, ,failed])=>!failed));
 assert.equal(h.err.filter(is404).length,expectedMissing.length,'Unexpected missing resource');
 assert.equal(notice.length+h.err.filter(e=>!is404(e)).length+h.external.length+h.out.length,0);
} catch(e){console.log(h.err.slice(-3),h.messages.slice(-4));await p.screenshot({path:'checks/v2/panel-error.png'});throw e}finally{await h.close()}
