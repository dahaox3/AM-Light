// Static Pixi shader/buffer polyfills for WebViews that prohibit code generation.
import {ShaderBudget,shaderBudget} from './quality';
import {cadence} from './cadence.mjs';
import 'pixi.js/unsafe-eval';
import React, {useState,useEffect,useMemo, useRef} from 'react';
import {createRoot} from 'react-dom/client';
import './locale';
import VisualizerRenderer from '@folia/components/visualizer/VisualizerRenderer';
import {useVisualizerSettingsStore} from '@folia/stores/useVisualizerSettingsStore';
import {useVisualizerAssetStore} from '@folia/stores/useVisualizerAssetStore';
import {buildTimedWords} from '@folia/utils/lyrics/estimatedLineTiming';
import {finalizeParsedLyricLines} from '@folia/utils/lyrics/parserCore';
import {backgroundTuningConfig, collectVisualizerTunings, getVisualizerTuning,getBackgroundTunings} from '@folia/components/visualizer/tuningRegistry';
import {getVisualizerRegistryEntry} from '@folia/components/visualizer/registry';
import {readIncomingLyricClock} from '@folia/components/app/playback/bridges/incomingLyricClock';
import {FoliaTransport} from './folia-clock';
import {lyricCurrentTime as position,audioPower as power,audioBands as levels} from '@folia/stores/motionSignals';
import {usePlaybackStore} from './host';
import {useInkStatus,releaseStrokeSession,enableStrokeSession} from './ink';
import {ModeSettings} from './controls';
import {DEFAULT_THEME} from '@folia/services/baseThemes';
import {mapLines,trackIdentity,coverFor,bands,clamp} from './adapter.mjs';
import {sampleLyrics,sampleTrack,length,demoLevels} from './preview.mjs';
import '@folia/index.css';
import './ui.css';
// The host provides the only bridge, track metadata and transport. The port never opens an audio device.
function convertLyrics(p:any){return finalizeParsedLyricLines(mapLines(p,buildTimedWords))}
const api=(window as any).AMLyrics;
const clock=new FoliaTransport();
const standalone=!api&&location.protocol==='file:';
let rows:any[]=[],track:any={},identity='',paused=true,index=-1;
const live={rows:[] as any[],track:{} as any,identity:'',source:'',synced:false,prime:false,scene:0};
let hostFps=0, initialInk:boolean|undefined, requestedInk:boolean|undefined;
function supplyHost(c:any){
 let update=false;
 if(Number.isFinite(c?.displayFps)&&c.displayFps>0&&c.displayFps!==hostFps){
   hostFps=Math.min(c.displayFps,500);cadence.set(hostFps);update=true;
 }
 if(typeof c?.foliaHandwriting==='boolean'&&initialInk===undefined){
   initialInk=c.foliaHandwriting;update=true;
 }
 if(update)changed();
}
function saveInk(value:boolean){
 requestedInk=value;
 const w=(window as any).chrome?.webview;
 if(api&&typeof w?.postMessage==='function')w.postMessage({cmd:'folia_handwriting',enabled:value});
}
let preview=false, demoRun=false, demoMark=0,demoStart=0,shift=0, sample:any;
const notify=new Set<()=>void>();
const read=()=>({rows,track,paused,index,identity,preview,demoRun,hostFps,initialInk,source:live.source,synced:live.synced,
 scene:preview?'preview':live.scene,prime:!preview&&live.prime});
