// Release asset names. The release workflow uploads every bundle as
// `sshclient_<version>_<platform>_<arch><ext>` (tauri-action's
// releaseAssetNamePattern `[mainBinaryName]_[version]_[platform]_[arch][setup][ext]`),
// with the arch spelled the way each bundler spells it.

const NAME = /^sshclient_([^_]+)_(darwin|linux|windows)_(x86_64|[A-Za-z0-9]+)(-setup)?(\.[A-Za-z.]+)$/;

/** Bundle kind per file extension. */
const BUNDLES = {
  '.app.tar.gz': 'app',
  '.dmg': 'dmg',
  '.exe': 'nsis',
  '.msi': 'msi',
  '.AppImage': 'appimage',
  '.deb': 'deb',
  '.rpm': 'rpm',
};

const ARCHES = {
  x64: 'x86_64',
  amd64: 'x86_64',
  x86_64: 'x86_64',
  arm64: 'aarch64',
  aarch64: 'aarch64',
};

/**
 * What an asset name says about the file, or null for anything else.
 * @param {string} name
 * @returns {{version: string, os: string, arch: string, bundle: string} | null}
 */
export function parseArtifactName(name) {
  const match = NAME.exec(name);
  if (!match) return null;
  const [, version, os, rawArch, , ext] = match;
  const bundle = BUNDLES[ext];
  const arch = ARCHES[rawArch];
  if (!bundle || !arch) return null;
  return { version, os, arch, bundle };
}

/** The public download URL of an asset once its release is published. */
export function downloadUrl(repo, tag, name) {
  return `https://github.com/${repo}/releases/download/${encodeURIComponent(tag)}/${encodeURIComponent(name)}`;
}
