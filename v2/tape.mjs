// Test-only virtual display clock. Advance two independent browser processes in lock-step.
// Never imported by the plugin or the official Folia renderer.
export const wall=1730000000000;
export async function before(page,ctx,settings={}){
 await page.addInitScript(({wall,settings})=>{
   if(settings&&Object.keys(settings).length)localStorage.setItem('local-folia-display-2',JSON.stringify(settings));
   let t=0, seq=0, seed=1301001;
   const queue=new Map(), born=new WeakMap();
   // Wait until both transports have delivered their corresponding synthetic frame.
   let received=0,request=0;
   const Socket=window.WebSocket, Events=window.EventSource;
   window.WebSocket=class extends Socket{constructor(...args){super(...args);this.addEventListener('message',e=>{if(typeof e.data!=='string')received++})}};
   window.EventSource=class extends Events{constructor(...args){super(...args);this.addEventListener('audio',()=>received++)}};
   window.__received=async()=>{request++;for(let j=0;j<160;j++){if(received>=request)return;await new Promise(r=>setTimeout(r,2))}throw Error('missing bridge sample '+request+' vs '+received)};

   Date.now=()=>wall+Math.round(t);
   Object.defineProperty(performance,'now',{configurable:true,value:()=>2000+t});
   Math.random=()=>((seed=Math.imul(seed,1664525)+1013904223>>>0)/4294967296);
   window.requestAnimationFrame=fn=>{const id=++seq;queue.set(id,fn);return id};
   window.cancelAnimationFrame=id=>queue.delete(id);
   // Framer Motion backdates WAAPI startTime to its resolving frame. Setting that
   // directly on Chromium's native timeline resumes a paused animation against
   // the browser's actual process uptime. Map that assignment to a hold time,
   // preserving the original keyframes, duration, easing and pre-roll.
   Object.defineProperty(document.timeline,'currentTime',{configurable:true,get:()=>performance.now()});
   const native=Element.prototype.animate;
   Element.prototype.animate=function(...args){
     const a=native.apply(this,args);
     born.set(a,t);a.pause();a.currentTime=0;
     Object.defineProperty(a,'startTime',{
       configurable:true,get:()=>born.get(a)+2000,
       set(stamp){
         if(stamp==null){born.set(a,t-(a.currentTime||0));return}
         if(!Number.isFinite(Number(stamp)))throw Error('Invalid virtual WAAPI start');
         born.set(a,Number(stamp)-2000);a.pause();a.currentTime=t-born.get(a);
       }
     });
     a.play=function(){
       const at=this.playState==='finished'?0:(this.currentTime||0);
       born.set(this,t-at);this.pause();this.currentTime=at;
     };
     return a;
   };
   function sync(){
     for(const a of document.getAnimations()){
       if(a.playState==='finished'||a.playState==='idle')continue;
       if(!born.has(a))born.set(a,t);
       const elapsed=t-born.get(a);
       if(a.playState!=='paused')a.pause();
       if(elapsed>=a.effect.getComputedTiming().endTime&&a.playbackRate>0){try{a.finish()}catch{}}
       else a.currentTime=elapsed;
     }
   }
   window.__frameTime=ms=>{t=ms;seed=(Math.imul(Math.round(t*60/1000)+1,912367)+1003)>>>0};
   window.__advance=()=>{
     const jobs=[...queue.keys()];
     for(const k of jobs){const cb=queue.get(k);if(!cb)continue;queue.delete(k);cb(t+2000)}
     sync();
   };
   window.__frameSummary=()=>{
    sync();
    const signature=[...document.querySelectorAll('mask')].map(n=>n.outerHTML.replaceAll(/folia-stroke-write-\d+/g,'stroke')).join('');
    let maskSig=0;
    for(let i=0;i<signature.length;i++)maskSig=(Math.imul(maskSig,31)+signature.charCodeAt(i))>>>0;
    const all=[...document.querySelectorAll('div.will-change-transform')].filter(el=>el.classList.contains('origin-center')&&el.classList.contains('whitespace-nowrap'));
    return {
      glow:all.map(el=>Array.from(el.querySelectorAll(':scope > span.absolute:first-child > span'),s=>+Number(getComputedStyle(s).opacity).toFixed(4))),
      words:all.map(el=>{const rect=el.getBoundingClientRect(),cs=getComputedStyle(el);
       return [el.innerText.slice(-1),...([rect.x,rect.y,rect.width,rect.height,+cs.opacity].map(x=>+x.toFixed(3))),cs.fontFamily,cs.fontWeight,cs.fontSize]}),
      maskSig,maskSize:signature.length,active:document.querySelector('main')?.dataset?.active,
      canvas:document.querySelectorAll('canvas').length,masks:document.querySelectorAll('mask').length,ani:document.getAnimations().length,
      sample:document.body.innerText.trim().slice(0,74)
    };
   };
 },{wall,settings});
}
export async function step(pages,t,host,live=true,after=4,ref=null){
 await Promise.all(pages.map(p=>p.evaluate(n=>window.__frameTime(n),t)));
 if(live){
   host.binary(t,true);
   const spectrum=Array.from({length:32},(_,j)=>Math.round(Math.fround(.2+.18*Math.sin(j+t/250))*255));
   const avg=(lo,hi)=>spectrum.slice(lo,hi).reduce((a,b)=>a+b,0)/(hi-lo);
   const audio={audioPower:Math.round(Math.fround(.21)*255),spectrum,bands:{bass:avg(0,5),lowMid:avg(5,9),mid:avg(9,16),vocal:avg(15,23),treble:avg(23,32)}};
   ref?.send('audio',audio);
 }
 if(live&&ref)await Promise.all(pages.map(p=>p.evaluate(()=>window.__received())));
 await new Promise(r=>setTimeout(r,2));
 await Promise.all(pages.map(p=>p.evaluate(()=>window.__advance())));
 await new Promise(r=>setTimeout(r,after));
 return Promise.all(pages.map(p=>p.evaluate(()=>window.__frameSummary())));
}
