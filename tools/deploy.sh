#!/bin/bash
# Deploy one committed revision of stagecoach to production and restart only stagecoach-mcp.service.
#   tools/deploy.sh            deploy HEAD of this checkout (clean tree; the mcp and web tests must pass)
#   tools/deploy.sh <rev>      deploy another commit; to roll back, deploy the previous one (old binaries are kept)
# Example: STAGECOACH_PREFIX=/opt/stagecoach STAGECOACH_MCP_URL=https://mail.example.test/mcp tools/deploy.sh
# Never touched: stagecoach.toml, the database, state/, skill/, tools/, Traefik. Stops if the database schema changes:
# such a deploy needs DB_BACKUP=<dir> holding a fresh, intact stagecoach.sqlite3.backup.
set -euo pipefail
REPO=$(cd "$(dirname "$0")/.." && pwd); REV=${1:-HEAD}
# targets live in the mbx shared cache (read-only hardlinked artifacts): build through mbx when it is installed
CARGO=$(command -v mbx || echo cargo)
# Every core builds unless the operator says otherwise.
CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-$(nproc)}
PROD=${STAGECOACH_PREFIX:?Set STAGECOACH_PREFIX to the installation directory}
URL=${STAGECOACH_MCP_URL:?Set STAGECOACH_MCP_URL to the public MCP endpoint}
say() { echo "$(date +%H:%M:%S) $*"; }
cd "$REPO"
sha=$(git rev-parse "$REV"); live=$(readlink "$PROD/bin/stagecoach" | sed 's/^stagecoach-//')
[ "$sha" != "$live" ] || { say "already live: ${sha:0:7}"; exit 0; }
# The schema gate. Only executable DDL in production code counts: CREATE TABLE, ALTER TABLE,
# DROP TABLE or user_version anywhere under crates/ (schema.rs included). Comments, test
# fixtures (tests.rs, tests/ and testing.rs, and anything inside a #[cfg(test)] item) and
# additive CREATE INDEX IF NOT EXISTS statements, which every open applies idempotently,
# change nothing a backup has to protect.
DDL='CREATE[[:space:]]+TABLE|ALTER[[:space:]]+TABLE|DROP[[:space:]]+TABLE|user_version'
EXCLUDES=(':(exclude)**/tests.rs' ':(exclude)**/tests/**' ':(exclude)**/testing.rs')
# Line ranges "start,end" of the #[cfg(test)] items of a file read from stdin.
test_ranges() {
  awk '
    /^[ \t]*#\[cfg\(test\)\]/ { pending = 1; next }
    pending && /^[ \t]*#\[/ { next }
    pending && index($0, "{") {
      pending = 0; start = NR; depth = gsub(/\{/, "{") - gsub(/\}/, "}")
      if (depth <= 0) print start "," NR; else inblock = 1
      next
    }
    pending { pending = 0 }
    inblock {
      depth += gsub(/\{/, "{") - gsub(/\}/, "}")
      if (depth <= 0) { print start "," NR; inblock = 0 }
    }'
}
# Exit 0 when the diff of one file changes executable DDL outside test code.
file_changes_ddl() {  # live target path
  local old_ranges new_ranges
  old_ranges=$(git show "$1:$3" 2>/dev/null | test_ranges | tr '\n' ' ')
  new_ranges=$(git show "$2:$3" 2>/dev/null | test_ranges | tr '\n' ' ')
  git diff -U0 --no-color "$1" "$2" -- "$3" | awk -v ddl="$DDL" -v old="$old_ranges" -v new="$new_ranges" '
    function inside(list, n,    k, count, ranges, r) {
      count = split(list, ranges, " ")
      for (k = 1; k <= count; k++) { split(ranges[k], r, ","); if (n >= r[1] && n <= r[2]) return 1 }
      return 0
    }
    function ddl_line(text) {
      sub(/^[ \t]+/, "", text)
      return text !~ /^(\/\/|--|\/\*|\*)/ && text ~ ddl
    }
    /^\+\+\+ / || /^--- / { next }
    /^@@ / {
      if (match($0, /-[0-9]+(,[0-9]+)?/)) { split(substr($0, RSTART + 1, RLENGTH - 1), h, ","); old_n = h[1] }
      if (match($0, /\+[0-9]+(,[0-9]+)?/)) { split(substr($0, RSTART + 1, RLENGTH - 1), h, ","); new_n = h[1] }
      next
    }
    /^-/ { if (!inside(old, old_n) && ddl_line(substr($0, 2))) found = 1; old_n++; next }
    /^\+/ { if (!inside(new, new_n) && ddl_line(substr($0, 2))) found = 1; new_n++; next }
    END { exit found ? 0 : 1 }'
}
schema_changed() {  # live target
  local path
  while IFS= read -r path; do
    if file_changes_ddl "$1" "$2" "$path"; then return 0; fi
  done < <(git diff --name-only -G"$DDL" "$1" "$2" -- crates "${EXCLUDES[@]}")
  return 1
}
if schema_changed "$live" "$sha"; then
  b=${DB_BACKUP:-}/stagecoach.sqlite3.backup
  if [ -n "${DB_BACKUP:-}" ] && [ -f "$b" ] && [ $(( $(date +%s) - $(stat -c %Y "$b") )) -lt 1800 ] &&
     [ "$(sqlite3 "$b" 'PRAGMA integrity_check;')" = ok ]; then
    say "schema change ${live:0:7}..${sha:0:7}: backup $b is fresh and intact, continuing"
  else
    say "STOP: ${live:0:7}..${sha:0:7} changes the database schema; back up $PROD/stagecoach.sqlite3 (sqlite3 .backup) into a directory as stagecoach.sqlite3.backup within 30 minutes, then rerun with DB_BACKUP=<that directory>"; exit 1
  fi
