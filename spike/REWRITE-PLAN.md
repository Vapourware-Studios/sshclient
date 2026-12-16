# Rust/Tauri rewrite — phased plan

Goal: replace the Electron main process (~7.6k lines in `src/main` +
`src/preload`) with a Rust backend on Tauri 2. The React renderer stays as
is. Each phase ends in something testable and does not need the next one.

## Strategy

- **Keep the renderer unchanged.** The renderer only talks to the main
  process through `window.api` (89 IPC channels). Phase 2 ships a
  `window.api` shim that maps the same calls onto Tauri `invoke`/`listen`,
  so React code needs no edits.
- **Pure crates first, Tauri glue last.** Engines live in `crates/*` with no
  Tauri dependency and are tested against real servers. The Tauri app is
  a thin adapter.
- **Same on-disk formats.** Vault, known hosts, keys and settings keep their
  existing formats, so an Electron user can upgrade without losing data.

## Phases

| # | Phase | Replaces | Status |
|---|-------|----------|--------|
| 0 | Spike: russh compat probe, WebKitGTK research | — | done |
| 1 | `ssh-core` crate: SSH, SFTP, forwards, agent, keys, flags | `ssh.js`, `sshFlags.js`, key gen/import in `main.js` | done |
| 2 | Tauri 2 shell + `window.api` shim; window hardening, navigation guard | `main.js` window setup, `preload.js`, `navigationGuard.js` | done |
| 3 | `vault` crate: scrypt + AES-256-GCM, same file format; known hosts, keys store | `vault.js` | done |
| 4 | Wire `ssh-core` to `ssh:*`, `sftp:*`, `keys:*` channels; host-key and password prompts over events | IPC handlers in `main.js` | done |
| 5 | Local terminal (portable-pty), serial port, dropped paths, shell helpers | `localTerm.js`, `serial.js`, `shell.js`, `localNetwork.js` | done |
| 6 | Sync, share (WebSocket + AES-GCM frames), feedback prompt, deep links; import from the Electron app | `sync.js`, `share.js`, `shareFrame.js`, `feedbackPrompt.js`, `feedback.js` | done |
| 7 | Termius import (the LevelDB + Snappy reader exists since phase 6) | `termiusImport.js` | done |
| 8 | Updater (`tauri-plugin-updater`) | `updater.js` | done |
| 9 | Packaging + CI for macOS/Windows/Linux; Linux WebKitGTK mitigations; manual test matrix | electron-builder config | next |
| 10 | Security re-audit, parity checklist, remove Electron | — | |

Phases 3, 5, 6 and 7 are independent of each other once phase 2 exists.

## Phase 1 notes (`crates/ssh-core`)

- Built on russh 0.66 + russh-sftp 4. Algorithm lists are pinned to what
  ssh2 offered so every server that worked before still works.
- Host-key hashes and key fingerprints match the old ones byte for byte, so
  existing known-hosts entries stay valid.
- Errors keep the old user-facing strings.
- Tests: unit tests plus end-to-end tests against a throwaway `sshd` on
  127.0.0.1 (`cargo test -p ssh-core`; live tests skip if `sshd` is missing).
- Not yet covered by live tests: password and keyboard-interactive auth
  (need a PAM-backed server), `ssh-copy-id` style key install (would touch
  the real `authorized_keys`), Pageant on Windows, PuTTY `.ppk` keys,
  high-latency links.

## Phase 2 notes (`src-tauri`)

- Run it: `npm run dev:tauri` (Vite + app) or `npm run build:tauri`.
- `src/renderer/lib/tauri-bridge.mjs` rebuilds `window.api` on Tauri
  `invoke`/`listen`; `main.jsx` imports it first and it does nothing under
  Electron. A test keeps it in step with every method in `preload.js`.
- Channel `sftp:transferRemote` is Rust command `sftp_transfer_remote`, with
  the method's arguments passed by name. Events keep their channel names.
- Ported: window chrome (inset traffic lights on macOS, frameless
  elsewhere), `window:*` commands and events, `ping`, `app:info`, the
  navigation guard (no other origin, no new windows), macOS staying alive
  after its window closes.
