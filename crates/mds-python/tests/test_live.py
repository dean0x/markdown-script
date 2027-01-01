"""Live pages from Python: `read`, `Engine` and their errors.

Each test has its own state folder below `tmp_path`, for this process and for each program
that it starts, so no test touches the state of the user. The test server counts its
requests. Each child process has a time limit and is killed at the limit.
"""

from __future__ import annotations

import copy
import json
import os
import pickle
import re
import signal
import subprocess
import sys
import textwrap
import threading
import time
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from datetime import datetime, timedelta, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

import pytest

import markdown_script as m

README = Path(__file__).parent.parent / "README.md"
LIMIT = 40.0
"""The limit of one wait, and of one child process."""
WINDOWS = os.name == "nt"
NO_SIGNAL = "Windows has no way to send this signal to one child process alone"


# ── The world of a test ───────────────────────────────────────────────────────


@pytest.fixture(autouse=True)
def state(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    """The state folder of the test: the home of this process and of each program."""
    home = tmp_path / "home"
    for folder in ("Library/Application Support", "xdg", "local"):
        (home / folder).mkdir(parents=True)
    monkeypatch.setenv("HOME", str(home))
    monkeypatch.setenv("XDG_STATE_HOME", str(home / "xdg"))
    monkeypatch.setenv("LOCALAPPDATA", str(home / "local"))
    return home


@pytest.fixture
def notes(tmp_path: Path) -> Path:
    folder = tmp_path / "notes"
    (folder / "_templates").mkdir(parents=True)
    return folder


def template(folder: Path, page: str, text: str) -> None:
    path = folder / "_templates" / f"{page}.mds"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(text.encode("utf-8"))


class Server:
    """A server on 127.0.0.1. `/fail` answers with an error, as each path does while
    `failing` is set, and `/hang` waits for the gate. Each other path answers with the
    number of the request as `id`."""

    def __init__(self) -> None:
        self.paths: list[str] = []
        self.gate = threading.Event()
        self.failing = False
        server = self

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self) -> None:
                server.paths.append(self.path)
                number = len(server.paths)
                if self.path.startswith("/hang"):
                    server.gate.wait(LIMIT)
                failing = server.failing or self.path.startswith("/fail")
                status = 500 if failing else 200
                body = json.dumps({"id": str(number)}).encode()
                try:
                    self.send_response(status)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                except OSError:
                    pass  # The reader left.

            def log_message(self, format: str, *args: Any) -> None:
                pass

        self.http = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.http.daemon_threads = True
        self.thread = threading.Thread(target=self.http.serve_forever, daemon=True)
        self.thread.start()
        self.origin = f"http://127.0.0.1:{self.http.server_address[1]}"

    def page(self, path: str = "/g", cache: str = "1h") -> str:
        """A template that shows the `id` of `path`."""
        return f"---\ndata:\n  g: {{url: '{self.origin}{path}', cache: {cache}}}\n---\nid {{{{g.id}}}}\n"

    def requested(self) -> None:
        until(lambda: bool(self.paths), "no request came")

    def close(self) -> None:
        self.gate.set()
        self.http.shutdown()
        self.http.server_close()


@pytest.fixture
def server() -> Iterator[Server]:
    server = Server()
    yield server
    server.close()


@pytest.fixture
def other() -> Iterator[Server]:
    server = Server()
    yield server
    server.close()


def until(found: Callable[[], Any], what: str) -> Any:
    end = time.monotonic() + LIMIT
    while time.monotonic() < end:
        value = found()
        if value:
            return value
        time.sleep(0.05)
    raise AssertionError(what)


def finish(process: subprocess.Popen[Any]) -> int:
    """The exit code of `process`, which is killed at the limit."""
    try:
        return process.wait(timeout=LIMIT)
    finally:
        if process.poll() is None:
            process.kill()
            process.wait(timeout=LIMIT)


@contextmanager
def program(cli: Path, folder: Path, tmp_path: Path, *origins: str) -> Iterator[None]:
    """`mds start` for `folder`, until the block ends."""
    command = [str(cli), "start", str(folder)]
    if origins:
        command += ["--allow-net", ",".join(origins)]
    log = tmp_path / "start.log"
    with log.open("wb") as said:
        process = subprocess.Popen(
            command,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=said,
        )
    try:
        until(
            lambda: b"Ctrl-C stops it" in log.read_bytes() or process.poll() is not None,
            "the program did not start",
        )
        assert process.poll() is None, log.read_text(errors="replace")
        yield
        subprocess.run(
            [str(cli), "stop", str(folder)], capture_output=True, check=True, timeout=LIMIT
        )
        finish(process)
    finally:
        if process.poll() is None:
            process.kill()
            process.wait(timeout=LIMIT)