let inStore:any;
function changed(){
 if(rows!==inStore){
   const currentSong={id:identity,name:track.title||''};inStore=rows;
   usePlaybackStore.setState({currentSong,lyrics:{lines:rows},playQueue:[currentSong]})
 }
 notify.forEach(fn=>fn())
}
function demoPos(t=performance.now()){return (demoMark+(demoRun?Math.max(0,t-demoStart):0))%length}
function togglePreview(on:boolean){
 preview=on;demoMark=0;demoRun=on&&!matchMedia('(prefers-reduced-motion:reduce)').matches;demoStart=performance.now();
 if(on){sample??=sampleTrack();track=sample;identity='preview';rows=convertLyrics(sampleLyrics)}
 else {track=live.track;identity=live.identity;rows=live.rows}
 index=-1;power.set(0);tick();changed();
}
function demoJump(to:number,run=demoRun){demoMark=clamp(to,0,length-1);demoStart=performance.now();demoRun=run;tick(demoStart,true);changed()}
function zeroLevels(){power.set(0);for(const k of ['bass','lowMid','mid','vocal','treble'])levels[k].set(0);levels.spectrum.set(new Uint8Array(32))}
let lastDemo=-100, appliedSeek=0;
function tick(t=performance.now(),prime=false){
 const stopped=preview?!demoRun:!clock.hasSignal(t);
 (position as any).amFrozen=stopped;
 const timeSec=preview?demoPos(t)/1000:clock.read(t);
 // AM-Light's optional local stage adjustment is positive to advance.
 const {lyricTimeSec:sec,lineIndex:next}=readIncomingLyricClock(timeSec,-shift,rows);
 if(preview&&t-lastDemo>30){
   lastDemo=t;const v=timeSec*1000;bands(demoLevels(v,demoRun),levels,power);
   const bar=document.querySelector<HTMLInputElement>('#demoTime');if(bar)bar.value=String(Math.round(v));
 }
 if(sec!==position.get())position.set(sec);
 const seeked=!preview&&clock.seekSerial!==appliedSeek;
 appliedSeek=clock.seekSerial;
 // A normal transition must start in Folia's waiting pose. Restore state only for
 // a new document, explicit reposition, or still frame with no next clock tick.
 if(next!==index||stopped!==paused||prime||seeked){
   (position as any).amPrime=stopped||paused||prime||seeked;
 }
 if(next!==index||stopped!==paused){index=next;paused=stopped;if(stopped)zeroLevels();changed()}
}
const unsubs:any[]=[];
if(api){
 unsubs.push(api.onTrack((tr:any)=>{
   if(clock.track(tr,performance.now())){
     // Only the hidden zero-width layout may bridge the track -> lyrics gap.
     // Retain its initialized Latent shaders until the first document arrives.
     // Every real track change still retires the entire previous scene.
     const reuse=live.prime && tr?.foliaWake===2 &&
       document.querySelector('main.scene:is([data-mode="partita"],[data-mode="classic"]) [data-paper-shader] canvas');
     if(!reuse){live.rows=[];live.prime=false;++live.scene}
     live.source="";live.synced=false;live.identity=trackIdentity(tr);
     if(!preview){index=-1;paused=true;position.set(0);zeroLevels()}
   }
   live.track={...tr,coverUrl:coverFor(tr,location.href)};
   if(!preview){identity=live.identity;track=live.track;rows=live.rows;tick();changed()}
 }));
 unsubs.push(api.onLyrics((p:any)=>{
   clock.beforeTrack=null;
   live.prime=p?.foliaPrime===true && !p.foliaWake && p.lines?.length===1 && p.lines[0]?.text==='\u200b';
   live.source=typeof p?.sourceName==='string'?p.sourceName.slice(0,60):'';
   live.rows=convertLyrics(p);
   live.synced=!!p?.hasWordSync&&live.rows.some(l=>l.words?.length&&!l.estimatedWordTiming);
   if(!preview){rows=live.rows;index=-1;tick(performance.now(),true);changed()}
 }));
 unsubs.push(api.onClock((c:any)=>{
   supplyHost(c);
   const now=performance.now(),first=!clock.have;
   clock.clock(c,now,Date.now());if(preview&&clock.playing)togglePreview(false);
   if(!preview)tick(now,first);
 }));
 if(api.onAudioFrame)unsubs.push(api.onAudioFrame((f:any)=>{
    clock.frame(f,performance.now());if(preview&&clock.playing)togglePreview(false);
    if(!preview){if(clock.playing)bands(f,levels,power);else tick()}
 }));
}
if(standalone)togglePreview(true);
let rid=0;
function loop(){if(preview||clock.playing)tick();rid=requestAnimationFrame(loop)}
rid=requestAnimationFrame(loop);
window.addEventListener('pagehide',()=>{releaseStrokeSession();cancelAnimationFrame(rid);for(const f of unsubs)if(typeof f==='function')f()},{once:true});
class Guard extends React.Component<any,{failed:boolean}> {
 state={failed:false};
 static getDerivedStateFromError(){return {failed:true}}
 componentDidCatch(e:Error){console.warn('Rendering failed',e.name)}
 render(){return this.state.failed?this.props.fallback:this.props.children}
}
const webgl=(()=>{try{const c=document.createElement('canvas').getContext('webgl2'); if(c)c.getExtension('WEBGL_lose_context')?.loseContext();return !!c}catch{return false}})();

