// node v2/startup-test.mjs. Cold, serial, disposable Edge processes.
// Navigation timing is recorded by each document. No staging build or installed
// plugin, player, network service outside localhost, or audio device is used.
import {readFileSync,writeFileSync,mkdirSync,existsSync} from 'node:fs';
import {dirname,resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import {createHash} from 'node:crypto';
import {setTimeout as delay} from 'node:timers/promises';
import assert from 'node:assert/strict';

const root=resolve(dirname(fileURLToPath(import.meta.url)),'..');
process.chdir(root);
assert.ok(existsSync('v2/bridge-main.js'),'An existing synthetic harness bridge is required');
const edge=process.env.EDGE_PATH||['C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
  'C:/Program Files/Microsoft/Edge/Application/msedge.exe','/usr/bin/microsoft-edge'].find(existsSync);
assert.ok(edge,'Set EDGE_PATH for this headless benchmark');
process.env.CHROME_PATH=edge;
const {start}=await import('./harness.mjs');
const out='checks/v2/startup-qa';
mkdirSync(out,{recursive:true});
if(process.argv.includes('--report-only')){
  markdown(JSON.parse(readFileSync(out+'/startup.json','utf8')));
  process.exit(0);
}
const entries={old:'checks/v2/archive-031/dist2',current:'dist2'};
const width=960,height=540;
const readBuild=folder=>{
  const html=readFileSync(folder+'/index.html');
  return {version:JSON.parse(readFileSync(folder+'/plugin.json','utf8')).version,bytes:html.length,
    sha256:createHash('sha256').update(html).digest('hex')};
};
const builds={old:readBuild(entries.old),current:readBuild(entries.current)};

// Every metric below uses performance.timeOrigin, independent of Node launch,
// polling and teardown. No readPixels, screenshots, sleeps or fake clocks.
function observe(expected){
  const s=window.__startup={};
  const mark=()=>performance.now();
  const rendered=new WeakMap();
  const proto=WebGL2RenderingContext.prototype;
  const draw=proto.drawArrays;
  let started=false, watch;
  const words=()=>document.querySelectorAll('main[data-mode="classic"][data-active="1"] .origin-center.whitespace-nowrap');
  function inspect(){
    if(started)return;
    if(s.lyric==null){
      const nodes=words();
      if(nodes.length>=6 && [...nodes].slice(0,6).every((el,i)=>el.textContent.includes('沿着微光出发'[i]))){
        s.lyric=mark();watch.disconnect();
      }
    }
    const canvases=[...document.querySelectorAll('main canvas')].filter(c=>c.parentElement?.paperShaderMount);
    if(canvases.length!==expected || !canvases.every(c=>rendered.has(c)))return;
    if(s.background==null)s.background=Math.max(...canvases.map(c=>rendered.get(c)));
    if(s.cover==null){
      const cover=performance.getEntriesByName(location.origin+'/cover?v=1').at(-1);
      if(cover)s.cover=cover.responseEnd;
    }
    if(s.lyric==null || s.cover==null || !canvases.every(c=>rendered.get(c)>=s.cover))return;
    s.ready=mark();
    started=true;
    proto.drawArrays=draw;
    requestAnimationFrame(()=>{
      s.raf1=mark();
      requestAnimationFrame(()=>{
        s.afterTwo=mark();
        const line=words()[0]?.closest('.max-w-6xl');
        const rect=line?.getBoundingClientRect();
        s.inViewport=!!rect && rect.width>0 && rect.height>0 && rect.bottom>0 && rect.top<innerHeight;
        s.lineOpacity=line?Number(getComputedStyle(line).opacity):0;
        s.wordCount=words().length;
        s.canvasCount=canvases.length;
        const main=document.querySelector('main');
        s.active=Number(main?.dataset.active);
        s.ink=Number(main?.dataset.ink);
        s.paused=main?.dataset.paused==='true';
        s.mode=main?.dataset.mode;
        s.fallback=!!document.querySelector('.recovery');
        s.complete=true;
      });
    });
  }
  watch=new MutationObserver(inspect);
  watch.observe(document,{subtree:true,childList:true,attributes:true,attributeFilter:['data-active']});
  proto.drawArrays=function(...args){
    const result=draw.apply(this,args);
    const canvas=this.canvas;
    if(canvas?.parentElement?.paperShaderMount && canvas.width>=innerWidth*.95 && canvas.height>=innerHeight*.95){
      rendered.set(canvas,mark());
      inspect();
    }
    return result;
  };
}

const round=v=>Math.round(v*100)/100;
const numbers=values=>values.map(round);
async function measure(build,sequence,pair,warmup){
  process.env.PLUGIN_DIR=entries[build];
  const expected=2; // Folia's fluid + dither layers, including paused frames.
  const network={localRequests:0,images:0,fonts:0,bridge:0,ws:0,failed:0,httpErrors:0};
  const h=await start(width,height,{ms:5450,play:false,dpr:1,
    initial:{displayFps:60,foliaHandwriting:false},
    before:async page=>{
      page.on('request',r=>{
        if(r.url().startsWith('http://127.0.0.1:'))network.localRequests++;
        if(r.resourceType()==='image')network.images++;
        if(r.resourceType()==='font')network.fonts++;
        if(r.url().includes('/am-lyrics-bridge.js'))network.bridge++;
      });
      page.on('response',r=>{if(r.status()>=400)network.httpErrors++});
      page.on('requestfailed',()=>network.failed++);
      page.on('websocket',()=>network.ws++);
      await page.addInitScript(observe,expected);
    }
  });
  try{
    const p=h.page;
    try {await p.waitForFunction(()=>window.__startup?.complete,null,{timeout:9000});}
    catch {
      const info=await p.evaluate(()=>({startup:window.__startup,active:document.querySelector('main')?.dataset.active,
        words:document.querySelectorAll('.origin-center.whitespace-nowrap').length,
        covers:performance.getEntriesByType('resource').filter(r=>r.name.includes('/cover')).length,
        canvases:[...document.querySelectorAll('canvas')].map(c=>[c.width,c.height,!!c.parentElement?.paperShaderMount])}));
      throw new Error('Startup timeout '+JSON.stringify(info));
    }
    const metrics=await p.evaluate(()=>{
      const nav=performance.getEntriesByType('navigation')[0];
      const s=window.__startup;
      return {...s,htmlReceived:nav.responseEnd,interactive:nav.domInteractive,
        dom:nav.domContentLoadedEventEnd,load:nav.loadEventEnd,
        firstContentfulPaint:performance.getEntriesByName('first-contentful-paint')[0]?.startTime??null};
    });
    for(const k of Object.keys(metrics))if(typeof metrics[k]==='number')metrics[k]=round(metrics[k]);
    const networkStats={...network,external:h.external.length,errors:h.err.length,
      media:h.requests.filter(r=>r.startsWith('/media/')).length,
      handwriting:h.requests.filter(r=>r.includes('private/') || r.includes('stroke-engine')).length};
    const row={sequence,pair,warmup,build,edge:p.context().browser().version(),...metrics,network:networkStats};
    console.log(warmup?'warmup':sequence,build,metrics.dom,metrics.lyric,metrics.background,metrics.afterTwo);
    assert.ok(metrics.inViewport&&metrics.lineOpacity>0&&!metrics.fallback&&metrics.active===1&&metrics.wordCount>=6,JSON.stringify(row));
    assert.ok(metrics.ink===0&&metrics.paused&&metrics.mode==='classic',JSON.stringify(row));
    assert.equal(metrics.canvasCount,expected);
    assert.ok(metrics.afterTwo>metrics.raf1&&metrics.raf1>metrics.ready&&metrics.ready>=metrics.lyric);
    assert.ok(networkStats.bridge===1&&networkStats.ws===1&&networkStats.handwriting===0);
    assert.equal(networkStats.external+networkStats.errors+networkStats.failed+networkStats.httpErrors,0);
    return row;
  } finally {await h.close()}
}

const rows=[];
const meta={builds,width,height,dpr:1,hostFps:60,pausedMs:5450,handwriting:false,
  notes:'Serial fresh Edge processes and contexts. First pair is warmup. In-page milliseconds from navigation. OS and GPU caches not cleared.'};
const readSummary=values=>{
  const sorted=[...values].sort((a,b)=>a-b);
  const percentile=p=>{
    const k=p*(sorted.length-1),i=Math.floor(k);
    return round(sorted[i]+(sorted[Math.ceil(k)]-sorted[i])*(k-i));
  };
  return {n:sorted.length,median:percentile(.5),q25:percentile(.25),q75:percentile(.75),
    min:sorted[0],max:sorted.at(-1),mean:round(sorted.reduce((a,b)=>a+b,0)/sorted.length)};
};
const keys=['htmlReceived','interactive','dom','lyric','cover','background','ready','afterTwo'];
const summarize=build=>{
  const data=rows.filter(r=>!r.warmup&&r.build===build);
  return Object.fromEntries(keys.map(k=>[k,readSummary(data.map(r=>r[k]))]));
};
for(let pair=0;pair<=8;pair++){
  const order=pair%2===1?['old','current']:['current','old'];
  for(const build of order){
    const r=await measure(build,rows.length+1,pair,pair===0);
    rows.push(r);
    writeFileSync(out+'/startup.json',JSON.stringify({meta,rows},null,2)+'\n');
    await delay(250);
  }
}
assert.deepEqual(readBuild(entries.old),builds.old,'Archived build changed during measurement');
assert.deepEqual(readBuild(entries.current),builds.current,'Current build changed during measurement');
const old=summarize('old'),current=summarize('current');
const pairs=Array.from({length:8},(_,i)=>{
  const a=rows.filter(r=>r.pair===i+1);
  return round(a.find(r=>r.build==='old').afterTwo-a.find(r=>r.build==='current').afterTwo);
});
const result={meta,rows,summary:{old,current,pairedSavingsMs:numbers(pairs),wins:pairs.filter(d=>d>0).length}};
writeFileSync(out+'/startup.json',JSON.stringify(result,null,2)+'\n');
console.log(JSON.stringify(result.summary,null,2));
markdown(result);

function markdown({meta:record,rows:samples,summary}){
  const {old:a,current:b,wins}=summary;
  const {old:before,current:after}=record.builds;
  const used=samples.filter(r=>!r.warmup);
  const count=field=>used.reduce((n,r)=>n+r.network[field],0);
  const human=v=>v.toLocaleString('en-US');
  const ms=n=>n.toFixed(2);
  const medianGain=a.afterTwo.median-b.afterTwo.median;
  const sizeGain=100*(1-after.bytes/before.bytes);
  const f=(label,k)=>'| '+label+' | '+ms(a[k].median)+' | '+ms(b[k].median)+' |';
  const range=r=>ms(r.min)+' 至 '+ms(r.max);
  const txt=[
    '# 流光歌词页冷启动对照',
    '',
    '两帧后就绪的中位耗时从 **'+ms(a.afterTwo.median)+' 毫秒**变为 **'+ms(b.afterTwo.median)+' 毫秒**，'+
    (medianGain>=0?'减少 ':'增加 ')+ms(Math.abs(medianGain))+' 毫秒（'+(100*Math.abs(medianGain)/a.afterTwo.median).toFixed(1)+'%）。'+
    '新版在 8 组配对中有 '+wins+' 组耗时更低。单页 HTML 由 '+human(before.bytes)+' 字节减至 '+human(after.bytes)+' 字节，缩小 '+sizeGain.toFixed(1)+'%。',
    '',
    '| 导航后各阶段的中位耗时，毫秒 | '+before.version+' | '+after.version+' |',
    '| --- | ---: | ---: |',
    f('HTML 接收完成','htmlReceived'),f('DOMContentLoaded 结束','dom'),
    f('活动行 6 个字均已进入 DOM','lyric'),f('全部背景画布已提交首轮绘制','background'),
    f('活动行与封面响应后的背景绘制均就绪','ready'),f('再经过两次动画帧回调','afterTwo'),
    '',
    '末项实测范围为旧版 '+range(a.afterTwo)+' 毫秒，新版 '+range(b.afterTwo)+' 毫秒。各阶段均从同一导航起点独立计时，分项不能相加。',
    '',
    '## 测试条件',
    '',
    '- 无头 Edge '+used[0].edge+'，'+record.width+' × '+record.height+'，像素比 1。每轮启动新的浏览器进程和临时上下文，计时排除进程创建。每版先预热 1 轮，再按新旧交替先后顺序串行测 8 轮。保留全部有效轮次，未清空系统文件或 GPU 缓存。',
    '- 使用同一本机回环服务、模拟桥、合成封面和无声歌词，暂停在 5.45 秒，模拟宿主 60 帧，关闭逐笔手写。两版均使用流光默认设置，隐现背景包含流体和像素两个画布。',
    '- 等到活动行出现、封面响应完成且所有背景画布提交过此后的绘制，再等待两次 requestAnimationFrame 回调。末次确认歌词在视口内且行透明度大于零。没有读取 GPU 帧缓冲，无法证明显示器实际呈现时刻。',
    '- 16 个正式样本合计 '+count('localRequests')+' 次本地 HTTP 请求，'+count('ws')+' 次本地 WebSocket 连接，'+count('external')+' 次外部请求。脚本或控制台错误 '+count('errors')+' 次，请求失败或 HTTP 错误 '+(count('failed')+count('httpErrors'))+' 次。额外媒体请求 '+count('media')+' 次，手写资源请求 '+count('handwriting')+' 次。',
    '',
    '本次比较两份完整构建，无法分离字体、图片、背景等各项修改的独立收益。结果限于此环境的冷页面加载，未测真实宿主切换、播放期间交互或热页面恢复。具体构建摘要、预热和每轮原始值见 [startup.json](startup.json)。',
    '',
  ].join('\n');
  writeFileSync(out+'/startup.md',txt);
}
