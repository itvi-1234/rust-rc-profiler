#!/bin/sh
# Install the built deb and rpm in clean containers and run the profiler.
#
#   scripts/check-packages.sh PACKAGE_DIR [CRATES_DIR]
#
# PACKAGE_DIR holds the packages for this machine's architecture, as scripts/release-package.py
# writes them. CRATES_DIR defaults to testdata/crates, which holds generated conformance binding
# crates.
#
# 1. Ubuntu 24.04, Debian 12, Rocky Linux 8 and 9 have no Rust. The profiler must start, report
#    its version, print its usage, and stop with the cargo error when it is asked for a profile.
#    This proves that the statically linked executable runs on old and new C libraries.
# 2. The official Rust image of the pinned toolchain gets the deb, and the profiler writes a
#    profile for a small workload that uses the owned-kind-interface binding crate, offline.
set -eu

usage='usage: check-packages.sh PACKAGE_DIR [CRATES_DIR]'
packages=$(cd "${1:?$usage}" && pwd)
crates=$(cd "${2:-$(dirname "$0")/../testdata/crates}" && pwd)
toolchain=$(sed -n 's/^channel = "\(.*\)"$/\1/p' "$(dirname "$0")/../rust-toolchain.toml")
[ -n "$toolchain" ] || { echo "rust-toolchain.toml has no channel" >&2; exit 1; }
[ -d "$crates/owned-kind-interface" ] || { echo "$crates/owned-kind-interface does not exist" >&2; exit 1; }

# Runs inside a container without Rust, after the package is installed.
check_without_rust='
set -eu
if command -v cargo >/dev/null 2>&1; then echo "cargo is on PATH, the test would prove nothing" >&2; exit 1; fi
rc-profiler-rust --version --json | grep -q "^{\"name\":\"rc-profiler-rust\",\"version\":\"[^\"]*\",\"coreSchemas\":\[\"0.4.0\"\]}$"
rc-profiler-rust --help | grep -q "^usage: rc-profiler-rust verify-bindings"
mkdir -p /tmp/workload/src
printf "[package]\nname = \"workload\"\nversion = \"0.1.0\"\nedition = \"2021\"\n" > /tmp/workload/Cargo.toml
: > /tmp/workload/src/lib.rs
status=0
rc-profiler-rust generate --project /tmp/workload --name w --workload-uri https://example.test/w 2> /tmp/err || status=$?
test "$status" -eq 1
grep -q "^rc-profiler-rust: error: cargo: cargo was not found" /tmp/err
'

# Runs inside the Rust image, after the deb is installed.
check_with_rust='
set -eu
mkdir -p /tmp/workload/src
cat > /tmp/workload/Cargo.toml <<EOT
[package]
name = "workload"
version = "0.1.0"
edition = "2024"
publish = false

[dependencies]
rc-conformance-owned-kind-interface = { path = "/crates/owned-kind-interface" }
EOT
cat > /tmp/workload/src/lib.rs <<EOT
use rc_conformance_owned_kind_interface::{Http, Region, service};

pub fn declare() {
    service(&[&Http { endpoint: "/".to_owned() }, &Region { value: "eu".to_owned() }]);
}
EOT
export CARGO_NET_OFFLINE=true
(cd /tmp/workload && cargo generate-lockfile)
rc-profiler-rust verify-bindings --project /tmp/workload | grep -q "^rc-conformance-owned-kind-interface@1.0.0 "
rc-profiler-rust generate --project /tmp/workload --name w --workload-uri https://example.test/w > /tmp/profile.yaml
grep -q "^  - https://runtimeconditions.io/conformance/owned-kind-interface:1.0.0$" /tmp/profile.yaml
grep -q "^  - kind: service$" /tmp/profile.yaml
grep -q "^      type: http$" /tmp/profile.yaml
grep -q "^    region: eu$" /tmp/profile.yaml
'

run() {
    image=$1
    install=$2
    check=$3
    docker pull -q "$image" >/dev/null
    if output=$(docker run --rm -v "$packages:/packages:ro" -v "$crates:/crates:ro" "$image" \
        sh -c "set -e; $install >/dev/null 2>&1; $check" 2>&1); then
        echo "$image: ok"
    else
        echo "$image: FAILED" >&2
        printf '%s\n' "$output" >&2
        return 1
    fi
}

case $(uname -m) in
    x86_64|amd64) deb=amd64; rpm=x86_64 ;;
    aarch64|arm64) deb=arm64; rpm=aarch64 ;;
    *) echo "unsupported architecture $(uname -m)" >&2; exit 1 ;;
esac

failed=0
for image in ubuntu:24.04 debian:12; do
    run "$image" "apt-get install -y /packages/rc-profiler-rust_*_$deb.deb" "$check_without_rust" || failed=1
done
for image in rockylinux:8 rockylinux:9; do
    run "$image" "dnf install -y /packages/rc-profiler-rust-*.$rpm.rpm" "$check_without_rust" || failed=1
done
run "rust:$toolchain-slim" "apt-get install -y /packages/rc-profiler-rust_*_$deb.deb" "$check_with_rust" || failed=1
exit "$failed"
