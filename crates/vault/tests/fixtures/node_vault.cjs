// Drives the Electron build's vault.js for the Rust compatibility tests.
//   node node_vault.cjs <vault.js> <dir> write <password>
//   node node_vault.cjs <vault.js> <dir> read <password>
// Prints one JSON object on stdout.
const [, , vaultPath, dir, action, password] = process.argv;
const vault = require(vaultPath);

vault.init(dir);

if (action === 'write') {
  vault.setup(password);
  vault.saveHost({
    label: 'demo box',
    host: 'example.com',
    port: '2222',
    username: 'demo',
    password: 'demo-password',
    flags: 'ServerAliveInterval=30',
    color: '#ff0000',
  });
  vault.saveKey({
    name: 'demo key',
    type: 'ed25519',
    private: 'PRIVATE KEY MATERIAL',
    public: 'ssh-ed25519 AAAA demo',
    passphrase: 'key-pass',
    fingerprint: 'SHA256:demo',
  });
  vault.saveSnippet({ name: 'uptime', command: 'uptime', targets: ['a', 1, 'b'], runLocal: true });
  vault.saveSessionHistory({ host: 'example.com', username: 'demo', startedAt: 1700000000000, duration: 5, frames: [] });
  vault.trustHostKey('example.com', 2222, 'abc123');
  vault.metaSetSecret('sync_account', { token: 'demo-token' });
}

if (action === 'read') {
  vault.unlock(password);
}

const hosts = vault.listHosts();
process.stdout.write(
  JSON.stringify({
    hosts,
    hostSecrets: hosts.map((h) => vault.getHostSecret(h.id)),
    keys: vault.listKeys().map(({ createdAt, ...rest }) => rest),
    keySecrets: vault.listKeys().map((k) => vault.getKeySecret(k.id)),
    snippets: vault.listSnippets().map(({ createdAt, updatedAt, ...rest }) => rest),
    history: vault.listSessionHistory(),
    knownHosts: vault.listKnownHosts().map(({ firstSeen, ...rest }) => rest),
    meta: vault.metaGetSecret('sync_account'),
  })
);
vault.shutdown();
