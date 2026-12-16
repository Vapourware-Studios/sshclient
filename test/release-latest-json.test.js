const assert = require('node:assert/strict');
const test = require('node:test');

const load = () => import('../scripts/tauri-release/latest-json.mjs');

const REPO = 'Vapourware-Studios/sshclient';
const TAG = 'v1.2.3';

// What `tauri signer sign` writes: base64 of a minisign signature whose
// trusted comment names the version.
function sig(version, file = 'demo') {
  const body = [
    'untrusted comment: signature from tauri secret key',
    'RUQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==',
    `trusted comment: timestamp:1700000000\tfile:${file}\tversion:${version}`,
    'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==',
  ].join('\n');
  return Buffer.from(body).toString('base64');
}

const ARTIFACTS = [
  'sshclient_1.2.3_darwin_aarch64.app.tar.gz',
  'sshclient_1.2.3_darwin_x64.app.tar.gz',
  'sshclient_1.2.3_darwin_aarch64.dmg',
  'sshclient_1.2.3_windows_x64-setup.exe',
  'sshclient_1.2.3_windows_x64.msi',
  'sshclient_1.2.3_linux_amd64.AppImage',
  'sshclient_1.2.3_linux_amd64.deb',
  'sshclient_1.2.3_linux_x86_64.rpm',
  'sshclient_1.2.3_linux_aarch64.AppImage',
  'sshclient_1.2.3_linux_arm64.deb',
  'sshclient_1.2.3_linux_aarch64.rpm',
];
const SIGNED = ARTIFACTS.filter((name) => !name.endsWith('.dmg'));

function input(overrides = {}) {
  const signatures = Object.fromEntries(SIGNED.map((name) => [`${name}.sig`, `${sig('1.2.3', name)}\n`]));
  return {
    version: '1.2.3',
    notes: 'Fixes.',
    pubDate: '2026-01-02T03:04:05.000Z',
    repo: REPO,
    tag: TAG,
    assetNames: [...ARTIFACTS, ...Object.keys(signatures), 'latest.json'],
    signatures,
    ...overrides,
  };
}

const url = (name) => `https://github.com/${REPO}/releases/download/${TAG}/${name}`;

test('maps every signed artifact to the platform keys the updater reads', async () => {
  const { buildLatestJson } = await load();
  const { manifest, problems } = buildLatestJson(input());
  assert.deepEqual(problems, []);
  assert.equal(manifest.version, '1.2.3');
  assert.equal(manifest.notes, 'Fixes.');
  assert.equal(manifest.pub_date, '2026-01-02T03:04:05.000Z');
  assert.deepEqual(Object.keys(manifest.platforms).sort(), [
    'darwin-aarch64',
    'darwin-aarch64-app',
    'darwin-x86_64',
    'darwin-x86_64-app',
    'linux-aarch64',
    'linux-aarch64-appimage',
    'linux-aarch64-deb',
    'linux-aarch64-rpm',
    'linux-x86_64',
    'linux-x86_64-appimage',
    'linux-x86_64-deb',
    'linux-x86_64-rpm',
    'windows-x86_64',
    'windows-x86_64-msi',
    'windows-x86_64-nsis',
  ]);
});

test('primary keys point at the self-updating bundle of each OS', async () => {
  const { buildLatestJson } = await load();
  const { platforms } = buildLatestJson(input()).manifest;
  assert.equal(platforms['darwin-x86_64'].url, url('sshclient_1.2.3_darwin_x64.app.tar.gz'));
  assert.equal(platforms['linux-x86_64'].url, url('sshclient_1.2.3_linux_amd64.AppImage'));
  assert.equal(platforms['windows-x86_64'].url, url('sshclient_1.2.3_windows_x64-setup.exe'));
  assert.equal(platforms['linux-aarch64-deb'].url, url('sshclient_1.2.3_linux_arm64.deb'));
  assert.equal(platforms['windows-x86_64-msi'].url, url('sshclient_1.2.3_windows_x64.msi'));
});

test('signatures are copied without surrounding whitespace', async () => {
  const { buildLatestJson } = await load();
  const { platforms } = buildLatestJson(input()).manifest;
  assert.equal(platforms['linux-x86_64-deb'].signature, sig('1.2.3', 'sshclient_1.2.3_linux_amd64.deb'));
});

test('a signature for another version is a problem', async () => {
  const { buildLatestJson } = await load();
  const signatures = { ...input().signatures, 'sshclient_1.2.3_linux_amd64.deb.sig': sig('1.2.2') };
  const { problems } = buildLatestJson(input({ signatures }));
  assert.equal(problems.length, 1);
  assert.match(problems[0], /linux_amd64\.deb\.sig.*1\.2\.2/);
});

test('a signature without its artifact is a problem', async () => {
  const { buildLatestJson } = await load();
  const assetNames = input().assetNames.filter((n) => n !== 'sshclient_1.2.3_linux_x86_64.rpm');
  const { manifest, problems } = buildLatestJson(input({ assetNames }));
  assert.match(problems.join('\n'), /sshclient_1\.2\.3_linux_x86_64\.rpm/);
  assert.equal(manifest.platforms['linux-x86_64-rpm'], undefined);
});

test('names that are not release artifacts are ignored', async () => {
  const { buildLatestJson } = await load();
  const signatures = { 'notes.txt.sig': sig('1.2.3') };
  const { manifest, problems } = buildLatestJson(input({ signatures, assetNames: ['notes.txt', 'notes.txt.sig'] }));
  assert.deepEqual(problems, []);
  assert.deepEqual(manifest.platforms, {});
});

test('missingPlatforms lists required keys the manifest lacks', async () => {
  const { buildLatestJson, missingPlatforms } = await load();
  const { manifest } = buildLatestJson(input());
  assert.deepEqual(missingPlatforms(manifest, ['darwin-aarch64', 'linux-x86_64-deb']), []);
  assert.deepEqual(missingPlatforms(manifest, ['linux-x86_64-pacman']), ['linux-x86_64-pacman']);
});
