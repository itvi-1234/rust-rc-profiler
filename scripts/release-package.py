#!/usr/bin/env python3
"""Build the release files of the Rust profiler.

The release has one native executable per platform. Three commands build it:

  check-version [--tag TAG] [--github-output FILE]
      Read the version from Cargo.toml and check that Cargo.lock has the same one. With --tag,
      the tag must be v<that version>. Prints version=, tag= and stable= lines (and appends them
      to FILE, for GitHub Actions).

  package --version TAG --binary FILE --target TARGET --output DIR [--system-packages]
      Pack one built executable. TARGET is linux_amd64, linux_arm64, darwin_amd64 or darwin_arm64.
      Writes into DIR (new or empty):

        rc-profiler-rust_<v>_<target>.tar.gz          the executable, README.md and LICENSE

      and for a Linux target, when --system-packages is given (stable tags only):

        rc-profiler-rust_<v>-1_<amd64|arm64>.deb      the executable in /usr/bin, for apt
        rc-profiler-rust-<v>-1.<x86_64|aarch64>.rpm   the same, for yum and dnf

      The deb and rpm are built with nfpm, which must be on PATH.

  finish --version TAG --assets DIR
      Check that DIR holds exactly the files of one release, then add, for a stable tag, the
      Homebrew formula rc-profiler-rust.rb, and in every case SHA256SUMS.

Every archive and package is reproducible: entries are sorted, owners are root, and every time
stamp is SOURCE_DATE_EPOCH, or the time of the last commit when it is not set.
"""

import argparse
import gzip
import hashlib
import io
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile

NAME = "rc-profiler-rust"
PACKAGE = "runtimeconditions-rust-profiler"
STABLE = re.compile(r"^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$")
ANY = re.compile(r"^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$")
# Release targets: <os>_<arch> as used in file names, with the deb and rpm names of the architecture.
TARGETS = {
    "linux_amd64": {"deb": "amd64", "rpm": "x86_64"},
    "linux_arm64": {"deb": "arm64", "rpm": "aarch64"},
    "darwin_amd64": {},
    "darwin_arm64": {},
}
ROOT = Path(__file__).resolve().parent.parent


def run(args, *, cwd=None, env=None):
    subprocess.run(args, cwd=cwd, env=env, check=True)


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def write_atomic(path, text):
    path = Path(path)
    temporary = path.with_name(path.name + ".tmp")
    temporary.write_text(text)
    os.replace(temporary, path)


# ---------------------------------------------------------------- versions


def load_toml(path):
    import tomllib  # Python 3.11 or newer; only check-version needs it.

    with open(path, "rb") as handle:
        return tomllib.load(handle)


def cargo_version(repository):
    """The package version in Cargo.toml, checked against the root package entry in Cargo.lock."""
    manifest = load_toml(Path(repository) / "Cargo.toml")
    package = manifest.get("package", {})
    if package.get("name") != PACKAGE:
        raise ValueError(f"Cargo.toml must describe the package {PACKAGE}")
    version = package.get("version")
    if not isinstance(version, str):
        raise ValueError("Cargo.toml must have a literal package version")
    if not ANY.fullmatch("v" + version):
        raise ValueError(f"Cargo.toml version {version} is not of the form MAJOR.MINOR.PATCH[-PRERELEASE]")
    lock = load_toml(Path(repository) / "Cargo.lock")
    locked = [entry.get("version") for entry in lock.get("package", []) if entry.get("name") == PACKAGE]
    if locked != [version]:
        raise ValueError(f"Cargo.lock has {PACKAGE} {locked or 'missing'} but Cargo.toml has {version}; run cargo check and commit Cargo.lock")
    return version


def check_version(repository, tag=None):
    """Return (version, tag, stable). A tag, when given, must be v<Cargo.toml version>."""
    version = cargo_version(repository)
    expected = "v" + version
    if tag is not None:
        if not ANY.fullmatch(tag):
            raise ValueError(f"release tag {tag} is not of the form vMAJOR.MINOR.PATCH[-PRERELEASE]")
        if tag != expected:
            raise ValueError(f"release tag {tag} does not match the version {version} in Cargo.toml; tag {expected} instead, or bump Cargo.toml")
    return version, expected, bool(STABLE.fullmatch(expected))


# ---------------------------------------------------------------- archives and packages


