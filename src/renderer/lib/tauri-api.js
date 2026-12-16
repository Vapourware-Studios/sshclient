// Installs `window.api` when the renderer runs inside the Tauri shell. Under
// Electron the preload has already put it there and this does nothing.
// Imported first from main.jsx: components read `window.api` while their
// modules load.
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { createApi, createDropTracker } from './tauri-bridge.mjs';

if (window.__TAURI_INTERNALS__ && !window.api) {
  const drops = createDropTracker(() => invoke('drop_paths'));
  window.addEventListener('dragenter', drops.onDragEnter, true);
  Object.defineProperty(window, 'api', {
    value: createApi({ invoke, listen, env: window.__SSHCLIENT_ENV__, drops }),
    writable: false,
    configurable: false,
  });
}
