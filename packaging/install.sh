#!/bin/sh
set -eu
if [ "$(/usr/bin/id -u)" = 0 ]; then
    echo "Run the installer as your regular user; arise requests sudo for deployment." >&2
    exit 1
fi
if [ -n "${ARISE_CLI:-}" ]; then
    case "$ARISE_CLI" in
        /*) exec "$ARISE_CLI" "$@" ;;
        *) echo "ARISE_CLI must be an absolute path" >&2; exit 2 ;;
    esac
fi
root=${CARGO_INSTALL_ROOT:-${CARGO_HOME:-}}
if [ -n "$root" ] && [ -x "$root/bin/arise" ]; then
    exec "$root/bin/arise" "$@"
fi
if command -v arise >/dev/null 2>&1; then
    exec arise "$@"
fi
if [ -n "${HOME:-}" ] && [ -x "$HOME/.cargo/bin/arise" ]; then
    exec "$HOME/.cargo/bin/arise" "$@"
fi
echo "Cannot find arise. Install with Cargo, add its bin directory to PATH, or set ARISE_CLI." >&2
exit 1
