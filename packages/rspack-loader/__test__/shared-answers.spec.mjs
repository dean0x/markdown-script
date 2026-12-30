import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import { test } from 'node:test';
import { rspack } from '@rspack/core';
import { checkCacheOnDisk, checkSharedAnswers, runLoaderBuild } from '../../bundler-utils/__test__/shared-answers-harness.mjs';

const require = createRequire(import.meta.url);
const loader = require.resolve('../dist-cjs/index.js');
const { _resetForTesting } = require(loader);

async function build(dir, options, overrides) {
  _resetForTesting();
  const result = await runLoaderBuild(rspack, dir, loader, options, overrides);
  assert.deepEqual(result.errors, []);
  return result;
}

test('rspack shares answers and warns about only unused names', { timeout: 15_000 }, async () => {
  await checkSharedAnswers(build);
});

test('rspack persistent cache gives no old page, and keeps a page with no options', { timeout: 60_000 }, async () => {
  const cacheOf = (dir) => ({ type: 'persistent', storage: { type: 'filesystem', directory: join(dir, 'cache') } });
  await checkCacheOnDisk(build, cacheOf, { seesFirstOptions: false });
});
