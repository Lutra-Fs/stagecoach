"""Check production crate boundaries, sync invariants, and workspace hygiene."""
import json
import re
import subprocess
import tomllib
from pathlib import Path

ASYNC_BOUNDARY_CRATES = {"stagecoach-cli", "stagecoach-mcp"}
FORBIDDEN_CORE_DEPS = {
    "tokio",
    "axum",
    "rmcp",
    "reqwest",
    "futures",
    "futures-util",
    "async-trait",
    "hyper",
    "tower",
    "stagecoach-cli",
    "stagecoach-mcp",
}
SANDBOX_ALLOWED_DEPS = {"rquickjs", "serde", "serde_json"}
ADAPTER_FORBIDDEN_DEPS = {
    "stagecoach-store",
    "stagecoach-journal",
    "stagecoach-matters",
    "stagecoach-sync",
    "stagecoach-judge",
    "stagecoach-notify",
}

ASYNC_SYNTAX = re.compile(r"\basync\s+(?:fn\b|move\b|\{)|\.await\b")
IMPLICIT_SQLITE_TX = re.compile(r"\.(?:unchecked_)?transaction\s*\(")
CALENDAR_DELETE_CALL = re.compile(r"\.delete\s*\(")
HIMALAYA_SEEN_FLAG = re.compile(r'"--seen"')


def strip_rust_comments_and_strings(source: str, keep_strings: bool = False) -> str:
    """Strip Rust comments (and optionally string literals) so source scans stay accurate."""
    out = []
    i = 0
    n = len(source)
    block_depth = 0
    while i < n:
        if block_depth > 0:
            if source.startswith("/*", i):
                block_depth += 1
                i += 2
            elif source.startswith("*/", i):
                block_depth -= 1
                i += 2
            else:
                if source[i] == "\n":
                    out.append("\n")
                i += 1
            continue
        if source.startswith("//", i):
            end = source.find("\n", i)
            if end == -1:
                break
            out.append("\n")
            i = end + 1
            continue
        if source.startswith("/*", i):
            block_depth = 1
            i += 2
            continue
        # Raw strings: r"...", r#"..."#, br#"..."#
        raw_match = re.match(r'(?:b?r)(#*)"', source[i:])
        if raw_match:
            hashes = raw_match.group(1)
            start = i
            i += raw_match.end()
            closing = '"' + hashes
            end = source.find(closing, i)
            if end == -1:
                i = n
            else:
                i = end + len(closing)
            if keep_strings:
                out.append(source[start:i])
            else:
                out.append(" " + "\n" * source[start:i].count("\n"))
            continue
        # Normal / byte strings: "...", b"..."
        if source[i] == '"' or (source.startswith('b"', i)):
            start = i
            i += 2 if source[i] == "b" else 1
            while i < n:
                if source[i] == "\\":
                    i += 2
                    continue
                if source[i] == '"':
                    i += 1
                    break
                i += 1
            if keep_strings:
                out.append(source[start:i])
            else:
                out.append(" " + "\n" * source[start:i].count("\n"))
            continue
        # Char literals: 'a', '\n', '\'' (skip lifetimes like 'a or 'static)
        if source[i] == "'":
            char_match = re.match(r"'(?:\\.|[^'\\\n])'", source[i:])
            if char_match:
                i += char_match.end()
                out.append(" ")
                continue
        out.append(source[i])
        i += 1
    return "".join(out)


def strip_cfg_test_tail(source: str) -> str:
    """Exclude inline `#[cfg(test)] mod ...` tails from production source checks."""
    match = re.search(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]\s*mod\b", source)
    return source[: match.start()] if match else source


def check_source_invariants(name: str, rel: str, text: str) -> list[str]:
    errors = []
    prod = strip_cfg_test_tail(text)
    code = strip_rust_comments_and_strings(prod, keep_strings=False)
    code_with_strings = strip_rust_comments_and_strings(prod, keep_strings=True)

    if name not in ASYNC_BOUNDARY_CRATES and ASYNC_SYNTAX.search(code):
        errors.append(f"{rel}: async syntax belongs only in stagecoach-cli or stagecoach-mcp")

    if name == "stagecoach-store" and not rel.endswith("/tests.rs"):
        if IMPLICIT_SQLITE_TX.search(code):
            errors.append(
                f"{rel}: use write_transaction (TransactionBehavior::Immediate) "
                "or explicit TransactionBehavior::Deferred for read-only snapshots"
            )

    if (name == "stagecoach-matters" or rel == "crates/sync/src/matters.rs") and CALENDAR_DELETE_CALL.search(code):
        errors.append(
            f"{rel}: matters must never delete a to-do; mark CANCELLED via conditional update"
        )

    if name == "stagecoach-himalaya" and HIMALAYA_SEEN_FLAG.search(code_with_strings):
        errors.append(f"{rel}: himalaya production code must never pass --seen")

    return errors


