#!/usr/bin/env node
// Pack-contents gate — reject dangling source maps and missing required files (#136).
//
// All six TS packages inherit sourceMap/declarationMap from tsconfig.base.json.
// Every emitted map's "sources" entry points at ../src/*.ts, but no package's
// "files" allowlist ships src/, and no map embeds sourcesContent. The maps are
// unusable by any consumer and were roughly 27% of unpacked tarball size before
// this gate existed. tsconfig.base.json now sets both flags to false; this gate
// makes the absence durable so a future tsconfig edit (or a package-specific
// override) cannot silently reintroduce them.
//
// Checks, per publishable workspace:
//   1. No packed file entry ends in .map.
//   2. No packed .js/.cjs/.mjs/.d.ts/.d.cts/.d.mts file contains a
//      `sourceMappingURL=` trailer (a map file could be pruned from "files"
//      while the comment pointing at it ships regardless).
//   3. The WASM package has root LICENSE and NOTICE entries (#136), and
//      @mdscript/mds has the file of its `mds` command.
//
// With --programs, it checks the .tgz files of the current folder instead: each
// of the seven napi platform packages has the `mds` program of its system, with
// the execute right. It reads the tarballs, because npm publishes those.
//
// With --wheel <target>, it checks the one .whl file of the current folder: it
// has the `mds` program of the target as its only script, and the NOTICE of the
// Python package.
//
// Usage:
//   node scripts/verify-pack-contents.mjs
//   node scripts/verify-pack-contents.mjs --programs   (in the folder of the .tgz files)
//   node scripts/verify-pack-contents.mjs --wheel <target>   (in the folder of the .whl file)
//
// Exit codes:
//   0 — all checks passed
//   1 — a violation was found, or the non-vacuity floor was not cleared
//   2 — indeterminate: npm pack failed, a file could not be read, or bad arguments
'use strict';

import { spawnSync } from 'node:child_process';
import { readFileSync, readdirSync, statSync } from 'node:fs';
import { dirname, join, resolve, sep } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { gunzipSync, inflateRawSync } from 'node:zlib';

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..');

// These 8 npm workspace identifiers match the paths in PKG_PATHS in
// scripts/release-manifest.mjs. Each is an argument to `npm pack --dry-run -w <ws>`.
export const WORKSPACES = [
  '@mdscript/mds',
  '@mdscript/mds-wasm',
  '@mdscript/bundler-utils',
  '@mdscript/vite-plugin',
  '@mdscript/rollup-plugin',
  '@mdscript/webpack-loader',
  '@mdscript/rspack-loader',
  '@mdscript/mds-napi',
];

// File extensions worth scanning for a sourceMappingURL trailer. A .map file
// can be pruned from a "files" allowlist while the comment pointing at it
// still ships in the compiled output — the trailer check catches that case
// independently of the .map-entry check.
const TRAILER_EXTENSIONS = ['.js', '.cjs', '.mjs', '.d.ts', '.d.cts', '.d.mts'];

// Non-vacuity floors (well below the real measured counts, so routine drift in
// package contents never trips them — only a broken/empty scan does):
//   8 workspaces is the exact publishable set; a lower count means a workspace
//   was skipped (npm pack failed silently, or WORKSPACES drifted from reality).
//   40 files is comfortably below the 60 trailer-candidate files the 8 packages pack today.
const MIN_PACKAGES = 8;
const MIN_FILES_CHECKED = 40;
const REQUIRED_PACKED = {
  '@mdscript/mds': ['bin/mds.js'],
  '@mdscript/mds-wasm': ['LICENSE', 'NOTICE'],
};

/**
 * True when this module is the process entry point (see verify-no-control-bytes.mjs
 * for why a plain import.meta.url === argv[1] comparison is insufficient).
 * @param {string} metaUrl
 * @returns {boolean}
 */
function isMainModule(metaUrl) {
  const entry = process.argv[1];
  if (!entry) return false;
  return pathToFileURL(resolve(entry)).href === metaUrl;
}

/**
 * Extract `.map` file entries from a single `npm pack --dry-run --json`
 * listing (the parsed object for one package: `{ files: [{ path, size }], ... }`).
 *
 * @param {{ files: { path: string }[] }} listing
 * @returns {string[]} packed paths ending in `.map`
 */
