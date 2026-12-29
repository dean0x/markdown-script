/**
 * Tests for scripts/verify-pack-contents.mjs
 *
 * The gate's exported pure helpers are unit-tested directly against fake
 * npm-pack listings and a fake file reader — no real `npm pack` invocation is
 * needed for these cases, so this spec is hermetic and does not require a
 * built workspace. The real-tree check (the gate script run against the
 * actual, already-built packages) lives in the `js` CI job's
 * "Pack-contents gate (no source maps)" step, which runs after the
 * packages are built.
 */

import { test, describe } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { deflateRawSync, gunzipSync, gzipSync } from 'node:zlib';

import {
  PROGRAM_PACKAGES,
  checkProgramTarballs,
  checkProgramWheel,
  readProgramHeader,
  WORKSPACES,
  findMapEntries,
  resolveSafePath,
  findTrailerHits,
  isTrailerCandidate,
  summarize,
} from '../verify-pack-contents.mjs';

// ---------------------------------------------------------------------------
// findMapEntries — planted positive control
// ---------------------------------------------------------------------------
describe('findMapEntries', () => {
  test('a planted .map entry in an otherwise clean listing is found', () => {
    const listing = {
      files: [
        { path: 'index.js' },
        { path: 'index.d.ts' },
        { path: 'index.js.map' },
      ],
    };
    assert.deepEqual(findMapEntries(listing), ['index.js.map']);
  });

  test('a clean listing with no .map entries returns empty', () => {
    const listing = { files: [{ path: 'index.js' }, { path: 'index.d.ts' }] };
    assert.deepEqual(findMapEntries(listing), []);
  });

  test('a .d.ts.map entry is also found (not just .js.map)', () => {
    const listing = { files: [{ path: 'index.d.ts.map' }] };
    assert.deepEqual(findMapEntries(listing), ['index.d.ts.map']);
  });
});

// ---------------------------------------------------------------------------
// resolveSafePath — traversal guard
// ---------------------------------------------------------------------------
describe('resolveSafePath', () => {
  test('a normal relative path resolves inside the workspace directory', () => {
    const dir = '/repo/packages/mds';
    assert.equal(resolveSafePath(dir, 'dist/index.js'), '/repo/packages/mds/dist/index.js');
  });

  test('a traversal path escaping the workspace directory is rejected', () => {
    const dir = '/repo/packages/mds';
    assert.equal(resolveSafePath(dir, '../../etc/passwd'), null);
  });

  test('the workspace directory itself resolves (empty-ish relative path)', () => {
    const dir = '/repo/packages/mds';
    assert.equal(resolveSafePath(dir, '.'), dir);
  });
});

// ---------------------------------------------------------------------------
// findTrailerHits — planted positive control via a fake readFn
// ---------------------------------------------------------------------------
describe('findTrailerHits', () => {
  test('a planted sourceMappingURL trailer is found via the injected reader', () => {
    const entries = [
      { workspace: '@mdscript/fake', workspaceDir: '/repo/packages/fake', path: 'dist/index.js' },
      { workspace: '@mdscript/fake', workspaceDir: '/repo/packages/fake', path: 'dist/clean.js' },
    ];
    const fakeContent = new Map([
      ['/repo/packages/fake/dist/index.js', 'const x = 1;\n//# sourceMappingURL=index.js.map\n'],
      ['/repo/packages/fake/dist/clean.js', 'const x = 1;\n'],
    ]);
    const readFn = (absPath) => fakeContent.get(absPath);
    const hits = findTrailerHits(entries, readFn);
    assert.deepEqual(hits, [{ workspace: '@mdscript/fake', path: 'dist/index.js' }]);
  });

  test('no hits when no file contains a trailer', () => {
    const entries = [{ workspace: '@mdscript/fake', workspaceDir: '/repo/packages/fake', path: 'dist/clean.js' }];
    const readFn = () => 'const x = 1;\n';
    assert.deepEqual(findTrailerHits(entries, readFn), []);
  });

  test('a traversal-escaping path is reported as a hit with a reason, never read', () => {
    const entries = [{ workspace: '@mdscript/fake', workspaceDir: '/repo/packages/fake', path: '../../etc/passwd' }];
    let readCalled = false;
    const readFn = () => { readCalled = true; return 'irrelevant'; };
    const hits = findTrailerHits(entries, readFn);
    assert.equal(readCalled, false, 'readFn must not be invoked for an escaping path');
    assert.equal(hits.length, 1);
    assert.equal(hits[0].path, '../../etc/passwd');
    assert.ok(hits[0].reason.includes('escapes'));
  });
});

