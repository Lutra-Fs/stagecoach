#!/usr/bin/env python3
"""Local fake for both the pinned Himalaya REPL and one-shot grammar."""
import json
from pathlib import Path
import shlex
import sys


def execute(args):
    with Path("calls").open("a") as output:
        output.write(" ".join(args) + "\n")
    def option(name, default):
        return next((arg.split("=", 1)[1] for arg in args if arg.startswith(name + "=")), default)
    if "envelope" in args and "list" in args:
        folder = option("--mailbox", "Inbox")
        if Path("locations.json").exists():
            locations = json.loads(Path("locations.json").read_text())
            result = json.loads(Path("envelopes.json").read_text())
            result["envelopes"] = [row for row in result["envelopes"] if locations[row["id"]] == folder]
            result["total"] = len(result["envelopes"])
        else:
            location = Path("location").read_text() if Path("location").exists() else "Inbox"
            result = json.loads(Path("envelopes.json").read_text()) if folder == location else {"envelopes": [], "errors": [], "total": 0, "nextPage": None}
    elif "message" in args and "read" in args:
        result = json.loads(Path("message.json").read_text())
    elif "message" in args and "move" in args:
        if Path("locations.json").exists():
            locations = json.loads(Path("locations.json").read_text())
            for uid in args[args.index("--") + 1:]:
                assert locations[uid] == option("--from", "Inbox")
                locations[uid] = option("--to", "Archive")
            Path("locations.json").write_text(json.dumps(locations))
        else:
            Path("location").write_text(option("--to", "Archive"))
        result = {"count": len(args) - args.index("--") - 1, "queued": False, "errors": []}
    else:
        result = {"code": "unsupported", "error": "unexpected fake command"}
    print(json.dumps(result), flush=True)


args = sys.argv[1:]
if "repl" in args:
    for line in sys.stdin:
        execute(args[:-1] + shlex.split(line))
else:
    execute(args)
