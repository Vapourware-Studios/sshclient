// Loads the real src/main/sync.js with stubbed electron and vault modules
// and exposes its record helpers to the Rust compatibility tests.
// Usage: node node_sync.cjs <sync.js> <action> <json-args>
const Module = require('module');
const fs = require('fs');
const path = require('path');

const [syncPath, action, rawArgs] = process.argv.slice(2);
const source =
  fs.readFileSync(syncPath, 'utf8') +
  '\nmodule.exports.__test = { canonical, hashPayload, encryptRecord, decryptRecord };\n';

const stubs = { electron: { shell: {} }, './vault': {} };
const mod = new Module(syncPath, module);
mod.filename = syncPath;
mod.paths = Module._nodeModulePaths(path.dirname(syncPath));
mod.require = (name) => (name in stubs ? stubs[name] : require(name));
mod._compile(source, syncPath);
const { canonical, hashPayload, encryptRecord, decryptRecord } = mod.exports.__test;

const args = JSON.parse(rawArgs);
let out;
if (action === 'hash') {
  out = { canonical: canonical(args.payload), hash: hashPayload(args.payload) };
} else if (action === 'encrypt') {
  out = encryptRecord(Buffer.from(args.dek, 'base64'), args.type, args.id, args.payload);
} else if (action === 'decrypt') {
  out = decryptRecord(Buffer.from(args.dek, 'base64'), args.record);
} else {
  throw new Error(`unknown action ${action}`);
}
process.stdout.write(JSON.stringify(out));
