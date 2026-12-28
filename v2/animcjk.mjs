import fs from 'node:fs';
import path from 'node:path';
import {execFileSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {pathToFileURL} from 'node:url';
const plugin=path.resolve(fs.existsSync('upstream/src')?'upstream':'../folia','dev/nebbia/nebbiaStrokesPlugin.mjs');
const {bundleFiles,buildStrokeData}=await import(pathToFileURL(plugin).href);
fs.mkdirSync('checks/animcjk',{recursive:true});
const data=fs.readFileSync(plugin,'utf8');
const commit=data.match(/ANIMCJK_COMMIT = '([a-f0-9]+)'/)[1];
const parts=[...data.matchAll(/{ file: '([^']+)', (?:out: '([^']+)', )?sha256: '([a-f0-9]{64})'/g)];
if(parts.length!==5)throw Error('recheck source');
const bases='https://raw.githubusercontent.com/parsimonhi/animCJK/'+commit+'/';
const texts=[],licenses=[];
for(const [,file,out,hash] of parts){
 const local='checks/animcjk/'+path.basename(file);
 const read=()=>fs.existsSync(local)?fs.readFileSync(local):Buffer.alloc(0);
 const valid=()=>createHash('sha256').update(read()).digest('hex')===hash;
 if(!valid())execFileSync('curl.exe',['--silent','--show-error','--fail','--retry','3','--max-time','140','--output',local,bases+file]);
 if(!valid())throw Error('Incorrect content: '+file);
 console.log(file,read().byteLength,'OK');
 if(out)licenses.push([out,read()]);else texts.push(read().toString('utf8'));
}
for(const [file,bytes] of bundleFiles({strokes:buildStrokeData(texts),licenses})){
 const dest=path.resolve('v2/assets',file);fs.mkdirSync(path.dirname(dest),{recursive:true});fs.writeFileSync(dest,bytes);console.log(file,bytes.length)
}
