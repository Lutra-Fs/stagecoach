#!/bin/sh
# Scan the release working tree, including new files waiting to be staged.
set -eu
cd "$(dirname "$0")/.."
exec python3 - <<'PY'
import os
import re
import subprocess
from pathlib import Path

# Character classes keep these patterns from matching their own source.
markers = re.compile(
    r"[l]utra|[o]racle-arm|/[h]ome/ubuntu|/[m]nt/volume1|"
    r"[b]o-admin|[b]o-waiting|\b[B]o\b|[a]lma|[w]esternsydney|[f]astmail", re.I
)
address = re.compile(
    r"""(?:"(?:[^"\\]|\\.)+"|[\w.!#$%&'*+/=?^`{|}~-]+)@"""
    r"([\w-]+(?:\.[\w-]+)+|\[(?:[\d.]+|IPv6:[a-f\d:.]+)\])", re.I
)
example = re.compile(r"(?:[\w-]+\.)*example\.[\w-]+|.+\.(?:test|invalid)", re.I)

paths = subprocess.check_output(
    ["git", "ls-files", "--cached", "--others", "--exclude-standard", "-z"]
)
failed = False
for raw in paths.split(b"\0"):
    if not raw:
        continue
    path = Path(os.fsdecode(raw))
    if path.is_symlink():
        content = os.readlink(path)
    elif path.exists():
        content = path.read_bytes().decode("utf-8", errors="replace")
    else:
        continue  # A tracked file deleted from this working tree.
    for number, line in enumerate(content.splitlines(), 1):
        hits = [m.group() for m in markers.finditer(line)]
        hits.extend(m.group() for m in address.finditer(line) if not example.fullmatch(m[1]))
        for hit in hits:
            print(f"{path}:{number}: {hit}")
            failed = True
raise SystemExit(int(failed))
PY
