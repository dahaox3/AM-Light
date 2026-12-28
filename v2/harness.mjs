import {chromium} from 'playwright-core';
import {WebSocketServer} from 'ws';
import {PNG} from 'pngjs';
import {readFileSync as read, existsSync as exists,mkdirSync,writeFileSync as write} from 'node:fs';
import http from 'node:http';
import {track,lyrics,theme,frame} from './fixture.mjs';
// Only loopback. Browser is separate, headless, ephemeral. The host and its audio input are synthetic.
const bridgeFile='v2/bridge-main.js';
if(!exists(bridgeFile)){
 const host=read('../hd/am-next/src/plugins/lyrics_webview.rs','utf8');
 const bridge=host.split('pub const AM_LYRICS_BRIDGE_JS: &str = r####"')[1].split('"####;')[0];
 write(bridgeFile,bridge);
}
const bridge=read(bridgeFile,'utf8');
const background=new PNG({width:220,height:220});
for(let y=0;y<220;y++)for(let x=0;x<220;x++){
  let offset=(y*220+x)*4;
  let c = Math.hypot(x-135,y-88)<42?[252,165,113]:y>143+26*Math.sin(x/61)?[31,57,81]:y>125+22*Math.sin(x/41+3)?[77,99,157]:[40+.82*y,65+.34*y,123+.21*y];
  for(let k=0;k<3;k++)background.data[offset+k]=c[k];background.data[offset+3]=255;
}
const cover=PNG.sync.write(background);
export async function start(width=1220,height=680,options={}){
 mkdirSync('checks',{recursive:true});
 const root=process.env.PLUGIN_DIR||'dist2';
 let send,ws,connected,port,seq=0;
 const wired=new Promise(r=>connected=r);
 const err=[],out=[],external=[],messages=[],requests=[];
 const server=http.createServer((req,res)=>{
  const path=new URL(req.url,'http://127.0.0.1/').pathname;
  if(path==='/favicon.ico'){res.writeHead(204);res.end();return}
  if(path==='/cover'){res.setHeader('Content-Type','image/png');res.end(cover);return}
  if(path==='/am-lyrics-bridge.js'){res.setHeader('Content-Type','application/javascript; charset=utf-8');res.end(bridge);return}
  if(path!=='/'){
    const media=/^\/media\/[a-f0-9]{64}\.(?:png|woff2)$/.test(path);
    if((!media&&!['/paint.js','/stroke-engine.js','/nebbia-strokes.json','/private/full6-0.dat','/private/full6-1.dat','/private/own2-0.dat','/fonts.css'].includes(path))||!exists(root+path)){res.writeHead(404);res.end();return}
    requests.push(path);res.setHeader('Content-Type',path.endsWith('.png')?'image/png':path.endsWith('.woff2')?'font/woff2':path.endsWith('.js')?'application/javascript':path.endsWith('.json')?'application/json':path.endsWith('.css')?'text/css':'application/octet-stream');res.end(read(root+path));return;
  }
  res.writeHead(200,{'Content-Type':'text/html; charset=utf-8','Content-Security-Policy':"default-src 'self' data: blob:; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; connect-src 'self' ws://127.0.0.1:"+port+"; img-src 'self' data: blob:; font-src 'self' data:; frame-ancestors 'none'; object-src 'none'; base-uri 'none'"});
  let html=read(options.personal?'checks/v2/personal.html':root+'/index.html','utf8');
  html=html.replace('</head>','<script src="/am-lyrics-bridge.js?token=local-test"></script></head>');
  res.end(html);
 });
 const wss=new WebSocketServer({server,path:'/ws'});
 wss.on('connection',sock=>{
    ws=sock;send=m=>ws.send(JSON.stringify(m));ws.on('message',data=>out.push(String(data)));
    send({...frame(options.ms??5450,!!options.play),...options.initial,...(options.wall?{anchorUnixMs:options.wall}:{})});send({...track,coverUrl:options.noCover?'':'/cover?v=1'});send(theme);send(options.lyrics||lyrics);connected();
 });
 await new Promise(r=>server.listen(0,'127.0.0.1',r));port=server.address().port;
 const exe=process.env.CHROME_PATH||['C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe','C:/Program Files/Google/Chrome/Application/chrome.exe','/usr/bin/chromium'].find(x=>exists(x));
 const b=await chromium.launch({executablePath:exe,headless:true,args:['--disable-background-networking','--no-first-run','--no-default-browser-check',...(options.physical?['--force-device-scale-factor='+options.dpr]:[]),...(options.software?['--enable-unsafe-swiftshader']:[])]});
 const ctx=await b.newContext({viewport:{width,height},deviceScaleFactor:options.dpr||1,locale:'zh-CN',serviceWorkers:'block'});
 const page=await ctx.newPage();if(options.before)await options.before(page,ctx);
 page.on('pageerror',e=>err.push((e.stack||e.message).slice(0,350)));
 page.on('console',e=>{if(!e.text().includes('GPU stall'))messages.push(e.text().slice(0,185));if(e.type()==='error'||e.text().includes('Rendering failed'))err.push(e.text().slice(0,230))});
 const origin='http://127.0.0.1:'+port;
 await ctx.route('**/*',r=>{const url=r.request().url();if(!url.startsWith(origin+'/')){external.push(url.slice(0,50));return r.abort()}return r.continue()});
 await page.goto(origin+'/?token=local-test');
 await Promise.race([wired,new Promise((_,fail)=>setTimeout(()=>fail(Error('bridge connection timeout')),11000).unref())]);
 const binary=(pos,playing=true,sampled=0)=>{
   const a=Buffer.alloc(256);a.write('AMLK',0);a.writeUInt16LE(1,4);a.writeUInt16LE(playing?3:0,6);a.writeUInt32LE(++seq,8);
   if(sampled>0){a.writeDoubleLE(sampled,56);a.write('AMT1',64)}
   a.writeDoubleLE(pos,16);a.writeDoubleLE(track.durationMs,24);a.writeFloatLE(115,32);a.writeFloatLE(.21,44);
   for(let j=0;j<32;j++)a.writeFloatLE(.2+.18*Math.sin(j+pos/250),72+4*j);
   ws.send(a);
 };
 return {page,err,out,external,send,binary,messages,requests,close:async()=>{await ctx.close();await b.close();wss.close();server.closeAllConnections();await new Promise(resolve=>server.close(resolve))}};
}
export const generatedCover=cover;
