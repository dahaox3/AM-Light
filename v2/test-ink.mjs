// Test-only mapping of the local user's two unmodified buffers to an isolated OBS page.
// The archive, all renderer code and all shader/worker code are from Folia's release.
// No disk paths or files are served over the network, and no data leave the machine.
import fs from 'node:fs';
import {createHash} from 'node:crypto';
const specs=JSON.parse(fs.readFileSync('v2/weights.json'));
export async function prepareInk(p,official=false){
 if(official){
  for(const [id,spec] of Object.entries(specs)){
   const data=Buffer.concat(Array.from({length:spec.parts},(_,k)=>fs.readFileSync('dist2/private/'+id+'-'+k+'.dat')));
   if(data.length!==spec.bytes||createHash('sha256').update(data).digest('hex')!==spec.sha256)throw Error('Invalid model');
   await p.route('**/__test_only__/'+id,r=>r.fulfill({status:200,contentType:'application/octet-stream',body:data}));
  }
 }
 await p.addInitScript(isReference=>{
   if(isReference){
    const read=async id=>new Uint8Array(await (await fetch('/__test_only__/'+id)).arrayBuffer());
    window.electron={hasNativeTrafficLights:async()=>false,getStrokesGpuWeights:async()=>({full6:await read('full6'),own2:await read('own2')})};
   }
   window.__penTest={loaded:0,sent:0,done:0,errors:0};
   const registered=new WeakSet(),raw=Worker.prototype.postMessage;
   Worker.prototype.postMessage=function(data,...args){
     if(data?.kind==='load'&&data.model==='strokes')window.__penTest.loaded++;
     if(data?.kind==='strokes'){
       window.__penTest.sent+=data.imgs.length;
       if(!registered.has(this)){
        registered.add(this);
        this.addEventListener('message',e=>{if(e.data?.error)window.__penTest.errors++;if(Array.isArray(e.data?.result))window.__penTest.done+=e.data.result.length});
       }
     }
     return raw.call(this,data,...args);
   }
 },official);
}
