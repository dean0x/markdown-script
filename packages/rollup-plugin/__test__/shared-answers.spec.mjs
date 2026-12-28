import assert from 'node:assert/strict';
import { readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';
import { rollup, watch } from 'rollup';
import mdsPlugin from '../dist/index.js';
import { project } from '../../bundler-utils/__test__/net-harness.mjs';
import { checkSharedAnswers } from '../../bundler-utils/__test__/shared-answers-harness.mjs';

async function build(dir, plugin) {
  const warnings = [];
  const bundle = await rollup({
    input: join(dir, 'index.js'), plugins: [plugin],
    onwarn: ({ message }) => { warnings.push(message); },
  });
  try {
    const { output } = await bundle.generate({ format: 'es' });
    return { code: output[0].code, warnings };
  } finally {
    await bundle.close();
  }
}

function nextBundle(watcher, phase) {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => finish(new Error(`Rollup ${phase} did not finish`)), 4_000);
    function finish(error) {
      clearTimeout(timer);
      watcher.off('event', listener);
      if (error) reject(error);
      else resolve();
    }
    async function listener(event) {
      if (event.code === 'ERROR' || event.code === 'BUNDLE_END') {
        try {
          await event.result?.close();
          finish(event.error);
        } catch (error) {
          finish(error);
        }
      }
    }
    watcher.on('event', listener);
  });
}

test('Rollup shares answers and warns about only unused names', { timeout: 15_000 }, async () => {
  await checkSharedAnswers((dir, options) => build(dir, mdsPlugin(options)));
});

test('Rollup counts cached pages still in the graph and warns once per name', { timeout: 15_000 }, async () => {
  const imports = "import team from './team.mds'; import city from './city.mds';";
  const dir = project({
    'index.js': `${imports} console.log(team, city);`,
    'team.mds': '---\nask: {team: text}\n---\n{{ ask.team }}\n',
    'city.mds': '---\nask: {city: text}\n---\n{{ ask.city }}\n',
    'plain.mds': 'Plain marker\n',
  });
  const warnings = [];
  const output = join(dir, 'bundle.js');
  const input = join(dir, 'index.js');
  const transformed = [];
  const watcher = watch({
    input, output: { file: output, format: 'es' },
    // chokidar drops a second change of a file within 50 ms of the first. Poll more slowly than that.
    watch: { chokidar: { usePolling: true, interval: 250 } },
    plugins: [mdsPlugin({ ask: { team: 'Team marker', city: 'City marker', extra: 'not used' } }), {
      name: 'count-pages',
      transform(_, id) { if (id.endsWith('.mds')) transformed.push(id); },
    }],
    onwarn: ({ message }) => { warnings.push(message); },
  });
  try {
    await nextBundle(watcher, 'initial build');
    assert.match(readFileSync(output, 'utf8'), /Team marker/);
    assert.equal(warnings.length, 1);
    assert.match(warnings[0], /extra/);

    const cached = nextBundle(watcher, 'cached build');
    writeFileSync(input, `${imports} console.log('cached', team, city);`);
    await cached;
    assert.match(readFileSync(output, 'utf8'), /cached.*team.*city/);
    assert.deepEqual(transformed.sort(), [join(dir, 'city.mds'), join(dir, 'team.mds')]);
    assert.equal(warnings.length, 1);

    const changed = nextBundle(watcher, 'changed build');
    writeFileSync(input, "import team from './team.mds'; import page from './plain.mds'; console.log(team, page);");
    await changed;
    assert.match(readFileSync(output, 'utf8'), /Plain marker/);
    assert.equal(warnings.length, 2);
    assert.match(warnings[1], /city/);
    assert.doesNotMatch(warnings[1], /team|extra/);
  } finally {
    await watcher.close();
  }
});