def source_date_epoch(repository):
    value = os.environ.get("SOURCE_DATE_EPOCH")
    if value is not None:
        return int(value)
    try:
        out = subprocess.run(["git", "log", "-1", "--format=%ct"], cwd=repository, check=True,
                             capture_output=True, text=True)
        return int(out.stdout.strip())
    except (OSError, subprocess.CalledProcessError, ValueError):
        return 0


def normalize(root, epoch):
    """Give every file and directory under root the same modification time."""
    for path in [root, *root.rglob("*")]:
        os.utime(path, (epoch, epoch), follow_symlinks=False)


def make_archive(root, output, epoch):
    """Write root's contents to a tar.gz with sorted entries, fixed times and no owner names."""
    buffer = io.BytesIO()
    with gzip.GzipFile(fileobj=buffer, mode="wb", mtime=0) as compressed:
        with tarfile.open(fileobj=compressed, mode="w", format=tarfile.PAX_FORMAT) as archive:
            for path in sorted(root.rglob("*")):
                info = archive.gettarinfo(str(path), arcname=path.relative_to(root).as_posix())
                info.uid = info.gid = 0
                info.uname = info.gname = ""
                info.mtime = epoch
                if info.isdir():
                    info.mode = 0o755
                elif info.isreg():
                    info.mode = 0o755 if os.access(path, os.X_OK) else 0o644
                else:
                    raise ValueError(f"{path} is neither a file nor a directory")
                if info.isreg():
                    with open(path, "rb") as handle:
                        archive.addfile(info, handle)
                else:
                    archive.addfile(info)
    Path(output).write_bytes(buffer.getvalue())


def archive_name(version, target):
    return f"{NAME}_{version}_{target}.tar.gz"


def stage_archive(binary, repository, root, version, target, epoch):
    """Lay out rc-profiler-rust_<v>_<target>/ with the executable, README.md and LICENSE."""
    top = root / f"{NAME}_{version}_{target}"
    top.mkdir(parents=True)
    shutil.copyfile(binary, top / NAME)
    (top / NAME).chmod(0o755)
    for document in ("README.md", "LICENSE"):
        shutil.copyfile(repository / document, top / document)
        (top / document).chmod(0o644)
    normalize(root, epoch)


def stage_package_root(binary, repository, root, epoch):
    """Lay out the files the deb and rpm install, under root/usr."""
    usr = root / "usr"
    (usr / "bin").mkdir(parents=True)
    shutil.copyfile(binary, usr / "bin" / NAME)
    (usr / "bin" / NAME).chmod(0o755)
    documentation = usr / "share" / "doc" / NAME
    documentation.mkdir(parents=True)
    shutil.copyfile(repository / "LICENSE", documentation / "copyright")
    shutil.copyfile(repository / "README.md", documentation / "README.md")
    for path in documentation.iterdir():
        path.chmod(0o644)
    normalize(root, epoch)


def system_package_names(version, target):
    arch = TARGETS[target]
    return [f"{NAME}_{version}-1_{arch['deb']}.deb", f"{NAME}-{version}-1.{arch['rpm']}.rpm"]


def build_system_packages(package_root, repository, output, version, target, epoch):
    config = repository / "distribution" / "nfpm.yaml"
    env = dict(os.environ, GOARCH=TARGETS[target]["deb"], PACKAGE_VERSION=version, SOURCE_DATE_EPOCH=str(epoch))
    for packager in ("deb", "rpm"):
        run(["nfpm", "package", "--config", str(config), "--packager", packager, "--target", str(output)],
            cwd=package_root, env=env)
    for name in system_package_names(version, target):
        if not (output / name).is_file():
            raise ValueError(f"nfpm did not write {name}")


def ensure_empty(output):
    output = Path(output)
    if output.exists() and any(output.iterdir()):
        raise ValueError(f"{output} must be a new or empty directory")
    output.mkdir(parents=True, exist_ok=True)
    return output.resolve()


