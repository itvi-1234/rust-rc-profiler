# Runtime Conditions Rust profiler

`rc-profiler-rust` reads a Rust project and writes its
[Runtime Conditions](https://runtimeconditions.io/) Profile: a YAML file that lists what the
workload needs from the platform, such as an HTTP API, a cache or a database.

Your code says what it needs by calling the declaration functions of **generated binding
crates**, such as `runtimeconditions-common-integrations`. The profiler asks cargo which crates
the project uses, checks every binding crate it finds, and reads your source code to find the
declaration calls. It **never builds or runs your code**: it only reads the files.

## Install

With Homebrew (macOS and Linux):

```sh
brew install runtimeconditions/tools/rc-profiler-rust
```

With apt or dnf (Linux, amd64 and arm64). The first command adds the Runtime Conditions package
source:

```sh
curl -fsSL https://runtimeconditions.io/packages/setup.sh | sudo sh
sudo apt install rc-profiler-rust    # Debian, Ubuntu
sudo dnf install rc-profiler-rust    # Fedora, RHEL, Rocky, AlmaLinux
```

From a release archive: download `rc-profiler-rust_<version>_<os>_<arch>.tar.gz` for your
platform (`linux_amd64`, `linux_arm64`, `darwin_amd64` or `darwin_arm64`) from the
[releases page](https://github.com/runtimeconditions/rust-rc-profiler/releases), check it against
`SHA256SUMS`, and put `rc-profiler-rust` on your `PATH`. The Linux executables are statically
linked, so they run on any Linux distribution.

With cargo (Rust 1.100 or newer), from crates.io. The package is there from the first release
published to crates.io:

```sh
cargo install --locked runtimeconditions-rust-profiler
```

Or with cargo from a release tag on GitHub:

```sh
cargo install --locked --git https://github.com/runtimeconditions/rust-rc-profiler --tag v0.1.0
```

Both install the `rc-profiler-rust` executable into `~/.cargo/bin`.

The profiler runs `cargo metadata`, so the project you profile needs a Rust toolchain with
cargo. It uses the cargo named by the `CARGO` environment variable, or `cargo` on `PATH`.

## Declare conditions in your workload

Add the binding crates to `[dependencies]` in your `Cargo.toml`, then call their declaration
functions. Each function takes a slice of references to values of generated types:

```rust
use runtimeconditions_common_integrations::{KeyValue, KeyValueEngine, cache};
use runtimeconditions_env_configuration::{
    KeyValueConfiguration, KeyValueConfigurationEnv, KeyValueConfigurationEnvItem,
    KeyValueConfigurationEnvItemProperty,
};

pub fn conditions() {
    cache(&[
        &KeyValue { engine: Some(KeyValueEngine::Redis) },
        &KeyValueConfiguration {
            alternatives: None,
            env: Some(KeyValueConfigurationEnv(vec![KeyValueConfigurationEnvItem {
                name: "REDIS_URL".to_owned(),
                property: KeyValueConfigurationEnvItemProperty::Url,
                required: None,
                sensitive: None,
            }])),
        },
    ]);
}
```

The function, types, fields and enum members all come from the binding crates. Each crate's
README lists them. The call does nothing at run time; it is there for the profiler to read.

## Commands

```text
usage: rc-profiler-rust verify-bindings [--project DIR] [--json]
       rc-profiler-rust generate [--project DIR] --name NAME --workload-uri URI [--workload-version VERSION] [--out FILE] [--json]
       rc-profiler-rust --version [--json]
```

Flags can be written `--flag value` or `--flag=value`. `-h` or `--help` prints the usage.

### generate

Writes the profile of the project.

| Flag | Meaning |
|---|---|
| `--project DIR` | The directory with the `Cargo.toml` of the project. Default: the current directory. |
| `--name NAME` | Required. The profile name, written to `metadata.name`. |
| `--workload-uri URI` | Required. The workload URI, written to `workload.uri`. |
| `--workload-version VERSION` | The workload version, written to `workload.version`. Left out of the profile when not given or empty. |
| `--out FILE` | Write the profile to this file instead of standard output. The file is written only after the whole profile is valid, and it is replaced in one step, so an error never leaves a half-written or changed file. |
| `--json` | Print errors as JSON (see below). A successful run still writes YAML. |

```sh
rc-profiler-rust generate --project . --name orders \
  --workload-uri https://services.example.com/orders --workload-version 1.0.0 \
  --out runtimeconditions.profile.yaml
```

For the code above the profile is:

```yaml
apiVersion: runtimeconditions.io/v1alpha1
kind: RuntimeConditionsProfile
metadata:
  name: orders
workload:
  uri: https://services.example.com/orders
  version: 1.0.0
extensions:
  - https://runtimeconditions.io/extensions/rc/common-integrations:v1alpha4
  - https://runtimeconditions.io/extensions/rc/env-configuration:v1alpha4
conditions:
  - kind: cache
    interface:
      type: key_value
      engine: redis
    configuration:
      env:
        - name: REDIS_URL
          property: url
```

The output is the same every time for the same input. Conditions appear in source order (file,
line, column). `extensions` lists the extensions whose crates your declarations use. Each one is
the extension id without its trailing `/<version>/runtimeconditions.extension.yaml`, then `:` and
the version. An id that already ends with `:<version>` is written as it is.

### verify-bindings

Checks every binding crate in the project's dependency graph and lists them, one per line:

```text
runtimeconditions-common-integrations@0.1.0 https://runtimeconditions.io/extensions/rc/common-integrations/v1alpha4/runtimeconditions.extension.yaml
runtimeconditions-env-configuration@0.1.0 https://runtimeconditions.io/extensions/rc/env-configuration/v1alpha4/runtimeconditions.extension.yaml
```

A crate that no project member depends on directly ends with ` (dependency)`. With `--json` the
list is a JSON object:

```json
{
  "project": "/home/me/orders",
  "bindings": [
    {
      "package": "runtimeconditions-common-integrations",
      "version": "0.1.0",
      "extension": "https://runtimeconditions.io/extensions/rc/common-integrations/v1alpha4/runtimeconditions.extension.yaml",
      "direct": true
    }
  ]
}
```

### --version

`--version` prints the version, such as `0.1.0`. `--version --json` prints one line that tools
such as `rc` read:

```json
{"name":"rc-profiler-rust","version":"0.1.0","coreSchemas":["0.4.0"]}
```

## Errors and exit codes

| Code | Meaning |
|---|---|
| 0 | Success. |
| 1 | The project, a binding crate, the source code or the profile has a problem, or the output could not be written. |
| 2 | The command line is wrong. The usage is printed after the error. |

Errors go to standard error, one line each:

```text
rc-profiler-rust: error: extract: src/lib.rs:12:5: this value cannot be determined statically
```

The parts are the command name, `error`, the stage (`usage`, `cargo`, `bindings`, `schema`,
`extract`, `validate`, `output` or `internal`), the location when there is one, and the message.
A source location is the path from `--project`, the line and the column. A binding crate location
is `<package>@<version>`, sometimes followed by a file in that crate.

With `--json`, an error is printed as one JSON object instead:

```json
{"error":{"stage":"extract","message":"this value cannot be determined statically","location":"src/lib.rs:12:5"}}
```

## Use it through rc

[`rc`](https://github.com/runtimeconditions/rc-cli) runs language profilers that are installed on
your `PATH`. With an `rc` that knows the Rust profiler, the same commands run as:

```sh
rc profile rust verify-bindings --project .
rc profile rust generate --project . --name orders --workload-uri https://services.example.com/orders
```

`rc` first runs `rc-profiler-rust --version --json` to check that the profiler supports the core
profile schema `rc` uses. It then passes every argument after `rc profile rust` unchanged, and sets
`RC_COMMAND_PREFIX=rc profile rust`. The profiler starts its usage text and error messages with
that prefix instead of `rc-profiler-rust`.

## How it finds binding crates

1. It runs `cargo metadata --format-version 1 --locked` in `--project`. The project must have a
   `Cargo.lock` that is up to date. Like `cargo build`, this may download the crates listed in
   `Cargo.lock`; set `CARGO_NET_OFFLINE=true` to stop that. cargo only reads the dependency graph
   here: no build script or procedural macro runs.
2. The project is every workspace member whose directory is inside `--project`. A workspace
   root above `--project` is fine; members outside it are not read.
3. A crate in the dependency graph is a binding crate when its directory has
   `runtimeconditions/runtimeconditions.bindings.yaml`. A crate that still has one of its file
   manifests (`runtimeconditions.file-manifest.yaml` or
   `runtimeconditions/runtimeconditions.file-manifest.yaml`) but lost the bindings file is
   treated as a damaged binding crate and rejected, so its conditions never just disappear. A dependency with another name
   (`rc = { package = "runtimeconditions-common-integrations", ... }`) works. The profiler looks
   only at the crates cargo reports, and never searches `~/.cargo` or other caches.

## What is checked

For every binding crate in the dependency graph, used or not:

- The file manifests. `runtimeconditions.file-manifest.yaml` at the crate root and the one in
  `runtimeconditions/` must list the right files, and every listed file must have the listed
  sha256. `Cargo.toml` is the only exception, because `cargo package` and `cargo vendor` rewrite
  it. Every file under `src/` and `runtimeconditions/` must be listed.
- The binding manifest, the binding model and the extension definition must match their bundled
  schemas.
- The crate identity. The manifest must say language `rust`, and its package name, library name
  and version must match what cargo reports.
- The digests. The profiler computes the semantic sha256 of the binding model and of the
  extension definition itself, and compares them with the recorded values.
- The model must be made for core profile schema 0.4.0.
- The extensions each crate builds on must come from another binding crate in the graph that has
  the same version and digest. Two crates must not supply the same extension.
- The public items in `src/lib.rs` and `src/bindings.rs` must match the manifest.

The profile is then checked against the bundled core profile schema 0.4.0 and against the schema
of every extension that applies. Duplicate keys and duplicate Condition names are rejected. Each
part of a Condition (its kind, interface type and fields) must belong to exactly one extension.

## What code it reads

The profiler reads the library, binary and procedural macro targets of each project member,
starting from the target's root file and following `mod` items, including `#[path = "..."]`.
It skips test, benchmark and example targets, build scripts, and items marked `#[cfg(test)]`.

It finds a declaration function however you name it: a `use` (also with `as` or `*`), a full
path such as `runtimeconditions_common_integrations::cache(...)`, a renamed dependency, or a
function another binding crate re-exports (`runtimeconditions_env_configuration::cache`).

Each call must take exactly one argument, a slice written in place: `&[...]` or `&vec![...]`. Each
element must be `&Type { ... }`, `&Type::default()`, or `&name`, where `name` is a `let` (without
`mut`), `const` or `static` that holds such a value.

Values may be:

- strings: `"text".to_owned()`, `.to_string()`, `.into()`, `String::from("text")`, `String::new()`;
- numbers and booleans: literals, a leading `-`, and constants;
- generated enum members, such as `KeyValueEngine::Redis`, and union variants, such as
  `ResponseSchema::Variant2(...)`;
- optional fields: `None` or `Some(value)`;
- generated structs, with every field written out, with `..Default::default()` when every
  missing field is optional, or with `..base` where `base` is a `const`, `static` or `let`
  without `mut` of the same type;
- lists and maps of generated types: `Type(vec![...])`, `Type(Vec::new())`,
  `Type(BTreeMap::from([(key, value), ...]))`, `Type(BTreeMap::new())`;
- `JsonValue` values of the binding crate;
- `Box::new(value)` and parentheses, which are ignored;
- a path to a `const`, a `static`, or a `let` without `mut`, which holds any of the above.

## What it rejects

The profiler stops with an error and the file, line and column when it cannot be sure what the
code declares:

- a value it cannot work out without running the code, such as a function call, `std::env::var`,
  a `match`, or a `let mut`;
- a declaration, or code around it, under `#[cfg(...)]` or `#[cfg_attr(...)]` other than
  `#[cfg(test)]`, because the profiler cannot know which configuration is built;
- a declaration name inside a macro other than `vec!`, because macros are not expanded, and a
  declaration in a file brought in with `include!("file.rs")`;
- a `use` under `#[cfg(...)]` that leads into a binding crate, or that shares its name with one
  that does, because the profiler cannot know which import is built (`#[cfg(not(test))]` is
  fine);
- a declaration function used other than as a direct call, for example stored in a variable;
- a value whose type does not belong to that declaration, two interfaces in one call, or the
  same field set twice;
- a generated struct that is built but never passed to a declaration function;
- a project with no declaration calls at all;
- a `use` that names nothing, a name that two `*` imports both supply, and paths into a binding
  crate's private `bindings` module;
- a source file outside `--project`, a file larger than 64 MiB, a file that is not valid UTF-8 or
  starts with a byte order mark, a file that does not parse, and code nested more than 128
  levels deep.

Other limits:

- Core profile schema 0.4.0 is the only one supported.
- Paths through your own types, traits, generics or `Self` are not followed.
- Releases are built for Linux and macOS on amd64 and arm64. There is no Windows release.

## Development

The toolchain is pinned in `rust-toolchain.toml` (Rust 1.100.1 with rustfmt and clippy).
`rustup` installs it on first use, and `scripts/install-toolchain.sh` installs it explicitly.

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
python3 -m unittest discover -s scripts -p 'test_*.py'
```

The profiler knows no extension by name, and neither do its tests. They use binding crates
generated from the made-up extensions of the binding model's conformance cases, in
`testdata/crates`, and small workloads that use them, in `testdata/workloads`.
`scripts/build-test-crates.py` rebuilds the crates. See [testdata/README.md](testdata/README.md)
for the crates and workloads, and [CONTRIBUTING.md](CONTRIBUTING.md) for fixtures and releases.

## License

Apache License 2.0. See [LICENSE](LICENSE).