export function findMapEntries(listing) {
  return listing.files
    .map((f) => f.path)
    .filter((p) => p.endsWith('.map'));
}

/**
 * @param {string} workspace
 * @param {{ files: { path: string }[] }} listing
 * @returns {string[]} required paths absent from the package root
 */
export function findMissingRequired(workspace, listing) {
  if (!Object.hasOwn(REQUIRED_PACKED, workspace)) return [];
  const packed = new Set(listing.files.map(file => file.path));
  return REQUIRED_PACKED[workspace].filter(path => !packed.has(path));
}

/**
 * Resolve a packed file's on-disk path, guarding against traversal outside
 * the workspace directory. A packed path is always relative (npm pack never
 * emits absolute or `..`-prefixed entries), but this guard fails closed
 * rather than trusting that invariant silently.
 *
 * @param {string} workspaceDir — absolute workspace directory
 * @param {string} packedPath — path as reported by npm pack (relative)
 * @returns {string|null} absolute path inside workspaceDir, or null if it escapes
 */
export function resolveSafePath(workspaceDir, packedPath) {
  const abs = resolve(workspaceDir, packedPath);
  if (abs !== workspaceDir && !abs.startsWith(workspaceDir + sep)) return null;
  return abs;
}

/**
 * Find `sourceMappingURL=` trailers in packed files.
 *
 * @param {{ workspace: string, workspaceDir: string, path: string }[]} entries
 *   packed file entries worth scanning (already filtered by extension)
 * @param {(absPath: string) => string} readFn — injected file reader (testable
 *   without touching disk)
 * @returns {{ workspace: string, path: string, reason?: string }[]} hits
 */
export function findTrailerHits(entries, readFn) {
  const hits = [];
  for (const entry of entries) {
    const safePath = resolveSafePath(entry.workspaceDir, entry.path);
    if (safePath === null) {
      hits.push({ workspace: entry.workspace, path: entry.path, reason: 'path escapes workspace directory' });
      continue;
    }
    const content = readFn(safePath);
    if (content.includes('sourceMappingURL=')) {
      hits.push({ workspace: entry.workspace, path: entry.path });
    }
  }
  return hits;
}

/**
 * @param {string} path
 * @returns {boolean}
 */
export function isTrailerCandidate(path) {
  return TRAILER_EXTENSIONS.some((ext) => path.endsWith(ext));
}

/**
 * Build the final pass/fail summary from accumulated results.
 * The missing-file list is required, so a dropped argument fails the gate (#136).
 *
 * @param {{ packageCount: number, fileCount: number, mapHits: { workspace: string, path: string }[], trailerHits: { workspace: string, path: string }[] }} totals
 * @param {{ workspace: string, path: string }[]} missing — pass an empty array if no required files are absent
 * @returns {{ ok: boolean, message: string }}
 */
export function summarize(totals, missing) {
  if (!Array.isArray(missing)) {
    return { ok: false, message: 'the list of missing required files must be an array' };
  }
  const errors = [];
  if (totals.packageCount < MIN_PACKAGES) {
    errors.push(`non-vacuity floor: expected >= ${MIN_PACKAGES} packages, checked ${totals.packageCount}`);
  }
  if (totals.fileCount < MIN_FILES_CHECKED) {
    errors.push(`non-vacuity floor: expected >= ${MIN_FILES_CHECKED} files, checked ${totals.fileCount}`);
  }
  for (const hit of totals.mapHits) {
    errors.push(`${hit.workspace}: ships dangling source map "${hit.path}"`);
  }
  for (const hit of totals.trailerHits) {
    errors.push(`${hit.workspace}: "${hit.path}" contains a sourceMappingURL trailer${hit.reason ? ` (${hit.reason})` : ''}`);
  }
  for (const hit of missing) {
    errors.push(`${hit.workspace}: missing required file "${hit.path}"`);
  }
  if (errors.length > 0) {
    return { ok: false, message: errors.join('\n') };
  }
  return {
    ok: true,
    message: `pack-contents gate: ${totals.packageCount} packages, ${totals.fileCount} files, 0 maps`,
  };
}

const program = (file, format, machine) => Object.freeze({ file, format, machine });

