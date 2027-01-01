# Markdown Script: the evolution of Markdown

[![CI](https://github.com/dean0x/markdown-script/actions/workflows/ci.yml/badge.svg)](https://github.com/dean0x/markdown-script/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/mds-cli.svg)](https://crates.io/crates/mds-cli)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](https://github.com/dean0x/markdown-script/blob/main/LICENSE)

**Plain English just became a programming language.**

Your prompts run your agents and your product. They deserve better than copy and paste. Fix a rule once, and every agent that shares it is fixed. Misspell a variable, and the compiler tells you before your agents do. It still reads like Markdown, and now you can build on it like software.

**One edit, ten prompts updated.** That's [Devflow](https://github.com/dean0x/devflow/tree/main/src/assets), with 25 prompts built by Markdown Script. All 25 compile in **0.2 seconds**.

```bash
npm install -g @mdscript/mds
```

This gives you the `mds` command with Node.js 22.12+. You do not need Rust. The program is there for macOS (x64, arm64), Linux (x64, arm64, with glibc or musl) and Windows (x64).

With Python 3.11+, you can get the same command from pip:

```bash
pip install markdown-script
```

With [Rust](https://rustup.rs) 1.88+, you can also install it with cargo:

```bash
cargo install mds-cli
```

## Change one line here. Both agents change.

```
- Run the tests before you say you're done.
- Never push to main.
```

That's `_rules.mds`, the shared file. Two agents import it:

<table>
<tr><th>You write <code>reviewer.mds</code></th><th>You write <code>tester.mds</code></th></tr>
<tr><td>

```
---
name: reviewer
description: Finds bugs before a merge
---
@import "./_rules.mds" as rules

Review the change. Report the worst bug first.

@include rules
```

</td><td>

```
---
name: tester
description: Writes missing tests
---
@import "./_rules.mds" as rules

Find the untested paths. Write a test for each one.

@include rules
```

</td></tr>
<tr><th>Claude Code gets <code>reviewer.md</code></th><th>Claude Code gets <code>tester.md</code></th></tr>
<tr><td>

```
---
name: reviewer
description: Finds bugs before a merge
---

Review the change. Report the worst bug first.

- Run the tests before you say you're done.
- Never push to main.
```

</td><td>

```
---
name: tester
description: Writes missing tests
---

Find the untested paths. Write a test for each one.

- Run the tests before you say you're done.
- Never push to main.
```

</td></tr>
</table>

Claude Code reads an agent as one finished file. Markdown Script (MDS) builds that file from shared parts, so your agents can share a rule that the rest of the session never sees.

Save the three files above in `agents/`, and build your first two agents:

```console
$ mds build agents --out-dir .claude/agents
Compiled to .claude/agents/reviewer.md
Compiled to .claude/agents/tester.md
2 built, 0 failed
```

Open Claude Code and type: `Use the reviewer agent to look at my last commit.` Your shared rules are already in its prompt.

## A real language that still reads like Markdown

| You need | You write |
|---|---|
| A value you set once | `{{language}}` |
| A prompt block with parameters | `@define code_reviewer(language):` |
| A section only for one model | `@if model == "claude-sonnet":` |
| One line for each tool | `@for tool in tools:` |
| A base agent that others specialize | `@extends "./base-agent.mds"` |
| Fresh values in every build, from JSON, YAML or an API you allow | `data:` then `team: ./team.json` in the frontmatter |

Import from the ready-made [prompt library](https://github.com/dean0x/markdown-script/tree/main/examples/prompt-library), or start from the [base agent](https://github.com/dean0x/markdown-script/tree/main/examples/inheritance). See it all in the [language reference](https://github.com/dean0x/markdown-script/blob/main/spec.md).

## Broken prompts never ship

One misspelled variable, and the build fails before a model ever sees it:

```console
$ mds check agents/reviewer.mds
mds::undefined_var

  × undefined variable 'langauge'
   ╭─[agents/reviewer.mds:7:13]
 6 │
 7 │ Review this {{langauge}} change. Report the worst bug first.
   ·             ────┬───
   ·                 ╰── not defined
 8 │
   ╰────
  help: define 'langauge' in frontmatter or imports
```

MDS also catches a wrong argument count, a wrong type and a circular import.

## See what a change does to the prompt

Put `{ "build": { "output_dir": ".claude/agents", "manifest": { "path": "ship.json" } } }` in an `mds.json` in your project root, and each build knows where your agents go:

| Command | What you get |
|---|---|
| `mds watch agents` | A rebuild on every save, for each prompt that imports the file you changed |
| `mds diff agents/reviewer.mds --rev HEAD~1 --rev HEAD` | The exact lines your last commit changed in the finished prompt, shared rules included (Git 2.45+) |
| `mds build agents --tokens` | A token estimate for each prompt. Set a budget, and a prompt over it fails the build |
| `mds build agents --locked` | No prompt changes by surprise: CI stops when a prompt differs from your last recorded build |

## Import a prompt like any other module

`import reviewer from './prompts/reviewer.mds'` gives your app the compiled prompt. Plugins for [Vite](https://github.com/dean0x/markdown-script/blob/main/packages/vite-plugin/README.md), [Rollup](https://github.com/dean0x/markdown-script/blob/main/packages/rollup-plugin/README.md), [webpack](https://github.com/dean0x/markdown-script/blob/main/packages/webpack-loader/README.md) and [Rspack](https://github.com/dean0x/markdown-script/blob/main/packages/rspack-loader/README.md) compile it for you, with TypeScript types. Add `@message system:` and `@message user:` blocks, and your app gets a [list of chat messages](https://github.com/dean0x/markdown-script/blob/main/examples/ai-agent/chat-messages.mds), ready to send.

Get the compiler with `npm install @mdscript/mds` (Node.js 22.12+ and the browser) or `pip install markdown-script` (Python 3.11+).

## Keep a page current

A live page is a Markdown file that `mds` keeps current. Your agents read it as each other file. Run this in the folder of your project, where `notes` is a folder with your pages:

```bash
npx @mdscript/mds start ./notes
```

In a folder with no template, `mds` offers an example page with the Node.js versions that get security fixes. It asks before it reads the network. Then `notes/node.md` stays current while the command runs. A current page says until when it is good, or on which day it was confirmed. So a reader can see an old page, also after a crash. A page with no answer says so. See [live pages](https://github.com/dean0x/markdown-script/blob/main/docs/runtime.md).

An agent can also read the pages through [`mds mcp`](https://github.com/dean0x/markdown-script/blob/main/docs/runtime.md#give-the-pages-to-an-agent-mcp).
A Python, Node.js or Rust program can read them [with `read`](https://github.com/dean0x/markdown-script/blob/main/docs/libraries.md#live-pages).

## Go deeper

[Language](https://github.com/dean0x/markdown-script/blob/main/spec.md) · [Commands](https://github.com/dean0x/markdown-script/blob/main/docs/cli-reference.md) · [Live pages](https://github.com/dean0x/markdown-script/blob/main/docs/runtime.md) · [Budgets, diffs and locks](https://github.com/dean0x/markdown-script/blob/main/docs/release-checks.md) · [Data and network access](https://github.com/dean0x/markdown-script/blob/main/docs/data.md) · [Libraries and bundlers](https://github.com/dean0x/markdown-script/blob/main/docs/libraries.md) · [Examples](https://github.com/dean0x/markdown-script/blob/main/examples/README.md) · [Security](https://github.com/dean0x/markdown-script/blob/main/SECURITY.md) · [Contributing](https://github.com/dean0x/markdown-script/blob/main/CONTRIBUTING.md) · [Changelog](https://github.com/dean0x/markdown-script/blob/main/CHANGELOG.md)

Built by [Dean Sharon](https://github.com/dean0x). It builds the prompts behind [Devflow](https://github.com/dean0x/devflow), the meta harness for Claude Code. Works great with [Skim](https://github.com/dean0x/skim), the context optimizer for coding agents.
