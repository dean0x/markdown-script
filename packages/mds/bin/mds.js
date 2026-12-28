#!/usr/bin/env node
// The `mds` command: start the program of the installed platform package.
// Only the standard library, and no other file of this package.

import { spawn } from 'node:child_process';
import { closeSync, openSync, readSync } from 'node:fs';
import { createRequire } from 'node:module';
import { constants } from 'node:os';
import { dirname, join } from 'node:path';
import { isatty } from 'node:tty';

// The platform packages of each system. On Linux, the gnu and the musl package
// carry the same static program, so each of the two is correct.
const PACKAGES = {
  'darwin-arm64': ['darwin-arm64'],
  'darwin-x64': ['darwin-x64'],
  'linux-arm64': ['linux-arm64-gnu', 'linux-arm64-musl'],
  'linux-x64': ['linux-x64-gnu', 'linux-x64-musl'],
  'win32-x64': ['win32-x64-msvc'],
};

// The exit code of the program for a file that it cannot read.
const NO_PROGRAM = 2;
const CARGO = 'cargo install mds-cli';

function resolveManifest(from, name) {
  try {
    return createRequire(from).resolve(`${name}/package.json`);
  } catch (err) {
    if (err.code !== 'MODULE_NOT_FOUND') throw err;
    return undefined;
  }
}

const isMusl = () => process.report.getReport().header.glibcVersionRuntime === undefined;

// Look from the folder of @mdscript/mds-napi: a strict package manager shows a
// platform package only there. Never look in PATH.
function findProgram(names) {
  const napi = resolveManifest(import.meta.url, '@mdscript/mds-napi');
  if (napi === undefined) return undefined;
  const [first, second] = names
    .map(name => resolveManifest(napi, name))
    .filter(manifest => manifest !== undefined);
  // Node looks in each parent folder too. With two packages, one can come from
  // there, so take the one that an install gets for this C library.
  const manifest = second !== undefined && isMusl() ? second : first;
  return manifest && join(dirname(manifest), process.platform === 'win32' ? 'mds.exe' : 'mds');
}

// ELF, Mach-O (one processor, more than one) and Windows.
const PROGRAM_STARTS = ['7f454c46', 'cffaedfe', 'cafebabe', '4d5a'];

// With glibc, the system gives a file that is not a program to /bin/sh, which
// can end with 0. So refuse such a file before the start.
function assertProgram(path) {
  const start = Buffer.alloc(4);
  const file = openSync(path);
  try {
    readSync(file, start);
  } finally {
    closeSync(file);
  }
  const hex = start.toString('hex');
  if (!PROGRAM_STARTS.some(known => hex.startsWith(known))) {
    throw Object.assign(new Error('not a program'), { code: 'ENOEXEC' });
  }
}

function fail(...lines) {
  process.stderr.write(`mds: ${lines.join('\n')}\n`);
  process.exitCode = NO_PROGRAM;
}

function cannotStart(program, err) {
  fail(
    `cannot start the program ${program} (${err.code}).`,
    `Install @mdscript/mds again, or install the program with Rust: ${CARGO}`,
  );
}

// End this process by the signal that ended the program.
function endBy(signal) {
  process.exitCode = 128 + constants.signals[signal];
  // Node ignores some signals, for example SIGPIPE. A listener that comes and
  // goes gives a signal its default action again. SIGKILL takes no listener.
  if (signal !== 'SIGKILL') {
    const none = () => {};
    process.on(signal, none).off(signal, none);
  }
  process.kill(process.pid, signal);
  // The signal can arrive after this line, so do not end before it.
  setTimeout(() => {}, 1000);
}

function run(program) {
  let child;
  const inTerminal = [0, 1, 2].some(fd => isatty(fd));
  // Windows has no signals: each process of a console gets Ctrl-C and the close
  // event itself, and `kill` would stop the program at once.
  const pass = signal => {
    if (process.platform !== 'win32') child.kill(signal);
  };
  // With a listener, a signal does not end this process before the program.
  const listeners = {
    // Ctrl-C in a terminal goes to each process of the group, so the program
    // has it already. A second SIGINT must not come from here.
    SIGINT: () => {
      if (!inTerminal) pass('SIGINT');
    },
    SIGTERM: () => pass('SIGTERM'),
    SIGHUP: () => pass('SIGHUP'),
    // Ctrl-Break on Windows.
    SIGBREAK: () => {},
  };
  for (const [signal, listener] of Object.entries(listeners)) process.on(signal, listener);
  const stopListening = () => {
    for (const [signal, listener] of Object.entries(listeners)) process.off(signal, listener);
  };

  try {
    assertProgram(program);
    // No shell: the arguments arrive as they are.
    child = spawn(program, process.argv.slice(2), { stdio: 'inherit' });
  } catch (err) {
    stopListening();
    cannotStart(program, err);
    return;
  }
  child.on('error', err => {
    // With a process id, the program runs, and only a signal failed.
    if (child.pid !== undefined) return;
    stopListening();
    cannotStart(program, err);
  });
  child.on('exit', (code, signal) => {
    stopListening();
    if (signal === null) process.exitCode = code;
    else endBy(signal);
  });
}

const system = `${process.platform}-${process.arch}`;
const names = PACKAGES[system]?.map(suffix => `@mdscript/mds-napi-${suffix}`);
const program = names && findProgram(names);

if (program !== undefined) {
  run(program);
} else if (names === undefined) {
  fail(`there is no mds program for this system (${system}).`, `Install it with Rust: ${CARGO}`);
} else {
  fail(
    `the mds program for this system (${system}) is not installed.`,
    `It comes in the package ${names.join(' or ')}.`,
    'An install with no optional packages (--omit=optional) does not get this package.',
    'A node_modules folder from another system does not have it.',
    'To repair this, delete node_modules and install again, with the optional packages.',
    `Or install the program with Rust: ${CARGO}`,
  );
}
