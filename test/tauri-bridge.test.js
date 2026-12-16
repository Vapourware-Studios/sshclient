const assert = require('node:assert/strict');
const test = require('node:test');
const fs = require('node:fs');
const path = require('node:path');

const load = () => import('../src/renderer/lib/tauri-bridge.mjs');

const PRELOAD = fs.readFileSync(path.join(__dirname, '..', 'src', 'preload', 'preload.js'), 'utf8');

// Every `name: (a, b) => ipcRenderer.invoke('channel', ...)` in the preload.
function preloadCommands() {
  const pattern = /(\w+):\s*\(([^)]*)\)\s*=>\s*ipcRenderer\.invoke\('([^']+)'/g;
  return [...PRELOAD.matchAll(pattern)].map(([, method, params, channel]) => [
    method,
    channel,
    params.split(',').map((p) => p.trim()).filter(Boolean),
  ]);
}

// Every `name: (callback) => subscribe('channel', callback)` in the preload.
function preloadEvents() {
  const pattern = /(\w+):\s*\(callback\)\s*=>\s*subscribe\('([^']+)'/g;
  return [...PRELOAD.matchAll(pattern)].map(([, method, channel]) => [method, channel]);
}

function fakeTauri() {
  const calls = [];
  const listeners = new Map();
  let unlistened = 0;
  return {
    calls,
    listeners,
    unlistenedCount: () => unlistened,
    invoke: async (command, args) => {
      calls.push([command, args]);
      return { command };
    },
    listen: async (event, handler) => {
      listeners.set(event, handler);
      return () => {
        unlistened += 1;
        listeners.delete(event);
      };
    },
  };
}

test('the bridge covers every command the Electron preload exposes, with the same arguments', async () => {
  const { COMMANDS } = await load();
  const sort = (rows) => [...rows].sort(([a], [b]) => a.localeCompare(b));
  assert.deepEqual(sort(COMMANDS), sort(preloadCommands()));
});

test('the bridge covers every event the Electron preload exposes', async () => {
  const { EVENTS } = await load();
  const sort = (rows) => [...rows].sort(([a], [b]) => a.localeCompare(b));
  assert.deepEqual(sort(EVENTS), sort(preloadEvents()));
});

test('channels map to snake_case Rust command names', async () => {
  const { commandName } = await load();
  assert.equal(commandName('ping'), 'ping');
  assert.equal(commandName('ssh:connect'), 'ssh_connect');
  assert.equal(commandName('sftp:transferRemote'), 'sftp_transfer_remote');
  assert.equal(commandName('knownHosts:list'), 'known_hosts_list');
  assert.equal(commandName('window:isFullScreen'), 'window_is_full_screen');
  assert.equal(commandName('dialog:selectPrivateKey'), 'dialog_select_private_key');
});

test('every command name is unique and a valid Rust identifier', async () => {
  const { COMMANDS, commandName } = await load();
  const names = COMMANDS.map(([, channel]) => commandName(channel));
  assert.equal(new Set(names).size, names.length);
  for (const name of names) assert.match(name, /^[a-z][a-z0-9_]*$/, name);
});

test('methods pass their positional arguments to invoke by name', async () => {
  const { createApi } = await load();
  const tauri = fakeTauri();
  const api = createApi(tauri);

  await api.sshResize('s1', 120, 40);
  await api.sftpTransferRemote('a', '/x', 'b', '/y', 'file.txt');
  await api.vaultLock();

  assert.deepEqual(tauri.calls, [
    ['ssh_resize', { sessionId: 's1', cols: 120, rows: 40 }],
    [
      'sftp_transfer_remote',
      { sourceSessionId: 'a', sourcePath: '/x', destSessionId: 'b', destDir: '/y', name: 'file.txt' },
    ],
    ['vault_lock', {}],
  ]);
});

test('a rejected command surfaces as an Error with the backend message', async () => {
  const { createApi } = await load();
  const api = createApi({
    invoke: async () => Promise.reject('SSH session not found'),
    listen: async () => () => {},
  });
  await assert.rejects(api.sshWrite('gone', 'x'), (err) => {
    assert.ok(err instanceof Error);
    assert.equal(err.message, 'SSH session not found');
    return true;
  });
});

