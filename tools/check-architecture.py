"""Check production crate boundaries without resolving or downloading dependencies."""
import json
import re
import subprocess
from pathlib import Path

root = Path(__file__).resolve().parents[1]
metadata = subprocess.check_output(
    ["cargo", "metadata", "--no-deps", "--locked", "--format-version", "1"], cwd=root
)
errors = []
for package in json.loads(metadata)["packages"]:
    name = package["name"]
    crate = Path(package["manifest_path"]).parent
    for dep in package["dependencies"]:
        if dep["kind"] is not None:
            continue
        if name not in {"stagecoach-cli", "stagecoach-mcp"} and dep["name"] in {
            "tokio", "axum", "rmcp", "stagecoach-cli", "stagecoach-mcp"
        }:
            errors.append(f"{name}: keep {dep['name']} at the application boundary")
        if name in {"stagecoach-calendula", "stagecoach-himalaya"} and dep["name"] in {
            "stagecoach-store", "stagecoach-journal", "stagecoach-matters", "stagecoach-sync"
        }:
            errors.append(f"{name}: backend adapter depends on application crate {dep['name']}")
        if name == "stagecoach-matters" and dep["name"] in {"rusqlite", "stagecoach-store"}:
            errors.append(f"{name}: domain logic depends on concrete persistence {dep['name']}")
        if name == "stagecoach-store" and dep["name"].startswith("stagecoach-") and dep["name"] != "stagecoach-types":
            errors.append(f"{name}: persistence depends on application crate {dep['name']}")
        if name in {"stagecoach-types", "stagecoach-process"} and dep["name"].startswith("stagecoach-"):
            errors.append(f"{name}: leaf crate depends on {dep['name']}")

    # Cargo cannot see a dependency introduced by compiling a sibling's source.
    for source in (crate / "src").rglob("*.rs"):
        for match in re.finditer(r'#\s*\[\s*path\s*=\s*"([^"]+)"\s*\]', source.read_text()):
            if not (source.parent / match[1]).resolve().is_relative_to(crate):
                errors.append(f"{source.relative_to(root)}: declare a Cargo dependency for {match[1]}")

if errors:
    raise SystemExit("\n".join(errors))