fi

free=$(df --output=avail -k / | tail -1); [ "$free" -gt 3000000 ] || { say "STOP: less than 3 GB free on /"; exit 1; }

src=$REPO
if [ "$REV" = HEAD ]; then
  [ -z "$(git status --porcelain)" ] || { say "STOP: uncommitted changes; commit first"; exit 1; }
  CARGO_BUILD_JOBS="$CARGO_BUILD_JOBS" $CARGO test -q -p stagecoach-mcp >/dev/null 2>&1 || { say "STOP: mcp tests fail"; exit 1; }
  npm test --prefix web >/dev/null 2>&1 || { say "STOP: web tests fail"; exit 1; }
else  # build an older commit in a throwaway worktree that shares the target dir
  src=$(mktemp -d); trap 'git -C "$REPO" worktree remove --force "$src" 2>/dev/null || true' EXIT
  git worktree add -q --detach "$src" "$sha"
fi
say "building ${sha:0:7} (live: ${live:0:7})"
(cd "$src" && CARGO_TARGET_DIR=$REPO/target CARGO_BUILD_JOBS="$CARGO_BUILD_JOBS" $CARGO build -q --release -p stagecoach-cli --bin stagecoach)
bin=$PROD/bin/stagecoach-$sha
install -m 0750 "$REPO/target/release/stagecoach" "$bin.new" && mv "$bin.new" "$bin"
ln -sfn "stagecoach-$sha" "$PROD/bin/stagecoach.new" && mv -T "$PROD/bin/stagecoach.new" "$PROD/bin/stagecoach"
sudo systemctl restart stagecoach-mcp.service
for i in $(seq 30); do
  code=$(curl -s -o /dev/null -w '%{http_code}' -X POST "$URL" -H 'content-type: application/json' -d '{}' || true)
  [ "$(systemctl is-active stagecoach-mcp.service)" = active ] && [ "$code" = 401 ] && break; sleep 2
done
say "service: $(systemctl is-active stagecoach-mcp.service); unauthenticated POST $URL -> $code"
if [ "$code" != 401 ]; then
  say "FAILED: rolling back to ${live:0:7}"; ln -sfn "stagecoach-$live" "$PROD/bin/stagecoach"; sudo systemctl restart stagecoach-mcp.service
  sudo journalctl -u stagecoach-mcp.service -n 30 --no-pager; exit 1
fi
say "DONE: ${sha:0:7} live. Rollback: tools/deploy.sh ${live:0:7}"
