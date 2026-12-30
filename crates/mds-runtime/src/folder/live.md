# This folder has live pages

A live page is a Markdown file that `mds` keeps current. Read it as each other file.
The last line of a live page names its template. Do not edit a live page: `mds` writes it again.

A line near the top says until when it is good, on which day it was confirmed, or why it holds
no current answer. If a page says to read it again, or not to use it, do that.

## Start mds

    npx @mdscript/mds start ./notes

Live pages are not in Git. In a clone with no program, install Node.js 22.12 or later and run
the line above, or run `cargo install mds-cli` and then `mds start ./notes`.

Before a page sends data to a network address, `mds` asks.
A person gives the yes, not you. Do not answer that question for a person.

## Make a page

Put a template in `_templates/`. `_templates/node.mds` gives the page `node.md`.
A page name has letters, digits, spaces, `.`, `_` and `-`.

Example, the whole file `_templates/node.mds`:

```mds
---
data:
  n:
    url: https://endoflife.date/api/v1/products/nodejs
    cache: 1h
---
# Node.js

@for r in n.result.releases:
@if r.isLts && !r.isEol:
- Node {{r.name}}: newest version {{r.latest.name}}, security fixes until {{r.eolFrom}}
@end
@end
```

## Parts of a template

- `cache: 1h` in a `data:` entry: a value is good for one hour, and `mds` gets it again in time.
- `ask:` in the header: the page needs an answer. With one question and a list of choices, each
  choice has a page if it has only `a-z`, `0-9`, `_` and `-`, and starts with a letter or a digit.
  A device name of Windows, such as `con`, gets no page.
  Write one sentence in the body that uses each question, such as
  `The team of this page is {{ask.team}}.` A reader sees that sentence when it must answer.
- `@if condition:` to `@end`: the text shows only when the condition is true.

## Make an ordinary page live

Run these two commands in this folder:

    mv team.md _templates/team.mds
    git rm --cached team.md
