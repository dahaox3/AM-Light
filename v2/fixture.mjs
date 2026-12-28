// Entirely self-authored dummy metadata and lyrics. No audio in the fixture.
export const title='沿着微光';
export const track={type:'track',title,artist:'Folia',album:'无声预览',coverUrl:'',durationMs:24000};
export const list=[
 [['将','夜','色','装','进','口','袋'],'Fold the night into my pocket.','Jiāng yè sè zhuāng jìn kǒu dài'],
 [['沿','着','微','光','出','发'],'Follow the distant light.','Yán zhe wēi guāng chū fā'],
 [['风','吹','过','每','一','扇','窗'],'The wind passes every window.','Fēng chuī guò měi yí shàn chuāng'],
 [['Drift ','through ','the ','blue'],'穿过蓝色的夜幕',''],
 [['让','时','间','慢','一','点'],'Let the hours move slowly.','Ràng shí jiān màn yì diǎn'],
 [['听','见','清','晨','醒','来'],'Listen as the morning wakes.','Tīng jiàn qīng chén xǐng lái']
];
export const lyrics={type:'lyrics',hasWordSync:true,lines:list.map(([parts,translation,romaji],i)=>{
 const startMs=i*4000,endMs=startMs+3980;
 const words=parts.map((text,j)=>({text,startMs:startMs+Math.round(j*3850/parts.length),endMs:startMs+Math.round((j+1)*3850/parts.length),emphasized:j===2}));
 const bgText=i===4?'轻一点':'';
 return {text:parts.join(''),startMs,endMs,translation,romaji,words,vocalPart:i===3?'secondary':'primary',isRtl:false,bgText,bgWords:bgText?[{text:bgText,startMs:startMs+1500,endMs:startMs+3500}]:[]};
})};
export const theme={type:'theme',isLight:false,accent:'#fb9a81',surface:'#161623',canvas:'#142441',text:'#fff'};
export const frame=(ms,playing=true)=>({type:'clock',anchorUnixMs:Date.now(),anchorPosMs:ms,playing,paused:!playing,durationMs:track.durationMs,playbackRate:1,acousticLatencyMs:0});
