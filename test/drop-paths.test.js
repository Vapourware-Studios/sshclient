const assert = require('node:assert/strict');
const test = require('node:test');
const fs = require('node:fs');
const { execFileSync } = require('node:child_process');

const load = () => import('../src/renderer/lib/drop-paths.mjs');

// File names are whatever was on disk, which includes downloads: each one has
// to reach the shell as exactly one literal argument.
const HOSTILE_POSIX_PATHS = [
  '/tmp/demo/plain.txt',
  '/tmp/demo/with space/and (parens).txt',
  `/tmp/demo/it's "quoted".txt`,
  '/tmp/demo/$(touch pwned)`id`;rm -rf x&|<>.txt',
  '/tmp/demo/glob*?[a]{b,c}~#!^%=+@,:.txt',
  '/tmp/demo/back\\slash\\\\double.txt',
  '/tmp/demo/ünïcødé 文件 🚀.txt',
];

function findShell(name) {
  return ['/bin', '/usr/bin', '/usr/local/bin']
    .map((dir) => `${dir}/${name}`)
    .find((candidate) => fs.existsSync(candidate));
}

test('shellFamily recognises cmd, PowerShell, and treats everything else as POSIX', async () => {
  const { shellFamily } = await load();

  assert.equal(shellFamily('C:\\Windows\\System32\\cmd.exe'), 'cmd');
  assert.equal(shellFamily('C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe'), 'powershell');
  assert.equal(shellFamily('C:\\Program Files\\PowerShell\\7\\pwsh.exe'), 'powershell');
  assert.equal(shellFamily('pwsh'), 'powershell');
  assert.equal(shellFamily('/bin/zsh'), 'posix');
  assert.equal(shellFamily('C:\\Program Files\\Git\\bin\\bash.exe'), 'posix');
  assert.equal(shellFamily(undefined), 'posix');
});

test('quotePath escapes POSIX shell metacharacters with backslashes', async () => {
  const { quotePath } = await load();

  assert.equal(quotePath('/Users/demo/My Files/a (1).txt', 'posix'), '/Users/demo/My\\ Files/a\\ \\(1\\).txt');
  assert.equal(quotePath('/tmp/$(id);`id`', 'posix'), '/tmp/\\$\\(id\\)\\;\\`id\\`');
  assert.equal(quotePath('/tmp/ünïcødé.txt', 'posix'), '/tmp/ünïcødé.txt');
});

test('quotePath single-quotes for PowerShell and doubles every quote it recognises', async () => {
  const { quotePath } = await load();

  assert.equal(
    quotePath("C:\\Users\\demo\\it's $(calc).txt", 'powershell'),
    "'C:\\Users\\demo\\it''s $(calc).txt'"
  );
  assert.equal(quotePath('C:\\demo\\smart\u2019quote.txt', 'powershell'), "'C:\\demo\\smart\u2019\u2019quote.txt'");
});

test('quotePath double-quotes for cmd', async () => {
  const { quotePath } = await load();

  assert.equal(quotePath('C:\\Users\\demo\\a & b.txt', 'cmd'), '"C:\\Users\\demo\\a & b.txt"');
});

test('dropText joins every path and leaves a trailing space, like a terminal does', async () => {
  const { dropText } = await load();

  const result = dropText(['/tmp/a b', '', '/tmp/c'], '/bin/zsh');

  assert.deepEqual(result, { text: '/tmp/a\\ b /tmp/c ' });
});

test('dropText refuses names with control characters, which a shell could run as Enter', async () => {
  const { dropText } = await load();

  assert.deepEqual(dropText(['/tmp/a\nrm -rf ~'], '/bin/zsh'), { error: 'unsafe-name' });
  assert.deepEqual(dropText(['/tmp/a\u001b[201~b'], '/bin/zsh'), { error: 'unsafe-name' });
  assert.deepEqual(dropText(['C:\\a\rb'], 'powershell.exe'), { error: 'unsafe-name' });
});