// The Linux packages for gnu and musl carry the same static program.
export const PROGRAM_PACKAGES = Object.freeze({
  '@mdscript/mds-napi-darwin-arm64': program('mds', 'Mach-O', 'arm64'),
  '@mdscript/mds-napi-darwin-x64': program('mds', 'Mach-O', 'x64'),
  '@mdscript/mds-napi-linux-x64-gnu': program('mds', 'ELF', 'x64'),
  '@mdscript/mds-napi-linux-x64-musl': program('mds', 'ELF', 'x64'),
  '@mdscript/mds-napi-linux-arm64-gnu': program('mds', 'ELF', 'arm64'),
  '@mdscript/mds-napi-linux-arm64-musl': program('mds', 'ELF', 'arm64'),
  '@mdscript/mds-napi-win32-x64-msvc': program('mds.exe', 'PE', 'x64'),
});

const MAX_TARBALL_BYTES = 64 * 1024 * 1024;
const MAX_UNPACKED_BYTES = 256 * 1024 * 1024;
const TAR_BLOCK = 512;

/**
 * Read the system and the processor of a program from its file header. The
 * name of a file does not show them.
 *
 * @param {Buffer} data
 * @returns {{ format: 'ELF'|'Mach-O'|'PE', machine: string }|null}
 */
export function readProgramHeader(data) {
  // ELF: 64-bit, little-endian.
  if (data.length >= 20 && data.readUInt32BE(0) === 0x7f454c46 && data[4] === 2 && data[5] === 1) {
    const machines = { 0x3e: 'x64', 0xb7: 'arm64' };
    return { format: 'ELF', machine: machines[data.readUInt16LE(18)] ?? 'unknown' };
  }
  // Mach-O: 64-bit, and an executable (not a library).
  if (data.length >= 16 && data.readUInt32LE(0) === 0xfeedfacf && data.readUInt32LE(12) === 2) {
    const machines = { 0x01000007: 'x64', 0x0100000c: 'arm64' };
    return { format: 'Mach-O', machine: machines[data.readUInt32LE(4)] ?? 'unknown' };
  }
  if (data.length >= 64 && data.toString('latin1', 0, 2) === 'MZ') {
    const at = data.readUInt32LE(0x3c);
    if (at + 6 > data.length || data.readUInt32LE(at) !== 0x4550) return null;
    const machines = { 0x8664: 'x64', 0xaa64: 'arm64' };
    return { format: 'PE', machine: machines[data.readUInt16LE(at + 4)] ?? 'unknown' };
  }
  return null;
}

/**
 * List the entries of a package tarball. Throws for a file that it cannot
 * read in full, so that a damaged file never reads as a checked one.
 *
 * @param {Buffer} tarball — the .tgz bytes
 * @returns {{ path: string, mode: number, type: string, data: Buffer }[]}
 */
export function readTarball(tarball) {
  const bytes = gunzipSync(tarball, { maxOutputLength: MAX_UNPACKED_BYTES });
  const entries = [];
  for (let at = 0; at + TAR_BLOCK <= bytes.length;) {
    const header = bytes.subarray(at, at + TAR_BLOCK);
    if (header[0] === 0) return entries;
    const text = (from, length) => header.toString('utf8', from, from + length).split('\0')[0];
    const size = Number.parseInt(text(124, 12), 8);
    const start = at + TAR_BLOCK;
    if (text(257, 5) !== 'ustar' || !(size >= 0 && start + size <= bytes.length)) {
      throw new Error('bad tar entry');
    }
    const prefix = text(345, 155);
    entries.push({
      path: prefix ? `${prefix}/${text(0, 100)}` : text(0, 100),
      mode: Number.parseInt(text(100, 8), 8),
      type: text(156, 1),
      data: bytes.subarray(start, start + size),
    });
    at = start + Math.ceil(size / TAR_BLOCK) * TAR_BLOCK;
  }
  throw new Error('the tar file has no end');
}

function programProblem(name, entries) {
  const want = PROGRAM_PACKAGES[name];
  const found = entries.filter(entry => entry.path === `package/${want.file}`);
  if (found.length === 0) return `${name}: the package has no program "${want.file}"`;
  if (found.length > 1) return `${name}: "${want.file}" is in the package ${found.length} times`;
  const [{ mode, type, data }] = found;
  if (type !== '0' && type !== '') return `${name}: "${want.file}" is not a regular file`;
  if ((mode & 0o111) !== 0o111) return `${name}: "${want.file}" has no execute right (mode ${mode.toString(8)})`;
  const header = readProgramHeader(data);
  if (header?.format !== want.format || header.machine !== want.machine) {
    const is = header === null ? 'not a program' : `${header.format} ${header.machine}`;
    return `${name}: "${want.file}" is ${is}, not ${want.format} ${want.machine}`;
  }
  return null;
}

