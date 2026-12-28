// Real compositor pixels from a loopback-only synthetic Folia page. From port:
// node v2/latent-pixel-test.mjs [--hidpi] [--measure to collect a baseline].
import assert from 'node:assert/strict';
import {mkdirSync,writeFileSync} from 'node:fs';
import {PNG} from 'pngjs';
import {start} from './harness.mjs';
import {track,lyrics,frame} from './fixture.mjs';

const baseline=process.argv.includes('--measure');
const hidpi=process.argv.includes('--hidpi');
const qa='checks/v2/latent-mixed/'+(baseline?'baseline':'current')+(hidpi?'-225':'');
mkdirSync(qa,{recursive:true});
const palette={
    regular:['#e68644','#4c2334','#81344a','#326675','#371e26','#fde5d4'],
    near:['#09090b','#8585b2','#db9035','#38214b','#326675','#8e5681'],
    dark:['#111019','#322d42','#4f4e65','#1a1848','#452346','#08a2a9'],
    bw:['#060607','#f8f8fa'],
    grayscale:['#0f0f0f','#eeeef0','#222224','#88888a','#353537','#c0c0c2'],
    mono:['#09090b'],black:['#000000'],white:['#ffffff'],grey:['#777777'],
};
function cover(colors){
    const png=new PNG({width:50,height:50});
    for(let x=0;x<50;x++)for(let y=0;y<50;y++){
        const index=[25,35,41,45,48,50].findIndex(n=>x<n);
        png.data.writeUInt32BE(parseInt((colors[index]||colors[0]).slice(1)+'ff',16),4*(x+50*y));
    }
    return PNG.sync.write(png);
}
// A pixel shader can darken the whole image while leaving no visible dots.
// Compare the *change* over a short distance with and without the detail layer.
function pattern(mixed,mesh,dpr){
    const {data:a,width:w,height:h}=mixed,b=mesh.data,step=Math.round(3*dpr);
    const hist=new Uint32Array(511);
    let count=0,sum=0,edges=0;
    for(let y=8;y<h-8;y+=2)for(let x=8;x<w-8-step;x+=2){
        const i=4*(x+y*w),j=i+step*4;
        let d=0;
        for(let k=0;k<3;k++)d=Math.max(d,Math.abs((a[i+k]-a[j+k])-(b[i+k]-b[j+k])));
        hist[d]++;sum+=d;if(d>=6)edges++;count++;
    }
    let p99=0,tot=0;while(p99<510&&(tot+=hist[p99])<count*.99)p99++;
    return {p99,edges:+(100*edges/count).toFixed(2),mean:+(sum/count).toFixed(2)};
}
const prime={type:'lyrics',loading:true,foliaPrime:true,lines:[{text:'\u200b',startMs:0,endMs:1}]};
const h=await start(800,450,{noCover:true,ms:0,lyrics:prime,
    dpr:hidpi?2.25:1,physical:hidpi,
    before:async p=>{
        await p.route('**/cover?*',r=>r.fulfill({status:200,contentType:'image/png',
            body:cover(palette[new URL(r.request().url()).searchParams.get('v')])}));
        await p.addInitScript(()=>{
            localStorage.setItem('local-folia-display-2',JSON.stringify({mode:'partita',opts:{
                bg:'latent',background:true,quality:'native',anim:false,static:false,coverColor:false}}));
            localStorage.setItem('latent_background_tuning',JSON.stringify({
                displayMode:'both',colorSource:'cover-theme',ditheringOpacity:.55,ditheringSize:2.5,
                dynamicOnlyInPlayer:true,enhancedBeatResponse:true,overlayEnabled:true,overlayOpacity:.2}));
        });
    }});