def mds_read(cli: Path, page: Path, *answers: str) -> bytes:
    command = [str(cli), "read", str(page)]
    for answer in answers:
        command += ["--ask", answer]
    return subprocess.run(command, capture_output=True, check=True, timeout=LIMIT).stdout


# The yes of a folder is that of a person at a terminal, so a test types it: in a pseudo
# terminal, and on Windows in a console of the program's own.
_TYPE_YES_ON_WINDOWS = r"""
import ctypes
import sys
import time
from ctypes import wintypes

kernel = ctypes.WinDLL("kernel32", use_last_error=True)


class Key(ctypes.Structure):
    _fields_ = [("down", wintypes.BOOL), ("repeat", wintypes.WORD), ("virtual", wintypes.WORD),
                ("scan", wintypes.WORD), ("char", wintypes.WCHAR), ("control", wintypes.DWORD)]


class Record(ctypes.Structure):
    _fields_ = [("kind", wintypes.WORD), ("key", Key)]


kernel.FreeConsole()
for _ in range(200):
    if kernel.AttachConsole(int(sys.argv[1])):
        break
    time.sleep(0.05)
else:
    sys.exit(2)
kernel.CreateFileW.restype = wintypes.HANDLE
console = kernel.CreateFileW("CONIN$", 0xC0000000, 3, None, 3, 0, None)
typed = [(down, virtual, char) for virtual, char in ((0x59, "y"), (0x0D, "\r")) for down in (1, 0)]
records = (Record * len(typed))(*[Record(1, Key(down, 1, virtual, 0, char, 0))
                                  for down, virtual, char in typed])
written = wintypes.DWORD()
done = kernel.WriteConsoleInputW(wintypes.HANDLE(console), records, len(records),
                                 ctypes.byref(written))
sys.exit(0 if done else 3)
"""


def allow(cli: Path, folder: Path, tmp_path: Path) -> None:
    """Store a yes for `folder`: `mds allow`, answered at its terminal."""
    command = [str(cli), "allow", str(folder)]
    if sys.platform == "win32":
        script = tmp_path / "type_yes.py"
        script.write_text(_TYPE_YES_ON_WINDOWS, encoding="utf-8")
        process = subprocess.Popen(command, creationflags=subprocess.CREATE_NEW_CONSOLE)
        try:
            subprocess.run(
                [sys.executable, str(script), str(process.pid)], check=True, timeout=LIMIT
            )
        finally:
            code = finish(process)
        assert code == 0, f"mds allow ended with {code}"
        return
    import select

    master, slave = os.openpty()
    try:
        process = subprocess.Popen(
            command, stdin=slave, stdout=subprocess.DEVNULL, stderr=slave
        )
        os.close(slave)
        os.write(master, b"y\n")
        said = b""
        end = time.monotonic() + LIMIT
        while process.poll() is None and time.monotonic() < end:
            if select.select([master], [], [], 0.05)[0]:
                try:
                    said += os.read(master, 4096)
                except OSError:
                    break  # The program closed its terminal.
        assert finish(process) == 0, said.decode(errors="replace")
    finally:
        os.close(master)


def fails(kind: type[m.MdsError], code: str, call: Callable[[], object]) -> Any:
    with pytest.raises(m.MdsError) as caught:
        call()
    error = caught.value
    assert type(error) is kind, f"{type(error).__name__}: {error}"
    assert error.code == code, str(error)
    assert error.message == str(error)
    assert (error.help, error.file, error.span) == (None, None, None)
    return error


def end_on_page(text: str) -> str | None:
    """The end time that the header of a page shows, when it has one."""
    stamp = re.search(r"(?m)^Valid until (\S+Z)\.", text)
    return stamp[1] if stamp else None


def is_version(text: str | None) -> bool:
    return text is not None and re.fullmatch(r"[0-9a-f]{64}", text) is not None


# ── What a read gives ─────────────────────────────────────────────────────────


def test_read_with_a_program_gives_the_text_of_mds_read(
    mds_cli: Path, notes: Path, tmp_path: Path, server: Server
) -> None:
    template(notes, "deploy", server.page())
    with program(mds_cli, notes, tmp_path, server.origin):
        printed = mds_read(mds_cli, notes / "deploy.md")

        reading = m.read(notes / "deploy.md")

        assert reading.text.encode() == printed
        assert b"id 1" in printed
        assert reading.state == "now"
        assert is_version(reading.version)
        assert reading.end == end_on_page(reading.text)
        # The template and the page file name one page, as text and as a path.
        assert m.read(str(notes / "_templates" / "deploy.mds")) == reading
        with m.Engine.open(notes) as engine:
            assert engine.read("deploy.md") == reading
            assert engine.read("deploy") == reading
    assert len(server.paths) == 1, "a reader sent a request of its own"