/**
 * Check the program in the platform packages. The manifest in a tarball names
 * its package, as it does for npm. Tarballs of other packages are not checked.
 *
 * @param {{ file: string, data: Buffer }[]} tarballs
 * @returns {string[]} one line for each fault; empty when all seven are good
 * @throws {Error} when a tarball cannot be read
 */
export function checkProgramTarballs(tarballs) {
  const packages = new Map();
  for (const { file, data } of tarballs) {
    let entries;
    let name;
    try {
      entries = readTarball(data);
      name = JSON.parse(entries.find(entry => entry.path === 'package/package.json').data).name;
    } catch (err) {
      throw new Error(`cannot read the package tarball ${file}: ${err.message}`);
    }
    packages.set(name, [...(packages.get(name) ?? []), entries]);
  }
  return Object.keys(PROGRAM_PACKAGES).flatMap(name => {
    const found = packages.get(name) ?? [];
    if (found.length === 0) return [`${name}: no tarball`];
    if (found.length > 1) return [`${name}: more than one tarball`];
    return programProblem(name, found[0]) ?? [];
  });
}

function mainPrograms() {
  let problems;
  try {
    const tarballs = readdirSync('.').filter(file => file.endsWith('.tgz')).map(file => {
      if (statSync(file).size > MAX_TARBALL_BYTES) throw new Error(`${file} is too large`);
      return { file, data: readFileSync(file) };
    });
    problems = checkProgramTarballs(tarballs);
  } catch (err) {
    console.error(`✖ program gate: could not complete the check: ${err.message}`);
    process.exit(2);
  }
  if (problems.length > 0) {
    console.error(`✖ program gate FAILED:\n${problems.join('\n')}`);
    process.exit(1);
  }
  console.log(`✓ program gate: ${Object.keys(PROGRAM_PACKAGES).length} platform packages have their program`);
  process.exit(0);
}

// The platform package that has the same program as the wheel of each target.
const WHEEL_PROGRAMS = Object.freeze({
  'aarch64-apple-darwin': 'darwin-arm64',
  'x86_64-apple-darwin': 'darwin-x64',
  'x86_64-unknown-linux-gnu': 'linux-x64-gnu',
  'x86_64-unknown-linux-musl': 'linux-x64-musl',
  'aarch64-unknown-linux-gnu': 'linux-arm64-gnu',
  'aarch64-unknown-linux-musl': 'linux-arm64-musl',
  'x86_64-pc-windows-msvc': 'win32-x64-msvc',
});
const MUSL_LICENSE = 'musl as a whole is licensed under the following standard MIT license';
const ZIP_END = 0x06054b50;
const ZIP_END_BYTES = 22;
const ZIP_ENTRY = 0x02014b50;
const ZIP_FILE = 0x04034b50;

/**
 * List the entries of a zip file from its central directory, as pip does.
 * Throws for a file that it cannot read.
 *
 * @param {Buffer} zip
 * @returns {{ path: string, mode: number, read: () => Buffer }[]}
 */
