"""Tests for scripts/build-test-crates.py. Run: python3 -m unittest discover -s scripts -p 'test_*.py'

The script needs PyYAML. Set RC_EXTENSIONS to a checkout of the extensions repository to also check
the package targets against its Rust package target schema.
"""

import argparse
import contextlib
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import re
import sys
import tempfile
import textwrap
import unittest

SCRIPT = Path(__file__).with_name("build-test-crates.py")
spec = importlib.util.spec_from_file_location("build_test_crates", SCRIPT)
build_crates = importlib.util.module_from_spec(spec)
spec.loader.exec_module(build_crates)
yaml = build_crates.yaml

BASE = "https://example.com/demo/"
TARGET_SCHEMA = "tooling/extension-bindings/emitters/rust/package-target.schema.yaml"

# The fields of a Rust package target and the patterns the emitter's schema gives them.
NAME = r"^[a-z][a-z0-9]*(?:[-_][a-z0-9]+)*$"
LIB = r"^[a-z][a-z0-9]*(?:_[a-z0-9]+)*$"
SEMVER = r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-(?:alpha|beta|rc)\.(0|[1-9][0-9]*))?$"
TARGET_FIELDS = {
    "apiVersion": r"^runtimeconditions\.io/rust-package-target/v1alpha1$",
    "kind": r"^RuntimeConditionsRustPackageTarget$",
    "packageKey": r"^[a-z0-9]+(?:-[a-z0-9]+)*$",
    "rootExtension": r"^.+$",
    "crateName": NAME,
    "libName": LIB,
    "version": SEMVER,
    "sourceDirectory": r"^bindings/[a-z0-9]+(?:-[a-z0-9]+)*/rust$",
    "minimumRustVersion": r"^1\.(?:8[5-9]|9[0-9]|[1-9][0-9]{2,})$",
    "publicationMode": r"^(github-tag|registry)$",
    "repositoryUrl": r"^https://[^\s]+$",
    "emitterSha256": r"^[0-9a-f]{64}$",
}
DEPENDENCY_FIELDS = {"extension": r"^.+$", "crateName": NAME, "libName": LIB, "version": SEMVER}

# A made-up normalizer: it writes a model whose root lists the "dependsOn" ids of its definition.
# It fails for an id that contains "rejected".
FAKE_NORMALIZER = """
    import sys
    from pathlib import Path
    import yaml

    args = dict(zip(sys.argv[1::2], sys.argv[2::2]))
    root = args["-root"]
    if "rejected" in root:
        sys.exit("normalize: " + root + " is rejected")
    definitions = [yaml.safe_load(path.read_text()) for path in Path(args["-extension-root"]).glob("*.yaml")]
    extensions = [
        {"id": item["metadata"]["id"], "dependencies": item.get("dependsOn", [])} for item in definitions
    ]
    Path(args["-output"]).write_text(yaml.safe_dump({"rootExtension": {"id": root}, "extensions": extensions}))
"""

# A made-up emitter: emit writes a small crate, and fails for every crate of a case whose name
# contains "flaky"; verify fails for a crate whose name contains "unverified" and checks that the
# crate is still there.
FAKE_EMITTER = """
    import sys
    from pathlib import Path
    import yaml

    command = sys.argv[1]
    args = dict(zip(sys.argv[2::2], sys.argv[3::2]))
    target = yaml.safe_load(Path(args["--package-config"]).read_text())
    if command == "emit" and "flaky" in Path(args["--model"]).name:
        sys.exit("emit: flaky case")
    if command == "emit":
        crate = Path(args["--output"])
        (crate / "src").mkdir(parents=True)
        (crate / "runtimeconditions").mkdir()
        dependencies = "".join(d["crateName"] + ' = "^' + d["version"] + '"\\n' for d in target["dependencies"])
        (crate / "Cargo.toml").write_text(
            '[package]\\nname = "' + target["crateName"] + '"\\n\\n[dependencies]\\n' + dependencies
        )
        (crate / "src/lib.rs").write_text("pub fn demo() {}\\n")
        (crate / "runtimeconditions/runtimeconditions.bindings.yaml").write_text("kind: Demo\\n")
    elif command == "verify":
        if "unverified" in target["crateName"]:
            sys.exit("verify: " + target["crateName"] + " differs from its model")
        if not Path(args["--input"], "Cargo.toml").is_file():
            sys.exit("verify: no crate")
    else:
        sys.exit("unknown command " + command)
"""