test('toError keeps structured rejections readable', async () => {
  const { toError } = await load();
  const original = new Error('boom');
  assert.equal(toError(original), original);
  assert.equal(toError({ message: 'bad key', code: 'E' }).message, 'bad key');
  assert.equal(toError({ message: 'bad key', code: 'E' }).code, 'E');
  assert.equal(toError(42).message, '42');
});

test('event callbacks receive the payload, like ipcRenderer.on did', async () => {
  const { createApi } = await load();
  const tauri = fakeTauri();
  const api = createApi(tauri);
  const seen = [];

  api.onSshData((payload) => seen.push(payload));
  await Promise.resolve();
  tauri.listeners.get('ssh:data')({ event: 'ssh:data', payload: { sessionId: 's1', data: 'hi' } });

  assert.deepEqual(seen, [{ sessionId: 's1', data: 'hi' }]);
});

test('unsubscribing before listen resolves still detaches the listener', async () => {
  const { createApi } = await load();
  const tauri = fakeTauri();
  const api = createApi(tauri);

  const unsubscribe = api.onSshClosed(() => {});
  unsubscribe();
  await new Promise((resolve) => setImmediate(resolve));

  assert.equal(tauri.unlistenedCount(), 1);
  assert.equal(tauri.listeners.has('ssh:closed'), false);
});

test('unsubscribing after listen resolves detaches once', async () => {
  const { createApi } = await load();
  const tauri = fakeTauri();
  const api = createApi(tauri);

  const unsubscribe = api.onHostsChanged(() => {});
  await new Promise((resolve) => setImmediate(resolve));
  unsubscribe();
  unsubscribe();

  assert.equal(tauri.unlistenedCount(), 1);
});

test('platform facts come from the injected env, and the object is frozen', async () => {
  const { createApi } = await load();
  const tauri = fakeTauri();
  const api = createApi({ ...tauri, env: { platform: 'darwin', osVersion: '26.1' } });

  assert.equal(api.platform, 'darwin');
  assert.equal(api.osVersion, '26.1');
  assert.equal(api.pathForFile({}), '');
  assert.ok(Object.isFrozen(api));
  assert.equal(createApi(tauri).platform, 'unknown');
});

const fileDrag = { dataTransfer: { types: ['Files'] } };
const settle = () => new Promise((resolve) => setImmediate(resolve));

test('dropped files are matched to the dragged paths by name', async () => {
  const { createDropTracker, createApi } = await load();
  const drops = createDropTracker(async () => ['/tmp/demo/a.txt', 'C:\\demo\\b.txt']);
  const api = createApi({ ...fakeTauri(), drops });

  drops.onDragEnter(fileDrag);
  await settle();

  assert.equal(api.pathForFile({ name: 'b.txt' }), 'C:\\demo\\b.txt');
  assert.equal(api.pathForFile({ name: 'a.txt' }), '/tmp/demo/a.txt');
  assert.equal(api.pathForFile({ name: 'missing.txt' }), '');
});

test('two dropped files with the same name get different paths', async () => {
  const { createDropTracker } = await load();
  const drops = createDropTracker(async () => ['/one/same.txt', '/two/same.txt']);
  drops.onDragEnter(fileDrag);
  await settle();
  assert.equal(drops.pathForFile({ name: 'same.txt' }), '/one/same.txt');
  assert.equal(drops.pathForFile({ name: 'same.txt' }), '/two/same.txt');
  assert.equal(drops.pathForFile({ name: 'same.txt' }), '');
});

test('drags that carry no files do not ask for paths, and failures clear them', async () => {
  const { createDropTracker } = await load();
  let asked = 0;
  let fail = false;
  const drops = createDropTracker(async () => {
    asked += 1;
    if (fail) throw new Error('no pasteboard');
    return ['/tmp/x.txt'];
  });
  drops.onDragEnter({ dataTransfer: { types: ['text/plain'] } });
  drops.onDragEnter(fileDrag);
  await settle();
  assert.equal(asked, 1);
  fail = true;
  drops.onDragEnter(fileDrag);
  await settle();
  assert.equal(drops.pathForFile({ name: 'x.txt' }), '');
});
