import {sep} from 'node:path';// Read-only mount of the renderer (dist/ only) from an existing official Folia installation.
// No packaged code, account data, model bytes, or original program files are modified.
import {chromium} from 'playwright-core';
import * as asar from '@electron/asar';
import http from 'node:http';
import {readFileSync as read,existsSync as exists} from 'node:fs';
import {createHash} from 'node:crypto';
import {track,lyrics} from './fixture.mjs';
const {annotateLyricLines}=await import(exists('upstream/src')?'../upstream/src/utils/lyrics/renderHints.ts':'../../folia/src/utils/lyrics/renderHints.ts');
// Build OBS lines independently of the AM-Light adapter. Folia's parserCore finalizes its
// own Line records with these render hints before publishing the OBS config.
const trackIdentity=t=>[t.title,t.artist,t.album].join('\x01');
const officialWords=words=>words.map(w=>({text:w.text,startTime:w.startMs/1000,endTime:w.endMs/1000}));
function foliaLines(packet){return annotateLyricLines(packet.lines.map(l=>({
 fullText:l.text,startTime:l.startMs/1000,endTime:l.endMs/1000,words:officialWords(l.words),
 translation:l.translation,romanization:l.romaji,agentId:l.vocalPart==='secondary'?'v2':'v1',
 ...(l.bgWords?.length?{backgroundVocal:{agentId:'bg',text:l.bgText,startTime:l.bgWords[0].startMs/1000,endTime:l.bgWords.at(-1).endMs/1000,words:officialWords(l.bgWords)}}:{})
})))}
import {generatedCover} from './harness.mjs';
const file=process.env.FOLIA_ASAR||'../../am-test/Folia/resources/app.asar';
const theme={name:'Midnight Default',backgroundColor:'#09090b',primaryColor:'#f4f4f5',accentColor:'#f4f4f5',secondaryColor:'#71717a',fontStyle:'sans',animationIntensity:'normal'};
export const configFor=(opts={})=>({
 activePlaybackContext:'main',stageSource:null,hasTrack:true,language:'zh-CN',song:{id:1,name:track.title},songArtist:track.artist,songAlbum:track.album,
 seed:trackIdentity(track),coverUrl:opts.noCover?null:'/cover?v=1',lyrics:{lines:foliaLines(opts.lyrics||lyrics)},theme,subtitleTheme:theme,isDaylight:false,visualizerMode:'classic',
 visualizerTunings:{classic:{enableWordRotation:true,breathingFloatMultiplier:1,useLegacyLayout:false,wordSpacing:.7,avoidOverlap:false,handwriting:!!opts.config?.handwriting}},
 background:{mode:'latent',transparent:false},staticMode:false,visualizerOpacity:1,lyricsFontScale:1,subtitleFontScale:1,subtitleOverlayOpacity:1,subtitleOverlayBackground:true,subtitleUpcomingLyricsBlur:true,showHarmonySubtitle:true,harmonySubtitleBackground:true,hideTranslationSubtitle:false,showSubtitleTranslation:true,subtitleContentMode:'translation',subtitleOverlayLayout:'translation',...opts.config});
const mime={html:'text/html',js:'text/javascript',mjs:'text/javascript',json:'application/json',css:'text/css',png:'image/png',svg:'image/svg+xml',jpg:'image/jpeg',woff2:'font/woff2',webp:'image/webp',webmanifest:'application/manifest+json'};
export async function official(width,height,opts={}){
 const useSource=!!opts.source;
 const names=useSource?new Set():new Set(asar.listPackage(file).map(n=>n.replaceAll('\\','/')).filter(n=>n.startsWith('/dist/')).map(n=>n.slice(5)));
 const digest=useSource?'src':createHash('sha256').update(read(file)).digest('hex');
 const version=useSource?'0.8.6':JSON.parse(asar.extractFile(file,'package.json')).version;
 if(version!=='0.8.6')throw Error('Different Folia version');
 let port,send,connected,pipe;
 const stream=new Promise(r=>connected=r);
 const err=[],external=[],messages=[],requests=[];
 const server=http.createServer((req,res)=>{
  let url=new URL(req.url,'http://127.0.0.1/'),path=url.pathname;
  if(path==='/obs/events'){
    res.writeHead(200,{'Content-Type':'text/event-stream','Cache-Control':'no-store','Connection':'keep-alive'});res.write(': ready\n\n');
    pipe=res; send=(k,v)=>res.write('event: '+k+'\ndata: '+JSON.stringify(v)+'\n\n');
    send('config',configFor(opts));
    send('clock',{currentTime:(opts.ms??5450)/1000,duration:track.durationMs/1000,sentAtMs:opts.wall??Date.now(),playerState:opts.play?'PLAYING':'PAUSED',playbackRate:1,lyricOffsetMs:0});
    connected();return;
  }
  if(path==='/cover'){res.writeHead(200,{'Content-Type':'image/png'});res.end(generatedCover);return}
  if(path==='/'||path==='/obs')path='/index.html';
  if(useSource&&path==='/index.html'){res.writeHead(200,{'Content-Type':'text/html; charset=utf-8'});res.end(read('checks/v2/reference.html'));return}
  if(names.has(path)){
    const ext=path.split('.').at(-1);
    try{const data=asar.extractFile(file,('dist'+path).split('/').join(sep));
      res.writeHead(200,{'Content-Type':mime[ext]||'application/octet-stream'});res.end(data);
      if(path.endsWith('.js'))requests.push(path);return;
    }catch{}
  }
  if(path==='/favicon.ico'){res.writeHead(204);res.end();return}
  messages.push('404 '+path.slice(0,70));res.writeHead(404);res.end();
 });
 await new Promise(r=>server.listen(0,'127.0.0.1',r));port=server.address().port;
 const exe=process.env.CHROME_PATH||['C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe','C:/Program Files/Google/Chrome/Application/chrome.exe','/usr/bin/chromium'].find(exists);
 const b=await chromium.launch({executablePath:exe,headless:true,args:['--disable-background-networking','--no-first-run','--no-default-browser-check']});
 const ctx=await b.newContext({viewport:{width,height},deviceScaleFactor:1,locale:'zh-CN',serviceWorkers:'block'});
 const page=await ctx.newPage(); if(opts.before)await opts.before(page,ctx);
 page.on('pageerror',e=>err.push((e.stack||e.message).slice(0,350)));
 page.on('console',e=>{if(!e.text().includes('GPU stall'))messages.push(e.text().slice(0,185));if(e.type()==='error')err.push(e.text().slice(0,150))});
 const origin='http://127.0.0.1:'+port;
 await ctx.route('**/*',r=>{const url=r.request().url();if(!url.startsWith(origin+'/')){external.push(url.slice(0,100));return r.abort()}return r.continue()});
 const close=async()=>{if(pipe)pipe.end();await ctx.close();await b.close();server.closeAllConnections();await new Promise(r=>server.close(r))};
 try{
   await page.goto(origin+'/?obs=1&token=local-test&splash=0',{waitUntil:'domcontentloaded'});
   await Promise.race([stream,new Promise((_,fail)=>setTimeout(()=>fail(Error('Folia event stream not established')),14500).unref())]);
 }catch(e){console.log({err:err.slice(0,3),messages:messages.filter(x=>x.startsWith("404")).slice(0,6),external:external.slice(0,3)});await close();throw e}
 return {page,send,err,external,messages,requests,digest,version,close};
}
