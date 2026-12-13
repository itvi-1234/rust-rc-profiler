#!/bin/sh
# Install the Rust toolchain pinned in rust-toolchain.toml, with rustfmt and clippy, and any extra
# compilation targets given as arguments. Used by CI; works the same on a developer machine.
#
#   scripts/install-toolchain.sh [TARGET...]
#
# rustup is installed first when it is missing.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
channel=$(sed -n 's/^channel = "\(.*\)"$/\1/p' "$root/rust-toolchain.toml")
case $channel in
    [0-9]*.[0-9]*.[0-9]*) ;;
    *) echo "rust-toolchain.toml must pin an exact version, found '$channel'" >&2; exit 1 ;;
esac

if ! command -v rustup >/dev/null 2>&1; then
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none
    PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
    if [ -n "${GITHUB_PATH:-}" ]; then
        echo "${CARGO_HOME:-$HOME/.cargo}/bin" >> "$GITHUB_PATH"
    fi
fi

rustup toolchain install "$channel" --profile minimal --component rustfmt --component clippy --no-self-update
for target in "$@"; do
    rustup target add --toolchain "$channel" "$target"
done
cd "$root"
rustc --version
cargo --version
