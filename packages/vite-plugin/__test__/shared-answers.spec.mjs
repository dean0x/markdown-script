import assert from 'node:assert/strict';
import { join } from 'node:path';
import { test } from 'node:test';
import { build, createServer } from 'vite';
import mdsPlugin from '../dist/index.js';
import { project } from '../../bundler-utils/__test__/net-harness.mjs';
import { checkSharedAnswers } from '../../bundler-utils/__test__/shared-answers-harness.mjs';

test('Vite shares answers and warns about only unused names', { timeout: 15_000 }, async () => {
  await checkSharedAnswers(async (root, options) => {
    const warnings = [];
    const output = await build({
      root, configFile: false, plugins: [mdsPlugin(options)], logLevel: 'silent',
      build: {
        write: false, minify: false,
        rolldownOptions: {
          input: join(root, 'index.js'),
          onwarn: ({ message }) => { warnings.push(message); },
        },
      },
    });
    return { code: output.output.find((file) => file.type === 'chunk').code, warnings };
  });
});

test('Vite dev serves a page without an unused answer notice', { timeout: 15_000 }, async () => {
  const root = project({ 'plain.mds': 'Plain marker\n' });
  const warnings = [];
  const plugin = mdsPlugin({ ask: { extra: 'not used' } });
  const server = await createServer({ root, configFile: false, plugins: [plugin], server: { ws: false, watch: null } });
  server.config.logger.warn = (message) => { warnings.push(message); };
  try {
    const page = await server.transformRequest('/plain.mds');
    assert.match(page.code, /Plain marker/);
    assert.deepEqual(warnings, []);
  } finally {
    await server.close();
  }
});
