// Local demonstration. No audio, playback API, user data, or network.
import {track,lyrics} from './fixture.mjs';
export const sampleLyrics=lyrics;
export const length=track.durationMs;
export function sampleTrack(){
  const c=document.createElement('canvas');c.width=640;c.height=640;
  const ctx=c.getContext('2d');
  const g=ctx.createLinearGradient(100,0,440,640);
  [['#202856',0],['#835589',.41],['#ffc692',.7],['#de926b',1]].forEach(([color,i])=>g.addColorStop(i,color));
  ctx.fillStyle=g;ctx.fillRect(0,0,640,640);
  const a=ctx.createRadialGradient(399,280,60,399,280,310);
  a.addColorStop(0,'#ffe39896');a.addColorStop(1,'#c7888000');ctx.fillStyle=a;ctx.fillRect(0,0,640,640);
  ctx.fillStyle='#ffedba';ctx.beginPath();ctx.arc(398,289,89,0,2*Math.PI);ctx.fill();
  ['#ab6e8e','#6a5a8f','#475483','#203a60','#102039'].forEach((v,i)=>{
    ctx.fillStyle=v;ctx.beginPath();ctx.moveTo(0,640);
    for(let x=0;x<=640;x+=2)ctx.lineTo(x,345+49*i+Math.sin(x/122+i*1.1)*43+Math.sin(x/81+1.8*i)*25+Math.cos(x/31+i*1.8)*5);
    ctx.lineTo(640,640);ctx.fill();
  });
  return {...track,artist:'自制测试词',album:'无声预览',coverUrl:c.toDataURL()};
}
const spectrum=new Float32Array(32);
export function demoLevels(p,playing){
 for(let i=0;i<32;i++)spectrum[i]=!playing?0:(.24+.13*Math.sin(p/380+i*.74)+.055*Math.cos(p/156+i))*(1-i/39);
 return {spectrum,rms:playing?.27+.11*Math.sin(p/310):0};
}
