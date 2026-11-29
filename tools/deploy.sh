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
PROD=${STAGECOACH_PREFIX:?Set STAGECOACH_PREFIX to the installation directory}
URL=${STAGECOACH_MCP_URL:?Set STAGECOACH_MCP_URL to the public MCP endpoint}
say() { echo "$(date +%H:%M:%S) $*"; }
cd "$REPO"
sha=$(git rev-parse "$REV"); live=$(readlink "$PROD/bin/stagecoach" | sed 's/^stagecoach-//')
[ "$sha" != "$live" ] || { say "already live: ${sha:0:7}"; exit 0; }
if git diff --quiet "$live" "$sha" -- crates/store/src/schema.rs crates/store/migrations crates/mover/src/schema.rs crates/mover/migrations 2>/dev/null &&
   git diff --quiet -G 'CREATE TABLE|ALTER TABLE|user_version' "$live" "$sha" -- crates ; then :; else
  b=${DB_BACKUP:-}/stagecoach.sqlite3.backup
  if [ -n "${DB_BACKUP:-}" ] && [ -f "$b" ] && [ $(( $(date +%s) - $(stat -c %Y "$b") )) -lt 1800 ] &&
     [ "$(sqlite3 "$b" 'PRAGMA integrity_check;')" = ok ]; then
    say "schema change ${live:0:7}..${sha:0:7}: backup $b is fresh and intact, continuing"
  else
    say "STOP: ${live:0:7}..${sha:0:7} changes the database schema; back up $PROD/stagecoach.sqlite3 (sqlite3 .backup) into a directory as stagecoach.sqlite3.backup within 30 minutes, then rerun with DB_BACKUP=<that directory>"; exit 1
  fi; fi
free=$(df --output=avail -k / | tail -1); [ "$free" -gt 3000000 ] || { say "STOP: less than 3 GB free on /"; exit 1; }

src=$REPO
if [ "$REV" = HEAD ]; then
  [ -z "$(git status --porcelain)" ] || { say "STOP: uncommitted changes; commit first"; exit 1; }
  CARGO_BUILD_JOBS=2 $CARGO test -q -p stagecoach-mcp >/dev/null 2>&1 || { say "STOP: mcp tests fail"; exit 1; }
  npm test --prefix web >/dev/null 2>&1 || { say "STOP: web tests fail"; exit 1; }
else  # build an older commit in a throwaway worktree that shares the target dir
  src=$(mktemp -d); trap 'git -C "$REPO" worktree remove --force "$src" 2>/dev/null || true' EXIT
  git worktree add -q --detach "$src" "$sha"
fi
say "building ${sha:0:7} (live: ${live:0:7})"
(cd "$src" && CARGO_TARGET_DIR=$REPO/target CARGO_BUILD_JOBS=2 $CARGO build -q --release -p stagecoach-cli)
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