def definition(name, depends_on=(), note=""):
    data = {"metadata": {"id": f"{BASE}{name}:1.0.0", "version": "1.0.0"}}
    if depends_on:
        data["dependsOn"] = [f"{BASE}{other}:1.0.0" for other in depends_on]
    if note:
        data["note"] = note
    return yaml.safe_dump(data)


def write_case(extensions, case, files):
    case_dir = Path(extensions, build_crates.CASES, case)
    case_dir.mkdir(parents=True)
    for name, text in files.items():
        (case_dir / name).write_text(text)
    return case_dir


def tool(directory, name, body):
    path = Path(directory, name)
    path.write_text(f"#!{sys.executable}\n" + textwrap.dedent(body))
    path.chmod(0o755)
    return path


def run_build(directory, cases):
    """Runs build() on the cases with the made-up tools: (built, skipped, output)."""
    extensions = Path(directory, "extensions")
    for case, files in cases.items():
        write_case(extensions, case, files)
    args = argparse.Namespace(
        extensions=extensions,
        normalizer=tool(directory, "normalizer", FAKE_NORMALIZER),
        emitter=tool(directory, "emitter", FAKE_EMITTER),
        output=Path(directory, "crates"),
    )
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        built = build_crates.build(args)
    report = json.loads(out.getvalue())
    assert report["built"] == built
    return built, report["skipped"], args.output


def check_fields(test, value, fields):
    test.assertEqual(sorted(value), sorted(fields))
    for key, pattern in fields.items():
        test.assertRegex(value[key], pattern, key)
        if key in ("crateName", "libName"):
            test.assertLessEqual(len(value[key]), 64, key)


def check_schema(test, value, schema, at="target"):
    """Checks a value against the JSON schema keywords the package target schema uses."""
    if "const" in schema:
        test.assertEqual(value, schema["const"], at)
    if "enum" in schema:
        test.assertIn(value, schema["enum"], at)
    kind = schema.get("type")
    if kind == "string":
        test.assertIsInstance(value, str, at)
        if "pattern" in schema:
            test.assertRegex(value, schema["pattern"], at)
        test.assertGreaterEqual(len(value), schema.get("minLength", 0), at)
        test.assertLessEqual(len(value), schema.get("maxLength", len(value)), at)
    if kind == "array":
        test.assertIsInstance(value, list, at)
        for index, item in enumerate(value):
            check_schema(test, item, schema.get("items", {}), f"{at}[{index}]")
    if kind == "object":
        test.assertIsInstance(value, dict, at)
        for key in schema.get("required", []):
            test.assertIn(key, value, at)
        properties = schema.get("properties", {})
        if schema.get("additionalProperties") is False:
            test.assertEqual(set(value) - set(properties), set(), at)
        for key, item in value.items():
            if key in properties:
                check_schema(test, item, properties[key], f"{at}.{key}")
    for rule in schema.get("allOf", []):
        condition = rule["if"]["properties"]
        matches = all(value.get(key) == part["const"] for key, part in condition.items())
        branch = rule["then"] if matches else rule["else"]
        for key in branch.get("required", []):
            test.assertIn(key, value, at)
        for key in branch.get("not", {}).get("required", []):
            test.assertNotIn(key, value, at)


class NameTests(unittest.TestCase):
    def test_the_short_name_is_the_last_segment_without_the_version(self):
        cases = {
            "https://runtimeconditions.io/conformance/owned-kind-interface:1.0.0": "owned-kind-interface",
            "https://example.com/demo/widget": "widget",
            "https://example.com/demo/widget/": "widget",
            "https://example.com/demo/Big_Widget.v2:1.0.0": "big-widget-v2",
        }
        for extension_id, name in cases.items():
            with self.subTest(extension_id=extension_id):
                self.assertEqual(build_crates.short_name(extension_id), name)

    def test_an_id_without_a_usable_segment_is_refused(self):
        for extension_id in ("https://example.com/demo/:1.0.0", "https://example.com/demo/__"):
            with self.subTest(extension_id=extension_id), self.assertRaisesRegex(ValueError, "cannot name a crate"):
                build_crates.short_name(extension_id)


