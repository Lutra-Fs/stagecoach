#!/bin/sh
# The card check a commit runs when web/ changed: the bundle must build, its tests must pass,
# and the tracked bundles (web/dist, web/preview.html) must be staged as built. A rebuild that
# differs from the index means the committed bundle would not match the committed sources.
set -eu
cd "$(dirname "$0")/.."
[ -d web/node_modules ] || npm ci --prefix web --no-audit --no-fund
npm run build --prefix web
npm test --prefix web
if ! git diff --quiet -- web/dist web/preview.html; then
    echo "cards: web/dist or web/preview.html changed by the build; stage the rebuilt bundles" >&2
    git --no-pager diff --stat -- web/dist web/preview.html >&2
    exit 1
fi