def test_read_with_no_program_gives_the_same_text_for_a_page_with_no_address(
    mds_cli: Path, notes: Path, tmp_path: Path
) -> None:
    template(notes, "note", "# Note\n\nCafé, and no address.\n")

    alone = m.read(notes / "note.md")

    assert (alone.state, alone.end) == ("now", None)
    assert is_version(alone.version)
    assert not (notes / "note.md").exists(), "a read wrote the page"
    with program(mds_cli, notes, tmp_path):
        assert mds_read(mds_cli, notes / "note.md") == alone.text.encode()
        assert m.read(notes / "note.md") == alone


def test_an_answer_has_the_end_time_that_its_page_shows(
    mds_cli: Path, notes: Path, tmp_path: Path
) -> None:
    template(notes, "escalate", ASKS)
    with program(mds_cli, notes, tmp_path):
        reading = m.read(notes / "escalate.md", team="operations")
        printed = mds_read(mds_cli, notes / "escalate.md", "team=operations").decode()

    assert reading.end is not None
    assert reading.end == end_on_page(reading.text)
    assert end_on_page(printed) is not None
    end = datetime.strptime(reading.end, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc)
    assert timedelta() < end - datetime.now(timezone.utc) <= timedelta(hours=1), reading.end
    # The two reads can fall in two seconds: the text is the same but for its end.
    assert reading.text.replace(reading.end, "") == printed.replace(end_on_page(printed) or "", "")


def test_a_reading_is_a_frozen_value(notes: Path) -> None:
    template(notes, "note", "secret words\n")
    reading = m.read(notes / "note.md")

    plain = {
        "text": reading.text,
        "state": "now",
        "end": None,
        "version": reading.version,
    }
    assert reading.to_dict() == plain
    assert json.loads(reading.to_json()) == plain
    assert "secret words" in reading.text
    assert repr(reading) == f'Reading(state="now", end=None, version="{reading.version}")'
    assert m.Reading(reading.text, "now", None, reading.version) == reading
    assert m.Reading(reading.text, "old", None, reading.version) != reading
    with pytest.raises(ValueError):
        m.Reading("t", "new", None, "v")
    for again in (pickle.loads(pickle.dumps(reading)), copy.deepcopy(reading)):
        assert type(again) is m.Reading and again == reading
    with pytest.raises(AttributeError):
        reading.text = "x"  # type: ignore[misc]
    with pytest.raises(TypeError):
        hash(reading)


# ── The three errors, and the others ──────────────────────────────────────────


def assert_survives(error: m.MdsError, *names: str) -> None:
    for again in (pickle.loads(pickle.dumps(error)), copy.copy(error), copy.deepcopy(error)):
        assert type(again) is type(error)
        assert str(again) == str(error)
        for name in ("code", "message", *names):
            assert getattr(again, name) == getattr(error, name), name


def test_a_source_that_fails_gives_no_answer_and_no_reading(
    mds_cli: Path, notes: Path, tmp_path: Path, server: Server
) -> None:
    template(notes, "deploy", server.page("/fail"))
    with program(mds_cli, notes, tmp_path, server.origin):
        error = fails(m.NoAnswerError, "mds::no_answer", lambda: m.read(notes / "deploy.md"))

    assert error.text and "id " not in error.text
    assert is_version(error.version)
    assert error.questions is None
    assert_survives(error, "text", "version", "questions")


def test_a_source_that_answered_and_then_fails_gives_its_last_value_as_old(
    mds_cli: Path, notes: Path, tmp_path: Path, server: Server
) -> None:
    template(notes, "deploy", server.page(cache="5s"))
    with program(mds_cli, notes, tmp_path, server.origin), m.Engine.open(notes) as engine:
        reading = engine.read("deploy")
        assert reading.state == "now"

        server.failing = True

        end = time.monotonic() + LIMIT
        while reading.state != "old" and time.monotonic() < end:
            reading = engine.wait("deploy", seen=reading.version, timeout=1) or reading
        assert reading.state == "old", reading
        assert re.search(r"(?m)^id \d+$", reading.text), reading.text


def test_a_page_with_an_address_and_no_yes_sends_nothing(notes: Path, server: Server) -> None:
    template(notes, "deploy", server.page())

    error = fails(m.NeedsYesError, "mds::needs_yes", lambda: m.read(notes / "deploy.md"))

    assert (error.reason, error.why) == ("yes", None)
    assert error.text and is_version(error.version)
    assert error.questions is None
    assert_survives(error, "reason", "why", "text", "version")
    with m.Engine.open(notes) as engine:
        fails(m.NeedsYesError, "mds::needs_yes", lambda: engine.read("deploy"))
        # The version of an error is a `seen`: no change, so no error again.
        assert engine.wait("deploy", seen=error.version, timeout=0.5) is None
        fails(m.NeedsYesError, "mds::needs_yes", lambda: engine.wait("deploy", timeout=0.5))
    assert server.paths == []


