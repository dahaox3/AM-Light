import i18n from 'i18next';
import {initReactI18next} from 'react-i18next';
import zh from '@folia/i18n/locales/zh-CN';
const translation={...zh,options:{...zh.options,
 latentDynamicOnlyInPlayer:'仅播放时动态',
 latentDynamicOnlyInPlayerDesc:'暂停播放时冻结隐现背景。关闭后，暂停时保留缓慢流动。',
 latentEnhancedBeatResponseDesc:'根据实时频谱的能量变化加强起音时的运动。静态、暂停或无频谱时不触发。',
}};
i18n.use(initReactI18next).init({resources:{'zh-CN':{translation}},lng:'zh-CN',fallbackLng:false,initImmediate:false,interpolation:{escapeValue:false}});
export default i18n;
