#!/usr/bin/env node
// Builds the updater manifest (`latest.json`) from a release's assets and
// the `.sig` files the Tauri bundler wrote next to them. It runs once, after
// every build job has uploaded, so no two jobs edit the manifest at once.
//
// Keys follow tauri-plugin-updater: `{os}-{arch}-{bundle}` for every signed
// bundle, plus `{os}-{arch}` for the bundle that updates itself in place
// (app on macOS, AppImage on Linux, NSIS on Windows). The deb/rpm keys feed
// the app's own package flow (src-tauri/src/updater/plan.rs).
//
//   node scripts/tauri-release/latest-json.mjs --release release.json --sig-dir sigs \
//     --repo owner/name --require darwin-aarch64,linux-x86_64-deb --out latest.json
// release.json is the REST API's release object (`gh api repos/<repo>/releases/<id>`),
// with every `.sig` asset downloaded into --sig-dir.

import { readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArtifactName, downloadUrl } from './artifacts.mjs';

/** The bundle each OS updates itself with. */
const PRIMARY = { darwin: 'app', linux: 'appimage', windows: 'nsis' };

/** The `version:` a Tauri signature's trusted comment names, if any. */
export function signedVersion(signature) {
  const text = Buffer.from(signature.trim(), 'base64').toString('utf8');
  const comment = text.split('\n').find((line) => line.startsWith('trusted comment:'));
  const field = comment?.split('\t').find((part) => part.startsWith('version:'));
  return field ? field.slice('version:'.length).trim() : null;
}

function entryFor(sigName, signature, ctx) {
  const artifact = sigName.slice(0, -'.sig'.length);
  const parsed = parseArtifactName(artifact);
  if (!parsed || parsed.bundle === 'dmg') return { skip: true };
  if (!ctx.assets.has(artifact)) return { problem: `${sigName} has no ${artifact} next to it` };
  const signed = signedVersion(signature);
  if (signed !== ctx.version) {
    return { problem: `${sigName} was signed for version ${signed ?? '(none)'}, not ${ctx.version}` };
  }
  return {
    parsed,
    value: { signature: signature.trim(), url: downloadUrl(ctx.repo, ctx.tag, artifact) },
  };
}

/**
 * @param {{version: string, notes: string, pubDate: string, repo: string, tag: string,
 *   assetNames: string[], signatures: Record<string, string>}} input
 * @returns {{manifest: {version: string, notes: string, pub_date: string,
 *   platforms: Record<string, {signature: string, url: string}>}, problems: string[]}}
 */
export function buildLatestJson({ version, notes, pubDate, repo, tag, assetNames, signatures }) {
  const ctx = { version, repo, tag, assets: new Set(assetNames) };
  const platforms = {};
  const problems = [];
  for (const sigName of Object.keys(signatures).sort()) {
    const entry = entryFor(sigName, signatures[sigName], ctx);
    if (entry.problem) problems.push(entry.problem);
    if (!entry.value) continue;
    const { os, arch, bundle } = entry.parsed;
    platforms[`${os}-${arch}-${bundle}`] = entry.value;
    if (PRIMARY[os] === bundle) platforms[`${os}-${arch}`] = entry.value;
  }
  return { manifest: { version, notes, pub_date: pubDate, platforms }, problems };
}

/** Required platform keys the manifest does not have. */
export function missingPlatforms(manifest, required) {
  return required.filter((key) => !manifest.platforms[key]);
}

function option(args, name) {
  const index = args.indexOf(`--${name}`);
  return index === -1 ? undefined : args[index + 1];
}

function main(args) {
  const release = JSON.parse(readFileSync(option(args, 'release'), 'utf8'));
  const sigDir = option(args, 'sig-dir');
  const assetNames = release.assets.map((asset) => asset.name);
  const signatures = Object.fromEntries(
    assetNames
      .filter((name) => name.endsWith('.sig'))
      .map((name) => [name, readFileSync(join(sigDir, name), 'utf8')])
  );
  const tag = release.tag_name;
  const { manifest, problems } = buildLatestJson({
    version: tag.replace(/^v/, ''),
    notes: release.body ?? '',
    pubDate: new Date().toISOString(),
    repo: option(args, 'repo'),
    tag,
    assetNames,
    signatures,
  });
  const required = (option(args, 'require') ?? '').split(',').filter(Boolean);
  const missing = missingPlatforms(manifest, required).map((key) => `latest.json has no ${key}`);
  const all = [...problems, ...missing];
  if (all.length) {
    for (const problem of all) console.error(`latest-json: ${problem}`);
    process.exit(1);
  }
  writeFileSync(option(args, 'out'), `${JSON.stringify(manifest, null, 2)}\n`);
  process.stdout.write(`latest.json: ${Object.keys(manifest.platforms).sort().join(', ')}\n`);
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  main(process.argv.slice(2));
}
