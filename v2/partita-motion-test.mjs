// node v2/partita-motion-test.mjs [--measure|--compare] [--dot]
// Real built Folia, a generated lyric, and the same virtual Framer clock as
// the style audit. No installed player, music, credentials or GPU models.
import assert from 'node:assert/strict';
import {mkdirSync, readFileSync, writeFileSync} from 'node:fs';
import {PNG} from 'pngjs';
import {start} from './harness.mjs';
import {before,wall} from './tape.mjs';

const measure=process.argv.includes('--measure');
const compare=process.argv.includes('--compare');
assert.ok(!(measure&&compare));
const dot=process.argv.includes('--dot');
const root='checks/v2/partita-sharp/'+(measure?'prior':'current')+(dot?'-dot':'-glyph');
const prior=compare?JSON.parse(readFileSync(root.replace('current-','prior-')+'/results.json','utf8')):null;
mkdirSync(root,{recursive:true});
const first=dot?'●':'泪';
const lyric={type:'lyrics',hasWordSync:true,lines:[{
    text:first+'光',startMs:0,endMs:3400,words:[
        {text:first,startMs:0,endMs:900},{text:'光',startMs:1900,endMs:3400}
    ]
}]};
const dpr=2.25;
const host=await start(1707,960,{ms:0,play:true,noCover:true,wall,lyrics:lyric,dpr,physical:true,
    before:async(p,ctx)=>{
        await before(p,ctx,{mode:'partita',opts:{background:false}});
        await p.addInitScript(()=>localStorage.setItem('partita_tuning',
            JSON.stringify({showGuideLines:false,useSemanticLayout:false})));
    }});
const p=host.page;
const clip={x:490,y:190,width:660,height:560};
const snap=name=>p.screenshot({path:root+'/'+name+'.png',clip,scale:'device'});
const round=v=>+v.toFixed(3);
// Foreground-only edge width in physical pixels. Normalize by the current
// frame's brightness and contour length so fading and motion stay intact.
function contour(bytes){
    const {data,width:w,height:h}=PNG.sync.read(bytes);
    const c=(x,y)=>data[(y*w+x)*4];
    let peak=0,grad=0,mid=0,power=0;
    for(let i=0;i<data.length;i+=4)peak=Math.max(peak,data[i]);
    for(let y=1;y<h-1;y++)for(let x=1;x<w-1;x++){
        const a=c(x,y)/peak;
        const g=Math.hypot(c(x+1,y)-c(x-1,y),c(x,y+1)-c(x,y-1))/(2*peak);
        grad+=g;power+=g*g;
        if(a>.1&&a<.9)mid++;
    }
    return {peak,edge:round(mid/grad),contrast:round(power/grad)};
}
const frames=[];
try{
    await p.waitForFunction(()=>document.querySelector('main[data-mode=partita] .whitespace-nowrap .relative'),null,{polling:25});
    await p.addStyleTag({content:`
        body, main.scene {background:black!important}
        .panelAnchor,.demoStrip {visibility:hidden!important}
        body.measure .whitespace-nowrap > [aria-hidden=true],
        body.measure [data-skip] {visibility:hidden!important}
    `});
    await p.evaluate(()=>document.fonts.ready.then(()=>true));
    const tick=async t=>{
        await p.evaluate(t=>window.__frameTime(t),t);
        host.binary(t,true);
        await p.evaluate(()=>window.__received());
        await p.evaluate(()=>window.__advance());
        await p.waitForTimeout(5);
    };
    for(let i=0;i<5;i++)await tick(0);
    for(let i=1;i<=124;i++){
        const ms=Math.round(1000*i/60);
        await tick(ms);
        if(![3,5,7,10,12,15,19,24,35,47,58,70,88,109,112,115,124].includes(i))continue;
        const second=i>90;
        const info=await p.evaluate(second=>{
            const words=[...document.querySelectorAll('main .origin-center.whitespace-nowrap.will-change-transform')];
            const word=words[Number(second)];
            for(const node of words)node.toggleAttribute('data-skip',node!==word);
            const body=word.querySelector(':scope > .relative'),halo=word.querySelector(':scope > [aria-hidden=true] > span');
            const line=word.closest('.max-w-5xl'),area=line.parentElement;
            const r=body.getBoundingClientRect(),m=new DOMMatrix(getComputedStyle(word).transform);
            const round=v=>+v.toFixed(4);
            return {text:body.textContent,rect:[r.x,r.y,r.width,r.height].map(round),
                body:getComputedStyle(body).filter,line:getComputedStyle(line).filter,
                layers:[word,area].map(el=>getComputedStyle(el).willChange),
                scale:round(Math.hypot(m.a,m.b)),halo:+getComputedStyle(halo).opacity,
                opacity:+getComputedStyle(word).opacity};
        },second);
        assert.equal(info.text,second?'光':first);
        if([5,7,10,19,47,88,112].includes(i))await snap('full-'+ms);
        await p.evaluate(()=>document.body.classList.add('measure'));
        const metric=contour(await snap('face-'+ms));
        await p.evaluate(()=>document.body.classList.remove('measure'));
        frames.push({ms,...info,...metric});
        console.log(ms,info.scale,info.line,info.body,info.halo,metric.edge,metric.peak);
    }
    const opening=frames.filter(f=>f.text===first);
    const max=Math.max(...opening.map(x=>x.scale));
    assert.ok(max>1.5*opening[0].scale);
    assert.ok(opening.at(-1).scale<.8*max);
    assert.ok(Math.max(...frames.map(x=>x.halo))>.85);
    if(!measure){
        if(prior)assert.equal(prior.length,frames.length);
        for(const [i,f] of frames.entries()){
            assert.equal(f.body,'none');assert.equal(f.line,'none');
            assert.deepEqual(f.layers,['auto','auto']);
            assert.ok(f.peak>0&&f.edge>0&&f.edge<2.5,'Blurry glyph at '+f.ms+'ms');
            if(prior){
                const b=prior[i];
                for(const key of ['ms','text'])assert.equal(f[key],b[key]);
                for(const key of ['halo','scale','opacity'])assert.ok(Math.abs(f[key]-b[key])<.001,key+' timing');
                assert.ok(f.rect.every((x,j)=>Math.abs(x-b.rect[j])<.5),'glyph position');
                if(f.ms<=200 || (f.ms>=1800&&f.ms<1900)){
                    assert.ok(b.edge>f.edge*2,'expected sharper entrance at '+f.ms);
                    assert.ok(f.contrast>b.contrast,'expected stronger contrast at '+f.ms);
                }
            }
        }
    }
    assert.deepEqual([host.err,host.external,host.out],[[],[],[]]);
}finally{
    writeFileSync(root+'/results.json',JSON.stringify(frames,null,2));
    await host.close();
}
