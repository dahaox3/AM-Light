// Draw a silent diagnostic view of the two actual plugin renders at identical times.
// The crop removes the subtitle only. No generation or interpolation of stroke frames.
import {createCanvas,loadImage} from '@napi-rs/canvas';
import gifenc from 'gifenc';
const {GIFEncoder,quantize,applyPalette}=gifenc;
import {existsSync,writeFileSync,readFileSync,mkdirSync} from 'node:fs';
import path from 'node:path';
const out=process.env.FOLIA_OUT||'export';
mkdirSync(out,{recursive:true});
const names=[process.argv[2]||'normalFinal',process.argv[3]||'handFinal'];
const kai=names[1].includes('Kai');
const W=768,H=478, boxH=188,c=createCanvas(W,H),g=c.getContext('2d');
g.imageSmoothingEnabled=true;g.imageSmoothingQuality='high';
const text=(txt,x,y,font,color,align='left')=>{g.textAlign=align;g.fillStyle=color;g.font=font;g.fillText(txt,x,y)};
const rule=(x,y,w,h,color)=>{g.fillStyle=color;g.fillRect(x,y,w,h)};
const at=async frame=>{
 rule(0,0,W,H,'#0c101d');
 for(let j=0;j<2;j++){
  const y=j*235;
  const file='checks/v2/take-'+names[j]+'/'+String(frame).padStart(4,'0')+'-b.png';
  const img=await loadImage(readFileSync(file));
  rule(19,y+19,5,5,j?'#ffcc8c':'#becbed');
  text(j?(kai?'楷体  ·  逐笔手写':'流光  ·  逐笔手写'):'流光  ·  普通',35,y+29,'bold 17px "Microsoft YaHei"','#f6f7ff');
  text(j?'原始逐字时间  /  半速回看':'FOLIA   /   AM-LIGHT',W-18,y+28,'13px "Microsoft YaHei"','#b3bedb','right');
  g.drawImage(img,0,151,960,235,0,y+44,W,boxH);
 }
 rule(0,H-5,W,3,'#27334b');rule(0,H-5,Math.max(2,W*(frame-28)/240),3,'#ffcc8c');
 return g.getImageData(0,0,W,H).data;
};
const sample=new Uint8Array(W*H*4);
let cursor=0;
for(let f=0;f<9;f++){
 const bytes=await at(36+f*26);
 for(let j=0;j<bytes.length&&cursor<sample.length;j+=4*9){
  for(let k=0;k<4;k++)sample[cursor++]=bytes[j+k];
 }
}
const palette=quantize(sample,256,{format:'rgb565'}),encoder=GIFEncoder();
let frames=0;
for(let f=28;f<=268;f+=2){
 const bytes=await at(f);
 const delay=(frames%3===1?60:70)+(f===268?520:0);
 const pixels=applyPalette(bytes,palette,'rgb565');
 encoder.writeFrame(pixels,W,H,{palette:frames===0?palette:undefined,delay,repeat:0});
 frames++;
 if(f===102)writeFileSync('checks/v2/'+(kai?'kai':'hand')+'-screen.png',c.toBuffer('image/png'));
}
encoder.finish();const bytes=encoder.bytes();
writeFileSync(path.join(out,kai?'流光-楷体逐笔.gif':'流光-逐笔手写对比.gif'),bytes);
console.log(names,frames,bytes.length);
