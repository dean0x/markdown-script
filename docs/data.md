# Data files, knowledge pages and the response cache

A template is a Markdown file with places for values; MDS fills them in and writes the finished page.
A template can read values from files, URLs, and knowledge pages. See the [data rules](../spec.md#412-data-sources-data).

- [Local data files](#local-data-files)
- [Flag a change in a value](#flag-a-change-in-a-value)
- [Read a JSON answer](#read-a-json-answer)
- [OKF knowledge pages](#okf-knowledge-pages)
- [Cache HTTP responses with `mds build`](#cache-http-responses-with-mds-build)

The network options of the CLI are in the [command line reference](cli-reference.md#commands-and-options). The network option of the libraries is in [URL data entries in the libraries](libraries.md#url-data-entries-in-the-libraries).

## Local data files

The frontmatter key `data:` binds the content of a local `.json`, `.yaml` or `.yml` file to a
name:

```mds
---
data:
  team: ./team.json
---
@for member in team.members:
- {{member.name}}
@end
```

Each path starts with `./` or `../` and stays inside the [project root](cli-reference.md#project-root). A runtime
variable with the same name (`--set team=...`, `--vars`) replaces the entry, and then MDS reads
no file. `mds check`, `mds lint` and `mds fmt` read no data file. A URL entry sends a `GET` or
`HEAD` request only with a network grant, to the listed origins only: `mds build --allow-net
<origins>`, or the `network` option of a library or a bundler plugin ([URL data entries in the
libraries](libraries.md#url-data-entries-in-the-libraries)). Elsewhere, give it a runtime value. A request
map can also use `POST`, `PUT`, `PATCH`, `DELETE` or `OPTIONS`, with a JSON or text `body`. Each
of these effect methods also needs the method grant (`--allow-methods`, `allowMethods`). An
effect request waits for the other requests of the compile, follows no redirect and is sent
once. It is allowed in the entry module only. A build that compiles again (a directory build, a
bundler dev or watch build) also needs `--allow-repeated-methods` or `allowRepeatedMethods`. See
[spec §4.12](../spec.md#412-data-sources-data) for the forms, the conversion rules, the network
rules and the limits.

## Flag a change in a value

Use [`rests_on(sentence, who, name, was, now)`](../examples/decisions/_rests-on.mds) when a sentence depends on a value.
If the value changes, the component marks the sentence for review. `rests_on` is an ordinary component, not a builtin.
The [decision example](../examples/README.md#a-decision-with-a-date-and-an-answer) shows one value that changes and one that stays the same.

## Read a JSON answer

A JSON answer can hold a list of objects. Parse the answer, then use a loop and a condition to select items.

```bash
mds build - -o - --ask 'queue={"items":[{"show":true,"name":"Check results\n# Review"},{"show":false,"name":"Archive"}]}' <<'MDS'
---
ask: {queue: text}
---
@define show(queue):
@for item in queue.items:
@if item.show:
- {{ item.name }}
@end
@end
@end
{{ show(parse_json(ask.queue)) }}
MDS
```

Output:

```markdown
- Check results # Review
```

The items keep their fields up to the point where MDS prints each name. See the [safe line](../spec.md#the-safe-line).

## OKF knowledge pages

Use an [Open Knowledge Format page](../spec.md#okf-page-imports) as prompt input.
For example, put this text in `knowledge/approval.md`:

```markdown
---
type: Rule
title: Approval policy
---
Ask for approval before you publish.
```

Import the page from a template:

```mds
@import "./knowledge/approval.md" as rule

## {{rule.meta.title}}

{{trim(rule.body)}}
```

MDS inserts the body as literal text. It does not run directives from the page.
A page alias also gives `id`, `path`, `type`, `status`, `tags` and `meta`.
Use `mds check` to check the import. Use `mds build` to produce the prompt.

To use more than one page, declare a [collection](../spec.md#okf-page-collections):

```mds
---
data:
  rules:
    pages: ./knowledge
    root: ./knowledge
---
@for rule in rules:
- {{rule.id}}: {{rule.meta.title}}
@end
```

Save this template beside `knowledge/`. The list sorts by ID. The `root` sets where each ID starts.
If an index template collects its own directory, set `root` so the build can write `index.md`.
Use `mds check --pages` to inspect collections. Plain `mds check` does not open collection directories.
Use `mds watch` to update the prompt when collection pages change or appear.
Keep page outputs outside the directories they collect. For example, use `mds build . --out-dir dist`.

For `@mdscript/mds` file compiles, collections require the native backend.
The raw WASM binding can use a virtual collection from `options.modules`.
On wasm32, custom Rust filesystem backends must list names in byte order. Native walks sort the list.
See the [filesystem contract](../spec.md#okf-page-collections).

## Cache HTTP responses with `mds build`

Set `cache: 1h` on an eligible `GET` or `HEAD` request map to use a response for up to
one hour. There is no default lifetime. Use `forever` for no age limit, or `off` to
skip the cache. Omit the field on effect methods such as `POST`.

```bash
mds build page.mds --allow-net api.example --cache
mds build page.mds --allow-net api.example --cache --offline
mds cache clear
```

The first build can store a response after the compile succeeds. The offline build sends
nothing and exits 2 if a required request has no fresh entry. The same origin grants apply
in both builds.
Use `--refresh` instead of `--offline` to skip entries from earlier runs. `mds build` fills the
response cache, and [`mds diff --from-cache`](release-checks.md#build-and-compare-named-variants) can read it. `mds watch`, `mds check`, `mds lint` and `mds fmt` do not accept
cache flags.

`mds cache clear` removes recognized entries and temporary cache files from the per-user
folder. If the build uses `--cache-dir <DIR>`, pass that same flag to `mds cache clear`.
The command reports counts on stderr and keeps other files. See the
[response cache rules](../spec.md#response-cache).
