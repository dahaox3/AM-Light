import assert from 'node:assert/strict';
import {frameGovernor} from './cadence.mjs';
let seq=0;const timers=new Map();
const raf=fn=>{timers.set(++seq,fn);return seq};
const step=t=>{const batch=[...timers.values()];timers.clear();for(const fn of batch)fn(t)};
const g=frameGovernor(raf,id=>timers.delete(id));
let id=0,ct=0;const render=()=>{ct++;id=g.request(render)};
const rows=[];
for(const mon of [60,120,144,165,240]){
 for(const fps of [30,48,60,72,90,120,144,165,240,360]){
  ct=0;g.set(0);g.set(fps);id=g.request(render);
  for(let n=0;n<mon*10;n++)step(n*1000/mon);
  assert.ok(Math.abs(ct-Math.min(mon,fps)*10)<=1,[mon,fps,ct].join('/'));g.cancel(id);assert.equal(timers.size,0);rows.push({mon,fps,frames:ct})
 }
}
// A host can emit integral millisecond rAF stamps. Starting the clock on an
// upward-rounded sample must not suppress following downward-rounded samples.
const stamps=[];
for(const mon of [24,30,48,60,75,90,120,144,165,240,360,500]){
 for(const fps of [...new Set([mon,30,60,90,120])]){
  for(const phase of [0,1,2,3,5,7,11,17,29]){
   ct=0;g.set(0);g.set(fps);id=g.request(render);
   for(let i=phase;i<phase+mon*5;i++)step(Math.round(i*1000/mon));
   assert.ok(Math.abs(ct-Math.min(mon,fps)*5)<=(mon<=fps?0:1),[mon,fps,phase,ct].join('/'));
   stamps.push(ct);g.cancel(id);assert.equal(timers.size,0);
  }
 }
}
let removed=false;
g.set(0);g.request(()=>{g.cancel(id);g.request(()=>{removed=true})});id=g.request(()=>assert.fail('late cancel'));step(20);assert(!removed);step(25);assert(removed);
g.set(30);const frames=[];const tick=t=>{frames.push(t);id=g.request(tick)};g.request(tick);for(const t of [0,4,8,16,32,34,300,302,305,334])step(t);g.cancel(id);assert.deepEqual(frames,[0,34,300,334]);
console.log('Frame pacing tests',rows.length,'monitor/target pairs,',stamps.length,'integer clock runs, cancellation and missed deadlines passed');
