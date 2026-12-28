// Independent Folia 0.8.6 OBS page. The test endpoint provides the public OBS stream contract.
import React from 'react';
import {createRoot} from 'react-dom/client';
import Obs from '@folia/components/obs/ObsBrowserSourceApp';
import '@folia/index.css';
createRoot(document.getElementById('root')!).render(<Obs/>);
import './locale';
