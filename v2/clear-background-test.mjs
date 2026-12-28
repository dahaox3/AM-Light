// Run with node v2/clear-background-test.mjs from port. Compiles only the
// isolated Folia background and generates synthetic swatches in a headless tab.
import assert from 'node:assert/strict';
import {existsSync,mkdirSync,readFileSync,writeFileSync} from 'node:fs';
import path from 'node:path';
import {fileURLToPath} from 'node:url';
import {build} from 'vite';
import {chromium} from 'playwright-core';
import {PNG} from 'pngjs';
import {clearBackgroundTransform} from './clear-background.mjs';

const root=path.resolve(path.dirname(fileURLToPath(import.meta.url)),'..').replaceAll('\\','/');
const src=existsSync(root+'/upstream/src')?root+'/upstream/src':path.resolve(root,'../folia/src').replaceAll('\\','/');
const input=root+'/v2/clear-bg-fixture.tsx', qa=root+'/checks/v2/clear-bg-qa';
const at=src+'/components/visualizer/backgrounds/latent/LatentBackground.tsx';
const raw=readFileSync(at,'utf8');
const patched=clearBackgroundTransform(raw,at);
assert.equal(patched,clearBackgroundTransform(raw,at.replaceAll('/','\\')+'?v=check'));
assert.equal(clearBackgroundTransform(raw,at.replace('LatentBackground','Other')),raw);
assert.throws(()=>clearBackgroundTransform(raw.replace('opacity: showMesh ?', 'opacity: false ?'),at),/Latent background/);
assert.equal(patched.match(/maxPixelCount=\{MAX_SHADER_PIXELS\}/g)?.length,2);
assert.equal(patched.match(/requestAnimationFrame\(/g).length,raw.match(/requestAnimationFrame\(/g).length);
mkdirSync(qa,{recursive:true});

const fixture=`
import React from 'react';
import {createRoot} from 'react-dom/client';
import {flushSync} from 'react-dom';
import Latent from '@folia/components/visualizer/backgrounds/latent/LatentBackground';
import {DEFAULT_LATENT_BACKGROUND_TUNING as defaults} from '@folia/types';
import {DEFAULT_THEME,DAYLIGHT_THEME} from '@folia/services/baseThemes';
import {ShaderBudget,shaderBudget} from '@budget';
const mount=createRoot(document.getElementById('stage'));
window.resetBackdrop=()=>flushSync(()=>mount.render(null));
const audio={get:()=>window.testEnergy||0};
const bands={bass:audio,lowMid:audio,mid:audio,vocal:audio,treble:audio};
window.renderBackdrop=({mode="both",colors,day=false,still=true,energy=0,paused=false,patch={},themePatch={},quality="adaptive"})=>{
    window.testEnergy=energy;
    const theme={...(day?DAYLIGHT_THEME:DEFAULT_THEME),...themePatch};
    flushSync(()=>mount.render(<ShaderBudget.Provider value={shaderBudget(quality)}>
        <Latent theme={theme} coverUrl={colors?JSON.stringify(colors):null} staticMode={still} paused={paused}
            audioPower={audio} audioBands={bands} tuning={{...defaults,displayMode:mode,...patch}} />
    </ShaderBudget.Provider>));
};
`;
async function compile(patch) {
    const {output}=await build({
        root,configFile:false,publicDir:false,cacheDir:qa+'/cache',logLevel:'error',
        resolve:{dedupe:Object.keys(JSON.parse(readFileSync(root+'/package.json','utf8')).devDependencies),
            alias:[{find:'@folia',replacement:src},{find:'@budget',replacement:root+'/v2/quality.ts'}]},
        define:{'process.env.NODE_ENV':'"production"'},
        plugins:[{
            name:'clear-background-fixture',enforce:'pre',
            resolveId(id){if(id===input)return id},
            load(id){if(id===input)return fixture},
            transform(code,id){
                if(id.endsWith('/utils/colorExtractor.ts'))return 'export const extractRepresentativeColors=async token=>JSON.parse(token);';
                if(id.endsWith('/stores/motionSignals.ts'))return 'export const beatImpact={get:()=>0},downbeatImpact=beatImpact;';
                if(id.endsWith('/styleTransition/firstFrame.ts'))return 'const drawn=()=>{};export const useFirstFrameDrawn=()=>drawn;';
                if(id.endsWith('/services/beatFx/beatFxLive.ts'))return 'export const isBeatFxReady=()=>false,getBeatEffectStrength=()=>0;';
                if(id.endsWith('/services/beatFx/beatEffects.ts'))return 'export const BEAT_EFFECT_IDS={latentPulse:1};';
                if(id===at && patch) {
                    const marker='const ditheringRef = useRef<PaperShaderElement | null>(null);';
                    return {code:"import {ShaderBudget} from '@budget';\n"+clearBackgroundTransform(code,id)
                        .replace(marker,"const budget=React.useContext(ShaderBudget); "+marker)
                        .replace('maxPixelCount={MAX_SHADER_PIXELS}','maxPixelCount={budget.mesh}')
                        .replace('maxPixelCount={MAX_SHADER_PIXELS}','maxPixelCount={budget.detail}'),map:null};
                }
            }
        }],
        build:{write:false,target:'chrome120',minify:false,rolldownOptions:{input,output:{format:'es',codeSplitting:false}}}
    });
    return output.find(k=>k.type==='chunk').code;
}
function difference(a,b) {
    assert.equal(a.data.length,b.data.length);
    let sum=0,changed=0,n=0;
    for(let i=0;i<a.data.length;i++)if(i%4!==3){
        const d=Math.abs(a.data[i]-b.data[i]);
        sum+=d;n++;if(d>4)changed++;
    }
    return {mean:+(sum/n).toFixed(3),over4:+(100*changed/n).toFixed(2)};
}
const colors=['#e68644','#4c2334','#81344a','#326675','#371e26','#fde5d4'];
// Reproduce a high-contrast neutral sleeve whose dominant swatch is pale
// against the default near-black theme. A second case covers the inverse.
const neutral=['#e9e9e8','#10100f','#f0f0ef','#191919','#999999','#525152'];
const schemes={colors,neutral,lowKey:['#191918',...neutral.slice(1)],white:['#ffffff'],black:['#000000'],mono:['#b01030'],missing:null};
const edge=process.env.EDGE_PATH||['C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
    'C:/Program Files/Microsoft/Edge/Application/msedge.exe','/usr/bin/microsoft-edge'].find(existsSync);
assert.ok(edge,'Set EDGE_PATH for the headless background test');
const sources=[await compile(false),await compile(true)];
const browser=await chromium.launch({executablePath:edge,headless:true,args:[
    '--disable-background-networking','--no-first-run','--no-default-browser-check','--mute-audio',
    '--use-angle=swiftshader','--enable-unsafe-swiftshader']});
const problems=[],report={};
try {
    for(const [i,js] of sources.entries()){
        const page=await browser.newPage({viewport:{width:640,height:360},offline:true});
        page.on('pageerror',e=>problems.push(e.message));
        await page.route('**/*',r=>{problems.push('unexpected request');return r.abort()});
        await page.setContent('<style>body{margin:0}.absolute{position:absolute}.inset-0{inset:0}.overflow-hidden{overflow:hidden}</style><div id="stage"></div>');
        await page.addScriptTag({type:'module',content:js});
        await page.waitForFunction(()=>!!window.renderBackdrop);
        const render=async (config={},count=2)=>{
            await page.evaluate(config=>window.renderBackdrop(config),config);
            await page.waitForFunction(n=>document.querySelectorAll('canvas').length===n,count,{timeout:3500});
            await page.waitForTimeout(100);
            assert.ok(await page.evaluate(()=>[...document.querySelectorAll('canvas')].every(c=>!!c.getContext('webgl2') && c.width>0 && c.height>0)));
        };
        const snap=async (name,config,count=2)=>{
            await render(config,count);
            return PNG.sync.read(await page.screenshot({path:qa+'/'+name+'.png'}));
        };
        const compare=async (name,config,count=2)=>{
            const result=await snap((i?'plugin-':'upstream-')+name,config,count);
            if(i){
                const raw=PNG.sync.read(readFileSync(qa+'/upstream-'+name+'.png'));
                if(['lowKey','black','flatWhite','flatBlack'].includes(name)){
                    // The stock mixed layer picks two nearly identical inks
                    // here. Keep an explicit regression check on contrast.
                    const delta=difference(raw,result);
                    report[name]=delta;
                    assert.ok(delta.over4>1,'Missing pixel correction in '+name);
                }else assert.ok(raw.data.equals(result.data),'Folia pixel mismatch in '+name);
            }
            return result;
        };
        const mixed=await compare('mixed',{colors});
        const cover=await compare('cover',{colors,patch:{colorSource:'cover-only'}});
        const cases=Object.entries(schemes);
        for(const [name,swatches] of cases)await compare(name,{colors:swatches});
        await compare('flatWhite',{colors:schemes.white,patch:{colorSource:'cover-only'}});
        await compare('flatBlack',{colors:schemes.black,patch:{colorSource:'cover-only'}});
        await compare('lowKeyDots',{colors:schemes.lowKey,mode:'dithering',patch:{ditheringOpacity:1}},1);
        await compare('lowKeyMesh',{colors:schemes.lowKey,mode:'mesh'},1);
        await compare('day',{colors,day:true});
        await compare('mesh',{colors,mode:'mesh'},1);
        await compare('dots',{colors,mode:'dithering',patch:{ditheringOpacity:1}},1);
        const read=()=>page.evaluate(()=>[...document.querySelectorAll('div[data-paper-shader]')].map(el=>{
            const mount=el.paperShaderMount;
            return {frame:mount.getCurrentFrame(),speed:mount.speed,opacity:el.parentElement.style.opacity};
        }));
        // Capture the very first frame after a synthetic attack. Folia changes
        // velocity on the rising edge, not on a held tone. No external audio.
        const pulse=async enhancedBeatResponse=>{
            await render({colors,still:false,energy:0,patch:{enhancedBeatResponse}});
            return page.evaluate(async()=>{
                window.testEnergy=90;
                await new Promise(done=>requestAnimationFrame(done));
                return [...document.querySelectorAll('div[data-paper-shader]')].map(el=>el.paperShaderMount.speed);
            });
        };
        const response={normal:await pulse(false),enhanced:await pulse(true)};
        if(!i){report.upstream=response;await page.close();continue}
        report.plugin=response;
        assert.deepEqual(report.plugin,report.upstream,'Both layers must respond as in upstream Folia');
        assert.ok(response.enhanced.every((n,j)=>n>response.normal[j]+.1),'The enhanced response must accelerate both layers on a rising edge');
        // Remount the stopped pair to reset shader time before pixel comparisons.
        await page.evaluate(()=>window.resetBackdrop());
        const changedTheme={accentColor:'#17c975'};
        const themeChanged=await snap('theme',{colors,themePatch:changedTheme});
        const coverChanged=await snap('only',{colors,themePatch:changedTheme,patch:{colorSource:'cover-only'}});
        report.source=difference(mixed,cover);
        report.theme=difference(mixed,themeChanged);
        report.coverInvariant=difference(cover,coverChanged);
        assert.ok(report.source.mean>2 && report.theme.mean>1,'The theme must visibly affect source selection');
        assert.ok(report.coverInvariant.mean<.01,'Cover-only should ignore the theme accent');
        const off=await snap('overlay-off',{colors,patch:{overlayEnabled:false}});
        const zero=await snap('overlay-zero',{colors,patch:{overlayOpacity:0}});
        const dark=await snap('overlay-dark',{colors,patch:{overlayOpacity:.8}});
        assert.ok(off.data.equals(zero.data));
        report.scrim=difference(off,dark);
        assert.ok(report.scrim.mean>10);
        const dots=await snap('dots-half',{colors,mode:'dithering',patch:{ditheringOpacity:.55}},1);
        const transparent=await snap('dots-hidden',{colors,mode:'dithering',patch:{ditheringOpacity:0}},1);
        report.dots=difference(dots,transparent);
        assert.ok(report.dots.mean>5);
        await render({colors,mode:'dithering',still:false,energy:145,patch:{ditheringOpacity:.3}},1);
        assert.equal((await read())[0].opacity,'0.3');
        await render({colors,still:false,energy:145,patch:{ditheringOpacity:0}});
        assert.equal((await read())[1].opacity,'0','0% must stay hidden at high volume');
        await render({colors,still:false,energy:145});
        const moving=await read();await page.waitForTimeout(250);
        assert.ok((await read()).every((v,j)=>v.frame>moving[j].frame));
        await render({colors,still:true});
        const frozen=await read();await page.waitForTimeout(250);
        assert.equal(frozen[1].opacity,'0.55');
        assert.deepEqual(frozen,await read());
        await page.close();
    }
    console.log(report);
    assert.deepEqual(problems,[]);
    writeFileSync(qa+'/results.json',JSON.stringify(report,null,2));
    console.log('Passed. Synthetic pngs and measurements in checks/v2/clear-bg-qa');
} finally {
    await browser.close();
}