def check_workspace_dependencies(root: Path, packages: list[dict]) -> list[str]:
    """Ensure [workspace.dependencies] only holds dependencies actually shared by >=2 crates."""
    errors = []
    root_manifest = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    ws_deps = root_manifest.get("workspace", {}).get("dependencies", {})
    if not ws_deps:
        return errors

    usage: dict[str, set[str]] = {dep: set() for dep in ws_deps}
    for package in packages:
        manifest = tomllib.loads(Path(package["manifest_path"]).read_text(encoding="utf-8"))
        for section in ("dependencies", "dev-dependencies", "build-dependencies"):
            for dep_name, spec in manifest.get(section, {}).items():
                if dep_name in usage and isinstance(spec, dict) and spec.get("workspace") is True:
                    usage[dep_name].add(package["name"])

    for dep, crates in sorted(usage.items()):
        if len(crates) < 2:
            errors.append(
                f"Cargo.toml: [workspace.dependencies].{dep} is used by {len(crates)} crate(s) "
                f"({sorted(crates)}); declare crate-specific dependencies in the crate that uses them"
            )
    return errors


def check_repo(root: Path) -> list[str]:
    metadata = subprocess.check_output(
        ["cargo", "metadata", "--no-deps", "--locked", "--format-version", "1"], cwd=root
    )
    packages = json.loads(metadata)["packages"]
    errors = []
    for package in packages:
        name = package["name"]
        crate = Path(package["manifest_path"]).parent
        for dep in package["dependencies"]:
            if dep["kind"] is not None:
                continue
            if name not in ASYNC_BOUNDARY_CRATES and dep["name"] in FORBIDDEN_CORE_DEPS:
                errors.append(f"{name}: keep {dep['name']} at the application boundary")
            if name == "stagecoach-sandbox" and dep["name"] not in SANDBOX_ALLOWED_DEPS:
                errors.append(
                    f"{name}: sandbox direct dependency {dep['name']} violates isolation "
                    f"(allowed: {sorted(SANDBOX_ALLOWED_DEPS)})"
                )
            if name in {"stagecoach-calendula", "stagecoach-himalaya"} and dep["name"] in ADAPTER_FORBIDDEN_DEPS:
                errors.append(f"{name}: backend adapter depends on application crate {dep['name']}")
            if name == "stagecoach-matters" and dep["name"] in {"rusqlite", "stagecoach-store"}:
                errors.append(f"{name}: domain logic depends on concrete persistence {dep['name']}")
            if name == "stagecoach-store" and dep["name"].startswith("stagecoach-") and dep["name"] != "stagecoach-types":
                errors.append(f"{name}: persistence depends on application crate {dep['name']}")
            if name in {"stagecoach-types", "stagecoach-process"} and dep["name"].startswith("stagecoach-"):
                errors.append(f"{name}: leaf crate depends on {dep['name']}")

        # Cargo cannot see a dependency introduced by compiling a sibling's source.
        for source in (crate / "src").rglob("*.rs"):
            text = source.read_text(encoding="utf-8")
            rel = source.relative_to(root).as_posix()
            for match in re.finditer(r'#\s*\[\s*path\s*=\s*"([^"]+)"\s*\]', text):
                if not (source.parent / match[1]).resolve().is_relative_to(crate):
                    errors.append(f"{rel}: declare a Cargo dependency for {match[1]}")
            errors.extend(check_source_invariants(name, rel, text))

    errors.extend(check_workspace_dependencies(root, packages))
    return errors


if __name__ == "__main__":
    root = Path(__file__).resolve().parents[1]
    errors = check_repo(root)
    if errors:
        raise SystemExit("\n".join(errors))
