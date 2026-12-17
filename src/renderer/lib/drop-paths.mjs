// Turns files dropped on a terminal into text for the shell running in it.
//
// A file name is whatever was on disk, downloads included, so each path must
// reach the shell as exactly one literal argument. The quoting therefore
// follows the shell that is actually running, not the platform.

// C0 and C1 controls and DEL. A newline would act as Enter, and ESC could
// close a bracketed paste early, so a name with any of them is not inserted.
const CONTROL_CHARS = /[\u0000-\u001f\u007f-\u009f]/;

// What macOS Terminal does: backslash every ASCII character outside a small
// safe set. Unlike single quotes, this reads the same in sh, bash, zsh, dash,
// ksh and csh, history expansion (!) included. Characters past ASCII are left
// alone.
const POSIX_SPECIAL = /[^A-Za-z0-9_\-.,/:@%+=\u00a0-\uffff]/g;

// PowerShell ends a single-quoted string at any of these, not only at '.
const POWERSHELL_QUOTES = /['\u2018\u2019\u201a\u201b]/g;

// cmd expands %NAME% even inside double quotes, and with delayed expansion on
// it expands !NAME! and drops a stray !. Nor can it escape a " inside quotes.
// A lone %, as in "100% done", is left as typed at the prompt.
const CMD_UNSAFE = /["!]|%[^%]+%/;

function isUnsafe(path, family) {
  return CONTROL_CHARS.test(path) || (family === 'cmd' && CMD_UNSAFE.test(path));
}

/**
 * @param {string | undefined} shell The shell's path or command name.
 * @returns {'cmd' | 'powershell' | 'posix'}
 */
export function shellFamily(shell) {
  const name = String(shell ?? '')
    .split(/[\\/]/)
    .pop()
    .toLowerCase()
    .replace(/\.exe$/, '');
  if (name === 'cmd') return 'cmd';
  if (name === 'powershell' || name === 'pwsh') return 'powershell';
  return 'posix';
}

/**
 * @param {string} path
 * @param {'cmd' | 'powershell' | 'posix'} family
 * @returns {string}
 */
export function quotePath(path, family) {
  if (family === 'powershell') return `'${path.replace(POWERSHELL_QUOTES, '$&$&')}'`;
  if (family === 'cmd') return `"${path}"`;
  return path.replace(POSIX_SPECIAL, '\\$&');
}

/**
 * The text to type for dropped files: each path quoted for `shell`,
 * space-separated, with a trailing space as a terminal leaves one.
 * @param {string[]} paths Paths on disk; empty strings are files without one.
 * @param {string | undefined} shell
 * @returns {{ text: string } | { error: 'no-paths' | 'unsafe-name' }}
 */
export function dropText(paths, shell) {
  const usable = paths.filter(Boolean);
  if (usable.length === 0) return { error: 'no-paths' };

  const family = shellFamily(shell);
  if (usable.some((p) => isUnsafe(p, family))) return { error: 'unsafe-name' };

  return { text: `${usable.map((p) => quotePath(p, family)).join(' ')} ` };
}

/**
 * What to tell someone who drops files on a terminal that cannot take a
 * local path, or null when it can.
 * @param {string} kind The terminal's session kind.
 * @returns {string | null}
 */
export function dropNotice(kind) {
  if (kind === 'local') return null;
  if (kind === 'ssh') {
    return 'Files on this computer are not on the remote host. Upload them from the SFTP tab instead.';
  }
  return 'Dropping files inserts their paths in local terminals only.';
}

/**
 * Why a drop cannot reach the shell yet, or null when it can.
 * @param {string | null} shell The shell attach reported, or null.
 * @param {boolean} attachSettled Whether attach has resolved or failed.
 * @returns {'starting' | 'no-shell' | null}
 */
export function shellDropError(shell, attachSettled) {
  if (shell) return null;
  return attachSettled ? 'no-shell' : 'starting';
}

/** What to show for each `dropText` and `shellDropError` error. */
export const DROP_ERROR_NOTICES = {
  'no-paths': 'Those items are not files on this computer, so there is no path to insert.',
  'unsafe-name': 'That file name cannot be typed safely into this shell, so its path was not inserted.',
  starting: 'The terminal is still starting. Drop the files again in a moment.',
  'no-shell': 'This terminal is not connected to a shell, so there is nowhere to insert the path.',
};
