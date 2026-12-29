"""The Python half of the install test of the release.

It installs the one wheel of a folder in a new virtual environment, with no
package index, and runs the `mds` command of that install. It needs only the
standard library, so that it also runs in a small Python container.

Usage:
    python scripts/install-test.py <folder of the .whl file> <program of build-program>

Exit codes: 0 when each check passed, 1 when one failed.
"""

import subprocess
import sys
import tempfile
from pathlib import Path

TIMEOUT = 180
TEMPLATE = "---\nplace: install\n---\nHello from the {{place}} test.\n"
PAGE = "---\nplace: install\n---\nHello from the install test.\n"


def check(condition: bool, message: str) -> None:
    if not condition:
        sys.exit(f"install test FAILED: {message}")


def run(*command: object, cwd: Path) -> str:
    done = subprocess.run(
        [str(part) for part in command], cwd=cwd, capture_output=True, text=True, timeout=TIMEOUT
    )
    check(done.returncode == 0, f"{command[0]} ended with {done.returncode}:\n{done.stdout}{done.stderr}")
    return done.stdout


def main(folder: str, program: str) -> None:
    wheels = list(Path(folder).resolve().glob("*.whl"))
    check(len(wheels) == 1, f"expected one .whl file in {folder}, found {len(wheels)}")
    wheel = wheels[0]
    built = Path(program).read_bytes()
    with tempfile.TemporaryDirectory(prefix="mds-install-") as temp:
        root = Path(temp)
        run(sys.executable, "-m", "venv", root / "venv", cwd=root)
        windows = sys.platform == "win32"
        scripts = root / "venv" / ("Scripts" if windows else "bin")
        python = scripts / ("python.exe" if windows else "python")
        mds = scripts / ("mds.exe" if windows else "mds")
        check(not mds.exists(), "the new environment already has mds")
        run(python, "-m", "pip", "install", "--no-index", "--quiet", wheel, cwd=root)

        # Byte for byte the program of this release, so no other package can pass.
        check(mds.is_file(), "the wheel installed no mds command")
        check(mds.read_bytes() == built, f"{mds} is not the program of build-program")

        version = wheel.name.split("-")[1]
        reported = run(mds, "--version", cwd=root).strip()
        check(reported == f"mds {version}", f"mds --version gave {reported!r}")

        (root / "main.mds").write_text(TEMPLATE, encoding="utf-8", newline="\n")
        page = run(mds, "build", "main.mds", "-o", "-", cwd=root)
        check(page == PAGE, f"mds build gave {page!r}")
    print(f"the wheel installs mds {version}, and it runs and builds")


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit("usage: install-test.py <folder of the .whl file> <program>")
    main(sys.argv[1], sys.argv[2])
