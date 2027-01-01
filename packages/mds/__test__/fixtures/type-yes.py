"""Run a command in a pseudo terminal and type `y`, as a person gives a yes.

For live.spec.mjs: `python3 -I type-yes.py <command> ...`. The command is killed at
the time limit.

On Windows the command gets a console of its own, and a second run of this script,
`--console <pid>`, attaches to that console and types there.
"""

import os
import select
import subprocess
import sys
import time

LIMIT = 30.0
WINDOWS = sys.platform == "win32"


def type_in_console(pid: int) -> int:
    """Type `y` and Enter in the console of the process `pid` (Windows)."""
    import ctypes
    from ctypes import wintypes

    class Key(ctypes.Structure):
        _fields_ = [("down", wintypes.BOOL), ("repeat", wintypes.WORD),
                    ("virtual", wintypes.WORD), ("scan", wintypes.WORD),
                    ("char", wintypes.WCHAR), ("control", wintypes.DWORD)]

    class Record(ctypes.Structure):
        _fields_ = [("kind", wintypes.WORD), ("key", Key)]

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.FreeConsole()
    for _ in range(200):
        if kernel.AttachConsole(pid):
            break
        time.sleep(0.05)
    else:
        return 2
    kernel.CreateFileW.restype = wintypes.HANDLE
    console = kernel.CreateFileW("CONIN$", 0xC0000000, 3, None, 3, 0, None)
    typed = [(down, virtual, char) for virtual, char in ((0x59, "y"), (0x0D, "\r"))
             for down in (1, 0)]
    records = (Record * len(typed))(*[Record(1, Key(down, 1, virtual, 0, char, 0))
                                      for down, virtual, char in typed])
    written = wintypes.DWORD()
    done = kernel.WriteConsoleInputW(wintypes.HANDLE(console), records, len(records),
                                     ctypes.byref(written))
    return 0 if done else 3


def in_new_console(command: list[str]) -> int:
    process = subprocess.Popen(command, creationflags=subprocess.CREATE_NEW_CONSOLE)
    try:
        helper = [sys.executable, "-I", __file__, "--console", str(process.pid)]
        subprocess.run(helper, check=True, timeout=LIMIT)
        return process.wait(timeout=LIMIT)
    finally:
        if process.poll() is None:
            process.kill()
            process.wait(timeout=LIMIT)


def in_pseudo_terminal(command: list[str]) -> int:
    master, slave = os.openpty()
    process = subprocess.Popen(command, stdin=slave, stdout=subprocess.DEVNULL, stderr=slave)
    os.close(slave)
    said = b""
    try:
        os.write(master, b"y\n")
        end = time.monotonic() + LIMIT
        while process.poll() is None and time.monotonic() < end:
            if select.select([master], [], [], 0.05)[0]:
                try:
                    said += os.read(master, 4096)
                except OSError:
                    break  # The program closed its terminal.
        code = process.wait(timeout=LIMIT)
    finally:
        if process.poll() is None:
            process.kill()
            process.wait(timeout=LIMIT)
        os.close(master)
    sys.stderr.write(said.decode(errors="replace"))
    return code


def main(arguments: list[str]) -> int:
    if not WINDOWS:
        return in_pseudo_terminal(arguments)
    if arguments[0] == "--console":
        return type_in_console(int(arguments[1]))
    return in_new_console(arguments)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