// ---------------------------------------------------------------------------
// isTrailerCandidate — extension filter
// ---------------------------------------------------------------------------
describe('isTrailerCandidate', () => {
  test('accepts js/cjs/mjs/d.ts/d.cts/d.mts', () => {
    for (const p of ['x.js', 'x.cjs', 'x.mjs', 'x.d.ts', 'x.d.cts', 'x.d.mts']) {
      assert.equal(isTrailerCandidate(p), true, `expected ${p} to be a candidate`);
    }
  });

  test('rejects unrelated extensions', () => {
    for (const p of ['x.wasm', 'x.json', 'x.md', 'x.map']) {
      assert.equal(isTrailerCandidate(p), false, `expected ${p} to NOT be a candidate`);
    }
  });
});

// ---------------------------------------------------------------------------
// summarize — non-vacuity floors and success/failure shape
// ---------------------------------------------------------------------------
describe('summarize', () => {
  const totals = { packageCount: 8, fileCount: 100, mapHits: [], trailerHits: [] };

  // A nested notice or a backup does not replace the root NOTICE (#136).
  for (const [paths, missing, message] of [
    [['LICENSE', 'NOTICE'], [], 'pack-contents gate: 8 packages, 100 files, 0 maps'],
    [['LICENSE', 'doc/NOTICE', 'NOTICE.bak'], ['NOTICE'], '@mdscript/mds-wasm: missing required file "NOTICE"'],
    [['NOTICE'], ['LICENSE'], '@mdscript/mds-wasm: missing required file "LICENSE"'],
  ]) {
    // The pack check reports each absent root file: LICENSE or NOTICE (#136).
    test(`the WASM pack with ${paths.join(', ')} reports ${missing.join(', ') || 'no missing files'}`, async () => {
      const { findMissingRequired } = await import('../verify-pack-contents.mjs');
      const workspace = '@mdscript/mds-wasm';
      const listing = { files: paths.map(path => ({ path })) };
      assert.equal(typeof findMissingRequired, 'function', 'the pack gate must check required files');
      assert.deepEqual(findMissingRequired(workspace, listing), missing);
      assert.deepEqual(summarize(totals, missing.map(path => ({ workspace, path }))), {
        ok: missing.length === 0, message,
      });
    });
  }

  for (const [paths, missing] of [
    [['package.json', 'dist/node.js', 'bin/mds.js'], []],
    [['package.json', 'dist/node.js', 'dist/bin/mds.js'], ['bin/mds.js']],
  ]) {
    test(`the @mdscript/mds pack with ${paths.join(', ')} reports ${missing.join(', ') || 'no missing files'}`, async () => {
      const { findMissingRequired } = await import('../verify-pack-contents.mjs');
      const listing = { files: paths.map(path => ({ path })) };
      assert.deepEqual(findMissingRequired('@mdscript/mds', listing), missing);
    });
  }

  test('a run without the missing-file list fails (#136)', () => {
    assert.deepEqual(summarize(totals), {
      ok: false, message: 'the list of missing required files must be an array',
    });
  });

  test('a run with a non-array missing-file list fails (#136)', () => {
    assert.deepEqual(summarize(totals, ''), {
      ok: false, message: 'the list of missing required files must be an array',
    });
  });

  test('a clean run with real counts passes and reports 0 maps', () => {
    const result = summarize(totals, []);
    assert.equal(result.ok, true);
    assert.match(result.message, /^pack-contents gate: 8 packages, 100 files, 0 maps$/);
  });

  test('any mapHits entry fails regardless of floors', () => {
    const result = summarize({
      packageCount: 8,
      fileCount: 100,
      mapHits: [{ workspace: '@mdscript/mds', path: 'dist/index.js.map' }],
      trailerHits: [],
    }, []);
    assert.equal(result.ok, false);
    assert.match(result.message, /@mdscript\/mds: ships dangling source map "dist\/index\.js\.map"/);
  });

  test('any trailerHits entry fails regardless of floors', () => {
    const result = summarize({
      packageCount: 8,
      fileCount: 100,
      mapHits: [],
      trailerHits: [{ workspace: '@mdscript/mds', path: 'dist/index.js' }],
    }, []);
    assert.equal(result.ok, false);
    assert.match(result.message, /@mdscript\/mds: "dist\/index\.js" contains a sourceMappingURL trailer/);
  });

  test('the package-count floor trips on too few packages', () => {
    const result = summarize({ packageCount: 3, fileCount: 100, mapHits: [], trailerHits: [] }, []);
    assert.equal(result.ok, false);
    assert.match(result.message, /non-vacuity floor: expected >= 8 packages, checked 3/);
  });

  test('the file-count floor trips on too few files', () => {
    const result = summarize({ packageCount: 8, fileCount: 2, mapHits: [], trailerHits: [] }, []);
    assert.equal(result.ok, false);
    assert.match(result.message, /non-vacuity floor: expected >= \d+ files, checked 2/);
  });
});

