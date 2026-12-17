# Contributing

## Build and test

The Rust version is pinned in `rust-toolchain.toml`. With `rustup` installed, cargo picks it up
on its own; `scripts/install-toolchain.sh` installs it ahead of time, with rustfmt and clippy.

```sh
cargo build --locked
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
python3 -m unittest discover -s scripts -p 'test_*.py'
```

CI runs the same commands (`.github/workflows/test.yml`): formatting and clippy on Linux, the
tests on Linux and macOS, the script tests, and the `packages` job described below. Some tests
run `cargo metadata` on the workloads in `testdata/workloads`. They need no network. The script
tests need PyYAML; set `RC_EXTENSIONS` to an extensions checkout to also check the package
targets of `scripts/build-test-crates.py` against the Rust emitter's schema.

Keep dependencies few, and pin each one to an exact version in `Cargo.toml`. Commit `Cargo.lock`.

## Pull requests

The pull request title must follow [Conventional Commits](https://www.conventionalcommits.org/):
`type(scope): summary`, where type is one of `build`, `chore`, `ci`, `docs`, `feat`, `fix`, `perf`,
`refactor`, `revert`, `style` or `test`, and `(scope)` is optional. Add `!` after the type or scope
for a breaking change, for example `feat(cli)!: rename --out`. The `PR title` check enforces it.

Update the README when behaviour changes, and add a test for every new rule or error message.

## Test fixtures

The profiler knows no extension by name, so the tests use no real catalog extension. Do not add
one, and do not write the name of one in a test.

`testdata/crates/<name>/` holds generated binding crates for the made-up extensions of the binding
model's conformance cases, such as `owned-kind-interface` (package
`rc-conformance-owned-kind-interface`). [testdata/README.md](testdata/README.md) lists them and
the shape each one covers. Their file manifests pin the sha256 of every file, so never edit them
by hand; `.gitattributes` keeps git from changing their line endings. To rebuild them, build the
normalizer and the Rust emitter in a `runtimeconditions/extensions` checkout and run:

```sh
rm -rf testdata/crates
python3 scripts/build-test-crates.py --extensions ../extensions \
  --normalizer /path/to/rc-binding-model \
  --emitter /path/to/runtimeconditions-binding-emitter-rust \
  --output testdata/crates
```

The script builds one crate for each extension of each valid case, runs the emitter's verify
step, adds the file manifests, and reports the cases it skips. It needs PyYAML.

When a test needs a value no conformance crate has, build a small crate in a temporary directory
inside the test, with generic names such as `demo` or `widget`.

`testdata/workloads/<case>/` holds small Rust projects: `Cargo.toml`, a committed `Cargo.lock` and
`src/`. They depend on the fixture crates by path. A binding crate asks for the crates of its
dependencies from the registry, so a workload redirects each crate in its dependency closure to
its fixture with a `[patch.crates-io]` entry. After changing a workload's `Cargo.toml`, update its
lock file without the network:

```sh
(cd testdata/workloads/<case> && cargo generate-lockfile --offline)
```

The tests compare each generated profile with its expected file in `testdata/expected` byte for
byte. When a change alters the output on purpose, update the expected files in the same pull
request and read the diff carefully.

## Releases

The version in `Cargo.toml` is the release version. To release:

