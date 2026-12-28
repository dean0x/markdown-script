#!/usr/bin/env node
// The npm half of the install test of the release. It installs the packed
// packages in an empty folder, from a registry on 127.0.0.1 that has only them,
// and runs the `mds` command of that install. It needs only Node and npm, so
// that it also runs in a container with no `npm ci`.
//
// Usage:
//   node scripts/install-test.mjs <folder of .tgz files> <platform> <program of build-program> [<host name>]
//
// <platform> is the suffix of a platform package, for example linux-x64-musl.
// With <host name>, which must resolve to 127.0.0.1, the program also fetches
// from a server of this script by that name. The Linux program is static, so
// this shows that its own name lookup works.
//
// Exit codes: 0 when each check passed, 1 when one failed.
'use strict';

import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';

import { readTarball } from './verify-pack-contents.mjs';

const TIMEOUT = 180_000;
const SCOPE = '@mdscript';

const [folder, platform, programPath, hostName] = process.argv.slice(2);
assert.ok(programPath, 'usage: install-test.mjs <folder of .tgz files> <platform> <program> [<host name>]');
const built = readFileSync(programPath);
const file = platform.startsWith('win32-') ? 'mds.exe' : 'mds';

/** Wait for a child and give its exit code and its output. */
function finished(child) {
  return new Promise((done, fail) => {
    let stdout = '';
    let stderr = '';
    child.stdout.setEncoding('utf8').on('data', text => { stdout += text; });
    child.stderr.setEncoding('utf8').on('data', text => { stderr += text; });
    child.on('error', fail);
    child.on('close', code => done({ code, stdout, stderr }));
  });
}

async function serve(listener) {
  const server = createServer(listener);
  await new Promise(done => server.listen(0, '127.0.0.1', done));
  return { server, port: server.address().port };
}

// The packed packages, by name. npm installs what the manifest in a tarball says.
const packed = new Map();
for (const name of readdirSync(folder).filter(entry => entry.endsWith('.tgz'))) {
  const data = readFileSync(join(folder, name));
  const manifest = JSON.parse(readTarball(data).find(entry => entry.path === 'package/package.json').data);
  packed.set(manifest.name, { tarball: name, data, manifest });
}
const platformPackage = `${SCOPE}/mds-napi-${platform}`;
for (const name of [`${SCOPE}/mds`, platformPackage]) assert.ok(packed.has(name), `no tarball of ${name}`);
const { version } = packed.get(`${SCOPE}/mds`).manifest;

// A registry that has only the packed packages. npm picks the platform package
// from it by system, as it does from the public registry.
const registry = await serve((request, response) => {
  const path = decodeURIComponent(request.url.slice(1));
  const tarball = [...packed.values()].find(entry => path === `-/${entry.tarball}`);
  if (tarball) return response.end(tarball.data);
  const found = packed.get(path);
  if (!found) return response.writeHead(404).end('{}');
  const dist = {
    tarball: `http://127.0.0.1:${registry.port}/-/${found.tarball}`,
    integrity: `sha512-${createHash('sha512').update(found.data).digest('base64')}`,
  };
  response.setHeader('content-type', 'application/json');
  return response.end(JSON.stringify({
    name: path,
    'dist-tags': { latest: found.manifest.version },
    versions: { [found.manifest.version]: { ...found.manifest, dist } },
  }));
});

const root = mkdtempSync(join(tmpdir(), 'mds-install-'));
const project = join(root, 'project');
mkdirSync(project);
writeFileSync(join(project, 'package.json'), '{ "private": true }\n');
writeFileSync(join(root, 'npmrc'), '');
const env = {
  ...process.env,
  npm_config_registry: `http://127.0.0.1:${registry.port}/`,
  npm_config_userconfig: join(root, 'npmrc'),
  npm_config_cache: join(root, 'cache'),
  npm_config_audit: 'false',
  npm_config_fund: 'false',
  npm_config_update_notifier: 'false',
};
const options = { cwd: project, env, stdio: ['ignore', 'pipe', 'pipe'], timeout: TIMEOUT, killSignal: 'SIGKILL' };
// The shell finds npm and npx on each system. Its command lines are constants.
const shell = command => finished(spawn(command, { ...options, shell: true }));

// The registry has one version of it.
const install = await shell('npm install @mdscript/mds');
assert.equal(install.code, 0, `npm install failed:\n${install.stderr}`);

// Each installed program is byte for byte the program of this release, so a
// package from the public registry can not pass.
const scope = join(project, 'node_modules', SCOPE);
const platforms = readdirSync(scope).filter(name => name.startsWith('mds-napi-'));
assert.ok(platforms.includes(`mds-napi-${platform}`), `npm did not install ${platformPackage}: ${platforms}`);
for (const name of platforms) {
  const installed = join(scope, name, file);
  assert.ok(existsSync(installed), `${name} has no program`);
  assert.ok(readFileSync(installed).equals(built), `${installed} is not the program of build-program`);
}
console.log(`installed ${platforms.join(', ')} with the program of build-program`);

const reported = await shell('npx --no-install mds --version');
assert.equal(reported.code, 0, reported.stderr);
assert.equal(reported.stdout.trim(), `mds ${version}`);

writeFileSync(join(project, 'main.mds'), '---\nplace: install\n---\nHello from the {{place}} test.\n');
const page = await shell('npx --no-install mds build main.mds -o -');
assert.equal(page.code, 0, page.stderr);
assert.equal(page.stdout.replaceAll('\r\n', '\n'), '---\nplace: install\n---\nHello from the install test.\n');
console.log(`mds ${version} runs and builds`);

if (hostName !== undefined) {
  assert.match(hostName, /^[a-z0-9.-]+$/);
  const hosts = [];
  const source = await serve((request, response) => {
    hosts.push(request.headers.host);
    response.setHeader('content-type', 'application/json');
    response.end('{"found":"by name"}');
  });
  const origin = name => `http://${name}:${source.port}`;
  // A loopback address passes only when the allow list has it as written.
  const fetch = async name => {
    writeFileSync(join(project, 'net.mds'), `---\ndata:\n  u:\n    url: "${origin(name)}/u"\n---\n{{u.found}}\n`);
    const allow = [origin(name), origin('127.0.0.1'), origin('[::1]')].join(',');
    const launcher = join(scope, 'mds', 'bin', 'mds.js');
    return finished(spawn(process.execPath, [launcher, 'build', 'net.mds', '-o', '-', '--allow-net', allow], options));
  };
  const found = await fetch(hostName);
  assert.equal(found.code, 0, found.stderr);
  assert.match(found.stdout, /by name/);
  assert.deepEqual(hosts, [`${hostName}:${source.port}`]);
  // The control: a name that no host has.
  const absent = await fetch('mds-absent.invalid');
  assert.notEqual(absent.code, 0, 'a name that does not exist must fail');
  assert.match(absent.stderr, /mds::network\b/);
  assert.equal(hosts.length, 1);
  source.server.close();
  console.log(`the program found the host ${hostName} by name`);
}

// The control: with no platform package, the command says so.
for (const name of platforms) rmSync(join(scope, name), { recursive: true });
const missing = await shell('npx --no-install mds --version');
assert.equal(missing.code, 2, `expected exit code 2:\n${missing.stdout}${missing.stderr}`);
assert.ok(
  missing.stderr.includes(`the mds program for this system (${process.platform}-${process.arch}) is not installed.`),
  missing.stderr,
);
console.log('with no platform package, mds fails with its message');

registry.server.close();
rmSync(resolve(root), { recursive: true, force: true });
