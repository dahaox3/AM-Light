// Material used by the bundle, copyright and third-party licenses.
import fs from 'node:fs';
import path from 'node:path';
const origin=fs.existsSync('upstream/src')?'upstream':'../folia';
const ports=fs.existsSync('v2/notices')?'v2/notices':null;
const dest='dist2';
function copy(source,target){fs.mkdirSync(path.dirname(target),{recursive:true});fs.copyFileSync(source,target)}
copy(origin+'/LICENSE',dest+'/LICENSE');
copy(ports?ports+'/AM-Light-MIT.txt':'../hd/am-next/LICENSE',dest+'/licenses/AM-Light-MIT.txt');
const leaf='src/components/visualizer/';
for(const file of ['backgrounds/nomand/ascii/livingAscii.LICENSE.txt','nebbia/nebbiaRaindrop.LICENSE.txt','metaphor/LICENSE.md','tune/fonts/README.md']){
 copy(origin+'/'+leaf+file,dest+'/licenses/'+file);
}
fs.cpSync(origin+'/public/licenses/tune',dest+'/licenses/tune',{recursive:true});
fs.cpSync('v2/assets/licenses',dest+'/licenses',{recursive:true});
const text=[];
for(const lib of JSON.parse(fs.readFileSync('checks/v2/plugin-libs.json'))){
 const dir='node_modules/'+lib,meta=JSON.parse(fs.readFileSync(dir+'/package.json'));
  const documents=fs.readdirSync(dir,{withFileTypes:true}).filter(e=>e.isFile()).map(e=>e.name).sort();
  const file=documents.find(f=>/^licen[cs]e(\.|$)/i.test(f));
 const name=lib==='@pixi/colord'?'colord.txt':lib==='@react-three/fiber'?'react-three-fiber.txt':'';
 if(!name&&!file)throw Error('License missing for '+lib);
 const src=file?dir+'/'+file:(ports||'vendor-licenses')+'/'+name;
 const full=fs.readFileSync(src,'utf8').trim();
 if(full.length<160)throw Error('unexpected license '+lib);
  const notices=documents.filter(f=>/^notice(\.|$)/i.test(f)).map(f=>{
    const body=fs.readFileSync(dir+'/'+f,'utf8').trim();
    if(!body)throw Error('Empty '+f+' for '+lib);
    return f+'\n'+body;
  });
  text.push(['='.repeat(66)+'\n'+lib+' '+meta.version+' ('+meta.license+')\nhttps://www.npmjs.com/package/'+lib,...notices,full].join('\n\n'));
}
fs.writeFileSync(dest+'/licenses/dependencies.txt',text.join('\n\n')+'\n');
const notice=`Folia · 流光 for AM-Light main 0d38f49 + local enhancements  |  local independent adaptation  |  2026-12-28
Folia v0.8.6, Folia contributors, AGPL-3.0. Copyright remains with its authors.
https://github.com/chthollyphile/folia-major/tree/770fe5c925249bd1ae43b91cf067cfd819c777ed
Source for the plugin and offline preview, including build scripts, is provided in
AM-Light-Folia-源码.zip. See README.md in that archive for build instructions.
Modifications as of 2026-12-28 include a WebView adapter, clock, permissions-limited host
bindings, local asset URLs, paused-state initialization, settings, preview and test harness.
This is an independent plugin for the AM-Light fork. Its renderer does not control audio.

The plugin's WebView interface is provided at runtime by AM-Light. The test bridge is copied
under the MIT license. Copyright (c) 2026 N20xDuli. See licenses/AM-Light-MIT.txt.
https://github.com/dahaox3/AM-Light/tree/eb44d1588616c32178fb212322c7b24762170e06

See licenses/ for the Noto Serif SC and Fusion Pixel Font OFL notices, original
Metaphor attribution (AGPL option), raindrop and ASCII effect licenses, third-party
modules with their NOTICE texts, and the separate AnimCJK stroke data terms (Arphic
Public License). The offline preview includes the same license files in 来源与许可.

The optional bihua full6 and own2 weights by lantudou are separately licensed under
CC BY-NC-ND 4.0. The Git source tree includes the originals in models/bihua.
Local builds split them into byte ranges for the WebView without changing the weights.
Keep the attribution and license for noncommercial sharing of the originals.
Do not distribute adapted weights. No special Folia permissions are transferred.
https://huggingface.co/lantudou/bihua
https://creativecommons.org/licenses/by-nc-nd/4.0/
`;
fs.writeFileSync(dest+'/NOTICE.txt',notice);
console.log('Third-party licenses',text.length,'+ Folia, AM-Light, AnimCJK, fonts and artwork');
