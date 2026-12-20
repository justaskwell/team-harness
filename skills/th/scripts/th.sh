#!/bin/sh
set -eu

client=$(command -v th || printf '%s' "${HOME:?Set HOME}/.th/bin/th")
if [ ! -x "$client" ]; then
    if [ -n "${CI+x}${GITHUB_ACTIONS+x}" ]; then
        echo 'Install a trusted th client before running in CI.' >&2
        exit 1
    fi
    sh "${0%/*}/install.sh" --bootstrap </dev/null >&2
fi
# Inspect a preinstalled command without consuming input or triggering an update.
version=$(TH_AUTO_UPDATE=0 "$client" --version </dev/null 2>/dev/null) || version=''
if ! printf '%s\n' "$version" | grep -Eq '^th [0-9]+\.[0-9]+\.[0-9]+$'; then
    printf 'Expected the Team Harness CLI at %s. Check PATH or install a compatible client.\n' "$client" >&2
    exit 1
fi
exec "$client" "$@"
