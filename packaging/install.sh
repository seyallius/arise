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
search_path=${PATH-/usr/bin:/bin}
while :; do
    directory=${search_path%%:*}
    case "$directory" in
        /*) cli=$directory/arise ;;
        *) cli=./${directory:+$directory/}arise ;;
    esac
    if [ -f "$cli" ] && [ -x "$cli" ] && ! [ "$cli" -ef /usr/local/bin/arise ]; then
        exec "$cli" "$@"
    fi
    case "$search_path" in
        *:*) search_path=${search_path#*:} ;;
        *) break ;;
    esac
done
if [ -n "${HOME:-}" ] && [ -x "$HOME/.cargo/bin/arise" ]; then
    exec "$HOME/.cargo/bin/arise" "$@"
fi
echo "Cannot find arise. Install with Cargo, add its bin directory to PATH, or set ARISE_CLI." >&2
exit 1
