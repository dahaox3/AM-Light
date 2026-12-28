// One WebView2 vsync admission decision for Framer Motion, the stage and WebGL.
// Do not step the playhead from a frame counter. A skipped frame costs no media time.
export function frameGovernor(nativeRequest,nativeCancel,report=console.error){
 let hz=0, step=0, due=NaN, pending=0, seq=0;
 const q=new Map();
 function schedule(){if(!pending&&q.size)pending=nativeRequest(frame)}
 function frame(ts){
  pending=0;
  if(!q.size)return;
  if(hz>0){
    // Two independently rounded rAF timestamps can differ from their ideal
    // interval by almost 1 ms. Keep the deadline phase, and use the same
    // tolerance for admission and missed slots so the long-term cap holds.
    const latest=ts+Math.min(1,step*.45);
    if(Number.isFinite(due)&&latest<due){schedule();return}
    due=!Number.isFinite(due)||ts-due>step*2?ts+step:due+(Math.max(0,Math.floor((latest-due)/step))+1)*step;
  }
  // Cancellation of another handler during this frame is still honored. New
  // handlers registered from inside a callback run in a later presentation.
  const ids=Array.from(q.keys());
  for(const id of ids){
    const fn=q.get(id);if(!fn)continue;q.delete(id);
    try{fn(ts)}catch(e){report(e)}
  }
  schedule();
 }
 return {
  request(fn){if(typeof fn!=='function')throw new TypeError('AnimationFrame callback');const id=++seq;q.set(id,fn);schedule();return id},
  cancel(id){q.delete(id);if(!q.size&&pending){nativeCancel(pending);pending=0}},
  set(n){const v=Number.isFinite(n)&&n>=1?Math.min(500,n):0;if(hz===v)return;hz=v;step=hz?1000/hz:0;due=NaN},
  get hz(){return hz}
 }
}
export const cadence=typeof window==='undefined'?null:frameGovernor(
  window.requestAnimationFrame.bind(window),window.cancelAnimationFrame.bind(window),e=>window.reportError?window.reportError(e):console.error(e));
if(cadence){
 window.requestAnimationFrame=cadence.request;
 window.cancelAnimationFrame=cadence.cancel;
 document.addEventListener('visibilitychange',()=>{const f=cadence.hz;cadence.set(0);cadence.set(f)});
}
