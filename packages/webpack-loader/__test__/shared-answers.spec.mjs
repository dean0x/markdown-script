import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import { test } from 'node:test';
import webpack from 'webpack';
import { project } from '../../bundler-utils/__test__/net-harness.mjs';
import { checkCacheOnDisk, checkSharedAnswers, runLoaderBuild } from '../../bundler-utils/__test__/shared-answers-harness.mjs';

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

test('webpack file cache gives no old page, and keeps a page with no options', { timeout: 60_000 }, async () => {
  await checkCacheOnDisk(build, (dir) => ({ type: 'filesystem', cacheDirectory: join(dir, 'cache') }));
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