test('dropText refuses names cmd would expand or cannot quote', async () => {
  const { dropText } = await load();

  assert.deepEqual(dropText(['C:\\demo\\%USERNAME%.txt'], 'cmd.exe'), { error: 'unsafe-name' });
  assert.deepEqual(dropText(['C:\\demo\\a%PATH:~0,3%b.txt'], 'cmd.exe'), { error: 'unsafe-name' });
  assert.deepEqual(dropText(['C:\\demo\\wow!.txt'], 'cmd.exe'), { error: 'unsafe-name' });
  assert.deepEqual(dropText(['C:\\a"b'], 'cmd.exe'), { error: 'unsafe-name' });
});

test('dropText keeps a lone percent sign for cmd, which leaves it as typed', async () => {
  const { dropText } = await load();

  assert.deepEqual(dropText(['C:\\demo\\100% done.txt'], 'cmd.exe'), { text: '"C:\\demo\\100% done.txt" ' });
});

test('dropText leaves percent and exclamation marks to shells that do not expand them', async () => {
  const { dropText } = await load();

  assert.deepEqual(dropText(['C:\\demo\\%USERNAME%!.txt'], 'pwsh.exe'), { text: "'C:\\demo\\%USERNAME%!.txt' " });
  assert.deepEqual(dropText(['/tmp/%HOME%!'], '/bin/zsh'), { text: '/tmp/%HOME%\\! ' });
});

test('dropText reports when no dropped item has a path on disk', async () => {
  const { dropText } = await load();

  assert.deepEqual(dropText(['', ''], '/bin/zsh'), { error: 'no-paths' });
  assert.deepEqual(dropText([], '/bin/zsh'), { error: 'no-paths' });
});

test('dropNotice points remote hosts at SFTP and stays quiet for local terminals', async () => {
  const { dropNotice } = await load();

  assert.equal(dropNotice('local'), null);
  assert.match(dropNotice('ssh'), /SFTP/);
  assert.match(dropNotice('serial'), /local terminals/);
  assert.match(dropNotice('shared'), /local terminals/);
});

test('every dropText error has a notice to show', async () => {
  const { DROP_ERROR_NOTICES, dropText } = await load();

  for (const [paths, shell] of [[[''], '/bin/zsh'], [['/tmp/a\nb'], '/bin/zsh'], [['C:\\%OS%'], 'cmd.exe']]) {
    const { error } = dropText(paths, shell);
    assert.equal(typeof DROP_ERROR_NOTICES[error], 'string');
  }
  assert.doesNotMatch(DROP_ERROR_NOTICES['unsafe-name'], /control characters/);
});

test('drops before attach resolves say the terminal is still starting', async () => {
  const { DROP_ERROR_NOTICES, shellDropError } = await load();

  assert.equal(shellDropError(null, false), 'starting');
  assert.match(DROP_ERROR_NOTICES.starting, /still starting/);
});

test('drops on a terminal attach left without a shell say there is no shell', async () => {
  const { DROP_ERROR_NOTICES, shellDropError } = await load();

  assert.equal(shellDropError(null, true), 'no-shell');
  assert.equal(typeof DROP_ERROR_NOTICES['no-shell'], 'string');
});

test('drops on an attached shell have no shell error', async () => {
  const { shellDropError } = await load();

  assert.equal(shellDropError('/bin/zsh', true), null);
});

for (const name of ['sh', 'bash', 'zsh', 'dash', 'ksh']) {
  const shell = findShell(name);
  test(`POSIX-quoted paths reach ${name} as one literal argument`, { skip: !shell && `${name} not installed` }, async () => {
    const { quotePath } = await load();

    for (const original of HOSTILE_POSIX_PATHS) {
      const output = execFileSync(shell, ['-c', `printf '%s' ${quotePath(original, 'posix')}`], {
        encoding: 'utf8',
        env: { ...process.env, LC_ALL: 'en_US.UTF-8' },
      });
      assert.equal(output, original);
    }
  });
}
