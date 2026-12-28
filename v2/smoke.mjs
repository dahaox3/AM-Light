import {start} from './harness.mjs';
const h=await start();
try{
 await h.page.waitForTimeout(1800);
 console.log(await h.page.evaluate(()=>({body:document.body.innerText.slice(0,124),state:document.querySelector('main')?.dataset.active,canvases:document.querySelectorAll('canvas').length})),h.err.slice(0,5),h.out,h.external);
 await h.page.screenshot({path:'checks/first.png'});
}finally{await h.close()}
