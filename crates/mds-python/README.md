# markdown-script

Native **Python bindings** for [MDS (Markdown Script)](https://github.com/dean0x/markdown-script) —
a composable LLM prompt-template compiler. Compile `.mds` templates to Markdown or
structured chat messages in-process, backed by the same Rust core as the MDS CLI and
the Node.js / WASM bindings. Output is byte-identical across every binding.

```bash
pip install markdown-script
```

## The `mds` command

From version 0.14.0, the wheel also gives the `mds` command. You do not need Rust or Node.js.

```bash
mds --version
mds build page.mds
```

There are wheels for macOS (x64, arm64), Linux (x64, arm64, with glibc or musl) and Windows (x64).
On a different system, pip builds the package from the source package. The source package has no
`mds` program. For the command there, run `cargo install mds-cli`.

The [command reference](https://github.com/dean0x/markdown-script/blob/main/docs/cli-reference.md) gives each command.

## Quick start

```python
import markdown_script

# Markdown template
r = markdown_script.compile("Hello {{name}}!", vars={"name": "Alice"})
assert r.kind == "markdown"
assert r.output == "Hello Alice!"

# @message template → structured messages
r = markdown_script.compile("@message user:\nHi\n@end\n")
assert r.kind == "messages"
assert r.messages[0].role == "user"
assert r.output is None            # inactive payload is None

# Validate without rendering
markdown_script.check("Hello {{name}}!", vars={"name": "Bob"})

# Compile a file (dependencies come back as absolute paths)
r = markdown_script.compile_file("prompts/agent.mds")
print(r.dependencies)
```

## API

All compile/check functions return a typed, picklable result. Keyword arguments are
keyword-only; `scan_imports` takes its argument positionally.

| Function | Signature |
|----------|-----------|
| `compile` | `compile(source, *, vars=None, base_path=None, network=None, source_map=False, sources_content=False, ask=None, today=None) -> CompileResult` |
| `compile_file` | `compile_file(path, *, vars=None, network=None, source_map=False, sources_content=False, ask=None, today=None) -> CompileResult` |
| `compile_virtual` | `compile_virtual(modules, entry, *, vars=None, network=None, source_map=False, sources_content=False, ask=None, today=None) -> CompileResult` |
| `compile_step` | `compile_step(source, *, vars=None, base_path=None, network, state=None, source_map=False, sources_content=False, ask=None, today=None) -> Step` |
| `check` | `check(source, *, vars=None, base_path=None) -> CheckResult` |
| `check_file` | `check_file(path, *, vars=None) -> CheckResult` |
| `check_virtual` | `check_virtual(modules, entry, *, vars=None) -> CheckResult` |
| `scan_imports` | `scan_imports(source, /) -> list[str]` |
| `lint` | `lint(source, *, vars=None, base_path=None, rules=None) -> LintResult` |
| `lint_file` | `lint_file(path, *, vars=None, rules=None) -> LintResult` |
| `lint_virtual` | `lint_virtual(modules, entry, *, vars=None, rules=None) -> LintResult` |

- `ask` is a map of answer strings and `today` is a UTC day. See [runtime inputs](https://github.com/dean0x/markdown-script/blob/main/docs/libraries.md#python).
- `path` / `base_path` accept `str` or `os.PathLike`.
- `vars` is a mapping of string keys to JSON-compatible values; a non-mapping raises
  `MdsError(code="mds::invalid_options")`.
- `compile_virtual` / `check_virtual` / `lint_virtual` resolve imports against an in-memory
  map; `entry` must be a key in `modules`.
- `source_map=True` generates a Source Map v3 document; `result.source_map` is a `dict`.
  For string-source compiles the source string is named `"input.mds"` — `sources[0]`,
  unless the string `@extends` a base: then the chain's root base comes first.
  `sources_content=True` embeds the original source text in `sourcesContent[]`
  (requires `source_map=True`).
  ⚠ Privacy: `sources_content=True` embeds the full template source in the map.
- `rules` is a mapping of rule name → severity string (`"off"`, `"info"`, `"warn"`, `"error"`).
  Unknown severity values raise `MdsError(code="mds::invalid_options")`; unknown rule names
  emit a warning and lint continues — the unknown name has no effect, but a non-empty
  `result.lint_warnings` list signals the problem so callers can surface it.
  `LintResult` exposes `.version`, `.truncated`, `.lint_warnings`, `.to_dict()`, `.to_json()`, and `.files`
  — a `list[LintFileReport]`. Each `LintFileReport` has `.file` (`str`) and `.diagnostics`
  (`list[LintDiagnostic]`). `LintDiagnostic` carries `.rule`, `.severity`, `.message`,
  `.help` (`str | None`), `.fixable` (`bool`), `.fix_edits` (`list[dict] | None`), and `.span` (`Span | None`).
  `LintFileReport` and `LintDiagnostic` are frozen, picklable, and comparable by value.
  **`files[].file` key:** `lint()` sets this to `"input.mds"` (string-source); `lint_file()` sets it to
  the file's path; `lint_virtual()` sets it to the caller-supplied entry key. The CLI additionally
  relabels stdin input as `"<stdin>"` — this asymmetry does not apply to the Python binding.

### URL data entries (`network=`)

`network` is the network grant: `{"allow": [...], "allow_imports": bool, "secrets": {...},
"allow_methods": [...], "strict_origins": bool}`.
`allow` holds 1 to 64 allow items, such as `"api.example"` or `"http://127.0.0.1:8080"`.
`allow_imports` is the opt-in for a URL entry of an imported module, `False` when absent.
`secrets` holds at most 16 host secrets, `{"NAME": {"value": ..., "origin": ...}}`.
`allow_methods` is the method grant: a list of 0 to 5 different effect methods, from `"POST"`,
`"PUT"`, `"PATCH"`, `"DELETE"` and `"OPTIONS"`. GET and HEAD need no grant, so the list refuses
them. An effect method is allowed in the entry module only. An effect request waits for the
other requests of the compile, follows no redirect and is sent once. A mapping `body` becomes
JSON, and a string `body` stays literal text.
`strict_origins` refuses a request with a secret header or an effect method that references a
runtime value or a URL entry of another origin, `False` when absent.
Python has no repeated build, so `network` has no key for one. Without `network`, nothing is
sent, and a URL entry with no runtime value raises `MdsError(code="mds::network_denied")`.

- `compile`, `compile_file` and `compile_virtual` with `network=` send the requests and
  compile again until the result is done. They make a new run key for each call, so
  `network` has no `run_key` there. The GIL is released for the whole request loop.
- `compile_step` runs one step: the start, or a resume with `state`, the fetch state
  `{"responses": {<request ID>: <response>}}`. `network` is required and holds `run_key`: 64
  lower-case hex digits. Make one random key for each compile, keep it for every step of that
  compile, and never log it or show it. A `need` step gives the `Request` objects that your
  code sends. Add each response under its request ID, and call again with the same arguments
  until the step is `done`.
- `Step`, `Request` and `RequestHeader` are frozen, and Python code can not make them.
  `repr` of a `Request` shows its template form only (`id`, `method`, `template`, `origin`).
  `url`, `headers` and `body` (the body bytes, or `None`) are for the code that sends the
  request. A secret header has the secret name and the prefix, never the value.
- `check`, `lint`, `scan_imports` and their file and virtual forms refuse the `network`
  keyword. The binding has no TLS root option and reads no `mds.json` file.

The fetch state form and the other rules are in spec §4.12 "Binding hosts".

### Result objects

`CompileResult` exposes `.kind` (`"markdown"` | `"messages"`), `.output` (`str | None`),
`.messages` (`list[Message] | None`), `.warnings`, `.dependencies`, and `.source_map`
(`dict | None`). `CheckResult` exposes `.warnings`. Both offer `.to_dict()` and `.to_json()`.

> **`to_dict()` vs `to_json()` asymmetry (source maps):** `CompileResult.to_dict()` always
> includes `"sourceMap": None` when no source map was generated — Python-idiomatic
> always-present. `to_json()` omits the key when absent, matching the canonical wire format
> shared with the CLI, napi, and WASM surfaces for byte-identical cross-surface parity.

Results are frozen, comparable by value, intentionally unhashable, and picklable.

### Errors

Every failure raises `markdown_script.MdsError` (a subclass of `Exception`):

```python
try:
    markdown_script.compile("Hello {{undefined}}!")
except markdown_script.MdsError as e:
    print(e.code)          # "mds::undefined_var"
    print(str(e))          # == e.message
    print(e.help)          # hint, or None
    if e.span:
        print(e.span.line, e.span.column)   # 1-indexed
    print(e.file)          # the file that the span points into, or None
    print(e.questions)     # list of AskQuestion for "mds::ask", or None
```

## Concurrency

Compilation is synchronous, stateless CPU work and **releases the GIL**, so calls
parallelise across threads. For `asyncio`, offload with `asyncio.to_thread(markdown_script.compile, src)`.
The extension is also free-threading (`cp314t`) ready — result classes are frozen and
the module declares `gil_used = false` — though a free-threaded wheel is not yet shipped.

## License

MIT © the MDS authors.