// ---------------------------------------------------------------------------
// WORKSPACES — golden set (all 8 publishable packages)
// ---------------------------------------------------------------------------
describe('WORKSPACES', () => {
  test('lists exactly the 8 publishable packages', () => {
    assert.deepEqual(WORKSPACES, [
      '@mdscript/mds',
      '@mdscript/mds-wasm',
      '@mdscript/bundler-utils',
      '@mdscript/vite-plugin',
      '@mdscript/rollup-plugin',
      '@mdscript/webpack-loader',
      '@mdscript/rspack-loader',
      '@mdscript/mds-napi',
    ]);
  });
});

// ---------------------------------------------------------------------------
// The mds program in the seven platform packages
// ---------------------------------------------------------------------------

// Minimal headers: only the fields that the check reads.
function elf(machine) {
  const data = Buffer.alloc(64);
  data.set([0x7f, 0x45, 0x4c, 0x46, 2, 1]);
  data.writeUInt16LE(machine, 18);
  return data;
}
function macho(cpu, fileType = 2) {
  const data = Buffer.alloc(32);
  data.writeUInt32LE(0xfeedfacf, 0);
  data.writeUInt32LE(cpu, 4);
  data.writeUInt32LE(fileType, 12);
  return data;
}
function pe(machine) {
  const data = Buffer.alloc(256);
  data.write('MZ', 0);
  data.writeUInt32LE(128, 0x3c);
  data.write('PE\0\0', 128);
  data.writeUInt16LE(machine, 132);
  return data;
}

const ELF_X64 = elf(0x3e);
const ELF_ARM64 = elf(0xb7);
const MACHO_X64 = macho(0x01000007);
const MACHO_ARM64 = macho(0x0100000c);
const PE_X64 = pe(0x8664);
const PROGRAMS = {
  'darwin-arm64': ['mds', MACHO_ARM64],
  'darwin-x64': ['mds', MACHO_X64],
  'linux-x64-gnu': ['mds', ELF_X64],
  'linux-x64-musl': ['mds', ELF_X64],
  'linux-arm64-gnu': ['mds', ELF_ARM64],
  'linux-arm64-musl': ['mds', ELF_ARM64],
  'win32-x64-msvc': ['mds.exe', PE_X64],
};

// A ustar writer, so that a case controls the mode and the entry type.
function tgz(entries) {
  const blocks = [];
  for (const { path, data, mode = 0o644, type = '0' } of entries) {
    const header = Buffer.alloc(512);
    header.write(path, 0);
    header.write(mode.toString(8).padStart(7, '0'), 100);
    header.write(data.length.toString(8).padStart(11, '0'), 124);
    header.write(type, 156);
    header.write('ustar\x0000', 257);
    blocks.push(header, data, Buffer.alloc((512 - (data.length % 512)) % 512));
  }
  return gzipSync(Buffer.concat([...blocks, Buffer.alloc(1024)]));
}

