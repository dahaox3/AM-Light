import fs from 'node:fs';
import path from 'node:path';
import {createHash} from 'node:crypto';
import {zipSync,unzipSync} from 'fflate';
const out=process.env.FOLIA_OUT||'../../../outputs', up=fs.existsSync('upstream/src')?'upstream':'../folia';
const lab='checks/v2',staging=process.env.FOLIA_STAGE||lab+'/source-package';
const dest='local.folia-luminous',supplied=fs.existsSync('v2/notices');
const srcFiles={},plugFiles={},specs=JSON.parse(fs.readFileSync('v2/weights.json'));
const hash=a=>createHash('sha256').update(a).digest('hex');
const all=root=>fs.readdirSync(root,{recursive:true}).filter(f=>fs.statSync(path.join(root,f)).isFile()).map(x=>x.replaceAll('\\','/')).sort();
function add(dict,key,src){
 key=key.replaceAll('\\','/');
 if(!key||key.includes('..')||key.includes(':')||key.startsWith('/')||/\.bin$|\.dat$|(^|\/)private\/|\.asar$|\.exe$|\.log$|\.node$/i.test(key))throw Error('Invalid archive entry '+key);
 dict[key]=typeof src==='string'?fs.readFileSync(src):Buffer.from(src);
}
const copy=(src,dest=src)=>add(srcFiles,dest,src);
const encoded=(k,v)=>add(srcFiles,k,Buffer.from(JSON.stringify(v,null,2)+'\n'));
fs.mkdirSync(out,{recursive:true});
for(const name of all('dist2')){
 if(name.startsWith('private/'))continue;
 if(!/^media\/[a-f0-9]{64}\.(?:png|woff2)$|^licenses\/|^(?:index\.html|LICENSE|NOTICE\.txt|plugin\.json|stroke-engine\.js|paint\.js|nebbia-strokes\.json)$/.test(name))throw Error(name);
 add(plugFiles,dest+'/'+name,'dist2/'+name);
}
const pack=JSON.parse(fs.readFileSync('package.json'));
pack.version=JSON.parse(fs.readFileSync('v2/plugin.json')).version;pack.scripts={build:'node v2/build.mjs all && node v2/legal.mjs',test:'node v2/cadence-test.mjs && node v2/test.mjs && node v2/bridge-test.mjs',demo:'node v2/demo.mjs && node v2/demo-test.mjs',panels:'node v2/panels.mjs',modes:'node v2/modes-test.mjs',quality:'node v2/quality-test.mjs',immersive:'node v2/immersive-test.mjs',gpu:'node v2/gpu-test.mjs',motion:'node v2/motion-bridge-test.mjs'};
const lock=JSON.parse(fs.readFileSync('package-lock.json'));lock.version=lock.packages[''].version=pack.version;
for(const d of Object.values(lock.packages)){if(d.resolved&&(!d.resolved.startsWith('https://')||new URL(d.resolved).username||new URL(d.resolved).search))throw Error('Nonpublic dependency origin')}
encoded('package.json',pack);encoded('package-lock.json',lock);
copy('dist2/LICENSE','LICENSE');copy('dist2/NOTICE.txt','NOTICE.txt');
copy('models/bihua/README.md');
for(const f of all('dist2/licenses'))copy('dist2/licenses/'+f,'licenses/'+f);
copy('dist2/licenses/AM-Light-MIT.txt','v2/notices/AM-Light-MIT.txt');
for(const f of ['colord.txt','react-three-fiber.txt'])copy((supplied?'v2/notices/':'vendor-licenses/')+f,'v2/notices/'+f);
for(const f of all('v2')){
 if(!/\.(?:tsx?|css|m?js|txt|json|html)$/i.test(f)||/^chains\.mjs|^Interlude\.tsx$|^bridge-v|^notices\//.test(f))continue;
 copy('v2/'+f);
}
for(const f of all('v2/assets'))copy('v2/assets/'+f);
const paths=new Set(['LICENSE','tsconfig.json','dev/nebbia/nebbiaStrokesPlugin.mjs']);
for(const key of ['plugin','ref']){
 const n=lab+'/'+key+'-sources.json';
 if(fs.existsSync(n))for(const f of JSON.parse(fs.readFileSync(n)))paths.add(f);
}
for(const dir of ['src/components/visualizer','src/components/obs','src/components/shared','src/components/modal/settings/kit','public/licenses/tune']){
 for(const f of all(up+'/'+dir))paths.add(dir+'/'+f);
}
for(const f of paths)copy(up+'/'+f,'upstream/'+f);
copy(fs.existsSync('v2/README.md')?'v2/README.md':'README.md','README.md');
for(const [f,buf] of Object.entries(srcFiles)){const target=path.join(staging,f);fs.mkdirSync(path.dirname(target),{recursive:true});fs.writeFileSync(target,buf)}
const fingerprints=Object.values(specs).map(o=>o.sha256);
const privateChunks=fs.existsSync('dist2/private')?all('dist2/private').filter(p=>p.endsWith('.dat')).map(p=>fs.readFileSync('dist2/private/'+p).subarray(0,256)):[];
function write(files,name){
 for(const [k,v] of Object.entries(files)){
  if(fingerprints.includes(hash(v))||privateChunks.some(x=>v.indexOf(x)!==-1)||/\.bin$|\.dat$|(^|\/)private\//.test(k))throw Error('private file in public archive');
 }
 const zip=zipSync(files,{level:6,mtime:new Date(2026,11,27)});
 const target=path.join(out,name);
 fs.writeFileSync(target,zip);
 const recovered=unzipSync(fs.readFileSync(target));
 if(Object.keys(files).length!==Object.keys(recovered).length)throw Error('file count');
 for(const [k,v] of Object.entries(recovered))if(hash(files[k])!==hash(v))throw Error('zip mismatch '+k);
 console.log(name,Object.keys(files).length,zip.length,hash(zip));
}
write(srcFiles,'AM-Light-Folia-源码.zip');
write(plugFiles,'AM-Light-Folia-歌词插件.zip');
