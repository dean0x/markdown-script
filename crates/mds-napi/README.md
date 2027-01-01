# @mdscript/mds-napi

Native Node.js bindings for the [MDS (Markdown Script)](https://github.com/dean0x/markdown-script)
compiler, built with [napi-rs](https://napi.rs/).

This is the high-performance backend used by [`@mdscript/mds`](https://www.npmjs.com/package/@mdscript/mds)
on Node.js. **Most users should depend on `@mdscript/mds`, not this package
directly** — `@mdscript/mds` loads this native addon automatically and falls back
to [`@mdscript/mds-wasm`](https://www.npmjs.com/package/@mdscript/mds-wasm) when a
prebuilt binary is unavailable.

## How it loads

This host package contains only the loader (`index.js`) and TypeScript types
(`index.d.ts`). The compiled `.node` binaries ship in per-platform packages
declared as `optionalDependencies`, filtered by `os`/`cpu`/`libc`:

| Platform package | Target |
|------------------|--------|
| `@mdscript/mds-napi-darwin-arm64` | macOS Apple Silicon |
| `@mdscript/mds-napi-darwin-x64` | macOS Intel |
| `@mdscript/mds-napi-linux-x64-gnu` | Linux x64 (glibc) |
| `@mdscript/mds-napi-linux-x64-musl` | Linux x64 (musl) |
| `@mdscript/mds-napi-linux-arm64-gnu` | Linux arm64 (glibc) |
| `@mdscript/mds-napi-linux-arm64-musl` | Linux arm64 (musl) |
| `@mdscript/mds-napi-win32-x64-msvc` | Windows x64 |

`index.js` selects the matching binary at runtime from `process.platform`,
`process.arch`, and (on Linux) the detected libc.

## API

```js
const { compile, compileFile, check, checkFile, lint, lintFile, lintVirtual } = require('@mdscript/mds-napi');
```

### `compile(source, opts?)`

Compile an MDS source string. Returns a discriminated-union result object:

- Markdown: `{ kind: "markdown", output: string, warnings: string[], dependencies: string[], sourceMap?: object }`
- Messages: `{ kind: "messages", messages: [{role,content},...], warnings: string[], dependencies: string[] }`

Options:
- `basePath` (string) — base directory for `@import` resolution; defaults to cwd.
- `vars` (object) — runtime variable overrides.
- `ask` (string map), `askShared` (Boolean) and `today` (UTC day) — see [runtime inputs](https://github.com/dean0x/markdown-script/blob/main/docs/libraries.md#javascript-and-typescript).
- `sourceMap` (boolean) — generate a Source Map v3 document; result gains `sourceMap`.
  For string-source compiles the source string is named `"input.mds"` — `sources[0]`,
  unless the string `@extends` a base: then the chain's root base comes first.
- `sourcesContent` (boolean) — embed original source text in the map (requires `sourceMap`).
  ⚠ Privacy: embeds the full template source.

### `compileFile(path, opts?)`

Same result shape and options as `compile`, except that `basePath` is not accepted.
The file path sets the base directory.

### `check(source, opts?)` / `checkFile(path, opts?)`

Validate without rendering. Returns `{ warnings: string[] }`.
Options: `basePath`, `vars` (check only; checkFile: `vars` only).
Source-map options are **not accepted** — check does not generate output.

### `lint(source, opts?)` / `lintFile(path, opts?)` / `lintVirtual(modules, entry, opts?)`

Static analysis. Returns the canonical lint JSON:
`{ version: 1, files: [{file, diagnostics: [{rule, severity, message, help: string | null, fixable, fix_edits: ... | null, span: LintSpan | null},...]},...], truncated: bool, lint_warnings?: string[] }`

`help`, `span`, and `fix_edits` are always-present keys in the JSON object; their value is `null` when the rule emits no hint, produces no source span, or carries no fix edits respectively.

Options: `basePath` (lint only — lintFile derives the base from the file path; lintVirtual resolves against the module map), `vars`, `rules` (`Record<string, "off"|"info"|"warn"|"error">`).
Unknown rule names in `rules` emit a warning and lint continues — the unknown name has no effect but `result.lint_warnings` (a `string[]` field, absent when empty) is populated so callers can surface the issue; unknown severity values throw `mds::invalid_options`.

**`files[].file` key:** `lint()` sets this to `"input.mds"` (string-source); `lintFile()` sets it to the file's path; `lintVirtual()` sets it to the caller-supplied entry key. The CLI additionally relabels stdin input as `"<stdin>"` — this asymmetry does not apply to the napi binding.

### URL data entries

`compileStep`, `compileFileStep`, `send`, `checkNetwork` and `netLimits` run the step API of
URL data entries: your code sends each request. The `network` option has the keys `allow`,
`allowImports`, `secrets`, `runKey` (the step functions only), `allowMethods` (the method grant
of `POST`, `PUT`, `PATCH`, `DELETE` and `OPTIONS`), `repeatedBuild`, `allowRepeatedMethods` and
`strictOrigins`. A host that compiles the same templates again sets `repeatedBuild` itself and
keeps its own record of the effect requests that it sent. A `NetRequest` has a `body` getter
that is not enumerable: the body bytes as a `Buffer`, or `null`. `send` answers a request whose
method its own grant does not hold with the failure `method-refused`, and opens no connection.
See [spec §4.12](https://github.com/dean0x/markdown-script/blob/main/spec.md#412-data-sources-data) "Binding hosts" for the forms and rules.

### `read(path, ask?)` and `Engine`

The live exports read the pages of a live folder. `read` and the methods `read` and `wait`
of an engine give `{ done, cancel }`: a promise, and a function that ends the thread of the
call. `Engine.open(folder)` and `close()` give a promise. Use them through `@mdscript/mds`,
which gives typed errors and takes an `AbortSignal`:
[Read a live page](https://github.com/dean0x/markdown-script/blob/main/packages/mds/README.md#read-a-live-page).

See `index.d.ts` for the full typed surface.

## License

MIT — see [LICENSE](https://github.com/dean0x/markdown-script/blob/main/LICENSE).