function platformTarball(platform, program = {}) {
  const [file, data] = PROGRAMS[platform];
  const manifest = Buffer.from(JSON.stringify({ name: `@mdscript/mds-napi-${platform}` }));
  const entry = program === null ? [] : [{ path: `package/${file}`, data, mode: 0o755, ...program }];
  return { file: `${platform}.tgz`, data: tgz([{ path: 'package/package.json', data: manifest }, ...entry]) };
}

// The seven good tarballs, with the one of `platform` replaced.
function tarballs(platform, replacement) {
  return Object.keys(PROGRAMS).flatMap(name => {
    if (name !== platform) return [platformTarball(name)];
    return replacement === null ? [] : [replacement];
  });
}

describe('readProgramHeader', () => {
  test('reads the system and the processor from the file header', () => {
    assert.deepEqual(readProgramHeader(ELF_X64), { format: 'ELF', machine: 'x64' });
    assert.deepEqual(readProgramHeader(ELF_ARM64), { format: 'ELF', machine: 'arm64' });
    assert.deepEqual(readProgramHeader(MACHO_X64), { format: 'Mach-O', machine: 'x64' });
    assert.deepEqual(readProgramHeader(MACHO_ARM64), { format: 'Mach-O', machine: 'arm64' });
    assert.deepEqual(readProgramHeader(PE_X64), { format: 'PE', machine: 'x64' });
    assert.deepEqual(readProgramHeader(pe(0xaa64)), { format: 'PE', machine: 'arm64' });
  });

  test('gives null for a file that is not a program', () => {
    const outside = pe(0x8664);
    outside.writeUInt32LE(0xfffffff0, 0x3c);
    for (const data of [
      Buffer.alloc(0), Buffer.from('#!/bin/sh\nexit 0\n'.repeat(8)), ELF_X64.subarray(0, 12),
      macho(0x0100000c, 6), outside,
    ]) {
      assert.equal(readProgramHeader(data), null);
    }
  });
});

describe('checkProgramTarballs', () => {
  test('knows the seven platform packages of the loader', () => {
    assert.deepEqual(
      Object.keys(PROGRAM_PACKAGES).sort(),
      Object.keys(PROGRAMS).map(name => `@mdscript/mds-napi-${name}`).sort(),
    );
  });

  test('passes when each package has its program', () => {
    assert.deepEqual(checkProgramTarballs(tarballs()), []);
  });

  test('fails when a package has no program', () => {
    const set = tarballs('linux-x64-musl', platformTarball('linux-x64-musl', null));
    assert.deepEqual(checkProgramTarballs(set), ['@mdscript/mds-napi-linux-x64-musl: the package has no program "mds"']);
  });

  test('fails when the program has no execute right', () => {
    for (const mode of [0o644, 0o744]) {
      const set = tarballs('darwin-x64', platformTarball('darwin-x64', { mode }));
      assert.deepEqual(checkProgramTarballs(set), [
        `@mdscript/mds-napi-darwin-x64: "mds" has no execute right (mode ${mode.toString(8)})`,
      ]);
    }
  });

  for (const [platform, data, found] of [
    ['linux-arm64-gnu', ELF_X64, 'ELF x64'],
    ['linux-x64-musl', MACHO_X64, 'Mach-O x64'],
    ['darwin-x64', MACHO_ARM64, 'Mach-O arm64'],
    ['win32-x64-msvc', ELF_X64, 'ELF x64'],
    ['win32-x64-msvc', pe(0xaa64), 'PE arm64'],
    ['darwin-arm64', Buffer.from('#!/bin/sh\nexit 0\n'), 'not a program'],
  ]) {
    test(`fails when ${platform} has a file that is ${found}`, () => {
      const set = tarballs(platform, platformTarball(platform, { data }));
      const problems = checkProgramTarballs(set);
      assert.equal(problems.length, 1, problems.join('\n'));
      assert.match(problems[0], new RegExp(`^@mdscript/mds-napi-${platform}: "mds(\\.exe)?" is ${found}, not `));
    });
  }

  test('fails when the program is a link', () => {
    const set = tarballs('linux-x64-gnu', platformTarball('linux-x64-gnu', { type: '2', data: Buffer.alloc(0) }));
    assert.deepEqual(checkProgramTarballs(set), ['@mdscript/mds-napi-linux-x64-gnu: "mds" is not a regular file']);
  });

  test('fails when the program is in a package two times', () => {
    // npm keeps the last one, so the first one must not pass the check for it.
    const [file, data] = PROGRAMS['darwin-arm64'];
    const good = { path: `package/${file}`, data, mode: 0o755 };
    const manifest = Buffer.from(JSON.stringify({ name: '@mdscript/mds-napi-darwin-arm64' }));
    const twice = tgz([{ path: 'package/package.json', data: manifest }, good, { ...good, data: ELF_X64 }]);
    const set = tarballs('darwin-arm64', { file: 'twice.tgz', data: twice });
    assert.deepEqual(checkProgramTarballs(set), ['@mdscript/mds-napi-darwin-arm64: "mds" is in the package 2 times']);
  });

  test('fails when a platform tarball is absent or there are two', () => {
    assert.deepEqual(checkProgramTarballs(tarballs('win32-x64-msvc', null)), [
      '@mdscript/mds-napi-win32-x64-msvc: no tarball',
    ]);
    assert.deepEqual(checkProgramTarballs([...tarballs(), platformTarball('darwin-arm64')]), [
      '@mdscript/mds-napi-darwin-arm64: more than one tarball',
    ]);
    assert.equal(checkProgramTarballs([]).length, 7);
  });

  test('throws for a file that is not a package tarball', () => {
    // A tar file that stops after an entry, with no end block.
    const cut = gzipSync(gunzipSync(platformTarball('darwin-arm64').data).subarray(0, -1024));
    for (const data of [Buffer.from('not gzip'), gzipSync(Buffer.alloc(2048, 1)), tgz([]), cut]) {
      assert.throws(() => checkProgramTarballs([{ file: 'bad.tgz', data }]), /bad\.tgz/);
    }
  });
});