- The window is blank until phase 3: `App.jsx` renders nothing until
  `vaultStatus()` answers, and every not-yet-ported command rejects with
  "Command … not found".
- Gaps to close later: `pathForFile` returns `''` (dropped files need
  Tauri's drag-drop event, phase 5); the macOS 26 liquid glass addon is
  replaced by native vibrancy; single instance and `sshclient://` deep
  links move with sync/share (phase 6).

## Phases 3–5 notes (`crates/vault`, `src-tauri`)

- `crates/vault` reads and writes the same `vault.sqlite` as `vault.js`:
  scrypt (N = 2^17, r = 8, p = 1) + AES-256-GCM per record, same tables,
  same JSON payloads, same error messages. A test runs the real `vault.js`
  under Node both ways: JS writes and Rust reads, Rust changes the password
  and JS reads.
- The Tauri build keeps its own data folder (the app data dir for
  `net.vapourware-studios.sshclient`), so it cannot damage the Electron
  vault. `SSHCLIENT_DATA_DIR` points it at another folder, such as a copy.
  Phase 6 adds the import from the Electron folder.
- All `vault:*`, `hosts:*`, `keys:*`, `knownHosts:*`, `snippets:*`,
  `history:*`, `ssh:*`, `sftp:*`, `fs:*`, `dialog:*`, `theme:*`,
  `local:*` and `serial:*` channels are ported, with the Electron reply
  shapes (`{ error }` instead of throwing).
- Checked end to end in the built app against a throwaway `sshd`: vault
  setup, key import and generation, host save, host-key prompt, shell,
  resize, port forward, SFTP browse/mkdir/upload/delete, local shell,
  history, lock and unlock.
- Changing the master password re-encrypts the vault only. Re-wrapping
  the sync key on the server comes with sync (phase 6).
- Dropped file paths: the window keeps the webview's own drag and drop
  (the SFTP panes need it). On macOS the paths come from the system drag
  pasteboard. Linux and Windows return none yet (phase 9).
- Serial: mark and space parity are not supported by the serialport crate.
- Every `window.api` channel now has a Rust command.

## Phase 6 notes (`crates/cloud`, `crates/leveldb`, `src-tauri`)

- `crates/cloud` ports `sync.js` (PKCE sign-in, key bootstrap, pull/push,
  password-change re-wrap) and `share.js`/`shareFrame.js` (owner and viewer,
  same frame format, reconnects, invites held until unlock). Records use the
  same canonical JSON, hashes and AAD as the JS; a test runs the real
  `sync.js` under Node against the Rust side.
- `share_flow` tests run a real WebSocket relay on 127.0.0.1 that
  misbehaves on purpose (grants control the owner never gave).
- Changing the master password re-wraps the sync key on the server before
  the vault commits, as before.
- Feedback prompt and form are ported (`feedback.rs`), with the same
  `feedback-state.json`.
- Single instance and `sshclient://` deep links (`signed-in`, `join`) use
  the Tauri plugins. On macOS the scheme is only registered by a bundled
  app, so deep links need `npm run build:tauri`, not `dev:tauri`.
- **Import from Electron** (`electron_import.rs`): finds the old data folder
  (`SSH Client` or `sshclient` under the config dir, or
  `SSHCLIENT_ELECTRON_DATA_DIR`), copies `vault.sqlite` (with its WAL) into
  a staging folder, checks it, then moves it in. The Electron files are only
  read. With no Tauri vault yet it imports silently on first start;
  otherwise it asks once, and the vault it replaces is kept as
  `vault.sqlite.before-electron-import-<time>`. A failed swap puts the old
  vault back. Theme, glass, privacy and view settings come from the
  Electron `Local Storage` LevelDB and are applied once in the webview.
  `SSHCLIENT_ELECTRON_IMPORT=off` skips it, `=ask` always asks.
- The imported vault carries the Electron device's sync link, so both
  builds sync as the same device until one signs out.

## Phase 7 notes (`crates/termius`)

- Ports `termiusImport.js`: finds every Termius IndexedDB store (plain,
  Store, Snap and Flatpak installs), reads each with `crates/leveldb` from a
  temporary copy, decodes the V8-serialized records, opens the
  XSalsa20-Poly1305 fields with every key the OS secret store holds
  (`security`, `secret-tool`, Credential Manager via PowerShell), and ranks
  the pairings the same way. `termius:preview` replies with the same
  preview and sources, and the same error messages.
- A test builds a synthetic store (example.com, demo, 192.0.2.x), runs the
  real `termiusImport.js` over it under Node and compares the result.
- Differences: `updated_at` stamps are parsed as ISO 8601 only (what
  Termius writes), not every format `Date.parse` accepts; a truncated array
  in a record ends where the bytes end instead of hanging; rows are read in
  key order, so the order no longer depends on which file came first.
- Not checked against a real Termius install or keychain yet.

## Phase 8 notes (`src-tauri/src/updater`)

- Ports `updater.js` with the same `update:*` commands, replies, events
  and dialogs, and the same six-hour recheck after unlock.
- **Self-contained installs** (macOS app, Windows NSIS/MSI, AppImage) use
  `tauri-plugin-updater`. It reads the static
  `releases/latest/download/latest.json` (not api.github.com, so no rate
  limit), downloads the artifact and checks its minisign signature against
  the public key in `tauri.conf.json` before installing.
  `requireSignedVersion` is on: the signature must name the version the
  manifest announces, so a tampered manifest cannot pass off an older
  build. Release notes and dates in Settings come from `latest.json`.
  On Windows the downloaded update installs on restart or at the next quit.
- **Package-manager installs** stay with their package manager, as before:
  Homebrew (Caskroom read first, `brew upgrade` in the background, terminal
  fallback), the project's apt/dnf/zypper/pacman repositories, AUR helpers,
  and deb/rpm/pacman ownership of the binary. The plugin never installs
  over files a package manager owns.
- **Downloaded deb/rpm/pacman packages** keep the terminal hand-off
  (`sudo apt-get install -- <file>` and friends, which resolve
  dependencies). The plugin's own deb/rpm install was checked: it does
  verify the signature first, but then runs `dpkg -i`/`rpm -U` (no
  dependency resolution) through `pkexec`, a zenity/kdialog password piped
  to `sudo -S`, or plain `sudo`. So the plugin only downloads and verifies:
  the package comes from the `linux-<arch>-deb`/`-rpm`/`-pacman` entry of
  `latest.json`, is checked against its minisign signature, and only then
  is the install command offered. The old SHA256SUMS check is gone.
- Channel `installer` replaces Electron's `electron` (same label); the
  renderer does not read the value.
- **Signing.** `bundle.createUpdaterArtifacts` is on, so `tauri build`
  signs each updater artifact when `TAURI_SIGNING_PRIVATE_KEY` (and an
  empty `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`) are set. The secret signing
  key lives outside the repo at `~/.tauri/sshclient-updater.key` (no password,
  mode 600) and goes into CI as a secret in phase 9. Back it up somewhere
  safe and offline: **if it is lost, every installed copy is stranded**,
  because nothing signed with another key will be accepted. Rotating the
  key means shipping one release signed with the old key that carries the
  new public key. A test checks the configured public key against a
  fixture signed with the secret key.
- Phase 9 has to publish `latest.json` (from the bundler's `.sig` files)
  with every release, including the `linux-<arch>-deb`/`-rpm` entries for
  the package flow; no CI publishes releases yet.
- macOS builds are ad-hoc signed until a Developer ID exists (phase 9), so
  an update can look like a new app to macOS and ask again for Local
  Network and Keychain access.
- Electron users do not reach the Tauri build by themselves: one last
  Electron release has to point them at it.
- Not verified: a real update end to end (there is no signed Tauri release
  to update from), the deb/rpm/pacman flows on a real distro, Windows
  install on quit, and the restart prompts in the built app.

## Risks

- **Linux webview** (WebKitGTK): NVIDIA blank windows, `backdrop-filter`
  under the DMABUF workaround, resize stutter. Mitigations in
  `spike/README.md`; Tauri 3 CEF runtime is the fallback.
- **Data migration**: covered by the phase 6 import; the Ask dialog path
  is untested in the built app.
- **Windows agent/Pageant**: implemented, untested until a Windows CI
  runner exists (phase 9).
