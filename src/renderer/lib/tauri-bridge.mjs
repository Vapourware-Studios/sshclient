// `window.api` for the Tauri build. The renderer was written against the
// Electron preload (src/preload/preload.js); this rebuilds the same object on
// top of Tauri's `invoke` and `listen` so no component has to change.
//
// Each Electron channel becomes a Rust command named in snake case
// (`sftp:transferRemote` -> `sftp_transfer_remote`) that takes the method's
// arguments by name. Events keep their Electron channel names.

// [method, channel, argument names]
export const COMMANDS = Object.freeze([
  ['ping', 'ping', ['message']],

  ['sshConnect', 'ssh:connect', ['config']],
  ['sshWrite', 'ssh:write', ['sessionId', 'data']],
  ['sshResize', 'ssh:resize', ['sessionId', 'cols', 'rows']],
  ['sshDisconnect', 'ssh:disconnect', ['sessionId']],
  ['sshAttach', 'ssh:attach', ['sessionId']],
  ['sshForwardStart', 'ssh:forwardStart', ['sessionId', 'spec']],
  ['sshForwardStop', 'ssh:forwardStop', ['sessionId', 'forwardId']],
  ['sshHostKeyResponse', 'ssh:hostKeyResponse', ['sessionId', 'trust']],
  ['sshPasswordResponse', 'ssh:passwordResponse', ['sessionId', 'password']],

  ['sftpHome', 'sftp:home', ['sessionId']],
  ['sftpList', 'sftp:list', ['sessionId', 'path']],
  ['sftpDownload', 'sftp:download', ['sessionId', 'remotePath', 'name']],
  ['sftpUpload', 'sftp:upload', ['sessionId', 'remoteDir']],
  ['sftpUploadPaths', 'sftp:uploadPaths', ['sessionId', 'remoteDir', 'localPaths']],
  ['sftpDownloadTo', 'sftp:downloadTo', ['sessionId', 'remotePath', 'localDir', 'name']],
  [
    'sftpTransferRemote',
    'sftp:transferRemote',
    ['sourceSessionId', 'sourcePath', 'destSessionId', 'destDir', 'name'],
  ],
  ['sftpMkdir', 'sftp:mkdir', ['sessionId', 'dirPath', 'name']],
  ['sftpRename', 'sftp:rename', ['sessionId', 'dirPath', 'oldName', 'newName']],
  ['sftpDelete', 'sftp:delete', ['sessionId', 'path', 'isDir']],

  ['localConnect', 'local:connect', ['config']],
  ['localWrite', 'local:write', ['sessionId', 'data']],
  ['localResize', 'local:resize', ['sessionId', 'cols', 'rows']],
  ['localDisconnect', 'local:disconnect', ['sessionId']],
  ['localAttach', 'local:attach', ['sessionId']],

  ['updateCheck', 'update:check', []],
  ['updateInstall', 'update:install', []],
  ['updateOpenReleasePage', 'update:openReleasePage', []],
  ['appInfo', 'app:info', []],

  ['serialList', 'serial:list', []],
  ['serialConnect', 'serial:connect', ['config']],
  ['serialWrite', 'serial:write', ['sessionId', 'data']],
  ['serialDisconnect', 'serial:disconnect', ['sessionId']],
  ['serialAttach', 'serial:attach', ['sessionId']],

  ['shareStart', 'share:start', ['sessionId', 'kind']],
  ['shareStop', 'share:stop', ['sessionId']],
  ['shareList', 'share:list', []],
  ['shareGrant', 'share:grant', ['sessionId', 'memberId']],
  ['shareRevoke', 'share:revoke', ['sessionId']],
  ['shareKick', 'share:kick', ['sessionId', 'memberId']],
  ['shareCheckInvite', 'share:checkInvite', []],
  ['shareAcceptInvite', 'share:acceptInvite', ['shareId']],
  ['shareDeclineInvite', 'share:declineInvite', []],
  ['shareLeave', 'share:leave', ['shareId']],
  ['shareAttach', 'share:attach', ['shareId']],
  ['shareRequestControl', 'share:requestControl', ['shareId']],
  ['shareReleaseControl', 'share:releaseControl', ['shareId']],
  ['shareInput', 'share:input', ['shareId', 'data']],

  ['fsHome', 'fs:home', []],
  ['fsList', 'fs:list', ['path']],
  ['fsMkdir', 'fs:mkdir', ['dirPath', 'name']],
  ['fsRename', 'fs:rename', ['dirPath', 'oldName', 'newName']],
  ['fsDelete', 'fs:delete', ['path']],

  ['vaultStatus', 'vault:status', []],
  ['vaultSetup', 'vault:setup', ['masterPassword']],
  ['vaultUnlock', 'vault:unlock', ['masterPassword']],
  ['vaultLock', 'vault:lock', []],
  ['vaultChangePassword', 'vault:changePassword', ['currentPassword', 'newPassword']],

  ['accountStatus', 'account:status', []],
  ['accountSignIn', 'account:signIn', []],
  ['accountCompleteCrypto', 'account:completeCrypto', ['password']],
  ['accountSignOut', 'account:signOut', []],
  ['accountSyncNow', 'account:syncNow', []],
  ['accountSetUrls', 'account:setUrls', ['urls']],

  ['hostsList', 'hosts:list', []],
  ['hostsSave', 'hosts:save', ['host']],
  ['hostsDuplicate', 'hosts:duplicate', ['id']],
  ['hostsDelete', 'hosts:delete', ['id']],

  ['knownHostsList', 'knownHosts:list', []],
  ['knownHostsDelete', 'knownHosts:delete', ['host', 'port']],

  ['snippetsList', 'snippets:list', []],
  ['snippetsSave', 'snippets:save', ['snippet']],
  ['snippetsDelete', 'snippets:delete', ['id']],
  ['historyList', 'history:list', []],
  ['historyDelete', 'history:delete', ['id']],

  ['keysList', 'keys:list', []],
  ['keysGenerate', 'keys:generate', ['spec']],
  ['keysImport', 'keys:import', ['spec']],
  ['keysDelete', 'keys:delete', ['id']],
  ['keysReveal', 'keys:reveal', ['id']],
  ['keysSetColor', 'keys:setColor', ['id', 'color']],

  ['termiusPreviewImport', 'termius:preview', []],

  ['selectPrivateKey', 'dialog:selectPrivateKey', []],
  ['selectFolder', 'dialog:selectFolder', []],

  ['themeOpenCssFile', 'theme:openCssFile', []],
  ['themeSaveCssTemplate', 'theme:saveCssTemplate', ['contents']],

  ['feedbackSubmit', 'feedback:submit', ['payload']],
  ['feedbackOptOut', 'feedback:optOut', []],

  ['windowIsFullScreen', 'window:isFullScreen', []],
  ['windowIsMaximized', 'window:isMaximized', []],
  ['windowMinimize', 'window:minimize', []],
  ['windowMaximizeToggle', 'window:maximizeToggle', []],
  ['windowClose', 'window:close', []],
]);

