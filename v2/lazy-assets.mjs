// Postprocess the compiled plugin, never the Folia reference or users' data.
// Run after Vite and before the size check. The standalone demo reverses this
// byte for byte, including quote style and @font-face declarations.
import {createHash} from 'node:crypto';
import {mkdirSync,readFileSync,writeFileSync} from 'node:fs';
import {join} from 'node:path';

const moduleOpen = '<script type="module">';
const begin = '/*am-folia-assets-v1*/';
const end = '/*end-am-folia-assets-v1*/';
const fontMarker = '/*am-folia-face-v1:';
const digest = bytes => createHash('sha256').update(bytes).digest('hex');

// This function is serialized into the EXISTING body module. The host bridge
// has already run in <head>. Only generated basenames enter the module, and no
// resolved URL is ever written to the bundle or to storage.
function __amFoliaLocalMedia(file) {
  if (typeof window.AMLyrics?.assetUrl !== 'function') return file;
  const link = window.AMLyrics.assetUrl(file);
  // The bridge returns a root-relative URL. Reject anything pointing to a
  // different resource. Never include the resolved URL in an error message.
  if (typeof link !== 'string' || !(link === '/' + file || link.startsWith('/' + file + '?'))
      || /[\u0000-\u001f"\\]/.test(link)) throw new Error('Invalid plugin media URL');
  return link;
}

// Constructing a URL-backed FontFace only registers it. The browser starts a
// request when some visible text (or an explicit fonts.load) needs this face.
function installSerif(fonts) {
  for (const [weight,file] of fonts) {
    const source = 'url(' + JSON.stringify(__amFoliaLocalMedia(file)) + ') format("woff2")';
    document.fonts.add(new FontFace('Folia Noto Serif SC',source,{weight,style:'normal',display:'swap'}));
  }
}

function extract(base64,ext,files) {
  const data=Buffer.from(base64,'base64');
  const magic=ext==='woff2'?'774f4632':'89504e470d0a1a0a';
  if (data.length<8192 || data.subarray(0,magic.length/2).toString('hex')!==magic ||
      data.toString('base64')!==base64) return null;
  const name='media/'+digest(data)+'.'+ext;
  files.set(name,data);
  return name;
}

function splitFonts(css,files,fonts) {
  return css.replace(/@font-face\s*\{[^{}]*\}/gi,rule=>{
    // Only the two pinned Folia Noto faces. Preserve custom font families,
    // local sources, emoji, unicode ranges and unfamiliar descriptors.
    if (rule.includes('*/') || rule.includes('/*')) return rule;
    const src=rule.match(/data:font\/woff2;base64,([A-Za-z0-9+/]+=*)/);
    if (!src) return rule;
    // Do not coerce "FoliaNotoSerifSC" or another custom family into the
    // built-in one just because the descriptor below normalizes whitespace.
    if (!/font-family\s*:\s*(["']?)Folia Noto Serif SC\1\s*;/.test(rule)) return rule;
    const shape=rule.replace(src[0],'FONT').replace(/\s+/g,'').replace(/["']/g,'');
    const match=/^@font-face\{font-family:FoliaNotoSerifSC;font-style:normal;font-weight:(400|500);font-display:swap;src:url\(FONT\)format\(woff2\);?\}$/.exec(shape);
    if (!match) return rule;
    const path=extract(src[1],'woff2',files);
    if (!path) return rule;
    fonts.push([match[1],path]);
    return fontMarker+rule.replace(src[0],path)+'*/';
  });
}

export function splitAssets(html,out) {
  if (html.includes(begin)) return html;
  const start=html.indexOf(moduleOpen),stop=html.indexOf('</script>',start);
  if (start<0 || stop<start) throw new Error('Expected Folia body module');
  const files=new Map(), fonts=[];
  const head=html.slice(0,start).replace(/(<style>)([\s\S]*?)(<\/style>)/g,
    (_,open,css,close)=>open+splitFonts(css,files,fonts)+close);
  const source=html.slice(start+moduleOpen.length,stop);
  if (source.includes('__amFoliaLocalMedia') || source.includes(end)) throw new Error('Asset marker collision');
  // Match the single-assignment closures emitted by the pinned Vite build.
  // Leave ordinary assignments, library textures, user themes and emoji alone.
  const code=source.replace(/(=>\s*\{\s*[$a-zA-Z_][$\w]*\s*=\s*)(["'`])data:image\/png;base64,([A-Za-z0-9+/]+=*)\2(?=\s*;?\s*\})/g,
    (literal,assignment,quote,payload)=>{
      const name=extract(payload,'png',files);
      return name ? assignment+'__amFoliaLocalMedia('+quote+name+quote+')' : literal;
    });
  if (!files.size) return html;
  mkdirSync(join(out,'media'),{recursive:true});
  for (const [name,bytes] of files) {
    const dest=join(out,name);
    try { writeFileSync(dest,bytes,{flag:'wx'}); }
    catch (error) {
      if (error.code!=='EEXIST') throw error;
      if (!bytes.equals(readFileSync(dest))) throw new Error('Unexpected bytes in content-addressed media');
    }
  }
  const boot=begin+'\n'+__amFoliaLocalMedia.toString()+'\n'+
    (fonts.length?'('+installSerif.toString()+')('+JSON.stringify(fonts)+');\n':'')+end;
  return head+moduleOpen+boot+code+html.slice(stop);
}

export function inlineAssets(html,out) {
  const i=html.indexOf(moduleOpen+begin);
  if (i<0) return html;
  const j=html.indexOf(end,i+moduleOpen.length+begin.length);
  if (j<0) throw new Error('Missing embedded asset boundary');
  const uri=(name,type)=>{
    if (!/^media\/[a-f0-9]{64}\.(png|woff2)$/.test(name)) throw new Error('Invalid asset name');
    const bytes=readFileSync(join(out,name));
    if (digest(bytes)!==name.slice(6,70)) throw new Error('Changed plugin media');
    return 'data:'+type+';base64,'+bytes.toString('base64');
  };
  const head=html.slice(0,i).replace(/\/\*am-folia-face-v1:(@font-face\s*\{[^{}]*\})\*\//g,
    (_,rule)=>rule.replace(/media\/[a-f0-9]{64}\.woff2/,name=>uri(name,'font/woff2')));
  const stop=html.indexOf('</script>',j+end.length);
  if (stop<0) throw new Error('Unterminated asset module');
  const code=html.slice(j+end.length,stop).replace(/__amFoliaLocalMedia\((["'`])(media\/[a-f0-9]{64}\.png)\1\)/g,
    (_,quote,name)=>quote+uri(name,'image/png')+quote);
  if (head.includes(fontMarker) || code.includes('__amFoliaLocalMedia(')) throw new Error('Incomplete offline media');
  return head+moduleOpen+code+html.slice(stop);
}
