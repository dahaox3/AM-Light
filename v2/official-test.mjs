import {official} from './official.mjs';import {start} from './harness.mjs';
const h=await official(1030,600,{play:true,ms:4020,source:process.argv.includes('source')});
try{
 await h.page.waitForTimeout(2270);
 console.log('release',h.digest, h.requests.length,await h.page.evaluate(()=>[document.title,document.body.innerText.slice(0,120),document.querySelectorAll('canvas').length]));
 console.log(h.err.slice(0,2),h.external.slice(0,4),h.messages.slice(-3));
 await h.page.screenshot({path:'checks/v2/release.png'});
}finally{await h.close()}
