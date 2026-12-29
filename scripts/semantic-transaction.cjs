const fs = require('node:fs');
const path = require('node:path');
const { randomUUID, createHash } = require('node:crypto');

function editablePath(root, name, missing = false) {
  if (typeof name !== 'string' || name.includes('\\') || path.isAbsolute(name)
    || name.split('/').some(part => ['', '.', '..', '.git', 'node_modules'].includes(part))
    || !/\.(?:[cm]?ts|tsx)$/i.test(name) || /\.d\.[cm]?ts$/i.test(name)) {
    throw new Error(`Invalid editable path: ${name}`);
  }
  const file = path.join(root, name);
  if (missing) {
    const parent = path.dirname(file);
    if (fs.realpathSync(parent) !== parent || !fs.statSync(parent).isDirectory()
      || fs.lstatSync(file, { throwIfNoEntry: false })) {
      throw new Error(`Expected an unused path in a regular project directory: ${name}`);
    }
    return file;
  }
  const stat = fs.lstatSync(file);
  if (!stat.isFile() || stat.nlink !== 1 || fs.realpathSync(file) !== file) {
    throw new Error(`Expected a regular, unlinked project file: ${name}`);
  }
  return file;
}

function hash(value) {
  return createHash('sha256').update(value).digest('hex');
}

function durableWrite(file, text, mode) {
  const fd = fs.openSync(file, 'wx', mode);
  try {
    fs.writeFileSync(fd, text);
    fs.fchmodSync(fd, mode);
    fs.fsyncSync(fd);
  } finally {
    fs.closeSync(fd);
  }
}

const { spawnSync } = require('node:child_process');

// Keep the lock on Node's open file description. The OS releases it on exit.
function native(code, paths, fd) {
  const result = spawnSync('python3', ['-I','-B','-c',code,...paths], {
    stdio:['ignore','ignore','pipe',fd], encoding:'utf8'
  });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(result.stderr || 'Atomic exchange unavailable');
}

function exchange(entry, expected, replacement, fd) {
  const swap = () => native(`
import ctypes, os, sys
lib = ctypes.CDLL(None, use_errno=True)
a,b = map(os.fsencode, sys.argv[1:])
rc = lib.renamex_np(a,b,2) if sys.platform=="darwin" else lib.renameat2(-100,a,-100,b,2)
if rc: raise OSError(ctypes.get_errno(), "atomic file exchange failed")
`, [entry.file, entry.temp], fd);
  entry.keep = true;
  swap();
  const matches = (file,digest) => fs.lstatSync(file).isFile() && hash(fs.readFileSync(file))===digest;
  if (!matches(entry.temp,expected)) {
    if (matches(entry.file,replacement)) {
      swap();
      entry.keep = !matches(entry.temp,replacement);
    }
    throw new Error(`Source changed: ${entry.name}${entry.keep ? '; preserved '+entry.temp : ''}`);
  }
  entry.keep = false;
}

function moveFile(root, from, to, expected, lock) {
  const source = editablePath(root, from);
  const target = editablePath(root, to, true);
  const rename = (a, b) => native(`
import ctypes, os, sys
lib = ctypes.CDLL(None, use_errno=True)
a,b = map(os.fsencode, sys.argv[1:])
rc = lib.renamex_np(a,b,4) if sys.platform=="darwin" else lib.renameat2(-100,a,-100,b,1)
if rc: raise OSError(ctypes.get_errno(), "atomic file move failed")
`, [a, b], lock);
  if (hash(fs.readFileSync(source)) !== expected) throw new Error(`Source changed: ${from}`);
  rename(source, target);
  let valid = false;
  try {
    editablePath(root, to);
    valid = hash(fs.readFileSync(target)) === expected;
  } finally {
    if (!valid) rename(target, source);
  }
  if (!valid) throw new Error(`Source changed: ${from}`);
}

