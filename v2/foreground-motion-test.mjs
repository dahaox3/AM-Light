// node v2/foreground-motion-test.mjs [path-to-0.5.2-public-plugin]
// Only generated words, a local bridge, and the built renderer. The measuring
// pass isolates the glyph face without changing any filter or transformation.
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {mkdirSync,readFileSync,writeFileSync} from 'node:fs';
import {PNG} from 'pngjs';
import {start} from './harness.mjs';
import {before,wall} from './tape.mjs';

const output='checks/v2/foreground-053',current=process.env.PLUGIN_DIR||'dist2';
const round=v=>+v.toFixed(3);
const shots={
  cadenza:[3,6,10,24,60,69,72,78,93,107,142,186,192,211,213],
  claddagh:[3,6,12,24,40,60],
  monet:[93,119,120,121,123,126,141,170],
};
const mainLine={text:'Bright winter rain',startMs:0,endMs:3300,words:[
  {text:'Bright',startMs:0,endMs:920},{text:'winter',startMs:1300,endMs:2070},{text:'rain',startMs:2220,endMs:3000},
]};
const shortLine={text:'Flash',startMs:3500,endMs:3650,words:[{text:'Flash',startMs:3500,endMs:3610}]};
const rows=['Bright winter rain','Long river runs','Cold clear skies'].map((text,i)=>{
  const startMs=i*2000;
  return {text,startMs,endMs:startMs+1990,words:text.split(' ').map((text,j)=>({
    text,startMs:startMs+j*650,endMs:startMs+(j+1)*650,
  }))};
});

// Normalize 10–90% coverage by total gradient so size, angle and fading
// don't dictate the result. Distances are in physical device pixels.
function edgeWidth(bytes){
  const {data,width:w,height:h}=PNG.sync.read(bytes);
  const c=(x,y)=>data[(y*w+x)*4];
  let peak=0,grad=0,mid=0;
  for(let i=0;i<data.length;i+=4)peak=Math.max(peak,data[i]);
  for(let y=1;y<h-1;y++)for(let x=1;x<w-1;x++){
    grad+=Math.hypot(c(x+1,y)-c(x-1,y),c(x,y+1)-c(x,y-1))/(2*peak);
    if(c(x,y)>peak*.1&&c(x,y)<peak*.9)mid++;
  }
  assert.ok(peak>0&&grad>0&&mid>0,'empty text face');
  return round(mid/grad);
}

function sample({mode,ms}){
  const root=document.querySelector('main');
  root.querySelector('[data-face]')?.removeAttribute('data-face');
  const css=el=>getComputedStyle(el);
  const blur=el=>Number(css(el).filter.match(/blur\(([\d.]+)px\)/)?.[1]||0);
  const scale=el=>{const m=new DOMMatrix(css(el).transform);return Math.hypot(m.a,m.b)};
  const extra={};
  let body,outer,line;
  if(mode==='cadenza'){
    const text=ms>=3500?'Flash':ms<1120?'Bright':ms<=2080?'winter':'rain';
    const faces=root.querySelectorAll('div.whitespace-nowrap > span:first-child');
    body=[...faces].find(el=>el.textContent.trim()===text);
    if(!body)throw Error('Missing '+text+' at '+ms+'ms, on screen: '+root.innerText.slice(0,120));
    outer=body.parentElement.parentElement;
    line=outer.parentElement.parentElement;
    extra.glow=[...body.nextElementSibling.children].filter(el=>css(el).textShadow!=='none').length;
    extra.layer=css(outer).willChange;
  }else if(mode==='claddagh'){
    const ring=[...root.querySelectorAll('span')].filter(el=>el.textContent.trim()&&css(el).willChange.includes('text-shadow'));
    const rank=el=>scale(el)*Number(css(el).opacity);
    body=outer=ring.sort((a,b)=>rank(b)-rank(a))[0];
    line=outer.closest('.relative.flex.flex-col.items-center.justify-center.overflow-hidden.select-none');
    extra.depth=Math.max(...ring.filter(el=>Number(css(el).opacity)>0).map(blur));
    extra.glow=css(body).textShadow!=='none'||css(body).filter.includes('drop-shadow');
  }else{
    const rows=[...root.querySelectorAll('div.absolute.top-0.min-w-0.will-change-transform')];
    outer=line=rows.find(el=>css(el).zIndex==='4');
    body=line.querySelector('span.inline-block > span.relative');
    // The whole rail slides in after asynchronous font loading. Compare
    // the lyric's motion within that rail, retaining screen coordinates too.
    extra.railTop=line.parentElement.getBoundingClientRect().y;
    extra.context=rows.filter(el=>el!==line).map(el=>[el.textContent.trim()[0],blur(el)]);
    extra.sweep=!!line.querySelector('span[aria-hidden][style*="mask-image"]');
  }
  body.setAttribute('data-face','');
  const r=body.getBoundingClientRect();
  return {ms,text:body.textContent.trim(),rect:[r.x,r.y,r.width,r.height],scale:scale(outer),
    opacity:Number(css(body).opacity)*Number(css(line).opacity),body:blur(body),line:blur(line),...extra};
}

