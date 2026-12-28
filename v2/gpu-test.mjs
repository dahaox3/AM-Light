import {start} from './harness.mjs';
import {frame,lyrics} from './fixture.mjs';
import assert from 'node:assert/strict';
import fs from 'node:fs';
const h=await start(1030,600,{ms:5820}),p=h.page;p.setDefaultTimeout(7000);
try{
 console.log('GPU',await p.evaluate(async()=>{const gpu=await navigator.gpu?.requestAdapter({powerPreference:'high-performance'});return [!!gpu,gpu?.info?.vendor,gpu?.info?.architecture,!!document.createElement('canvas').getContext('webgl2')]}));
 await p.waitForTimeout(1300);
 console.log('status',await p.evaluate(()=>[document.body.innerText.slice(0,75),document.querySelector('main')?.dataset.active]),h.err.slice(0,2));
 await p.screenshot({path:'checks/v2/normal.png'});
 await p.locator('.chip').click();await p.locator('[data-hand]').check();
 await p.screenshot({path:'checks/v2/tools.png'});
 await p.waitForFunction(()=>Number(document.querySelector('main')?.dataset.ink)>0,null,{timeout:42000});
 console.log('ink loaded',await p.locator('.inkState').innerText(),h.requests);
 await p.locator('[aria-label="关闭"]').click();
 await p.waitForTimeout(750);
 h.binary(2300,true);await p.waitForTimeout(210);
 h.binary(8900,true);await p.waitForTimeout(280);h.binary(9300,false);await p.waitForTimeout(430);
 await p.screenshot({path:'checks/v2/writing.png'});
 const find=()=>p.evaluate(()=>[document.querySelector('main')?.dataset.ink,document.querySelectorAll('mask').length,document.querySelectorAll('[style*="mask-"]').length,document.querySelectorAll('svg path').length]);
 let mx=0;const samples=[];
 for(let i=0;i<38;i++){h.binary(8200+i*82,true);await p.waitForTimeout(44);const state=await find();samples.push(state);mx=Math.max(mx,...state.slice(1))}
 console.log('ink checks',samples[pick(samples)],'max',mx);
 function pick(rows){return rows.reduce((best,r,i)=>r[3]>rows[best][3]?i:best,0)}
 fs.writeFileSync('checks/v2/ink.json',JSON.stringify({samples,assets:h.requests,commands:h.out.length,external:h.external.length,errors:h.err.length},null,1));
 assert.ok(+samples.at(-1)[0]>0);assert.ok(mx>=2);
} finally{
 console.log('messages',h.messages.slice(-8),'errors',h.err.slice(0,3),h.external,h.out);
 await h.close()
}
