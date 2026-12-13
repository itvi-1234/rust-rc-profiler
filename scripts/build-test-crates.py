#!/usr/bin/env python3
"""Build the binding crates the tests use from the extensions repository's conformance cases.

The profiler knows no extension by name, so its tests do not use real catalog extensions either.
Each conformance case is a small, made-up extension (or a few that depend on each other) that
exercises one shape of the binding model: an owned kind and interface, an additive field, a
transitive closure, a recursive type, object alternatives, a union, collections and maps, scoped
values, source names, a dependency that only adds a schema, and documented extensions.

For every extension of a case the script normalizes the binding model, runs the Rust binding
emitter and its verify step, and adds the resources a published crate carries: the binding model,
the extension definition, and the two file manifests. A case that the normalizer rejects (a
dependency cycle, a vocabulary conflict, an unsupported keyword) is reported and skipped, and so
is an extension the emitter fails on. Two cases that ship the same extension give one crate; when
the first case fails for it, the next one tries again.

usage: build-test-crates.py --extensions DIR --normalizer BIN --emitter BIN --output DIR

  --extensions  a checkout of github.com/runtimeconditions/extensions
  --normalizer  the rc-binding-model executable
                (go build ./cmd/rc-binding-model in tooling/extension-bindings/normalizer)
  --emitter     the runtimeconditions-binding-emitter-rust executable
                (cargo build --release --locked in tooling/extension-bindings/emitters/rust)
  --output      a new directory; it gets one <name>/ crate per extension, such as
                owned-kind-interface/ for rc-conformance-owned-kind-interface
"""

import argparse
import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

import yaml

CORE_ID = "https://runtimeconditions.io/schemas/profile/0.4.0/runtimeconditions.profile.schema.yaml"
CORE_VERSION = "0.4.0"
CORE_SEMANTIC_SHA256 = "ed447dccefd7507d905b0b6177b1386d8ee96a1d053b731939a9a7ae973d5af1"
TOOLING = "tooling/extension-bindings"
CASES = f"{TOOLING}/model/conformance/cases"
RESOURCES = "runtimeconditions"
MANIFEST = "runtimeconditions.file-manifest.yaml"
CRATE_PREFIX = "rc-conformance-"
VERSION = "1.0.0"
MINIMUM_RUST = "1.85"
REPOSITORY = "https://github.com/runtimeconditions/extensions"


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def short_name(extension_id):
    """The last path segment of an extension id without its version, such as owned-kind-interface."""
    name = extension_id.rstrip("/").rsplit("/", 1)[-1].split(":", 1)[0]
    name = re.sub(r"[^a-z0-9]+", "-", name.lower()).strip("-")
    if not name:
        raise ValueError(f"cannot name a crate for {extension_id}")
    return name


def manifest_text(files):
    """A file manifest: one "path: sha256" line per file, in byte order of the paths."""
    lines = ["apiVersion: runtimeconditions.io/file-manifest/v1alpha1", "kind: RuntimeConditionsFileManifest", "files:"]
    for path in sorted(files, key=lambda item: item.encode()):
        lines.append(f"    {path}: {sha256(files[path])}")
    return "\n".join(lines) + "\n"


def add_manifests(crate):
    resources = crate / RESOURCES
    listed = {path.name: path.read_bytes() for path in resources.iterdir() if path.is_file() and path.name != MANIFEST}
    (resources / MANIFEST).write_text(manifest_text(listed), encoding="utf-8")
    every = {
        path.relative_to(crate).as_posix(): path.read_bytes()
        for path in crate.rglob("*")
        if path.is_file() and path.relative_to(crate).as_posix() != MANIFEST
    }
    (crate / MANIFEST).write_text(manifest_text(every), encoding="utf-8")


def run(command):
    done = subprocess.run(command, capture_output=True, text=True)
    if done.returncode != 0:
        message = (done.stderr.strip() or done.stdout.strip() or f"exit status {done.returncode}").splitlines()
        raise RuntimeError(message[0])


def normalize(args, case_dir, extension_id, output):
    tooling = args.extensions / TOOLING
    run([
        str(args.normalizer), "-root", extension_id, "-extension-root", str(case_dir),
        "-core-profile-id", CORE_ID, "-core-profile-version", CORE_VERSION,
        "-core-profile-semantic-sha256", CORE_SEMANTIC_SHA256,
        "-model-schema", str(tooling / "model/runtimeconditions.binding-model.schema.yaml"),
        "-semantic-schema", str(tooling / "model/runtimeconditions.extension-semantic.schema.yaml"),
        # A fixed digest on purpose: the profiler does not read it, and a fixed value keeps the
        # crates the same when the normalizer is rebuilt.
        "-normalizer-sha256", "f" * 64, "-output", str(output),
    ])
    return yaml.safe_load(output.read_text(encoding="utf-8"))


