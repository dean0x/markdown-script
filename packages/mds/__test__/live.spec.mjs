/**
 * Live pages from Node.js: `read`, `Engine` and their errors.
 *
 * Run with: node --test __test__/live.spec.mjs (needs the built package, the native addon
 * and the `mds` program: `cargo build -p mds-cli`, or MDS_CLI_BIN).
 *
 * Each test has its own state folder in a temporary folder, for this process and for each
 * program that it starts, so no test touches the state of the user. The test server counts
 * its requests. Each child process has a time limit and is killed with SIGKILL at it.
 */

import { execFile, execFileSync, spawn } from 'node:child_process';
import { getEventListeners } from 'node:events';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { afterEach, beforeEach, describe, test } from 'node:test';
import assert from 'node:assert/strict';
import { fileURLToPath, pathToFileURL } from 'node:url';

import {
  compile,
  Engine,
  init,
  isMdsError,
  NeedsValueError,
  NeedsYesError,
  NoAnswerError,
  read,
} from '../dist/node.js';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(HERE, '../../..');
const PACKAGE = pathToFileURL(path.join(HERE, '..', 'dist', 'node.js')).href;
const WINDOWS = process.platform === 'win32';
/** The limit of one wait, and of one child process. */
const LIMIT = 40_000;

/** The `mds` program: MDS_CLI_BIN, else the newest build. */
function findMdsCli() {
  const named = process.env.MDS_CLI_BIN;
  if (named) {
    if (!existsSync(named)) throw new Error(`MDS_CLI_BIN=${named} does not exist`);
    return path.resolve(named);
  }
  const exe = WINDOWS ? 'mds.exe' : 'mds';
  const built = ['release', 'debug']
    .map((profile) => path.join(REPO_ROOT, 'target', profile, exe))
    .filter(existsSync);
  if (built.length === 0) return null;
  return built.reduce((a, b) => (statSync(a).mtimeMs >= statSync(b).mtimeMs ? a : b));
}

const CLI = findMdsCli();

/** The options of a test that needs the program: in CI a missing program is a failure. */
const WITH_CLI = {
  skip: CLI === null && !process.env.CI && 'no mds program: run cargo build -p mds-cli',
  timeout: 120_000,
};

/** The options of a test that types a yes at a terminal of its own. */
const WITH_YES = WITH_CLI;

/** The options of a test that types a yes and counts threads. */
const WITH_YES_AND_THREADS = {
  ...WITH_YES,
  skip: WINDOWS ? 'this test counts threads on Linux and macOS only' : WITH_YES.skip,
};

function cli() {
  assert.ok(CLI, 'the mds program is missing: run cargo build -p mds-cli, or set MDS_CLI_BIN');
  return CLI;
}

// ── The world of a test ──────────────────────────────────────────────────────

const STATE_VARS = ['HOME', 'XDG_STATE_HOME', 'LOCALAPPDATA'];
const saved = Object.fromEntries(STATE_VARS.map((name) => [name, process.env[name]]));
let tmp;
let notes;
let servers;

beforeEach(() => {
  tmp = realpathSync(mkdtempSync(path.join(tmpdir(), 'mds-live-')));
  notes = path.join(tmp, 'notes');
  mkdirSync(path.join(notes, '_templates'), { recursive: true });
  const home = path.join(tmp, 'home');
  for (const folder of ['Library/Application Support', 'xdg', 'local']) {
    mkdirSync(path.join(home, folder), { recursive: true });
  }
  process.env.HOME = home;
  process.env.XDG_STATE_HOME = path.join(home, 'xdg');
  process.env.LOCALAPPDATA = path.join(home, 'local');
  servers = [];
});

