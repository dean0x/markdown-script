# A live folder of team knowledge

A template is a Markdown file with places for values; MDS fills them in and writes the finished page.
A live page is a finished page that `mds` keeps current.
This folder holds three templates in [`_templates/`](_templates/). They read local files only, so they need no network.

| Template | What it shows |
|----------|---------------|
| [`on-call.mds`](_templates/on-call.mds) | Values from a local data file, [`rota.yaml`](_templates/rota.yaml) |
| [`deploy.mds`](_templates/deploy.mds) | A page that decides: the text follows the `freeze` value of [`release.yaml`](_templates/release.yaml) |
| [`escalate.mds`](_templates/escalate.mds) | A page with a question, `team`, and one answer file for each choice |

Run this command from the repository root:

```bash
mds start ./examples/knowledge
```

The window shows:

```text
3 pages are live:
  ./examples/knowledge/deploy.md
  ./examples/knowledge/escalate.md
  ./examples/knowledge/on-call.md
To make your own, read ./examples/knowledge/LIVE.md, or tell your agent to read it.
This window keeps them fresh. Ctrl-C stops it, and then the pages say so.
To start it by itself after you restart the computer: mds start ./examples/knowledge --autostart
```

Change a value in `rota.yaml` or `release.yaml`, then read a page again.
In another window, read a page or ask the question:

```bash
cat examples/knowledge/deploy.md
mds read ./examples/knowledge/escalate.md --ask team=support
mds stop ./examples/knowledge
```

The pages that `mds start` writes are not committed.
After a stop, each page says that it is not kept current.
See [live pages](../../docs/runtime.md).
