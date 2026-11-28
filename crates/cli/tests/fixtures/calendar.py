#!/usr/bin/env python3
"""Stateful item fixture for live enumeration, conditional update and read-back."""
import json
from pathlib import Path
import sys

path = Path("calendar.json")
items = json.loads(path.read_text())
args = sys.argv[1:]
calendar = next((a.split("=", 1)[1] for a in args if a.startswith("--calendar=")), None)

if "caldav" in args and "list" in args:
    result = {"calendars": [{"id": name, "name": name} for name in items]}
elif "item" in args and "list" in args:
    assert "--page-size=0" in args
    result = {"items": [dict(row, contents=list(row["contents"].encode())) for row in items[calendar]]}
elif "event" in args and "read" in args:
    result = {"contents": "", "events": []}
else:
    object_id = args[args.index("--") + 1]
    row = next(row for row in items[calendar] if row["id"] == object_id)
    if "read" in args:
        result = dict(row)
        if Path("simulate-conflict").exists():
            result["etag"] = "changed-on-phone"
    elif "update" in args:
        assert "--if-match=" + row["etag"] in args
        row.update(contents=args[-1], etag=row["etag"] + "x")
        path.write_text(json.dumps(items))
        result = {"id": object_id}
    else:
        raise ValueError(args)
print(json.dumps(result))
