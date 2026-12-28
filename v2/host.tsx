import React from 'react';
import {motionValue} from 'framer-motion';
import {create} from 'zustand';
export const selectDisplaySong=(s:any)=>s.currentSong;
export const usePlaybackStore=create(()=>({currentSong:null,lyrics:null,isFmMode:false,playQueue:[]}));
export const useAudioSettingsStore=create(()=>({loopMode:'off'}));
export const subscribePrefetchedLyrics=()=>()=>{};
export const getPrefetchedData=()=>undefined;
export const usePlayerChromeSettingsStore=create(()=>({}));
export const useBottomDockStore=create(()=>({}));
export const useVideoLayerSettingsStore=create(()=>({videoLayerEnabled:false}));
export const useAppViewStore=create(()=>({view:'obs'}));
export const FoliumStageLayerSlot=()=>null;
export const useFoliumTunings=()=>EMPTY;
const EMPTY=Object.freeze({});
export const usePlayerChrome=()=>({backButton:null,pointer:emptyPointer});
const noop=()=>{};const emptyPointer={move:noop,leave:noop,down:noop,cancel:noop};
export const isMainAppSurface=false,isObsBrowserSourceSurface=true,isRemoteControlSurface=false,isPerfCheckSurface=false, obsSourceKind='lyrics';
export const monetPortraitActions=()=>({});export const useObsSourceLanguage=()=>{};
export const DRUM_KICK=0,DRUM_SNARE=1,DRUM_HAT=2;
export const getDrumHits=()=>null, getVocalEnvelope=()=>null, VOCAL_FPS=50, vocalEnvelopeEnergy=()=>0;
export default function HostOnly(){return null}

const cache=new Map(); export const saveToCache=async(k,v)=>{cache.set(k,v)},getFromCache=async k=>cache.get(k),removeFromCache=async k=>{cache.delete(k)};