1. In a pull request, set `version` in `Cargo.toml` and run `cargo check` so that `Cargo.lock`
   has the same version. Choose the version by [semantic versioning](https://semver.org/): while
   the version is `0.x`, a breaking change bumps the minor version, and anything else the patch
   version. A prerelease such as `0.2.0-rc.1` is allowed.
2. After the pull request is merged, tag that commit `v<version>` and push the tag:

   ```sh
   git tag v0.2.0 && git push origin v0.2.0
   ```

The `Release` workflow (`.github/workflows/release.yml`) then:

- runs the whole test workflow, which also packs the crate and builds it from that package with
  `cargo publish --dry-run --locked`;
- fails when the tag is not exactly `v` + the version in `Cargo.toml` and `Cargo.lock`;
- builds `rc-profiler-rust` natively for `linux_amd64` and `linux_arm64` (statically linked, with
  musl) and for `darwin_amd64` and `darwin_arm64`, and checks that each one reports the version;
- packs `rc-profiler-rust_<version>_<target>.tar.gz` for each target, with the executable,
  `README.md` and `LICENSE`;
- for a stable tag (no `-` suffix) also builds `rc-profiler-rust_<version>-1_<amd64|arm64>.deb` and
  `rc-profiler-rust-<version>-1.<x86_64|aarch64>.rpm` with nfpm, installs them in clean Ubuntu,
  Debian and Rocky Linux containers and in the Rust image, and renders the Homebrew formula
  `rc-profiler-rust.rb` from `distribution/homebrew/rc-profiler-rust.rb`;
- writes `SHA256SUMS` over all files and publishes the GitHub release. A tag with a `-` suffix
  becomes a prerelease. A release that is already published is never replaced;
- for a stable tag, sends the `rc-profiler-rust-release-published` event with
  `{"tag": "v<version>"}` to `runtimeconditions/homebrew-tools` (which updates the formula) and
  `runtimeconditions/packages` (which publishes the apt and yum repositories);
- when the repository variable `CRATES_PUBLISH_ENABLED` is `true`, publishes the tagged source to
  crates.io as `runtimeconditions-rust-profiler` (see [Publishing to crates.io](#publishing-to-cratesio)).

All archives and packages are reproducible: sorted entries, root owner, fixed time stamps (the
commit time), and build paths removed from the executable.

Running the `Release` workflow by hand from the Actions tab with the mode `build-and-test` builds
and checks everything for the version in `Cargo.toml`, and publishes nothing. If only a
notification failed, use "Re-run failed jobs" on the tag's run.

To build the packages locally, with nfpm and Docker installed:

```sh
scripts/install-toolchain.sh x86_64-unknown-linux-musl
cargo build --release --locked --target x86_64-unknown-linux-musl
python3 scripts/release-package.py package --version v0.0.0 \
  --binary target/x86_64-unknown-linux-musl/release/rc-profiler-rust \
  --target linux_amd64 --output /tmp/rc-packages --system-packages
scripts/check-packages.sh /tmp/rc-packages
```

## Maintainer setup

- Require the `Test` checks and the `PR title` check on `main`.
- Create the `package-distribution` environment with the secret `HOMEBREW_REPO_DISPATCH_TOKEN`: a
  token that may send repository dispatch events to `runtimeconditions/homebrew-tools` and
  `runtimeconditions/packages`. Without it the release still works, and the two notification
  jobs skip with a notice.
- `runtimeconditions/homebrew-tools` and `runtimeconditions/packages` must know
  `rc-profiler-rust` before the first stable release, so that they accept the event.
- Every action in the workflows is pinned to a full commit SHA with its version in a comment.
  Update the SHA and the comment together; a script test checks the form.

### Publishing to crates.io

The `crates` job of the `Release` workflow publishes the crate. It runs after the GitHub release
of a tag, from the tag's commit, and only when the repository variable `CRATES_PUBLISH_ENABLED` is
`true`. It checks that the tag is `v` + the version in `Cargo.toml` and that the GitHub release is
published, and skips a version that crates.io already has. A version on crates.io can be yanked,
but never replaced or deleted.

One-time setup:

1. Create the `crates-io` environment. Under "Deployment branches and tags" allow only tags that
   match `v*`, and add a required reviewer if you want to approve each upload.
2. On crates.io, create an API token under **Account Settings → API Tokens** with the scopes
   `publish-new` and `publish-update`, the crate pattern `runtimeconditions-*`, and an expiry
   date. Save it as the secret `CRATES_IO_TOKEN` of the `crates-io` environment. The first
   version of a crate can only be published with such a token.
3. Set the repository variable `CRATES_PUBLISH_ENABLED` to `true`.
4. After the first version is on crates.io, open the crate's **Settings → Trusted Publishing** on
   crates.io and add a GitHub publisher:

   | Setting | Value |
   | --- | --- |
   | Repository owner | `runtimeconditions` |
   | Repository name | `rust-rc-profiler` |
   | Workflow filename | `release.yml` |
   | Environment name | `crates-io` |

   From then on the job uses a short-lived trusted publishing token, and `CRATES_IO_TOKEN` is only
   the fallback. You may then delete the token, or let it expire. See the crates.io
   [trusted publishing docs](https://crates.io/docs/trusted-publishing).

To publish a release that is already on GitHub, for example one made before publishing was
turned on, run the workflow at its tag with the mode `promote-crates`:

```sh
gh workflow run release.yml --repo runtimeconditions/rust-rc-profiler --ref v0.2.0 \
  -f mode=promote-crates
```

The tag must contain this workflow with the `promote-crates` mode. That mode builds nothing and
does not touch the GitHub release; it only runs the `crates` job. Run at a branch, it publishes
nothing.