class ManifestTests(unittest.TestCase):
    def test_the_manifest_lists_each_digest_in_byte_order(self):
        files = {"b.txt": b"b", "B.txt": b"B", "a/z.txt": b"z", "_.txt": b""}
        expected = (
            "apiVersion: runtimeconditions.io/file-manifest/v1alpha1\n"
            "kind: RuntimeConditionsFileManifest\n"
            "files:\n"
            f"    B.txt: {hashlib.sha256(b'B').hexdigest()}\n"
            f"    _.txt: {hashlib.sha256(b'').hexdigest()}\n"
            f"    a/z.txt: {hashlib.sha256(b'z').hexdigest()}\n"
            f"    b.txt: {hashlib.sha256(b'b').hexdigest()}\n"
        )
        self.assertEqual(build_crates.manifest_text(files), expected)

    def test_both_manifests_are_added(self):
        with tempfile.TemporaryDirectory() as directory:
            crate = Path(directory)
            (crate / "src").mkdir()
            (crate / "runtimeconditions").mkdir()
            (crate / "Cargo.toml").write_text("[package]\n")
            (crate / "src/lib.rs").write_text("pub fn demo() {}\n")
            (crate / "runtimeconditions/runtimeconditions.bindings.yaml").write_text("kind: Demo\n")
            (crate / "runtimeconditions/runtimeconditions.extension.yaml").write_text("kind: Demo\n")
            build_crates.add_manifests(crate)

            inner = yaml.safe_load((crate / "runtimeconditions" / build_crates.MANIFEST).read_text())
            self.assertEqual(
                sorted(inner["files"]),
                ["runtimeconditions.bindings.yaml", "runtimeconditions.extension.yaml"],
            )
            outer = yaml.safe_load((crate / build_crates.MANIFEST).read_text())
            self.assertNotIn(build_crates.MANIFEST, outer["files"])
            self.assertEqual(
                sorted(outer["files"]),
                [
                    "Cargo.toml",
                    "runtimeconditions/runtimeconditions.bindings.yaml",
                    "runtimeconditions/runtimeconditions.extension.yaml",
                    "runtimeconditions/runtimeconditions.file-manifest.yaml",
                    "src/lib.rs",
                ],
            )
            for path, digest in outer["files"].items():
                self.assertEqual(digest, hashlib.sha256((crate / path).read_bytes()).hexdigest(), path)

    def test_old_manifests_are_replaced_and_not_listed(self):
        with tempfile.TemporaryDirectory() as directory:
            crate = Path(directory)
            (crate / "runtimeconditions").mkdir()
            (crate / "Cargo.toml").write_text("[package]\n")
            (crate / build_crates.MANIFEST).write_text("old\n")
            (crate / "runtimeconditions" / build_crates.MANIFEST).write_text("old\n")
            build_crates.add_manifests(crate)
            inner = yaml.safe_load((crate / "runtimeconditions" / build_crates.MANIFEST).read_text())
            self.assertIsNone(inner["files"])
            outer = yaml.safe_load((crate / build_crates.MANIFEST).read_text())
            self.assertEqual(sorted(outer["files"]), ["Cargo.toml", "runtimeconditions/runtimeconditions.file-manifest.yaml"])


class TargetTests(unittest.TestCase):
    def test_the_target_names_the_crate_and_its_dependencies(self):
        root = "https://runtimeconditions.io/conformance/transitive-middle:1.0.0"
        leaf = "https://runtimeconditions.io/conformance/transitive-leaf:1.0.0"
        target = build_crates.target(root, [leaf], "a" * 64)
        self.assertEqual(target["packageKey"], "conformance-transitive-middle")
        self.assertEqual(target["rootExtension"], root)
        self.assertEqual(target["crateName"], "rc-conformance-transitive-middle")
        self.assertEqual(target["libName"], "rc_conformance_transitive_middle")
        self.assertEqual(target["version"], "1.0.0")
        self.assertEqual(target["sourceDirectory"], "bindings/conformance-transitive-middle/rust")
        self.assertEqual(target["emitterSha256"], "a" * 64)
        self.assertEqual(
            target["dependencies"],
            [
                {
                    "extension": leaf,
                    "crateName": "rc-conformance-transitive-leaf",
                    "libName": "rc_conformance_transitive_leaf",
                    "version": "1.0.0",
                }
            ],
        )

    def test_the_target_fields_are_valid(self):
        dependency = f"{BASE}widget-base:1.0.0"
        target = build_crates.target(f"{BASE}widget:1.0.0", [dependency], "0" * 64)
        check_fields(self, {k: v for k, v in target.items() if k != "dependencies"}, TARGET_FIELDS)
        self.assertEqual(len(target["dependencies"]), 1)
        check_fields(self, target["dependencies"][0], DEPENDENCY_FIELDS)
        self.assertNotIn("registryId", target)

    def test_a_target_without_dependencies_has_an_empty_list(self):
        self.assertEqual(build_crates.target(f"{BASE}widget:1.0.0", [], "0" * 64)["dependencies"], [])

    @unittest.skipUnless(os.environ.get("RC_EXTENSIONS"), "RC_EXTENSIONS is not set")
    def test_the_target_matches_the_emitter_schema(self):
        schema = yaml.safe_load(Path(os.environ["RC_EXTENSIONS"], TARGET_SCHEMA).read_text())
        target = build_crates.target(f"{BASE}widget:1.0.0", [f"{BASE}widget-base:1.0.0"], "0" * 64)
        check_schema(self, target, schema)

    def test_the_direct_dependencies_are_those_of_the_root(self):
        model = {
            "rootExtension": {"id": "root"},
            "extensions": [{"id": "leaf"}, {"id": "root", "dependencies": ["middle"]}, {"id": "middle", "dependencies": ["leaf"]}],
        }
        self.assertEqual(build_crates.direct_dependencies(model), ["middle"])
        model["extensions"][1] = {"id": "root"}
        self.assertEqual(build_crates.direct_dependencies(model), [])
        model["extensions"].pop(1)
        with self.assertRaisesRegex(ValueError, "does not list its root extension root"):
            build_crates.direct_dependencies(model)


