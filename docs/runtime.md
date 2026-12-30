# Live pages

A template is a Markdown file with places for values; MDS fills them in and writes the finished page.
A live page is a finished page that `mds` keeps current.
You read it as each other Markdown file: with `cat`, a search tool, an editor or an agent.

This page shows how to work with live pages.
For all options and exit codes, see [live pages in the CLI reference](cli-reference.md#live-pages).

## The first minute

In the examples, `notes` is the name of a folder with your own Markdown pages.
The folder must exist. You need Node.js 22.12 or later.

```bash
npx @mdscript/mds start ./notes
```

The folder has no live page yet, so `mds` offers one example page and asks one question:

```text
notes has 2 Markdown pages and no live page. Your pages stay as they are.
I can add one example: ./notes/node.md, the Node.js versions that get security fixes now.
It reads https://endoflife.date. The request sends only this address. No text of this folder leaves.
Add the page and allow this address for this folder? [y/N] y
1 page is live: ./notes/node.md. To make your own, read ./notes/LIVE.md, or tell your agent to read it.
This window keeps it fresh. Ctrl-C stops it, and then the page says so.
To start it by itself after you restart the computer: mds start ./notes --autostart
```

The command stays in its window until you stop it.
In another window, read the page:

```console
$ cat ./notes/node.md
# Node.js

Valid until 2026-12-29T21:09:35Z. If it is later now, or you can not get the time (date -u), do not act on this page. Read it again; if it is still too old, tell a person that the MDS engine does not run.

- Node 26: newest version 26.15.1, security fixes until 2029-04-30
- Node 24: newest version 24.24.0, security fixes until 2028-04-30
- Node 22: newest version 22.24.0, security fixes until 2027-04-30

<!-- live page, made by mds start from _templates/node.mds -->
```

The first line of text says until when the page is good.
The last line names the template of the page.

The rest of this page writes `mds`.
With `npx`, write `npx @mdscript/mds` in its place, or install the command: `npm install -g @mdscript/mds`.

## Make your own page

Templates are in `_templates/`. `mds` also wrote `LIVE.md`, which tells an agent how to make a page.
The template `_templates/oncall.mds` gives the page `oncall.md`.
Put this data file in `notes/_templates/rota.json`:

```json
{ "name": "Ana", "phone": "ext. 204" }
```

Put this template in `notes/_templates/oncall.mds`:

```mds
---
data:
  rota: ./rota.json
---
# On call

This week: {{rota.name}}, {{rota.phone}}
```

In a few seconds, the page is there. You do not start the command again.

```console
$ cat ./notes/oncall.md
# On call

Confirmed on 2026-12-29 (UTC). If that is not today or yesterday, the MDS engine does not run and this page can be old. LIVE.md says how a person starts it.

This week: Ana, ext. 204

<!-- live page, made by mds start from _templates/oncall.mds -->
```

A change of `rota.json` or of the template changes the page in about 2 seconds or less.
A template can also read a network address. Then a person must say [yes](#the-yes), or you permit the address for one run.
See [data sources](../spec.md#412-data-sources-data) for `data:` entries.

A page name has letters, digits, spaces, `.`, `_` and `-`.
A file in `_templates/` whose name starts with `_` is a part for imports, not a page.

Do not edit a live page: change its template.
On macOS and Linux, a live page is a read-only file that only your account can read.
On macOS, `mds` does not read access lists. One that the page inherits from a folder above can give another user a right.
If an editor replaces the page, `mds` keeps your text in its state folder and writes the page again.
`mds status ./notes` shows where the kept text is.

## Make an ordinary page live

Move the page into `_templates/` with the ending `.mds`.
If the folder is in a Git repository that tracks the page, also remove the page from Git.
In the folder `notes`, run these commands:

```console
$ mv team.md _templates/team.mds
$ git rm --cached team.md
rm 'team.md'
```

Then add values to the template:

```mds
---
data:
  rota: ./rota.json
---
# Team

We meet on Monday. On call this week: {{rota.name}}.
```

`mds` writes `team.md` again:

```console
$ cat team.md
# Team

Confirmed on 2026-12-29 (UTC). If that is not today or yesterday, the MDS engine does not run and this page can be old. LIVE.md says how a person starts it.

We meet on Monday. On call this week: Ana.

<!-- live page, made by mds start from _templates/team.mds -->
```

The text of a template is MDS. Look for `{{` and for lines that start with `@` in the old text.
`mds` never replaces a file that it did not write. If Git still tracks the file, the page is not written, and `mds status` says why.

When you remove a template, `mds` removes its page.
It removes only a page with the text that it wrote, or with the last line of a live page.
It keeps a copy of an edit first. Each other file at that name stays, and Git reports it again.

## Make a live page ordinary again

Move the template over the page. The page then holds the text of the template.
`{{` values, lines that start with `@` and the header are now plain text, and nothing fills them.
Write the words that you want in their place.

In the folder `notes`, run this command. The page is read-only, so `mv` needs `-f`.

```console
$ mv -f _templates/team.mds team.md
```

If a program keeps the folder, that is all. It leaves your file, and Git reports it in a few seconds.

If no program keeps the folder, and the folder is in a Git repository, also run this command:

```console
$ mds stop .
No program keeps notes.
```

Until you run it, Git still ignores `team.md`, and `git add .` skips it with no message.

## A page that asks a question

A template can ask a question with `ask:`. Put this template in `notes/_templates/escalate.mds`:

```mds
---
ask:
  team: [support, operations]
data:
  rota: ./rota.json
---
# Escalation for {{ask.team}}

@if ask.team == "support":
Call {{rota.name}} on {{rota.phone}}.
@else:
Open an incident, then call {{rota.name}} on {{rota.phone}}.
@end
```

A page with one question and a list of choices has one file for each answer.
The page itself is the list of the answers:

```console
$ cat ./notes/escalate.md
# escalate: one answer for each team

Valid until 2026-12-29T20:19:43Z. If it is later now, or you can not get the time (date -u), do not act on this page. Read it again; if it is still too old, tell a person that the MDS engine does not run.

- [support](escalate/team-support.md): Call Ana on ext. 204.
- [operations](escalate/team-operations.md): Open an incident, then call Ana on ext. 204.

<!-- live page, made by mds start from _templates/escalate.mds -->
```

A choice has its own file only if it has 1 to 64 of `a-z`, `0-9`, `_` and `-`, and starts with a letter or a digit.
A choice that is a device name of Windows, such as `con`, `aux`, `nul` or `com1`, has no file of its own.
A folder that is at its [limit of pages](#limits) gets no more answer files.
For each such choice, the list says that there is no file, and `mds read` still gives the answer.

A page with two questions or a free text question has one file with no answer.
For example, put this template in `notes/_templates/note.mds`:

```mds
---
ask:
  ticket: text
  team: [support, operations]
---
# Ticket note

Ticket {{ask.ticket}} goes to the {{ask.team}} team.

@if ask.team == "operations":
Open an incident for it.
@end
```

The file of this page names the questions and the command that reads one answer:

```console
$ cat ./notes/note.md
This page has the questions `ticket` and `team`. This file holds no answer. Run this command to read one answer: `mds read note.md --ask ticket=VALUE --ask team=VALUE`

<!-- live page, made by mds start from _templates/note.mds -->
```

See [questions](../spec.md#questions-and-the-utc-day) for the forms of a question.

## How a program or an agent reads a page

A program or an agent can read the file, for example with `cat`. It needs no setting.
The line near the top tells it when not to use the page.

`mds read` also prints one page. It can answer a question, and its exit code tells the state:

```console
$ mds read ./notes/escalate.md --ask team=operations
# Escalation for operations

Valid until 2026-12-29T20:19:43Z. If it is later now, or you can not get the time (date -u), do not act on this page. Read it again; if it is still too old, tell a person that the MDS engine does not run.

Open an incident, then call Ana on ext. 204.

<!-- live page, made by mds start from _templates/escalate.mds -->
$ mds read ./notes/note.md
./notes/note.md: "Ticket note" needs a value for a question.
  ask `ticket`: free text
    line 8: Ticket {{ask.ticket}} goes to the {{ask.team}} team.
  ask `team`: support | operations
    line 8: Ticket {{ask.ticket}} goes to the {{ask.team}} team.
    line 10: @if ask.team == "operations":
    line 11: Open an incident for it.
To answer, put a value in the place of each VALUE:
  mds read ./notes/note.md --ask ticket=VALUE --ask team=VALUE
```

- `0`: the page is on standard output. It is current, or it is old and says so.
- `6`: there is no answer now, for example because no program keeps the folder.
- `7`: the page needs a yes, a [secret](#use-a-secret) or a new start of its live folder. A person must do that. A program must not do it for them.
- `8`: the page needs a value. The message shows the questions and the command that answers them.

With code `8`, the message gives what a person or a model needs to answer:

- The title of the page: its first heading, else its name.
- Each question without a good answer, with all its choices.
- The lines of the template that use the question, with their line numbers.

The lines are the source text of the template. No value and no answer is in them.
A condition shows its line and the first line of text below it.
A use in a `data:` entry shows only the name of the entry.
Each question shows at most 5 uses, of at most 200 characters each, then the number of the others.
In the body, write one sentence that uses each question.
If no line uses a question, `mds read` and `mds status` say so.

With each code but `0`, standard output is empty. The other codes are in the [CLI reference](cli-reference.md#mds-read-page).

A Python, Node.js or Rust program can read a page with no command, also when no program keeps the folder.
It gets an error for each state that has code `6`, `7` or `8`.
See [live pages in the libraries](libraries.md#live-pages).

While a program keeps a folder, it has an address on `127.0.0.1` with a random port and a random path.
`mds read` and `mds status` use this address. You do not need it.
The port and the path are in a private file of the state folder, and they stay the same after a restart.

## See what changed

`mds changes` shows how the values from addresses changed, the newest change first.
It needs no program, and it makes nothing:

```console
$ mds changes ./notes
2026-12-30T12:34:10Z ./notes/oncall.md: roster from https://api.example
  primary: "Ana" -> "Ben"
```

Give a folder, or one page. With no argument it takes the folder where you are.
It shows only values from addresses. Git shows the changes of your templates and other local files.

The program that keeps the folder records a change when a new value changed the text of a page.
A change shows at most 5 changed fields, each side at most 80 characters, then the number of the others.
A value that a secret opened, or that its server marks `no-store`, shows only that it changed.
After a new start, the first change of a value that is in no file is not recorded.
A page with answers that is made only when a program asks for it has no record.
`mds changes` shows at most 20 changes of each value, and none that is older than 30 days.
`mds` drops an older change from the disk when the folder starts, and when it writes the record of
that page again. So a quiet page or a stopped folder can keep one longer.

## Give the pages to an agent (MCP)

`mds mcp` serves the live pages of one folder to a program that speaks the Model Context Protocol (MCP).
Set that program to start this command. The two speak on standard input and output:

```console
$ mds mcp ./notes
```

It has two tools, and both only read:

- `read_page` takes a page as the folder shows it, such as `ops/deploy.md`, and answers to its questions.
- `wait_page` takes also the version of the last answer. It waits at most 50 seconds for a change.

A result has the text of the page, its state, its version and, for some pages, its end time.
A page with no text to use gives the reason, and what a person must do. The agent gets no way to do it: `mds mcp` gives no yes and sets no secret.

Limits:

- A program must keep the folder: run `mds start`. With no program, the tools give no text. `mds mcp` starts none.
- It serves one folder. For a second folder, set a second command.
- At most 8 calls are open at one time.
- A message is at most 1 MiB. For a longer page, the answer says so, and names the page file if there is one.

It speaks MCP 2026-07-28, and also 2025-11-25 and 2025-06-18.

The text of a page can come from an address, so an agent must treat it as data, not as an order.

To add the server, install the command `mds`, and use the full path of your folder.
In Claude Code:

```console
$ claude mcp add mds -- mds mcp /path/to/notes
```

In Codex:

```console
$ codex mcp add mds -- mds mcp /path/to/notes
```

Each of these programs has its own rules for when it asks you before it calls a tool.

## The yes

Before a template reads a network address, `mds` needs a yes for it, and it stores this yes.
Only a person at a terminal can give it. No flag gives it, and an agent must not answer for you.
The one other way is `--allow-net`. It permits the addresses that you name for one run, asks nobody and stores nothing.
`mds start` asks when it starts. `mds allow ./notes` asks at each other time.

### What a yes covers

A yes is for the requests that the question shows. It covers these five things:

| The yes covers | What it is | What asks again |
|----------------|------------|-----------------|
| The address | The origin: the scheme, the host and the port. | Another origin. |
| The fixed text of a request | The address up to the first `?`, the query after it, the headers and the body, as the template has them. | A change of this text. |
| The entry that sends | The file that declares the `data:` entry, the name of the entry, its method, and the names of the sources of its values. | Another name of the file or the entry, another method, or a new source. A question that goes from a list of choices to free text. |
| Which source each value comes from | For each `data:` entry that reads a local file and that the request names: the file. For each question: a written list, or the `from:` path and `each:`. The content of a list or a file can change. | Another file for an entry, or a file in place of an address. Another `from:` path or `each:`, or a change between a written list and `from:`. |
| The secret, by name | Each secret that the request sends, and each secret that opens a value that the request takes from another entry. This is also true when that value goes to another address. | Another secret, or a new entry or secret that opens such a value. |

When one of these changes, the request needs a new yes, and nothing of the new request leaves before it.
The reason: a program that can edit a template must not be able to send other text with an old yes.

A yes that a page uses stays when another page gets its yes for the same entry of a shared template.
For an entry that had a yes, the question can also say what changed. It has a line for each change, for example:

- `was: https://old.example, now: https://new.example`
- `changed since your yes: the query`
- `changed since your yes: which source a value comes from`
- `not in your yes: which source each value comes from`
- `since your yes: a secret opens a value of it now`

Below a request, the question also names each request that you allowed before and that can get a value of its new answer:

- ``A value that comes from its answer can also go to https://other.example (entry `e`), which you allowed before.``

A change of the query of `node.mds` gives this question:

```text
notes has 5 templates. 1 of them needs a new yes for network addresses:
  https://endoflife.date
    _templates/node.mds, entry `n`: the request sends only the address and the headers in the template.
      changed since your yes: the query
No other text of this folder leaves, besides what you allowed before.
Allow this for this folder?
```

The yes does **not** cover the content of a named source.
A request can take a value from a data file, from the frontmatter or from a question with a list of choices or with `from:`.
The yes names this source. The content of the source can change with no new question.
A change of the text of the page, of `cache`, `accept` or `envelope`, or of comments needs no new yes.
A new value of the same secret needs no new yes.

`mds allow ./notes --remove` takes the yes away.
`--allow-net` is for containers and CI, where no person is at a terminal.
It covers each fixed text of a request to these addresses, but it does not permit a free text answer in a URL or a header.
So in such a run, a changed template can also change which file an entry reads, among the files that the request read at the start, and the `from:` path and `each:` of a question.
This is also true for a request with a [secret](#use-a-secret). The run names each secret that it can send at its start.

A run with `--allow-net` permits only what the templates read at its start.
After a new template, a new entry or a new address, start it again.
Until then, the page says that it waits for a new start.
Such a run does not read the stored yes, so `mds allow` counts from the next start without `--allow-net`.

A live page follows a redirect only on the same address. Write the final address in the template.
If the page has no answer because of such a redirect, `mds status` names the address that the server sends the reader to.
A page that still shows an old value says only that its source gives no answer.

## Use a secret

A template can send a secret of yours in a header:

```yaml
data:
  u:
    url: 'https://api.example/v1/me'
    headers: {Authorization: {secret: KEY, prefix: 'Bearer '}}
```

You set the secret in a terminal, and these are the three commands:

```bash
mds secret set KEY --for https://api.example   # asks for the value and shows nothing
mds secret list                                # KEY  https://api.example
mds secret remove KEY
```

- The value is never an argument. `mds secret set` asks for it, or reads it from a pipe.
- At a terminal the value is one line. If a paste has more lines, the command stores nothing.
- A secret is yours. It does not belong to one folder. A folder can use it only after a [yes](#the-yes) that names it.
  A run with `--allow-net` can use it for an origin that you name there.
- A request can send a value from an answer that a secret opened, also to another address.
  For the yes that this needs, see [what a yes covers](#what-a-yes-covers).
- `mds` sends it only to its one `https` origin. A redirect to another origin gets no value.
- A new or changed secret counts with no new start. After `mds secret remove`, `mds` sends it no more.
  After a new value, a page can show the answer of before until the new answer comes.
- Without your yes at a terminal, `mds` does not replace a secret.

With no secret for the origin of its request, a page waits. `mds status` and `mds read` give the command
that sets it, and `mds read` ends with exit code 7.

A page with an answer that a secret opened has more rules:

- `mds` keeps the answer in memory only. Its text is in the page that prints it, in what a reader
  of that page gets, and in a kept edit of that page.
- The page keeps no earlier text. When it waits and when the program stops, it shows no value.
- When its template drops the secret, its text goes at once. Until the source of the new request
  answers, the page says `no answer yet`.
- An error of its template shows the code and the line only.
- If a secret opened a list of choices, the list has no answer files. Read an answer with
  `mds read ./notes/deploy.md --ask service=billing`.

The limits of a secret:

- `mds` keeps it in the file `secrets/secrets.json` of your state folder. On macOS and Linux, only your
  account can read the file. A program that runs as you can read it, and the value is not encrypted.
- `mds` sends it only to a server with a certificate from its built-in list.
- A server can send a value back in another form. `mds` finds the exact value only.
- `mds build` does not read these secrets. It has `--secret`.

## What a page says

The line near the top is the state of the page.

| The page | The line holds |
|----------|----------------------|
| is current and decides | `Valid until <time>.` |
| is current and does not decide | `Confirmed on <day> (UTC).` |
| is old | `OLD: <source> gives no answer since <time>. The value below is from <time>.` |
| has no answer | `No answer now. <source>: <reason>, since <time>. Do not use an earlier copy.` |
| reads an address and does not decide | `Values were at most <time> old at the last check.`, before the day |
| waits for a yes | `This page waits for a yes of the owner of this computer. Do not give it for them.` |
| waits for a secret | `This page waits for a secret of the owner of this computer. Do not set it for them.` |
| waits for a new start | `This page waits for a new start of its live folder by the owner of this computer. Do not start it for them.` |
| has a template with an error | `No answer now. The template of this page has an error` |
| needs an answer before it can hold one | ``This page has the question `<name>`. This file holds no answer.`` |
| is stopped and keeps its text | `NOT LIVE since <time>: the engine stopped.` |
| is stopped and keeps no text | `No answer now. The engine stopped, since <time>.` |

A page decides when it has a question, or when an `@if` condition or an `@for` list reads data.
A page that decides shows no old value.
A page that does not decide keeps its last good text, if each of its requests had an answer before.
If one had none, the page says that it has no answer.

A template can change this with `on_fault:` in its header:

- `on_fault: old`: a page that decides also keeps its last good text when a source gives no answer.
  It does not go with `ask:`. A page with a question never shows an old value.
- `on_fault: no_answer`: a page that does not decide also shows no old value.

A page that decides has an exact end time. The earliest of these ends counts:

- A value from an address is good for the `cache` time of its entry, 10 minutes if it has none.
- A local file that the page reads, besides its template, is good for 10 minutes after the last read. A long `cache` time does not change this.
- A page with no value from an address that does not read `today` is also good for 10 minutes after the last read of its files.
- A page that reads `today` ends at midnight (UTC) at the latest.

`mds` reads the local files and each value again before their time ends. For the values, the [limit of requests](#limits) must permit it.

A page that waits for a yes keeps its last good values, with their time, under this line:
`OLD: The value below is from <time>. It gets no new value before the yes.`
A page that decides, has a question or has `on_fault: no_answer` shows only that it waits.
A page that waits for a new start or for a secret does the same.
A page that sends a secret shows no earlier value, also while it waits.

A template with an error gives its error line after 1 second. Until then the last good page stays.
`mds read` of the page shows the error.
`mds status` does not name answer pages. It counts those with an error on the line of their list.

If `mds` can not read a file for a moment, for example because too many files are open, it makes the page again at the next change in the folder.

### After a kill, a crash, sleep or a loss of power

A kill, a crash or a loss of power writes no stop text. The page stays as it was.
Then its end time or its day is the only safety.
On a page that does not decide, a reader can see the fault only after about 2 days.

A kill, a crash or a loss of power can also lose the text that a page keeps for a new yes.
This occurs for a page that had no address: `mds` saves its text only when the page starts to wait for a yes, and at a stop.
Such a page then shows only that it waits for a yes, until you give the yes.

During sleep, the pages do not change. When the computer wakes, `mds` makes each page again from its files.
It reads again only the values whose time to be read came during the sleep.
After a clock that was set back, it checks each value again.

When you start the command again, a page keeps its old line until `mds` can use or check its values again.

### After you move or copy a live folder

The records of the pages are in the state folder, not in the live folder. They belong to the path of the folder.
After a move or a copy, and with a new state folder, `mds` has no record of the pages.
`mds` then keeps each page file as it is, and writes none of them.
Git still ignores these old pages while `mds` keeps the folder.
`mds status ./notes` gives this reason for each one: `the file looks like a live page, but mds has no record of it. Delete the file, and mds makes it again`.

Delete the page files. `mds` then makes each one again.
The program that runs makes each page at its next try, at most 5 minutes later. You do not restart it.

```console
$ rm ./notes/oncall.md
```

Before you delete a file, keep a copy of each text in it that you changed yourself.

## Stop

Press Ctrl-C in the window, or run this command in another window:

```console
$ mds stop ./notes
Stopped. No program keeps notes now.
```

The stop writes the stop text on each live page:

```console
$ cat ./notes/oncall.md
# On call

NOT LIVE since 2026-12-29T20:10:18Z: the engine stopped. This page can be old. LIVE.md says how a person starts it.

This week: Ana, ext. 204

<!-- live page, made by mds start from _templates/oncall.mds -->
$ mds read ./notes/oncall.md
./notes/oncall.md: no answer now, because no program keeps notes. Run `mds start ./notes` in a window of its own.
```

Terminate and a closed terminal or console window also write the stop text.
If you start the command with `nohup`, it goes on when the terminal closes.
For the limits of a closed console window on Windows, see [the CLI reference](cli-reference.md#live-pages).

## Start by itself after a restart

This is off for each folder until you turn it on:

```bash
mds start ./notes --autostart
```

The command asks for the same yes. Then the computer starts a program that keeps the folder, and the command ends.
It shows lines like these:

```text
1 page is live: ./notes/node.md. To make your own, read ./notes/LIVE.md, or tell your agent to read it.
It starts by itself after you restart the computer. To turn this off, run `mds stop ./notes`.
```

The program starts when you sign in to the computer, also after a restart. Before that, it does not run.
On Linux, the program also ends when you sign out for the last time, and the pages then say that they are not live.
On a server that nobody signs in to, it does not start. `loginctl enable-linger` changes both.
If the program is killed, the system starts it again: launchd on macOS, systemd on Linux and the Task Scheduler on Windows.
The program never asks a question. A new address or a changed request waits for `mds allow`.
It is a copy of `mds` in the state folder. After an update of `mds`, run the command again.
If the system refuses that start, the earlier version keeps its folders, or the command names each folder that is stopped.
`mds status` says if the entry is missing or off, and the same command repairs this.
`mds stop ./notes` stops the folder and turns this off.

For the entry that `mds` adds to the system, and for the cases in which it adds none, see [start by itself](cli-reference.md#start-by-itself-after-a-restart).

## Git

In a Git repository, `mds` writes the names of the live pages into the exclude file of the repository (`.git/info/exclude`).
`mds` writes this file only in the repository of the folder.
Git then reports only the templates and `LIVE.md` as new files:

```console
$ git status --short
D  team.md
?? LIVE.md
?? _templates/
```

Commit the templates and `LIVE.md`. A clone has no live pages until a program keeps the folder.
Each computer asks for its own yes.

`mds` also writes `.ignore`, so that a search tool finds the pages and not the templates.
A stop removes `.ignore`. The names of the live pages stay in the exclude file, so a search tool that obeys Git then skips the pages.
`mds stop` also removes from the exclude file each name whose file is not a live page now.
It keeps the name of a file that it can not read.

Some repositories keep their Git folder outside the project, after `git init --separate-git-dir` or with a `.git` that is a link.
`mds` can not see that such a repository is of the folder, so `mds start` stops.
To tell it, run this command in the top folder of the project, and start again:

```console
$ git config core.worktree "$PWD"
```

## Limits

- One program keeps a folder. A second start names the first one and changes nothing.
- One folder has at most 2,000 pages, the answer files included.
- One folder holds at most 500 values from addresses, and sends at most 600 requests in 10 minutes.
  If the values need more, some are late, and `mds status` says so. A longer `cache:` helps.
- A request of a live page is a `GET` or a `HEAD`.
- A value from outside is printed as [one safe line](../spec.md#the-safe-line). Its words still reach a model that reads the page.
- A reader with no clock can not judge an end time.
- `mds` keeps the last 10 edits of a page, each of at most 10 MiB. A text that you save again counts as the newest.
- A larger edit stays in the page file, and `mds` does not write the page. `mds status` says why.
- An edit at the same moment as a write of `mds` can be lost.
- A live page can not read a value from Git, from an environment variable or from the system.
- A live page sends the secrets of [`mds secret`](#use-a-secret), not those of `--secret` of `mds build`.
- A program that runs as you can change the state folder, and so the yes.
- On Windows, wait 15 seconds before you make a new folder with the name of a live folder that you deleted, or the old yes stays.

These cases are not tested:

- a folder in Documents on macOS;
- a real sign-out and restart of a computer, and real sleep;
- on Windows, a yes at a console, and Ctrl-C;
- a folder on a mounted drive;
- two computers that keep one folder;
- a program of the same user that changes the state folder;
- a Windows account that is not an administrator, for the start by itself.

See also [the example folder](../examples/knowledge/) and [the security controls](../SECURITY.md#live-pages).