def test_a_page_that_needs_a_secret_gives_the_command_that_a_person_runs(
    mds_cli: Path, notes: Path, tmp_path: Path
) -> None:
    keyed = (
        "---\ndata:\n  k:\n    url: 'https://a.test/k'\n"
        "    headers: {authorization: {secret: KEY, prefix: 'Bearer '}}\n---\n{{k.id}}\n"
    )
    template(notes, "keyed", keyed)
    allow(mds_cli, notes, tmp_path)

    with m.Engine.open(notes) as engine:
        error = fails(m.NeedsYesError, "mds::needs_yes", lambda: engine.read("keyed"))

    assert error.reason == "secret"
    assert error.why == (
        "The secret `KEY` is not set. A person must run "
        "`mds secret set KEY --for https://a.test` in a terminal."
    )
    assert error.text and error.why in error.text and is_version(error.version)


def test_an_address_that_the_run_does_not_list_needs_a_new_start(
    mds_cli: Path, notes: Path, tmp_path: Path, server: Server, other: Server
) -> None:
    template(notes, "deploy", server.page())
    with program(mds_cli, notes, tmp_path, server.origin):
        template(notes, "later", other.page())

        def refused() -> m.NeedsYesError | None:
            try:
                m.read(notes / "later.md")
            except m.NeedsYesError as error:
                return error
            except m.MdsError as error:
                assert error.code == "mds::no_such_page", str(error)
            return None

        error = until(refused, "the program did not see the new template")

    assert error.reason == "start"
    assert error.why and other.origin in error.why
    assert error.text and is_version(error.version)
    assert other.paths == []


ASKS = """---
ask:
  team: [billing, operations]
---
# Escalation notes

Team: {{ask.team}}
Call {{ask.team}}.
Page {{ask.team}}.
Mail {{ask.team}}.
Tell {{ask.team}}.
Meet {{ask.team}}.
Thank {{ask.team}}.
"""


def test_a_needed_value_gives_its_title_choices_and_uses(notes: Path) -> None:
    template(notes, "escalate", ASKS)

    error = fails(
        m.NeedsValueError, "mds::needs_value", lambda: m.read(notes / "escalate.md")
    )

    assert error.title == "Escalation notes"
    assert error.list is None
    assert error.text and is_version(error.version)
    [question] = error.questions
    assert (question.name, question.kind) == ("team", "list")
    assert question.choices == ["billing", "operations"]
    assert [use.line for use in question.uses] == [7, 8, 9, 10, 11]
    assert [use.text for use in question.uses][:2] == ["Team: {{ask.team}}", "Call {{ask.team}}."]
    assert question.more_uses == 2
    assert "team" in str(error)
    assert_survives(error, "title", "why", "list", "text", "version", "questions")

    reading = m.read(notes / "escalate.md", team="operations")
    assert "Team: operations" in reading.text

    wrong = fails(
        m.NeedsValueError,
        "mds::needs_value",
        lambda: m.read(notes / "escalate.md", team="no\x1bteam"),
    )
    assert wrong.why
    assert "\x1b" not in str(wrong)


def test_a_question_keeps_its_old_form_without_uses_and_takes_uses_last() -> None:
    old = m.AskQuestion("team", "list", ["a"])
    assert (old.uses, old.more_uses) == ([], 0)
    assert repr(old) == 'AskQuestion(name="team", kind="list", choices=["a"])'
    assert old.__reduce__()[1] == ("team", "list", ["a"])

    use = m.AskUse(3, "Team: {{ask.team}}")
    assert (use.line, use.text) == (3, "Team: {{ask.team}}")
    assert repr(use) == 'AskUse(line=3, text="Team: {{ask.team}}")'
    assert pickle.loads(pickle.dumps(use)) == use
    assert use != m.AskUse(4, use.text)
    with pytest.raises(AttributeError):
        use.line = 1  # type: ignore[misc]

    with_uses = m.AskQuestion("team", "list", ["a"], [use], 2)
    assert (with_uses.uses, with_uses.more_uses) == ([use], 2)
    assert with_uses != old
    assert repr(with_uses) == (
        'AskQuestion(name="team", kind="list", choices=["a"], '
        'uses=[AskUse(line=3, text="Team: {{ask.team}}")], more_uses=2)'
    )
    for again in (pickle.loads(pickle.dumps(with_uses)), copy.deepcopy(with_uses)):
        assert again == with_uses

    with pytest.raises(m.MdsError) as caught:
        m.compile("---\nask:\n  team: [a]\n---\n{{ask.team}}\n")
    assert caught.value.questions == [old]


def test_each_keyword_is_the_name_of_a_question(notes: Path) -> None:
    template(
        notes,
        "names",
        "---\nask:\n  path: [a, b]\n  self: [c, d]\n  page: [e, f]\n---\n"
        "{{ask.path}} {{ask.self}} {{ask.page}}\n",
    )
    assert "\na c e\n" in m.read(notes / "names.md", path="a", self="c", page="e").text
    with m.Engine.open(notes) as engine:
        assert "\nb d f\n" in engine.read("names", path="b", self="d", page="f").text
        asked = {"path": "a", "self": "d", "page": "e"}
        waited = engine.wait("names", asked)
        assert waited is not None and "\na d e\n" in waited.text


