#!/bin/sh
set -eu
if [ "$#" -ne 2 ]; then
    echo "Usage: $0 <mcp-url> <out-dir>" >&2
    exit 2
fi
source_dir=$(CDPATH='' cd -- "$(dirname -- "$0")/../plugin" && pwd)
python3 - "$source_dir" "$1" "$2" <<'PY'
import json
import shutil
import sys
from pathlib import Path
from urllib.parse import urlsplit

source, url, destination = sys.argv[1:]
endpoint = urlsplit(url)
if (endpoint.scheme not in {"http", "https"} or not endpoint.hostname
        or endpoint.username is not None or endpoint.query or endpoint.fragment):
    sys.exit("Use a plain HTTP(S) MCP endpoint: no credentials, query or fragment.")
out = Path(destination).resolve()
if out.is_relative_to(Path(source)):
    sys.exit("Choose an output directory outside the plugin sources.")
out.mkdir(parents=True, exist_ok=True)
if any(out.iterdir()):
    sys.exit("Choose an empty output directory for the package.")
shutil.copytree(source, out, dirs_exist_ok=True)
shutil.copy2(Path(source).parent / "LICENSE", out / "LICENSE")
for filename, transport in [("mcp.json", "streamable-http"), (".mcp.json", "http")]:
    config = {"mcpServers": {"stagecoach": {"type": transport, "url": url}}}
    if filename == "mcp.json":
        config["$schema"] = "https://agent-plugins.org/schemas/1.0.0/mcp.schema.json"
    (out / filename).write_text(json.dumps(config, indent=2) + "\n", encoding="utf-8")
PY
