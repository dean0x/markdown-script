import assert from 'node:assert/strict';
import { readFileSync, readdirSync, utimesSync } from 'node:fs';
import { join } from 'node:path';
import { listen, project, reply } from './net-harness.mjs';

const question = (name) => `---\nask: {${name}: text}\n---\n{{ ask.${name} }}\n`;
const files = {
  'index.js': "import a from './team.mds'; import b from './city.mds'; import c from './plain.mds'; console.log(a, b, c);",
  'team.mds': question('team'),
  'city.mds': question('city'),
  'plain.mds': 'Plain marker\n',
};

// Each test leaves its small project in the system temporary folder.
export async function checkSharedAnswers(build) {
  const dir = project(files);
  const ask = { team: 'Support marker', city: 'Paris marker' };
  const all = await build(dir, { ask });
  const extra = await build(dir, { ask: { ...ask, tyop: 'unused-value-marker', 'bad\nname': 'unused-value-marker' } });
  for (const { code } of [all, extra]) {
    for (const text of ['Support marker', 'Paris marker', 'Plain marker']) assert.ok(code.includes(text), text);
  }
  assert.deepEqual(all.warnings, []);
  assert.equal(extra.warnings.length, 1, JSON.stringify(extra.warnings));
  assert.match(extra.warnings[0], /tyop/);
  assert.match(extra.warnings[0], /bad.*name/);
  assert.doesNotMatch(extra.warnings[0], /unused-value-marker|\bteam\b|\bcity\b|bad\nname/);
}

/**
 * Build one page two times with one cache on disk, and change no file between the builds.
 * A page with no loader options comes from the cache. A page with an options object has
 * the text of the options and of the address answers of its own build.
 *
 * `cacheOf(dir)` gives the `cache` option of the bundler for the folder `dir`. With
 * `seesFirstOptions: false`, the bundler itself does not see that a rule got its first
 * options object, for any loader, so that case is left out.
 */
export async function checkCacheOnDisk(build, cacheOf, { seesFirstOptions = true } = {}) {
  let answer = 0;
  const server = await listen((_req, res) => reply(res, `{"n": "address-${++answer}"}`));
  const network = { allow: [server.origin] };
  const address = `---\ndata:\n  a:\n    url: "${server.origin}/x"\n---\n{{ a.n }}\n`;
  const byDefault = '---\nday: default-day\n---\nBody of {{ day }}\n';
  const cases = [
    { name: 'no options', page: 'Plain marker\n', texts: ['Plain marker', 'Plain marker'], kept: true },
    { name: 'today', page: '{{ today }}\n', options: [{ today: '2026-12-27' }, { today: '2026-12-28' }], texts: ['2026-12-27', '2026-12-28'] },
    { name: 'vars', page: '{{ day }}\n', options: [{ vars: { day: 'first-day' } }, { vars: { day: 'second-day' } }], texts: ['first-day', 'second-day'] },
    ...(seesFirstOptions
      ? [{ name: 'vars after no options', page: byDefault, options: [undefined, { vars: { day: 'second-day' } }], texts: ['Body of default-day', 'Body of second-day'] }]
      : []),
    { name: 'vars after an empty object', page: byDefault, options: [{}, { vars: { day: 'second-day' } }], texts: ['Body of default-day', 'Body of second-day'] },
    { name: 'address', page: address, options: [{ network }, { network }], texts: ['address-1', 'address-2'] },
  ];
  const seen = {};
  const expected = {};
  try {
    for (const { name, page, options = [], texts, kept = false } of cases) {
      const dir = project({ 'index.js': "import doc from './page.mds'; console.log(doc);", 'page.mds': page });
      // A bundler can refuse to keep a file that is as new as the build.
      const old = Date.now() / 1000 - 10;
      for (const file of readdirSync(dir)) utimesSync(join(dir, file), old, old);
      seen[name] = [];
      expected[name] = texts.map((text, index) => ({ text, built: index === 0 || !kept }));
      for (const index of texts.keys()) {
        const { code, modules } = await build(dir, options[index], { cache: cacheOf(dir) });
        seen[name].push({
          text: texts.find((text) => code.includes(text)),
          built: modules.find((module) => module.name === './page.mds')?.built,
        });
      }
    }
    assert.deepEqual(seen, expected);
  } finally {
    await server.close();
  }
}

export async function runLoaderBuild(host, dir, loader, options, overrides = {}) {
  const compiler = host({
    context: dir, entry: './index.js', mode: 'development', devtool: false,
    output: { path: join(dir, 'dist'), filename: 'bundle.js' },
    module: { rules: [{ test: /\.mds$/, use: { loader, options } }] },
    ...overrides,
  });
  try {
    const stats = await new Promise((resolve, reject) => compiler.run((error, result) => {
      if (error) reject(error);
      else resolve(result);
    }));
    const json = stats.toJson({ all: false, warnings: true, errors: true, modules: true, cachedModules: true });
    return {
      code: stats.hasErrors() ? '' : readFileSync(join(dir, 'dist/bundle.js'), 'utf8'),
      errors: json.errors.map(({ message }) => message),
      warnings: json.warnings.map(({ message }) => message),
      modules: json.modules,
    };
  } finally {
    await new Promise((resolve, reject) => compiler.close((error) => error ? reject(error) : resolve()));
  }
}
