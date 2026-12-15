const { app, BrowserWindow, ipcMain, dialog, Menu } = require('electron');
const path = require('path');
const os = require('os');
const fsp = require('fs/promises');
const crypto = require('crypto');
const { utils: sshUtils } = require('ssh2');
const ssh = require('./ssh');
const localTerm = require('./localTerm');
const serial = require('./serial');
const vault = require('./vault');
const sync = require('./sync');
const share = require('./share');
const updater = require('./updater');
const feedbackPrompt = require('./feedbackPrompt');
const localNetwork = require('./localNetwork');
const { lockToApp } = require('./navigationGuard');
const { pathToFileURL } = require('url');
const isMac = process.platform === 'darwin';
const DEV_RENDERER_URL = 'http://localhost:5173';

const FEEDBACK_URL =
  process.env.SSHCLIENT_FEEDBACK_URL || 'https://feedback.vapourware-studios.net/feedback';
const FEEDBACK_MAX_LEN = 4000;
const FEEDBACK_CATEGORIES = ['bug', 'idea', 'other'];

// Deep links come back from the browser: sshclient://signed-in from the
// sign-in flow, sshclient://join from a share link.
// Single-instance so a second launch on Win/Linux forwards its URL here.
if (!app.requestSingleInstanceLock()) {
  app.quit();
}

// Route on the parsed host, not on a prefix: `sshclient://joined-elsewhere`
// starts with the same eleven characters and belongs to the sign-in flow.
function routeDeepLink(url) {
  let host;
  try {
    host = new URL(url).hostname;
  } catch {
    return;
  }
  if (host === 'join') share.handleJoinLink(url);
  else sync.handleDeepLink(url);
}

app.on('second-instance', (event, argv) => {
  const url = argv.find((arg) => arg.startsWith('sshclient://'));
  if (url) routeDeepLink(url);
  const win = BrowserWindow.getAllWindows()[0];
  if (win) {
    if (win.isMinimized()) win.restore();
    win.focus();
  }
});
app.on('open-url', (event, url) => {
  event.preventDefault();
  routeDeepLink(url);
});

// Record a crash marker so the *next* launch can ask what happened —
// there's no time to show UI from inside a dying process. uncaughtException
// still exits (preserves existing crash behavior, just persists first);
// render-process-gone (renderer/GPU crash) doesn't need to, Electron
// already handles the window itself.
process.on('uncaughtException', (err) => {
  console.error('[main] uncaught exception:', err);
  feedbackPrompt.recordCrash();
  app.exit(1);
});
app.on('render-process-gone', (event, webContents, details) => {
  if (details.reason === 'clean-exit') return;
  console.error('[main] renderer process gone:', details.reason);
  feedbackPrompt.recordCrash();
});

let liquidGlass = null;
if (isMac) {
  try {
    liquidGlass = require('electron-liquid-glass');
  } catch {}
}

function createWindow() {
  const win = new BrowserWindow({
    width: 1100,
    height: 700,
    minWidth: 800,
    minHeight: 500,
    ...(isMac
      ? {
          titleBarStyle: 'hiddenInset',
          trafficLightPosition: { x: 20, y: 16 },
          transparent: true,
        }
      : {
          titleBarStyle: 'hidden',
          backgroundColor: '#09090b',
        }),
    icon: path.join(__dirname, '..', '..', 'src', 'renderer', 'assets', 'icon.png'),
    webPreferences: {
      preload: path.join(__dirname, '..', 'preload', 'preload.js'),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
    },
  });

  // On macOS the app outlives its window; anything still waiting on the
  // renderer that just went away has to be let go.
  win.on('closed', settleAllPrompts);

  win.on('enter-full-screen', () =>
    win.webContents.send('window:fullscreen', { fullScreen: true })
  );
  win.on('leave-full-screen', () =>
    win.webContents.send('window:fullscreen', { fullScreen: false })
  );
  win.on('maximize', () =>
    win.webContents.send('window:maximized', { maximized: true })
  );
  win.on('unmaximize', () =>
    win.webContents.send('window:maximized', { maximized: false })
  );

  if (isMac) {
    win.setWindowButtonVisibility(true);
  }

  if (liquidGlass) {
    win.webContents.once('did-finish-load', () => {
      const glassId = liquidGlass.addView(win.getNativeWindowHandle(), {
        cornerRadius: 20,
        tintColor: '#ffffff0d',
        opaque: false,
      });
      liquidGlass.unstable_setVariant?.(glassId, 0);
    });
  }

  const isDev = process.argv.includes('--dev');
  const appUrl = isDev
    ? DEV_RENDERER_URL
    : pathToFileURL(path.join(__dirname, '..', '..', 'dist', 'renderer', 'index.html')).href;
  lockToApp(win.webContents, appUrl);

  win.loadURL(appUrl);
  if (isDev) win.webContents.openDevTools();
}

