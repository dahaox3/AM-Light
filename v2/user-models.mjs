// Preserve the original bytes. AM-Light serves individual assets up to 16 MiB.
import fs from 'node:fs';
import {createHash} from 'node:crypto';
import path from 'node:path';
const folder=process.argv[2],dest=path.resolve('dist2/private');
const source='models/bihua';
const partSize=10*1024*1024;
const hash=bytes=>createHash('sha256').update(bytes).digest('hex');
const specs=JSON.parse(fs.readFileSync('v2/weights.json','utf8'));
const notice=fs.readFileSync(path.join(source,'README.md'));

// Validate both inputs and any previous installation before writing either model.
const models=Object.entries(specs).map(([id,spec])=>{
  const original=folder?path.resolve(folder,spec.file):path.join(source,id+'-folia.bin');
  const input=fs.readFileSync(original);
  if(input.length!==spec.bytes || hash(input)!==spec.sha256 || Math.ceil(input.length/partSize)!==spec.parts){
    throw Error('Original file mismatch '+id);
  }
  const parts=Array.from({length:spec.parts},(_,i)=>{
    const file=path.join(dest,id+'-'+i+'.dat');
    const bytes=input.subarray(i*partSize,(i+1)*partSize);
    if(fs.existsSync(file) && !fs.readFileSync(file).equals(bytes))throw Error('Existing data differs: '+file);
    return {file,bytes};
  });
  return {id,spec,parts};
});

fs.mkdirSync(dest,{recursive:true});
fs.writeFileSync(path.join(dest,'AUTHORS.txt'),notice);
for(const {id,spec,parts} of models){
  for(const {file,bytes} of parts){
    if(!fs.existsSync(file))fs.writeFileSync(file,bytes,{flag:'wx'});
  }
  const restored=Buffer.concat(parts.map(({file})=>fs.readFileSync(file)));
  if(hash(restored)!==spec.sha256)throw Error('Readback failed '+id);
  console.log(id,spec.bytes,spec.parts,'verified on disk');
}
