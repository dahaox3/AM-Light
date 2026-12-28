// Host bindings for local WebGPU inference. The original engine consumes Uint8Arrays.
import {resolveFumeFontWeight} from '@folia/components/visualizer/fume/fumeTextMeasure';
import specs from './weights.json';
import {useEffect,useState,useMemo} from 'react';
import {subscribeFontStrokes,getFontStrokes,fontStrokesKeyOf,isModelChar} from '@folia/services/fontStrokes';
import {strokesGpuUnavailable,setStrokeSession} from '@folia/services/analysis/beatThisGpu';
import {resolveThemeFontWeight} from '@folia/utils/fontStacks';
const host=(window as any).AMLyrics;
const listeners=new Set<()=>void>();
let mark='等待手写';
const changed=()=>listeners.forEach(fn=>fn());
function set(s:string){mark=s;changed()}
const asset=(path:string)=>host?.assetUrl(path);
const hash=async(a:Uint8Array)=>Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256',a)),v=>v.toString(16).padStart(2,'0')).join('');
let controller:AbortController|null=null;
export function releaseStrokeSession(){
 controller?.abort();controller=null;setStrokeSession(false);
}
export function enableStrokeSession(){setStrokeSession(true)}
async function get(id:string,signal:AbortSignal){
 const spec=specs[id],bytes=new Uint8Array(spec.bytes);
 let offset=0;
 for(let i=0;i<spec.parts;i++){
  const resp=await fetch(asset('private/'+id+'-'+i+'.dat'),{signal,cache:'no-store',credentials:'omit',referrerPolicy:'no-referrer'});
  if(!resp.ok)throw Error('model unavailable');
  const part=new Uint8Array(await resp.arrayBuffer());bytes.set(part,offset);offset+=part.length;
 }
 if(offset!==bytes.length||await hash(bytes)!==spec.sha256)throw Error('model mismatch');
 return bytes;
}
async function getStrokesGpuWeights(){
 if(!host||!navigator.gpu){set(!host?'请在已安装的 AM-Light 中使用手写':'当前窗口无 WebGPU');return null}
 const request=controller=new AbortController();
 try{
   set('正在校验两个本地模型');
   const [full6,own2]=await Promise.all([get('full6',request.signal),get('own2',request.signal)]);
   if(request.signal.aborted)return null;
   set('已校验两个模型，正在计算笔画');
   return {full6,own2};
 }catch{if(!request.signal.aborted)set('缺少本机模型或文件校验失败');return null}
 finally{if(controller===request)controller=null}
}
if(host&&!(window as any).electron)(window as any).electron=Object.freeze({getStrokesGpuWeights});
subscribeFontStrokes(()=>changed());
export function useInkStatus(lines:any[],theme:any,on:boolean,mode:string,snow:boolean,swap:boolean){
 const [rev,update]=useState(0);
 useEffect(()=>{if(!on)return;const hit=()=>update(n=>n+1);listeners.add(hit);hit();
 return ()=>{listeners.delete(hit)}},[on]);
 const chars=useMemo(()=>on?[...new Set(Array.from(lines.map(l=>(swap&&l.translation)||l.fullText).join('')).filter(isModelChar))]:[],[on,lines,swap]);
 return useMemo(()=>{
  if(!on)return {count:0,total:0,message:'手写已关'};
  const font=mode==='miro'&&!theme.fontFamily?.trim()?{...theme,fontFamily:snow?'KaiTi':'SimSun'}:theme;
  const weights=mode==='miro'?[400]:mode==='nebbia'?[600]:mode==='fume'?[resolveFumeFontWeight('hero',theme),resolveFumeFontWeight('body',theme)]:[700];
  const keys=weights.map(w=>fontStrokesKeyOf(font,resolveThemeFontWeight(font,w)));
  const done=chars.filter(ch=>keys.some(k=>getFontStrokes(k,ch)?.pens?.length)).length;
  const message=done?'笔画已就绪 '+done+' / '+chars.length+' 字':!host?'手写模型已单独留在本机 AM-Light':!chars.length?'等待汉字或假名':mark.startsWith('缺少')?mark:strokesGpuUnavailable()?'当前环境没有可用的 WebGPU':mark;
  return {count:done,total:chars.length,message};
 },[chars,theme,mode,snow,on,rev]);
}