@pytest.mark.parametrize("value", [3, True, None, b"billing", ["billing"]])
def test_an_answer_that_is_not_text_is_refused_by_name(notes: Path, value: object) -> None:
    template(notes, "escalate", ASKS)
    with m.Engine.open(notes) as engine:
        for call in (
            lambda: m.read(notes / "escalate.md", team=value),  # type: ignore[arg-type]
            lambda: engine.read("escalate", team=value),  # type: ignore[arg-type]
            lambda: engine.wait("escalate", {"team": value}),  # type: ignore[dict-item]
        ):
            error = fails(m.MdsError, "mds::invalid_options", call)
            assert '"team"' in str(error), str(error)
        fails(
            m.MdsError,
            "mds::invalid_options",
            lambda: engine.wait("escalate", ["team"]),  # type: ignore[arg-type]
        )
        named = fails(
            m.MdsError,
            "mds::invalid_options",
            lambda: engine.wait("escalate", {"te\x1bam": value}),  # type: ignore[dict-item]
        )
        assert "\x1b" not in str(named)


def test_answers_that_name_no_request_are_refused(notes: Path) -> None:
    template(notes, "note", "a note\n")
    many = {f"q{number}": "a" for number in range(9)}
    fails(m.MdsError, "mds::invalid_options", lambda: m.read(notes / "note.md", **many))


@pytest.mark.parametrize(
    "timeout",
    [-1, -0.001, float("nan"), float("inf"), True, False, "1", None, 10**400],
)
def test_a_timeout_is_a_finite_number_of_seconds(notes: Path, timeout: object) -> None:
    template(notes, "note", "a note\n")
    with m.Engine.open(notes) as engine:
        error = fails(
            m.MdsError,
            "mds::invalid_options",
            lambda: engine.wait("note", timeout=timeout),  # type: ignore[arg-type]
        )
        assert "timeout" in str(error)


@pytest.mark.parametrize("timeout", [0, -0.0, 5, 2.5, 1e19, 1e308])
def test_a_large_or_zero_timeout_is_taken(notes: Path, timeout: float) -> None:
    template(notes, "note", "a note\n")
    with m.Engine.open(notes) as engine:
        first = engine.read("note")
        began = time.monotonic()
        got = engine.wait("note", timeout=timeout)
        assert got == first
        assert time.monotonic() - began < 3


def test_each_other_fault_is_an_mds_error_with_its_code(
    notes: Path, tmp_path: Path
) -> None:
    template(notes, "bad", "{{nothing}}\n")
    fails(m.MdsError, "mds::not_live_folder", lambda: m.read(tmp_path / "plain.md"))
    fails(m.MdsError, "mds::not_live_folder", lambda: m.Engine.open(tmp_path / "home"))
    fails(m.MdsError, "mds::no_such_page", lambda: m.read(notes / "none.md"))

    broken = fails(m.MdsError, "mds::live_template", lambda: m.read(notes / "bad.md"))

    assert "nothing" in str(broken), str(broken)
    assert broken.questions is None
    assert_survives(broken, "questions")


def test_the_engine_classes_are_those_of_the_package() -> None:
    for name in ("NoAnswerError", "NeedsYesError", "NeedsValueError"):
        kind = getattr(m, name)
        assert issubclass(kind, m.MdsError)
        assert (kind.__module__, kind.__name__) == ("markdown_script", name)
        assert name in m.__all__
    for name in ("AskUse", "Engine", "Reading", "read"):
        assert name in m.__all__
    with pytest.raises(TypeError):
        m.Engine()


@pytest.mark.parametrize("reason", ["yes", "start", "secret"])
def test_the_help_of_needs_yes_error_names_each_reason(reason: str) -> None:
    assert f'"{reason}"' in (m.NeedsYesError.__doc__ or "")


# ── Wait, close and threads ───────────────────────────────────────────────────


def later(seconds: float, act: Callable[[], None]) -> threading.Thread:
    def run() -> None:
        time.sleep(seconds)
        act()

    thread = threading.Thread(target=run)
    thread.start()
    return thread


def test_a_changed_template_ends_a_wait_with_a_new_version(notes: Path) -> None:
    template(notes, "note", "before\n")
    with m.Engine.open(notes) as engine:
        first = engine.read("note")
        began = time.monotonic()
        assert engine.wait("note", seen=first.version, timeout=1.2) is None
        # The engine waits by its own exact clock. Before Python 3.13 the clock of Python
        # on Windows moves in steps of about 16 ms, so it can show one step less.
        assert 1.2 - 0.016 <= time.monotonic() - began < 4

        thread = later(0.5, lambda: template(notes, "note", "after\n"))
        next_ = engine.wait("note", seen=first.version, timeout=LIMIT)
        thread.join()

        assert next_ is not None and "\nafter\n" in next_.text
        assert next_.version != first.version


