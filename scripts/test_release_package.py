"""Tests for scripts/release-package.py and the release configuration.

Run: python3 -m unittest discover -s scripts -p 'test_*.py'
"""

import contextlib
import hashlib
import importlib.util
import io
import os
from pathlib import Path
import re
import shutil
import tarfile
import tempfile
import unittest
from unittest import mock

SCRIPT = Path(__file__).with_name("release-package.py")
ROOT = SCRIPT.parent.parent
spec = importlib.util.spec_from_file_location("release_package", SCRIPT)
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)

EPOCH = 1700000000


def fake_repository(directory, version="1.2.3", locked=None):
    """A directory with the files the helper reads: Cargo.toml, Cargo.lock, README.md, LICENSE, distribution/."""
    root = Path(directory)
    (root / "Cargo.toml").write_text(
        f'[package]\nname = "runtimeconditions-rust-profiler"\nversion = "{version}"\nedition = "2024"\n')
    (root / "Cargo.lock").write_text(
        'version = 4\n\n[[package]]\nname = "serde_json"\nversion = "1.0.157"\n\n'
        f'[[package]]\nname = "runtimeconditions-rust-profiler"\nversion = "{locked or version}"\n')
    (root / "README.md").write_text("readme\n")
    (root / "LICENSE").write_text("license\n")
    shutil.copytree(ROOT / "distribution", root / "distribution")
    return root


def fake_binary(directory, content=b"\x7fELF pretend executable"):
    path = Path(directory) / "rc-profiler-rust"
    path.write_bytes(content)
    return path


class TagTests(unittest.TestCase):
    def test_a_stable_tag_has_no_suffix(self):
        for tag in ("v0.1.0", "v1.20.3", "v10.0.0"):
            self.assertTrue(release.STABLE.fullmatch(tag), tag)
        for tag in ("v0.1.0-rc.1", "0.1.0", "v1.0", "v01.0.0", "v1.0.0+build", "main", ""):
            self.assertFalse(release.STABLE.fullmatch(tag), tag)

    def test_any_release_tag_may_have_a_prerelease_suffix(self):
        for tag in ("v0.1.0", "v0.1.0-rc.1", "v2.0.0-beta.2", "v1.0.0-alpha"):
            self.assertTrue(release.ANY.fullmatch(tag), tag)
        for tag in ("0.1.0", "v1.0", "v1.0.0.1", "v1.0.0-", "v1.0.0-rc..1", "v1.0.0+build", "main"):
            self.assertFalse(release.ANY.fullmatch(tag), tag)


class VersionTests(unittest.TestCase):
    def test_the_tag_must_name_the_cargo_version(self):
        with tempfile.TemporaryDirectory() as directory:
            root = fake_repository(directory, "1.2.3")
            self.assertEqual(release.check_version(root, "v1.2.3"), ("1.2.3", "v1.2.3", True))
            self.assertEqual(release.check_version(root), ("1.2.3", "v1.2.3", True))
            with self.assertRaisesRegex(ValueError, "does not match the version 1.2.3"):
                release.check_version(root, "v1.2.4")
            with self.assertRaisesRegex(ValueError, "not of the form"):
                release.check_version(root, "1.2.3")

    def test_a_prerelease_version_is_not_stable(self):
        with tempfile.TemporaryDirectory() as directory:
            root = fake_repository(directory, "0.2.0-rc.1")
            self.assertEqual(release.check_version(root, "v0.2.0-rc.1"), ("0.2.0-rc.1", "v0.2.0-rc.1", False))

    def test_cargo_lock_must_have_the_same_version(self):
        with tempfile.TemporaryDirectory() as directory:
            root = fake_repository(directory, "1.2.3", locked="1.2.2")
            with self.assertRaisesRegex(ValueError, "Cargo.lock has"):
                release.check_version(root)

    def test_the_repository_version_is_releasable(self):
        version, tag, _ = release.check_version(ROOT)
        self.assertEqual(tag, "v" + version)

    def test_github_output_gets_three_lines(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory, "out")
            version, _, stable = release.check_version(ROOT)
            with contextlib.redirect_stdout(io.StringIO()):
                release.main(["check-version", "--github-output", str(output)])
            self.assertEqual(output.read_text(),
                             f"version={version}\ntag=v{version}\nstable={'true' if stable else 'false'}\n")


