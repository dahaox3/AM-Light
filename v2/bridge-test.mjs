import {start} from './harness.mjs';
import {track,lyrics,theme,frame} from './fixture.mjs';
import assert from 'node:assert/strict';
import {writeFileSync} from 'node:fs';
// A paused first snapshot can predate the bridge's temporary local clock.
const h=await start(1060,620,{wall:Date.now()-1500}),p=h.page;
p.setDefaultTimeout(6200);
let checks=[];
async function expect(i,paused,what){
 await p.waitForFunction(([id,s])=>{const a=document.querySelector('main');return a?.dataset.active===id&&a?.dataset.paused===s},[String(i),String(paused)],{timeout:5500});
 checks.push(what);
}
try{
 await expect(1,true,'first frame paused');
 await p.getByText('Follow the distant light.',{exact:true}).first().waitFor({state:'attached'});checks.push('translation');
 await p.locator('.chip').click();await p.getByText('双行',{exact:true}).click();await p.locator('[aria-label="关闭"]').click();
 await p.getByText('Yán zhe wēi guāng chū fā',{exact:true}).first().waitFor({state:'attached'});checks.push('romanization');
 h.send({...track,coverUrl:'/cover?v=2'});await p.waitForTimeout(160);await expect(1,true,'cover refresh');
  h.send({...track,album:''});h.send({...track,artist:' folia ',album:'补全专辑'});
  await p.waitForTimeout(160);await expect(1,true,'metadata enrichment without a lyrics resend');
  const anchor=Date.now()-125;
  h.send({...frame(7900,true),acousticLatencyMs:190,anchorUnixMs:anchor});
  h.binary(8010,false,anchor+125);h.send({...frame(7830,false),anchorUnixMs:anchor+120});
  await p.waitForTimeout(90);await expect(2,true,'stamped pause wins against older JSON without reapplying DSP');
  h.binary(8010,false);h.send(frame(7985,false));await expect(1,true,'small seek from a paused clock');
 h.send({...frame(7972,true),acousticLatencyMs:190});await expect(2,false,'clock advances once with nonzero DSP');
 h.binary(16143,true);await expect(4,false,'seek forward');
 h.binary(842,true);await expect(0,false,'seek back');
 h.binary(10170,false);await expect(2,true,'pause');
 h.binary(17950,false);await expect(4,true,'seek while paused');
 await p.waitForTimeout(520);await expect(4,true,'pause holds');
 h.binary(7980,false);await expect(1,true,'before new line');
 await p.locator('.chip').click();
 await p.getByText('提前 10',{exact:true}).click({clickCount:1});await p.getByText('提前 10',{exact:true}).click({clickCount:1});
 await expect(2,true,'calibration crosses line');
 await p.getByText('复位',{exact:true}).click();await expect(1,true,'calibration reset');
 await p.getByText('音译',{exact:true}).click();await p.waitForTimeout(800);
 assert.equal(await p.getByText('Follow the distant light.',{exact:true}).count(),0);
 await p.getByText('双行',{exact:true}).click();await p.locator('[aria-label="关闭"]').click();
 h.send({...track,title:'远方',coverUrl:''});await expect(-1,true,'clear old lyrics');
 await p.locator('.silence h1').filter({hasText:'远方'}).waitFor();
 h.send({type:'lyrics',sourceName:'Apple Music 同步歌词',hasWordSync:false,lines:[{text:'有一点点光',startMs:2300,endMs:7900}]});h.binary(4750,true);
 await expect(0,false,'line only');await p.waitForTimeout(610);await expect(0,false,'original clock tolerates a delayed sample');await expect(0,true,'lost clock freezes at the Folia limit');
 await p.locator('.chip').click();
 assert.equal(await p.locator('.provenance').innerText(),'Apple Music · 逐行，逐字为估算');
 checks.push('line-only timing marked as estimated');
 h.send({...lyrics,sourceName:'Apple Music 逐词歌词'});
 await p.getByText('Apple Music · 逐字',{exact:true}).waitFor();
 checks.push('timestamped word source');
 await p.locator('button.closeTools').click();
 h.send({type:'lyrics',lines:[]});h.send(frame(5320,false));await expect(-1,true,'missing lyrics');
 await p.locator('.tryDemo').click();await expect(0,false,'manual silent demo');
 await p.getByText('返回',{exact:true}).click();await expect(-1,true,'demo returns');
 await p.locator('.tryDemo').click();h.binary(9000,true);await p.locator('.demoStrip').waitFor({state:'hidden'});checks.push('host takes priority');
 h.send(track);h.send(lyrics);h.send(frame(10500,false));await expect(2,true,'new song clock after metadata');
  h.send(frame(17450,false));h.send({...track,title:'重连新曲'});h.send(theme);h.send(lyrics);
  await p.waitForTimeout(150);await expect(4,true,'new song replay clock before metadata without audio');
 assert.equal(await p.locator('audio,video').count(),0);
 assert.equal(await p.locator('.recovery').count(),0);
 assert.deepEqual(h.err,[]);assert.deepEqual(h.external,[]);assert.deepEqual(h.out,[]);
 const result={checks,count:checks.length,remoteRequests:h.external.length,hostCommands:h.out.length,errors:h.err.length};
 writeFileSync('checks/v2/bridge.json',JSON.stringify(result,null,2));console.log(JSON.stringify(result));
}catch(e){console.log({checks,err:h.err.slice(0,3),scene:await p.locator('main').evaluate(e=>({...e.dataset,txt:e.innerText.slice(0,92)}))});throw e}
finally{await h.close()}
