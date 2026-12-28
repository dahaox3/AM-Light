// Integration check against the built HTML, using the local, synthetic bridge.
// Run after node v2/build.mjs all. Only the temporary browser context is edited.
import assert from 'node:assert/strict';
import {mkdirSync,writeFileSync} from 'node:fs';
import {PNG} from 'pngjs';
import {start} from './harness.mjs';
import {frame,track} from './fixture.mjs';

const qa='checks/v2/background-ui';
mkdirSync(qa,{recursive:true});
const h=await start(800,480,{software:true,initial:{foliaHandwriting:false},before:async page=>{
    await page.addInitScript(()=>{
        const animate=Element.prototype.animate;
        window.styleSwitches=[];
        Element.prototype.animate=function(frames,timing){
            if(this.dataset.visualizerStyle&&JSON.stringify(frames).includes('blur('))
                window.styleSwitches.push([this.dataset.visualizerStyle,timing?.duration]);
            return animate.call(this,frames,timing);
        };
    });
}});
const p=h.page,report={};
p.setDefaultTimeout(6000);
const bg=p.locator('[data-section=bg]');
const click=e=>e.evaluate(el=>{if(el.disabled)throw Error('unexpected disabled control');el.click()});
const button=label=>click(bg.getByRole('button',{name:label,exact:true}));
const toggle=label=>click(bg.getByLabel(label,{exact:true}));
const setting=n=>click(bg.locator('button[role=switch]').nth(n));
const pick=mode=>click(p.locator('[data-pick="'+mode+'"]'));
const count=n=>p.waitForFunction(n=>document.querySelectorAll('div[data-paper-shader] canvas').length===n,n);
const layers=()=>p.evaluate(()=>[...document.querySelectorAll('div[data-paper-shader]')].map(el=>({
    frame:el.paperShaderMount.getCurrentFrame(),speed:el.paperShaderMount.speed,
    alpha:el.parentElement.style.opacity
})));
const slider=(i,v)=>bg.locator('input[type=range]').nth(i).evaluate((el,v)=>{
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value').set.call(el,v);
    el.dispatchEvent(new Event('input',{bubbles:true}));
},v);
const snap=async name=>{
    await p.waitForTimeout(240);
    return PNG.sync.read(await p.screenshot({path:qa+'/'+name+'.png'})).data;
};
const delta=(a,b)=>{
    let sum=0,n=0;
    for(let i=0;i<a.length;i++)if(i%4!==3){sum+=Math.abs(a[i]-b[i]);n++}
    return +(sum/n).toFixed(3);
};
const frozen=async()=>{
    const a=await layers();assert.equal(a.length,2);
    assert.ok(a.every(l=>l.speed===0),JSON.stringify(a));
    await p.waitForTimeout(200);
    assert.deepEqual(a,await layers());
};
let timer;
try{
    await p.locator('.chip').click();
    await bg.locator('summary').click();
    await count(2);
    await p.waitForTimeout(600);
    assert.match(await bg.innerText(),/仅播放时动态/);
    await frozen();

    // Hide the foreground during the RGB comparisons only, leaving the full
    // backdrop (including its scrim) rendered by the actual built application.
    const mask=await p.addStyleTag({content:'.panelAnchor,[data-visualizer-style]{opacity:0!important;transition:none!important}'});
    const mixed=await snap('mixed');
    report.noise=delta(mixed,await snap('repeat'));
    await button('仅封面取色');
    const cover=await snap('cover-only');
    report.source=delta(mixed,cover);
    assert.ok(report.source>report.noise+1);
    await button('封面与主题');
    report.roundTrip=delta(mixed,await snap('mixed-restored'));
    assert.ok(report.roundTrip<.1);
    await button('像素');
    await count(1);
    assert.doesNotMatch(await bg.innerText(),/流体扭曲/);
    const dots=await snap('dots-55');
    await slider(4,0);
    report.opacity=delta(dots,await snap('dots-0'));
    assert.equal((await layers())[0].alpha,'0');
    assert.ok(report.opacity>1);
    await button('流体');await count(1);
    assert.doesNotMatch(await bg.innerText(),/像素尺寸/);
    await button('混合');await count(2);
    assert.equal((await layers())[1].alpha,'0');
    await slider(4,.55);
    await slider(0,.8);
    const scrim=await snap('overlay-80');
    await setting(2);
    report.overlay=delta(scrim,await snap('overlay-off'));
    assert.ok(report.overlay>5);
    await setting(2);
    await mask.evaluate(el=>el.remove());

    await setting(0);
    await p.waitForTimeout(220);
    const slow=await layers();await p.waitForTimeout(240);
    assert.ok((await layers()).every((v,i)=>v.frame>slow[i].frame));
    await setting(0);await p.waitForTimeout(150);await frozen();
    const signal=()=>h.binary(5450+(Date.now()-startMs),true);
    const startMs=Date.now();
    h.send(frame(5450,true));signal();timer=setInterval(signal,65);
    await p.waitForFunction(()=>document.querySelector('main').dataset.paused==='false'&&
        document.querySelector('div[data-paper-shader]').paperShaderMount.speed>.32);
    report.playing=await layers();assert.ok(+report.playing[1].alpha>.55);
    await toggle('静态效果');await p.waitForTimeout(200);await frozen();
    assert.ok(await bg.getByLabel('切换样式时柔和过渡').isDisabled());
    await toggle('静态效果');
    await p.waitForFunction(()=>document.querySelector('div[data-paper-shader]').paperShaderMount.speed>.32);
    clearInterval(timer);h.send(frame(6450,false));
    await p.waitForSelector('main[data-paused=true]');await p.waitForTimeout(140);await frozen();
    await toggle('显示背景');await count(0);
    await toggle('显示背景');await count(2);
    await toggle('切换样式时柔和过渡');
    await pick('still');await p.waitForSelector('[data-visualizer-style=still]');
    await p.waitForFunction(()=>window.styleSwitches.length>=2);
    report.transition=await p.evaluate(()=>window.styleSwitches);
    await count(0);assert.match(await bg.innerText(),/独立背景/);
    await toggle('切换样式时柔和过渡');await pick('classic');await count(2);
    await p.waitForTimeout(350);
    assert.deepEqual(report.transition,await p.evaluate(()=>window.styleSwitches));
    for(const name of ['common','monet','nomand','sora','latent']){
        await bg.getByLabel('背景效果').selectOption(name);await p.waitForTimeout(name==='monet'?900:380);
        assert.doesNotMatch(await bg.innerText(),/未能载入/);
        if(name==='monet'||name==='nomand')
            assert.ok(await bg.getByRole('button',{name:'自定义图片',exact:true}).isDisabled());
    }
    await count(2);
    h.send({...track,coverUrl:''});
    await bg.getByText('暂无封面',{exact:false}).waitFor();
    h.send({...track,coverUrl:'/cover?v=2'});
    await bg.getByText('暂无封面',{exact:false}).waitFor({state:'detached'});
    await button('仅封面取色');await button('流体');
    const stored=await p.evaluate(()=>JSON.parse(localStorage.getItem('latent_background_tuning')));
    assert.equal(stored.displayMode,'mesh');
    assert.equal(stored.colorSource,'cover-only');
    assert.equal(stored.overlayOpacity,.8);
    await p.reload();await p.locator('.chip').click();await bg.locator('summary').click();await count(1);
    for(const name of ['流体','仅封面取色'])
        assert.equal(await bg.getByRole('button',{name,exact:true}).getAttribute('aria-pressed'),'true');
    assert.deepEqual(h.err,[]);assert.deepEqual(h.external,[]);
    writeFileSync(qa+'/results.json',JSON.stringify(report,null,2));
    console.log('Background settings passed',report);
}catch(error){
    console.error(report,h.err,h.messages.slice(-3));throw error;
}finally{
    clearInterval(timer);await h.close();
}
