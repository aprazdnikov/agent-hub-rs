"""Audit trusted release binaries without entering their main functions."""
import os
from pathlib import Path
import re
import subprocess
import sys

LOADER = "/lib64/ld-linux-x86-64.so.2"


def output(*args):
    result = subprocess.run(args, capture_output=True, text=True, env={
        "PATH": os.environ["PATH"], "LC_ALL": "C",
    })
    # The glibc loader can report a missing symbol version and still return 0.
    if result.returncode or result.stderr or "not found" in result.stdout:
        raise SystemExit(f"{args}: exit {result.returncode}\n{result.stderr}{result.stdout}")
    return result.stdout


def audit(path):
    header = output("readelf", "-Wh", str(path.resolve()))
    if not (re.search(r"Class:\s+ELF64", header) and
            re.search(r"Machine:\s+Advanced Micro Devices X86-64", header)):
        raise SystemExit(f"{path}: expected x86_64 ELF")
    info = output("readelf", "-WV", str(path.resolve()))
    names = re.findall(r"Name: GLIBC_(\S+)", info.partition("Version needs section")[2])
    if not names or any(not re.fullmatch(r"\d+(?:\.\d+)+", n) for n in names):
        raise SystemExit(f"{path}: invalid or missing GLIBC requirements: {names}")
    minimum = max(tuple(map(int, n.split("."))) for n in names)
    print(f"{path}: GLIBC_{'.'.join(map(str, minimum))}")
    if minimum > (2, 35):
        raise SystemExit(f"{path}: exceeds Ubuntu 22.04 GLIBC_2.35")
    libraries = output(LOADER, "--list", str(path.resolve()))
    if "libc.so.6 => /" not in libraries:
        raise SystemExit(f"{path}: unresolved libc\n{libraries}")
    print(libraries, end="")


def main(root):
    count = 0
    for path in sorted(root.rglob("*")) if root.is_dir() else [root]:
        if path.is_file() and not path.is_symlink():
            with path.open("rb") as stream:
                if stream.read(4) == b"\x7fELF":
                    audit(path)
                    count += 1
    if not count:
        raise SystemExit(f"{root}: no ELF files")


if __name__ == "__main__":
    main(Path(sys.argv[1]))
