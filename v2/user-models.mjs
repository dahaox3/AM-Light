// Personal, local installation only. Do not include models in archives. Use raw ranges,
 // since AM-Light accepts individual static files <= 16 MiB.
import fs from 'node:fs';
import {createHash} from 'node:crypto';
import path from 'node:path';
const folder=process.argv[2],dest=path.resolve('dist2/private');
if(!folder)throw Error('Pass the directory containing your two original files');
const specs=JSON.parse(fs.readFileSync('v2/weights.json','utf8'));
for(const [id,spec] of Object.entries(specs)){
 const input=fs.readFileSync(path.resolve(folder,spec.file));
 const hash=bytes=>createHash('sha256').update(bytes).digest('hex');
 if(hash(input)!==spec.sha256||input.length!==spec.bytes)throw Error('Original file mismatch '+id);
 fs.mkdirSync(dest,{recursive:true});
 const files=[];for(let i=0;i<spec.parts;i++){
    const at=path.join(dest,id+'-'+i+'.dat');
    const bytes=input.subarray(i*10485760,(i+1)*10485760);
    if(fs.existsSync(at)){if(!fs.readFileSync(at).equals(bytes))throw Error('Existing data differs, stopped.')}
    else fs.writeFileSync(at,bytes,{flag:'wx'});
    files.push(fs.readFileSync(at));
 }
 if(hash(Buffer.concat(files))!==spec.sha256)throw Error('Readback failed');
 console.log(id,spec.bytes,spec.parts,'verified on disk');
}
fs.writeFileSync(path.join(dest,'AUTHORS.txt'),'bihua – full6 & own2 by lantudou. CC BY-NC-ND 4.0. Original bytes only, in sequential ranges to fit the local WebView. Personal use only. No model files included with the portable plugin package. https://huggingface.co/lantudou/bihua · https://creativecommons.org/licenses/by-nc-nd/4.0/');