const namesById={classic:'流光',partita:'云阶',tilt:'倾诉',monet:'莫奈',lumiere:'绘光',claddagh:'回环',cappella:'群唱',sonnet:'商籁',pendolo:'时计',diorama:'镜台',tempera:'凝彩',hanabi:'花火',still:'静止',metaphor:'隐喻',machi:'町景',tune:'调谐',cadenza:'心象',fume:'浮名',miro:'米偌',nebbia:'雾笺'};
const modes=Object.keys(namesById);
const initialTunings=Object.fromEntries(modes.map(k=>[k,getVisualizerTuning(k)?.defaults||{}]));

const noGL=['lumiere','sonnet','hanabi','tempera','tune','machi','diorama','nebbia'];
const initialOptions={quality:'adaptive',bg:'latent',theme:DEFAULT_THEME,harmony:true,background:true,static:false,subtitle:1,accent:true,subBg:true,subOpacity:1,harmonyBg:true,upcoming:true,day:false,anim:false,overlay:'auto',coverColor:false};
const settingsKey='local-folia-display-2';
function preferences(){try{return JSON.parse(localStorage.getItem(settingsKey)||'{}')||{}}catch{return {}}}
const saved=preferences();
const initMode=modes.includes(saved.mode)?saved.mode:'classic';
const initOffset=Number.isFinite(saved.offset)?clamp(saved.offset,-2000,2000):0;
shift=initOffset;
function App(){
 const [snap,set]=useState(read);
 const [mode,choose]=useState(initMode);
 const [panel,show]=useState(false);
 const [offset,displayOffset]=useState(initOffset);
 const [sub,setSub]=useState(saved.sub||'translation');
 const [scale,resize]=useState(saved.scale||1);
 // Keep individual saved choices. Discard only the obsolete renderer switch.
 const [opts,setOpts]=useState(()=>{
   const {preset: _removed,...prefs}=saved.opts||{};
   return {...initialOptions,...prefs};
 });
 const [full,setFull]=useState(document.documentElement.dataset.amFullscreen==='true');
 useEffect(()=>{
   const handle=()=>{const next=document.documentElement.dataset.amFullscreen==='true';setFull(next);if(next)show(false)};
   handle();const watcher=new MutationObserver(handle);
   watcher.observe(document.documentElement,{attributes:true,attributeFilter:['data-am-fullscreen']});
   return ()=>watcher.disconnect();
 },[]);
 const [slow,setSlow]=useState(false);
 useEffect(()=>{
  if(opts.quality!=='adaptive'||!opts.background||snap.paused||opts.static||opts.bg!=='latent')return;
  let rid=0,last=0,poor=0;
  const probe=(now:number)=>{
   if(!document.hidden&&last>0&&now-last<240){
     const budget=1000/Math.min(snap.hostFps||60,90);
     poor=now-last>budget*1.68?poor+1:Math.max(0,poor-1);
     if(poor>=22){setSlow(true);return}
   }
   last=now;rid=requestAnimationFrame(probe)
  };
  if(!slow)rid=requestAnimationFrame(probe);return ()=>cancelAnimationFrame(rid)
 },[snap.paused,opts.background,opts.quality,opts.static,opts.bg,slow,snap.hostFps]);
 const quality=opts.quality==='adaptive'&&slow?'economy':opts.quality;
 // Never rasterize the glyph layer at a reduced resolution. Only the two backdrops have a pixel budget.
 const budget=useMemo(()=>shaderBudget(quality),[quality]);
 const settings=useVisualizerSettingsStore();
 const assets=useVisualizerAssetStore();
 const tunes=useMemo(()=>({...initialTunings,...collectVisualizerTunings(settings)}),[settings]);
 const tune=tunes[mode]||{};
 const controls=getVisualizerTuning(mode);
 const setTune=(x:any)=>{const fn=controls&&settings[controls.settingsSetterKey];if(fn)fn(x)};
 const restored=useRef(false), previousInk=useRef<boolean|undefined>(undefined);
 const [hidden,setHidden]=useState(document.hidden);
 useEffect(()=>{
   const sync=()=>{if(document.hidden)releaseStrokeSession();setHidden(document.hidden)};
   document.addEventListener('visibilitychange',sync);
   return ()=>document.removeEventListener('visibilitychange',sync)
 },[]);
 const inkEnabled=!hidden&&((!!tune?.handwriting&&!opts.static)||mode==='miro'||(mode==='nebbia'&&!!opts.theme.fontFamily));
 React.useLayoutEffect(()=>{
  if(inkEnabled)enableStrokeSession();else releaseStrokeSession();
  if(hidden||mode!=='classic')return;
  if(!restored.current&&snap.initialInk!==undefined){
   restored.current=true;
   if(requestedInk===undefined&&!!tune.handwriting!==snap.initialInk){
    previousInk.current=snap.initialInk;
    if(snap.initialInk)enableStrokeSession();else releaseStrokeSession();
    setTune({handwriting:snap.initialInk});return;
   }
  }
  const value=!!tune.handwriting;
  if(previousInk.current!==undefined&&value!==previousInk.current)saveInk(value);
  previousInk.current=value;
 },[hidden,inkEnabled,mode,tune.handwriting,snap.initialInk]);
 const ink=useInkStatus(snap.rows,opts.theme,inkEnabled,mode,!!tune.snowNight&&!!opts.background,mode==='miro'&&!!tune.swapTranslation);
 const setOptions=(x:any)=>setOpts(o=>({...o,...x}));
 useEffect(()=>{try{localStorage.setItem(settingsKey,JSON.stringify({opts,mode,scale,sub,offset}))}catch{}},[opts,mode,scale,sub,tunes,offset]);
 const [visible,showUI]=useState(true);

 const button=useRef<HTMLButtonElement>(null);
 useEffect(()=>{let timer;const reveal=()=>{showUI(true);clearTimeout(timer);timer=setTimeout(()=>showUI(false),2900)};
   const update=()=>set(read());notify.add(update);update();reveal();
   window.addEventListener('pointermove',reveal);window.addEventListener('keydown',reveal);
   return ()=>{notify.delete(update);clearTimeout(timer);window.removeEventListener('pointermove',reveal);window.removeEventListener('keydown',reveal)}
 },[]);
 const t=snap.track;
 const theme=opts.theme;
 useEffect(()=>{if(snap.hostFps&&settings.visualizerFrameRate!=='off')settings.handleSetVisualizerFrameRate('off')},[snap.hostFps,settings.visualizerFrameRate]);
 const noLines=!snap.rows.length;
 const subtitleRows=sub==='both'?'romanization+translation':(sub==='none'?'translation':sub);
 const subtitleLayout=opts.overlay!=='auto'?opts.overlay:subtitleRows;
 const names=t.artist&&t.album?[t.artist,t.album].join(' · '):t.artist||t.album||'';
 const baseBG=useMemo(()=>{
   const config=backgroundTuningConfig(settings);
   // WebView origins rotate. There is no shared Folia image library here.
   // Resolve a missing file to the cover for both the renderer and panel.
   // Do not rewrite a saved source merely because the file is unavailable.
   const coverOnly=!assets.monetBackgroundImage;
   const monet=config.monet,nomand=config.nomand;
   return {...config,mode:opts.bg,transparent:!opts.background,customImage:assets.monetBackgroundImage,
     monet:coverOnly&&monet?.tuning?.backgroundSource==='uploaded-global'?{...monet,tuning:{...monet.tuning,backgroundSource:'cover-derived'}}:monet,
     nomand:coverOnly&&nomand?.tuning?.imageSource==='uploaded-global'?{...nomand,tuning:{...nomand.tuning,imageSource:'cover-derived'}}:nomand,
     common:{useCoverColorBg:opts.coverColor,opacity:settings.backgroundOpacity,disableGeometricBackground:settings.disableVisualizerGeometricBackground,disableVignette:settings.disableVisualizerVignette}};
 },[settings,assets.monetBackgroundImage,opts.coverColor,opts.bg,opts.background]);
 const handPatch=()=>{const on=!tune.handwriting;if(mode==='classic'){previousInk.current=on;saveInk(on)}if(on)enableStrokeSession();else releaseStrokeSession();setTune({handwriting:on})};
 const props=useMemo(()=>({
   mode,visualizerTunings:tunes,animateStyleSwitch:opts.anim,theme,subtitleTheme:theme,isDaylight:opts.day,
   seed:snap.prime?'Folia':snap.identity||'Folia',
   currentTime:position,duration:(t.durationMs||clock.duration||0)/1000,
   currentLineIndex:snap.index,lines:snap.rows,coverUrl:t.coverUrl||null,paused:hidden||snap.paused,
   audioPower:power,audioBands:levels,staticMode:opts.static,visualizerOpacity:settings.visualizerOpacity,background:baseBG,
   // AM-Light only mounts the player page. Reuse the existing opt-in for
   // motion while playing and freeze just the background when paused.
   backgroundStaticMode:hidden||!!(snap.paused&&opts.bg==='latent'&&baseBG.latent?.tuning?.dynamicOnlyInPlayer),
   cappellaCustomEmojiImages:assets.cappellaCustomEmojiImages,cappellaCustomAvatarImages:assets.cappellaCustomAvatarImages,
   monetPortraitImage:assets.monetPortraitImage,temperaLayerImageAssets:assets.temperaLayerImageAssets,
   songTitle:t.title,songArtist:t.artist,songAlbum:t.album,showText:true,
   lyricsFontScale:scale,subtitleFontScale:opts.subtitle,subtitleOverlayOpacity:opts.subOpacity,subtitleOverlayBackground:opts.subBg,
   subtitleUpcomingLyricsBlur:opts.upcoming,showHarmonySubtitle:opts.harmony,harmonySubtitleBackground:opts.harmonyBg,isPlayerChromeHidden:true,
   hideTranslationSubtitle:sub==='none',showSubtitleTranslation:sub!=='none',subtitleContentMode:sub,subtitleOverlayLayout:subtitleLayout,
 }),[snap,sub,scale,mode,opts,tunes,baseBG,assets,settings,hidden]);
 const changeOffset=(ms:number)=>{shift=clamp(ms,-2000,2000);displayOffset(shift);tick(performance.now(),true)};
 return <main className="scene" style={{backgroundColor:theme.backgroundColor,color:theme.primaryColor}} data-night={String(!opts.day)} data-fps={snap.hostFps||'vsync'} data-quality={quality} data-mode={mode} data-active={snap.index} data-paused={String(snap.paused)} data-ink={ink.count}>
    {!noLines&&<Guard key={snap.scene} fallback={<div className="recovery">{snap.rows[snap.index]?.fullText||t.title}</div>}>
       <ShaderBudget.Provider value={budget}><VisualizerRenderer {...props}/></ShaderBudget.Provider>
    </Guard>}
    {noLines&&<div className="underlay"/>}
    {noLines&&<div className="silence" role="status">
      {t.coverUrl&&<img src={t.coverUrl} alt=""/>}
      <h1>{t.title||(api?'等待歌曲':'请在 AM-Light 歌词页中使用')}</h1>
      {names&&<p>{names}</p>}
      {t.title&&<small>暂无同步歌词</small>}
      {api&&snap.paused&&<button type="button" className="tryDemo" onClick={()=>togglePreview(true)}>无声预览</button>}
    </div>}
    {!full&&snap.preview&&<div className="demoStrip" role="group" aria-label="无声预览控制">
      <span>无声预览<small>自制测试词</small></span>
      <button type="button" onClick={()=>demoJump(demoPos(),!snap.demoRun)}>{snap.demoRun?'暂停动画':'继续动画'}</button>
      <button type="button" onClick={()=>demoJump(0,true)}>重看</button>
      <input type="range" id="demoTime" min="0" max={length-1} step="1" aria-label="无声预览进度" defaultValue={0} onInput={e=>demoJump(+e.currentTarget.value)}/>
      {!standalone&&<button type="button" onClick={()=>togglePreview(false)}>返回</button>}
    </div>}
    <div hidden={full} inert={full||undefined} className={'panelAnchor '+(visible||panel||snap.preview||noLines?'visible':'')}>
      <button type="button" className="chip" title="歌词样式与时间校准" aria-expanded={panel} onClick={()=>show(!panel)} ref={button}>
      <svg width="17" height="17" viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" aria-hidden="true"><path d="M2 6h5m4 0h7M2 14h10m4 0h2"/><circle cx="9" cy="6" r="2"/><circle cx="14" cy="14" r="2"/></svg>
      {namesById[mode]}</button>
      {panel&&<section className="tools" aria-label="歌词显示" onKeyDown={e=>{if(e.key==='Escape'){show(false);button.current?.focus()}}}>
        <header><div><strong>歌词显示</strong><small className="provenance" title={t.catalogId?'Apple Music · '+t.catalogId:undefined}>{snap.preview?'无声预览':snap.source?
           (snap.source.replace(/ (逐词|同步)歌词$/,'')+(snap.synced?(snap.rows.some(l=>l.estimatedWordTiming)?' · 部分逐字为估算':' · 逐字'):' · 逐行，逐字为估算')):noLines?'等待歌词':'来源未标记'}</small></div>
          <button className="closeTools" aria-label="关闭" onClick={()=>{show(false);button.current?.focus()}}><svg width="14" height="14" viewBox="0 0 16 16" aria-hidden="true"><path d="M3 3L13 13M3 13L13 3" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round"/></svg></button></header>
        {modes.length>1&&<div className="modes">{modes.map(id=><button key={id} data-pick={id} disabled={!webgl&&noGL.includes(id)} aria-pressed={id===mode} onClick={()=>choose(id)}>{namesById[id]}</button>)}</div>}
        {['classic','partita','fume','cadenza'].includes(mode)&&<label><input type="checkbox" data-hand="on" checked={!!tune.handwriting} onChange={handPatch}/>逐笔手写</label>}
        {inkEnabled&&<div className="inkState" role="status">{opts.static&&mode!=='miro'?'静态效果已开，关闭后可观看书写':ink.message}</div>}
        {!snap.preview&&api&&snap.paused&&!noLines&&<button className="demoInPanel" onClick={()=>{togglePreview(true);show(false)}}>无声预览</button>}
        <p>时间校准 <output>{offset>0?'+':''}{offset} ms</output></p>
        <div className="row"><button onClick={()=>changeOffset(offset-10)}>推迟 10</button><button onClick={()=>changeOffset(0)}>复位</button><button onClick={()=>changeOffset(offset+10)}>提前 10</button></div>
        <input type="range" aria-label="歌词提前毫秒" min="-2000" max="2000" step="10" value={offset} onChange={e=>changeOffset(Number(e.currentTarget.value))}/>
        <p>字号 <output>{Math.round(scale*100)}%</output></p>
        <input type="range" aria-label="歌词字号" min=".65" max="1.4" step=".05" value={scale} onChange={e=>resize(Number(e.currentTarget.value))}/>
        <div className="row">{[['both','双行'],['translation','翻译'],['romanization','音译'],['none','关闭']].map(([id,n])=><button key={id} onClick={()=>{setSub(id);setOptions({overlay:'auto'})}} aria-pressed={sub===id}>{n}</button>)}</div>
        <ModeSettings {...{opts,setOptions,mode,tune,setTune,tunes,settings,baseBG,theme,initialOptions,initialTunings,hostFps:snap.hostFps,quality,setSlow,noLines,hasCover:!!t.coverUrl}}/>
      </section>}
    </div>
 </main>
}
createRoot(document.getElementById('root')!).render(<App/>);