// npm makes these tarballs, so this also proves that npm keeps the execute right.
describe('verify-pack-contents.mjs --programs', () => {
  const script = fileURLToPath(new URL('../verify-pack-contents.mjs', import.meta.url));
  const run = (command, args, options = {}) => {
    const result = spawnSync(command, args, { encoding: 'utf8', timeout: 120_000, killSignal: 'SIGKILL', ...options });
    assert.ifError(result.error);
    return result;
  };

  function packed(t, modeOf = () => 0o755) {
    const root = mkdtempSync(join(tmpdir(), 'pack-programs-'));
    t.after(() => rmSync(root, { recursive: true }));
    const out = join(root, 'out');
    mkdirSync(out);
    const dirs = Object.entries(PROGRAMS).map(([platform, [file, data]]) => {
      const dir = join(root, platform);
      mkdirSync(dir);
      writeFileSync(join(dir, 'package.json'), JSON.stringify({
        name: `@mdscript/mds-napi-${platform}`, version: '1.2.3', files: [file],
      }));
      writeFileSync(join(dir, file), data);
      chmodSync(join(dir, file), modeOf(platform));
      return dir;
    });
    const pack = run('npm', ['pack', '--ignore-scripts', '--pack-destination', out, ...dirs]);
    assert.equal(pack.status, 0, pack.stderr);
    return out;
  }

  test('passes on the tarballs of npm pack', t => {
    const { status, stdout, stderr } = run(process.execPath, [script, '--programs'], { cwd: packed(t) });
    assert.equal(status, 0, stdout + stderr);
    assert.match(stdout, /7 platform packages/);
  });

  test('exits 1 when one program lost its execute right', t => {
    const cwd = packed(t, platform => (platform === 'linux-arm64-musl' ? 0o644 : 0o755));
    const { status, stderr } = run(process.execPath, [script, '--programs'], { cwd });
    assert.equal(status, 1, stderr);
    assert.match(stderr, /mds-napi-linux-arm64-musl: "mds" has no execute right/);
  });

  test('exits 1 in a folder with no tarball, and 2 when it cannot do the check', t => {
    const cwd = mkdtempSync(join(tmpdir(), 'pack-programs-'));
    t.after(() => rmSync(cwd, { recursive: true }));
    const status = (...args) => run(process.execPath, [script, ...args], { cwd }).status;
    assert.equal(status('--programs'), 1);
    assert.equal(status('--program'), 2);
    assert.equal(status('--programs', '.'), 2);
    writeFileSync(join(cwd, 'bad.tgz'), 'not gzip');
    assert.equal(status('--programs'), 2);
  });
});