function readZip(zip) {
  // The end record is the last one, before a comment of at most 65535 bytes.
  let end = zip.length - ZIP_END_BYTES;
  while (end >= 0 && zip.readUInt32LE(end) !== ZIP_END && zip.length - end <= ZIP_END_BYTES + 0xffff) end--;
  if (end < 0 || zip.readUInt32LE(end) !== ZIP_END) throw new Error('no end of the zip file');
  const entries = [];
  let at = zip.readUInt32LE(end + 16);
  for (let left = zip.readUInt16LE(end + 10); left > 0; left--) {
    if (at + 46 > end || zip.readUInt32LE(at) !== ZIP_ENTRY) throw new Error('bad zip entry');
    const [method, packed, size] = [zip.readUInt16LE(at + 10), zip.readUInt32LE(at + 20), zip.readUInt32LE(at + 24)];
    const nameLength = zip.readUInt16LE(at + 28);
    const local = zip.readUInt32LE(at + 42);
    const path = zip.toString('utf8', at + 46, at + 46 + nameLength);
    const read = () => {
      if (local + 30 > zip.length || zip.readUInt32LE(local) !== ZIP_FILE) throw new Error(`bad zip file ${path}`);
      const start = local + 30 + zip.readUInt16LE(local + 26) + zip.readUInt16LE(local + 28);
      const stored = zip.subarray(start, start + packed);
      if (method !== 0 && method !== 8) throw new Error(`unknown zip method of ${path}`);
      const data = method === 0 ? stored : inflateRawSync(stored, { maxOutputLength: MAX_UNPACKED_BYTES });
      if (data.length !== size) throw new Error(`cut zip file ${path}`);
      return data;
    };
    entries.push({ path, mode: zip.readUInt32LE(at + 38) >>> 16, read });
    at += 46 + nameLength + zip.readUInt16LE(at + 30) + zip.readUInt16LE(at + 32);
  }
  return entries;
}

