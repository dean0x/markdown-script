import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import { test } from 'node:test';
import webpack from 'webpack';
import { project } from '../../bundler-utils/__test__/net-harness.mjs';
import { checkSharedAnswers, runLoaderBuild } from '../../bundler-utils/__test__/shared-answers-harness.mjs';

const require = createRequire(import.meta.url);
const loader = require.resolve('../dist-cjs/index.js');
const { _resetForTesting } = require(loader);

async function build(dir, options, overrides) {
  _resetForTesting();
  const result = await runLoaderBuild(webpack, dir, loader, options, overrides);
  assert.deepEqual(result.errors, []);
  return result;
}

test('webpack shares answers and warns about only unused names', { timeout: 15_000 }, async () => {
  await checkSharedAnswers(build);
});

test('webpack file cache rechecks the day and reuses a plain module', { timeout: 25_000 }, async () => {
  for (const useDay of [true, false]) {
    const dir = project({
      'index.js': "import doc from './page.mds'; console.log(doc);",
      'page.mds': useDay ? '{{ today }}\n' : 'Plain marker\n',
    });
    const cache = { type: 'filesystem', cacheDirectory: join(dir, 'cache') };
    const first = await build(dir, useDay ? { today: '2026-12-27' } : {}, { cache });
    const second = await build(dir, useDay ? { today: '2026-12-28' } : {}, { cache });
    assert.ok(first.code.includes(useDay ? '2026-12-27' : 'Plain marker'));
    assert.ok(second.code.includes(useDay ? '2026-12-28' : 'Plain marker'));
    const built = (result) => result.modules.find(({ name }) => name === './page.mds')?.built;
    assert.deepEqual([built(first), built(second)], [true, useDay]);
  }
});

test('webpack skips the notice on an empty or failed build', { timeout: 15_000 }, async () => {
  const empty = project({ 'index.js': 'console.log("No pages");' });
  const broken = project({
    'index.js': "import './plain.mds'; import './broken.mds';",
    'plain.mds': 'Plain marker\n',
    'broken.mds': '---\nask: {missing: text}\n---\n{{ ask.missing }}\n',
  });
  const options = { ask: { extra: 'not used' } };
  const noPage = await build(empty, options);
  assert.ok(noPage.code.includes('No pages'));
  assert.deepEqual(noPage.warnings, []);
  const failed = await runLoaderBuild(webpack, broken, loader, options);
  assert.equal(failed.errors.length, 1);
  assert.match(failed.errors[0], /missing/);
  assert.deepEqual(failed.warnings, []);
});
