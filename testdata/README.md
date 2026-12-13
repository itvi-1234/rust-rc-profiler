# Test data

The profiler knows no extension by name. It reads whatever binding crates a workload depends on,
so its tests do not use real catalog extensions either. They use small, made-up extensions: the
conformance cases of the binding model.

## crates/

Each directory under `crates/` is a Rust binding crate built from one extension of a conformance
case in the [runtimeconditions/extensions](https://github.com/runtimeconditions/extensions)
repository (`tooling/extension-bindings/model/conformance/cases`). Each case covers one shape of
the binding model.

The package is `rc-conformance-<directory>`, the library `rc_conformance_<directory>` (with `_` for
`-`), and the version `1.0.0`. The extension id is
`https://runtimeconditions.io/conformance/<directory>:1.0.0`.

| Directory | Case | What it covers |
|---|---|---|
| `owned-kind-interface` | 01 | One extension that owns its kind (`service`), its interface type (`http`) and a field |
| `additive-field-base` | 02 | The kind and interface type that `additive-field` adds a field to |
| `additive-field` | 02 | A field added to a kind and interface type of a dependency |
| `transitive-leaf` | 03 | The kind (`worker`) at the end of a dependency chain |
| `transitive-middle` | 03 | An interface type (`process`) for the kind of its dependency |
| `transitive-root` | 03 | A field on a kind and interface type that come from two levels of dependencies |
| `recursive-reference` | 06 | A type that refers to itself (a tree of nodes with children) |
| `object-alternatives` | 07 | A field whose value is one of several objects |
| `heterogeneous-union` | 08 | A field whose value is a string or an object |
| `collections-and-maps` | 09 | Lists of strings, lists of objects and string maps |
| `scoped-domains-collisions` | 10 | One field (`mode`) with different allowed values for each interface type |
| `source-name-preservation` | 11 | Kind, interface and field names that are not plain Rust names (`http_server2_url`, `patch9`, `café`) |
| `dependency-schema-only-dependency` | 13 | An extension that only adds a schema, with no vocabulary of its own |
| `dependency-schema-only-root` | 13 | An extension whose dependency only adds a schema |
| `documented-extension` | 14 | Several kinds and interface types with descriptions, allowed values and nested lists |
| `documented-dependent` | 15 | Fields with descriptions added to the kinds and interface types of a dependency |

Cases 04 (a dependency cycle), 05 (a vocabulary conflict) and 12 (an unsupported schema keyword)
are invalid models, so they give no crate. Case 15 ships `documented-extension` again; the script
checks that it is the same file and builds one crate.

`transitive-middle` has a known emitter defect. Its interface type `process` has no schema, and the
Rust emitter writes `Process` as a wrapper with no fields and no interface root binding, so the
profiler rejects the crate. It should be an object with an interface root binding. Until the
emitter is fixed, no workload uses case 03; the unit tests check the rejection and the missing
middle of the chain.

The crates are generated files. Their file manifests (`runtimeconditions.file-manifest.yaml` and
`runtimeconditions/runtimeconditions.file-manifest.yaml`) record the sha256 of every file, and the
profiler checks those digests. Do not edit them by hand.

A crate asks for the crates of its dependencies from the registry (`"^1.0.0"`). A workload that
uses one redirects each of them to its directory here with a `[patch.crates-io]` entry.

### Rebuild the crates

`scripts/build-test-crates.py` builds every crate from a checkout of the extensions repository.
For each extension of each case it normalizes the binding model, runs the Rust binding emitter
and its verify step, and adds the binding model, the extension definition and the two file
manifests. It reports the cases it skips. In the extensions checkout, build the normalizer and the
emitter:

```sh
(cd tooling/extension-bindings/normalizer && go build ./cmd/rc-binding-model)
(cd tooling/extension-bindings/emitters/rust && cargo build --release --locked)
```

Then, from this repository (the script needs PyYAML):

```sh
rm -rf testdata/crates
python3 scripts/build-test-crates.py \
  --extensions ../extensions \
  --normalizer ../extensions/tooling/extension-bindings/normalizer/rc-binding-model \
  --emitter ../extensions/tooling/extension-bindings/emitters/rust/target/release/runtimeconditions-binding-emitter-rust \
  --output testdata/crates
```

The output is the same for the same inputs. After a rebuild, run `cargo test` and update the
expected profiles if the output changed on purpose.

## workloads/

Small Cargo projects that use the crates above through path dependencies, each with a
`[patch.crates-io]` entry for every crate in its dependency closure. Each has a committed
`Cargo.lock`. Each one declares conditions with the crates of one or more conformance cases, and
uses only the names those crates generate.

| Workload | What it covers |
|---|---|
| `additive`, `alternatives`, `collections`, `documented`, `names`, `owned`, `recursive`, `schema-only`, `scoped`, `union` | One family of conformance crates each |
| `renamed-deps` | Renamed dependencies, full paths, several modules and files, consts and a static from another module, a generated enum imported under another name, a declaration function re-exported by another binding crate |
| `workspace` | Two members with a lib and a bin, a `*` import, a renamed import, consts and statics from the other member; declarations under `cfg(test)` and in `tests/` are skipped |

After changing a workload's `Cargo.toml`, update its lock file without the network:

```sh
(cd testdata/workloads/<case> && cargo generate-lockfile --offline)
```

## expected/

The exact profile `rc-profiler-rust generate` writes for each workload, named
`<workload>.profile.yaml`. The tests run `generate` with `--name <workload>` and
`--workload-uri https://example.com/<workload>`. The `documented` workload also gets
`--workload-version 1.0.0`.
