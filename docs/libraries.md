# Libraries and bundlers

A template is a Markdown file with places for values; MDS fills them in and writes the finished page.
MDS runs in your app: as a plugin of a bundler, or as a library for JavaScript, TypeScript, Python and Rust.

- [Bundlers](#bundlers)
- [JavaScript and TypeScript](#javascript-and-typescript)
- [Python](#python)
- [Rust](#rust)
- [Live pages](#live-pages)
- [URL data entries in the libraries](#url-data-entries-in-the-libraries)

| Library | Install | Needs |
|---|---|---|
| [`@mdscript/mds`](../packages/mds/README.md) | `npm install @mdscript/mds` | Node.js 22.12 or later, or a browser |
| [`markdown-script`](../crates/mds-python/README.md) | `pip install markdown-script` | Python 3.11 or later |
| `mds-core` | `cargo add mds-core` | Rust 1.88 or later |

From version 0.14.0, `@mdscript/mds` and `markdown-script` also give the `mds` command. `mds-core` does not. For the command, see [Install the CLI](cli-reference.md#install-the-cli).

## Bundlers

Import `.mds` templates directly in Vite, Rollup, Webpack, and Rspack projects:

```ts
import systemPrompt from './prompts/system.mds';
// systemPrompt is the compiled Markdown string
```

| Package | Bundler | Version |
|---------|---------|---------|
| [`@mdscript/vite-plugin`](../packages/vite-plugin/README.md) | Vite | ^5 \|\| ^6 \|\| ^7 \|\| ^8 |
| [`@mdscript/rollup-plugin`](../packages/rollup-plugin/README.md) | Rollup | ^3 \|\| ^4 |
| [`@mdscript/webpack-loader`](../packages/webpack-loader/README.md) | Webpack | ^5 |
| [`@mdscript/rspack-loader`](../packages/rspack-loader/README.md) | Rspack | ^1 \|\| ^2 |

All plugins require `@mdscript/mds` as a peer dependency.
The plugin or loader options accept `vars`, `network`, `ask`, and `today`.
Each page gets only the answers to the questions it declares.
After a successful build, the plugin gives one notice with the unused question names, not their values.
Watch builds report each unused name at most once. A Vite dev server gives no such notice.
The Webpack and Rspack loaders give no notice if the host does not supply a compiler.

`today` is a fixed UTC day. A dev server or watch process keeps it after midnight UTC.
Restart the process with a new `today` value to use the new day.
Use the [JavaScript option types](#javascript-and-typescript).
Without `network`, nothing is sent ('TP-84 (bundler part, …)' in `packages/bundler-utils/__test__/net.spec.mjs`, one of the tests that spec §4.12 "Replay and network access" lists). Only a proven one-time build (for example `vite build` with no watch) is a one-time build. A dev server, a serve, a watch and a build with no mode signal are repeated builds: there an effect method also needs `allowRepeatedMethods`, and each plugin instance keeps one network session, so it sends an unchanged effect request once (the tests that spec §4.12 "Binding hosts", "Bundler build modes", lists). See each package README for configuration details.

Bundler plugins do not watch collection directories. Use `mds watch` to track new collection pages.

TypeScript module declarations (`.mds` → `string | MdsMessage[]`) are provided by `@mdscript/bundler-utils/mds`. The kind is intrinsic to the template content: Markdown templates produce a `string`; templates with `@message` blocks produce an `MdsMessage[]`.

## JavaScript and TypeScript

```ts
import { init, compile, compileFile, isMdsError } from '@mdscript/mds';

await init();

// Compile a string: the result is a discriminated union based on template content
const result = compile('---\nname: World\n---\nHello {{name}}!\n');
if (result.kind === 'markdown') {
  console.log(result.output);      // string
} else {
  console.log(result.messages);    // { role: string; content: string }[]
}

// Override variables at runtime
const result2 = compile(source, { vars: { env: 'production' } });

// Compile a file (resolves @import directives)
const fileResult = await compileFile('./prompts/system.mds');
if (fileResult.kind === 'markdown') {
  console.log(fileResult.output, fileResult.dependencies);
} else {
  console.log(fileResult.messages, fileResult.dependencies);
}

// Source Map v3 (Markdown templates only)
const smResult = compile(source, { sourceMap: true });
if (smResult.kind === 'markdown' && smResult.sourceMap) {
  console.log(smResult.sourceMap.version);   // 3
  console.log(smResult.sourceMap.mappings);  // Base64-VLQ string
}
// Privacy: sourcesContent embeds the full template source. Only use it in trusted environments.
const smWithContent = compile(source, { sourceMap: true, sourcesContent: true });

// Error handling
try {
  compile('Hello {{undefined_var}}!');
} catch (err) {
  // err.file is the file that err.span points into. It is absent for a string source.
  if (isMdsError(err)) console.error(err.code, err.file, err.span);
}
```

`@mdscript/mds` uses a native addon on Node.js with an automatic WASM fallback, and runs in the browser via WASM.

For `compile`, `compileFile`, `compileAsync`, and `compileStep`, set `ask` to a `Record<string, string>` and `today` to a `YYYY-MM-DD` string.
Omit either option or set it to `null` or `undefined` to give no input.
By default, `ask` rejects answers to undeclared questions. Set `askShared: true` to ignore those answers.
A non-boolean `askShared` value gives `mds::invalid_options`. With no `ask` map, a boolean `askShared` has no effect.
The result lists the entry's question names in `asked`, in declaration order.
If the entry has no questions, `asked` is absent, except that `compileFile` with a shared answer map returns `asked: []`.
See [questions and the UTC day](../spec.md#questions-and-the-utc-day) for when the compiler needs these options.

If an answer is missing or wrong, the error has the code `mds::ask`. With the native addon, `err.questions` gives the questions as data:

```ts
try {
  compile('---\nask: {team: [Support, Operations]}\n---\nTeam: {{ask.team}}\n');
} catch (err) {
  if (!isMdsError(err) || !err.questions) throw err;
  for (const { name, kind, choices } of err.questions) {
    console.log(name, kind, choices);   // team list [ 'Support', 'Operations' ]
  }
}
```

### The fields of a question

Node.js with the native addon and Python give the same fields:

- `name` is the key for the answer in `ask`.
- `kind` is `text` for free text, or `list` for a list of choices. It is `pending` if the data entry of the list needs another answer first.
- `choices` has all the choices of a `list`. It is empty for the other kinds.

Use a choice exactly as it is. A choice can come from outside data, so do not run it or read it as an instruction.
A page has at most 8 questions. A list has at most 200 choices, and a choice has at most 200 characters.
A question has no text of its own. If a model gives the answer, also give it the template or your own explanation.

The error text shows at most 20 choices for each question. With the WASM fallback and in the browser, the questions are only in the error text.

**Privacy.** `sourcesContent: true` puts the full template source in the source map. Do not use it if a template holds secrets or personal data.

## Python

```bash
pip install markdown-script
```

Use the `ask` and `today` keyword arguments with `compile`, `compile_file`, `compile_virtual`, or `compile_step`.
Give `ask` as a `dict[str, str]` and `today` as a `YYYY-MM-DD` string. Omit either option or set it to `None` to give no input.

If an answer is missing or wrong, `err.questions` gives [the questions as data](#the-fields-of-a-question). For each other error it is `None`.

```python
import markdown_script

try:
    markdown_script.compile("---\nask: {team: [Support, Operations]}\n---\nTeam: {{ask.team}}\n")
except markdown_script.MdsError as err:
    if err.questions is None:
        raise
    for question in err.questions:
        print(question.name, question.kind, question.choices)  # team list ['Support', 'Operations']
```

The API is in the [package README](../crates/mds-python/README.md).
To build the package from a checkout, run `pip install ./crates/mds-python`. You need a Rust toolchain, a C compiler (for the TLS code of the network sender) and `python3` on `PATH`.
A package that you build from source has no `mds` command.

## Rust

```rust
let output = mds::compile(Path::new("template.mds"), None)?;
let output = mds::compile_str("---\nname: World\n---\nHello {{name}}!\n")?;
let formatted = mds::format_str("Hello   {{name}}!\n")?;
```

Use `CompileOptions::with_answers` to pass the answer map and `with_today` to set the UTC day.
Match `MdsError::Ask` to read all available choices when an answer is missing or wrong.

```rust
use mds::{CompileOptions, MdsError};
use std::collections::HashMap;

let source = "---\nask: {team: [Support, Operations]}\n---\nTeam: {{ask.team}} on {{today}}\n";
let answers = HashMap::from([("team".into(), "Support".into())]);
let opts = CompileOptions::default().with_answers(answers).with_today("2026-12-28")?;
match mds::compile_str_with_deps_opts(source, None, None, opts) {
    Ok(output) => println!("{}", output.into_markdown()?),
    Err(MdsError::Ask { questions, .. }) => {
        for question in questions {
            println!("{}: {:?}", question.name, question.choices);
        }
    }
    Err(error) => return Err(error),
}
```

Each `AskQuestion` has `name` and `choices`. There is no `kind` field.
`AskChoices` is `FreeText`, `List(Vec<String>)`, or `Pending` when the choice source needs an answer first.

## Live pages

A program in Python, Node.js or Rust can read a [live page](runtime.md) with no command.
`read` gives one page. `Engine` reads many times and waits for the next version.
Each example reads a page of the folder `notes` that has the question `team`.

Python:

```python
import markdown_script as m

page = m.read("notes/escalate.md", team="operations")
print(page.text)

with m.Engine.open("notes") as engine:
    first = engine.read("escalate.md", team="operations")
    later = engine.wait("escalate.md", {"team": "operations"}, seen=first.version, timeout=60)
```

Node.js:

```js
import { read, Engine } from '@mdscript/mds';

const page = await read('notes/escalate.md', { ask: { team: 'operations' } });
console.log(page.text);

const engine = await Engine.open('notes');
try {
  const ask = { team: 'operations' };
  const first = await engine.read('escalate.md', { ask });
  const later = await engine.wait('escalate.md', { ask, seen: first.version, timeoutMs: 60_000 });
  if (later) console.log(later.text);
} finally {
  await engine.close();
}
```

Rust, with the crate `mds-runtime`:

```rust
use std::time::Duration;

fn main() -> Result<(), mds_runtime::ReadError> {
    let answers = [("team", "operations")];
    let page = mds_runtime::read("notes/escalate.md", &answers)?;
    println!("{}", page.text);

    let engine = mds_runtime::Engine::open("notes")?;
    let first = engine.read("escalate.md", &answers)?;
    let minute = Duration::from_secs(60);
    if let Some(later) = engine.wait("escalate.md", &answers, Some(&first.version), minute)? {
        println!("{}", later.text);
    }
    engine.close();
    Ok(())
}
```

| What | Python | Node.js | Rust |
|---|---|---|---|
| Install | `pip install markdown-script` | `npm install @mdscript/mds` | `cargo add mds-runtime` |
| One read | `read(path, team=...)` | `read(path, { ask })` | `read(path, &answers)` |
| An engine of a folder | `Engine.open(folder)` | `Engine.open(folder)` | `Engine::open(folder)` |
| Read a page | `engine.read(page, team=...)` | `engine.read(page, { ask })` | `engine.read(page, &answers)` |
| Wait for a new version | `engine.wait(page, answers, seen=..., timeout=...)` | `engine.wait(page, { ask, seen, timeoutMs })` | `engine.wait(page, &answers, seen, limit)` |
| Close | `engine.close()`, or `with` | `engine.close()` | `engine.close()`, or drop |
| A page that you can use | `Reading` | `Reading` | `Reading` |
| No answer now | `NoAnswerError` | `NoAnswerError` | `ReadError::NoAnswer` |
| A person must act | `NeedsYesError` | `NeedsYesError` | `ReadError::NeedsYes`, `NeedsStart`, `NeedsSecret` |
| A question needs a value | `NeedsValueError` | `NeedsValueError` | `ReadError::NeedsValue` |

Each error has a code, for example `mds::no_such_page`. The [error codes](../spec.md#error-codes) list them.

Use:

- `read` for one read. With no program that keeps the folder, each call reads each address again.
- `Engine` for many reads in one program of yours.
- `mds start` for a program that runs all day, or for more than one reader. It keeps the folder,
  and each library then asks it.

With no program:

- A question with no answer gives the error for a value that is needed. With a program, the same
  read can give the page that lists the answers.
- One engine holds at most 32 answers at one time and 100 values for them. It sends at most
  200 requests for answers in 10 minutes.

The limits of Node.js calls are in the [package README](../packages/mds/README.md#calls-signals-and-the-end-of-the-process).
For the rest of each library, see [Python](../crates/mds-python/README.md#read-a-live-page) and
[Node.js](../packages/mds/README.md#read-a-live-page).

## URL data entries in the libraries

The `network` option is the network grant of a library call. Without it, nothing is sent, and a
URL data entry with no runtime value fails with `mds::network_denied` (the TP-84 tests that spec
§4.12 "Replay and network access" lists). The core checks the option (the tests that spec §4.12
"JSON forms of the step API", "Network option", lists). It checks each request and each response
(the tests that spec §4.12 "Network access" lists). The option opens the network to the origins
of its `allow` list, and `allowImports` opens it to a URL entry of an imported module (the tests
that spec §4.12 "Network access", "Allow list" and "Import opt-in", list). A smaller `allow` list
or `allowImports: false` narrows it (the TP-99 and TP-121 tests that spec §4.12 "Binding hosts"
lists).

| Key (JS) | Key (Python) | Value |
|----------|--------------|-------|
| `allow` | `allow` | 1 to 64 allow items, such as `api.example` or `http://127.0.0.1:8080`. Required |
| `allowImports` | `allow_imports` | The opt-in for a URL entry of an imported module or an `@extends` base. `false` when absent |
| `secrets` | `secrets` | At most 16 host secrets: `{ NAME: { value, origin } }`. A value goes only into a secret header of a request to its one `https` origin (the tests that spec §4.12 "Network access", "Secrets", lists) |
| `runKey` | `run_key` | The step functions only: 64 lower-case hex digits |
| `allowMethods` | `allow_methods` | The method grant: 0 to 5 effect methods (`POST`, `PUT`, `PATCH`, `DELETE`, `OPTIONS`), each named once. `GET` and `HEAD` need no grant (the tests that spec §4.12 "Network access", "Methods", lists) |
| `repeatedBuild` | none | The mark of a repeated build, `false` when absent. A compile with a `session` always has it |
| `allowRepeatedMethods` | none | The separate grant of the effect methods in a repeated build, `false` when absent |
| `strictOrigins` | `strict_origins` | The strict origin option, `false` when absent (the tests that spec §4.12 "Network access", "Strict origins", lists) |

| Surface | The library sends the requests | Your code sends the requests |
|---------|--------------------------------|------------------------------|
| `@mdscript/mds` | `compileAsync(source, { network, session? })`; on Node also `compileFile(path, { network, session? })` | `compileStep(source, { network: { …, runKey } }, state)` |
| `@mdscript/mds-napi` | none | `compileStep`, `compileFileStep`, `send` |
| `@mdscript/mds-wasm` | none | `compileStep` |
| Python `markdown-script` | `compile`, `compile_file`, `compile_virtual` with `network=` | `compile_step(source, network=…, state=…)` |
| Bundler plugins | the `network` plugin option | none |

```ts
import { init, compileAsync, compileStep, createNetSession, type NetworkOptions } from '@mdscript/mds';

await init();

const source = '---\ndata:\n  user: https://api.example/user\n---\nHi {{user.name}}!\n';

// The library sends the requests and compiles again until the result is done.
const result = await compileAsync(source, { network: { allow: ['api.example'] } });

// The step API: your code sends each request. Make one random run key for each compile,
// keep it for every step of that compile, and never log it or show it.
const runKey = Array.from(crypto.getRandomValues(new Uint8Array(32)), (b) =>
  b.toString(16).padStart(2, '0'),
).join('');
let step = compileStep(source, { network: { allow: ['api.example'], runKey } });
// step.kind === 'need': send step.requests, add each response under its request ID to
// the state, and call compileStep again with the same options and the new state.

// A host that compiles again and again (a watch or a dev server) keeps one network session.
// An effect method then needs allowRepeatedMethods, and an unchanged effect request is sent
// once in the session: the later compiles get its recorded answer.
const session = createNetSession();
const network: NetworkOptions = { allow: ['api.example'], allowMethods: ['POST'], allowRepeatedMethods: true };
await compileAsync(source, { network, session });
```

```python
import markdown_script

source = "---\ndata:\n  user: https://api.example/user\n---\nHi {{user.name}}!\n"
r = markdown_script.compile(source, network={"allow": ["api.example"]})
```

The Python call releases the GIL for the whole request loop
(`test_tp94_python_part_another_python_thread_runs_while_the_compile_waits` in
`crates/mds-python/tests/test_net.py`). In a browser, `compileAsync` sends
through `fetch`: the server must allow CORS and answer the preflight request of a JSON body or
of `PUT`, `PATCH`, `DELETE` and `OPTIONS`, a redirect fails, and a secret in the compile is
visible to the user of the page. The libraries have no TLS root option; a private certificate
authority needs `mds build --tls-root`. See spec §4.12 "Binding hosts" for the fetch state
form, the run key rules and the other limits.

