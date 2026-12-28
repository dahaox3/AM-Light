// Isolated test of an archived build and a synthetic page.
// No server, player, real bridge, account, saved options or network involved.
import assert from 'node:assert/strict';
import {existsSync,readFileSync,statSync} from 'node:fs';
import {join,dirname,resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import {createHash} from 'node:crypto';
import {spawnSync} from 'node:child_process';
import {chromium} from 'playwright-core';
import {splitAssets,inlineAssets} from './lazy-assets.mjs';

const root=resolve(dirname(fileURLToPath(import.meta.url)),'..');
const archive=join(root,'checks/v2/archive-031');
const entry=[join(archive,'dist2/index.html'),join(archive,'index.html')].find(existsSync);
assert.ok(entry,'Supply an archived 0.3.1 page in checks/v2/archive-031');
const out=join(root,'checks/v2/lazy-qa');
const input=readFileSync(entry,'utf8');
const result=splitAssets(input,out);
const names=[...new Set(result.match(/media\/[a-f0-9]{64}\.(?:png|woff2)/g))];
const images=names.filter(f=>f.endsWith('.png'));
const fonts=names.filter(f=>f.endsWith('.woff2'));
assert.equal(fonts.length,2);
assert.equal(images.length,26);
assert.ok(Buffer.byteLength(result)<Buffer.byteLength(input)*.48);
assert.equal(result.match(/<script\b/g).length,input.match(/<script\b/g).length);
assert.equal(result.match(/__amFoliaLocalMedia\(["'`]media\//g)?.length,26);
assert.equal(result.match(/data:image\/png;base64,/g)?.length,3);
assert.equal(result.match(/data:font\/woff2;base64,/g)?.length||0,0);
assert.equal(result.includes('?token='),input.includes('?token='));
assert.equal(splitAssets(input,out)===result,true);
assert.equal(splitAssets(result,out)===result,true);
assert.equal(inlineAssets(result,out)===input,true,'Archive round trip failed');
assert.equal(inlineAssets(input,out)===input,true);
const compiled=result.split('<script type="module">')[1].split('</script>')[0];
const syntax=spawnSync(process.execPath,['--input-type=module','--check'],{input:compiled,windowsHide:true});
assert.equal(syntax.status,0,'Split archive must remain a valid JavaScript module');
for(const path of names){
  const b=readFileSync(join(out,path));
  assert.equal(createHash('sha256').update(b).digest('hex'),path.slice(6,70));
  assert.ok(b.length>=8192);
}
console.log('Archive bytes',Buffer.byteLength(input),'->',Buffer.byteLength(result),
  'woff2',fonts.length,'png',images.length,'media bytes',names.reduce((n,path)=>n+statSync(join(out,path)).size,0));

const fontRules=input.match(/@font-face\{font-family:Folia Noto Serif SC;[^{}]+\}/g);
const png='data:image/png;base64,'+readFileSync(join(out,images[0])).toString('base64');
const tiny=input.match(/data:image\/png;base64,[a-zA-Z0-9+/=]{80,110}(?=")/)[0];
const extra='@font-face{font-family:CustomEmoji;font-style:normal;font-weight:400;font-display:swap;src:url(data:font/woff2;base64,QUJD)format("woff2")}';
const customAssignment='const themeImage="'+png+'";';
const customFont=fontRules[0].replace('Folia Noto Serif SC','FoliaNotoSerifSC');
const customPage='<style>'+customFont+'</style><script type="module">'+customAssignment+'</script>';
assert.equal(splitAssets(customPage,out)===customPage,true,'Leave custom themes and near-matching font names intact');
const imageLoaders=images.map((path,index)=>{
  const raw=readFileSync(join(out,path)).toString('base64');
  const quote=['\x60','"',"'"][index%3];
  return '()=>{qSn='+quote+'data:image/png;base64,'+raw+quote+'}';
});
const testHtml='<!doctype html><html><head><meta charset="utf-8"><style>'+fontRules.join('')+extra+
    'body{font:16px sans-serif}</style></head><body><span>中</span><script type="module">'+
    'let qSn;const loaders=['+imageLoaders.join(',')+'];const custom="'+tiny+'";'+
    'window.loadFixture=async(i=0)=>{loaders[i]();const pic=new Image;pic.src=qSn;await pic.decode();return pic.width*pic.height};'+
    'window.testCustom=custom;window.ready=true;</script></body></html>';
const reduced=splitAssets(testHtml,out);
const restored=inlineAssets(reduced,out);
assert.ok(restored===testHtml);
assert.ok(reduced.includes(extra) && reduced.includes(tiny));
assert.ok(!reduced.includes(png));
assert.equal((reduced.match(/<script/g)||[]).length,1);
assert.throws(()=>inlineAssets(reduced.replace(images[0],'media/'+'0'.repeat(64)+'.png'),out));
assert.throws(()=>inlineAssets(reduced.replace(images[0],'../not-a-resource.png'),out));
const edge=process.env.EDGE_PATH||['C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
  'C:/Program Files/Microsoft/Edge/Application/msedge.exe','/usr/bin/microsoft-edge'].find(existsSync);
assert.ok(edge,'Set EDGE_PATH for the headless media test');
const browser=await chromium.launch({executablePath:edge,headless:true,args:[
  '--disable-background-networking','--no-first-run','--no-default-browser-check','--mute-audio']});
const origin='https://lazy-test.invalid';
const csp="default-src 'self' data: blob:; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; connect-src 'self'; img-src 'self' data: blob:; font-src 'self' data:; frame-ancestors 'none'; object-src 'none'; base-uri 'none'";
try {
  for (const offline of [false,true]){
    const page=await browser.newPage({offline:true});
    page.setDefaultTimeout(4500);
    const requests=[],problems=[];
    page.on('pageerror',()=>problems.push('pageerror'));
    page.on('console',m=>{if(m.type()==='error')problems.push('console error')});
    const hostFirst='<script src="/fixture-bridge.js"></script>';
    const body=offline ? restored : reduced.replace('</head>',hostFirst+'</head>');
    await page.route('**/*',async route=>{
      const u=new URL(route.request().url());
      if (u.origin===origin && u.pathname==='/') {
        return route.fulfill({status:200,contentType:'text/html; charset=utf-8',headers:{'Content-Security-Policy':csp},body});
      }
      if (u.origin===origin && !offline && u.pathname==='/fixture-bridge.js'){
        return route.fulfill({status:200,contentType:'application/javascript',
          body:'window.AMLyrics={assetUrl:file=>"/"+file+"?fixture=yes"}'});
      }
      if (u.origin===origin && u.pathname==='/favicon.ico')return route.fulfill({status:204});
      const name=u.pathname.slice(1);
      if(!offline && u.origin===origin && u.search==='?fixture=yes' && names.includes(name)){
        requests.push(name);
        return route.fulfill({status:200,contentType:name.endsWith('.woff2')?'font/woff2':'image/png',
          body:readFileSync(join(out,name))});
      }
      problems.push('unexpected request');
      return route.abort();
    });
    await page.goto(origin+'/');
    await page.waitForFunction(()=>window.ready);
    await page.waitForTimeout(100);
    assert.deepEqual(requests,[],'Unused media fetched at startup');
    assert.equal(await page.evaluate(()=>window.testCustom),tiny);
    for(const weight of [400,500]){
      const loaded=await page.evaluate(async w=>{
        const faces=await document.fonts.load(w+' 21px "Folia Noto Serif SC"','中文');
        return faces.length===1 && faces[0].status==='loaded' && faces[0].weight===String(w);
      },weight);
      assert.ok(loaded,'Font selection failed');
      assert.equal(requests.length,offline?0:weight===400?1:2);
    }
    assert.ok(await page.evaluate(()=>window.loadFixture())>0);
    assert.deepEqual(requests,offline?[]:[...fonts,images[0]]);
    assert.ok(await page.evaluate(async count=>{
      for(let i=1;i<count;i++) if(!await window.loadFixture(i))return false;
      return true;
    },images.length));
    assert.deepEqual(requests,offline?[]:[...fonts,...images]);
    if(!offline){
      const refused=await page.evaluate(async()=>{
        window.AMLyrics.assetUrl=()=> 'https://outside.invalid/invalid.png';
        try {await window.loadFixture();return false} catch {return true}
      });
      assert.ok(refused,'Foreign path should be rejected');
    }
    assert.deepEqual(problems,[]);
    console.log(offline?'Standalone demo':'Host CSP','startup requests 0; on-demand requests',requests.length);
    await page.close();
  }
} finally { await browser.close() }