class ArchiveTests(unittest.TestCase):
    def test_equal_input_gives_equal_bytes_with_fixed_owner_time_and_modes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory, "root")
            top = root / "rc-profiler-rust_1.2.3_linux_amd64"
            top.mkdir(parents=True)
            (top / "rc-profiler-rust").write_bytes(b"binary")
            (top / "rc-profiler-rust").chmod(0o755)
            (top / "LICENSE").write_text("license")
            (top / "LICENSE").chmod(0o600)
            first, second = Path(directory, "a.tar.gz"), Path(directory, "b.tar.gz")
            release.make_archive(root, first, EPOCH)
            os.utime(top / "LICENSE", (1, 1))
            release.make_archive(root, second, EPOCH)
            self.assertEqual(first.read_bytes(), second.read_bytes())
            with tarfile.open(first) as archive:
                members = {m.name: m for m in archive.getmembers()}
            self.assertEqual(sorted(members), [top.name, f"{top.name}/LICENSE", f"{top.name}/rc-profiler-rust"])
            self.assertTrue(all(m.uid == 0 and m.gid == 0 and m.uname == "" and m.mtime == EPOCH
                                for m in members.values()))
            self.assertEqual(members[f"{top.name}/rc-profiler-rust"].mode, 0o755)
            self.assertEqual(members[f"{top.name}/LICENSE"].mode, 0o644)
            self.assertEqual(members[top.name].mode, 0o755)

    def test_a_symbolic_link_is_refused(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory, "root")
            root.mkdir()
            (root / "link").symlink_to("elsewhere")
            with self.assertRaisesRegex(ValueError, "neither a file nor a directory"):
                release.make_archive(root, Path(directory, "a.tar.gz"), EPOCH)


class PackageTests(unittest.TestCase):
    def test_a_darwin_archive_holds_the_executable_readme_and_license(self):
        with tempfile.TemporaryDirectory() as directory, mock.patch.dict(os.environ, {"SOURCE_DATE_EPOCH": str(EPOCH)}):
            root = fake_repository(Path(directory))
            binary = fake_binary(directory)
            output = Path(directory, "out")
            release.package("v1.2.3", binary, "darwin_arm64", output, False, repository=root)
            self.assertEqual([p.name for p in output.iterdir()], ["rc-profiler-rust_1.2.3_darwin_arm64.tar.gz"])
            with tarfile.open(output / "rc-profiler-rust_1.2.3_darwin_arm64.tar.gz") as archive:
                names = archive.getnames()
                content = archive.extractfile("rc-profiler-rust_1.2.3_darwin_arm64/rc-profiler-rust").read()
            self.assertEqual(names, ["rc-profiler-rust_1.2.3_darwin_arm64",
                                     "rc-profiler-rust_1.2.3_darwin_arm64/LICENSE",
                                     "rc-profiler-rust_1.2.3_darwin_arm64/README.md",
                                     "rc-profiler-rust_1.2.3_darwin_arm64/rc-profiler-rust"])
            self.assertEqual(content, binary.read_bytes())

    def test_two_runs_give_the_same_archive(self):
        with tempfile.TemporaryDirectory() as directory, mock.patch.dict(os.environ, {"SOURCE_DATE_EPOCH": str(EPOCH)}):
            root = fake_repository(Path(directory))
            binary = fake_binary(directory)
            for out in ("a", "b"):
                release.package("v1.2.3-rc.1", binary, "linux_arm64", Path(directory, out), False, repository=root)
            name = "rc-profiler-rust_1.2.3-rc.1_linux_arm64.tar.gz"
            self.assertEqual(Path(directory, "a", name).read_bytes(), Path(directory, "b", name).read_bytes())

    def test_system_packages_are_built_with_nfpm_for_the_target_architecture(self):
        calls = []

        def fake_run(args, *, cwd=None, env=None):
            calls.append((args, cwd, env))
            root = Path(cwd)
            self.assertTrue(os.access(root / "usr/bin/rc-profiler-rust", os.X_OK))
            self.assertEqual((root / "usr/share/doc/rc-profiler-rust/copyright").read_text(), "license\n")
            self.assertEqual((root / "usr/share/doc/rc-profiler-rust/README.md").read_text(), "readme\n")
            target = Path(args[args.index("--target") + 1])
            packager = args[args.index("--packager") + 1]
            name = {"deb": "rc-profiler-rust_1.2.3-1_arm64.deb", "rpm": "rc-profiler-rust-1.2.3-1.aarch64.rpm"}[packager]
            (target / name).write_bytes(b"package")

        with tempfile.TemporaryDirectory() as directory, mock.patch.dict(os.environ, {"SOURCE_DATE_EPOCH": str(EPOCH)}), \
                mock.patch.object(release, "run", fake_run):
            root = fake_repository(Path(directory))
            output = Path(directory, "out")
            release.package("v1.2.3", fake_binary(directory), "linux_arm64", output, True, repository=root)
            self.assertEqual(sorted(p.name for p in output.iterdir()), [
                "rc-profiler-rust-1.2.3-1.aarch64.rpm",
                "rc-profiler-rust_1.2.3-1_arm64.deb",
                "rc-profiler-rust_1.2.3_linux_arm64.tar.gz",
            ])
        self.assertEqual([c[0][c[0].index("--packager") + 1] for c in calls], ["deb", "rpm"])
        for args, _, env in calls:
            self.assertEqual(args[:4], ["nfpm", "package", "--config", str(root.resolve() / "distribution/nfpm.yaml")])
            self.assertEqual((env["GOARCH"], env["PACKAGE_VERSION"], env["SOURCE_DATE_EPOCH"]), ("arm64", "1.2.3", str(EPOCH)))

    def test_refusals(self):
        with tempfile.TemporaryDirectory() as directory:
            root = fake_repository(Path(directory))
            binary = fake_binary(directory)
            cases = [
                (("1.2.3", binary, "linux_amd64", False), "vMAJOR.MINOR.PATCH"),
                (("v1.2.3", binary, "windows_amd64", False), "unknown target"),
                (("v1.2.3-rc.1", binary, "linux_amd64", True), "stable"),
                (("v1.2.3", binary, "darwin_arm64", True), "Linux targets only"),
                (("v1.2.3", Path(directory, "missing"), "linux_amd64", False), "is not a file"),
            ]
            for (tag, path, target, system), message in cases:
                with self.subTest(tag=tag, target=target), self.assertRaisesRegex(ValueError, message):
                    release.package(tag, path, target, Path(directory, "out"), system, repository=root)
            busy = Path(directory, "busy")
            busy.mkdir()
            (busy / "file").write_text("x")
            with self.assertRaisesRegex(ValueError, "new or empty"):
                release.package("v1.2.3", binary, "linux_amd64", busy, False, repository=root)


