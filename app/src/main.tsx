import React from 'react'
import ReactDOM from 'react-dom/client'
import '@fontsource/geist-sans'
import '@fontsource/geist-mono'
import '@fontsource-variable/newsreader/opsz.css'
import '@fontsource-variable/newsreader/opsz-italic.css'
import { Provider } from 'react-redux'
import { store } from './store'
import App from './App'
import { ErrorBoundary } from './components/ErrorBoundary'
import './i18n'

// Reveal and focus the native Tauri window once JS boots (safe no-op in browser dev).
void import('@tauri-apps/api/window')
  .then(async ({ getCurrentWindow }) => {
    const win = getCurrentWindow();
    await win.show();
    await win.setFocus();
  })
  .catch(() => {});

ReactDOM.createRoot(document.getElementById('root')!).render(
  <React.StrictMode>
    <Provider store={store}>
      <ErrorBoundary>
        <App />
      </ErrorBoundary>
    </Provider>
  </React.StrictMode>,
);
