import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { test } from 'node:test';
import { rspack } from '@rspack/core';
import { checkSharedAnswers, runLoaderBuild } from '../../bundler-utils/__test__/shared-answers-harness.mjs';

const require = createRequire(import.meta.url);
const loader = require.resolve('../dist-cjs/index.js');
const { _resetForTesting } = require(loader);

test('rspack shares answers and warns about only unused names', { timeout: 15_000 }, async () => {
  await checkSharedAnswers(async (dir, options) => {
    _resetForTesting();
    const result = await runLoaderBuild(rspack, dir, loader, options);
    assert.deepEqual(result.errors, []);
    return result;
  });
});