async function render(mode,folder){
  const lyrics={type:'lyrics',hasWordSync:true,lines:mode==='cadenza'?[mainLine,shortLine]:rows};
  const host=await start(1707,960,{ms:0,play:true,noCover:true,wall,lyrics,dpr:2.25,physical:true,
    before:(page,ctx)=>before(page,ctx,{mode,opts:{background:false,quality:'native'}})});
  const p=host.page,frames=[];
  try{
    await p.waitForFunction(m=>{
      const root=document.querySelector('main[data-active="0"]');
      const ready={
        cadenza:'canvas',
        claddagh:'span[style*="will-change"][style*="text-shadow"]',
        monet:'div.absolute.top-0.min-w-0.will-change-transform span.inline-block > span.relative',
      };
      return root?.dataset.mode===m&&!!root.querySelector(ready[m]);
    },mode,{polling:25,timeout:8000});
    await p.addStyleTag({content:`
      body,main.scene{background:black!important}
      .panelAnchor,.demoStrip,body.measure main *{visibility:hidden!important}
      body.measure main span[data-face]{visibility:visible!important;color:white!important;text-shadow:none!important}
    `});
    await p.evaluate(()=>document.fonts.ready.then(()=>true));
    for(let i=-3;i<=shots[mode].at(-1);i++){
      const ms=Math.max(0,Math.round(i*1000/60));
      await p.evaluate(t=>window.__frameTime(t),ms);
      host.binary(ms,true);
      await p.evaluate(()=>window.__received());
      await p.evaluate(()=>window.__advance());
      await p.waitForTimeout(4);
      if(!shots[mode].includes(i))continue;
      const f=await p.evaluate(sample,{mode,ms});
      const [x,y,w,h]=f.rect;
      const clip={x:Math.max(0,Math.floor(x-42)),y:Math.max(0,Math.floor(y-42)),
        width:Math.ceil(w+84),height:Math.ceil(h+84)};
      const name=folder+'/'+mode+'-'+ms;
      if([6,72,93,120,123,192,211].includes(i))await p.screenshot({path:name+'.png',clip,scale:'device'});
      if(mode!=='cadenza'||ms<3000||ms>=3500){
        await p.evaluate(()=>document.body.classList.add('measure'));
        f.edge=edgeWidth(await p.screenshot({clip,scale:'device'}));
        await p.evaluate(()=>document.body.classList.remove('measure'));
      }
      frames.push(f);
      console.log(mode,ms,f.text,f.body,f.line,round(f.scale),f.edge??'exit');
    }
    assert.deepEqual([host.err,host.external,host.out],[[],[],[]]);
    return frames;
  }catch(e){
    console.error(mode,host.err,host.messages.slice(-3));
    throw e;
  }finally{await host.close()}
}

async function run(dir,label){
  process.env.PLUGIN_DIR=dir;
  const folder=output+'/'+label;
  mkdirSync(folder,{recursive:true});
  const results={sha256:createHash('sha256').update(readFileSync(dir+'/index.html')).digest('hex')};
  for(const mode of Object.keys(shots))results[mode]=await render(mode,folder);
  writeFileSync(folder+'/frames.json',JSON.stringify(results,null,2));
  return results;
}

const old=process.argv[2]?await run(process.argv[2],'previous'):null;
const result=await run(current,'current');
for(const mode of Object.keys(shots))for(const [i,f] of result[mode].entries()){
  const at=mode+' '+f.ms;
  if(f.edge!==undefined){
    assert.equal(f.line+f.body,0,at+' main lyric still blurred');
    assert.ok(f.edge<2.75,at+' wide glyph edge '+f.edge);
  }else assert.ok(f.line>5,at+' missing exit blur');
  if(old){
    const b=old[mode][i];
    assert.equal(f.text,b.text,at);
    assert.ok(Math.abs(f.scale-b.scale)<.005,at+' scale');
    assert.ok(Math.abs(f.opacity-b.opacity)<.01,at+' opacity');
    const railShift=(f.railTop??0)-(b.railTop??0);
    assert.ok(f.rect.every((n,k)=>Math.abs(n-b.rect[k]-(k===1?railShift:0))<.5),at+' layout');
    assert.equal(f.glow,b.glow,at+' halo');
    assert.equal(f.depth,b.depth,at+' depth');
    if(!f.edge)assert.equal(f.line,b.line,at+' exit');
    if((mode==='cadenza'&&[100,1200,1300].includes(f.ms))||
       (mode==='claddagh'&&f.ms===100)||(mode==='monet'&&f.ms===2000))
      assert.ok(b.edge>f.edge*1.5,at+' entrance '+b.edge+' -> '+f.edge);
  }
}
assert.ok(result.cadenza.every(f=>f.layer==='transform'));
assert.ok(result.cadenza.some(f=>f.glow>1&&f.scale>1.8));
assert.ok(result.claddagh.every(f=>f.depth>3));
assert.ok(result.claddagh.some(f=>f.glow&&f.scale>1.7));
assert.ok(result.monet.every(f=>f.sweep&&f.text===(f.ms<2000?'Bright':'Long')));
assert.ok(result.monet.at(1).context.some(([k,v])=>k==='L'&&v>.6));
assert.ok(result.monet.at(-1).context.some(([k,v])=>k==='B'&&v>1));
console.log('Verified',result.sha256);