function transact(root, edits, journal) {
  const rollback = edits === null;
  if (rollback && !/^\.cgrx-semantic-[0-9a-f-]{36}\.json$/.test(journal)) {
    throw new Error('Expected the journal filename returned by apply.');
  }
  journal ??= `.cgrx-semantic-${randomUUID()}.json`;
  const journalPath = path.join(root, journal);
  const lock = fs.openSync(root, 'r');
  const staged = [];
  const committed = [];
  let journalReady = rollback;
  try {
    native('import fcntl; fcntl.flock(3,fcntl.LOCK_EX|fcntl.LOCK_NB)',[],lock);
    if (rollback) {
      const stat = fs.lstatSync(journalPath);
      if (!stat.isFile() || stat.nlink !== 1) throw new Error('Expected a regular journal file.');
      const saved = JSON.parse(fs.readFileSync(journalPath, 'utf8'));
      if (saved?.version !== 1 || saved.root !== root || !Array.isArray(saved.files) || !saved.files.length) {
        throw new Error('Invalid rollback journal.');
      }
      edits = saved.files;
    }
    const seen = new Set();
    let move;
    let hasMove = false;
    for (const edit of edits) {
      let name = edit.file;
      if (edit.destination !== undefined) {
        if (hasMove || typeof edit.destination !== 'string' || edit.destination === edit.file) {
          throw new Error('Invalid transaction move.');
        }
        hasMove = true;
        if (!rollback) {
          editablePath(root, edit.destination, true);
          move = [edit.file, edit.destination, edit.resultSha256];
        } else if (fs.lstatSync(path.join(root, edit.file), { throwIfNoEntry: false })) {
          editablePath(root, edit.destination, true);
        } else {
          editablePath(root, edit.file, true);
          name = edit.destination;
          move = [edit.destination, edit.file, edit.sha256];
        }
      }
      const file = editablePath(root, name);
      if (seen.has(file) || hash(edit.before) !== edit.sha256 || hash(edit.after) !== edit.resultSha256) {
        throw new Error(`Invalid transaction entry: ${edit.file}`);
      }
      seen.add(file);
      const current = fs.readFileSync(file);
      const expected = rollback ? edit.resultSha256 : edit.sha256;
      if (rollback && hash(current) === edit.sha256) continue;
      if (hash(current) !== expected) throw new Error(`Source changed: ${edit.file}`);
      const replacement = rollback ? edit.before : edit.after;
      if (edit.sha256 === edit.resultSha256) continue;
      const mode = fs.statSync(file).mode & 0o777;
      const temp = path.join(path.dirname(file), `.cgrx-semantic-${randomUUID()}.tmp`);
      const entry = { file, current, expected, replacement, mode, temp, name };
      staged.push(entry);
      durableWrite(temp, replacement, mode);
    }
    if (!rollback) {
      durableWrite(journalPath, JSON.stringify({ version: 1, root, files: edits }), 0o600);
      journalReady = true;
    }
    for (const entry of staged) {
      editablePath(root, entry.name);
      if (hash(fs.readFileSync(entry.file)) !== entry.expected) throw new Error(`Source changed: ${entry.name}`);
      exchange(entry,entry.expected,hash(entry.replacement),lock);
      committed.push(entry);
    }
    if (move) moveFile(root, ...move, lock);
    const changed = new Set(staged.map(entry => entry.name));
    if (move) for (const name of move.slice(0, 2)) changed.add(name);
    return { version: 1, journal, files: [...changed], operation: rollback ? 'rollback' : 'apply' };
  } catch (error) {
    const recoveryErrors = [];
    for (const entry of committed.reverse()) {
      try {
        editablePath(root, entry.name);
        if (hash(fs.readFileSync(entry.file)) !== hash(entry.replacement)) throw new Error(`Source changed: ${entry.name}`);
        if (hash(fs.readFileSync(entry.temp)) !== entry.expected) {
          entry.keep = true;
          throw new Error(`Displaced file changed: ${entry.temp}`);
        }
        exchange(entry,hash(entry.replacement),entry.expected,lock);
      } catch (recovery) {
        recoveryErrors.push(recovery.message);
      }
    }
    const recovery = recoveryErrors.length ? `; recovery incomplete: ${recoveryErrors.join(', ')}` : '';
    throw new Error(error.message + recovery + (journalReady ? `; journal: ${journal}` : ''));
  } finally {
    try {
      for (const entry of staged) if (!entry.keep) fs.rmSync(entry.temp, { force: true });
    } finally { fs.closeSync(lock); }
  }
}

module.exports = { transact, editablePath };