def package(tag, binary, target, output, system_packages, repository=ROOT):
    if not ANY.fullmatch(tag):
        raise ValueError("--version must be a vMAJOR.MINOR.PATCH tag, optionally with a prerelease suffix")
    if target not in TARGETS:
        raise ValueError(f"unknown target {target}; use one of {', '.join(TARGETS)}")
    if system_packages and not STABLE.fullmatch(tag):
        raise ValueError("system packages need a stable vMAJOR.MINOR.PATCH tag")
    if system_packages and not target.startswith("linux_"):
        raise ValueError("system packages are built for Linux targets only")
    binary = Path(binary)
    if not binary.is_file():
        raise ValueError(f"{binary} is not a file")
    version = tag[1:]
    repository = Path(repository).resolve()
    output = ensure_empty(output)
    epoch = source_date_epoch(repository)
    with tempfile.TemporaryDirectory(prefix=f"{NAME}-release-") as temporary:
        work = Path(temporary)
        stage_archive(binary, repository, work / "archive", version, target, epoch)
        make_archive(work / "archive", output / archive_name(version, target), epoch)
        if system_packages:
            stage_package_root(binary, repository, work / "package-root", epoch)
            build_system_packages(work / "package-root", repository, output, version, target, epoch)


# ---------------------------------------------------------------- release set


def expected_assets(version, stable):
    names = [archive_name(version, target) for target in TARGETS]
    if stable:
        names += [name for target in TARGETS if target.startswith("linux_")
                  for name in system_package_names(version, target)]
    return sorted(names)


def render_formula(template, version, archive_digests):
    """Fill in the Homebrew formula template: {{VERSION}} and {{SHA256_<TARGET>}} for each archive."""
    rendered = template.replace("{{VERSION}}", version)
    for target in TARGETS:
        rendered = rendered.replace("{{SHA256_" + target.upper() + "}}", archive_digests[target])
    if "{{" in rendered:
        raise ValueError("the Homebrew formula template has unresolved release fields")
    return rendered


def checksums(output):
    files = sorted(path for path in Path(output).iterdir() if path.name != "SHA256SUMS")
    return "".join(f"{sha256_file(path)}  {path.name}\n" for path in files)


def finish(tag, assets, repository=ROOT):
    if not ANY.fullmatch(tag):
        raise ValueError("--version must be a vMAJOR.MINOR.PATCH tag, optionally with a prerelease suffix")
    version = tag[1:]
    stable = bool(STABLE.fullmatch(tag))
    assets = Path(assets)
    present = sorted(path.name for path in assets.iterdir())
    expected = expected_assets(version, stable)
    missing = sorted(set(expected) - set(present))
    unexpected = sorted(set(present) - set(expected))
    if missing:
        raise ValueError(f"the release is missing {', '.join(missing)}")
    if unexpected:
        raise ValueError(f"the release directory has unexpected files: {', '.join(unexpected)}")
    for name in present:
        if not (assets / name).is_file() or (assets / name).stat().st_size == 0:
            raise ValueError(f"{name} is not a non-empty file")
    if stable:
        template = (Path(repository) / "distribution" / "homebrew" / f"{NAME}.rb").read_text()
        digests = {target: sha256_file(assets / archive_name(version, target)) for target in TARGETS}
        write_atomic(assets / f"{NAME}.rb", render_formula(template, version, digests))
    write_atomic(assets / "SHA256SUMS", checksums(assets))


# ---------------------------------------------------------------- command line


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)

    check = commands.add_parser("check-version", help="check Cargo.toml, Cargo.lock and the tag")
    check.add_argument("--tag", help="the release tag; it must be v<Cargo.toml version>")
    check.add_argument("--github-output", type=Path, help="append version=, tag= and stable= to this file")

    pack = commands.add_parser("package", help="pack one built executable")
    pack.add_argument("--version", required=True, help="release tag, such as v0.1.0")
    pack.add_argument("--binary", required=True, type=Path, help="the built rc-profiler-rust executable")
    pack.add_argument("--target", required=True, choices=sorted(TARGETS))
    pack.add_argument("--output", required=True, type=Path, help="new or empty directory")
    pack.add_argument("--system-packages", action="store_true", help="also build the deb and rpm (Linux, stable tags)")

    done = commands.add_parser("finish", help="check the release files, add the formula and SHA256SUMS")
    done.add_argument("--version", required=True, help="release tag, such as v0.1.0")
    done.add_argument("--assets", required=True, type=Path, help="directory with every packed file")

    args = parser.parse_args(argv)
    if args.command == "check-version":
        version, tag, stable = check_version(ROOT, args.tag)
        lines = f"version={version}\ntag={tag}\nstable={'true' if stable else 'false'}\n"
        print(lines, end="")
        if args.github_output:
            with open(args.github_output, "a") as handle:
                handle.write(lines)
    elif args.command == "package":
        package(args.version, args.binary, args.target, args.output, args.system_packages)
    else:
        finish(args.version, args.assets)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        raise SystemExit(f"release-package: {error}")