afterEach(() => {
  for (const server of servers) {
    server.http.closeAllConnections();
    server.http.close();
  }
  for (const name of STATE_VARS) {
    if (saved[name] === undefined) delete process.env[name];
    else process.env[name] = saved[name];
  }
  rmSync(tmp, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
});

function template(page, text, folder = notes) {
  writeFileSync(path.join(folder, '_templates', `${page}.mds`), text);
}

/**
 * A server on 127.0.0.1. `/fail` answers with an error, as each path does while `failing`
 * is set, and `/hang` never answers. Each other path answers with the number of the request
 * as `id`.
 */
async function serve() {
  const paths = [];
  const http = createServer((request, response) => {
    paths.push(request.url);
    if (request.url.startsWith('/hang')) return;
    const failing = server.failing || request.url.startsWith('/fail');
    response.writeHead(failing ? 500 : 200, { 'content-type': 'application/json' });
    response.end(JSON.stringify({ id: String(paths.length) }));
  });
  await new Promise((resolve) => http.listen(0, '127.0.0.1', resolve));
  const origin = `http://127.0.0.1:${http.address().port}`;
  const server = {
    http,
    origin,
    paths,
    failing: false,
    /** A template that shows the `id` of `from`. */
    page: (from = '/g', cache = '1h') =>
      `---\ndata:\n  g: {url: '${origin}${from}', cache: ${cache}}\n---\nid {{g.id}}\n`,
  };
  servers.push(server);
  return server;
}

const pause = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

/** The first value of `found` that is true. */
async function until(found, what, limit = LIMIT) {
  const end = Date.now() + limit;
  while (Date.now() < end) {
    const value = await found();
    if (value) return value;
    await pause(50);
  }
  assert.fail(typeof what === 'function' ? what() : what);
}

/** The end of a child: its exit code, its signal and what it said. */
function ended(child, limit = LIMIT) {
  const said = { stdout: '', stderr: '' };
  child.stdout?.on('data', (data) => {
    said.stdout += data;
  });
  child.stderr?.on('data', (data) => {
    said.stderr += data;
  });
  const timer = setTimeout(() => child.kill('SIGKILL'), limit);
  return new Promise((resolve, reject) => {
    child.once('error', reject);
    child.once('close', (code, signal) => {
      clearTimeout(timer);
      resolve({ code, signal, at: Date.now(), ...said });
    });
  });
}

/** Run `mds` and give its standard output as bytes. */
function mds(...args) {
  return new Promise((resolve, reject) => {
    execFile(
      cli(),
      args,
      { encoding: 'buffer', timeout: LIMIT, killSignal: 'SIGKILL' },
      (error, stdout, stderr) => (error ? reject(new Error(`${error}\n${stderr}`)) : resolve(stdout)),
    );
  });
}

/** Run `body` while `mds start` keeps the folder. */
async function withProgram(origins, body) {
  const args = ['start', notes, ...(origins.length ? ['--allow-net', origins.join(',')] : [])];
  const child = spawn(cli(), args, { stdio: ['ignore', 'ignore', 'pipe'] });
  const end = ended(child, 100_000);
  let log = '';
  child.stderr.on('data', (data) => {
    log += data;
  });
  try {
    await until(
      () => log.includes('Ctrl-C stops it') || child.exitCode !== null,
      () => `the program did not start: ${log}`,
    );
    assert.equal(child.exitCode, null, log);
    await body();
    await mds('stop', notes);
    await end;
  } finally {
    if (child.exitCode === null) child.kill('SIGKILL');
  }
}

/** Store a yes for the folder: `mds allow`, answered at its terminal. */
async function allow() {
  const helper = path.join(HERE, 'fixtures', 'type-yes.py');
  const python = process.env.MDS_PYTHON_BIN ?? (WINDOWS ? 'python' : 'python3');
  const child = spawn(python, ['-I', helper, cli(), 'allow', notes], {
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  const { code, stderr } = await ended(child);
  assert.equal(code, 0, stderr);
}

/** A page whose source hangs, with a stored yes and no program. */
async function heldRequest() {
  const server = await serve();
  template('slow', server.page('/hang'));
  await allow();
  return server;
}

/** Write `script` as a module in the folder of the test and start it with Node.js. */
function node(script, { args = [], flags = [], env = {}, files = {} } = {}) {
  for (const [name, text] of Object.entries(files)) writeFileSync(path.join(tmp, name), text);
  const file = path.join(tmp, 'child.mjs');
  writeFileSync(file, script);
  return spawn(process.execPath, [...flags, file, ...args], {
    cwd: tmp,
    env: { ...process.env, ...env },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
}

/** The threads of this process. */
function threads() {
  if (process.platform === 'linux') return readdirSync('/proc/self/task').length;
  const listed = execFileSync('ps', ['-M', '-p', String(process.pid)], { timeout: 30_000 });
  return listed.toString().trimEnd().split('\n').length - 1;
}

/**
 * The threads of this process when the count stays the same for 500 ms. A call gives its
 * result before its thread has ended, so a count right after a call can be too high.
 */
async function settledThreads() {
  let count = threads();
  let since = Date.now();
  await until(
    () => {
      const now = threads();
      if (now !== count) {
        count = now;
        since = Date.now();
      }
      return Date.now() - since >= 500;
    },
    () => `the thread count does not settle: ${count}`,
    10_000,
  );
  return count;
}

const isVersion = (text) => typeof text === 'string' && /^[0-9a-f]{64}$/.test(text);

/** The end time that the header of a page shows, when it has one. */
const endOnPage = (text) => /^Valid until (\S+Z)\./m.exec(text)?.[1] ?? null;

/** The rejection of `call`: an error of the class `kind` with `code`, and no page to use. */
async function fails(kind, code, call) {
  const error = await call.then(
    () => assert.fail(`no ${code}`),
    (caught) => caught,
  );
  assert.equal(Object.getPrototypeOf(error), kind.prototype, `${error.name}: ${error.message}`);
  assert.equal(error.code, code, error.message);
  assert.ok(isMdsError(error));
  return error;
}

const coded = (code) => (error) => isMdsError(error) && error.code === code;

const ASKS = `---
ask:
  team: [billing, operations]
---
# Escalation notes

Team: {{ask.team}}
Call {{ask.team}}.
Page {{ask.team}}.
Mail {{ask.team}}.
Tell {{ask.team}}.
Meet {{ask.team}}.
Thank {{ask.team}}.
`;

// ── What a read gives ────────────────────────────────────────────────────────

describe('a live page from Node.js', () => {
  test('read with a program gives the text of mds read, byte for byte', WITH_CLI, async () => {
    const server = await serve();
    template('deploy', server.page());
    await withProgram([server.origin], async () => {
      const printed = await mds('read', path.join(notes, 'deploy.md'));

      const reading = await read(path.join(notes, 'deploy.md'));

      assert.ok(Buffer.from(reading.text, 'utf8').equals(printed), 'the text differs');
      assert.match(reading.text, /^id 1$/m);
      assert.deepEqual(Object.keys(reading).sort(), ['end', 'state', 'text', 'version']);
      assert.equal(reading.state, 'now');
      assert.ok(isVersion(reading.version), reading.version);
      assert.equal(reading.end, endOnPage(reading.text));
      // The template and the page file name one page.
      assert.deepEqual(await read(path.join(notes, '_templates', 'deploy.mds')), reading);
      const engine = await Engine.open(notes);
      assert.deepEqual(await engine.read('deploy.md'), reading);
      assert.deepEqual(await engine.read('deploy'), reading);
      await engine.close();
    });
    assert.equal(server.paths.length, 1, 'a reader sent a request of its own');
  });

  test('an answer has the end time that its page shows', WITH_CLI, async () => {
    template('escalate', ASKS);
    await withProgram([], async () => {
      const file = path.join(notes, 'escalate.md');
      const reading = await read(file, { ask: { team: 'operations' } });
      const printed = (await mds('read', file, '--ask', 'team=operations')).toString('utf8');

      assert.notEqual(reading.end, null);
      assert.equal(reading.end, endOnPage(reading.text));
      // The two reads can fall in two seconds: the text is the same but for its end.
      assert.equal(reading.text.replace(reading.end, ''), printed.replace(endOnPage(printed), ''));
    });
  });

  test('read with no program gives the same text for a page with no address', WITH_CLI, async () => {
    template('note', '# Note\n\nCafé, and no address.\n');
    const file = path.join(notes, 'note.md');

    const alone = await read(file);

    assert.deepEqual([alone.state, alone.end], ['now', null]);
    assert.ok(!existsSync(file), 'a read wrote the page');
    await withProgram([], async () => {
      assert.ok((await mds('read', file)).equals(Buffer.from(alone.text, 'utf8')));
      assert.deepEqual(await read(file), alone);
    });
  });

  // ── The three errors ───────────────────────────────────────────────────────

  test('a source that fails gives NoAnswerError and no text to use', WITH_CLI, async () => {
    const server = await serve();
    template('deploy', server.page('/fail'));
    await withProgram([server.origin], async () => {
      const error = await fails(NoAnswerError, 'mds::no_answer', read(path.join(notes, 'deploy.md')));

      assert.equal(error.name, 'NoAnswerError');
      assert.equal(typeof error.text, 'string');
      assert.doesNotMatch(error.text, /^id /m);
      assert.ok(isVersion(error.version), String(error.version));
      assert.equal(error.questions, undefined);
    });
  });

  test('a source that answered and then fails gives its last value as old', WITH_CLI, async () => {
    const server = await serve();
    template('deploy', server.page('/g', '5s'));
    await withProgram([server.origin], async () => {
      const engine = await Engine.open(notes);
      let reading = await engine.read('deploy');
      assert.equal(reading.state, 'now');

      server.failing = true;

      await until(async () => {
        const next = await engine.wait('deploy', { seen: reading.version, timeoutMs: 1_000 });
        reading = next ?? reading;
        return reading.state === 'old';
      }, () => `the state stays ${reading.state}`);
      assert.match(reading.text, /^id \d+$/m);
      await engine.close();
    });
  });

  test('a page with an address and no yes gives NeedsYesError and sends nothing', async () => {
    const server = await serve();
    template('deploy', server.page());

    const error = await fails(NeedsYesError, 'mds::needs_yes', read(path.join(notes, 'deploy.md')));

    assert.equal(error.name, 'NeedsYesError');
    assert.deepEqual([error.reason, error.why], ['yes', null]);
    assert.doesNotMatch(error.text, /^id /m);
    assert.ok(isVersion(error.version), error.version);
    const engine = await Engine.open(notes);
    await fails(NeedsYesError, 'mds::needs_yes', engine.read('deploy'));
    // The version of an error is a `seen`: no change, so no error again.
    assert.equal(await engine.wait('deploy', { seen: error.version, timeoutMs: 500 }), null);
    await fails(NeedsYesError, 'mds::needs_yes', engine.wait('deploy', { timeoutMs: 500 }));
    await engine.close();
    assert.deepEqual(server.paths, []);
  });

  test('a page that needs a secret gives the command that a person runs', WITH_YES, async () => {
    template(
      'keyed',
      "---\ndata:\n  k:\n    url: 'https://a.test/k'\n    headers: {authorization: {secret: KEY, prefix: 'Bearer '}}\n---\n{{k.id}}\n",
    );
    await allow();
    const engine = await Engine.open(notes);

    const error = await fails(NeedsYesError, 'mds::needs_yes', engine.read('keyed'));
    await engine.close();

    assert.equal(error.reason, 'secret');
    assert.equal(
      error.why,
      'The secret `KEY` is not set. A person must run `mds secret set KEY --for https://a.test` in a terminal.',
    );
    assert.ok(error.text.includes(error.why), error.text);
    assert.ok(isVersion(error.version), error.version);
  });

  test('an address that the run does not list needs a new start', WITH_CLI, async () => {
    const server = await serve();
    const other = await serve();
    template('deploy', server.page());
    await withProgram([server.origin], async () => {
      template('later', other.page());

      const error = await until(async () => {
        const caught = await read(path.join(notes, 'later.md')).catch((refused) => refused);
        if (caught instanceof NeedsYesError) return caught;
        assert.equal(caught.code, 'mds::no_such_page', caught.message);
        return null;
      }, 'the program did not see the new template');

      assert.equal(error.reason, 'start');
      assert.ok(error.why.includes(other.origin), error.why);
      assert.ok(isVersion(error.version));
    });
    assert.deepEqual(other.paths, []);
  });

  test('NeedsValueError has the title, choices and uses, and an answer works', async () => {
    template('escalate', ASKS);
    const file = path.join(notes, 'escalate.md');

    const error = await fails(NeedsValueError, 'mds::needs_value', read(file));

    assert.equal(error.name, 'NeedsValueError');
    assert.equal(error.title, 'Escalation notes');
    assert.deepEqual([error.why, error.list], [null, null]);
    assert.ok(isVersion(error.version));
    assert.doesNotMatch(error.text, /^Team:/m);
    assert.equal(error.questions.length, 1);
    const [question] = error.questions;
    assert.deepEqual([question.name, question.kind], ['team', 'list']);
    assert.deepEqual(question.choices, ['billing', 'operations']);
    assert.deepEqual(question.uses.map((use) => use.line), [7, 8, 9, 10, 11]);
    assert.deepEqual(question.uses[0], { line: 7, text: 'Team: {{ask.team}}' });
    assert.equal(question.moreUses, 2);
    assert.match(error.message, /team/);

    const reading = await read(file, { ask: { team: 'operations' } });
    assert.match(reading.text, /^Team: operations$/m);

    const wrong = await fails(NeedsValueError, 'mds::needs_value', read(file, { ask: { team: 'no\u001bteam' } }));
    assert.equal(typeof wrong.why, 'string');
    assert.ok(!wrong.message.includes('\u001b'));
  });

  test('each other fault is an Error with its code', async () => {
    template('bad', '{{nothing}}\n');

    const broken = await fails(Error, 'mds::live_template', read(path.join(notes, 'bad.md')));

    assert.match(broken.message, /nothing/);
    await fails(Error, 'mds::no_such_page', read(path.join(notes, 'none.md')));
    await fails(Error, 'mds::not_live_folder', read(path.join(tmp, 'plain.md')));
    await fails(Error, 'mds::not_live_folder', Engine.open(path.join(tmp, 'home')));
  });

  // ── Wait ───────────────────────────────────────────────────────────────────

  test('a changed template ends a wait with a new version; no change gives null', async () => {
    template('note', 'before\n');
    const engine = await Engine.open(notes);
    const first = await engine.read('note');

    const began = Date.now();
    assert.equal(await engine.wait('note', { seen: first.version, timeoutMs: 1_200 }), null);
    const took = Date.now() - began;
    assert.ok(took >= 1_200 && took < 4_000, `${took} ms`);

    setTimeout(() => template('note', 'after\n'), 500);
    const next = await engine.wait('note', { seen: first.version, timeoutMs: LIMIT });
    assert.match(next.text, /^after$/m);
    assert.notEqual(next.version, first.version);

    // The default time limit, and limits that are zero or very large.
    assert.deepEqual(await engine.wait('note'), next);
    assert.equal(await engine.wait('note', { seen: next.version, timeoutMs: 0 }), null);
    assert.deepEqual(await engine.wait('note', { timeoutMs: Number.MAX_VALUE, seen: null }), next);
    await engine.close();
  });

  for (const [what, broken] of [
    ['has an error', '{{nothing}}\n'],
    ['can never give a text', '@message system:\nhi\n@end\n'],
  ]) {
    test(`a template that ${what} has a version, and a wait with it holds until the repair`, async () => {
      template('note', broken);
      const engine = await Engine.open(notes);

      const error = await fails(Error, 'mds::live_template', engine.read('note'));
      assert.ok(isVersion(error.version), String(error.version));
      assert.equal(typeof error.text, 'string');
      assert.equal(await engine.wait('note', { seen: error.version, timeoutMs: 1_200 }), null);

      setTimeout(() => template('note', 'repaired\n'), 500);
      const repaired = await engine.wait('note', { seen: error.version, timeoutMs: LIMIT });

      assert.match(repaired.text, /^repaired$/m);
      await engine.close();
    });
  }

  test('`seen` from a NeedsValueError waits for the next state', async () => {
    template('escalate', ASKS);
    const engine = await Engine.open(notes);
    const error = await fails(NeedsValueError, 'mds::needs_value', engine.read('escalate'));

    assert.equal(await engine.wait('escalate', { seen: error.version, timeoutMs: 500 }), null);
    const reading = await engine.wait('escalate', {
      ask: { team: 'billing' },
      seen: error.version,
      timeoutMs: LIMIT,
    });

    assert.match(reading.text, /^Team: billing$/m);
    await engine.close();
  });

  test('the JS thread goes on while 8 calls wait', async () => {
    template('note', 'a note\n');
    const engine = await Engine.open(notes);
    const { version } = await engine.read('note');
    let turns = 0;
    const timer = setInterval(() => {
      turns += 1;
    }, 10);

    await Promise.all(
      Array.from({ length: 8 }, () => engine.wait('note', { seen: version, timeoutMs: 1_000 })),
    );
    clearInterval(timer);

    assert.ok(turns > 20, `${turns} turns`);
    await engine.close();
  });

  test('more than 64 calls: the extra ones get their code, the first ones work', async () => {
    template('note', 'a note\n');
    const engine = await Engine.open(notes);
    const { version } = await engine.read('note');

    const got = await Promise.allSettled(
      Array.from({ length: 70 }, () => engine.wait('note', { seen: version, timeoutMs: 1_500 })),
    );

    const results = got.map((one) => (one.status === 'fulfilled' ? one.value : one.reason.code));
    assert.deepEqual(results, [...Array(64).fill(null), ...Array(6).fill('mds::too_many_readers')]);
    assert.equal((await engine.read('note')).version, version);
    await engine.close();
  });

  // ── Signals of a call ──────────────────────────────────────────────────────

  test('an abort rejects a wait at once with its reason, and the listener goes away', async () => {
    template('note', 'a note\n');
    const engine = await Engine.open(notes);
    const { version } = await engine.read('note');
    const unhandled = [];
    const note = (reason) => unhandled.push(reason);
    process.on('unhandledRejection', note);
    const reason = new Error('the client left');
    const controller = new AbortController();
    const { signal } = controller;

    const waiting = engine.wait('note', { seen: version, signal });
    assert.equal(getEventListeners(signal, 'abort').length, 1);
    const began = Date.now();
    controller.abort(reason);

    await assert.rejects(waiting, (error) => error === reason);
    assert.ok(Date.now() - began < 500);
    assert.equal(getEventListeners(signal, 'abort').length, 0);

    const kept = new AbortController();
    assert.equal(await engine.wait('note', { seen: version, timeoutMs: 200, signal: kept.signal }), null);
    assert.deepEqual(await engine.read('note', { signal: kept.signal }), await read(path.join(notes, 'note.md'), { signal: kept.signal }));
    assert.equal(getEventListeners(kept.signal, 'abort').length, 0);

    await engine.close();
    await pause(200);
    process.off('unhandledRejection', note);
    assert.deepEqual(unhandled, []);
  });

  test('the thread of an aborted wait ends', { skip: WINDOWS && 'this test counts threads on Linux and macOS only' }, async () => {
    template('note', 'a note\n');
    const engine = await Engine.open(notes);
    const { version } = await engine.read('note');
    const base = await settledThreads();
    const controller = new AbortController();
    const waiting = Array.from({ length: 8 }, () =>
      engine.wait('note', { seen: version, signal: controller.signal }).catch((error) => error.name),
    );
    await until(() => threads() >= base + 8, () => `8 calls: ${base} -> ${threads()}`, 5_000);

    controller.abort();

    assert.deepEqual(await Promise.all(waiting), Array(8).fill('AbortError'));
    await until(() => threads() <= base, () => `after abort: ${base} -> ${threads()}`, 3_000);
    await engine.close();
  });

  test('a signal that is already aborted starts nothing and sends no request', WITH_YES_AND_THREADS, async () => {
    const server = await serve();
    template('deploy', server.page());
    await allow();
    const reason = { gone: true };
    const signal = AbortSignal.abort(reason);
    const engine = await Engine.open(notes);
    const base = await settledThreads();

    for (const call of [
      read(path.join(notes, 'deploy.md'), { signal }),
      engine.read('deploy', { signal }),
      engine.wait('deploy', { signal }),
    ]) {
      await assert.rejects(call, (error) => error === reason);
    }

    assert.equal(threads(), base);
    await pause(1_000);
    assert.deepEqual(server.paths, []);
    await engine.close();
  });

  test('an abort ends a read of a source that hangs', WITH_CLI, async () => {
    const server = await serve();
    template('slow', server.page('/hang'));
    await withProgram([server.origin], async () => {
      const controller = new AbortController();
      const reading = read(path.join(notes, 'slow.md'), { signal: controller.signal });
      await until(() => server.paths.length > 0, 'no request came');
      const began = Date.now();
      controller.abort();

      await assert.rejects(reading, { name: 'AbortError' });
      assert.ok(Date.now() - began < 500);
    });
  });

  test('a read gives its result before its engine has ended, and at most 64 engines end', WITH_YES, async () => {
    const server = await heldRequest();
    template('note', 'a note\n');
    const addon = createRequire(import.meta.url)('@mdscript/mds-napi');
    const calls = Array.from({ length: 64 }, () => addon.read(path.join(notes, 'slow.md')));
    const done = calls.map((call) => call.done.catch(() => {}));
    await until(() => server.paths.length > 0, 'no request came');
    await pause(1_000);

    const began = Date.now();
    for (const call of calls) call.cancel();
    await Promise.all(done);
    const took = Date.now() - began;

    assert.ok(took < 3_000, `${took} ms: the result waited for the end of the engine`);
    // The 64 engines still end, each with its request: no more are made.
    await assert.rejects(read(path.join(notes, 'note.md')), coded('mds::too_many_readers'));
    await until(
      () => read(path.join(notes, 'note.md')).then(() => true, () => false),
      'no place came back',
      30_000,
    );
  });

  // ── Close and the end of the process ───────────────────────────────────────

  test('close: two times, during a wait, and before a call', async () => {
    template('note', 'a note\n');
    const engine = await Engine.open(notes);
    const { version } = await engine.read('note');
    const waiting = engine.wait('note', { seen: version }).catch((error) => error);

    const began = Date.now();
    await Promise.all([engine.close(), engine.close()]);

    assert.ok(Date.now() - began < 3_000);
    assert.equal((await waiting).code, 'mds::engine_closed');
    await engine.close();
    await fails(Error, 'mds::engine_closed', engine.read('note'));
    await fails(Error, 'mds::engine_closed', engine.wait('note', { timeoutMs: 100 }));
  });

  test('close settles when each thread of the engine has ended, also with a source that hangs', WITH_YES_AND_THREADS, async () => {
    const server = await heldRequest();
    const base = threads();
    const engine = await Engine.open(notes);
    assert.equal(await engine.wait('slow', { timeoutMs: 200 }), null);
    await until(() => server.paths.length === 1, 'no request came');

    await engine.close();

    // The thread of the close itself can still be on its way out.
    await until(() => threads() <= base, () => `after close: ${base} -> ${threads()}`, 500);
  });

  test('a process ends by itself after a close, and with an engine that nobody uses', async () => {
    template('note', 'a note\n');
    for (const last of ['await engine.close();', '']) {
      const child = node(`
        import { Engine } from ${JSON.stringify(PACKAGE)};
        const engine = await Engine.open(process.argv[2]);
        await engine.read('note');
        ${last}
        process.stdout.write(String(Date.now()));
      `, { args: [notes] });

      const end = await ended(child);

      assert.deepEqual([end.code, end.signal], [0, null], end.stderr);
      assert.ok(end.at - Number(end.stdout) < 3_000, `${end.at - Number(end.stdout)} ms`);
    }
  });

  for (const [what, call] of [
    ['a read', "read(process.argv[2] + '/slow.md')"],
    ['a wait', "(await Engine.open(process.argv[2])).wait('slow')"],
  ]) {
    test(`process.exit() during ${what} of a source that hangs ends at once`, WITH_YES, async () => {
      const server = await heldRequest();
      const child = node(`
        import { Engine, read } from ${JSON.stringify(PACKAGE)};
        const call = ${call};
        call.catch(() => {});
        setTimeout(() => {
          process.stdout.write(String(Date.now()));
          process.exit(7);
        }, 1500);
      `, { args: [notes] });

      const end = await ended(child);

      assert.deepEqual([end.code, end.signal], [7, null], end.stderr);
      assert.ok(end.at - Number(end.stdout) < 3_000, `${end.at - Number(end.stdout)} ms`);
      assert.equal(server.paths.length, 1, 'the call did not send its request');
    });
  }

  test('worker.terminate() during a wait ends the worker with no crash', WITH_YES, async () => {
    const server = await heldRequest();
    // Only the worker loads the addon, so its library must stay while threads run.
    const worker = `
      import { parentPort, workerData } from 'node:worker_threads';
      import { Engine } from ${JSON.stringify(PACKAGE)};
      const engine = await Engine.open(workerData);
      const waiting = engine.wait('slow');
      parentPort.postMessage('waiting');
      await waiting;
    `;
    const child = node(`
      import { Worker } from 'node:worker_threads';
      const worker = new Worker(new URL('./worker.mjs', import.meta.url), { workerData: process.argv[2] });
      worker.once('message', () => setTimeout(async () => {
        const began = Date.now();
        await worker.terminate();
        const took = Date.now() - began;
        // The threads of the call end after their worker is gone.
        setTimeout(() => process.stdout.write(String(took)), 2500);
      }, 1000));
    `, { args: [notes], files: { 'worker.mjs': worker } });

    const end = await ended(child);

    assert.deepEqual([end.code, end.signal], [0, null], end.stderr);
    assert.ok(Number(end.stdout) < 3_000, end.stdout);
    assert.equal(server.paths.length, 1, 'the call did not send its request');
  });

  // These two have no address, so they run on Windows too.
  test('process.exit() during a wait for a change ends at once', async () => {
    template('note', 'a note\n');
    const child = node(`
      import { Engine } from ${JSON.stringify(PACKAGE)};
      const engine = await Engine.open(process.argv[2]);
      const { version } = await engine.read('note');
      engine.wait('note', { seen: version }).catch(() => {});
      setTimeout(() => {
        process.stdout.write(String(Date.now()));
        process.exit(7);
      }, 500);
    `, { args: [notes] });

    const end = await ended(child);

    assert.deepEqual([end.code, end.signal], [7, null], end.stderr);
    assert.ok(end.at - Number(end.stdout) < 3_000, `${end.at - Number(end.stdout)} ms`);
  });

  test('worker.terminate() during a wait for a change ends the worker with no crash', async () => {
    template('note', 'a note\n');
    // Only the worker loads the addon, so its library must stay while threads run.
    const worker = `
      import { parentPort, workerData } from 'node:worker_threads';
      import { Engine } from ${JSON.stringify(PACKAGE)};
      const engine = await Engine.open(workerData);
      const { version } = await engine.read('note');
      const waiting = engine.wait('note', { seen: version });
      parentPort.postMessage('waiting');
      await waiting;
    `;
    const child = node(`
      import { Worker } from 'node:worker_threads';
      const worker = new Worker(new URL('./worker.mjs', import.meta.url), { workerData: process.argv[2] });
      worker.once('message', () => setTimeout(async () => {
        const began = Date.now();
        await worker.terminate();
        const took = Date.now() - began;
        setTimeout(() => process.stdout.write(String(took)), 2500);
      }, 500));
    `, { args: [notes], files: { 'worker.mjs': worker } });

    const end = await ended(child);

    assert.deepEqual([end.code, end.signal], [0, null], end.stderr);
    assert.match(end.stdout, /^\d+$/);
    assert.ok(Number(end.stdout) < 3_000, end.stdout);
  });

  for (const [how, ending] of [
    ['terminate()', 'await worker.terminate();'],
    ['its own exit', "const gone = new Promise((resolve) => worker.once('exit', resolve));\n        worker.postMessage('exit');\n        await gone;"],
  ]) {
    test(`a worker that ends by ${how} ends its waits, which give their places back`, async () => {
      template('note', 'a note\n');
      // The calls that settle first must leave nothing that the end of the worker runs.
      const worker = `
        import { parentPort, workerData } from 'node:worker_threads';
        import { Engine } from ${JSON.stringify(PACKAGE)};
        const engine = await Engine.open(workerData);
        const { version } = await engine.read('note');
        for (let call = 0; call < 200; call += 1) {
          await engine.wait('note', { seen: version, timeoutMs: 0 });
        }
        for (let place = 0; place < 64; place += 1) {
          engine.wait('note', { seen: version, timeoutMs: 20_000 }).catch(() => {});
        }
        parentPort.once('message', () => process.exit(0));
        parentPort.postMessage('waiting');
      `;
      const child = node(`
        import { Worker } from 'node:worker_threads';
        import { read } from ${JSON.stringify(PACKAGE)};
        const outcome = () => read(process.argv[2]).then(() => 'read', (error) => error.code);
        const worker = new Worker(new URL('./worker.mjs', import.meta.url), { workerData: process.argv[3] });
        worker.once('message', async () => {
          const full = await outcome();
          ${ending}
          const began = Date.now();
          let after = await outcome();
          while (after !== 'read' && Date.now() - began < 8_000) {
            await new Promise((resolve) => setTimeout(resolve, 50));
            after = await outcome();
          }
          process.stdout.write(JSON.stringify({ full, after, took: Date.now() - began }));
        });
      `, { args: [path.join(notes, 'note.md'), notes], files: { 'worker.mjs': worker } });

      const end = await ended(child);

      assert.deepEqual([end.code, end.signal], [0, null], end.stderr);
      const { full, after, took } = JSON.parse(end.stdout);
      // The control: the waits of the worker held each place.
      assert.equal(full, 'mds::too_many_readers');
      assert.equal(after, 'read', `after ${took} ms`);
      // At most one slice and its limit, far less than the 20 s of the waits.
      assert.ok(took < 3_000, `${took} ms`);
    });
  }

  // ── Without the addon ──────────────────────────────────────────────────────

  const WITHOUT = `
    import { compile, Engine, getBackend, init, isMdsError, read } from ${JSON.stringify(PACKAGE)};
    const said = {};
    for (const [name, call] of [
      ['read', () => read(process.argv[2] + '/note.md')],
      ['open', () => Engine.open(process.argv[2])],
    ]) {
      said[name] = await call().then(
        () => 'no error',
        (error) => ({
          code: error.code,
          typed: isMdsError(error),
          message: error.message,
          cause: error.cause?.message ?? null,
        }),
      );
    }
    await init();
    said.backend = getBackend();
    said.output = compile('Hello {{n}}!\\n', { vars: { n: 'you' } }).output;
    process.stdout.write(JSON.stringify(said));
  `;

  const BLOCK = `
    const Module = require('node:module');
    const resolve = Module._resolveFilename;
    Module._resolveFilename = function (request, ...rest) {
      if (request === '@mdscript/mds-napi') throw new Error('planted: the addon can not load');
      return resolve.call(this, request, ...rest);
    };
  `;

  const OLDER = `
    const Module = require('node:module');
    const load = Module._load;
    Module._load = function (request, ...rest) {
      const loaded = load.call(this, request, ...rest);
      if (request !== '@mdscript/mds-napi') return loaded;
      const older = { ...loaded };
      delete older.read;
      delete older.Engine;
      return older;
    };
  `;

  for (const [what, options, backend, cause] of [
    ['MDS_BACKEND=wasm', { env: { MDS_BACKEND: 'wasm' } }, 'wasm', null],
    ['an addon that can not load', { flags: ['--require', './preload.cjs'], files: { 'preload.cjs': BLOCK } }, 'wasm', /planted: the addon can not load/],
    ['an addon with no live exports', { flags: ['--require', './preload.cjs'], files: { 'preload.cjs': OLDER } }, 'native', null],
  ]) {
    test(`with ${what}, read and Engine.open give mds::no_addon and compile works`, async () => {
      template('note', 'a note\n');
      const env = { MDS_BACKEND: undefined, ...options.env };
      const child = node(WITHOUT, { ...options, env, args: [notes] });

      const end = await ended(child);

      assert.equal(end.code, 0, end.stderr);
      const said = JSON.parse(end.stdout);
      for (const name of ['read', 'open']) {
        assert.equal(said[name].code, 'mds::no_addon', JSON.stringify(said[name]));
        assert.equal(said[name].typed, true);
        assert.match(said[name].message, /@mdscript\/mds-napi/);
        assert.match(said[name].message, /compile works without it/);
        if (cause) assert.match(said[name].cause, cause);
      }
      assert.equal(said.backend, backend);
      assert.equal(said.output, 'Hello you!\n');
    });
  }

  test('read and Engine.open need no init, and do not choose the backend of compile', async () => {
    template('note', 'a note\n');
    await read(path.join(notes, 'note.md'));
    assert.throws(() => compile('x'), /call await init\(\)/);
    await init();
    assert.equal(compile('x\n').output, 'x\n');
  });

  // ── The documents ──────────────────────────────────────────────────────────

  // A checkout on Windows can have CRLF line ends.
  const document = (...file) => readFileSync(path.join(HERE, ...file), 'utf8').replaceAll('\r\n', '\n');

  function firstExample() {
    const section = document('..', 'README.md').split('\n## Read a live page\n')[1];
    assert.ok(section, 'the README has no section "Read a live page"');
    return section.split('```js\n')[1].split('\n```')[0];
  }

  const EXAMPLE_SKIP = { skip: WINDOWS && 'the examples are not tried on Windows' };

  test('the Node.js example of the examples folder reads a live page', EXAMPLE_SKIP, async () => {
    const example = path.join(REPO_ROOT, 'examples', 'node-api-test.mjs');
    const child = spawn(process.execPath, [example], { cwd: tmp, stdio: ['ignore', 'pipe', 'pipe'] });
    const end = await ended(child);

    assert.deepEqual([end.code, end.signal], [0, null], `${end.stdout}${end.stderr}`);
    assert.match(end.stdout, /^Backend: native$/m);
    assert.match(end.stdout, /^ {2}PASS {2}read: a live page$/m);
  });

  test('the document of the libraries holds the first example of the README', () => {
    const libraries = document('..', '..', '..', 'docs', 'libraries.md');
    assert.ok(libraries.includes(`\`\`\`js\n${firstExample()}\n\`\`\``), 'docs/libraries.md differs');
  });

  test('the first example of the README section runs against a started folder', WITH_CLI, async () => {
    const example = firstExample();
    assert.ok(example.includes("from '@mdscript/mds';"), example);
    // The child has no package folder of its own: it takes the built entry.
    const script = example.replace("'@mdscript/mds'", JSON.stringify(PACKAGE));
    const page = '---\nask:\n  team: [billing, operations]\n---\nNotes of {{ask.team}}.\n';
    template('escalate', page);
    await withProgram([], async () => {
      const child = node(script);
      let changes = 0;
      // A change while the example waits ends its wait.
      const changing = setInterval(() => {
        changes += 1;
        template('escalate', `${page}Change ${changes}.\n`);
      }, 1_000);
      const end = await ended(child);
      clearInterval(changing);

      assert.deepEqual([end.code, end.signal], [0, null], end.stderr);
      assert.match(end.stdout, /^Notes of operations\.$/m);
      assert.match(end.stdout, /^Change \d+\.$/m);
    });
  });

  // ── Options ────────────────────────────────────────────────────────────────

  test('an unknown key throws at once', async () => {
    template('note', 'a note\n');
    const engine = await Engine.open(notes);
    const unknown = coded('mds::invalid_options');

    assert.throws(() => read('note.md', { seen: 'x' }), unknown);
    assert.throws(() => engine.read('note', { timeoutMs: 1 }), unknown);
    assert.throws(() => engine.wait('note', { timeout: 1 }), unknown);
    await engine.close();
  });

  test('each other bad option rejects with mds::invalid_options', async () => {
    template('escalate', ASKS);
    const engine = await Engine.open(notes);
    const file = path.join(notes, 'escalate.md');
    const bad = [
      () => read(3),
      () => read(undefined),
      () => Engine.open(null),
      () => engine.read(['escalate']),
      () => engine.wait(7),
      () => read(file, 'ask'.length),
      () => read(file, { ask: { team: 3 } }),
      () => engine.read('escalate', { ask: ['team'] }),
      () => engine.wait('escalate', { ask: { team: undefined } }),
      () => engine.wait('escalate', { seen: 4 }),
      ...[-1, Number.NaN, Number.POSITIVE_INFINITY, '5', null].map(
        (timeoutMs) => () => engine.wait('escalate', { timeoutMs }),
      ),
      () => read(file, { signal: {} }),
      () => engine.wait('escalate', { signal: null }),
    ];

    for (const [index, call] of bad.entries()) {
      const refused = call();
      assert.ok(refused instanceof Promise, `call ${index} gave no promise`);
      await assert.rejects(refused, coded('mds::invalid_options'), `call ${index}`);
    }
    await engine.close();
  });

  test('no one can construct an engine', () => {
    assert.throws(() => new Engine(), TypeError);
  });
});
