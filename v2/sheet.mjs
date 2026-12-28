import {PNG} from 'pngjs';
import {readFileSync as read,writeFileSync as write,existsSync as have} from 'node:fs';
const ids=[...read('modes.ts','utf8').matchAll(/^(\w+):\{name:/gm)].map(x=>x[1]), n=3;
const w=346,h=198,g=4, dst=new PNG({width:(w+g)*n,height:(h+g)*Math.ceil(ids.length/n)});
dst.data.fill(254);
for(let i=0;i<ids.length;i++){
 const name='checks/v2/m-'+ids[i]+'.png'; if(!have(name))continue;
 const a=PNG.sync.read(read(name));
 const ox=i%n*(w+g),oy=Math.floor(i/n)*(h+g);
 for(let x=0;x<w;x++)for(let y=0;y<h;y++){
  const p=(ox+x+(oy+y)*dst.width)*4;
  const o1=Math.floor(x*a.width/w),o2=Math.floor(y*a.height/h);
  const v=(o1+o2*a.width)*4;
  for(let c=0;c<3;c++)dst.data[p+c]=Math.floor((a.data[v+c]+a.data[v+c+4]+a.data[v+c+a.width*4]+a.data[v+c+a.width*4+4])/4);
 }
}
write('checks/v2/contact.png',PNG.sync.write(dst)); console.log(ids.join(' '));