// ---------------------------------------------------------------------------
// The mds program in a Python wheel
// ---------------------------------------------------------------------------

// A zip writer, so that a case controls the mode and the method of each entry.
function zip(entries) {
  const locals = [];
  const central = [];
  let offset = 0;
  for (const { path, data, mode = 0o644, method = 8 } of entries) {
    const name = Buffer.from(path);
    const packed = method === 8 ? deflateRawSync(data) : data;
    const local = Buffer.alloc(30);
    local.writeUInt32LE(0x04034b50, 0);
    local.writeUInt16LE(method, 8);
    local.writeUInt32LE(packed.length, 18);
    local.writeUInt32LE(data.length, 22);
    local.writeUInt16LE(name.length, 26);
    const record = Buffer.alloc(46);
    record.writeUInt32LE(0x02014b50, 0);
    record.writeUInt16LE((3 << 8) | 20, 4);
    record.writeUInt16LE(method, 10);
    record.writeUInt32LE(packed.length, 20);
    record.writeUInt32LE(data.length, 24);
    record.writeUInt16LE(name.length, 28);
    record.writeUInt32LE(((0o100000 | mode) << 16) >>> 0, 38);
    record.writeUInt32LE(offset, 42);
    locals.push(local, name, packed);
    central.push(record, name);
    offset += 30 + name.length + packed.length;
  }
  const directory = Buffer.concat(central);
  const end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50, 0);
  end.writeUInt16LE(entries.length, 8);
  end.writeUInt16LE(entries.length, 10);
  end.writeUInt32LE(directory.length, 12);
  end.writeUInt32LE(offset, 16);
  return Buffer.concat([...locals, directory, end]);
}

const WHEEL_TARGETS = {
  'aarch64-apple-darwin': ['mds', MACHO_ARM64],
  'x86_64-apple-darwin': ['mds', MACHO_X64],
  'x86_64-unknown-linux-gnu': ['mds', ELF_X64],
  'x86_64-unknown-linux-musl': ['mds', ELF_X64],
  'aarch64-unknown-linux-gnu': ['mds', ELF_ARM64],
  'aarch64-unknown-linux-musl': ['mds', ELF_ARM64],
  'x86_64-pc-windows-msvc': ['mds.exe', PE_X64],
};
const NOTICE = Buffer.from('notices\nmusl as a whole is licensed under the following standard MIT license:\n');
const SCRIPTS = 'markdown_script-1.2.3.data/scripts';
const NOTICE_PATH = 'markdown_script-1.2.3.dist-info/licenses/NOTICE';

// A good wheel for `target`. `program` and `notice` replace parts of the entry,
// or take it away with null.
function wheel(target, { program = {}, notice = {}, extra = [] } = {}) {
  const [file, data] = WHEEL_TARGETS[target];
  const mode = file.endsWith('.exe') ? 0o644 : 0o755;
  return zip([
    { path: 'markdown_script/__init__.py', data: Buffer.from('x = 1\n') },
    ...(program === null ? [] : [{ path: `${SCRIPTS}/${file}`, data, mode, ...program }]),
    ...(notice === null ? [] : [{ path: NOTICE_PATH, data: NOTICE, ...notice }]),
    ...extra,
  ]);
}

