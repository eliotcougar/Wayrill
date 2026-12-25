import { readLanguage } from './language';
import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { ReactFlowProvider } from '@xyflow/react';
import './styles.css';
import App from './App';
import { initializeDiagnostics } from './diagnostics';
import { initializeTheme } from './theme';
import { appWindowTitle } from './version';

document.title = appWindowTitle;
document.documentElement.lang = readLanguage();
initializeTheme();
initializeDiagnostics();
const root = createRoot(document.getElementById('root')!);
root.render(
  <StrictMode>
    <ReactFlowProvider>
      <App />
    </ReactFlowProvider>
  </StrictMode>,
);
