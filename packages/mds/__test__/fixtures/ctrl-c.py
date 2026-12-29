"""Run a command in a new terminal and press Ctrl-C when it says "ready".

Usage: python3 ctrl-c.py <program> [arguments...]

Writes what the terminal showed and exits with the code of the command.
"""

import os
import pty
import select
import signal
import sys
import time

LIMIT_SECONDS = 20

pid, terminal = pty.fork()
if pid == 0:
    os.execv(sys.argv[1], sys.argv[1:])

shown = b""
pressed = False
deadline = time.monotonic() + LIMIT_SECONDS
while time.monotonic() < deadline:
    if not select.select([terminal], [], [], 0.1)[0]:
        continue
    try:
        chunk = os.read(terminal, 4096)
    except OSError:
        # Linux reports the closed terminal as an error.
        chunk = b""
    if not chunk:
        break
    shown += chunk
    if not pressed and b"ready" in shown:
        os.write(terminal, b"\x03")
        pressed = True
else:
    os.killpg(pid, signal.SIGKILL)

code = os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1])
sys.stdout.buffer.write(shown)
sys.exit(code if code >= 0 else 128 - code)
