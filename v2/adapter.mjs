// Adapt AM-Light main lyrics and already calibrated playback positions. All input is untrusted.
const ok = n=>typeof n==='number'&&Number.isFinite(n);
const text = s=>typeof s==='string'?s:'';
export const clamp=(n,a,b)=>Math.max(a,Math.min(n,b));
const ms=n=>ok(n)?Math.max(0,n):0;
function words(source){
  if(!Array.isArray(source)) return [];
  return source.filter(w=>w&&text(w.text).length&&ok(w.startMs)&&ok(w.endMs)&&w.endMs>=w.startMs)
    .sort((a,b)=>a.startMs-b.startMs)
    .map(w=>({text:w.text,startTime:ms(w.startMs)/1000,endTime:Math.max(ms(w.endMs),ms(w.startMs)+1)/1000,
     ...(w.emphasized?{emphasized:true}:{})}));
}
export function mapLines(payload,buildTimedWords=(text,startTime,endTime)=>[{text,startTime,endTime}]){
  if(!Array.isArray(payload?.lines))return [];
  const rows=payload.lines.filter(l=>l&&ok(l.startMs)&&l.startMs>=0&&(text(l.text).trim()||l.words?.length||text(l.bgText).trim()))
    .slice().sort((a,b)=>a.startMs-b.startMs);
  return rows.map((l,i)=>{
    const timed=words(l.words);
    const bg=words(l.bgWords);
    const fullText=text(l.text).trim()||timed.map(w=>w.text).join('')||text(l.bgText);
    const startTime=l.startMs/1000;
    const next=rows[i+1]?.startMs;
    const endTime=Math.max(startTime+.001,timed.at(-1)?.endTime||0,
       (ok(l.endMs)&&l.endMs>l.startMs?l.endMs:timed.length?timed.at(-1).endTime*1000:(next>l.startMs?next:l.startMs+3500))/1000);
    const result={ id:'l'+i, fullText,startTime,endTime,
      words:timed.length?timed:buildTimedWords(fullText,startTime,endTime),
      estimatedWordTiming:!timed.length, translation:text(l.translation)||undefined,
      romanization:text(l.romaji)||undefined,agentId:l.vocalPart==='secondary'?'v2':'v1',isRtl:!!l.isRtl };
    if((timed.length||text(l.text).trim())&&(l.bgText||bg.length))result.backgroundVocal={
      text:text(l.bgText)||bg.map(w=>w.text).join(''),
      startTime:bg[0]?.startTime??startTime,endTime:bg.at(-1)?.endTime??endTime,
      words:bg.length?bg:buildTimedWords(text(l.bgText),startTime,endTime),agentId:'bg'
    };
    return result;
  }).filter(x=>x.fullText.trim());
}
export const trackIdentity=t=>[text(t?.title),text(t?.artist),text(t?.album)].join('\u0001');
// AM-Light's fallback lyric key only uses trimmed, lower-case title and artist.
// Album/duration enrichment emits track without necessarily sending lyrics again.
export const lyricKey=t=>text(t?.catalogId)?("apple:"+t.catalogId):[text(t?.title),text(t?.artist)].map(s=>s.trim().toLowerCase()).join('\u0001');
export const coverFor=(t,base)=>{try{if(!t?.coverUrl)return '';const u=new URL(t.coverUrl,base);return u.origin===new URL(base).origin&&/^https?:$/.test(u.protocol)&&u.pathname==='/cover'&&!u.username&&!u.password?u.href:''}catch{return ''}};
export function bands(f,out,power){
  if(!f?.spectrum)return;
  const src=f.spectrum;
  const byte=v=>clamp(Math.round((ok(v)?v:0)*255),0,255);
  const avg=(a,b)=>{let sum=0;for(let i=a;i<b;i++)sum+=byte(src[i]);return sum/(b-a)};
  out.bass.set(avg(0,5));out.lowMid.set(avg(5,9));out.mid.set(avg(9,16));out.vocal.set(avg(15,23));out.treble.set(avg(23,32));
  out.spectrum.set(Uint8Array.from(src,byte));power.set(byte(f.rms));
}