def direct_dependencies(model):
    root = model["rootExtension"]["id"]
    for entry in model["extensions"]:
        if entry["id"] == root:
            return list(entry.get("dependencies") or [])
    raise ValueError(f"the model does not list its root extension {root}")


def target(extension_id, dependencies, emitter_sha):
    name = short_name(extension_id)
    crate = CRATE_PREFIX + name
    return {
        "apiVersion": "runtimeconditions.io/rust-package-target/v1alpha1",
        "kind": "RuntimeConditionsRustPackageTarget",
        "packageKey": f"conformance-{name}",
        "rootExtension": extension_id,
        "crateName": crate,
        "libName": crate.replace("-", "_"),
        "version": VERSION,
        "sourceDirectory": f"bindings/conformance-{name}/rust",
        "minimumRustVersion": MINIMUM_RUST,
        "publicationMode": "github-tag",
        "repositoryUrl": REPOSITORY,
        "emitterSha256": emitter_sha,
        "dependencies": [
            {
                "extension": dependency,
                "crateName": CRATE_PREFIX + short_name(dependency),
                "libName": (CRATE_PREFIX + short_name(dependency)).replace("-", "_"),
                "version": VERSION,
            }
            for dependency in dependencies
        ],
    }


def read_case(case_dir):
    """The extension definitions of a case: id to (file, bytes). Two files with one id are an error."""
    found = {}
    for file in sorted(case_dir.glob("*.yaml")):
        data = file.read_bytes()
        extension_id = yaml.safe_load(data)["metadata"]["id"]
        if extension_id in found:
            raise ValueError(f"{found[extension_id][0].name} and {file.name} in {case_dir.name} both define {extension_id}")
        found[extension_id] = (file, data)
    return found


def build(args):
    cases = args.extensions / CASES
    if not cases.is_dir():
        raise SystemExit(f"build-test-crates: {cases} is not a directory")
    args.output.mkdir(parents=True, exist_ok=False)
    emitter_sha = sha256(args.emitter.read_bytes())
    # seen: id to definition, for every extension met so far. done: ids that became a crate.
    # names: crate short name to the id it was given to.
    built, skipped, seen, done, names = [], [], {}, set(), {}
    with tempfile.TemporaryDirectory() as work_name:
        work = Path(work_name)
        for case_dir in sorted(path for path in cases.iterdir() if path.is_dir()):
            definitions = read_case(case_dir)
            models = {}
            try:
                for extension_id in definitions:
                    model_file = work / f"{case_dir.name}-{short_name(extension_id)}.model.yaml"
                    models[extension_id] = (model_file, normalize(args, case_dir, extension_id, model_file))
            except RuntimeError as error:
                skipped.append(f"{case_dir.name}: {error}")
                continue
            for extension_id, (file, data) in definitions.items():
                if seen.setdefault(extension_id, data) != data:
                    raise SystemExit(f"build-test-crates: {extension_id} has different definitions in two cases")
                if extension_id in done:
                    continue
                name = short_name(extension_id)
                if names.setdefault(name, extension_id) != extension_id:
                    raise SystemExit(
                        f"build-test-crates: {names[name]} and {extension_id} would both be the crate {CRATE_PREFIX}{name}"
                    )
                model_file, model = models[extension_id]
                package_target = target(extension_id, direct_dependencies(model), emitter_sha)
                target_file = work / f"{case_dir.name}-{name}.target.yaml"
                target_file.write_text(yaml.safe_dump(package_target, sort_keys=False), encoding="utf-8")
                emitted = work / "emitted" / case_dir.name / name
                emitted.parent.mkdir(parents=True, exist_ok=True)
                common = ["--model", str(model_file), "--package-config", str(target_file)]
                try:
                    run([str(args.emitter), "emit", *common, "--output", str(emitted)])
                    run([str(args.emitter), "verify", *common, "--input", str(emitted)])
                except RuntimeError as error:
                    skipped.append(f"{case_dir.name} {package_target['crateName']}: {error}")
                    continue
                shutil.copyfile(model_file, emitted / RESOURCES / "runtimeconditions.binding-model.yaml")
                (emitted / RESOURCES / "runtimeconditions.extension.yaml").write_bytes(data)
                add_manifests(emitted)
                shutil.copytree(emitted, args.output / name)
                done.add(extension_id)
                built.append(package_target["crateName"])
    print(json.dumps({"built": built, "skipped": skipped}, indent=2))
    return built


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    for name in ("extensions", "normalizer", "emitter", "output"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    if not build(parser.parse_args()):
        sys.exit(1)


if __name__ == "__main__":
    main()