class FinishTests(unittest.TestCase):
    def assets(self, directory, version, stable):
        assets = Path(directory, "assets")
        assets.mkdir()
        for name in release.expected_assets(version, stable):
            (assets / name).write_bytes(name.encode())
        return assets

    def test_a_stable_release_gets_the_formula_and_checksums(self):
        with tempfile.TemporaryDirectory() as directory:
            assets = self.assets(directory, "1.2.3", True)
            release.finish("v1.2.3", assets)
            names = sorted(p.name for p in assets.iterdir())
            self.assertEqual(names, sorted([
                "SHA256SUMS",
                "rc-profiler-rust-1.2.3-1.aarch64.rpm",
                "rc-profiler-rust-1.2.3-1.x86_64.rpm",
                "rc-profiler-rust.rb",
                "rc-profiler-rust_1.2.3-1_amd64.deb",
                "rc-profiler-rust_1.2.3-1_arm64.deb",
                "rc-profiler-rust_1.2.3_darwin_amd64.tar.gz",
                "rc-profiler-rust_1.2.3_darwin_arm64.tar.gz",
                "rc-profiler-rust_1.2.3_linux_amd64.tar.gz",
                "rc-profiler-rust_1.2.3_linux_arm64.tar.gz",
            ]))
            lines = (assets / "SHA256SUMS").read_text().splitlines()
            self.assertEqual([line.split("  ")[1] for line in lines], [n for n in names if n != "SHA256SUMS"])
            for line in lines:
                digest, name = line.split("  ")
                self.assertEqual(digest, hashlib.sha256((assets / name).read_bytes()).hexdigest())
            formula = (assets / "rc-profiler-rust.rb").read_text()
            self.assertIn('version "1.2.3"', formula)
            for target in release.TARGETS:
                digest = hashlib.sha256(f"rc-profiler-rust_1.2.3_{target}.tar.gz".encode()).hexdigest()
                self.assertIn(f'_{target}.tar.gz"\n      sha256 "{digest}"', formula)

    def test_a_prerelease_has_archives_and_checksums_only(self):
        with tempfile.TemporaryDirectory() as directory:
            assets = self.assets(directory, "1.2.3-rc.1", False)
            release.finish("v1.2.3-rc.1", assets)
            names = sorted(p.name for p in assets.iterdir())
            self.assertEqual(len(names), 5)
            self.assertIn("SHA256SUMS", names)
            self.assertFalse(any(n.endswith((".deb", ".rpm", ".rb")) for n in names))

    def test_a_missing_or_unexpected_file_is_refused(self):
        with tempfile.TemporaryDirectory() as directory:
            assets = self.assets(directory, "1.2.3", True)
            (assets / "rc-profiler-rust_1.2.3-1_arm64.deb").unlink()
            with self.assertRaisesRegex(ValueError, "missing rc-profiler-rust_1.2.3-1_arm64.deb"):
                release.finish("v1.2.3", assets)
        with tempfile.TemporaryDirectory() as directory:
            assets = self.assets(directory, "1.2.3", True)
            (assets / "notes.txt").write_text("x")
            with self.assertRaisesRegex(ValueError, "unexpected files: notes.txt"):
                release.finish("v1.2.3", assets)
        with tempfile.TemporaryDirectory() as directory:
            assets = self.assets(directory, "1.2.3", True)
            (assets / "rc-profiler-rust_1.2.3_linux_amd64.tar.gz").write_bytes(b"")
            with self.assertRaisesRegex(ValueError, "non-empty"):
                release.finish("v1.2.3", assets)