describe('checkProgramWheel', () => {
  const check = (target, change) => checkProgramWheel(wheel(target, change), target, NOTICE);

  test('accepts the wheel of each target, packed or stored', () => {
    for (const target of Object.keys(WHEEL_TARGETS)) {
      assert.deepEqual(check(target), [], target);
      assert.deepEqual(check(target, { program: { method: 0 } }), [], `${target}, stored`);
    }
  });

  const linux = 'x86_64-unknown-linux-gnu';
  for (const [name, change, expected] of [
    ['no program', { program: null }, 'the wheel has no program'],
    ['a second file in the scripts folder', { extra: [{ path: `${SCRIPTS}/other`, data: ELF_X64, mode: 0o755 }] },
      'the wheel has 2 files in its scripts folder; only "mds" can be there'],
    ['another file name', { program: { path: `${SCRIPTS}/mds-cli` } },
      'the program of the wheel is "mds-cli", not "mds"'],
    ['no execute right', { program: { mode: 0o644 } }, '"mds" has no execute right (mode 100644)'],
    ['another processor', { program: { data: ELF_ARM64 } }, '"mds" is ELF arm64, not ELF x64'],
    ['another system', { program: { data: MACHO_X64 } }, '"mds" is Mach-O x64, not ELF x64'],
    ['a script', { program: { data: Buffer.from('#!/bin/sh\n') } }, '"mds" is not a program, not ELF x64'],
    ['no NOTICE', { notice: null }, 'the wheel has no NOTICE'],
    ['another NOTICE', { notice: { data: Buffer.from('other\n') } }, 'the NOTICE of the wheel is not the NOTICE of the repository'],
  ]) {
    test(`rejects a wheel with ${name}`, () => {
      assert.deepEqual(check(linux, change), [expected]);
    });
  }

  test('a Linux wheel needs the license of musl in its NOTICE', () => {
    const bare = Buffer.from('notices\n');
    const notice = { data: bare };
    assert.deepEqual(checkProgramWheel(wheel(linux, { notice }), linux, bare),
      ['the Linux program contains musl, and the NOTICE of the wheel does not have its license']);
    const mac = 'aarch64-apple-darwin';
    assert.deepEqual(checkProgramWheel(wheel(mac, { notice }), mac, bare), []);
  });

  test('a file that is not a zip file, or a cut one, is an error and not a result', () => {
    const good = wheel(linux);
    for (const data of [Buffer.alloc(0), Buffer.from('not a wheel'.repeat(10)), good.subarray(0, good.length - 1),
      Buffer.concat([good.subarray(0, 40), good.subarray(-22)])]) {
      assert.throws(() => checkProgramWheel(data, linux, NOTICE), /zip/);
    }
  });

  test('an unknown target is an error', () => {
    assert.throws(() => checkProgramWheel(wheel(linux), 'riscv64-unknown-linux-gnu', NOTICE), /target/);
  });
});

describe('--wheel', () => {
  const script = fileURLToPath(new URL('../verify-pack-contents.mjs', import.meta.url));
  const notice = readFileSync(new URL('../../crates/mds-python/NOTICE', import.meta.url));
  const target = 'aarch64-apple-darwin';

  // Run the gate in a scratch folder that holds `files`.
  function gate(t, files, args = ['--wheel', target]) {
    const dir = mkdtempSync(join(tmpdir(), 'wheel-gate-'));
    t.after(() => rmSync(dir, { recursive: true }));
    for (const [name, data] of Object.entries(files)) writeFileSync(join(dir, name), data);
    const result = spawnSync(process.execPath, [script, ...args], {
      cwd: dir, encoding: 'utf8', timeout: 60_000, killSignal: 'SIGKILL',
    });
    assert.ifError(result.error);
    return result;
  }
  const real = change => wheel(target, { notice: { data: notice }, ...change });

  test('passes the one wheel of the folder', t => {
    const result = gate(t, { 'a.whl': real() });
    assert.equal(result.status, 0, result.stderr);
  });

  test('exits 1 for a fault and 2 when it cannot check', t => {
    const fault = gate(t, { 'a.whl': real({ program: null }) });
    assert.equal(fault.status, 1);
    assert.match(fault.stderr, /the wheel has no program/);
    assert.equal(gate(t, {}).status, 2);
    assert.equal(gate(t, { 'a.whl': real(), 'b.whl': real() }).status, 2);
    assert.equal(gate(t, { 'a.whl': Buffer.from('cut') }).status, 2);
    assert.equal(gate(t, { 'a.whl': real() }, ['--wheel']).status, 2);
  });
});
