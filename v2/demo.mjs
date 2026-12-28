// Standalone non-audio demo. Embed distributable font, paint and stroke resources only.
import fs from 'node:fs';
import path from 'node:path';
const out=process.env.FOLIA_OUT||'export';
fs.mkdirSync(out,{recursive:true});
import {inlineAssets} from './lazy-assets.mjs';
const markup=inlineAssets(fs.readFileSync('dist2/index.html','utf8'),'dist2');
const encoded=file=>fs.readFileSync('dist2/'+file).toString('base64');
// Include the exact public notices as inert text. The standalone page never follows a URL.
const labels={
 'NOTICE.txt':'来源、改动与源码',
 'LICENSE':'Folia · GNU AGPL v3',
 'licenses/AM-Light-MIT.txt':'AM-Light · MIT',
 'licenses/dependencies.txt':'依赖库和 Noto Serif SC · 许可与署名',
 'licenses/nebbia-strokes/NOTICE.txt':'雾笺 · AnimCJK 笔顺数据来源',
 'licenses/nebbia-strokes/COPYING.txt':'AnimCJK · 版权说明',
 'licenses/nebbia-strokes/ARPHICPL.TXT':'AnimCJK · Arphic Public License',
 'licenses/nebbia/nebbiaRaindrop.LICENSE.txt':'雾笺 · 雨滴效果',
 'licenses/backgrounds/nomand/ascii/livingAscii.LICENSE.txt':'漫游 · ASCII 效果',
 'licenses/metaphor/LICENSE.md':'隐喻 · 采用 AGPL 许可',
 'licenses/tune/fonts/README.md':'调谐 · 字体来源与转换',
 'licenses/tune/fusion-pixel-OFL.txt':'Fusion Pixel · OFL',
 'licenses/tune/ark-pixel-OFL.txt':'Ark Pixel · OFL',
 'licenses/tune/boutique-bitmap-9x9-OFL.txt':'Boutique Bitmap 9×9 · OFL',
 'licenses/tune/galmuri-OFL.txt':'Galmuri · OFL'
};
const docs=Object.entries(labels).map(([file,label])=>[file,label,fs.readFileSync('dist2/'+file,'utf8')]);
function mountNotices(docs){
 const dialog=document.getElementById('foliaNotices');
 const select=dialog.querySelector('select'),text=dialog.querySelector('pre');
 for(const [file,label] of docs)select.add(new Option(label,file));
 const show=()=>{text.textContent=docs[select.selectedIndex][2];text.scrollTop=0};
 select.addEventListener('change',show);
 show();
 const button=document.createElement('button');
 button.type='button';button.className='resetOne';button.textContent='来源与许可';
 button.setAttribute('aria-haspopup','dialog');button.setAttribute('aria-controls',dialog.id);
 button.addEventListener('click',()=>dialog.showModal());
 // The renderer creates a new settings panel on each opening. Observe only its direct parent.
 const root=document.getElementById('root');
 const attach=()=>{
  const anchor=root.querySelector('.panelAnchor');
  if(!anchor)return;
  ready.disconnect();
  const addButton=()=>{const panel=anchor.querySelector('.tools');if(panel&&!panel.contains(button))panel.append(button)};
  new MutationObserver(addButton).observe(anchor,{childList:true});
  addButton();
 };
 const ready=new MutationObserver(attach);
 ready.observe(root,{childList:true});attach();
}
const notices=`<style>
#foliaNotices{color-scheme:dark;box-sizing:border-box;margin:auto;padding:20px;width:min(740px,94vw);height:min(680px,90dvh);border:1px solid #ffffff30;border-radius:20px;background:#171625;color:#f6f5fc;box-shadow:0 15px 64px #09091966;font:14px/1.5 system-ui,sans-serif}
#foliaNotices[open]{display:flex;flex-direction:column;gap:12px}
#foliaNotices::backdrop{background:#09091999;backdrop-filter:blur(6px)}
#foliaNotices header{display:flex;align-items:center;justify-content:space-between}
#foliaNotices h2{font-size:18px;font-weight:600}
#foliaNotices button,#foliaNotices select{background:#343247;color:inherit;border-radius:10px;padding:8px 12px;cursor:pointer}
#foliaNotices select{width:100%;flex-shrink:0}
#foliaNotices p{color:#e0deef;font-size:13px;overflow-wrap:anywhere}
#foliaNotices pre{flex:1;min-height:90px;overflow:auto;white-space:pre-wrap;overflow-wrap:anywhere;user-select:text;padding:14px;border-radius:12px;background:#100f1b;font:13px/1.6 Consolas,monospace}
#foliaNotices :focus-visible{outline:2px solid #ffdea5;outline-offset:2px}
</style>
<dialog id="foliaNotices" aria-labelledby="foliaNoticesTitle">
 <header><h2 id="foliaNoticesTitle">来源与许可</h2><form method="dialog"><button aria-label="关闭来源与许可">关闭</button></form></header>
 <p>本预览基于 Folia 0.8.6 独立适配。源码和构建说明见随附的 AM-Light-Folia-源码.zip。此页面不含逐笔手写模型。</p>
 <select aria-label="选择许可文件" autofocus></select>
 <pre tabindex="0" aria-label="许可原文"></pre>
</dialog>
<script>(${mountNotices})(${JSON.stringify(docs).replaceAll('<','\\u003c')});</script>`;
const code=`(()=>{const url=(src,mime)=>URL.createObjectURL(new Blob([Uint8Array.from(atob(src),ch=>ch.charCodeAt(0))],{type:mime}));
 window.foliaSampleAssets=Object.freeze({'nebbia-strokes.json':url('${encoded('nebbia-strokes.json')}','application/json'),'paint.js':url('${encoded('paint.js')}','text/javascript')});
 window.addEventListener('pagehide',()=>Object.values(window.foliaSampleAssets).forEach(url=>URL.revokeObjectURL(url)),{once:true});
})();`;
if(!markup.endsWith('</body></html>'))throw Error('Unexpected preview template');
const html=markup.replace('</head>',()=>'<script>'+code+'</script></head>')
 .replace('<title>Folia · 流光</title>','<title>流光 · 20 种无声歌词预览</title>')
 .replace(/<\/body><\/html>$/,()=>notices+'</body></html>');
fs.writeFileSync(path.join(out,'Folia-歌词-无声预览.html'),html);
console.log('Standalone demo bytes',Buffer.byteLength(html));
