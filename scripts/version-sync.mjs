#!/usr/bin/env node
// package.json is the single source of truth for the app version.
// tauri.conf.json reads it directly ("version": "../package.json"); the Rust
// crate's own version in src-tauri/Cargo.toml (and its Cargo.lock entry) has
// to be kept equal by hand, which this script checks or fixes.
//
//   node scripts/version-sync.mjs               check, exit 1 on a mismatch
//   node scripts/version-sync.mjs --write       copy package.json's version into Cargo
//   node scripts/version-sync.mjs --tag v1.2.3  also check a release tag

import { readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const APP_CRATE = 'sshclient-app';
const SEMVER = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/;
const CARGO_VERSION = /^(\[package\][^[]*?^version\s*=\s*")([^"]*)(")/m;
const LOCK_VERSION = new RegExp(`(^name = "${APP_CRATE}"\\nversion = ")([^"]*)(")`, 'm');

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const PATHS = {
  packageJson: 'package.json',
  cargoToml: 'src-tauri/Cargo.toml',
  cargoLock: 'Cargo.lock',
  tauriConf: 'src-tauri/tauri.conf.json',
};

function packageVersion(packageJson) {
  const version = JSON.parse(packageJson).version;
  return typeof version === 'string' && SEMVER.test(version) ? version : null;
}

/**
 * Every place that disagrees with package.json, as messages.
 * @param {{packageJson: string, cargoToml: string, cargoLock: string, tauriConf: string}} files
 * @returns {string[]}
 */
export function versionProblems({ packageJson, cargoToml, cargoLock, tauriConf }) {
  const version = packageVersion(packageJson);
  if (!version) return ['package.json has no valid "version" (x.y.z)'];
  const problems = [];
  const cargo = cargoToml.match(CARGO_VERSION)?.[2];
  if (cargo !== version) {
    problems.push(`src-tauri/Cargo.toml has version ${cargo ?? '(none)'}, package.json has ${version}`);
  }
  const locked = cargoLock.match(LOCK_VERSION)?.[2];
  if (locked !== version) {
    problems.push(`Cargo.lock has ${APP_CRATE} ${locked ?? '(none)'}, package.json has ${version}`);
  }
  if (JSON.parse(tauriConf).version !== '../package.json') {
    problems.push('src-tauri/tauri.conf.json must take its version from "../package.json"');
  }
  return problems;
}

/**
 * Cargo.toml and Cargo.lock with the app crate set to `version`.
 * @returns {{cargoToml: string, cargoLock: string}}
 */
export function syncCargo(cargoToml, cargoLock, version) {
  return {
    cargoToml: cargoToml.replace(CARGO_VERSION, `$1${version}$3`),
    cargoLock: cargoLock.replace(LOCK_VERSION, `$1${version}$3`),
  };
}

/** A release tag must be exactly `v<package.json version>`. */
export function tagProblem(tag, version) {
  return tag === `v${version}` ? null : `tag ${tag} does not match package.json: expected v${version}`;
}

function readAll() {
  return Object.fromEntries(
    Object.entries(PATHS).map(([key, rel]) => [key, readFileSync(join(ROOT, rel), 'utf8')])
  );
}

function main(args) {
  const files = readAll();
  const version = packageVersion(files.packageJson);
  if (args.includes('--write') && version) {
    const synced = syncCargo(files.cargoToml, files.cargoLock, version);
    writeFileSync(join(ROOT, PATHS.cargoToml), synced.cargoToml);
    writeFileSync(join(ROOT, PATHS.cargoLock), synced.cargoLock);
    Object.assign(files, synced);
  }
  const problems = versionProblems(files);
  const tagIndex = args.indexOf('--tag');
  if (tagIndex !== -1 && version) {
    const problem = tagProblem(args[tagIndex + 1] ?? '', version);
    if (problem) problems.push(problem);
  }
  if (problems.length) {
    for (const problem of problems) console.error(`version-sync: ${problem}`);
    console.error('version-sync: run `node scripts/version-sync.mjs --write` after changing package.json');
    process.exit(1);
  }
  process.stdout.write(`${version}\n`);
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  main(process.argv.slice(2));
}