@pytest.mark.parametrize(
    "broken",
    ["{{nothing}}\n", "@message system:\nhi\n@end\n"],
    ids=["has an error", "can never give a text"],
)
def test_a_template_error_has_a_version_and_a_wait_with_it_holds_until_the_repair(
    notes: Path, broken: str
) -> None:
    template(notes, "note", broken)
    with m.Engine.open(notes) as engine:
        error = fails(m.MdsError, "mds::live_template", lambda: engine.read("note"))
        assert is_version(error.version)
        assert error.text
        assert_survives(error, "text", "version", "questions")
        assert engine.wait("note", seen=error.version, timeout=1.2) is None

        thread = later(0.5, lambda: template(notes, "note", "repaired\n"))
        repaired = engine.wait("note", seen=error.version, timeout=LIMIT)
        thread.join()

        assert repaired is not None and "\nrepaired\n" in repaired.text


def test_another_thread_goes_on_while_one_waits(notes: Path) -> None:
    template(notes, "note", "a note\n")
    turns = 0
    stop = threading.Event()

    def count() -> None:
        nonlocal turns
        while not stop.wait(0.01):
            turns += 1

    with m.Engine.open(notes) as engine:
        first = engine.read("note")
        thread = threading.Thread(target=count)
        thread.start()
        try:
            assert engine.wait("note", seen=first.version, timeout=1) is None
            counted = turns
        finally:
            stop.set()
            thread.join()
    # With a held interpreter lock the count is 0 or 1. A slow machine turns less often.
    assert counted > 5, counted


def test_eight_threads_use_one_engine(notes: Path) -> None:
    template(notes, "escalate", ASKS)
    with m.Engine.open(notes) as engine:
        got: list[object] = []

        def use(team: str) -> None:
            first = engine.read("escalate", team=team)
            same = engine.wait("escalate", {"team": team}, seen=first.version, timeout=0.5)
            got.append((team, f"Team: {team}" in first.text, same))

        threads = [
            threading.Thread(target=use, args=(("billing", "operations")[number % 2],))
            for number in range(8)
        ]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join(LIMIT)
    assert sorted(got) == [("billing", True, None)] * 4 + [("operations", True, None)] * 4


def test_each_call_after_a_close_is_refused(notes: Path) -> None:
    template(notes, "note", "a note\n")
    engine = m.Engine.open(notes)
    first = engine.read("note")
    ends: list[m.MdsError] = []

    def waits() -> None:
        try:
            engine.wait("note", seen=first.version, timeout=LIMIT)
        except m.MdsError as error:
            ends.append(error)

    thread = threading.Thread(target=waits)
    thread.start()
    time.sleep(0.3)

    began = time.monotonic()
    engine.close()
    engine.close()
    thread.join(LIMIT)

    assert time.monotonic() - began < 3
    assert [error.code for error in ends] == ["mds::engine_closed"]
    for call in (
        lambda: engine.read("note"),
        lambda: engine.wait("note"),
        lambda: engine.__enter__(),
    ):
        fails(m.MdsError, "mds::engine_closed", call)
    with m.Engine.open(notes) as held:
        pass
    fails(m.MdsError, "mds::engine_closed", lambda: held.read("note"))


def child(tmp_path: Path, script: str, *args: str) -> subprocess.Popen[str]:
    """A Python process that runs `script`, with the state folder of the test."""
    path = tmp_path / "child.py"
    path.write_text(textwrap.dedent(script), encoding="utf-8")
    return subprocess.Popen(
        [sys.executable, str(path), *args],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
    )


def output(process: subprocess.Popen[str]) -> tuple[int, str, str]:
    try:
        out, err = process.communicate(timeout=LIMIT)
    finally:
        if process.poll() is None:
            process.kill()
            process.communicate(timeout=LIMIT)
    return process.returncode, out, err


@pytest.mark.skipif(
    sys.platform not in ("linux", "darwin"),
    reason="this test counts the threads of a process on Linux and macOS only",
)
def test_a_close_ends_each_thread_of_the_engine(notes: Path, tmp_path: Path) -> None:
    template(notes, "note", "a note\n")
    process = child(
        tmp_path,
        """
        import os, subprocess, sys, time
        import markdown_script as m

        def threads():
            if sys.platform == "linux":
                return len(os.listdir("/proc/self/task"))
            listed = subprocess.run(["ps", "-M", "-p", str(os.getpid())],
                                    capture_output=True, text=True, check=True)
            return len(listed.stdout.splitlines()) - 1

        base = threads()
        engine = m.Engine.open(sys.argv[1])
        engine.read("note")
        open_ = threads()
        engine.close()
        end = time.monotonic() + 3
        while threads() > base and time.monotonic() < end:
            time.sleep(0.05)
        print(base, open_, threads())
        """,
        str(notes),
    )
    code, out, err = output(process)
    assert code == 0, err
    base, open_, closed = map(int, out.split())
    assert open_ > base, out
    assert closed == base, out