class ReadCaseTests(unittest.TestCase):
    def test_each_definition_is_read_by_its_id(self):
        with tempfile.TemporaryDirectory() as directory:
            case_dir = write_case(directory, "01-demo", {"root.yaml": definition("widget"), "base.yaml": definition("widget-base")})
            (case_dir / "notes.txt").write_text("not a definition")
            found = build_crates.read_case(case_dir)
            self.assertEqual(sorted(found), [f"{BASE}widget-base:1.0.0", f"{BASE}widget:1.0.0"])
            file, data = found[f"{BASE}widget:1.0.0"]
            self.assertEqual(file.name, "root.yaml")
            self.assertEqual(data, (case_dir / "root.yaml").read_bytes())

    def test_two_files_with_one_id_are_refused(self):
        with tempfile.TemporaryDirectory() as directory:
            case_dir = write_case(directory, "01-demo", {"a.yaml": definition("widget"), "b.yaml": definition("widget", note="other")})
            with self.assertRaisesRegex(ValueError, "a.yaml and b.yaml in 01-demo both define"):
                build_crates.read_case(case_dir)


class BuildTests(unittest.TestCase):
    def test_each_extension_becomes_one_crate_with_its_resources(self):
        with tempfile.TemporaryDirectory() as directory:
            built, skipped, output = run_build(
                directory,
                {
                    "01-single": {"root.yaml": definition("widget")},
                    "02-pair": {"root.yaml": definition("gadget", ["gadget-base"]), "dependency.yaml": definition("gadget-base")},
                },
            )
            self.assertEqual(skipped, [])
            self.assertEqual(built, ["rc-conformance-widget", "rc-conformance-gadget-base", "rc-conformance-gadget"])
            self.assertEqual(sorted(p.name for p in output.iterdir()), ["gadget", "gadget-base", "widget"])

            crate = output / "gadget"
            self.assertIn('rc-conformance-gadget-base = "^1.0.0"', (crate / "Cargo.toml").read_text())
            resources = crate / build_crates.RESOURCES
            self.assertEqual(
                (resources / "runtimeconditions.extension.yaml").read_bytes(),
                Path(directory, "extensions", build_crates.CASES, "02-pair/root.yaml").read_bytes(),
            )
            model = yaml.safe_load((resources / "runtimeconditions.binding-model.yaml").read_text())
            self.assertEqual(model["rootExtension"]["id"], f"{BASE}gadget:1.0.0")
            outer = yaml.safe_load((crate / build_crates.MANIFEST).read_text())
            listed = sorted(p.relative_to(crate).as_posix() for p in crate.rglob("*") if p.is_file())
            listed.remove(build_crates.MANIFEST)
            self.assertEqual(sorted(outer["files"]), listed)

    def test_rejected_cases_and_failed_crates_are_skipped_and_reported(self):
        with tempfile.TemporaryDirectory() as directory:
            built, skipped, output = run_build(
                directory,
                {
                    "01-good": {"root.yaml": definition("widget")},
                    "02-rejected": {"root.yaml": definition("rejected-root"), "other.yaml": definition("not-built")},
                    "03-unverified": {"root.yaml": definition("unverified")},
                },
            )
            self.assertEqual(built, ["rc-conformance-widget"])
            self.assertEqual(len(skipped), 2)
            self.assertRegex(skipped[0], r"^02-rejected: normalize: .*rejected-root:1.0.0 is rejected$")
            self.assertEqual(skipped[1], "03-unverified rc-conformance-unverified: verify: rc-conformance-unverified differs from its model")
            self.assertEqual([p.name for p in output.iterdir()], ["widget"])

    def test_one_extension_in_two_cases_gives_one_crate(self):
        with tempfile.TemporaryDirectory() as directory:
            built, skipped, output = run_build(
                directory,
                {
                    "01-base": {"root.yaml": definition("widget")},
                    "02-user": {"root.yaml": definition("widget-user", ["widget"]), "dependency.yaml": definition("widget")},
                },
            )
            self.assertEqual(skipped, [])
            self.assertEqual(built, ["rc-conformance-widget", "rc-conformance-widget-user"])
            extension = Path(output, "widget", build_crates.RESOURCES, "runtimeconditions.extension.yaml")
            self.assertEqual(extension.read_bytes(), Path(directory, "extensions", build_crates.CASES, "01-base/root.yaml").read_bytes())

    def test_an_extension_that_failed_in_one_case_is_tried_again_in_the_next(self):
        with tempfile.TemporaryDirectory() as directory:
            built, skipped, output = run_build(
                directory,
                {
                    "01-flaky": {"root.yaml": definition("widget")},
                    "02-user": {"root.yaml": definition("widget-user", ["widget"]), "dependency.yaml": definition("widget")},
                },
            )
            self.assertEqual(skipped, ["01-flaky rc-conformance-widget: emit: flaky case"])
            self.assertEqual(built, ["rc-conformance-widget", "rc-conformance-widget-user"])
            self.assertEqual(sorted(p.name for p in output.iterdir()), ["widget", "widget-user"])

    def test_two_ids_with_one_crate_name_fail(self):
        with tempfile.TemporaryDirectory() as directory:
            other = yaml.safe_dump({"metadata": {"id": "https://example.com/other/widget:1.0.0", "version": "1.0.0"}})
            cases = {"01-base": {"root.yaml": definition("widget")}, "02-other": {"root.yaml": other}}
            with self.assertRaisesRegex(
                SystemExit,
                r"^build-test-crates: https://example.com/demo/widget:1.0.0 and https://example.com/other/widget:1.0.0 "
                r"would both be the crate rc-conformance-widget$",
            ):
                run_build(directory, cases)

    def test_one_id_with_different_definitions_in_two_cases_fails(self):
        with tempfile.TemporaryDirectory() as directory:
            cases = {
                "01-base": {"root.yaml": definition("widget")},
                "02-user": {"root.yaml": definition("widget-user", ["widget"]), "dependency.yaml": definition("widget", note="changed")},
            }
            with self.assertRaisesRegex(SystemExit, r"widget:1.0.0 has different definitions in two cases"):
                run_build(directory, cases)

    def test_an_existing_output_directory_is_refused(self):
        with tempfile.TemporaryDirectory() as directory:
            Path(directory, "crates").mkdir()
            with self.assertRaises(FileExistsError):
                run_build(directory, {"01-single": {"root.yaml": definition("widget")}})

    def test_a_missing_cases_directory_is_refused(self):
        with tempfile.TemporaryDirectory() as directory:
            args = argparse.Namespace(
                extensions=Path(directory),
                normalizer=Path(directory, "normalizer"),
                emitter=Path(directory, "emitter"),
                output=Path(directory, "crates"),
            )
            with self.assertRaisesRegex(SystemExit, "is not a directory"):
                build_crates.build(args)
            self.assertFalse(args.output.exists())


class CommandTests(unittest.TestCase):
    def test_a_failing_command_reports_its_first_error_line(self):
        command = [sys.executable, "-c", "import sys; sys.stderr.write('first\\nsecond\\n'); sys.exit(3)"]
        with self.assertRaisesRegex(RuntimeError, "^first$"):
            build_crates.run(command)

    def test_a_silent_failing_command_reports_its_exit_status(self):
        with self.assertRaisesRegex(RuntimeError, "^exit status 4$"):
            build_crates.run([sys.executable, "-c", "import sys; sys.exit(4)"])

    def test_the_constants_name_conformance_crates(self):
        self.assertTrue(re.fullmatch(SEMVER, build_crates.VERSION))
        self.assertEqual(build_crates.CRATE_PREFIX, "rc-conformance-")
        self.assertTrue(build_crates.CASES.endswith("model/conformance/cases"))


if __name__ == "__main__":
    unittest.main()
