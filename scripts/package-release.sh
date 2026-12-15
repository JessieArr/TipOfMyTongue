#!/bin/sh
# Build a host-specific archive; no runtime Rust, Node, SQLite, or extension files.
set -eu
cd "$(dirname "$0")/.."

case $(uname -s) in
    Linux|Darwin) ;;
    *) printf '%s\n' 'Use cargo install --path . --locked on this platform.' >&2; exit 1 ;;
esac

host=$(rustc -vV | awk '/^host: / {print $2}')
pkgid=$(cargo pkgid --locked)
version=${pkgid##*@}
[ -n "$host" ]
name="tomt-$version-$host"
output="$PWD/target/dist"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM

cargo build --release --locked --target "$host" --target-dir target
mkdir -p "$work/$name/tests" "$output"
install -m 755 "target/$host/release/tomt" "$work/$name/tomt"
cp README.md LICENSE.md "$work/$name/"
cp -R docs examples "$work/$name/"
cp -R tests/fixtures "$work/$name/tests/"
tar -czf "$work/$name.tar.gz" -C "$work" "$name"
mv "$work/$name.tar.gz" "$output/"
printf '%s\n' "$output/$name.tar.gz"