def held_request(cli: Path, notes: Path, tmp_path: Path, server: Server) -> None:
    """A page whose source hangs, with a stored yes and no program."""
    template(notes, "slow", server.page("/hang"))
    allow(cli, notes, tmp_path)


def test_a_drop_of_an_engine_with_a_request_that_hangs_returns_at_once(
    mds_cli: Path, notes: Path, tmp_path: Path, server: Server
) -> None:
    held_request(mds_cli, notes, tmp_path, server)
    engine = m.Engine.open(notes)
    assert engine.wait("slow", timeout=0.2) is None
    server.requested()

    began = time.monotonic()
    del engine

    assert time.monotonic() - began < 1


def test_a_process_ends_while_an_engine_that_nobody_closed_has_a_request(
    mds_cli: Path, notes: Path, tmp_path: Path, server: Server
) -> None:
    held_request(mds_cli, notes, tmp_path, server)
    process = child(
        tmp_path,
        """
        import sys, time
        import markdown_script as m

        engine = m.Engine.open(sys.argv[1])
        assert engine.wait("slow", timeout=0.2) is None
        print(time.time(), flush=True)
        """,
        str(notes),
    )
    code, out, err = output(process)
    ended = time.time()
    assert code == 0, err
    assert ended - float(out) < 3


# ── Signals ───────────────────────────────────────────────────────────────────

SIGNALLED = """
import signal, sys, time
import markdown_script as m

class Told(Exception):
    pass

def told(number, frame):
    raise Told

signal.signal(signal.SIGINT, signal.default_int_handler)
signal.signal(signal.SIGTERM, told)
folder = sys.argv[1]
{setup}
print("ready", flush=True)
try:
    {call}
except (KeyboardInterrupt, Told) as error:
    print(type(error).__name__, flush=True)
"""


def signalled(
    tmp_path: Path,
    folder: Path,
    setup: str,
    call: str,
    number: int,
    before: Callable[[], None] = lambda: None,
) -> str:
    """Run `call` in a child, send `number` while it waits, and return the name of the
    exception that ended it. The child ends in less than 3 s after the signal."""
    process = child(tmp_path, SIGNALLED.format(setup=setup, call=call), str(folder))
    try:
        assert process.stdout is not None
        ready = process.stdout.readline()
        assert ready == "ready\n", process.communicate(timeout=LIMIT)
        before()
        time.sleep(0.5)
        assert process.poll() is None, "the call ended before the signal"
        sent = time.monotonic()
        process.send_signal(number)
        code, out, err = output(process)
        took = time.monotonic() - sent
    finally:
        if process.poll() is None:
            process.kill()
            process.wait(timeout=LIMIT)
    assert code == 0, err
    assert took < 3, f"{took:.1f} s"
    return out.strip()


@pytest.mark.skipif(WINDOWS, reason=NO_SIGNAL)
@pytest.mark.parametrize(
    "number,name", [("SIGINT", "KeyboardInterrupt"), ("SIGTERM", "Told")]
)
def test_a_signal_ends_a_wait(notes: Path, tmp_path: Path, number: str, name: str) -> None:
    template(notes, "note", "a note\n")
    ended = signalled(
        tmp_path,
        notes,
        "engine = m.Engine.open(folder)\nfirst = engine.read('note')",
        "engine.wait('note', seen=first.version, timeout=60)",
        getattr(signal, number),
    )
    assert ended == name


@pytest.mark.skipif(WINDOWS, reason=NO_SIGNAL)
def test_a_signal_ends_a_read_of_a_source_that_hangs(
    mds_cli: Path, notes: Path, tmp_path: Path, server: Server
) -> None:
    held_request(mds_cli, notes, tmp_path, server)
    ended = signalled(
        tmp_path,
        notes,
        "",
        "m.read(folder + '/slow.md')",
        signal.SIGINT,
        server.requested,
    )
    assert ended == "KeyboardInterrupt"


@pytest.mark.skipif(WINDOWS, reason=NO_SIGNAL)
def test_a_signal_ends_a_close_that_waits_for_a_request(
    mds_cli: Path, notes: Path, tmp_path: Path, server: Server
) -> None:
    held_request(mds_cli, notes, tmp_path, server)
    ended = signalled(
        tmp_path,
        notes,
        "engine = m.Engine.open(folder)\nassert engine.wait('slow', timeout=0.2) is None",
        "engine.close()",
        signal.SIGINT,
        server.requested,
    )
    assert ended == "KeyboardInterrupt"