const p=h.page;
p.setDefaultTimeout(9000);
const report=[];
const settle=()=>p.evaluate(async()=>{
    for(let i=0;i<4;i++)await new Promise(done=>requestAnimationFrame(done));
});
const layers=()=>p.evaluate(()=>[...document.querySelectorAll('div[data-paper-shader]')].map(el=>{
    const m=el.paperShaderMount;
    return {frame:m.getCurrentFrame(),speed:m.speed,alpha:el.parentElement.style.opacity,
        width:m.canvasElement.width,height:m.canvasElement.height,lost:m.gl.isContextLost(),
        front:m.uniformCache.u_colorFront?.slice(0,3).map(x=>Math.round(x*255)),
        back:m.uniformCache.u_colorBack?.slice(0,3).map(x=>Math.round(x*255))};
}));
const check=async name=>{
    await settle();
    const ls=await layers();
    assert.equal(ls.length,2);
    assert.ok(ls.every(l=>l.speed===0&&!l.lost&&l.width>0&&l.height>0));
    const mixed=PNG.sync.read(await p.screenshot({path:qa+'/'+name+'.png'}));
    const mask=await p.addStyleTag({content:'div[style*="mix-blend-mode"] > [data-paper-shader]{visibility:hidden!important}'});
    const mesh=PNG.sync.read(await p.screenshot({path:qa+'/'+name+'-mesh.png'}));
    await mask.evaluate(el=>el.remove());
    const info={name,size:[ls[1].width,ls[1].height],alpha:ls[1].alpha,front:ls[1].front,back:ls[1].back,...pattern(mixed,mesh,await p.evaluate(()=>devicePixelRatio))};
    assert.equal(info.alpha,'0.55');
    if(name==='fullscreen'&&hidpi)assert.ok(ls.every(l=>Math.abs(l.width-3840)<3&&Math.abs(l.height-2160)<3));
    console.log(JSON.stringify(info));report.push(info);
    return info;
};
let revision=0, coverUrl='';
const send=async(name,title='First',foliaWake=2)=>{
    coverUrl='/cover?v='+name+'&rev='+(++revision);
    const loaded=p.waitForResponse(r=>r.url().endsWith(coverUrl));
    h.send({...frame(5450,false),displayFps:160,foliaWake});
    h.send({...track,title,coverUrl,foliaWake});
    h.send({...lyrics,foliaWake});
    await (await loaded).finished();
    await p.waitForFunction(()=>document.querySelector('main[data-active="1"][data-paused=true]'));
    await settle();
};
const visibility=async hidden=>{
    await p.evaluate(hidden=>{
        Object.defineProperty(document,'hidden',{value:hidden,configurable:true});
        document.dispatchEvent(new Event('visibilitychange'));
    },hidden);
    await settle();
};
const discard=()=>p.evaluate(()=>{
    // Simulate the compositor discarding a paused drawing surface. This is
    // separate from losing the entire context and doesn't require a resize.
    const gl=window.warm[1].getContext('webgl2');
    gl.clearColor(0,0,0,0);
    gl.clear(gl.COLOR_BUFFER_BIT);
});
const lose=async i=>{
    await p.evaluate(i=>new Promise(done=>{
        const c=window.broken=document.querySelectorAll('[data-paper-shader] canvas')[i];
        const ext=c.getContext('webgl2').getExtension('WEBGL_lose_context');
        c.addEventListener('webglcontextlost',e=>{
            if(!e.defaultPrevented)return done(false);
            c.addEventListener('webglcontextrestored',()=>done(true),{once:true});
            setTimeout(()=>ext.restoreContext(),0);
        },{once:true});
        ext.loseContext();
    }),i).then(ok=>assert.ok(ok,'WebGL restoration not requested'));
    await p.waitForFunction(()=>!window.broken.isConnected&&
        document.querySelectorAll('[data-paper-shader] canvas').length===2);
};
let audio;
try{
    await p.waitForFunction(()=>document.querySelectorAll('div[data-paper-shader] canvas').length===2);
    await p.addStyleTag({content:'.panelAnchor,[data-visualizer-style]{visibility:hidden!important;transition:none!important}'});
    await settle();
    await p.evaluate(()=>{window.warm=[...document.querySelectorAll('[data-paper-shader] canvas')];});
    for(const name of Object.keys(palette)){
        await send(name);
        await check(name);
    }
    await send('bw');
    await p.evaluate(()=>document.documentElement.dataset.amFullscreen='true');
    await p.setViewportSize(hidpi?{width:1707,height:960}:{width:1280,height:720});
    await check('fullscreen');
    await p.evaluate(()=>document.documentElement.dataset.amFullscreen='false');
    await p.setViewportSize({width:800,height:450});
    await check('window');
    await visibility(true);
    const paused=await layers();
    await discard();
    await settle();
    assert.deepEqual(await layers(),paused,'No animation while hidden');
    await visibility(false);
    await check('resume-discarded');
    assert.deepEqual(await layers(),paused,'Repaint must retain paused time');
    assert.ok(await p.evaluate(()=>window.warm.every(c=>c.isConnected)));
    // The same song can re-open with another generation and no new palette.
    await visibility(true);
    await visibility(false);
    h.send({...frame(5450,false),foliaWake:4});
    h.send({...track,title:'First',coverUrl,foliaWake:4});
    h.send({...lyrics,foliaWake:4});
    await check('reopen');
    await send('grayscale','Next',4);
    assert.ok(await p.evaluate(()=>window.warm.every(c=>!c.isConnected)));
    await check('next');
    for(const [phase,offset] of [['soft',3.65],['beat',.51]]){
        let pos=(6*Math.PI+offset)*250;
        h.send({...frame(pos,true),foliaWake:4});
        audio=setInterval(()=>h.binary(pos+=2,true),20);
        await p.waitForFunction(()=>document.querySelector('main[data-paused=false]')&&
            [...document.querySelectorAll('div[data-paper-shader]')].every(el=>el.paperShaderMount.speed>0));
        await settle();
        const moving=await layers();
        await p.screenshot({path:qa+'/'+phase+'.png'});
        await settle();
        const now=await layers();
        assert.ok(now.every((l,i)=>l.frame>moving[i].frame&&!l.lost));
        console.log(phase,now[1].alpha,now[1].speed);
        clearInterval(audio);
        h.send({...frame(pos,false),foliaWake:4});
        await p.waitForSelector('main[data-paused=true]');
        await check(phase+'-paused');
    }
    if(!baseline){
        for(const i of [1,0]){
            await p.evaluate(i=>window.other=document.querySelectorAll('[data-paper-shader] canvas')[1-i],i);
            await lose(i);
            assert.ok(await p.evaluate(()=>window.other.isConnected));
            await check('restored-'+i);
        }
    }
    assert.deepEqual(h.err,[]);assert.deepEqual(h.external,[]);assert.deepEqual(h.out,[]);
    if(!baseline)for(const result of report)assert.ok(result.p99>=6,result.name+' lost its pixel texture');
}finally{
    clearInterval(audio);
    writeFileSync(qa+'/results.json',JSON.stringify(report,null,2));
    await h.close();
}
