const assert = require('node:assert/strict');
const test = require('node:test');
const path = require('node:path');

const load = () => import('../scripts/tauri-release/render-manifests.mjs');
const TEMPLATES = path.join(__dirname, '..', 'packaging');

const sha = (n) => String(n).repeat(64).slice(0, 64);
const ASSETS = [
  'sshclient_1.2.3_darwin_aarch64.dmg',
  'sshclient_1.2.3_darwin_x64.dmg',
  'sshclient_1.2.3_windows_x64-setup.exe',
  'sshclient_1.2.3_windows_x64.msi',
  'sshclient_1.2.3_linux_amd64.deb',
  'sshclient_1.2.3_linux_arm64.deb',
  'sshclient_1.2.3_linux_amd64.AppImage',
];
const SUMS = ASSETS.map((name, i) => `${sha(i + 1)}  ${name}`).join('\n');

test('parseChecksums reads sha256sum output', async () => {
  const { parseChecksums } = await load();
  const sums = parseChecksums(`${sha(1)}  a.dmg\n${sha('a')} *b.exe\n\nnot a line\n`);
  assert.deepEqual(sums, { 'a.dmg': sha(1), 'b.exe': sha('a') });
});

test('manifestValues names each checksum and url by platform, arch and bundle', async () => {
  const { manifestValues, parseChecksums } = await load();
  const values = manifestValues('1.2.3', parseChecksums(SUMS));
  assert.equal(values.version, '1.2.3');
  assert.equal(values.sha256_darwin_aarch64_dmg, sha(1));
  assert.equal(values.sha256_darwin_x86_64_dmg, sha(2));
  assert.equal(values.sha256_windows_x86_64_nsis, sha(3));
  assert.equal(values.sha256_linux_aarch64_deb, sha(6));
  assert.equal(
    values.url_windows_x86_64_nsis,
    'https://github.com/Vapourware-Studios/sshclient/releases/download/v1.2.3/sshclient_1.2.3_windows_x64-setup.exe'
  );
});

test('manifestValues ignores assets of another version', async () => {
  const { manifestValues } = await load();
  const values = manifestValues('1.2.3', { 'sshclient_1.2.2_darwin_x64.dmg': sha(9) });
  assert.equal(values.sha256_darwin_x86_64_dmg, undefined);
});

test('renderTemplate fills every placeholder', async () => {
  const { renderTemplate } = await load();
  assert.equal(renderTemplate('v{{version}} {{a_b}}', { version: '1', a_b: 'x' }), 'v1 x');
});

test('renderTemplate refuses a placeholder it has no value for', async () => {
  const { renderTemplate } = await load();
  assert.throws(() => renderTemplate('{{version}} {{missing_one}}', { version: '1' }), /missing_one/);
});

test('every packaging template renders completely from a full release', async () => {
  const { manifestValues, parseChecksums, renderAll } = await load();
  const rendered = renderAll(TEMPLATES, manifestValues('1.2.3', parseChecksums(SUMS)));
  const names = Object.keys(rendered).sort();
  assert.deepEqual(names, [
    'aur/PKGBUILD',
    'homebrew/sshclient.rb',
    'winget/VapourwareStudios.SSHClient.installer.yaml',
    'winget/VapourwareStudios.SSHClient.locale.en-US.yaml',
    'winget/VapourwareStudios.SSHClient.yaml',
  ]);
  for (const [name, text] of Object.entries(rendered)) {
    assert.doesNotMatch(text, /\{\{|\}\}/, name);
    assert.match(text, /1\.2\.3/, name);
  }
  assert.match(rendered['homebrew/sshclient.rb'], new RegExp(sha(1)));
  assert.match(rendered['winget/VapourwareStudios.SSHClient.installer.yaml'], new RegExp(sha(3)));
  assert.match(rendered['aur/PKGBUILD'], new RegExp(sha(5)));
});