// [method, event]
export const EVENTS = Object.freeze([
  ['onSshProgress', 'ssh:progress'],
  ['onSshReady', 'ssh:ready'],
  ['onSshData', 'ssh:data'],
  ['onSshClosed', 'ssh:closed'],
  ['onSshError', 'ssh:error'],
  ['onSshLog', 'ssh:log'],
  ['onSshHostKey', 'ssh:hostkey'],
  ['onSshPassword', 'ssh:password'],
  ['onSftpTransfer', 'sftp:transfer'],
  ['onLocalData', 'local:data'],
  ['onLocalClosed', 'local:closed'],
  ['onLocalError', 'local:error'],
  ['onUpdateStart', 'update:start'],
  ['onUpdateStatus', 'update:status'],
  ['onSerialData', 'serial:data'],
  ['onSerialClosed', 'serial:closed'],
  ['onSerialError', 'serial:error'],
  ['onShareOwner', 'share:owner'],
  ['onShareViewer', 'share:viewer'],
  ['onShareInvite', 'share:invite'],
  ['onShareEvent', 'share:event'],
  ['onShareData', 'share:data'],
  ['onShareSize', 'share:size'],
  ['onShareClosed', 'share:closed'],
  ['onAccountChanged', 'account:changed'],
  ['onKeysChanged', 'keys:changed'],
  ['onSyncApplied', 'sync:applied'],
  ['onHostsChanged', 'hosts:changed'],
  ['onFeedbackPrompt', 'feedback:prompt'],
  ['onFullScreenChange', 'window:fullscreen'],
  ['onMaximizedChange', 'window:maximized'],
]);

