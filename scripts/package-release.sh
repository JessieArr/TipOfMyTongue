#!/bin/sh
# Build one distribution ZIP per requested Rust target (default: all installed release targets).
set -eu
cd "$(dirname "$0")/.."

if [ "${1:-}" = --help ] || [ "${1:-}" = -h ]; then
    printf 'Usage: %s [RUST_TARGET ...]\nWithout targets, builds the host and tries all installed Linux, macOS, and Windows targets. ZIPs go in dist/.\n' "$0"
    exit 0
fi

is_release_target() {
    case "$1" in
        *[!a-zA-Z0-9_-]*) return 1 ;;
        *-linux-*|*-apple-darwin|*-windows-*) return 0 ;;
        *) return 1 ;;
    esac
}

host=
if [ "$#" -eq 0 ]; then
    rust_info=$(rustc -vV)
    host=$(printf '%s\n' "$rust_info" | awk '/^host: / {print $2}')
    [ -n "$host" ]
    set -- "$host"
    sysroot=$(rustc --print sysroot)
    for libdir in "$sysroot"/lib/rustlib/*/lib; do
        [ -d "$libdir" ] || continue
        target=${libdir%/lib}
        target=${target##*/}
        if [ "$target" != "$host" ] && is_release_target "$target"; then
            set -- "$@" "$target"
        fi
    done
fi

for target do
    if ! is_release_target "$target"; then
        printf 'Unsupported target: %s (use a Linux, Windows, or macOS Rust target triple)\n' "$target" >&2
        exit 1
    fi
done

command -v zip >/dev/null || { printf '%s\n' 'Packaging requires zip.' >&2; exit 1; }
pkgid=$(cargo pkgid --locked)
version=${pkgid##*@}
output="$PWD/dist"
mkdir -p "$output"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM

for target do
    case "$target" in
        *-windows-*) binary=tomt.exe ;;
        *) binary=tomt ;;
    esac
    name="tomt-$version-$target"
    case "$target" in
        *-unknown-linux-*) archive="tomt-$version-${target%%-unknown-linux-*}-linux-${target#*-unknown-linux-}.zip" ;;
        *) archive="$name.zip" ;;
    esac
    printf 'Building %s\n' "$target" >&2
    if cargo build --release --locked --bin tomt --target "$target" --target-dir target; then
        :
    else
        status=$?
        if [ -z "$host" ] || [ "$target" = "$host" ]; then
            exit "$status"
        fi
        printf 'Warning: build failed for %s; no new ZIP produced for this target.\n' "$target" >&2
        continue
    fi
    mkdir -p "$work/$name/tests"
    install -m 755 "target/$target/release/$binary" "$work/$name/$binary"
    cp README.md LICENSE.md "$work/$name/"
    cp -R docs examples "$work/$name/"
    cp -R tests/fixtures "$work/$name/tests/"
    (cd "$work" && zip -qr "$archive" "$name")
    mv -f "$work/$archive" "$output/"
    printf '%s\n' "$output/$archive"
done
