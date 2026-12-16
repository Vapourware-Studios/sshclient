#!/usr/bin/env node
// Renders the package-manager manifests in packaging/ (every `*.in` file)
// for one release: version, download URLs and SHA-256 checksums. It only
// writes files; publishing them to a tap, winget-pkgs or the AUR is manual
// (see packaging/README.md).
//
//   node scripts/tauri-release/render-manifests.mjs --version 1.2.3 \
//     --checksums SHA256SUMS --templates packaging --out rendered
//
// Placeholders: {{version}}, and for every release bundle
// {{sha256_<os>_<arch>_<bundle>}} and {{url_<os>_<arch>_<bundle>}},
// e.g. {{sha256_darwin_aarch64_dmg}}, {{url_linux_x86_64_deb}}.

import { mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { dirname, join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';
import { downloadUrl, parseArtifactName } from './artifacts.mjs';

const REPO = 'Vapourware-Studios/sshclient';
const PLACEHOLDER = /\{\{(\w+)\}\}/g;
const SUM_LINE = /^([0-9a-fA-F]{64}) [ *](.+)$/;

/** `sha256sum` output as { fileName: hex }. */
export function parseChecksums(text) {
  return Object.fromEntries(
    text
      .split('\n')
      .map((line) => SUM_LINE.exec(line.trim()))
      .filter(Boolean)
      .map(([, hash, name]) => [name, hash.toLowerCase()])
  );
}

/** Every placeholder value for `version`, from the release's checksums. */
export function manifestValues(version, checksums) {
  const values = { version };
  for (const [name, hash] of Object.entries(checksums)) {
    const parsed = parseArtifactName(name);
    if (!parsed || parsed.version !== version) continue;
    const key = `${parsed.os}_${parsed.arch}_${parsed.bundle}`;
    values[`sha256_${key}`] = hash;
    values[`url_${key}`] = downloadUrl(REPO, `v${version}`, name);
  }
  return values;
}

/** Fills `{{name}}` placeholders; a placeholder without a value is an error. */
export function renderTemplate(template, values) {
  const missing = [...template.matchAll(PLACEHOLDER)]
    .map(([, name]) => name)
    .filter((name) => !Object.hasOwn(values, name));
  if (missing.length) {
    throw new Error(`no value for ${[...new Set(missing)].join(', ')}`);
  }
  return template.replace(PLACEHOLDER, (_, name) => values[name]);
}

function templateFiles(dir) {
  return readdirSync(dir).flatMap((entry) => {
    const full = join(dir, entry);
    if (statSync(full).isDirectory()) return templateFiles(full);
    return entry.endsWith('.in') ? [full] : [];
  });
}

/** { "homebrew/sshclient.rb": text, ... } for every template under `dir`. */
export function renderAll(dir, values) {
  return Object.fromEntries(
    templateFiles(dir).map((file) => {
      const name = relative(dir, file).slice(0, -'.in'.length).split('\\').join('/');
      try {
        return [name, renderTemplate(readFileSync(file, 'utf8'), values)];
      } catch (err) {
        throw new Error(`${name}: ${err.message}`);
      }
    })
  );
}

function option(args, name) {
  const index = args.indexOf(`--${name}`);
  return index === -1 ? undefined : args[index + 1];
}

function main(args) {
  const version = option(args, 'version');
  const checksums = parseChecksums(readFileSync(option(args, 'checksums'), 'utf8'));
  const rendered = renderAll(option(args, 'templates'), manifestValues(version, checksums));
  const out = option(args, 'out');
  for (const [name, text] of Object.entries(rendered)) {
    mkdirSync(dirname(join(out, name)), { recursive: true });
    writeFileSync(join(out, name), text);
    process.stdout.write(`rendered ${name}\n`);
  }
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  try {
    main(process.argv.slice(2));
  } catch (err) {
    console.error(`render-manifests: ${err.message}`);
    process.exit(1);
  }
}
