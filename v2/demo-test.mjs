import {chromium} from 'playwright-core';
import {resolve} from 'node:path';
import {pathToFileURL} from 'node:url';
import {existsSync,mkdirSync,readdirSync,readFileSync} from 'node:fs';
import assert from 'node:assert/strict';
const exe=process.env.CHROME_PATH||['C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe','C:/Program Files/Google/Chrome/Application/chrome.exe','/usr/bin/chromium'].find(x=>existsSync(x));
const b=await chromium.launch({executablePath:exe,headless:true,args:['--disable-background-networking','--no-first-run','--no-default-browser-check']});
const file=pathToFileURL(resolve(process.argv[2]||resolve(process.env.FOLIA_OUT||'export','Folia-歌词-无声预览.html'))).href;
mkdirSync('checks/v2',{recursive:true});
try{
 const page=await b.newPage({viewport:{width:1100,height:630},deviceScaleFactor:1,locale:'zh-CN',reducedMotion:'no-preference',serviceWorkers:'block'}),err=[],ext=[];
 page.setDefaultTimeout(4900);
 page.on('pageerror',e=>err.push(e.message.slice(0,160)));
 page.on('console',m=>{if(m.type()==='error')err.push(m.text().slice(0,132))});
 await page.route('**/*',r=>{const url=r.request().url();if(url!==file&&!url.startsWith('blob:')&&!url.startsWith('data:')){ext.push(url.slice(0,72));return r.abort()}return r.continue()});
 await page.goto(file);
 await page.getByText('暂停动画',{exact:true}).click();
 await page.locator('#demoTime').evaluate(e=>{e.value='6950';e.dispatchEvent(new Event('input',{bubbles:true}))});
 await page.waitForTimeout(920);
 await page.screenshot({path:'checks/v2/demo.png'});
 assert.equal(await page.locator('main').getAttribute('data-active'),'1');
 await page.locator('.chip').click();
 assert.equal(await page.locator('[data-pick]').count(),20);
 await page.screenshot({path:'checks/v2/controls.png'});
  const credits=page.getByRole('button',{name:'来源与许可',exact:true});
  const dialog=page.locator('#foliaNotices');
  await credits.click();
  await dialog.waitFor({state:'visible'});
  const select=dialog.getByLabel('选择许可文件'),body=dialog.locator('pre');
  const docs=['NOTICE.txt','LICENSE',...readdirSync('dist2/licenses',{recursive:true,withFileTypes:true})
    .filter(f=>f.isFile()).map(f=>resolve(f.parentPath,f.name).slice(resolve('dist2').length+1).replaceAll('\\','/'))];
  assert.deepEqual(await select.locator('option').evaluateAll(items=>items.map(el=>el.value).sort()),docs.sort());
  for(const file of docs){
    await select.selectOption(file);
    const expected=readFileSync('dist2/'+file,'utf8');
    assert.ok(expected.length>0&&await body.textContent()===expected,'Missing or altered license '+file);
    if(file==='licenses/dependencies.txt'){
      const notices=expected.replaceAll('\r\n','\n');
      for(const lib of ['@paper-design/shaders','@paper-design/shaders-react','dexie']){
        const section=notices.split('='.repeat(66)).find(s=>s.startsWith('\n'+lib+' '));
        const notice=readFileSync('node_modules/'+lib+'/NOTICE','utf8').trim().replaceAll('\r\n','\n');
        assert.ok(section?.includes(notice),'Missing NOTICE for '+lib);
      }
    }
  }
  await page.keyboard.press('Escape');await dialog.waitFor({state:'hidden'});
  assert.equal(await credits.evaluate(button=>button===document.activeElement),true);
  assert.equal(await page.locator('main').getAttribute('data-active'),'1');
 await page.locator('[data-pick=monet]').click();await page.waitForTimeout(450);
 await page.locator('[aria-label="关闭"]').click();
 await page.getByText('重看',{exact:true}).click();await page.waitForTimeout(540);
 assert.equal(await page.locator('main').getAttribute('data-active'),'0');
 await page.setViewportSize({width:396,height:734});await page.locator('.chip').click();
 await page.screenshot({path:'checks/v2/mobile.png'});
  await credits.click();await dialog.waitFor({state:'visible'});
  assert.ok(await dialog.evaluate(el=>el.scrollWidth<=el.clientWidth&&el.getBoundingClientRect().width<=innerWidth));
  await dialog.getByRole('button',{name:'关闭来源与许可'}).click();await dialog.waitFor({state:'hidden'});
 await page.locator('[data-pick=still]').click();
 assert.equal(await page.locator('main').getAttribute('data-mode'),'still');
 assert.equal(await page.locator('audio,video').count(),0);
 await page.setViewportSize({width:1024,height:680});
 await page.locator('[data-pick=nebbia]').click();await page.waitForTimeout(1550);
 await page.locator('[aria-label="关闭"]').click();
 await page.waitForTimeout(700);
 await page.screenshot({path:'checks/v2/demo-nebbia.png'});
 assert.equal(await page.locator('.recovery').count(),0);
  console.log('preview',JSON.stringify({ext,err,controls:'ok',licenses:docs.length}));
 assert.equal(err.length+ext.length,0);
}finally{await b.close()}
