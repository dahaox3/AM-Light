import React,{useState} from 'react';
import i18n from './locale';
import {SettingsKitThemeContext,settingsTokens} from '@folia/components/modal/settings/kit/kitTheme';
import {getVisualizerRegistryEntry} from '@folia/components/visualizer/registry';
import {getVisualizerTuning,backgroundTuningActions} from '@folia/components/visualizer/tuningRegistry';
import {getVisualizerBackgroundRegistryEntry} from '@folia/components/visualizer/backgrounds/registry';
import {DAYLIGHT_THEME,DEFAULT_THEME} from '@folia/services/baseThemes';
import {useReducedMotionFor} from '@folia/hooks/useReducedMotionFor';
const names=[['latent','隐现'],['common','通用'],['monet','莫奈'],['nomand','漫游'],['sora','空']];
const t=(key:string,opts?:any)=>i18n.t(key,opts);
function Row({label,children}:any){return <div className="settingLine"><span>{label}</span>{children}</div>}
function Select({label,value,values,on}:any){
 return <Row label={label}><select aria-label={label} value={value} onChange={e=>on(e.currentTarget.value)}>{values.map(([id,n])=><option key={id} value={id}>{n}</option>)}</select></Row>
}
function Range({label,value,min=.4,max=1.5,step=.05,on}:any){
 return <><p>{label}<output>{Math.round(value*100)}%</output></p><input type="range" aria-label={label} value={value} min={min} max={max} step={step} onChange={e=>on(Number(e.currentTarget.value))}/></>;
}
function Toggle({label,value,on,disabled=false}:any){return <label><input type="checkbox" checked={!!value} disabled={disabled} onChange={()=>on(!value)}/> {label}</label>}
function Section({name,id,children}:any){
 const [op,set]=useState(false);
 return <details data-section={id} className="portSection" onToggle={e=>{const target=e.currentTarget;set(target.open);if(target.open)requestAnimationFrame(()=>{const box=target.closest('.tools');if(box)box.scrollTop+=target.getBoundingClientRect().top-box.getBoundingClientRect().top-10})}}>
  <summary>{name}</summary>{op&&children}</details>
}
class PanelBoundary extends React.Component<any,{bad:boolean}>{
 state={bad:false};static getDerivedStateFromError(){return {bad:true}};componentDidCatch(error:any){console.warn('Panel error',error.name)}
 render(){return this.state.bad?<p>此组参数未能载入。</p>:this.props.children}
}
function Original({entry,props}:any){
 const theme={...props.theme,primaryColor:'#f4f4f5',accentColor:props.isDaylight?'#f4f4f5':props.theme.accentColor};
 const variables={...settingsTokens(false,theme),'--text-primary':theme.primaryColor,'--text-secondary':'#bcbccc','--accent-color':theme.accentColor};
 return <SettingsKitThemeContext.Provider value={{theme,isDaylight:false}}>
   <div className="originalSettings st-window" style={variables} data-theme="dark">
    {entry?.renderQuickControls&&<div className="quickList">{entry.renderQuickControls({...props,theme,isDaylight:false})}</div>}
    {entry?.renderSettingsPanel?.({...props,theme,isDaylight:false})}
   </div>
 </SettingsKitThemeContext.Provider>;
}
export function ModeSettings({opts,setOptions,mode,tune,setTune,tunes,theme,settings,baseBG,initialTunings,hostFps,quality,setSlow,noLines,hasCover}:any){
 const entry=getVisualizerRegistryEntry(mode);
 const reducedMotion=useReducedMotionFor('uiMicroMotion');
 const supportsBG=entry.background!==false&&(!entry.showsBackground||entry.showsBackground(tunes));
 const bgEntry=getVisualizerBackgroundRegistryEntry(opts.bg);
 const controls=getVisualizerTuning(mode);
 const actions={...backgroundTuningActions(settings),onModeChange:(bg:string)=>setOptions({bg}),common:{onCoverColorChange:(v:boolean)=>setOptions({coverColor:v}),onOpacityChange:settings.handleSetBackgroundOpacity,onDisableGeometricChange:settings.handleToggleDisableVisualizerGeometricBackground,onDisableVignetteChange:settings.handleToggleDisableVisualizerVignette}};
 const shared={t,isDaylight:opts.day,theme,controlCardBg:'bg-white/5',rangeInputClass:'w-full'};
 const setTheme=(x:any)=>setOptions({theme:{...theme,...x}});
 const en=(name:string)=>({value:opts[name],on:(v:any)=>setOptions({[name]:v})});
 const q=settings.lyricRenderQuality;
 return <>
  {entry.renderSettingsPanel&&<Section id="style" name="样式参数">
    <PanelBoundary key={mode}><Original entry={entry} props={{...shared,tuning:tune,onTuningChange:setTune,settings}}/></PanelBoundary>
    <button className="resetOne" onClick={()=>{const fn=settings[controls?.settingsResetterKey];if(fn)fn();else setTune(initialTunings[mode])}}>恢复此样式的默认参数</button>
  </Section>}
  <Section id="bg" name="背景与过渡">
   <Select label="背景效果" values={names} {...en('bg')}/>
   <Toggle label="显示背景" {...en('background')}/>
   <Toggle label="切换样式时柔和过渡" disabled={opts.static||reducedMotion} {...en('anim')}/>
   <Toggle label="静态效果" {...en('static')}/>
   {opts.static?<p className="creditLine">静态效果会暂停背景动态和柔和过渡。</p>:reducedMotion&&<p className="creditLine">减少动态效果已开启，切换样式时不播放过渡。</p>}
   {noLines?<p className="creditLine">载入歌词后显示所选背景。</p>:!supportsBG?<p className="creditLine">当前样式使用独立背景，以下设置会保留到支持背景的样式。</p>:!opts.background?<p className="creditLine">开启显示背景后可查看以下效果。</p>:
     opts.bg==='latent'&&!hasCover?<p className="creditLine">暂无封面，暂用主题配色。</p>:null}
   {(opts.bg==='monet'||opts.bg==='nomand')&&<p className="creditLine">此版本使用歌曲封面，未配置自定义图片库。</p>}
   <PanelBoundary key={opts.bg}><Original entry={bgEntry} bg props={{...shared,config:baseBG,actions}}/></PanelBoundary>
   {actions[opts.bg]?.onResetTuning&&<button className="resetOne" onClick={actions[opts.bg].onResetTuning}>恢复此背景的默认参数</button>}
  </Section>
  <Section id="type" name="字体与配色">
    <Select label="明暗" value={opts.day?'day':'dark'} values={[['dark','午夜墨染'],['day','日间']]} on={(v:string)=>setOptions({day:v==='day',theme:v==='day'?DAYLIGHT_THEME:DEFAULT_THEME})}/>
    <Select label="字体类型" value={theme.fontStyle} values={[['sans','无衬线'],['serif','衬线'],['mono','等宽']]} on={(v:string)=>setTheme({fontStyle:v})}/>
    <Select label="字体" value={theme.fontFamily||''} values={[['','跟随样式'],['Microsoft YaHei','微软雅黑'],['SimSun','宋体'],['KaiTi','楷体'],['FangSong','仿宋'],['Arial','Arial'],['Georgia','Georgia']]} on={(v:string)=>setTheme({fontFamily:v||undefined})}/>
    <Select label="字重" value={theme.fontWeight||''} values={[['','跟随样式'],...Array.from({length:9},(_,i)=>[(i+1)*100,(i+1)*100])]} on={(v:string)=>setTheme({fontWeight:Number(v)||undefined})}/>
    <Select label="动画幅度" value={theme.animationIntensity} values={[['calm','平静'],['normal','标准'],['chaotic','强烈']]} on={(v:string)=>setTheme({animationIntensity:v})}/>
    {[['primaryColor','主文字'],['accentColor','高亮'],['secondaryColor','副文字'],['backgroundColor','底色']].map(([k,label])=><Row key={k} label={label}><input type="color" aria-label={label} value={theme[k]} onChange={e=>setTheme({[k]:e.currentTarget.value})}/></Row>)}
    <button className="resetOne" onClick={()=>setOptions({day:false,theme:DEFAULT_THEME})}>恢复默认主题</button>
  </Section>
  <Section id="sub" name="字幕与和声">
    <Select label="字幕行布局" values={[['auto','跟随上方选择'],['current','主歌词'],['current+translation','主歌词 · 翻译'],['current+next','主歌词 · 下一行'],['translation|only','仅翻译'],['romanization+translation|only','仅音译和翻译'],['current+romanization+translation','主歌词 · 音译 · 翻译'],['current+next+next','主歌词 · 后两行']]} {...en('overlay')}/>
    <Range label="副字幕字号" {...en('subtitle')}/><Range label="副字幕不透明度" min={0} max={1} {...en('subOpacity')}/>
    <Toggle label="字幕底色" {...en('subBg')}/><Toggle label="预告行模糊" {...en('upcoming')}/>
    <Toggle label="显示和声" {...en('harmony')}/><Toggle label="和声底色" {...en('harmonyBg')}/>
  </Section>
  <Section id="perf" name="画质与帧率">
    <Select label="渲染比例" values={[[.5,'50%'],[.75,'75%'],[1,'100%'],[1.5,'150%'],[2,'200%']]} value={q.scale} on={(v:string)=>settings.handleSetLyricRenderQuality({scale:+v})}/>
    <Select label="抗锯齿" values={[['auto','自动'],['on','开启'],['off','关闭']]} value={q.antialias} on={(v:string)=>settings.handleSetLyricRenderQuality({antialias:v})}/>
    {hostFps?<Row label="歌词页面刷新率"><output>跟随 AM-Light · {hostFps} Hz</output></Row>:<Select label="帧率上限" values={[['off','跟随显示器'],[120,'120'],[90,'90'],[60,'60']]} value={settings.visualizerFrameRate} on={(v:string)=>settings.handleSetVisualizerFrameRate(v==='off'?v:+v)}/>}
    <Select label="流光背景精度" value={opts.quality} values={[["adaptive",quality==='economy'?'自适应 · 节能':'自适应'],['native','原生 · 最高 4K'],['economy','节能']]} on={(quality:string)=>{setSlow(false);setOptions({quality})}}/>
    {opts.bg!=='latent'&&<p className="creditLine">此精度仅用于隐现背景。</p>}
    <Range label="画面不透明度" value={settings.visualizerOpacity} on={settings.handleSetVisualizerOpacity} min={.1} max={1}/>
    <Toggle label="分级辉光模糊" value={settings.glowBlurQuantize} on={settings.handleToggleGlowBlurQuantize}/>
    <p className="creditLine">Folia 0.8.6 · AGPL-3.0<br/>笔顺模型由 lantudou 创作。仅供本机非商业使用。</p>
  </Section>
 </>
}