/**
 * `sftp:transferRemote` -> `sftp_transfer_remote`.
 * @param {string} channel
 * @returns {string}
 */
export function commandName(channel) {
  return channel
    .replace(':', '_')
    .replace(/[A-Z]/g, (letter) => `_${letter.toLowerCase()}`);
}

/**
 * Electron rejected with an Error; Tauri rejects with whatever the command
 * returned, usually a string. Components read `err.message`, so make it one.
 * @param {unknown} reason
 * @returns {Error}
 */
export function toError(reason) {
  if (reason instanceof Error) return reason;
  if (typeof reason === 'string') return new Error(reason);
  if (reason && typeof reason === 'object' && typeof reason.message === 'string') {
    return Object.assign(new Error(reason.message), reason);
  }
  return new Error(String(reason));
}

function namedArgs(names, values) {
  return Object.fromEntries(names.map((name, index) => [name, values[index]]));
}

/**
 * Electron's `ipcRenderer.on` registers at once and the preload returned a
 * plain unsubscribe function. Tauri's `listen` registers asynchronously, so
 * the returned function also covers an unsubscribe that comes first.
 */
function subscribe(listen, event, callback) {
  let unlisten = null;
  let cancelled = false;
  listen(event, (message) => callback(message.payload)).then(
    (stop) => {
      if (cancelled) stop();
      else unlisten = stop;
    },
    (reason) => console.error(`[tauri-bridge] could not listen to ${event}:`, reason)
  );
  return () => {
    cancelled = true;
    unlisten?.();
    unlisten = null;
  };
}

function baseName(filePath) {
  return filePath.split(/[\\/]/).pop();
}

/**
 * Electron's `webUtils.getPathForFile` read a dropped File's path off the
 * file itself; a webview's File has no path. The Tauri build reads the
 * paths of the drag in progress from the system when it enters the window,
 * and matches each dropped File to one by name.
 * @param {() => Promise<string[]>} fetchPaths
 */
export function createDropTracker(fetchPaths) {
  let paths = [];
  let used = new Set();
  return {
    onDragEnter(event) {
      if (!Array.from(event?.dataTransfer?.types ?? []).includes('Files')) return;
      fetchPaths().then(
        (found) => {
          paths = Array.isArray(found) ? found : [];
          used = new Set();
        },
        () => {
          paths = [];
          used = new Set();
        }
      );
    },
    pathForFile(file) {
      const index = paths.findIndex((p, i) => !used.has(i) && baseName(p) === file?.name);
      if (index === -1) return '';
      used.add(index);
      return paths[index];
    },
  };
}

/**
 * Builds the `window.api` object.
 * @param {object} deps
 * @param {(cmd: string, args?: object) => Promise<unknown>} deps.invoke
 * @param {(event: string, handler: (message: {payload: unknown}) => void) => Promise<() => void>} deps.listen
 * @param {{platform?: string, osVersion?: string}} [deps.env]
 * @param {{pathForFile: (file: File) => string}} [deps.drops]
 */
export function createApi({ invoke, listen, env = {}, drops }) {
  const api = {
    platform: env.platform ?? 'unknown',
    osVersion: env.osVersion ?? '',
    pathForFile: (file) => drops?.pathForFile(file) ?? '',
  };
  for (const [method, channel, argNames] of COMMANDS) {
    const command = commandName(channel);
    api[method] = (...values) =>
      invoke(command, namedArgs(argNames, values)).catch((reason) => {
        throw toError(reason);
      });
  }
  for (const [method, event] of EVENTS) {
    api[method] = (callback) => subscribe(listen, event, callback);
  }
  return Object.freeze(api);
}
