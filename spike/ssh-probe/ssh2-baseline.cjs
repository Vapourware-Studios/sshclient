'use strict';

// Baseline for the russh probe: the same checks, run through ssh2 exactly the
// way src/main does, so the two outputs can be diffed line for line.
//
//   gen <dir>                      generate keys the way `keys:generate` does
//   fp <dir>                       fingerprint every key the way `keyFingerprint` does
//   hostkey <port> <user> <key>    the host key string the vault stores today
//   bench <port> <user> <key> <mb> fastPut / fastGet throughput

const fs = require('fs');
const os = require('os');
const path = require('path');
const crypto = require('crypto');
const { Client, utils } = require(path.join(__dirname, '..', '..', 'node_modules', 'ssh2'));

const PASSPHRASE = 'probe-pass';
const GENERATED = [
  ['ssh2gen_ed25519', 'ed25519', {}],
  ['ssh2gen_rsa2048', 'rsa', { bits: 2048 }],
  ['ssh2gen_rsa4096', 'rsa', { bits: 4096 }],
  ['ssh2gen_ecdsa256', 'ecdsa', { bits: 256 }],
  ['ssh2gen_ecdsa384', 'ecdsa', { bits: 384 }],
  ['ssh2gen_ecdsa521', 'ecdsa', { bits: 521 }],
];

function gen(dir) {
  for (const [name, type, opts] of GENERATED) {
    const pair = utils.generateKeyPairSync(type, { comment: 'probe', ...opts });
    fs.writeFileSync(path.join(dir, name), pair.private, { mode: 0o600 });
    fs.writeFileSync(path.join(dir, `${name}.pub`), `${pair.public.trim()}\n`);
  }
}

function fingerprint(parsed) {
  return (
    'SHA256:' +
    crypto.createHash('sha256').update(parsed.getPublicSSH()).digest('base64').replace(/=+$/, '')
  );
}

function fp(dir) {
  const names = fs
    .readdirSync(dir)
    .filter((n) => !n.endsWith('.pub') && fs.statSync(path.join(dir, n)).isFile())
    .sort();
  for (const name of names) {
    const pass = name.includes('enc') ? PASSPHRASE : undefined;
    let parsed = utils.parseKey(fs.readFileSync(path.join(dir, name)), pass);
    if (Array.isArray(parsed)) parsed = parsed[0];
    if (parsed instanceof Error) console.log(`KEY FAIL ${name.padEnd(28)} ${parsed.message}`);
    else console.log(`KEY ok   ${name.padEnd(28)} ${fingerprint(parsed)}`);
  }
}

function connect(port, user, keyPath, extra = {}) {
  return new Promise((resolve, reject) => {
    const conn = new Client();
    let hostKey = null;
    conn
      .on('ready', () => resolve({ conn, hostKey }))
      .on('error', reject)
      .connect({
        host: '127.0.0.1',
        port: Number(port),
        username: user,
        privateKey: fs.readFileSync(keyPath),
        hostHash: 'sha256',
        hostVerifier: (fingerprintHex) => {
          hostKey = fingerprintHex;
          return true;
        },
        readyTimeout: 20000,
        ...extra,
      });
  });
}

async function hostkey(port, user, keyPath) {
  const { conn, hostKey } = await connect(port, user, keyPath);
  console.log(`SSH2 hostkey-sha256-hex=${hostKey}`);
  conn.end();
}

async function bench(port, user, keyPath, mb) {
  const { conn } = await connect(port, user, keyPath);
  const sftp = await new Promise((res, rej) => conn.sftp((e, s) => (e ? rej(e) : res(s))));
  const local = fs.mkdtempSync(path.join(os.tmpdir(), 'ssh2bench-'));
  const src = path.join(local, 'src.bin');
  const dst = path.join(local, 'dst.bin');
  const remote = 'sshprobe-ssh2-bench.bin';
  fs.writeFileSync(src, Buffer.alloc(Number(mb) * 1024 * 1024, 0x5a));

  const time = (fn) =>
    new Promise((res, rej) => {
      const t = process.hrtime.bigint();
      fn((e) => (e ? rej(e) : res(Number(process.hrtime.bigint() - t) / 1e9)));
    });
  const up = await time((cb) => sftp.fastPut(src, remote, cb));
  const down = await time((cb) => sftp.fastGet(remote, dst, cb));
  await new Promise((res) => sftp.unlink(remote, res));
  fs.rmSync(local, { recursive: true, force: true });
  console.log(
    `BENCH ssh2 fast*   ${mb}MB  upload ${Math.round(mb / up)} MB/s  download ${Math.round(mb / down)} MB/s`
  );
  conn.end();
}

const [cmd, ...args] = process.argv.slice(2);
const commands = { gen, fp, hostkey, bench };
if (!commands[cmd]) {
  console.error(`unknown command ${cmd}`);
  process.exit(2);
}
Promise.resolve(commands[cmd](...args)).catch((err) => {
  console.error(`ERROR ${cmd}: ${err.message}`);
  process.exit(1);
});
