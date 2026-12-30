"""Run a command in a pseudo terminal and type `y`, as a person gives a yes.

For live.spec.mjs, on Linux and macOS: `python3 -I type-yes.py <command> ...`. The
command is killed at the time limit.
"""

import os
import select
import subprocess
import sys
import time

LIMIT = 30.0


def main(command: list[str]) -> int:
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


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
