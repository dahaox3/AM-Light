// Local-only inventory and integrity checks. Never export the private subdirectory.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import {createHash} from 'node:crypto';
const hash=b=>createHash('sha256').update(b).digest('hex');
const folder=process.argv[2]||'dist2';
const deployed=path.resolve(folder)!==path.resolve('dist2');
const inventory=root=>fs.readdirSync(root,{recursive:true}).filter(file=>fs.lstatSync(path.join(root,file)).isFile()).sort();
const base=inventory('dist2');
assert.deepEqual(inventory(folder),base);
const spec=JSON.parse(fs.readFileSync('v2/weights.json'));
let sum=0;
for(const rel of base){
 const name=path.join(folder,rel);
 const s=fs.lstatSync(name);
 assert.ok(s.isFile()&&!s.isSymbolicLink()&&s.size>0&&s.size<16777216);
 sum+=s.size;
 const expected=(deployed&&rel==='index.html')?'checks/v2/personal.html':path.join('dist2',rel);
 assert.ok(hash(fs.readFileSync(expected))===hash(fs.readFileSync(name)),'copy mismatch '+rel);
}
const manifest=JSON.parse(fs.readFileSync(path.join(folder,'plugin.json')));
assert.equal(manifest.id,'local.folia-luminous');
assert.equal(manifest.kind,'lyrics_web_view');
assert.deepEqual(manifest.capabilities,['lyrics_web_view']);
assert.equal(manifest.entry,'index.html');
assert.ok(sum<64*1048576);
for(const [id,weight] of Object.entries(spec)){
 const contents=Buffer.concat(Array.from({length:weight.parts},(_,i)=>fs.readFileSync(path.join(folder,'private',id+'-'+i+'.dat'))));
 assert.equal(contents.byteLength,weight.bytes);
 assert.equal(hash(contents),weight.sha256);
}
const html=fs.readFileSync(deployed?path.join(folder,'index.html'):'checks/v2/personal.html');
assert.ok(!html.includes('if(localStorage.getItem("classic_tuning")==null)'));
assert.ok(html.includes('folia_handwriting') && html.includes('am-fullscreen'));
const result={deployed,id:manifest.id,version:manifest.version,bytes:sum,files:base.length,models:Object.keys(spec),entrySha256:hash(html),verified:true};
fs.writeFileSync('checks/v2/'+(deployed?'installed':'preflight')+'.json',JSON.stringify(result,null,2));
console.log(result);
