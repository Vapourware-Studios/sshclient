const { fileURLToPath } = require('node:url');

// The preload bridge hands vault, SSH and SFTP access to whatever page the
// window shows. Electron's defaults let a dropped file or link navigate the
// window, and a click open new windows, so the window is pinned to the app's
// own renderer and nothing else.

// navigator.clipboard is the only web permission the renderer uses.
const ALLOWED_PERMISSIONS = new Set(['clipboard-read', 'clipboard-sanitized-write']);

function parseUrl(value) {
  try {
    return new URL(value);
  } catch {
    return null;
  }
}

/**
 * True when `candidate` is the renderer the app loaded: the same file for a
 * packaged build (any hash or query), the same origin for the dev server.
 * @param {string} candidate
 * @param {string} appUrl
 * @returns {boolean}
 */
function isAppUrl(candidate, appUrl) {
  const target = parseUrl(candidate);
  const app = parseUrl(appUrl);
  if (!target || !app) return false;

  if (app.protocol !== 'file:') return target.origin === app.origin;
  if (target.protocol !== 'file:') return false;
  try {
    return fileURLToPath(target) === fileURLToPath(app);
  } catch {
    return false;
  }
}

/**
 * Keeps `webContents` on the app's renderer: no navigation elsewhere, no new
 * windows, no webviews, and only the clipboard permissions, only for the app.
 * @param {Electron.WebContents} webContents
 * @param {string} appUrl
 */
function lockToApp(webContents, appUrl) {
  webContents.on('will-navigate', (event, legacyUrl) => {
    if (!isAppUrl(event.url ?? legacyUrl, appUrl)) event.preventDefault();
  });
  webContents.setWindowOpenHandler(() => ({ action: 'deny' }));
  webContents.on('will-attach-webview', (event) => event.preventDefault());
  webContents.session.setPermissionRequestHandler((contents, permission, callback, details) => {
    const requestingUrl = details?.requestingUrl || contents.getURL();
    callback(ALLOWED_PERMISSIONS.has(permission) && isAppUrl(requestingUrl, appUrl));
  });
}

module.exports = { isAppUrl, lockToApp };
