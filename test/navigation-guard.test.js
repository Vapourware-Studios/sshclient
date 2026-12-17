const assert = require('node:assert/strict');
const test = require('node:test');
const { EventEmitter } = require('node:events');
const path = require('node:path');
const { pathToFileURL } = require('node:url');
const { isAppUrl, lockToApp } = require('../src/main/navigationGuard');

const ENTRY_FILE = path.join(path.sep, 'opt', 'ssh client', 'dist', 'renderer', 'index.html');
const PACKAGED_URL = pathToFileURL(ENTRY_FILE).href;
const DEV_URL = 'http://localhost:5173';

function fakeWebContents(currentUrl = PACKAGED_URL) {
  const webContents = new EventEmitter();
  webContents.getURL = () => currentUrl;
  webContents.setWindowOpenHandler = (handler) => {
    webContents.windowOpenHandler = handler;
  };
  webContents.session = {
    setPermissionRequestHandler: (handler) => {
      webContents.permissionHandler = handler;
    },
  };
  return webContents;
}

function navigate(webContents, url) {
  const event = { url, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } };
  webContents.emit('will-navigate', event, url);
  return event.defaultPrevented;
}

function requestPermission(webContents, permission, requestingUrl) {
  let granted;
  webContents.permissionHandler(webContents, permission, (answer) => { granted = answer; }, { requestingUrl });
  return granted;
}

test('isAppUrl accepts the packaged renderer entry, with or without a hash', () => {
  assert.equal(isAppUrl(PACKAGED_URL, PACKAGED_URL), true);
  assert.equal(isAppUrl(`${PACKAGED_URL}#/hosts`, PACKAGED_URL), true);
});

test('isAppUrl rejects any other local file, such as a dropped HTML page', () => {
  const dropped = pathToFileURL(path.join(path.sep, 'tmp', 'evil.html')).href;
  assert.equal(isAppUrl(dropped, PACKAGED_URL), false);
});

test('isAppUrl rejects remote pages when the app is packaged', () => {
  assert.equal(isAppUrl('https://example.com/', PACKAGED_URL), false);
  assert.equal(isAppUrl(DEV_URL, PACKAGED_URL), false);
});

test('isAppUrl accepts only the dev server origin in dev mode', () => {
  assert.equal(isAppUrl(`${DEV_URL}/src/main.jsx`, DEV_URL), true);
  assert.equal(isAppUrl('http://localhost:5174/', DEV_URL), false);
  assert.equal(isAppUrl('http://example.com:5173/', DEV_URL), false);
  assert.equal(isAppUrl(PACKAGED_URL, DEV_URL), false);
});

test('isAppUrl rejects malformed URLs instead of throwing', () => {
  assert.equal(isAppUrl('not a url', PACKAGED_URL), false);
  assert.equal(isAppUrl(undefined, PACKAGED_URL), false);
});

test('lockToApp blocks navigation away from the app but allows reloading it', () => {
  const webContents = fakeWebContents();
  lockToApp(webContents, PACKAGED_URL);

  assert.equal(navigate(webContents, 'https://example.com/'), true);
  assert.equal(navigate(webContents, pathToFileURL(path.join(path.sep, 'tmp', 'evil.html')).href), true);
  assert.equal(navigate(webContents, PACKAGED_URL), false);
});

test('lockToApp denies every new window', () => {
  const webContents = fakeWebContents();
  lockToApp(webContents, PACKAGED_URL);

  assert.deepEqual(webContents.windowOpenHandler({ url: 'https://example.com/' }), { action: 'deny' });
  assert.deepEqual(webContents.windowOpenHandler({ url: PACKAGED_URL }), { action: 'deny' });
});

test('lockToApp refuses to attach webviews', () => {
  const webContents = fakeWebContents();
  lockToApp(webContents, PACKAGED_URL);
  const event = { defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } };

  webContents.emit('will-attach-webview', event, {}, {});

  assert.equal(event.defaultPrevented, true);
});

test('lockToApp grants only clipboard permissions, and only to the app itself', () => {
  const webContents = fakeWebContents();
  lockToApp(webContents, PACKAGED_URL);

  assert.equal(requestPermission(webContents, 'clipboard-read', PACKAGED_URL), true);
  assert.equal(requestPermission(webContents, 'clipboard-sanitized-write', PACKAGED_URL), true);
  assert.equal(requestPermission(webContents, 'media', PACKAGED_URL), false);
  assert.equal(requestPermission(webContents, 'notifications', PACKAGED_URL), false);
  assert.equal(requestPermission(webContents, 'clipboard-read', 'https://example.com/'), false);
});