@pytest.mark.skipif(not hasattr(os, "fork"), reason="this system has no fork")
def test_each_call_in_a_fork_is_refused_and_the_fork_ends(
    notes: Path, tmp_path: Path
) -> None:
    template(notes, "note", "a note\n")
    process = child(
        tmp_path,
        """
        import os, sys, time, warnings
        import markdown_script as m

        warnings.simplefilter("ignore", DeprecationWarning)
        engine = m.Engine.open(sys.argv[1])
        first = engine.read("note")
        forked = os.fork()
        if forked == 0:
            for call in (lambda: engine.read("note"), lambda: engine.wait("note"),
                         lambda: engine.close(), lambda: engine.__enter__()):
                began = time.monotonic()
                try:
                    call()
                    print("no error")
                except m.MdsError as error:
                    print(error.code, time.monotonic() - began < 1)
            sys.exit(0)
        end = time.monotonic() + 20
        while True:
            done, status = os.waitpid(forked, os.WNOHANG)
            if done:
                break
            if time.monotonic() > end:
                os.kill(forked, 9)
                sys.exit("the fork did not end")
            time.sleep(0.05)
        print("fork ended", os.waitstatus_to_exitcode(status))
        print(engine.read("note") == first)
        engine.close()
        """,
        str(notes),
    )
    code, out, err = output(process)
    assert code == 0, err
    assert out.splitlines() == ["mds::engine_forked True"] * 4 + ["fork ended 0", "True"], err


@pytest.mark.skipif(not hasattr(os, "fork"), reason="this system has no fork")
def test_a_fork_in_a_with_block_ends_with_its_own_exit(
    notes: Path, tmp_path: Path
) -> None:
    template(notes, "note", "a note\n")
    process = child(
        tmp_path,
        """
        import os, sys, time, warnings
        import markdown_script as m

        warnings.simplefilter("ignore", DeprecationWarning)

        def code_of(forked):
            end = time.monotonic() + 20
            while True:
                done, status = os.waitpid(forked, os.WNOHANG)
                if done:
                    return os.waitstatus_to_exitcode(status)
                if time.monotonic() > end:
                    os.kill(forked, 9)
                    sys.exit("the fork did not end")
                time.sleep(0.05)

        with m.Engine.open(sys.argv[1]) as engine:
            forked = os.fork()
            if forked == 0:
                sys.exit(0)
            print("exit", code_of(forked), flush=True)

        try:
            with m.Engine.open(sys.argv[1]) as engine:
                forked = os.fork()
                if forked == 0:
                    raise KeyError("of the child")
                print("raise", code_of(forked), flush=True)
                print(engine.read("note").state)
        except KeyError:
            os._exit(7)

        # The block of the parent closed its engine.
        try:
            engine.read("note")
        except m.MdsError as error:
            print(error.code)
        """,
        str(notes),
    )
    code, out, err = output(process)
    assert code == 0, err
    assert out.splitlines() == ["exit 0", "raise 7", "now", "mds::engine_closed"], err


# ── The documents ─────────────────────────────────────────────────────────────


def first_example() -> str:
    """The first Python block of the README section about live pages."""
    text = README.read_text(encoding="utf-8")
    section = text.split("\n## Read a live page\n", 1)[1]
    return section.split("```python\n", 1)[1].split("\n```", 1)[0]


@pytest.mark.skipif(WINDOWS, reason="the examples are not tried on Windows")
def test_the_demo_of_the_examples_reads_a_live_page() -> None:
    demo = README.parents[2] / "examples" / "python" / "demo.py"
    ended = subprocess.run(
        [sys.executable, str(demo)],
        capture_output=True,
        text=True,
        encoding="utf-8",
        timeout=LIMIT,
        check=False,
    )
    assert ended.returncode == 0, ended.stderr
    assert "Call Ana on ext. 204." in ended.stdout


def test_the_document_of_the_libraries_holds_the_first_example_of_the_readme() -> None:
    libraries = README.parents[2] / "docs" / "libraries.md"
    assert f"```python\n{first_example()}\n```" in libraries.read_text(encoding="utf-8")


def test_the_first_example_of_the_readme_runs_against_a_started_folder(
    mds_cli: Path, notes: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    page = "---\nask:\n  team: [billing, operations]\n---\nNotes of {{ask.team}}.\n"
    template(notes, "escalate", page)
    checked = first_example() + "\nassert later is not None and later.version != first.version\n"
    monkeypatch.chdir(tmp_path)
    with program(mds_cli, notes, tmp_path):
        process = child(tmp_path, checked)
        try:
            # A change while the example waits ends its wait.
            end = time.monotonic() + LIMIT
            changes = 0
            while process.poll() is None and time.monotonic() < end:
                time.sleep(1)
                changes += 1
                template(notes, "escalate", page + f"Change {changes}.\n")
        finally:
            code, out, err = output(process)
    assert code == 0, err
    assert "Notes of operations." in out
