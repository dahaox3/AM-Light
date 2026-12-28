import {start} from './harness.mjs';
import {frame} from './fixture.mjs';
import {writeFileSync as write,readFileSync,existsSync} from 'node:fs';
import {createHash} from 'node:crypto';
function localAsset(url) {
 const u=new URL(url);
 if(u.origin!==new URL(p.url()).origin)return false;
 const match=u.pathname.match(/^\/media\/([0-9a-f]{64})\.(png|woff2)$/);
 if(!match)return false;
 const path=(process.env.PLUGIN_DIR||'dist2')+u.pathname;
 return existsSync(path)&&createHash('sha256').update(readFileSync(path)).digest('hex')===match[1];
}
const h=await start(950,540), p=h.page;
const used=[],other=[], results=[];
p.setDefaultTimeout(9500);
p.on('request',r=>{if(!localAsset(r.url())&&!/^(http:\/\/127\.0\.0\.1:\d+\/(\?|am-lyrics-bridge|cover|private\/|nebbia-strokes\.json|stroke-engine\.js|paint\.js|fonts\.css)|data:|blob:)/.test(r.url()))other.push(r.url().slice(0,130))});
p.on('pageerror',e=>used.push(e.stack?.slice(0,350)));
p.on('console',m=>{if(m.type()==='warning'&&!m.text().includes('GPU stall'))used.push(m.text().slice(0,170))});
try{
 await p.waitForSelector('.chip');await p.locator('.chip').click();
 const ids=await p.locator('[data-pick]').evaluateAll(es=>es.map(e=>e.dataset.pick));
 await p.locator('[aria-label="关闭"]').click();
 for(const id of (process.argv.length>2?process.argv.slice(2):ids)){
  try{
   await p.locator('.chip').click(); await p.locator('[data-pick="'+id+'"]').click();
   await p.locator('[aria-label="关闭"]').click();
   await p.mouse.move(1,1);
   h.send(frame(5650,true));
   for(let i=0;i<21;i++){h.binary(5680+i*76,true);await p.waitForTimeout(37)}
   h.send(frame(7300,false));h.binary(7300,false);
   await p.waitForTimeout(id==='nebbia'?4600:id==='miro'?3200:id==='cappella'?1500:920);
   const info=await p.evaluate(()=>({mode:document.querySelector('.scene')?.dataset.mode,canvases:document.querySelectorAll('canvas').length,rows:document.querySelector('.scene')?.dataset.active,fail:!!document.querySelector('.recovery'),text:document.body.innerText.replace(/\n/g,'').slice(0,82)}));
   await p.screenshot({path:'checks/v2/m-'+id+'.png',timeout:4400});
   const unique=a=>[...new Set(a.splice(0))].slice(0,4);
   const row={id,info,err:unique(h.err),warn:unique(used),extra:unique(other),external:unique(h.external),out:unique(h.out)};
   results.push(row);write('checks/v2/results.json',JSON.stringify(results,null,2));
   console.log(id,info.rows,info.canvases,info.fail,row.err[0]?.slice(0,74)||'',row.warn[0]?.slice(0,74)||'',row.extra.length,row.external.length);
  }catch(e){console.error('mode',id,e.message.slice(0,200));break}
 }
 if(results.length!==(process.argv.length>2?process.argv.slice(2):ids).length||results.some(r=>r.err.length||r.out.length||r.external.length||r.extra.length||r.info.mode!==r.id||r.info.fail||r.info.rows!=='1'))throw Error('At least one renderer, bridge event or network check failed');
}finally{await h.close()}
