# Releasing the Tauri app

User-facing install steps are in [INSTALL.md](INSTALL.md).

## One-time GitHub setup

1. **Environment `release`** (Settings → Environments → New environment):
   - Add required reviewers, so every signed build waits for approval.
   - Deployment branches and tags: allow only `v*` tags (and `main` if
     manual runs from main should work).
2. **Environment secrets** in `release` (not repository secrets):
   - `TAURI_SIGNING_PRIVATE_KEY`: the content of the updater's secret key
     file (the minisign key whose public half is `plugins.updater.pubkey`
     in `src-tauri/tauri.conf.json`).
   - `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`: only if that key has a password.
3. Keep an offline backup of the secret key. Every installed copy only
   accepts updates signed with it; if it is lost, those installs can no
   longer update themselves.

No Apple or Windows signing certificates are used: macOS builds are
ad-hoc signed (`bundle.macOS.signingIdentity: "-"`) and not notarized;
Windows installers are unsigned.

## Cutting a release

1. Set the version in `package.json`, then
   `node scripts/version-sync.mjs --write` (updates `src-tauri/Cargo.toml`
   and `Cargo.lock`). Commit.
2. Tag and push: `git tag v1.2.3 && git push origin v1.2.3`.
   (Or run **Tauri release** by hand; it uses package.json's version.)
3. **Tauri release** (`.github/workflows/tauri-release.yml`):
   - `prepare` checks the tag against package.json and creates a draft.
   - `build` (environment `release`) builds macOS arm64 and x64, Windows
     x64, Linux x64 and arm64 with tauri-action, signs the updater
     artifacts and uploads them as `sshclient_<version>_<os>_<arch>.<ext>`.
   - `finalize` writes `latest.json` from the uploaded `.sig` files (all
     updater keys, including `linux-<arch>-deb` and `-rpm`; the run fails
     if one is missing), uploads `SHA256SUMS`, and keeps the rendered
     package manifests as the workflow artifact `package-manifests-<version>`.
4. Write the release notes in the draft. `latest.json` copies the notes as
   they were when `finalize` ran: to ship edited notes to the in-app
   updater, re-run the `finalize` job.
5. Publish the draft. Installed apps read
   `releases/latest/download/latest.json`, so publishing is what offers
   the update.

Until phase 10 removes it, `release.yml` still builds the Electron app on
version bumps to `main`. Don't release the same version from both: the
Tauri workflow refuses a draft that holds Electron files. The first Tauri
release that is marked latest replaces the Electron updater feed, so one
last Electron release should point Electron users at it first.

## Package managers (manual)

Download `package-manifests-<version>` from the run's artifacts. It holds
the templates in this folder, rendered with the version, URLs and SHA-256s.

- **Homebrew** (`homebrew/sshclient.rb`): copy it to `Casks/sshclient.rb`
  in the `Vapourware-Studios/homebrew-tap` repository, run
  `brew audit --cask --new vapourware-studios/tap/sshclient` and
  `brew install --cask vapourware-studios/tap/sshclient`, then commit.
  The cask token must stay `sshclient` (the app looks for that Caskroom
  folder to hand updates to Homebrew).
- **winget** (`winget/*.yaml`): validate with
  `winget validate --manifest <folder>` and test with
  `winget install --manifest <folder>` on Windows, then open a pull request
  to `microsoft/winget-pkgs` under
  `manifests/v/VapourwareStudios/SSHClient/<version>/` (or use
  `wingetcreate submit`). Needs a GitHub account that has signed the
  Microsoft CLA.
- **AUR** (`aur/PKGBUILD`): in a clone of
  `ssh://aur@aur.archlinux.org/sshclient-bin.git`, replace `PKGBUILD`, run
  `makepkg --printsrcinfo > .SRCINFO` and `makepkg -si` to test, then
  commit both and push. Needs an AUR account with an SSH key.
- **apt/dnf/pacman repository**: `linux-repository.yml` still publishes the
  Electron packages. Moving it to the Tauri deb and rpm (same package name,
  `sshclient`) is part of phase 10.