function wheelProgramProblem(entries, want) {
  const scripts = entries.filter(entry => /^[^/]+\.data\/scripts\//.test(entry.path));
  if (scripts.length === 0) return 'the wheel has no program';
  if (scripts.length > 1) {
    return `the wheel has ${scripts.length} files in its scripts folder; only "${want.file}" can be there`;
  }
  const [{ path, mode, read }] = scripts;
  const file = path.slice(path.lastIndexOf('/') + 1);
  if (file !== want.file) return `the program of the wheel is "${file}", not "${want.file}"`;
  // Windows has no execute right.
  if (want.format !== 'PE' && (mode & 0o111) !== 0o111) {
    return `"${file}" has no execute right (mode ${mode.toString(8)})`;
  }
  const header = readProgramHeader(read());
  if (header?.format !== want.format || header.machine !== want.machine) {
    const is = header === null ? 'not a program' : `${header.format} ${header.machine}`;
    return `"${file}" is ${is}, not ${want.format} ${want.machine}`;
  }
  return null;
}

function wheelNoticeProblem(entries, want, notice) {
  const found = entries.find(entry => /^[^/]+\.dist-info\/licenses\/NOTICE$/.test(entry.path));
  if (found === undefined) return 'the wheel has no NOTICE';
  if (!found.read().equals(notice)) return 'the NOTICE of the wheel is not the NOTICE of the repository';
  // Only the Linux program contains the C library.
  if (want.format === 'ELF' && !notice.includes(MUSL_LICENSE)) {
    return 'the Linux program contains musl, and the NOTICE of the wheel does not have its license';
  }
  return null;
}

/**
 * Check the program in a wheel.
 *
 * @param {Buffer} wheel — the .whl bytes
 * @param {string} target — the Rust target of the wheel
 * @param {Buffer} notice — the NOTICE of the Python package
 * @returns {string[]} one line for each fault; empty when the wheel is good
 * @throws {Error} for an unknown target, or a wheel that cannot be read
 */
export function checkProgramWheel(wheel, target, notice) {
  if (!Object.hasOwn(WHEEL_PROGRAMS, target)) throw new Error(`unknown wheel target "${target}"`);
  const want = PROGRAM_PACKAGES[`@mdscript/mds-napi-${WHEEL_PROGRAMS[target]}`];
  const entries = readZip(wheel);
  return [wheelProgramProblem(entries, want), wheelNoticeProblem(entries, want, notice)].filter(Boolean);
}

function mainWheel(target) {
  let problems;
  try {
    const wheels = readdirSync('.').filter(file => file.endsWith('.whl'));
    if (wheels.length !== 1) throw new Error(`expected one .whl file, found ${wheels.length}`);
    if (statSync(wheels[0]).size > MAX_TARBALL_BYTES) throw new Error(`${wheels[0]} is too large`);
    const notice = readFileSync(join(ROOT, 'crates', 'mds-python', 'NOTICE'));
    problems = checkProgramWheel(readFileSync(wheels[0]), target, notice);
  } catch (err) {
    console.error(`✖ wheel gate: could not complete the check: ${err.message}`);
    process.exit(2);
  }
  if (problems.length > 0) {
    console.error(`✖ wheel gate FAILED:\n${problems.join('\n')}`);
    process.exit(1);
  }
  console.log(`✓ wheel gate: the wheel of ${target} has its mds program and the NOTICE`);
  process.exit(0);
}

/**
 * Run `npm pack --dry-run --json -w <workspace>` and parse its output.
 * spawnSync is called with an argv array — no shell, no string interpolation.
 *
 * @param {string} workspace
 * @param {string} cwd
 * @returns {{ ok: true, listing: object } | { ok: false, error: string }}
 */
function packDryRun(workspace, cwd) {
  const r = spawnSync(
    'npm',
    ['pack', '--dry-run', '--json', '-w', workspace],
    { cwd, encoding: 'utf8', maxBuffer: 64 * 1024 * 1024, timeout: 120_000 },
  );
  if (r.error) {
    return { ok: false, error: `npm pack -w ${workspace}: ${r.error.message}` };
  }
  if (r.status !== 0) {
    return { ok: false, error: `npm pack -w ${workspace} exited ${r.status}: ${r.stderr.trim()}` };
  }
  let parsed;
  try {
    parsed = JSON.parse(r.stdout);
  } catch (err) {
    return { ok: false, error: `npm pack -w ${workspace}: could not parse JSON output: ${err.message}` };
  }
  if (!Array.isArray(parsed) || parsed.length !== 1) {
    return { ok: false, error: `npm pack -w ${workspace}: expected a single-entry JSON array, got ${JSON.stringify(parsed).slice(0, 200)}` };
  }
  return { ok: true, listing: parsed[0] };
}

/**
 * Resolve a workspace's directory on disk from package.json's workspaces glob
 * roots, by asking npm directly (avoids re-deriving the workspaces list here).
 *
 * @param {string} workspace — npm workspace identifier (package name)
 * @param {string} cwd
 * @returns {string|null}
 */
function resolveWorkspaceDir(workspace, cwd) {
  const r = spawnSync(
    'npm',
    ['exec', '-w', workspace, '--', 'node', '-e', 'process.stdout.write(process.cwd())'],
    { cwd, encoding: 'utf8', timeout: 30_000 },
  );
  if (r.error || r.status !== 0) return null;
  const dir = r.stdout.trim();
  return dir.length > 0 ? dir : null;
}

function main() {
  const cwd = ROOT;
  const mapHits = [];
  const trailerHits = [];
  const missing = [];
  let fileCount = 0;
  let packageCount = 0;
  const hardErrors = [];

  for (const workspace of WORKSPACES) {
    const packed = packDryRun(workspace, cwd);
    if (!packed.ok) {
      hardErrors.push(packed.error);
      continue;
    }
    packageCount++;
    const { listing } = packed;

    for (const path of findMissingRequired(workspace, listing)) {
      missing.push({ workspace, path });
    }
    for (const path of findMapEntries(listing)) {
      mapHits.push({ workspace, path });
    }

    const workspaceDir = resolveWorkspaceDir(workspace, cwd);
    if (workspaceDir === null) {
      hardErrors.push(`${workspace}: could not resolve workspace directory`);
      continue;
    }

    const candidates = listing.files
      .map((f) => f.path)
      .filter(isTrailerCandidate)
      .map((path) => ({ workspace, workspaceDir, path }));
    fileCount += candidates.length;

    const hits = findTrailerHits(candidates, (absPath) => readFileSync(absPath, 'utf8'));
    trailerHits.push(...hits);
  }

  if (hardErrors.length > 0) {
    console.error('✖ pack-contents gate: could not complete the scan:');
    for (const e of hardErrors) console.error(`  - ${e}`);
    process.exit(2);
  }

  const result = summarize({ packageCount, fileCount, mapHits, trailerHits }, missing);
  if (!result.ok) {
    console.error(`✖ pack-contents gate FAILED:\n${result.message}`);
    process.exit(1);
  }
  console.log(`✓ ${result.message}`);
  process.exit(0);
}

if (isMainModule(import.meta.url)) {
  const [mode, ...rest] = process.argv.slice(2);
  if (mode === undefined) main();
  else if (mode === '--programs' && rest.length === 0) mainPrograms();
  else if (mode === '--wheel' && rest.length === 1) mainWheel(rest[0]);
  else {
    console.error('usage: verify-pack-contents.mjs [--programs | --wheel <target>]');
    process.exit(2);
  }
}
