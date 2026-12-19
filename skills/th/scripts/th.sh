#!/bin/sh
set -eu

if command -v th >/dev/null 2>&1; then exec th "$@"; fi
client=${HOME:?Set HOME}/.th/bin/th
if [ ! -x "$client" ]; then
    if [ -n "${CI:-}${GITHUB_ACTIONS:-}" ]; then
        echo 'Install a trusted th client before running in CI.' >&2
        exit 1
    fi
    sh "${0%/*}/install.sh" --bootstrap </dev/null >&2
fi
exec "$client" "$@"
