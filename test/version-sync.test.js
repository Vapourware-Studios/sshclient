const assert = require('node:assert/strict');
const test = require('node:test');

const load = () => import('../scripts/version-sync.mjs');

const CARGO_TOML = `[package]
name = "sshclient-app"
version = "0.2.0"
edition.workspace = true

[dependencies]
serde = { version = "1", features = ["derive"] }
`;

const CARGO_LOCK = `[[package]]
name = "serde"
version = "1.0.0"

[[package]]
name = "sshclient-app"
version = "0.2.0"
dependencies = [
 "serde",
]
`;

const files = (overrides = {}) => ({
  packageJson: JSON.stringify({ name: 'sshclient', version: '0.2.0' }),
  cargoToml: CARGO_TOML,
  cargoLock: CARGO_LOCK,
  tauriConf: JSON.stringify({ version: '../package.json' }),
  ...overrides,
});

test('reports nothing when every version follows package.json', async () => {
  const { versionProblems } = await load();
  assert.deepEqual(versionProblems(files()), []);
});

test('reports a Cargo.toml version that differs from package.json', async () => {
  const { versionProblems } = await load();
  const problems = versionProblems(files({ packageJson: '{"version":"0.3.0"}' }));
  assert.equal(problems.length, 2);
  assert.match(problems[0], /Cargo\.toml.*0\.2\.0.*0\.3\.0/);
  assert.match(problems[1], /Cargo\.lock.*0\.2\.0.*0\.3\.0/);
});

test('reports a tauri.conf.json that does not read package.json', async () => {
  const { versionProblems } = await load();
  const problems = versionProblems(files({ tauriConf: '{"version":"0.2.0"}' }));
  assert.equal(problems.length, 1);
  assert.match(problems[0], /tauri\.conf\.json/);
});

test('reports a missing or malformed package.json version', async () => {
  const { versionProblems } = await load();
  assert.match(versionProblems(files({ packageJson: '{}' }))[0], /package\.json/);
  assert.match(versionProblems(files({ packageJson: '{"version":"1.2"}' }))[0], /package\.json/);
});

test('syncCargo rewrites only the app version in Cargo.toml and Cargo.lock', async () => {
  const { syncCargo, versionProblems } = await load();
  const synced = syncCargo(CARGO_TOML, CARGO_LOCK, '1.4.0');
  assert.match(synced.cargoToml, /^version = "1\.4\.0"$/m);
  assert.match(synced.cargoToml, /serde = \{ version = "1"/);
  assert.match(synced.cargoLock, /name = "serde"\nversion = "1\.0\.0"/);
  assert.match(synced.cargoLock, /name = "sshclient-app"\nversion = "1\.4\.0"/);
  const after = files({
    packageJson: '{"version":"1.4.0"}',
    cargoToml: synced.cargoToml,
    cargoLock: synced.cargoLock,
  });
  assert.deepEqual(versionProblems(after), []);
});

test('tagProblem accepts only v<package version>', async () => {
  const { tagProblem } = await load();
  assert.equal(tagProblem('v0.2.0', '0.2.0'), null);
  assert.match(tagProblem('v0.2.1', '0.2.0'), /v0\.2\.1.*0\.2\.0/);
  assert.match(tagProblem('0.2.0', '0.2.0'), /v0\.2\.0/);
});