const pendingHostKeyDecisions = new Map();
const pendingPasswordPrompts = new Map();

/**
 * A prompt only lives as long as the connection waiting on it. Close the tab,
 * lose the session, or shut the window, and nothing will ever answer it — so
 * settle it as a refusal: ssh2 stops waiting, and the resolver is not held for
 * the rest of the process.
 */
function settlePrompts(sessionId) {
  const trust = pendingHostKeyDecisions.get(sessionId);
  if (trust) {
    pendingHostKeyDecisions.delete(sessionId);
    trust(false);
  }
  const password = pendingPasswordPrompts.get(sessionId);
  if (password) {
    pendingPasswordPrompts.delete(sessionId);
    password(null);
  }
}

function settleAllPrompts() {
  const ids = new Set([...pendingHostKeyDecisions.keys(), ...pendingPasswordPrompts.keys()]);
  for (const id of ids) settlePrompts(id);
}

ipcMain.handle('ping', async (event, message) => {
  console.log('[main] got a ping from the UI, message:', message);
  return {
    reply: `pong! main process received: "${message}"`,
    electronVersion: process.versions.electron,
    nodeVersion: process.versions.node,
    chromeVersion: process.versions.chrome,
  };
});

ipcMain.handle('ssh:connect', (event, config) => {
  const win = BrowserWindow.fromWebContents(event.sender);
  try {
    let fullConfig = config;
    if (config?.hostId) {
      const saved = vault.getHostSecret(config.hostId);
      if (!saved) return { error: 'Saved host not found' };
      fullConfig = { ...config, ...saved, cols: config.cols, rows: config.rows, mode: config.mode };
      if (config.password) fullConfig.password = config.password;
    }
    if (fullConfig.keyId) {
      const key = vault.getKeySecret(fullConfig.keyId);
      if (!key) return { error: 'Key not found in Keychain' };
      fullConfig = { ...fullConfig, privateKey: key.private, publicKey: key.public };
      if (key.passphrase) fullConfig.passphrase = key.passphrase;
    }
    if (config.installKeyId) {
      const installKey = vault.getKeySecret(config.installKeyId);
      if (!installKey) return { error: 'Key to install was not found in the Keychain' };
      fullConfig = { ...fullConfig, publicKey: installKey.public, mode: 'keycopy' };
    }
    const sessionId = ssh.connect(fullConfig, {
      onProgress: (sessionId, stage) => win?.webContents.send('ssh:progress', { sessionId, stage }),
      onReady: (sessionId) => {
        win?.webContents.send('ssh:ready', { sessionId });
        const reason = feedbackPrompt.recordConnection();
        if (reason) win?.webContents.send('feedback:prompt', { reason });
      },
      onData: (sessionId, data, seq) => {
        win?.webContents.send('ssh:data', { sessionId, data, seq });
        share.publishOutput(sessionId, data);
      },
      // Viewers first: they are the ones waiting on the network, and the tab
      // this window has to repaint is already on this machine.
      onClose: (sessionId, detail = {}) => {
        settlePrompts(sessionId);
        share.onSessionClosed(sessionId);
        win?.webContents.send('ssh:closed', { sessionId, ...detail });
      },
      onError: (sessionId, err) => {
        settlePrompts(sessionId);
        win?.webContents.send('ssh:error', { sessionId, message: err.message });
      },
      onLog: (sessionId, line, level) =>
        win?.webContents.send('ssh:log', { sessionId, line, level }),
      onRecording: (sessionId, recording) => {
        try { vault.saveSessionHistory(recording); } catch {}
      },
      onHostKey: (sessionId, info) =>
        new Promise((resolve) => {
          pendingHostKeyDecisions.set(sessionId, resolve);
          win?.webContents.send('ssh:hostkey', { sessionId, ...info });
        }),
      onPassword: (sessionId, info) =>
        new Promise((resolve) => {
          pendingPasswordPrompts.set(sessionId, resolve);
          win?.webContents.send('ssh:password', { sessionId, ...info });
        }),
      onHostsUpdated: (hosts) => win?.webContents.send('hosts:changed', { hosts }),
    });
    return { sessionId };
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('ssh:hostKeyResponse', (event, { sessionId, trust }) => {
  const resolve = pendingHostKeyDecisions.get(sessionId);
  if (resolve) {
    pendingHostKeyDecisions.delete(sessionId);
    resolve(Boolean(trust));
  }
});

ipcMain.handle('ssh:passwordResponse', (event, { sessionId, password }) => {
  const resolve = pendingPasswordPrompts.get(sessionId);
  if (resolve) {
    pendingPasswordPrompts.delete(sessionId);
    resolve(password || null);
  }
});

ipcMain.handle('ssh:write', (event, { sessionId, data }) => {
  ssh.write(sessionId, data);
});

ipcMain.handle('ssh:resize', (event, { sessionId, cols, rows }) => {
  ssh.resize(sessionId, cols, rows);
  share.publishSize(sessionId, cols, rows);
});

ipcMain.handle('ssh:disconnect', (event, sessionId) => {
  settlePrompts(sessionId);
  ssh.disconnect(sessionId);
});

ipcMain.handle('ssh:attach', (event, sessionId) => ssh.attach(sessionId));
ipcMain.handle('ssh:forwardStart', async (event, { sessionId, spec }) => {
  try { return { forward: await ssh.startForward(sessionId, spec) }; }
  catch (err) { return { error: err.message }; }
});
ipcMain.handle('ssh:forwardStop', (event, { sessionId, forwardId }) => ({
  ok: ssh.stopForward(sessionId, forwardId),
}));

ipcMain.handle('local:connect', (event, config) => {
  const win = BrowserWindow.fromWebContents(event.sender);
  try {
    const sessionId = localTerm.connect(config, {
      onData: (sessionId, data, seq) => {
        win?.webContents.send('local:data', { sessionId, data, seq });
        share.publishOutput(sessionId, data);
      },
      onClose: (sessionId, detail = {}) => {
        share.onSessionClosed(sessionId);
        win?.webContents.send('local:closed', { sessionId, ...detail });
      },
      onError: (sessionId, err) =>
        win?.webContents.send('local:error', { sessionId, message: err.message }),
    });
    return { sessionId };
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('local:write', (event, { sessionId, data }) => {
  localTerm.write(sessionId, data);
});

ipcMain.handle('local:resize', (event, { sessionId, cols, rows }) => {
  localTerm.resize(sessionId, cols, rows);
  share.publishSize(sessionId, cols, rows);
});

ipcMain.handle('local:disconnect', (event, sessionId) => {
  localTerm.disconnect(sessionId);
});

ipcMain.handle('local:attach', (event, sessionId) => localTerm.attach(sessionId));

ipcMain.handle('serial:list', async () => {
  try {
    return { ports: await serial.listPorts() };
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('serial:connect', async (event, config) => {
  const win = BrowserWindow.fromWebContents(event.sender);
  try {
    const sessionId = await serial.connect(config, {
      onData: (sessionId, data, seq) => {
        win?.webContents.send('serial:data', { sessionId, data, seq });
        share.publishOutput(sessionId, data);
      },
      onClose: (sessionId, detail = {}) => {
        share.onSessionClosed(sessionId);
        win?.webContents.send('serial:closed', { sessionId, ...detail });
      },
      onError: (sessionId, err) =>
        win?.webContents.send('serial:error', { sessionId, message: err.message }),
    });
    return { sessionId };
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('serial:write', (event, { sessionId, data }) => {
  serial.write(sessionId, data);
});

ipcMain.handle('serial:disconnect', (event, sessionId) => {
  serial.disconnect(sessionId);
});

ipcMain.handle('serial:attach', (event, sessionId) => serial.attach(sessionId));

// --- terminal sharing -------------------------------------------------------

ipcMain.handle('share:start', async (event, { sessionId, kind }) => {
  try {
    return await share.startShare(sessionId, kind);
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('share:stop', (event, sessionId) => share.stopShare(sessionId));
ipcMain.handle('share:list', () => ({ shares: share.listShares(), viewing: share.listViewers() }));
ipcMain.handle('share:grant', (event, { sessionId, memberId }) => {
  share.grantControl(sessionId, memberId);
});
ipcMain.handle('share:revoke', (event, sessionId) => {
  share.revokeControl(sessionId);
});
ipcMain.handle('share:kick', (event, { sessionId, memberId }) => {
  share.kick(sessionId, memberId);
});

// A share link only opens a terminal once the user has said yes to it here.
// A cold-start link is parsed before the renderer listens, so it asks again.
ipcMain.handle('share:checkInvite', () => share.offerPendingJoin());
ipcMain.handle('share:acceptInvite', (event, shareId) => share.acceptInvite(shareId));
ipcMain.handle('share:declineInvite', () => share.declineInvite());
ipcMain.handle('share:leave', (event, shareId) => share.leaveShare(shareId));
ipcMain.handle('share:attach', (event, shareId) => share.viewerAttach(shareId));
ipcMain.handle('share:requestControl', (event, shareId) => {
  share.requestControl(shareId);
});
ipcMain.handle('share:releaseControl', (event, shareId) => {
  share.releaseControl(shareId);
});
ipcMain.handle('share:input', (event, { shareId, data }) => {
  share.sendInput(shareId, data);
});
ipcMain.handle('window:isFullScreen', (event) =>
  BrowserWindow.fromWebContents(event.sender)?.isFullScreen() ?? false
);

ipcMain.handle('window:isMaximized', (event) =>
  BrowserWindow.fromWebContents(event.sender)?.isMaximized() ?? false
);

ipcMain.handle('window:minimize', (event) => {
  BrowserWindow.fromWebContents(event.sender)?.minimize();
});

ipcMain.handle('window:maximizeToggle', (event) => {
  const win = BrowserWindow.fromWebContents(event.sender);
  if (!win) return;
  if (win.isMaximized()) win.unmaximize();
  else win.maximize();
});

ipcMain.handle('window:close', (event) => {
  BrowserWindow.fromWebContents(event.sender)?.close();
});

ipcMain.handle('fs:home', () => ({ path: os.homedir() }));

ipcMain.handle('fs:list', async (event, dirPath) => {
  try {
    const dirents = await fsp.readdir(dirPath, { withFileTypes: true });
    const entries = await Promise.all(
      dirents.map(async (d) => {
        let type = d.isDirectory() ? 'dir' : d.isSymbolicLink() ? 'link' : 'file';
        let size = 0;
        let mtime = 0;
        try {
          const st = await fsp.stat(path.join(dirPath, d.name));
          if (st.isDirectory()) type = 'dir';
          size = st.size;
          mtime = st.mtimeMs;
        } catch {
        }
        return { name: d.name, type, size, mtime };
      })
    );

    entries.sort((a, b) => {
      if ((a.type === 'dir') !== (b.type === 'dir')) return a.type === 'dir' ? -1 : 1;
      return a.name.localeCompare(b.name);
    });

    return { entries };
  } catch (err) {
    return { error: err.message };
  }
});

function assertSafeLocalName(name) {
  if (
    typeof name !== 'string' ||
    name === '' ||
    name === '.' ||
    name === '..' ||
    name.includes('/') ||
    name.includes('\\')
  ) {
    throw new Error('Unsafe file name');
  }
  return name;
}

ipcMain.handle('fs:mkdir', async (event, { dirPath, name }) => {
  try {
    assertSafeLocalName(name);
    await fsp.mkdir(path.join(dirPath, name));
    return {};
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('fs:rename', async (event, { dirPath, oldName, newName }) => {
  try {
    assertSafeLocalName(newName);
    await fsp.rename(path.join(dirPath, oldName), path.join(dirPath, newName));
    return {};
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('fs:delete', async (event, { path: targetPath }) => {
  try {
    await fsp.rm(targetPath, { recursive: true });
    return {};
  } catch (err) {
    return { error: err.message };
  }
});

function runTransfer(win, { sessionId, kind, name, destSessionId }, startFn) {
  const transferId = crypto.randomUUID();
  const send = (payload) =>
    win?.webContents.send('sftp:transfer', {
      sessionId,
      transferId,
      kind,
      name,
      destSessionId,
      ...payload,
    });

  let lastSent = 0;
  const onStep = (transferred, total) => {
    const now = Date.now();
    if (now - lastSent < 100 && transferred < total) return;
    lastSent = now;
    send({ transferred, total });
  };

  send({ transferred: 0, total: 0 });
  startFn(onStep)
    .then(() => {
      send({ done: true });
      const reason = feedbackPrompt.recordSftpTransfer();
      if (reason) win?.webContents.send('feedback:prompt', { reason });
    })
    .catch((err) => send({ error: err.message }));

  return transferId;
}

function joinRemote(dir, name) {
  return ssh.joinRemotePath(dir, name);
}

ipcMain.handle('sftp:home', async (event, sessionId) => {
  try {
    return { path: await ssh.sftpHome(sessionId) };
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('sftp:list', async (event, { sessionId, path: dirPath }) => {
  try {
    return { entries: await ssh.sftpList(sessionId, dirPath) };
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('sftp:download', async (event, { sessionId, remotePath, name }) => {
  const win = BrowserWindow.fromWebContents(event.sender);
  const result = await dialog.showSaveDialog(win, { defaultPath: name });
  if (result.canceled || !result.filePath) return { canceled: true };

  const transferId = runTransfer(win, { sessionId, kind: 'download', name }, (onStep) =>
    ssh.sftpDownload(sessionId, remotePath, result.filePath, onStep)
  );
  return { transferId };
});

ipcMain.handle('sftp:upload', async (event, { sessionId, remoteDir }) => {
  const win = BrowserWindow.fromWebContents(event.sender);
  const result = await dialog.showOpenDialog(win, {
    properties: ['openFile', 'multiSelections'],
  });
  if (result.canceled || result.filePaths.length === 0) return { canceled: true };

  for (const localPath of result.filePaths) {
    const name = path.basename(localPath);
    runTransfer(win, { sessionId, kind: 'upload', name }, (onStep) =>
      ssh.sftpUpload(sessionId, localPath, joinRemote(remoteDir, name), onStep)
    );
  }
  return { started: result.filePaths.length };
});

ipcMain.handle('sftp:downloadTo', async (event, { sessionId, remotePath, localDir, name }) => {
  const win = BrowserWindow.fromWebContents(event.sender);
  ssh.assertSafeSftpName(name);
  const localPath = ssh.resolveLocalChild(localDir, name);
  const isDir = await ssh.sftpIsDir(sessionId, remotePath).catch(() => false);
  const transferId = runTransfer(win, { sessionId, kind: 'download', name }, (onStep) =>
    isDir
      ? ssh.sftpDownloadDir(sessionId, remotePath, localPath, onStep)
      : ssh.sftpDownload(sessionId, remotePath, localPath, onStep)
  );
  return { transferId };
});

ipcMain.handle('sftp:uploadPaths', async (event, { sessionId, remoteDir, localPaths }) => {
  const win = BrowserWindow.fromWebContents(event.sender);
  for (const localPath of localPaths) {
    const name = path.basename(localPath);
    const isDir = await fsp
      .stat(localPath)
      .then((stat) => stat.isDirectory())
      .catch(() => false);
    runTransfer(win, { sessionId, kind: 'upload', name }, (onStep) =>
      isDir
        ? ssh.sftpUploadDir(sessionId, localPath, joinRemote(remoteDir, name), onStep)
        : ssh.sftpUpload(sessionId, localPath, joinRemote(remoteDir, name), onStep)
    );
  }
  return { started: localPaths.length };
});

ipcMain.handle(
  'sftp:transferRemote',
  async (event, { sourceSessionId, sourcePath, destSessionId, destDir, name }) => {
    const win = BrowserWindow.fromWebContents(event.sender);
    ssh.assertSafeSftpName(name);
    const destPath = joinRemote(destDir, name);
    const isDir = await ssh.sftpIsDir(sourceSessionId, sourcePath).catch(() => false);
    const transferId = runTransfer(
      win,
      { sessionId: sourceSessionId, kind: 'remote-transfer', name, destSessionId },
      (onStep) =>
        isDir
          ? ssh.sftpTransferRemoteDir(
              sourceSessionId,
              sourcePath,
              destSessionId,
              destPath,
              onStep
            )
          : ssh.sftpTransferRemote(sourceSessionId, sourcePath, destSessionId, destPath, onStep)
    );
    return { transferId };
  }
);

ipcMain.handle('sftp:mkdir', async (event, { sessionId, dirPath, name }) => {
  try {
    ssh.assertSafeSftpName(name);
    await ssh.sftpMkdir(sessionId, joinRemote(dirPath, name));
    return {};
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('sftp:rename', async (event, { sessionId, dirPath, oldName, newName }) => {
  try {
    ssh.assertSafeSftpName(oldName);
    ssh.assertSafeSftpName(newName);
    await ssh.sftpRename(sessionId, joinRemote(dirPath, oldName), joinRemote(dirPath, newName));
    return {};
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('sftp:delete', async (event, { sessionId, path: remotePath, isDir }) => {
  try {
    await ssh.sftpDelete(sessionId, remotePath, isDir);
    return {};
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('vault:status', () => ({
  exists: vault.exists(),
  unlocked: vault.isUnlocked(),
}));

ipcMain.handle('vault:setup', (event, password) => {
  try {
    vault.setup(password);
    sync.onVaultUnlocked();
    share.onVaultUnlocked();
    updater.init();
    return { ok: true };
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('vault:unlock', (event, password) => {
  try {
    vault.unlock(password);
    sync.onVaultUnlocked();
    share.onVaultUnlocked();
    updater.init();
    return { ok: true };
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('vault:lock', () => {
  sync.onVaultLocked();
  // Locking up means locking others out too: a share outlives the tab it came
  // from otherwise, streaming to people the user just walked away from.
  share.onVaultLocked();
  vault.lock();
  return { ok: true };
});

ipcMain.handle('vault:changePassword', async (event, currentPassword, newPassword) => {
  try {
    await sync.changeMasterPassword(currentPassword, newPassword);
    return { ok: true };
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('account:status', () => {
  try {
    return sync.status();
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('account:signIn', () => {
  try {
    sync.startSignIn();
    return { ok: true };
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('account:completeCrypto', async (event, password) => {
  try {
    await sync.completeCryptoWithPassword(password);
    return { ok: true };
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('account:signOut', async () => {
  try {
    await sync.signOut();
    return { ok: true };
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('account:syncNow', async () => {
  try {
    return await sync.syncNow();
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('account:setUrls', (event, urls) => {
  try {
    sync.setUrls(urls || {});
    return sync.status();
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('hosts:list', () => {
  try {
    return { hosts: vault.listHosts() };
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('hosts:save', (event, host) => {
  try {
    const hosts = vault.saveHost(host);
    sync.scheduleSync();
    return { hosts };
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('hosts:duplicate', (event, id) => {
  try {
    const hosts = vault.duplicateHost(id);
    sync.scheduleSync();
    return { hosts };
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('hosts:delete', (event, id) => {
  try {
    const hosts = vault.deleteHost(id);
    sync.scheduleSync();
    return { hosts };
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('knownHosts:list', () => {
  try {
    return { knownHosts: vault.listKnownHosts() };
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('knownHosts:delete', (event, { host, port }) => {
  try {
    return { knownHosts: vault.deleteKnownHost(host, port) };
  } catch (err) {
    return { error: err.message };
  }
});

for (const [channel, action] of [
  ['snippets:list', () => ({ snippets: vault.listSnippets() })],
  ['snippets:save', (value) => ({ snippets: vault.saveSnippet(value) })],
  ['snippets:delete', (id) => ({ snippets: vault.deleteSnippet(id) })],
  ['history:list', () => ({ history: vault.listSessionHistory() })],
  ['history:delete', (id) => ({ history: vault.deleteSessionHistory(id) })],
]) {
  ipcMain.handle(channel, (event, value) => {
    try {
      const result = action(value);
      if (!channel.endsWith(':list')) sync.scheduleSync();
      return result;
    } catch (err) { return { error: err.message }; }
  });
}

const KEY_TYPES = {
  ed25519: [],
  ecdsa: [256, 384, 521],
  rsa: [2048, 3072, 4096],
};

ipcMain.handle('keys:generate', async (event, { name, type, bits }) => {
  try {
    const trimmed = String(name || '').trim();
    if (!trimmed) throw new Error('Key name is required');
    if (!(type in KEY_TYPES)) throw new Error(`Unsupported key type: ${type}`);

    const opts = { comment: trimmed.replace(/[^\w.@-]/g, '_') };
    if (KEY_TYPES[type].length > 0) {
      const size = Number(bits);
      if (!KEY_TYPES[type].includes(size)) {
        throw new Error(`Unsupported ${type} key size: ${bits}`);
      }
      opts.bits = size;
    }

    const pair = await new Promise((resolve, reject) => {
      sshUtils.generateKeyPair(type, opts, (err, keys) => (err ? reject(err) : resolve(keys)));
    });

    const parsed = sshUtils.parseKey(pair.private);

    const keys = vault.saveKey({
      name: trimmed,
      type,
      bits: opts.bits,
      private: pair.private,
      public: pair.public.trim(),
      fingerprint: keyFingerprint(parsed),
    });
    sync.scheduleSync();
    return { keys };
  } catch (err) {
    return { error: err.message };
  }
});

function keyFingerprint(parsed) {
  return (
    'SHA256:' +
    crypto.createHash('sha256').update(parsed.getPublicSSH()).digest('base64').replace(/=+$/, '')
  );
}

ipcMain.handle('keys:import', (event, { name, privateKey, publicKey, passphrase }) => {
  try {
    const trimmedName = String(name || '').trim();
    if (!trimmedName) throw new Error('Key name is required');

    const material = String(privateKey || '').trim();
    if (!material) throw new Error('Paste the private key');

    let parsed = sshUtils.parseKey(material, passphrase || undefined);
    if (Array.isArray(parsed)) parsed = parsed[0];
    if (parsed instanceof Error) {
      throw new Error(`Could not read key: ${parsed.message}`);
    }
    if (!parsed.isPrivateKey()) {
      throw new Error('This looks like a public key — paste the private key');
    }

    let pastedPublicLine;
    if (String(publicKey || '').trim()) {
      const normalized = String(publicKey).trim().split(/\s+/).join(' ');
      let pastedParsed = sshUtils.parseKey(normalized);
      if (Array.isArray(pastedParsed)) pastedParsed = pastedParsed[0];
      if (pastedParsed instanceof Error) {
        throw new Error(`Could not read public key: ${pastedParsed.message}`);
      }
      if (!pastedParsed.getPublicSSH().equals(parsed.getPublicSSH())) {
        throw new Error('The public key does not match the private key');
      }
      pastedPublicLine = normalized;
    }

    let type = parsed.type;
    let bits;
    if (type === 'ssh-ed25519') type = 'ed25519';
    else if (type === 'ssh-rsa') type = 'rsa';
    else if (type.startsWith('ecdsa-sha2-nistp')) {
      bits = Number(type.slice('ecdsa-sha2-nistp'.length)) || undefined;
      type = 'ecdsa';
    }

    const comment = trimmedName.replace(/[^\w.@-]/g, '_');
    const publicLine =
      pastedPublicLine ?? `${parsed.type} ${parsed.getPublicSSH().toString('base64')} ${comment}`;

    const keys = vault.saveKey({
      name: trimmedName,
      type,
      bits,
      private: material,
      public: publicLine,
      passphrase: passphrase || undefined,
      fingerprint: keyFingerprint(parsed),
    });
    sync.scheduleSync();
    return { keys };
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('keys:list', () => {
  try {
    return { keys: vault.listKeys() };
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('keys:delete', (event, id) => {
  try {
    const keys = vault.deleteKey(id);
    sync.scheduleSync();
    return { keys };
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('keys:setColor', (event, { id, color }) => {
  try {
    const keys = vault.setKeyColor(id, color);
    sync.scheduleSync();
    return { keys };
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('keys:reveal', (event, id) => {
  try {
    const key = vault.getKeySecret(id);
    if (!key) return { error: 'Key not found' };
    return { private: key.private, hasPassphrase: Boolean(key.passphrase) };
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('termius:preview', async () => {
  try {
    const { previewTermiusImport } = require('./termiusImport');
    return await previewTermiusImport();
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('dialog:selectPrivateKey', async (event) => {
  const win = BrowserWindow.fromWebContents(event.sender);
  const result = await dialog.showOpenDialog(win, { properties: ['openFile'] });
  if (result.canceled || result.filePaths.length === 0) return { canceled: true };
  return { path: result.filePaths[0] };
});

ipcMain.handle('dialog:selectFolder', async (event) => {
  const win = BrowserWindow.fromWebContents(event.sender);
  const result = await dialog.showOpenDialog(win, { properties: ['openDirectory'] });
  if (result.canceled || result.filePaths.length === 0) return { canceled: true };
  return { path: result.filePaths[0] };
});

const MAX_CUSTOM_CSS_BYTES = 512 * 1024;

ipcMain.handle('theme:openCssFile', async (event) => {
  const win = BrowserWindow.fromWebContents(event.sender);
  const result = await dialog.showOpenDialog(win, {
    properties: ['openFile'],
    filters: [{ name: 'CSS', extensions: ['css'] }],
  });
  if (result.canceled || result.filePaths.length === 0) return { canceled: true };
  try {
    const filePath = result.filePaths[0];
    const stat = await fsp.stat(filePath);
    if (stat.size > MAX_CUSTOM_CSS_BYTES) throw new Error('CSS file too large (max 512 KB)');
    return { css: await fsp.readFile(filePath, 'utf8'), name: path.basename(filePath) };
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('theme:saveCssTemplate', async (event, contents) => {
  const win = BrowserWindow.fromWebContents(event.sender);
  const result = await dialog.showSaveDialog(win, {
    defaultPath: 'sshclient-theme.css',
    filters: [{ name: 'CSS', extensions: ['css'] }],
  });
  if (result.canceled || !result.filePath) return { canceled: true };
  try {
    await fsp.writeFile(result.filePath, String(contents), 'utf8');
    return { saved: true };
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle(
  'feedback:submit',
  async (event, { message, category, contactEmail, includeDiagnostics } = {}) => {
    const trimmed = String(message ?? '').trim();
    if (!trimmed) return { error: 'Feedback message is empty' };
    if (trimmed.length > FEEDBACK_MAX_LEN) {
      return { error: `Feedback is too long (${FEEDBACK_MAX_LEN} characters max)` };
    }

    const payload = {
      message: trimmed,
      category: FEEDBACK_CATEGORIES.includes(category) ? category : 'other',
      contactEmail: contactEmail ? String(contactEmail).trim().slice(0, 320) : undefined,
      includeDiagnostics: Boolean(includeDiagnostics),
      diagnostics: includeDiagnostics
        ? {
            appVersion: app.getVersion(),
            platform: process.platform,
            osVersion: os.release(),
            arch: process.arch,
            electronVersion: process.versions.electron,
            chromeVersion: process.versions.chrome,
            nodeVersion: process.versions.node,
            locale: app.getLocale(),
            packaged: app.isPackaged,
          }
        : undefined,
    };

    try {
      const res = await fetch(FEEDBACK_URL, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(payload),
        signal: AbortSignal.timeout(15000),
      });
      const json = await res.json().catch(() => ({}));
      if (!res.ok) {
        return { error: json.error || `Feedback server error (${res.status})` };
      }
      return { ok: true };
    } catch (err) {
      return { error: err.message };
    }
  }
);

ipcMain.handle('feedback:optOut', () => {
  feedbackPrompt.optOut();
});

ipcMain.handle('update:check', async () => {
  try {
    return await updater.check();
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('update:install', async () => {
  try {
    return await updater.install();
  } catch (err) {
    return { error: err.message };
  }
});

ipcMain.handle('update:openReleasePage', () => updater.openReleasePage());

// The About panel and any bug report the user files both want the exact build
// they are running, not just the app version.
ipcMain.handle('app:info', () => ({
  version: app.getVersion(),
  platform: process.platform,
  arch: process.arch,
  electron: process.versions.electron,
  node: process.versions.node,
  chrome: process.versions.chrome,
  packaged: app.isPackaged,
}));

function buildMenu() {
  if (process.platform === 'darwin') {
    Menu.setApplicationMenu(
      Menu.buildFromTemplate([{ role: 'appMenu' }, { role: 'editMenu' }])
    );
  } else {
    Menu.setApplicationMenu(null);
  }
}

app.whenReady().then(() => {
  buildMenu();

  // Ask macOS about the local network now, while nobody is waiting on a
  // connection. Left until the first LAN host is clicked, a refusal arrives as
  // an unexplained EHOSTUNREACH with no prompt to answer; asked here, the
  // system shows its dialog against an app that has only just opened.
  localNetwork.probeLocalNetwork().then(({ status, code }) => {
    if (status === 'denied') {
      console.warn(`Local network access appears blocked (${code}).`);
    }
  });

  if (process.platform === 'darwin') {
    app.dock.setIcon(path.join(__dirname, '..', '..', 'src', 'renderer', 'assets', 'icon.png'));
  }

  // Register sshclient:// so the browser can hand sign-in back to the app.
  // In dev (`electron .`) the executable path + entry point must be explicit.
  if (process.defaultApp) {
    if (process.argv.length >= 2) {
      app.setAsDefaultProtocolClient('sshclient', process.execPath, [path.resolve(process.argv[1])]);
    }
  } else {
    app.setAsDefaultProtocolClient('sshclient');
  }

  const broadcast = (channel, payload) => {
    for (const win of BrowserWindow.getAllWindows()) {
      win.webContents.send(channel, payload);
    }
  };

  sync.setNotifier((channel, payload) => {
    broadcast(channel, payload);
    // A share link that arrived before the app was signed in waits for this.
    if (channel === 'account:changed') share.onAccountChanged();
  });
  share.setNotifier(broadcast);

  vault.init(app.getPath('userData'));
  feedbackPrompt.init(app.getPath('userData'));
  createWindow();

  // Give the window a few seconds to settle before possibly popping a
  // feedback toast on top of it — never on the very first paint.
  setTimeout(() => {
    const reason = feedbackPrompt.checkStartupTriggers(app.getVersion());
    if (!reason) return;
    const win = BrowserWindow.getAllWindows()[0];
    win?.webContents.send('feedback:prompt', { reason });
  }, 5000);

  // Cold-start deep link (Win/Linux pass it in argv).
  const deepLink = process.argv.find((arg) => arg.startsWith('sshclient://'));
  if (deepLink) routeDeepLink(deepLink);
  app.on('activate', () => {
    if (BrowserWindow.getAllWindows().length === 0) {
      createWindow();
    }
  });
});

app.on('window-all-closed', () => {
  if (process.platform !== 'darwin') {
    app.quit();
  }
});

app.on('before-quit', () => {
  settleAllPrompts();
  share.shutdown('quit');
  vault.shutdown();
});