class FormulaTests(unittest.TestCase):
    def setUp(self):
        self.template = (ROOT / "distribution/homebrew/rc-profiler-rust.rb").read_text()

    def test_every_release_field_is_filled_in(self):
        digests = {target: f"{i:064x}" for i, target in enumerate(release.TARGETS)}
        rendered = release.render_formula(self.template, "1.2.3", digests)
        self.assertNotIn("{{", rendered)
        self.assertIn('version "1.2.3"', rendered)
        with self.assertRaisesRegex(ValueError, "unresolved"):
            release.render_formula(self.template + "# {{OTHER}}\n", "1.2.3", digests)

    def test_each_archive_url_is_followed_by_its_checksum(self):
        # The tap updates a formula by finding each archive URL and the sha256 line after it.
        for target in release.TARGETS:
            url = ("https://github.com/runtimeconditions/rust-rc-profiler/releases/download/v#{version}/"
                   f"rc-profiler-rust_#{{version}}_{target}.tar.gz")
            pattern = re.compile(r'url "' + re.escape(url) + r'"\n\s+sha256 "\{\{SHA256_' + target.upper() + r'\}\}"')
            self.assertEqual(len(pattern.findall(self.template)), 1, target)

    def test_the_formula_installs_the_executable(self):
        self.assertIn('bin.install "rc-profiler-rust"', self.template)
        self.assertIn('license "Apache-2.0"', self.template)


class ConfigurationTests(unittest.TestCase):
    def test_nfpm_names_the_package_and_its_license(self):
        config = (ROOT / "distribution/nfpm.yaml").read_text()
        self.assertIn("\nname: rc-profiler-rust\n", config)
        self.assertIn("\nlicense: Apache-2.0\n", config)
        self.assertIn("\narch: ${GOARCH}\n", config)
        self.assertIn("\nversion: ${PACKAGE_VERSION}\n", config)

    def test_every_action_is_pinned_by_commit(self):
        for workflow in sorted((ROOT / ".github/workflows").glob("*.yml")):
            for line in workflow.read_text().splitlines():
                match = re.search(r"\buses:\s*(\S+)(.*)$", line)
                if not match or match.group(1).startswith("./"):
                    continue
                with self.subTest(workflow=workflow.name, line=line.strip()):
                    self.assertRegex(match.group(1), r"^[\w.-]+/[\w.-]+@[0-9a-f]{40}$")
                    self.assertRegex(match.group(2), r"^ # v\d+\.\d+\.\d+$")

    def test_the_release_announces_the_rust_profiler(self):
        workflow = (ROOT / ".github/workflows/release.yml").read_text()
        self.assertEqual(workflow.count("event-type: rc-profiler-rust-release-published"), 2)
        for repository in ("runtimeconditions/homebrew-tools", "runtimeconditions/packages"):
            self.assertIn(f"repository: {repository}\n", workflow)
        for target in release.TARGETS:
            self.assertIn(f"- target: {target}\n", workflow)

    def test_the_toolchain_is_an_exact_version(self):
        toolchain = (ROOT / "rust-toolchain.toml").read_text()
        self.assertRegex(toolchain, r'(?m)^channel = "\d+\.\d+\.\d+"$')


if __name__ == "__main__":
    unittest.main()
