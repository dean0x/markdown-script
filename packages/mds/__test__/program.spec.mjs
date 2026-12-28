/**
 * Tests for bin/mds.js, the `mds` command of this package.
 *
 * Each test builds an install in a temporary folder: a copy of this package,
 * `@mdscript/mds-napi` and one platform package. The program in the platform
 * package is Node itself, so no shell is necessary to start it, and the first
 * argument of a run is the script that the program does.
 */

import { test, describe, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import {
  copyFileSync, cpSync, existsSync, linkSync, mkdirSync, mkdtempSync, readFileSync, realpathSync,
  rmSync, symlinkSync, writeFileSync,
} from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { delimiter, dirname, join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

import { PROGRAM_PACKAGES } from '../../../scripts/verify-pack-contents.mjs';

const PACKAGE = join(dirname(fileURLToPath(import.meta.url)), '..');
const CTRL_C = join(PACKAGE, '__test__', 'fixtures', 'ctrl-c.py');
const WINDOWS = process.platform === 'win32';
const LIMIT_MS = 30_000;

const NO_SIGNALS = WINDOWS && 'Windows has no signal to send to a process';
const NO_PYTHON = WINDOWS
  ? 'Windows has no terminal that a test can open'
  : spawnSync('python3', ['--version'], { timeout: LIMIT_MS }).status !== 0 && 'python3 opens the terminal';

/** The system of a platform package: `linux-x64` for `…-linux-x64-musl`. */
const systemOf = name => name.replace('@mdscript/mds-napi-', '').split('-').slice(0, 2).join('-');
const NAMES = Object.keys(PROGRAM_PACKAGES);
const SYSTEMS = [...new Set(NAMES.map(systemOf))];
const HOST = `${process.platform}-${process.arch}`;
const HOST_PACKAGE = NAMES.find(name => systemOf(name) === HOST);

const SCRIPTS = {
  echo: 'process.stdout.write(JSON.stringify(process.argv.slice(2)));\n',
  exit: 'process.exitCode = Number(process.argv[2]);\n',
  // Each program is a link to one Node, so only the start name tells them apart.
  self: 'process.stdout.write(process.argv0);\n',
  die: `const signal = process.argv[2];
if (signal !== 'SIGKILL') { const none = () => {}; process.on(signal, none).off(signal, none); }
process.kill(process.pid, signal);
setTimeout(() => process.exit(9), 5000);
`,
  // Counts a signal. It stays for a moment after the first one, so that a
  // second one arrives too, and then tells the count.
  wait: `const signal = process.argv[2];
let count = 0;
process.on(signal, () => {
  count += 1;
  if (count === 1) setTimeout(() => { process.stdout.write(signal + '=' + count + '\\n'); process.exit(7); }, 500);
});
process.stdout.write('ready\\n');
setTimeout(() => process.exit(9), 10000);
`,
};

let root;
let nodeCopy;
const script = {};

before(() => {
  root = realpathSync(mkdtempSync(join(tmpdir(), 'mds-program-')));
  for (const [name, text] of Object.entries(SCRIPTS)) {
    script[name] = join(root, `${name}.mjs`);
    writeFileSync(script[name], text);
  }
});

after(() => rmSync(root, { recursive: true, force: true }));

/** Make `path` the program `source`, without a copy where the system permits. */
function place(source, path) {
  if (!WINDOWS) return symlinkSync(source, path);
  // A link needs the same drive, so make one copy in the temporary folder.
  if (source === process.execPath) {
    if (nodeCopy === undefined) {
      nodeCopy = join(root, 'node.exe');
      copyFileSync(source, nodeCopy);
    }
    return linkSync(nodeCopy, path);
  }
  return copyFileSync(source, path);
}

function writePackage(folder, name) {
  mkdirSync(folder, { recursive: true });
  writeFileSync(join(folder, 'package.json'), JSON.stringify({ name, version: '0.0.0' }));
}

/**
 * Build an install. `flat` is the layout of npm. `strict` is the layout of
 * pnpm: each package sees only its own dependencies. `parent` is the folder
 * that gets the install.
 */
function makeInstall({
  packages = [], layout = 'flat', program = path => place(process.execPath, path), napi = true, parent = root,
}) {
  const at = mkdtempSync(join(parent, 'install-'));
  const modules = join(at, 'node_modules');
  const home = name => layout === 'flat'
    ? join(modules, name)
    : join(modules, '.pnpm', name.replace('/', '+'), 'node_modules', name);
  // A junction needs no special right on Windows.
  const link = (from, name) => {
    const path = join(dirname(dirname(home(from))), name);
    mkdirSync(dirname(path), { recursive: true });
    symlinkSync(home(name), path, 'junction');
  };

  const mds = home('@mdscript/mds');
  mkdirSync(mds, { recursive: true });
  copyFileSync(join(PACKAGE, 'package.json'), join(mds, 'package.json'));
  cpSync(join(PACKAGE, 'bin'), join(mds, 'bin'), { recursive: true });

  if (napi) writePackage(home('@mdscript/mds-napi'), '@mdscript/mds-napi');
  for (const name of packages) {
    writePackage(home(name), name);
    program(join(home(name), PROGRAM_PACKAGES[name].file));
  }

  if (layout === 'strict') {
    link('@mdscript/mds', '@mdscript/mds-napi');
    for (const name of packages) link('@mdscript/mds-napi', name);
    mkdirSync(join(modules, '@mdscript'), { recursive: true });
    symlinkSync(mds, join(modules, '@mdscript', 'mds'), 'junction');
  }

  const manifest = JSON.parse(readFileSync(join(PACKAGE, 'package.json'), 'utf8'));
  return {
    at,
    mds,
    bin: join(modules, '@mdscript', 'mds', manifest.bin.mds),
    program: name => join(home(name), PROGRAM_PACKAGES[name].file),
  };
}

/** A module that makes the command see another system, for example `linux-x64` or `linux-x64-musl`. */
function asSystem(system) {
  const [platform, arch, libc] = system.split('-');
  const path = join(root, `as-${system}.mjs`);
  const header = libc === 'gnu' ? "{ glibcVersionRuntime: '2.39' }" : '{}';
  writeFileSync(path, `Object.defineProperty(process, 'platform', { value: '${platform}' });
Object.defineProperty(process, 'arch', { value: '${arch}' });
${libc === undefined ? '' : `process.report.getReport = () => ({ header: ${header} });`}
`);
  return path;
}

function run(install, args, { system, env } = {}) {
  const preload = system === undefined ? [] : ['--import', pathToFileURL(asSystem(system)).href];
  const result = spawnSync(process.execPath, [...preload, install.bin, ...args], {
    encoding: 'utf8', timeout: LIMIT_MS, killSignal: 'SIGKILL', env,
  });
  assert.equal(result.error, undefined);
  return result;
}

const outcome = ({ status, signal, stdout, stderr }) => ({ status, signal, stdout, stderr });
const clean = stdout => ({ status: 0, signal: null, stdout, stderr: '' });

const installed = (options = {}) => makeInstall({ packages: [HOST_PACKAGE], ...options });

// A system outside the seven has no package to put the test program in.
const OTHER_HOST = HOST_PACKAGE === undefined && `there is no program package for ${HOST}`;

describe('the package', () => {
  const manifest = JSON.parse(readFileSync(join(PACKAGE, 'package.json'), 'utf8'));

  test('has one command, mds, and packs its folder', () => {
    assert.deepEqual(manifest.bin, { mds: 'bin/mds.js' });
    assert.ok(manifest.files.includes('bin/'));
    assert.ok(readFileSync(join(PACKAGE, 'bin', 'mds.js'), 'utf8').startsWith('#!/usr/bin/env node'));
  });

  test('the command uses only the standard library, and nothing that downloads', () => {
    const source = readFileSync(join(PACKAGE, 'bin', 'mds.js'), 'utf8');
    const imports = [...source.matchAll(/^import .* from '([^']+)';$/gm)].map(match => match[1]);
    assert.ok(imports.length > 0);
    assert.deepEqual(imports.filter(name => !/^node:(child_process|fs|module|os|path|tty)$/.test(name)), []);
    assert.doesNotMatch(source, /\bfetch\(|\bimport\(|\brequire\(/);
  });
});

describe('the program of the platform package', { skip: OTHER_HOST }, () => {
  const ARGUMENTS = ['a b', '"quoted"', "it's", '*', '', '$HOME', '%PATH%', ';', '&', '--', '--help', 'é'];

  test('gets each argument unchanged', () => {
    const result = run(installed(), [script.echo, ...ARGUMENTS]);
    assert.deepEqual(outcome(result), clean(JSON.stringify(ARGUMENTS)));
  });

  for (const code of [0, 1, 3, 101]) {
    test(`gives its exit code ${code} to the caller`, () => {
      assert.equal(run(installed(), [script.exit, String(code)]).status, code);
    });
  }

  test('is found in the layout of pnpm, where only mds-napi sees it', () => {
    const install = installed({ layout: 'strict' });
    assert.throws(
      () => createRequire(join(install.mds, 'package.json')).resolve(`${HOST_PACKAGE}/package.json`),
      { code: 'MODULE_NOT_FOUND' },
      'control: the package of this command must not see the platform package',
    );
    assert.deepEqual(outcome(run(install, [script.echo, 'x'])), clean('["x"]'));
  });
});

describe('each system of the release', () => {
  for (const name of NAMES) {
    const skip = WINDOWS && PROGRAM_PACKAGES[name].file !== 'mds.exe'
      && 'Windows can not start a file with no .exe name';
    test(`${name} gives the program`, { skip }, () => {
      const install = makeInstall({ packages: [name] });
      const result = run(install, [script.echo, 'x'], { system: systemOf(name) });
      assert.deepEqual(outcome(result), clean('["x"]'));
    });
  }
});

// Node looks for a package in each parent folder too. The package that the
// install has for this C library must win over any package from there.
describe('with a package of the other C library in a parent folder', {
  skip: WINDOWS && 'Windows can not start a file with no .exe name',
}, () => {
  for (const own of NAMES.filter(name => name.includes('-linux-'))) {
    test(`${own} gives the program`, () => {
      const other = NAMES.find(name => name !== own && systemOf(name) === systemOf(own));
      const outside = makeInstall({ packages: [other], napi: false });
      const install = makeInstall({ packages: [own], parent: outside.at });
      const system = own.replace('@mdscript/mds-napi-', '');

      assert.ok(
        createRequire(join(install.mds, 'package.json')).resolve(`${other}/package.json`),
        'control: the install sees the package in the parent folder',
      );
      assert.deepEqual(outcome(run(install, [script.self], { system })), clean(install.program(own)));
    });
  }
});

describe('with no program', () => {
  const NO_STACK = /\n\s+at /;

  for (const system of SYSTEMS) {
    test(`on ${system}, names the system, the package, the repair and cargo`, () => {
      const result = run(makeInstall({}), ['--version'], { system });
      assert.deepEqual({ status: result.status, stdout: result.stdout }, { status: 2, stdout: '' });
      assert.match(result.stderr, new RegExp(`\\(${system}\\) is not installed`));
      for (const name of NAMES.filter(name => systemOf(name) === system)) {
        assert.ok(result.stderr.includes(name), `names ${name}`);
      }
      assert.match(result.stderr, /--omit=optional/);
      assert.match(result.stderr, /another system/);
      assert.match(result.stderr, /cargo install mds-cli/);
      assert.doesNotMatch(result.stderr, NO_STACK);
    });
  }

  test('says the same when @mdscript/mds-napi is not installed either', () => {
    const result = run(makeInstall({ napi: false }), ['--version'], { system: 'linux-x64' });
    assert.equal(result.status, 2);
    assert.match(result.stderr, /\(linux-x64\) is not installed/);
  });

  for (const system of ['linux-riscv64', 'win32-arm64', 'freebsd-x64']) {
    test(`on ${system}, says that there is no program and names cargo`, () => {
      const result = run(makeInstall({}), ['--version'], { system });
      assert.deepEqual({ status: result.status, stdout: result.stdout }, { status: 2, stdout: '' });
      assert.ok(result.stderr.includes(`no mds program for this system (${system})`), result.stderr);
      assert.match(result.stderr, /cargo install mds-cli/);
      assert.doesNotMatch(result.stderr, /--omit|not installed/);
    });
  }

  test('does not use a program mds in PATH', () => {
    const folder = mkdtempSync(join(root, 'path-'));
    place(process.execPath, join(folder, WINDOWS ? 'mds.exe' : 'mds'));
    const key = Object.keys(process.env).find(name => name.toUpperCase() === 'PATH') ?? 'PATH';
    const env = { ...process.env, [key]: `${folder}${delimiter}${process.env[key]}` };

    const control = spawnSync('mds', [script.echo, 'x'], { env, encoding: 'utf8', timeout: LIMIT_MS });
    assert.equal(control.stdout, '["x"]', 'control: the program in PATH runs');

    const result = run(makeInstall({}), [script.echo, 'x'], { env });
    assert.deepEqual({ status: result.status, stdout: result.stdout }, { status: 2, stdout: '' });
  });
});

describe('with a program that does not start', { skip: OTHER_HOST }, () => {
  const ELF = '\x7fELF';
  const cases = [
    ['is not there', () => {}, 'ENOENT', false],
    ['has no execute right', path => writeFileSync(path, ELF, { mode: 0o644 }), 'EACCES', WINDOWS && 'Windows has no execute right'],
    // A system can give such a file to a shell, which can end with 0.
    ['is not a program', path => writeFileSync(path, '\0\0\0\0', { mode: 0o755 }), 'ENOEXEC', false],
    ['is a text', path => writeFileSync(path, 'exit 0\n', { mode: 0o755 }), 'ENOEXEC', false],
    ['is empty', path => writeFileSync(path, '', { mode: 0o755 }), 'ENOEXEC', false],
  ];
  for (const [what, program, code, skip] of cases) {
    test(`says so, with no stack, when the file ${what}`, { skip }, () => {
      const install = installed({ program });
      const result = run(install, ['--version']);
      assert.deepEqual({ status: result.status, stdout: result.stdout }, { status: 2, stdout: '' });
      assert.match(result.stderr, new RegExp(`^mds: cannot start the program .+ \\(${code}\\)\\.`));
      assert.ok(result.stderr.includes(PROGRAM_PACKAGES[HOST_PACKAGE].file));
      assert.match(result.stderr, /cargo install mds-cli/);
      assert.doesNotMatch(result.stderr, /\n\s+at /);
    });
  }
});

describe('signals', { skip: NO_SIGNALS || OTHER_HOST }, () => {
  for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP', 'SIGKILL', 'SIGPIPE']) {
    test(`a program that ends by ${signal} ends the command by ${signal}`, () => {
      const result = run(installed(), [script.die, signal]);
      assert.deepEqual({ status: result.status, signal: result.signal }, { status: null, signal });
    });
  }

  /** Send `signal` to the command only, with no terminal, and wait for both. */
  function sendTo(install, signal) {
    return new Promise((resolve, reject) => {
      // A group of its own, so that the time limit stops the program too.
      const command = spawn(process.execPath, [install.bin, script.wait, signal], {
        stdio: ['ignore', 'pipe', 'pipe'], detached: true,
      });
      const limit = setTimeout(() => process.kill(-command.pid, 'SIGKILL'), LIMIT_MS);
      let shown = '';
      let sent = false;
      command.stdout.on('data', chunk => {
        shown += chunk;
        if (!sent && shown.includes('ready')) {
          sent = true;
          command.kill(signal);
        }
      });
      command.on('error', reject);
      command.on('close', (status, end) => {
        clearTimeout(limit);
        resolve({ status, end, shown });
      });
    });
  }

  // The program ends with 7 after a moment: the command waits for it.
  for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) {
    test(`with no terminal, ${signal} reaches the program one time`, async () => {
      assert.deepEqual(await sendTo(installed(), signal), { status: 7, end: null, shown: `ready\n${signal}=1\n` });
    });
  }

  test('in a terminal, Ctrl-C reaches the program one time and the command waits', { skip: NO_PYTHON }, () => {
    const install = installed();
    const result = spawnSync('python3', [CTRL_C, process.execPath, install.bin, script.wait, 'SIGINT'], {
      encoding: 'utf8', timeout: LIMIT_MS, killSignal: 'SIGKILL',
    });
    assert.equal(result.error, undefined);
    assert.match(result.stdout, /SIGINT=1\r\n$/, result.stderr);
    assert.equal(result.status, 7);
  });
});

// The build of this repository, if there is one. The js job of ci.yml makes it.
const BUILT = ['release', 'debug']
  .map(profile => join(PACKAGE, '..', '..', 'target', profile, WINDOWS ? 'mds.exe' : 'mds'))
  .find(path => existsSync(path));

describe('the mds program of this repository', { skip: (BUILT === undefined && 'no build in target/') || OTHER_HOST }, () => {
  // macOS can need minutes to start a new program the first time.
  const FIRST_START_MS = 180_000;

  test('gives the same output and exit code through the command', () => {
    const install = installed({ program: path => place(BUILT, path) });
    const page = join(install.at, 'page.mds');
    writeFileSync(page, 'Hello {{name}}\n');
    const options = { cwd: install.at, encoding: 'utf8', timeout: FIRST_START_MS, killSignal: 'SIGKILL' };

    for (const args of [['--version'], ['build', 'page.mds', '--set', 'name=a b', '-o', '-'], ['check', 'none.mds']]) {
      const direct = spawnSync(BUILT, args, options);
      const command = spawnSync(process.execPath, [install.bin, ...args], options);
      assert.equal(direct.error, undefined);
      assert.deepEqual(outcome(command), outcome(direct), args.join(' '));
    }
  });
});
