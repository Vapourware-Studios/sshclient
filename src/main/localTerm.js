const os = require('os');
const crypto = require('crypto');
const pty = require('node-pty');
const { defaultShell } = require('./shell');

const sessions = new Map();

const MAX_HISTORY_CHARS = 200000;

function connect(config = {}, handlers = {}) {
  const { onData, onClose, onError } = handlers;
  const sessionId = crypto.randomUUID();
  const shell = config.shell || defaultShell();
  const cwd = config.cwd || os.homedir();

  const shellArgs = process.platform === 'win32' ? [] : ['-l'];

  const term = pty.spawn(shell, shellArgs, {
    name: 'xterm-256color',
    cols: config.cols || 80,
    rows: config.rows || 24,
    cwd,
    env: process.env,
  });

  // The renderer quotes dropped file paths for this shell, so it is handed
  // back on attach.
  const session = { term, shell, history: [], historyLength: 0, seq: 0, attached: false, disconnecting: false };
  sessions.set(sessionId, session);

  term.onData((text) => {
    session.seq += 1;
    session.history.push(text);
    session.historyLength += text.length;
    while (session.history.length > 1 && session.historyLength > MAX_HISTORY_CHARS) {
      session.historyLength -= session.history[0].length;
      session.history.shift();
    }
    if (session.attached) onData?.(sessionId, text, session.seq);
  });

  term.onExit(({ exitCode }) => {
    sessions.delete(sessionId);
    if (exitCode !== 0 && !session.disconnecting) {
      onError?.(sessionId, new Error(`Shell exited with code ${exitCode}`));
    }
    onClose?.(sessionId, { reason: 'closed', exitCode });
  });

  return sessionId;
}

function write(sessionId, data) {
  sessions.get(sessionId)?.term?.write(data);
}

function resize(sessionId, cols, rows) {
  if (cols > 0 && rows > 0) sessions.get(sessionId)?.term?.resize(cols, rows);
}

function attach(sessionId) {
  const session = sessions.get(sessionId);
  if (!session) return { backlog: '', lastSeq: 0, shell: null };
  session.attached = true;
  return { backlog: session.history.join(''), lastSeq: session.seq, shell: session.shell };
}

function disconnect(sessionId) {
  const session = sessions.get(sessionId);
  if (session) {
    session.disconnecting = true;
    session.term.kill();
    sessions.delete(sessionId);
  }
}

module.exports = { connect, write, resize, attach, disconnect };
