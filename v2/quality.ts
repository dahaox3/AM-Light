import {createContext} from 'react';

// The background is memoized several levels down. Context updates both shaders
// on a budget change without remounting their WebGL contexts or resetting time.
export const ShaderBudget=createContext({mesh:1280*720,detail:1280*720});
export function shaderBudget(mode:string){
 switch(mode){
  case 'native':return {mesh:3840*2160,detail:3840*2160};
  case 'adaptive':return {mesh:1920*1080,detail:2560*1440};
  default:return {mesh:1280*720,detail:1280*720};
 }
}
