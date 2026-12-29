import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { project } from './net-harness.mjs';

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
