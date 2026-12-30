/**
 * Tests of the live exports of the native addon: `read` and the class `Engine`.
 *
 * Run with: node --test __test__/live.spec.mjs
 *
 * Each test has its own state folder in a temporary folder, so no test touches the state
 * of the user. No program runs here and no page has a yes, so no test sends a request.
 */

import { createRequire } from 'node:module';
import { execFileSync } from 'node:child_process';
import { afterEach, beforeEach, test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const require = createRequire(import.meta.url);
const addon = require('../mds-napi.node');

/** The places of the process for `read` and `wait`. */
const MAX_CALLS = 64;

const STATE_VARS = ['HOME', 'XDG_STATE_HOME', 'LOCALAPPDATA'];
const saved = Object.fromEntries(STATE_VARS.map((name) => [name, process.env[name]]));
let tmp;
let notes;

beforeEach(() => {
  tmp = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'mds-napi-live-')));
  notes = path.join(tmp, 'notes');
  fs.mkdirSync(path.join(notes, '_templates'), { recursive: true });
  for (const name of STATE_VARS) process.env[name] = path.join(tmp, 'home');
});

afterEach(() => {
  for (const name of STATE_VARS) {
    if (saved[name] === undefined) delete process.env[name];
    else process.env[name] = saved[name];
  }
  fs.rmSync(tmp, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
});

function template(page, text) {
  fs.writeFileSync(path.join(notes, '_templates', `${page}.mds`), text);
}

const ASKS = [
  '---',
  'ask:',
  '  team: [billing, operations]',
  '---',
  '# Escalation notes',
  '',
  'Team: {{ask.team}}',
  '',
].join('\n');

const isVersion = (text) => /^[0-9a-f]{64}$/.test(text);

/** The rejection of `call`, a native call `{ done, cancel }`. */
async function refusal(call) {
  return call.done.then(
    (value) => assert.fail(`no error: ${JSON.stringify(value)}`),
    (error) => error,
  );
}

const coded = (code) => (error) => error instanceof Error && error.code === code;

test('the addon has `read` and `Engine`, and no one can construct an engine', () => {
  assert.equal(typeof addon.read, 'function');
  assert.equal(typeof addon.Engine.open, 'function');
  assert.throws(() => new addon.Engine());
});

test('an engine reads and waits, and `read` reads one page', async () => {
  template('note', 'a note\n');
  const opened = addon.Engine.open(notes);
  assert.ok(opened instanceof Promise);
  const engine = await opened;

  const call = engine.read('note');
  assert.equal(typeof call.cancel, 'function');
  const first = await call.done;

  assert.deepEqual(Object.keys(first).sort(), ['end', 'state', 'text', 'version']);
  assert.match(first.text, /^a note$/m);
  assert.deepEqual([first.state, first.end], ['now', null]);
  assert.ok(isVersion(first.version), first.version);
  assert.deepEqual(await addon.read(path.join(notes, 'note.md')).done, first);
  assert.equal(await engine.wait('note', undefined, first.version, 300).done, null);
  template('note', 'after\n');
  const later = await engine.wait('note', undefined, first.version, 30_000).done;
  assert.match(later.text, /^after$/m);
  assert.notEqual(later.version, first.version);
  await engine.close();
});

test('each error of a state gives its exact values as attributes', async () => {
  template('deploy', "---\ndata:\n  g: {url: 'http://127.0.0.1:9/g'}\n---\n{{g.id}}\n");
  template('escalate', ASKS);
  const engine = await addon.Engine.open(notes);

  const yes = await refusal(engine.read('deploy'));
  assert.equal(yes.code, 'mds::needs_yes');
  assert.deepEqual([yes.reason, yes.why], ['yes', null]);
  assert.equal(typeof yes.text, 'string');
  assert.ok(isVersion(yes.version), yes.version);

  const value = await refusal(engine.read('escalate'));
  assert.equal(value.code, 'mds::needs_value');
  assert.deepEqual([value.title, value.why, value.list], ['Escalation notes', null, null]);
  assert.deepEqual(value.questions, [
    {
      name: 'team',
      kind: 'list',
      choices: ['billing', 'operations'],
      uses: [{ line: 7, text: 'Team: {{ask.team}}' }],
      moreUses: 0,
    },
  ]);
  assert.ok(isVersion(value.version), value.version);
  assert.match((await engine.read('escalate', { team: 'operations' }).done).text, /Team: operations/);
  await engine.close();
});

test('each other fault has its code, and no control character in its message', async () => {
  template('bad', '{{nothing}}\n');

  const broken = await refusal(addon.read(path.join(notes, 'bad.md')));
  assert.equal(broken.code, 'mds::live_template');
  assert.match(broken.message, /nothing/);
  assert.equal((await refusal(addon.read(path.join(notes, 'none.md')))).code, 'mds::no_such_page');
  assert.equal((await refusal(addon.read(path.join(tmp, 'plain.md')))).code, 'mds::not_live_folder');
  await assert.rejects(addon.Engine.open(path.join(tmp, 'none')), coded('mds::not_live_folder'));
  await assert.rejects(addon.Engine.open(''), coded('mds::not_live_folder'));

  const engine = await addon.Engine.open(notes);
  const named = await refusal(engine.read('no\u001bpage'));
  assert.equal(named.code, 'mds::no_such_page');
  assert.ok(!named.message.includes('\u001b'));
  await engine.close();
});

test('an answer that is no text and a bad time limit are refused before a call starts', async () => {
  template('escalate', ASKS);
  const engine = await addon.Engine.open(notes);
  const options = coded('mds::invalid_options');

  for (const ask of [{ team: 3 }, ['team'], 'team']) {
    assert.throws(() => engine.read('escalate', ask), options);
    assert.throws(() => engine.wait('escalate', ask, undefined, 100), options);
    assert.throws(() => addon.read(path.join(notes, 'escalate.md'), ask), options);
  }
  for (const limit of [-1, Number.NaN, Number.POSITIVE_INFINITY]) {
    assert.throws(() => engine.wait('escalate', undefined, undefined, limit), options);
  }
  // A very large number of milliseconds is no fault.
  const first = await engine.wait('escalate', { team: 'billing' }, undefined, Number.MAX_VALUE).done;
  assert.match(first.text, /Team: billing/);
  await engine.close();
});

test('at most 64 calls run at one time, and a cancelled call gives its place back', async () => {
  template('note', 'a note\n');
  const engine = await addon.Engine.open(notes);
  const { version } = await engine.read('note').done;
  const wait = () => engine.wait('note', undefined, version, 60_000);

  const running = Array.from({ length: MAX_CALLS }, wait);
  assert.equal((await refusal(wait())).code, 'mds::too_many_readers');
  assert.equal((await refusal(engine.read('note'))).code, 'mds::too_many_readers');
  assert.equal(
    (await refusal(addon.read(path.join(notes, 'note.md')))).code,
    'mds::too_many_readers',
  );

  for (const call of running) call.cancel();
  await Promise.all(running.map((call) => call.done));
  assert.equal((await engine.read('note').done).version, version);
  await engine.close();
});

/** The threads of this process. */
function threads() {
  if (process.platform === 'linux') return fs.readdirSync('/proc/self/task').length;
  const listed = execFileSync('ps', ['-M', '-p', String(process.pid)], { timeout: 30_000 });
  return listed.toString().trimEnd().split('\n').length - 1;
}

/** Wait until `done` is true, at most `limit` milliseconds. */
async function until(done, what, limit) {
  const end = Date.now() + limit;
  while (Date.now() < end) {
    if (done()) return;
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
  assert.fail(what());
}

test(
  'the thread of a cancelled call ends',
  { skip: process.platform === 'win32' && 'this test counts threads on Linux and macOS only' },
  async () => {
    template('note', 'a note\n');
    const engine = await addon.Engine.open(notes);
    const { version } = await engine.read('note').done;
    const base = threads();

    const running = Array.from({ length: 8 }, () => engine.wait('note', undefined, version, 60_000));
    await until(() => threads() >= base + 8, () => `8 calls: ${base} -> ${threads()}`, 5_000);
    for (const call of running) call.cancel();

    await until(() => threads() <= base, () => `after cancel: ${base} -> ${threads()}`, 3_000);
    await engine.close();
  },
);

test('the JS thread goes on while 8 calls wait', async () => {
  template('note', 'a note\n');
  const engine = await addon.Engine.open(notes);
  const { version } = await engine.read('note').done;
  let turns = 0;
  const timer = setInterval(() => {
    turns += 1;
  }, 10);

  const began = Date.now();
  const got = await Promise.all(
    Array.from({ length: 8 }, () => engine.wait('note', undefined, version, 1_000).done),
  );
  clearInterval(timer);

  assert.deepEqual(got, Array(8).fill(null));
  assert.ok(Date.now() - began >= 1_000);
  assert.ok(turns > 20, `${turns} turns`);
  await engine.close();
});

test('a close ends a wait, a second close is no error, and each call after it is refused', async () => {
  template('note', 'a note\n');
  const engine = await addon.Engine.open(notes);
  const { version } = await engine.read('note').done;
  let ended = false;
  const waiting = refusal(engine.wait('note', undefined, version, 60_000)).then((error) => {
    ended = true;
    return error;
  });

  const began = Date.now();
  await Promise.all([engine.close(), engine.close()]);

  assert.ok(ended, 'a close settled before the wait that it ended');
  assert.ok(Date.now() - began < 3_000);
  assert.equal((await waiting).code, 'mds::engine_closed');
  await engine.close();
  for (const call of [engine.read('note'), engine.wait('note', undefined, undefined, 100)]) {
    assert.equal((await refusal(call)).code, 'mds::engine_closed');
  }
});
