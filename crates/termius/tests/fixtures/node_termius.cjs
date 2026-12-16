// Runs the real src/main/termiusImport.js over one LevelDB folder with one
// key and prints what it extracts, for the Rust compatibility test. It goes
// through the exported pieces, never previewTermiusImport, so it reads no
// keychain and no real Termius data.
// Usage: node node_termius.cjs <termiusImport.js> <leveldb dir> <key base64>
const fs = require('fs');
const path = require('path');

const [modulePath, dbDir, keyB64] = process.argv.slice(2);
const termius = require(modulePath);
const leveldbReader = require(path.join(path.dirname(modulePath), 'leveldbReader.js'));

const files = fs
  .readdirSync(dbDir)
  .filter((name) => name.endsWith('.ldb') || name.endsWith('.log'))
  .map((name) => ({ name, buf: fs.readFileSync(path.join(dbDir, name)) }));
const entries = leveldbReader.readAllEntries(files);
const key = Buffer.from(keyB64, 'base64');

const records = termius.collectRecords(entries, termius.buildDbNameMap(entries), key);
const idx = termius.indexRecords(records);
const { keys, keyLocalIdByTermiusId } = termius.buildKeys(idx);
const connections = termius.buildConnections(
  idx,
  keyLocalIdByTermiusId,
  termius.buildIdentityBySshConfigId(idx)
);
const snippets = termius.buildSnippets(idx);

process.stdout.write(
  JSON.stringify({
    score: termius.decryptedFieldCount(records),
    signals: termius.recordSignals(entries),
    preview: { keys, connections, snippets },
  })
);
