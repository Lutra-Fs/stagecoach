#!/bin/sh
# The push gate: .github/workflows/check.yml, run locally before the commits leave.
#
# prek calls it once per pushed ref and names the refs through PRE_COMMIT_LOCAL_BRANCH,
# PRE_COMMIT_REMOTE_BRANCH, PRE_COMMIT_REMOTE_NAME and PRE_COMMIT_SOURCE (the pushed commit). The first check is the one no test can make: the private history
# (archive/* branches) is never sent to any remote.
set -eu
cd "$(dirname "$0")/.."

from=${PRE_COMMIT_LOCAL_BRANCH:-} to=${PRE_COMMIT_REMOTE_BRANCH:-} remote=${PRE_COMMIT_REMOTE_NAME:-unknown}
source=${PRE_COMMIT_SOURCE:-}
while [ $# -gt 0 ]; do
    case "$1" in
        --from-ref) from=$2; shift 2 ;;
        --to-ref) to=$2; shift 2 ;;
        --remote-name) remote=$2; shift 2 ;;
        *) shift ;;
    esac
done
refuse() {
    echo "gate: refusing to push $1 to $remote: the private history stays local" >&2
    exit 1
}
for ref in "$from" "$to"; do
    case "$ref" in refs/heads/archive/*) refuse "$ref" ;; esac
done
# Whatever the ref is called, a commit that belongs to the archive/* history never leaves.
case "$source" in ''|*[!0-9a-f]*) ;; 0000000000000000000000000000000000000000) ;; *)
    for tip in $(git for-each-ref --format='%(objectname)' refs/heads/archive/); do
        if git merge-base --is-ancestor "$source" "$tip" 2>/dev/null; then refuse "$source"; fi
    done ;;
esac

# This host shares build objects through mbx; elsewhere plain cargo is right.
runner=cargo
command -v mbx >/dev/null 2>&1 && runner=mbx
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"

python3 tools/test-check-public.py
python3 tools/test-check-architecture.py
python3 tools/test-deploy-schema.py
sh tools/check-public.sh
python3 tools/check-architecture.py
regen="$runner run --quiet --locked -p stagecoach-mcp --example card_types"
if ! $regen | diff - web/src/wire.d.ts; then
    echo "gate: web/src/wire.d.ts is stale; regenerate with: $regen > web/src/wire.d.ts" >&2
    exit 1
fi
$runner fmt --all -- --check
$runner clippy --workspace --all-targets --locked -- -D warnings
$runner test --workspace --locked
cd web
[ -d node_modules ] || npm ci --no-audit --no-fund
npm run build
npm test
if ! git diff --exit-code -- dist preview.html; then
    echo "gate: web/dist or web/preview.html do not match their sources; rebuild and commit them" >&2
    exit 1
fi
