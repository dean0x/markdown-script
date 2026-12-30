# Command line reference

A template is a Markdown file with places for values; MDS fills them in and writes the finished page.
The complete rules are in [spec §7](../spec.md#7-cli-interface). This page gives the commands, their options and their behavior.

- [Install the CLI](#install-the-cli)
- [Create a starter template](#create-a-starter-template)
- [Commands and options](#commands-and-options)
- [Failures and exit codes](#failures-and-exit-codes)
- [Outputs that MDS does not replace](#outputs-that-mds-does-not-replace)
- [Directory mode](#directory-mode)
- [Live preview with `mds watch`](#live-preview-with-mds-watch)
- [Formatting with `mds fmt`](#formatting-with-mds-fmt)
- [Static analysis with `mds lint`](#static-analysis-with-mds-lint)
- [Project root](#project-root)

Other pages: [data files, URLs and the response cache](data.md), [manifests, budgets, variants and diffs](release-checks.md), [libraries and bundlers](libraries.md).

## Install the CLI

### With npm

The npm package gives the `mds` command from version 0.14.0. You need Node.js 22.12 or later. You do not need Rust.

```bash
npm install -g @mdscript/mds
```

To run one command without this install, use `npx`:

```bash
npx @mdscript/mds build page.mds
```

The npm package has the program for these systems:

- macOS: x64 and arm64
- Linux: x64 and arm64, with glibc or musl
- Windows: x64

On a different system, use cargo.

The program comes in an optional package of npm. If you install with `--omit=optional`, or copy
`node_modules` from a different system, the command does not find the program. It then stops with
exit code 2 and tells you how to repair the install.

`@mdscript/mds-wasm` and the bundler plugins do not carry the program by themselves.

### With pip

The Python package gives the `mds` command from version 0.14.0. You need Python 3.11 or later. You do not need Rust or Node.js.

```bash
pip install markdown-script
```

The wheel of the Python package `markdown-script` gives the `mds` command. There are wheels for
the same systems as for npm. On a different system, pip builds the package from the source
package. The source package has no program, so use cargo for the command.

The Linux program is static, so its name lookup reads `/etc/hosts` and `/etc/resolv.conf`, not `nsswitch.conf`.

### With cargo

You need Rust 1.88 or later.

```bash
cargo install mds-cli
```

The crate `mds-cli` gives the `mds` command.

## Create a starter template

```bash
mds init
mds build hello.mds
mds build hello.mds -o -
```

`mds init` creates `hello.mds`. The first build writes `hello.md`. The second build writes to stdout.
To use a different name, give it: `mds init my-prompt.mds`.
`mds init` does not replace a file. Use `--force` to replace it.
See [spec §7.6](../spec.md#76-mds-init).

## Commands and options

```
mds build [FILE|DIR] [OPTIONS]  Compile an MDS template or directory to Markdown / JSON
mds diff FILE --variant OLD --variant NEW  Compare two compiled variants
mds diff FILE --rev OLD --rev NEW          Compare two compiled Git revisions
mds watch [FILE|DIR] [OPTIONS]  Watch and auto-recompile on save
mds check [FILE|DIR] [OPTIONS]  Validate without rendering (--pages inspects OKF collections)
mds fmt [FILE|DIR] [OPTIONS]    Reformat MDS file(s) in place (opinionated, safety-gated)
mds lint [FILE|DIR] [OPTIONS]   Static-analysis lint (15 rules; --fix, --format json)
mds init [FILENAME]             Create a starter MDS file
mds cache clear [--cache-dir <DIR>]  Remove recognized response cache entries
mds start [FOLDER] [--allow-net ORIGINS | --autostart]  Keep the pages of a live folder current
mds allow [FOLDER] [--remove]   Say yes to the network addresses of a live folder
mds secret set NAME --for ORIGIN  Set a secret for one https origin
mds secret list | remove NAME     Show or remove your secrets
mds stop [FOLDER]               Stop the program that keeps a live folder
mds status [FOLDER]             Show what a live folder does
mds read PAGE [--ask NAME=VALUE]  Print one live page
mds changes [PAGE|FOLDER]       Show what changed in the values of a live folder
mds mcp FOLDER                  Serve the live pages of a folder to an agent

Global options:
  -q, --quiet                 Suppress status and diagnostic output; errors always print; exit codes unaffected

Build and watch options (--vars, --set and --set-string also work with check, diff and lint):
  -o, --output <PATH>         Output file, or "-" for stdout (build and single-file watch only;
                              rejected in directory watch mode: use --out-dir instead)
  --out-dir <DIR>             Output directory (a file: <stem>.md or <stem>.json;
                              a directory: mirrors the source subtree)
  --vars <FILE>               JSON file with variable overrides (watch reloads it for each rebuild)
                              A key repeated at any depth warns with its path; the last value wins.
  --set KEY=VALUE             Set a single variable (repeatable); value coerced to number/bool/null/array when possible
                              Repeating a key warns; the last value wins.
  --set-string KEY=VALUE      Set a single variable as a string, bypassing type coercion (repeatable)
                              Repeating a key warns; the last value wins.

Runtime inputs:
  --ask <NAME>=<VALUE>        Supply one text answer. Repeat for each question (build, diff and watch).
  --today YYYY-MM-DD          Supply one UTC day (build and diff only).

Build-only options:
  --source-map                Write a Source Map v3 sidecar (<output-file>.map, e.g. -o out.md → out.md.map); output is
                              byte-identical to a no-flag build. Ignored for messages-mode
                              templates (no renderable output). See "Privacy" below.
  --inline                    Embed the source map as a sourceMappingURL data-URI comment
                              at the end of the output; no sidecar is written.
                              Requires --source-map.
  --no-source-map             Suppress source-map generation for this invocation, even when
                              build.source_map=true is set in mds.json.
  --embed-sources             Include original source text in the map's sourcesContent field.
                              Requires --source-map. See "Privacy" below. Do not use it if
                              templates contain secrets or PII.
  --manifest <PATH>           Write a build manifest to PATH, or read it with --locked.
  --locked                    Check the build against the manifest. See the lock rules below.
  --variant <NAME>            Build a named variant from mds.json. Repeat to select more than one.
  --all-variants              Build every variant. Use for variant manifests and lock checks.
  --tokens                    Report an approximate token count for each output on stderr.
  --allow-net <ORIGINS>       Send GET and HEAD requests to these origins only (comma-separated)
  --allow-net-imports         Let URL entries of imported modules send too. Requires --allow-net
  --secret NAME=env:VAR@ORIGIN  A host secret for a header, sent to ORIGIN only (repeatable).
                              Requires --allow-net
  --tls-root <FILE>           Extra PEM trust roots (repeatable). Requires --allow-net
  --allow-methods <METHODS>   Let the entry module send these effect methods: POST, PUT, PATCH,
                              DELETE, OPTIONS (comma-separated). Requires --allow-net
  --allow-repeated-methods    Let a directory or variant build send the methods of --allow-methods.
                              The run sends an unchanged effect request once. Requires --allow-methods
  --strict-origins            Refuse a request with a secret header or an effect method that
                              uses a runtime value or a value of another origin.
                              Requires --allow-net
  --cache                     Use the disk response cache. Off by default. Requires --allow-net
  --refresh                   Skip entries from earlier runs. Requires --cache. Conflicts with --offline
  --offline                   Use fresh entries and send no requests. Requires --cache. Conflicts with --refresh
  --cache-dir <DIR>           Use this folder for entries. Requires --cache

Watch-only options:
  --clear                     Clear terminal before the first line each rebuild prints
                              (only when stderr is a TTY)
  --debounce <MS>             Quiet period in milliseconds before a rebuild (default: 100).
                              Each file change restarts the window, so a save burst longer
                              than MS still coalesces into a single rebuild. The window is
                              capped at max(10 × MS, 1000) ms, so a file written to
                              continuously still rebuilds. 0 disables coalescing (every
                              event rebuilds). Values above 60000 are clamped. At any
                              value, a rebuild waits while a watched file is empty after
                              having had content (as during a truncate-then-write save)
                              until it is written, or for about 1000 ms, after which the
                              empty file is compiled; longer only while a debounce window
                              opened before then is still collecting events, by at most
                              that window's cap.
  --poll-interval <MS>        Liveness-probe interval in milliseconds (default: 1000).
                              0 disables self-heal (native events only). Clamped to ≥50ms.
                              The watcher self-heals after a watched dir/root is deleted and
                              recreated; --poll-interval controls how quickly it detects recovery.

Fmt options:
  --check                     Read-only: exit non-zero if any file would change; never writes
  --diff                      Read-only: print a unified diff of pending changes; never writes
                              (colorized only when stdout is a terminal). Combines with --check:
                              --diff controls what's printed, --check controls the exit code.

Lint options:
  --fix                       Apply the fixes that lint can make, in place
  --check                     With --fix: exit 1 if any file would change; never writes
  --diff                      With --fix: print a unified diff of pending changes; never writes
  --format <human|json>       human (default) goes to stderr, json goes to stdout

Check options:
  --pages                     Inspect page collections without reading data files or URLs

Diff options:
  --variant <NAME>            A variant from mds.json. Give it twice, in comparison order
  --rev <REV>                 A Git revision. Give it twice, in comparison order
  --from-cache <ORIGINS>      Read cached URL data for these origins; sends no requests
  --cache-dir <DIR>           Read from this cache folder instead of the per-user folder

Init options:
  --force                     Overwrite an existing file
```

**Privacy.** `--embed-sources` puts the full template text in the source map. Do not use it if a template holds secrets or personal data.
MDS comments (`@#`) do not reach the compiled Markdown or the message JSON. Embedded sources and diagnostic frames can show them. Do not put secrets in comments.

The output extension comes from the template: `.md` for Markdown templates, `.json` for templates with `@message` blocks.

If you give no file, `mds build`, `mds check`, `mds fmt`, `mds lint` and `mds watch` use the one `.mds` file of the current directory.
If there is no `.mds` file or more than one, the command stops with an error. See [spec §7.7](../spec.md#77-auto-detection).

Supply inputs for the template with `--ask` and `--today` as in the [decision example](../examples/README.md#a-decision-with-a-date-and-an-answer).
See [questions and the UTC day](../spec.md#questions-and-the-utc-day) for the input rules.
See [directory answers](../spec.md#72-mds-build) for how a folder build uses `--ask`.
If `watch` needs `today`, use `mds build` with `--today`. The watch process stays active.
For `--locked`, see the [manifest and lock rules](../spec.md#712-build-manifest).

## Failures and exit codes

```
  0   Success (or clean Ctrl+C in watch mode; or a clean `fmt --check` / `fmt --diff` preview)
  1   Template error (syntax, undefined variable, arity mismatch), or `fmt --check` found a
      file that would change. `mds secret`: it did not do the change
  2   I/O error (file not found, not an MDS file, a source that cannot be read, an output
      that cannot be written, an output directory that cannot be created, a stale `.map`
      sidecar or `.json` that cannot be read or removed, stdin that cannot be read or is not
      UTF-8), or invalid CLI argument (clap parse error)
  3   Resource limit exceeded (stdin over 10 MiB included; a directory run exits 3 when
      any of its files exceeds one)
  4   `mds build --locked` found a difference from the manifest
  5   An output of `mds build` is over `build.token_budget`
  6   `mds read`: the page has no answer now
  7   `mds read`: the page needs a yes of a person, a secret or a new start of its live folder
  8   `mds read`: the page needs a value for a question
  101 Internal compiler error: a panic, a bug in mds. It wins over every other code. A panic
      while one file of a directory run or a watch session compiles fails that file alone:
      the run goes on, and `mds watch` keeps watching; both exit 101 when they end
  130 `mds secret set`: Ctrl-C or a stop ended it at its prompt

When a run has more than one result, the higher rank wins: 101 > 3 > 2 > 1 > 8 > 7 > 6 > 4 > 5 > 0.
```

`mds lint` uses its own table: see [its exit codes](#lint-exit-codes).

A closed pipe never changes the exit code of `mds build`, `mds check`, `mds fmt`, `mds init` or
`mds lint`: `mds build page.mds -o - | head -n 1` exits 0 once `head` has read its line, and a
closed stderr does not stop a write. The failures listed under exit code 2 give exit code 2
unless a higher-ranked code applies. CLI write, delete and stdin failures report `mds::io`.

In directory mode, `mds check`, `mds fmt` and `mds lint` continue after an individual file error.
If a [directory build or watch read check](../spec.md#directory-build-and-watch-read-checks) fails,
the build or watch batch writes and removes nothing. If the checks pass, a build continues after
an individual compile or write error. A build with `--locked` uses a separate read-only path.
A directory run with only template errors exits 1. If `mds build`, `mds check`, `mds fmt` or
`mds lint` finds a resource limit error, exit 3 takes precedence over exit 2.

`mds lint` exits at least 2 for an I/O failure: a failed `--fix` rewrite, stdin that cannot be
read, and a stdout write that fails other than by a closed pipe. The stdout failure is reported
once, as `mds::io`, and lifts even a clean run. In directory mode each file whose
`--fix --diff` diff it lost counts under `with errors`, as `mds fmt --diff <dir>` counts it
failed. A failed `--fix` rewrite (of a file argument or of a file in a directory) and a stdin
read failure are `mds::io` too.

A source over 10 MiB (stdin, a file argument or a file in a directory) is `mds::resource_limit`,
exit 3, in every mode and format, except that `mds lint --fix --format json -` refuses stdin
before reading it; a directory still lints its other files. A `--vars` file over 10 MiB is
`mds::resource_limit`, exit 3, too. A file argument's `mds.json`, and in directory mode each
file's, loads before the file is read, so a malformed one is that file's `mds::io` error even
when the file is also unreadable or over the cap.

Under `--format json`, every exit except a usage error or a panic that ends the run prints
exactly one JSON document on stdout. For a failure that stops the run, such as a `--vars` file
that cannot load or a directory with nothing to lint, it is the error document.
`--fix --diff` prints its diffs before the document.

## Outputs that MDS does not replace

`mds build` and `mds watch` never write an output over an MDS module that a template can import
(a `.mds` file, or a `.md` file whose frontmatter declares `type: mds`), nor over a file the run
reads: the entry, a module it imports, a data file it reads, the `--vars` file or the `mds.json`
in force. An example is `mds build chat.mds --vars chat.json`, a messages template whose output is
`chat.json`. In directory mode, the `mds.json` nearest each source counts too, which `mds build
<source>` would hold in force. In directory mode, this input rule applies per source: its own
compile's entry, imported modules and data files. The `--vars` file and the `mds.json` files named
above count too.

MDS refuses such an output and leaves the file as it is. The error is `mds::io`, with
`cannot write <file>: refusing to replace an MDS module (an output that declares type: mds is a generated module, and is rebuilt from its source)`
or `… refusing to replace a file this run reads`. `mds build <file>` exits 2,
`mds build <dir>` goes on with the other files and exits 2, and `mds watch` reports it and
keeps watching. Any other file at the output path is written over.

An output whose own frontmatter declares `type: mds` (a template that generates a module) is a
module itself, so it rewrites its output on every build and rebuild, and replaces a module written
by hand at that path the same way; it is never written over a file the run reads either.
A generator can replace a module that another source of the same directory run imports.

## Directory mode

`mds build <dir>` and `mds check <dir>` compile every non-partial `.mds` file under the directory.

- Two exclusions are automatic: directories whose name starts with `.` (e.g. `.git`, `.github`, `.claude`, `.cursor`) and `node_modules` are skipped during traversal.
- `_`-prefixed files are partials: tracked as dependencies but never emitted to their own output.
- Output mirrors the source subtree (e.g. `src/a/b/foo.mds` → `dist/a/b/foo.md`).
- Symlinks are rejected.
- Checks continue after a file error. A build continues after individual compile or write errors only after the directory read checks pass.
- The summary is `N built, N failed` or `N passed, N failed`. Any file failure gives a non-zero exit.
- Under `--quiet`, the summary is suppressed on a fully-successful run but is always emitted when any file fails, so the non-zero exit is never unexplained.

**A directory with nothing to build.** Each case below exits 1, even under `--quiet`:

- Every `.mds` file is under a default-excluded directory. The command prints a diagnostic with the skip count. Without this rule, CI passes with no message for a prompt library stored under `.github/prompts/`, `.claude/` or `.cursor/rules/`.
- The directory has no `.mds` files. The command prints `no .mds files found in <dir>; nothing was built` (`…checked` for `check`).
- All `.mds` files are `_`-prefixed partials. The command prints `<n> .mds file(s) found in <dir> but all are _-prefixed partials; nothing was built` (`…checked`). `mds fmt` and `mds lint` are unaffected, since they format and lint partials.

`mds watch <dir>` is the exception: it starts on an empty tree and compiles files created later.

**When a file's kind changes.** `mds build <dir>` with `--out-dir` (or `build.output_dir`) removes the old `.json` only while it holds exactly the messages output mds writes, and never removes the old `.md`; anything else at that name is kept, with a warning. `mds watch <dir>` removes the output of a deleted source, and the old output of a file whose kind changed, only when that session wrote the file and it is unchanged; any other file is kept, with a notice.

**Directory read checks.** Before a directory build or watch batch writes output, MDS checks the static import graphs.
If one graph check fails, the build or batch writes and removes nothing, even in a project with no pages.
The same rule applies if an output conflicts with a page or index path, even an absent index path.
Choose a separate output directory if the source and output paths overlap.
MDS checks generated modules before it writes them. Other sources then read the new modules.
The [directory read checks](../spec.md#directory-build-and-watch-read-checks) add a second read and parse of each source graph.
A `--locked` build skips these checks and writes nothing.

`mds fmt <dir>` walks the directory tree and skips symlinks inside it. It rejects a symlink as the directory argument.
It formats `_`-prefixed **partials too**. If one file fails, it continues with the other files and reports a failure summary.

## Live preview with `mds watch`

Watch a single file and recompile whenever it (or any of its imports) changes:

| Command | Result |
|---|---|
| `mds watch system.mds` | Recompiles to `system.md` on every save |
| `mds watch system.mds -o -` | Streams the output to stdout |
| `mds watch system.mds --clear` | Clears the terminal before each rebuild |
| `mds watch system.mds --vars vars.json` | Uses variable overrides |

Watch an entire directory:

| Command | Result |
|---|---|
| `mds watch src/` | Compiles each `.mds` file next to its source |
| `mds watch src/ --out-dir dist` | Mirrors the source subtree under `dist/`: `src/a/b/foo.mds` → `dist/a/b/foo.md`, not `dist/foo.md` |

`mds watch src/` starts even when `src/` has no `.mds` files yet; files created later are
compiled as they appear (unlike `build`/`check`/`fmt`/`lint`, which exit non-zero on an empty
tree).

**Single-file mode** tracks transitive imports: editing any `@import`-ed file triggers a
recompile of the entry. **Directory mode** tracks a reverse-dependency graph: editing a
shared partial rebuilds **all transitive importers** automatically.

- `_`-prefixed files are **partials**: tracked in the dependency graph and their importers
  are rebuilt when edited, but the partial itself never emits its own `.md` output.
- **Data files**: a `.json`, `.yaml` or `.yml` file that a `data:` entry reads is a dependency
  too, in both modes. One edit of it rebuilds each source that reads it once. A data file never
  gets an output of its own.
- **Cross-root imports**: if a file imports a partial located outside the watched root
  (e.g. `../shared/_x.mds`), editing that external partial rebuilds its in-root importers.
  The external file is never compiled to its own output.
- **`.md` modules**: a `.md` file whose frontmatter says `type: mds`, which a source
  imports, is a dependency like a partial, below the directory or outside it. Editing it
  rebuilds its importers at once, under `--poll-interval 0` too, and it never gets an
  output of its own. If the module marker disappears, the importer must accept the file as an OKF page or report an error.
- **OKF pages**: In both modes, a change to an imported page or a new bundle index rebuilds the importer.
  A new page or subdirectory in a collection can also rebuild the importer.
  If a directory batch fails its read checks, watch keeps the outputs and retries on the next change.
  If a previously non-empty file reads empty in preflight, the whole batch waits.
- **Removals**: In directory mode, watch keeps an old output that another source reads, with one notice.
  Otherwise `mds watch` removes only an output it wrote in this session, and only while
  it still holds exactly what was written: when its source is deleted (directory mode), or
  when an edit changes the template's kind and the output moves to `<name>.json` or
  `<name>.md` (both modes; an explicit `-o` keeps its path). A hand-written `todo.json`
  beside `todo.mds`, or an output you edited, is kept, with
  `Kept <file>: not written by this session` or `Kept <file>: changed since it was written`.
  Each file is the output of the source it was last written for: beside their sources
  `a.b.mds` and `a.mds` both write `a.md`, and deleting one keeps the `a.md` written for
  the other, with `Kept <file>: not written by this source`.
  A partial has no output, so a `_p.md` beside a deleted `_p.mds` is left as it is, and
  nothing is printed for it.
  A save that unlinks the source and creates it again within one batch (some editors,
  `git checkout`, `git stash`) is an edit and removes nothing.
- **Change of kind**: when an edit changes the template's kind mid-session, the new kind's
  output is written only where nothing is, or over the file this session wrote there for
  that template while it is unchanged (both modes). A hand-written `chat.md` beside
  `chat.mds` is never overwritten: it is kept with `Kept <file>: not written by this
  session; not overwritten`, the old output stays as it was, and the next save tries
  again. The startup write, and `-o`, write over whatever is there but an MDS module or a
  file the session reads, as `mds build` does.
- **Truncating saves**: an editor that saves by truncating the file and then writing it
  leaves it empty for a moment. While a watched file (the entry, an import, the `--vars`
  file, any source of a watched directory) is empty after having content, rebuilds wait
  (in directory mode, the whole batch waits), at every `--debounce`: nothing is compiled
  or printed until the file is written, so no empty output is published in between. A
  file still empty one second after the watcher first saw it emptied is compiled as it
  is, however many events arrive meanwhile and under `--poll-interval 0` too; later only
  while a debounce window opened before that second ended is still collecting events, by
  at most the window's cap of max(10 × `--debounce`, 1000) ms. A rebuild
  that empties an output it had written with content prints
  `Wrote an empty output: <file>` (not under `--quiet`).
- **Lost events**: when the operating system says it lost events (an overflowed inotify
  queue, a macOS event stream that must rescan), a directory watch looks at once for what
  they would have said (a source created or removed, a watched file or the `--vars` file
  changed) and rebuilds with it, under `--poll-interval 0` too.

- Status lines and warnings go to stderr (pipe-safe). Compiled content only goes to stdout when `-o -`.
- `--quiet` suppresses status lines and the warnings of a compile. Compile errors and failure
  reports still print (`warning: could not remove …`, `warning: failed to watch …`,
  `warning: watch error …`), and the watcher keeps running.
- Ctrl+C, terminate and hang-up exit with code 0 and print `Stopped watching.` The exit code is
  101 when a compile panicked during the session: the watcher takes that as a failed compile and
  keeps watching. With `nohup`, the watcher goes on after a hang-up.
- With `-o -`, a reader that goes away ends the session: `mds watch page.mds -o - | head -n 1`
  prints `Stopped watching (stdout closed).` (not under `--quiet`) and exits 0 at the next write,
  unless that is the startup write and stderr has also failed for another reason than a closed
  pipe: the session was not watching yet, so it exits 2, as the other commands do.
  A stdout write that fails for another reason is reported as `mds::io` (once however many writes
  in a row it fails, and again if stdout fails anew after a write has landed), and watching
  continues; the next rebuild writes again, even when its output has not changed. A closed stderr
  does not stop the watcher, and once it is watching, no output failure changes its exit code.
- `--vars` file is reloaded from disk on every rebuild; edits to it trigger a recompile.

## Live pages

A template is a Markdown file with places for values, and MDS writes a finished page from it.
A live folder holds templates in `_templates/`, and `mds` keeps one page current for each.
In the examples, `notes` is the name of a folder. Its template `_templates/deploy.mds` has the
question `service`, with the choice `billing`.

```bash
mds start ./notes
```

This command runs in its window until you stop it. The page of `_templates/deploy.mds` is
`deploy.md`. For a folder with no template, the command offers one example page. It also writes
`LIVE.md`, which says how to make a page. In a Git repository, Git does not report the pages as
new files.

The command sees a change of a file in about 2 seconds or less, also when the system gives no
event for it.

Use these commands in another window:

```bash
mds status
mds status ./notes
mds read ./notes/deploy.md --ask service=billing
mds allow ./notes
mds stop ./notes
```

In a message or in a page, a command of `mds` can name your folder or your page. It has double
quotes where a shell needs them, so you can copy it into sh, zsh, PowerShell or cmd.exe. Some
names have no form that all of them read, for example a name with `$` or `%`. Then `mds` gives
the name in a sentence, with no ready command.

The yes:

- Before a template reads a network address, a person must say yes at a terminal. MDS stores
  this yes. The question shows the address (origin) and what each request sends.
- The one other way is `--allow-net`. It permits the addresses that you name for one run, asks
  nobody and stores nothing.
- A yes is also for the fixed text of each request: the address (the URL up to the first `?`),
  the query (after it), the headers and the body. When a template changes this text, the request
  needs a new yes, and nothing of the new request leaves before it. The reason: a program that
  can edit a template must not be able to send other text with an old yes.
- A yes also names which source each value comes from: a written list or the `from:` path and
  `each:` of each question, and the file of each `data:` entry that reads a local file and that
  the request names. Another source needs a new yes.
- A change of the text of the page, of `cache`, `accept` or `envelope`, or of spaces and
  comments in the frontmatter needs no new yes.
- A yes names each value that a request takes from a file, from the frontmatter or from a
  question. The content of these values can change with no new question.
- When a request needs a new yes, the question can say what changed:
  `was: https://old.example, now: https://new.example` for another origin, or for example
  `changed since your yes: the query`. It does not print the text, which can hold a key. Look
  at the template that the question names. It also names each request that you allowed before
  and that can get a value of the new answer.
- For all that a yes covers, also each secret by name, see
  [what a yes covers](runtime.md#what-a-yes-covers).
- A page that waits for a yes says so, and keeps its last good values with their time. A page
  that shows no old value, for example one that decides or has a question, says only that it
  waits. `mds read` gives exit code 7 and no text on standard output.
- The question needs a person at a terminal. No flag answers it.
- `--allow-net` names addresses, so it covers each fixed text of a request to them. A changed
  template can then also change which file an entry reads, among the files that the request read
  at the start, and the `from:` path and `each:` of a question. The run permits only what the
  templates read at its start. After a new template, a new entry or a new address, start it
  again. Until then, the page says that it waits for a new start, and `mds read` gives exit
  code 7.
- A live page follows a redirect only on the same address. Write the final address in the
  template.
- On Windows, wait 15 seconds before you make a new folder with the name of a live folder that
  you deleted, or the old yes stays.

The stop:

- Ctrl-C, terminate and a closed terminal or console window write the stop texts. Each page
  then says that it is not kept current. With `nohup`, the command goes on when the terminal
  closes.
- The command names each page that did not get the stop text and can still look current. It does
  not name a file of your own. If it saw that you moved or removed the folder, it says that in one
  sentence. If no page got the stop text, it says so.
- When you close a console window, Windows gives the command about 5 seconds. A page that the
  stop does not reach in this time keeps its end time or its day.
- A sign-out or a shutdown of Windows is not covered: the stop texts can be missing.
- A kill does not write them. Then the end time or the day on the page is the only safety.

### `mds start [FOLDER]`

Keeps the pages of the folder current. The default folder is `.`.

| Flag | Meaning |
|------|---------|
| `--allow-net <ORIGINS>` | Allow these addresses for this run only. Nothing is asked and nothing is stored. The form is that of `mds build --allow-net`. |
| `--autostart` | Start the folder by itself after you restart the computer. See [below](#start-by-itself-after-a-restart). |
| `-q`, `--quiet` | Hide the status lines. A page that is not good is still reported. |

The form of `--allow-net` is that of `mds build`, but the rule for a redirect is not: the build
follows a redirect between two named addresses, and a live page does not.

With no `--allow-net`, the command asks for each address that the stored yes does not cover.
If you say no, the folder starts, and each page that needs the address waits for it.
With no terminal and something to ask, the command starts nothing.

```bash
mds start ./notes --allow-net endoflife.date
```

Exit codes: `0` after a stop, or after a "no" to the example; `2` for a folder that another
program keeps, a question with no terminal, or a fault; `101` after a panic. A second Ctrl-C,
1 second or more after the first, ends the program at once with `1`, and pages can then lack the
stop text.

After its first pages, the command prints the command that turns on the start by itself. It does
not print it with `--quiet` or `--allow-net`.

#### Start by itself after a restart

```bash
mds start ./notes --autostart
```

The command asks for the same yes as `mds start`. Then your computer starts a program that keeps
the folder, and the command ends. No window is necessary. The program starts when you sign in to
the computer. Before that, it does not run. This is off for each folder until you turn it on.

- The command waits at most 30 seconds for the first pages. Then it says which pages are live, or
  why the folder does not start by itself.
- One program keeps all these folders. It never asks and it never stores a yes. A new address or
  a changed request waits for `mds allow`.
- The program is a copy of `mds` in the state folder of `mds`. An update or a removal of `mds`
  does not change it. After an update, run the command with `--autostart` again.
- For a folder that starts by itself already, the command switches the entry on again, also
  after `systemctl --user disable` or `launchctl disable`. If the entry is gone or old, the
  command makes it again.
- `mds stop` stops a folder and turns this off, also when no program runs. With the last folder,
  it removes the entry and the copy.
- `mds status` shows which folders start by themselves, if the entry is still there, and why the
  last start of one failed.
- If a window keeps the folder, stop that window first. `--autostart` does not go with
  `--allow-net`, which is for one run.

If the system refuses the start, the folders that started by themselves before stay in the list:

- After an update of `mds`, the command puts the earlier entry back. The earlier version keeps
  its folders again, and the command says so.
- If that fails too, the command names each folder that is stopped now. For each one, run
  `mds start <folder> --autostart` again.
- On macOS, the command can wait up to 25 seconds for the earlier program to end.

`mds` adds one entry for your account and no other thing to the system:

| System | Entry | If the program ends |
|--------|-------|---------------------|
| macOS | the agent `~/Library/LaunchAgents/io.github.dean0x.mdscript.autostart.plist` | The system starts it again after a short pause. |
| Linux | the systemd user unit `mds-autostart` | The system starts it again after 5 seconds. |
| Windows | the task `mds-autostart-<account name>` of the Task Scheduler | The system starts it again within about a minute. |

The command registers nothing and says why in these cases:

- Linux has no systemd user manager.
- Linux has systemd older than version 244. It refuses the unit, and the command says so.
- On macOS or Linux, another user or a group can write a folder above the copy. Linux permits
  your own group: your primary group, with your name and no other user, on a folder with no
  access list. mds reads the users and groups of this computer only, not those of a network
  directory.
- `HOME` (on Windows `LOCALAPPDATA`) is not the folder of your account.
- A path holds a character that the entry can not keep, for example `%` on Windows.
- An entry with this name is there, and this state folder did not write it. It stays.
- On Windows, the task is gone and its program still runs. Sign out of Windows, sign in again,
  then run the command again.

On Linux, the program ends when you sign out for the last time, and the pages then say that they
are not live. On a server that nobody signs in to, it does not start. `loginctl enable-linger`
changes both.

These are not tested: a sign-out, a restart of a real computer, a folder in Documents on macOS,
and a Windows account that is not an administrator.

Exit codes with `--autostart`: `0` when the folder starts by itself, also when it did before; `2`
when it does not, or when `mds` can not check the entry of a folder that it keeps already.

### `mds allow [FOLDER]`

Asks for each address that the stored yes does not cover.

| Flag | Meaning |
|------|---------|
| `--remove` | Take the yes away for the whole folder. It asks nothing and needs no terminal. |
| `-q`, `--quiet` | Hide the status lines. |

```bash
mds allow ./notes --remove
```

After `--remove`, `mds` sends no more requests for the folder.
Each page that reads a network address then waits for a yes, as above, in about 2 seconds.

A program that runs with `--allow-net` does not read the stored yes. `mds allow` then says that
the yes, or the removal, counts from the next start without `--allow-net`.

Exit codes: `0` when the yes is stored, or nothing is new, or the yes is removed; `1` for "no";
`2` with no terminal, or for a fault.

### `mds secret set | list | remove`

Keeps the secrets that your live pages can send. No folder and no program is necessary.
For the form in a template, the yes and the limits, see [use a secret](runtime.md#use-a-secret).

| Command | What it does |
|---------|--------------|
| `mds secret set <NAME> --for <ORIGIN>` | Sets a secret for one `https` origin. |
| `mds secret list` | Prints the name and the origin of each secret, never a value. |
| `mds secret remove <NAME>` | Removes the secret. |

| Flag | Meaning |
|------|---------|
| `--for <ORIGIN>` | For `set`, and required: the one origin that gets the value, with no path, query, user or password. |
| `-q`, `--quiet` | Hide the status line of `set` and `remove`. |

```bash
mds secret set KEY --for https://api.example
password-tool get key | mds secret set KEY --for https://api.example
```

- A name has letters, digits and `_`. It does not start with a digit, and it has at most 128 characters.
- At a terminal, `set` asks for the value and shows nothing. Else it reads standard input, and removes one line end.
- A value is visible ASCII characters with no space, at most 8 KiB.
- To replace a secret, `set` asks at a terminal. With no terminal, it changes nothing.
- An error about wrong arguments repeats none of the words that you typed.
- A user has at most 256 secrets.

Exit codes: `0` when it is done, also for a list with no secret; `1` when it did not do the change,
for example for a value that is not permitted, or a name that no secret has, and when
`mds secret list` can not use the file of the secrets; `2` for wrong
arguments, a wrong name or a wrong origin; `130` for Ctrl-C or a stop at the prompt. After a fault
of the disk with exit code `1`, the change can be there: `mds secret list` shows the names.

### `mds stop [FOLDER]`

Asks the program that keeps the folder to stop, and waits until it did. It also turns off the
[start by itself](#start-by-itself-after-a-restart) of the folder, also when no program runs, or
the folder or a folder above it is gone. For a folder that is gone, type its path as before, or
as `mds status` shows it. `-q`, `--quiet` hides the status line.

With the last folder that starts by itself, it also removes the entry and the copy of the
program. If the system refuses that, both stay and the command says why. Run `mds stop` again,
for any folder that is there, to try once more.

On Windows, the Task Scheduler can refuse to show the task. If `mds` can not check that the task
is there, it says so, and keeps the entry and the copy for the next `mds stop`.

When no program keeps the folder any more, it also brings the exclude file of Git up to date:
Git then reports each file again that is [not a live page now](runtime.md#make-a-live-page-ordinary-again).
If that fails, the command prints why, and the exit code stays.

Exit codes: `0` when the program stopped, or no program keeps the folder; `2` when it did not
stop in 30 seconds, is another version of `mds`, when the system refuses to remove the entry, or
for a fault.

### `mds status [FOLDER]`

With a folder, shows the program that keeps it, each page with its state, what is not written,
the edits that were kept, and the addresses of the stored yes. With no folder, shows one line for
each live folder that this computer knows. In both forms, it says if a folder starts by itself,
and why its last start failed. It only reads. `--quiet` hides nothing of it.

It does not name answer pages, because a name holds a value. The line of a list page says how
many of its answer pages have an error, and `mds read` of such a page shows the error. The line
of a page with questions names each question that no line of its template uses. For a
page with no answer because of a redirect to another address, it names that address.

For a folder that is in the list of the start by itself, it says one of these:

- It starts by itself after you restart the computer.
- It does not start by itself now, because the entry of the system is missing or off. The line
  names the command that repairs this.
- `mds` can not check the entry, with the reason.

On macOS and Linux, `mds status` reads files only. On macOS it does not see an agent that
`launchctl disable` switched off. On Windows it asks the Task Scheduler for the task.

Exit codes: `0` when the status was read, also if a page has an error or no program runs; `2`
when it could not be read, for example when the program of the folder gives no answer.

### `mds changes [PAGE or FOLDER]`

Prints how the values from addresses changed, the newest change first. The default is the folder `.`.
A `PAGE` is the page file or its template. It needs no program, makes nothing on disk and has no flags
of its own. See [see what changed](runtime.md#see-what-changed).

```bash
mds changes ./notes
mds changes ./notes/deploy.md
```

Exit codes: `0` also with no change, and for a folder that this computer does not know. A page with
no record gives `0` too, also when its name is wrong. `2` for a folder that is not there, a path in
no live folder, or a fault.

### `mds read <PAGE>`

Prints one live page. `PAGE` is the page file or its template. A program must keep the folder.
The text goes to standard output only with exit code 0, so `$(mds read ./notes/deploy.md)` never
holds a text that is not good. Each other text goes to standard error.

| Flag | Meaning |
|------|---------|
| `--ask <NAME=VALUE>` | Give a text answer (repeatable). If a name repeats, the last answer wins. |
| `-q`, `--quiet` | Hide the warning of a name that repeats. |

| Exit code | When |
|-----------|------|
| `0` | The page is on standard output. It is live, or it is old and says so. |
| `1` | The template has an error, which the command prints, or the live folder has no such page. |
| `2` | Wrong use (an answer in a wrong form, answers that are too large), a path in no live folder, or a fault of the state folder or of the output. |
| `6` | No answer now. Also: no program keeps the folder, the program stops or gives no answer, or too many readers wait. |
| `7` | The page needs a yes, a secret or a new start of its live folder. A person must run `mds allow` or `mds secret set` in a terminal, or start the folder again. A program must not do it for them. |
| `8` | The page needs a value. The message shows the title of the page and each question without a good answer, with its choices and the template lines that use it. Then it gives the command that answers. See [How a program or an agent reads a page](runtime.md#how-a-program-or-an-agent-reads-a-page). |
| `101` | Internal compiler error: a panic. |

### `mds mcp <FOLDER>`

Serves the live pages of one folder to a program that speaks the Model Context Protocol (MCP), on
standard input and output. It has no flags of its own. It starts no program, gives no yes and sets
no secret. For the two tools, the limits and how to add the server, see
[give the pages to an agent](runtime.md#give-the-pages-to-an-agent-mcp).

```bash
mds mcp ./notes
```

Exit codes: `0` when its input ends; `2` for a folder that is not there, or when it can not read its
input or write its output.

## Formatting with `mds fmt`

`mds fmt` checks the order and text of directive and comment lines after the permitted whitespace changes.
It also compares compiled output when available. If data is pending or a later compile step fails, it compares token structure.
The mark check cannot detect a comment that moves across ordinary prose. See the [rewrite checks](../spec.md#74-mds-fmt).

| Command | Result |
|---|---|
| `mds fmt template.mds` | Formats a file in place |
| `mds fmt .` | Formats every `.mds` file recursively (partials included) |
| `mds fmt --check template.mds` | Exits 1 if the file would change; never writes. Use it in CI |
| `mds fmt --diff template.mds` | Prints a unified diff of pending changes; never writes |
| `mds fmt --check --diff .` | Shows diffs for every file that would change; exits 1 if any would |

To format stdin, use `-`. The result goes to stdout, and the command creates no file:

```bash
printf '@if ready:   \nGo\n@end\n' | mds fmt -
```

A file argument can also be a `.md` file with `type: mds` in its frontmatter, as for `mds check`.
A directory run takes only `.mds` files.

What it normalizes:

- Removes CRs outside raw `@message` and `@define` content.
- Keeps directive and comment lines but trims their trailing whitespace. It also removes CRs from these lines inside raw bodies.
- Sets one final LF. An empty or whitespace-only source gives an empty file.

What it preserves:

- Trailing whitespace on body text, such as two spaces for a Markdown hard line break.
- Interior blank lines in the body, frontmatter and code fences.
- Raw `@message` and `@define` content byte for byte, except for the directive and comment lines above.

Directory mode formats every `.mds` file recursively, **including `_`-prefixed partials**,
continuing past per-file errors and printing a summary
(`N formatted, M unchanged, K failed`, or `N would reformat, M unchanged, K failed` under `--check`). A file
is only written (and its mtime touched) when its content actually changes. Status lines and
summaries go to stderr; `--diff` output and stdin filter-mode content go to stdout; `--quiet`
suppresses status but never errors. A directory with no `.mds` files exits 1 with
`no .mds files found in <dir>; nothing was formatted`, even under `--quiet`.
Reads a `fmt` section from `mds.json`
(`{"fmt": {"sort_frontmatter_keys": true}}`) for forward compatibility. The field doesn't drive
any formatting behavior yet; frontmatter key sorting is deferred to a future version.

## Static analysis with `mds lint`

Check templates for common errors and style problems with 15 rules:

| Command | Result |
|---|---|
| `mds lint template.mds` | Lints a single file |
| `mds lint .` | Lints all `.mds` files recursively (partials included) |
| `mds lint --fix template.mds` | Fixes fixable issues in place |
| `mds lint --format json .` | Gives machine-readable JSON output on stdout |
| `mds lint --quiet template.mds` | Suppresses output; exits 1 on warnings, 2 on errors |
| `mds lint --quiet .` | Directory lint: silent on clean or warn-only runs; the summary prints on errors or resource limits |

A file argument can also be a `.md` file with `type: mds` in its frontmatter, as for `mds check`.

Directory mode (`mds lint <dir>`) lints every `.mds` file recursively (partials included) and
prints one summary line to stderr after processing all files:
`N clean, N with warnings, N with errors, N resource-limited`.
A directory with no `.mds` files exits 2 (lint's usage-error code) with
`no .mds files found in <dir>; nothing was linted` on stderr (under `--format json`, the error
document on stdout instead), even under `--quiet`, and prints no summary.
Under `--quiet`, the summary is suppressed when the worst outcome is warnings or clean; it is
always printed when any file has errors or hits a resource limit, so the non-zero exit is never
unexplained in those cases. Two exits are deliberately left unexplained under `--quiet`, because
in both the signal is status output rather than an error: a warn-only run (`mds lint --quiet
<dir>`) exits 1 with no diagnostics or summary on stderr, and `mds lint --fix --check --quiet
<dir>` with pending fixes exits 1 with zero stderr bytes. One known limitation: the depth-limit
warning for directory trees deeper than 64 levels is emitted regardless of `--quiet`. The JSON
stdout envelope is unchanged in directory mode (no `"summary"` key added).

Rules (configure via `mds.json` `lint.rules`; severities differ per rule):

| Rule | Severity | Description |
|------|----------|-------------|
| `unused-variable` | warn | Frontmatter variable defined but never referenced in the body. Documented fields of [agent, command and skill files](../spec.md#agent-command-and-skill-files) are not reported. |
| `unused-import` | warn | `@import` that is never referenced (Tier B: report-only in practice, no `fix_removals` wired; a file with imports is never structural-standalone) |
| `unused-function` | warn | `@define` function that is never called (Tier B: auto-fixed only for standalone files) |
| `shadow-variable` | off/info | Inner-scope variable shadows an outer-scope variable (must be enabled via `mds.json`) |
| `empty-block` | warn | A block body has no content other than whitespace or comments. `--fix` keeps blocks whose removal would delete a comment. |
| `legacy-interpolation` | warn | Single-brace `{x}` syntax from MDS v0.x; migrates to `{{x}}` automatically (auto-fixable) |
| `literal-directive` | warn | Literal conditional lines and `@#` comment look-alikes (report-only). The `mds` fence label suppresses the rule in that fence. See the [rule catalog](../spec.md#8-lint-rule-catalog). |
| `insecure-data-origin` | warn | A request map of a URL data entry names an `http://` URL (report-only) |
| `literal-credential-header` | warn | A URL data entry sets a credential header such as `X-Auth-Token` to literal text; use the secret form (report-only) |
| `cross-origin-reference` | warn | A URL data entry with a secret header or an effect method uses a URL entry of another origin or a runtime value; the strict origin option refuses the same use (report-only) |
| `redundant-else` | warn | `@else` body is structurally identical to the `@if`/`@elseif` then-body |
| `unreachable-branch` | **error** | Branch condition is always-true or always-false (auto-fixable) |
| `duplicate-import` | **error** | Same file imported more than once (auto-fixable) |
| `duplicate-export` | **error** | Same export name defined more than once (auto-fixable) |
| `import-name-conflict` | warn | An import, a re-export or a `@define` replaces a name that an earlier one gave; import one file with `as` to keep both (report-only) |

### Lint exit codes

`0` = clean, `1` = warnings only, `2` = errors, analysis failure or I/O failure, `3` = resource limit, `101` = internal compiler error (a panic). With `--quiet`, diagnostics and status output are suppressed (the directory summary still prints when any file has errors or hits a resource limit); exit codes are unaffected. `info`-severity findings (e.g. `shadow-variable`) never raise the exit code regardless of `--quiet`.
JSON output shape: `{"files":[{"file":"…","diagnostics":[…]}],"truncated":false,"version":1}`.

## Project root

The compiler enforces import containment: every resolved import path must stay inside
the **project root**. The root is discovered by walking upward from the template's
directory until a `.git` or `.mdsroot` marker is found. In most repositories the
`.git` directory already serves as the marker.

**When imports are rejected with a containment error**, the likely cause is that the
inferred root is too narrow. This happens when your template sits in a subdirectory
that has its own marker closer to it than the repository's `.git`. To pin the root to
a specific directory, create a `.mdsroot` marker there:

```bash
touch .mdsroot
```

An empty file works. A common pattern is to place `.mdsroot` at the root of a prompt
library that lives inside a larger monorepo, so that templates can freely import from
any directory in the library.

The nearest-ancestor marker wins, regardless of which kind it is: placing `.mdsroot`
in a subdirectory narrows the boundary rather than widening it. If you need a wider
boundary, place `.mdsroot` higher up.
