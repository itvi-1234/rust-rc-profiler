//! Finds the project's workspace members and the binding crates in its
//! resolved dependency graph, and reads each binding crate's checked files.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::cargo::{Metadata, Package, PackageId};
use crate::error::{ProfilerError, Result, Stage};
use crate::schema::{self, Bundled, Validator};
use crate::yaml::{self, Limits, Value};

/// Directory inside a binding crate that holds the generated resources.
pub const RESOURCE_DIR: &str = "runtimeconditions";
/// The binding manifest. Its presence makes a package a binding crate.
pub const MANIFEST_FILE: &str = "runtimeconditions.bindings.yaml";
/// The binding model.
pub const MODEL_FILE: &str = "runtimeconditions.binding-model.yaml";
/// The extension definition.
pub const EXTENSION_FILE: &str = "runtimeconditions.extension.yaml";
/// File manifest name, used both at the crate root and in [`RESOURCE_DIR`].
pub const FILE_MANIFEST_FILE: &str = "runtimeconditions.file-manifest.yaml";

/// The project being profiled.
#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    /// `--project`, made absolute and canonical.
    pub root: PathBuf,
    pub metadata: Metadata,
    /// Workspace members whose Cargo.toml is inside `root`, sorted by
    /// (package name, version, id).
    pub members: Vec<PackageId>,
}

impl Project {
    /// A path relative to the project root with `/` separators, for messages.
    /// Paths outside the root are returned absolute.
    pub fn relative(&self, path: &Path) -> String {
        match path.strip_prefix(&self.root) {
            Ok(rel) => rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/"),
            Err(_) => path.to_string_lossy().into_owned(),
        }
    }

    pub fn member_packages(&self) -> Vec<&Package> {
        self.members
            .iter()
            .filter_map(|id| self.metadata.package(id))
            .collect()
    }
}

/// Loads the project:
/// 1. `<dir>/Cargo.toml` must exist, else stage `cargo`:
///    "no Cargo project found in <abs dir>; use --project to point at a directory with a Cargo.toml";
/// 2. [`crate::cargo::run_metadata`];
/// 3. members = workspace members whose manifest directory is inside the
///    canonical root (compare canonical paths); none is an error
///    ("no workspace member was found under <abs dir>").
pub fn load_project(dir: &Path) -> Result<Project> {
    let abs = absolute(dir);
    if !abs.join("Cargo.toml").is_file() {
        return Err(ProfilerError::new(
            Stage::Cargo,
            format!(
                "no Cargo project found in {}; use --project to point at a directory with a Cargo.toml",
                abs.display()
            ),
        ));
    }
    let root = abs.canonicalize().map_err(|e| {
        ProfilerError::new(
            Stage::Cargo,
            format!(
                "the project directory {} cannot be read: {e}",
                abs.display()
            ),
        )
    })?;
    let metadata = crate::cargo::run_metadata(&root)?;
    let mut members: Vec<&Package> = metadata
        .workspace_members
        .iter()
        .filter_map(|id| metadata.package(id))
        .filter(|p| {
            p.dir()
                .canonicalize()
                .map(|d| d.starts_with(&root))
                .unwrap_or(false)
        })
        .collect();
    members.sort_by(|a, b| (&a.name, &a.version, &a.id).cmp(&(&b.name, &b.version, &b.id)));
    members.dedup_by(|a, b| a.id == b.id);
    if members.is_empty() {
        return Err(ProfilerError::new(
            Stage::Cargo,
            format!("no workspace member was found under {}", abs.display()),
        ));
    }
    let members = members.iter().map(|p| p.id.clone()).collect();
    Ok(Project {
        root,
        metadata,
        members,
    })
}

/// `dir` made absolute against the current directory, without resolving links.
fn absolute(dir: &Path) -> PathBuf {
    if dir.is_absolute() {
        return dir.to_path_buf();
    }
    match std::env::current_dir() {
        Ok(cwd) => {
            let joined = cwd.join(dir);
            // Drop `.` parts so messages show a clean path.
            joined.components().collect()
        }
        Err(_) => dir.to_path_buf(),
    }
}

/// True when the package directory holds any generated binding file:
/// `runtimeconditions/runtimeconditions.bindings.yaml`,
/// `runtimeconditions/runtimeconditions.file-manifest.yaml` or the root
/// `runtimeconditions.file-manifest.yaml`, as a file or any other kind of
/// entry. A crate that lost one of them is still a binding crate, so
/// [`read_resources`] rejects it instead of it counting as an ordinary
/// dependency. Nothing outside the package directory is looked at.
pub fn is_binding_package(package: &Package) -> bool {
    let dir = package.dir();
    [
        dir.join(RESOURCE_DIR).join(MANIFEST_FILE),
        dir.join(RESOURCE_DIR).join(FILE_MANIFEST_FILE),
        dir.join(FILE_MANIFEST_FILE),
    ]
    .iter()
    .any(|path| std::fs::symlink_metadata(path).is_ok())
}

/// Every binding package in the resolved graph, sorted by (name, version, id).
pub fn binding_packages(metadata: &Metadata) -> Vec<&Package> {
    let mut found: Vec<&Package> = metadata
        .packages
        .iter()
        .filter(|p| is_binding_package(p))
        .collect();
    found.sort_by(|a, b| (&a.name, &a.version, &a.id).cmp(&(&b.name, &b.version, &b.id)));
    found
}

/// The files of one binding crate after both file manifests were checked.
#[derive(Clone, Debug, PartialEq)]
pub struct Resources {
    /// `<name>@<version>`, the location prefix for errors about this crate.
    pub label: String,
    pub manifest: Value,
    pub model: Value,
    pub extension: Value,
    /// The bytes of `src/lib.rs` and `src/bindings.rs`, already checked against
    /// the root file manifest.
    pub lib_rs: String,
    pub bindings_rs: String,
}

/// Reads one binding crate, failing closed (stage `bindings`). Order:
/// 1. resource file manifest `runtimeconditions/runtimeconditions.file-manifest.yaml`:
///    loaded with `Limits::NO_ALIASES`, valid against the file-manifest schema;
///    its `files` keys must equal exactly the regular files in `runtimeconditions/`
///    other than itself (a subdirectory or symlink there is an error), the three
///    resources must be listed, and every sha256 is recomputed;
/// 2. root file manifest `runtimeconditions.file-manifest.yaml` (required):
///    valid against the same schema; every listed path is relative, uses `/`,
///    has no `.`/`..` parts; every listed file except `Cargo.toml` must exist
///    and match; every file under `src/` and `runtimeconditions/` must be listed;
///    `src/lib.rs`, `src/bindings.rs` and the resource file manifest must be listed;
///    other files (README.md when unlisted, Cargo.toml.orig, .cargo_vcs_info.json,
///    .cargo-checksum.json, .cargo-ok, target/) are ignored;
/// 3. the manifest and model are loaded with `Limits::NO_ALIASES`, the extension
///    with `Limits::DEFAULT`.
///
/// Locations: `<name>@<version>/<relative file>[:line:col]`.
pub fn read_resources(package: &Package) -> Result<Resources> {
    let label = format!("{}@{}", package.name, package.version);
    let dir = package.dir();
    let mut checked = CheckedFiles::default();

    // 1. The resource file manifest and the files of runtimeconditions/.
    let resource_manifest_rel = format!("{RESOURCE_DIR}/{FILE_MANIFEST_FILE}");
    let resource_manifest = load_file_manifest(dir, &label, &resource_manifest_rel, &mut checked)?;
    let on_disk = list_resource_dir(dir, &label)?;
    for name in resource_manifest.keys() {
        if !on_disk.contains(name) {
            return Err(ProfilerError::at(
                Stage::Bindings,
                &label,
                format!(
                    "{RESOURCE_DIR}/{name} is listed in the resource file manifest but missing"
                ),
            ));
        }
    }
    for name in &on_disk {
        if !resource_manifest.contains_key(name) {
            return Err(ProfilerError::at(
                Stage::Bindings,
                &label,
                format!("{RESOURCE_DIR}/{name} is not listed in the resource file manifest"),
            ));
        }
    }
    for name in [MANIFEST_FILE, MODEL_FILE, EXTENSION_FILE] {
        if !resource_manifest.contains_key(name) {
            return Err(ProfilerError::at(
                Stage::Bindings,
                &label,
                format!("{RESOURCE_DIR}/{name} is not listed in the resource file manifest"),
            ));
        }
    }
    for (name, digest) in &resource_manifest {
        let rel = format!("{RESOURCE_DIR}/{name}");
        let bytes = checked.read(dir, &label, &rel)?;
        if &crate::canonical::sha256_hex(bytes) != digest {
            return Err(ProfilerError::at(
                Stage::Bindings,
                &label,
                format!("{rel} differs from its file manifest digest"),
            ));
        }
    }

    // 2. The root file manifest.
    let root_manifest = load_file_manifest(dir, &label, FILE_MANIFEST_FILE, &mut checked)?;
    for path in root_manifest.keys() {
        if !is_plain_relative(path) {
            return Err(ProfilerError::at(
                Stage::Bindings,
                &label,
                format!(
                    "{FILE_MANIFEST_FILE} lists the path \"{path}\", which is not a plain relative path"
                ),
            ));
        }
    }
    for path in [
        "src/lib.rs",
        "src/bindings.rs",
        resource_manifest_rel.as_str(),
    ] {
        if !root_manifest.contains_key(path) {
            return Err(ProfilerError::at(
                Stage::Bindings,
                &label,
                format!("{path} is not listed in the root file manifest"),
            ));
        }
    }
    let mut tree = Vec::new();
    for top in ["src", RESOURCE_DIR] {
        list_tree(dir, &label, top, &mut tree)?;
    }
    for path in &tree {
        if !root_manifest.contains_key(path) {
            return Err(ProfilerError::at(
                Stage::Bindings,
                &label,
                format!("{path} is not listed in the root file manifest"),
            ));
        }
    }
    for (path, digest) in &root_manifest {
        // cargo package and cargo vendor rewrite Cargo.toml; the package
        // identity comes from cargo metadata instead.
        if path == "Cargo.toml" {
            continue;
        }
        match find_regular_file(dir, path) {
            Found::Regular => {}
            Found::Missing => {
                return Err(ProfilerError::at(
                    Stage::Bindings,
                    &label,
                    format!("{path} is listed in the root file manifest but missing"),
                ));
            }
            Found::Problem(message) => {
                return Err(ProfilerError::at(Stage::Bindings, &label, message));
            }
        }
        let bytes = checked.read(dir, &label, path)?;
        if &crate::canonical::sha256_hex(bytes) != digest {
            return Err(ProfilerError::at(
                Stage::Bindings,
                &label,
                format!("{path} differs from its file manifest digest"),
            ));
        }
    }

    // 3. Parse the checked bytes; nothing is read from disk again.
    let manifest = checked.yaml(
        &label,
        &format!("{RESOURCE_DIR}/{MANIFEST_FILE}"),
        &Limits::NO_ALIASES,
    )?;
    let model = checked.yaml(
        &label,
        &format!("{RESOURCE_DIR}/{MODEL_FILE}"),
        &Limits::NO_ALIASES,
    )?;
    let extension = checked.yaml(
        &label,
        &format!("{RESOURCE_DIR}/{EXTENSION_FILE}"),
        &Limits::DEFAULT,
    )?;
    let lib_rs = checked.text(&label, "src/lib.rs")?;
    let bindings_rs = checked.text(&label, "src/bindings.rs")?;
    Ok(Resources {
        label,
        manifest,
        model,
        extension,
        lib_rs,
        bindings_rs,
    })
}

/// Bytes read once from a binding crate, by relative path. Digests and
/// parsing use the same bytes.
#[derive(Default)]
struct CheckedFiles {
    files: BTreeMap<String, Vec<u8>>,
}

impl CheckedFiles {
    fn read(&mut self, dir: &Path, label: &str, rel: &str) -> Result<&[u8]> {
        if !self.files.contains_key(rel) {
            let bytes = crate::read::read_limited(
                &dir.join(rel),
                &format!("{label}/{rel}"),
                Stage::Bindings,
            )?;
            self.files.insert(rel.to_owned(), bytes);
        }
        Ok(&self.files[rel])
    }

    fn text(&self, label: &str, rel: &str) -> Result<String> {
        let display = format!("{label}/{rel}");
        let bytes = self.files.get(rel).cloned().ok_or_else(|| {
            ProfilerError::at(Stage::Internal, &display, "was not checked before use")
        })?;
        crate::read::utf8(bytes, &display, Stage::Bindings)
    }

    fn yaml(&self, label: &str, rel: &str, limits: &Limits) -> Result<Value> {
        let text = self.text(label, rel)?;
        let origin = format!("{label}/{rel}");
        let value = yaml::parse(&text, &origin, Stage::Bindings, limits)?;
        if value.as_map().is_none() {
            return Err(ProfilerError::at(
                Stage::Bindings,
                origin,
                "must be a YAML mapping",
            ));
        }
        Ok(value)
    }
}

/// Loads a file manifest, checks it against the bundled schema, and returns
/// its `files` map (path → sha256).
fn load_file_manifest(
    dir: &Path,
    label: &str,
    rel: &str,
    checked: &mut CheckedFiles,
) -> Result<BTreeMap<String, String>> {
    match find_regular_file(dir, rel) {
        Found::Regular => {}
        Found::Missing => {
            return Err(ProfilerError::at(
                Stage::Bindings,
                label,
                format!("{rel} is missing"),
            ));
        }
        Found::Problem(message) => return Err(ProfilerError::at(Stage::Bindings, label, message)),
    }
    checked.read(dir, label, rel)?;
    let value = checked.yaml(label, rel, &Limits::NO_ALIASES)?;
    let validator = Validator::bundled(Bundled::FileManifest)?;
    let issues = validator.issues(&value);
    if !issues.is_empty() {
        return Err(ProfilerError::at(
            Stage::Bindings,
            label,
            format!(
                "{rel} does not match its schema: {}",
                schema::describe(&issues[..issues.len().min(3)])
            ),
        ));
    }
    let mut files = BTreeMap::new();
    if let Some(map) = value.get("files").and_then(Value::as_map) {
        for (path, digest) in map.iter() {
            let digest = digest.as_str().ok_or_else(|| {
                ProfilerError::at(
                    Stage::Bindings,
                    label,
                    format!("{rel} has a digest for {path} that is not a string"),
                )
            })?;
            files.insert(path.clone(), digest.to_owned());
        }
    }
    Ok(files)
}

/// The regular files directly in `<dir>/runtimeconditions/`, except the
/// resource file manifest. A subdirectory, a symbolic link or any other kind
/// of entry is an error.
fn list_resource_dir(dir: &Path, label: &str) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    for (name, kind) in read_dir_sorted(dir, label, RESOURCE_DIR)? {
        if kind != EntryKind::File {
            return Err(ProfilerError::at(
                Stage::Bindings,
                label,
                format!(
                    "{RESOURCE_DIR}/{name} is {}; only generated files are allowed there",
                    kind.describe()
                ),
            ));
        }
        if name != FILE_MANIFEST_FILE {
            names.insert(name);
        }
    }
    Ok(names)
}

/// Every regular file under `<dir>/<top>/`, as relative `/` paths. Symbolic
/// links and special files are errors. A missing `<top>` adds nothing.
fn list_tree(dir: &Path, label: &str, top: &str, out: &mut Vec<String>) -> Result<()> {
    match std::fs::symlink_metadata(dir.join(top)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(ProfilerError::at(
                Stage::Bindings,
                label,
                format!("{top} cannot be read: {e}"),
            ));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(ProfilerError::at(
                Stage::Bindings,
                label,
                format!("{top} is not a directory"),
            ));
        }
        Ok(_) => {}
    }
    for (name, kind) in read_dir_sorted(dir, label, top)? {
        let rel = format!("{top}/{name}");
        match kind {
            EntryKind::File => out.push(rel),
            EntryKind::Dir => list_tree(dir, label, &rel, out)?,
            other => {
                return Err(ProfilerError::at(
                    Stage::Bindings,
                    label,
                    format!(
                        "{rel} is {}; binding crates hold only regular files",
                        other.describe()
                    ),
                ));
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EntryKind {
    File,
    Dir,
    Symlink,
    Other,
}

impl EntryKind {
    fn describe(self) -> &'static str {
        match self {
            EntryKind::File => "a file",
            EntryKind::Dir => "a directory",
            EntryKind::Symlink => "a symbolic link",
            EntryKind::Other => "not a regular file",
        }
    }
}

fn read_dir_sorted(dir: &Path, label: &str, rel: &str) -> Result<Vec<(String, EntryKind)>> {
    let cannot = |e: std::io::Error| {
        ProfilerError::at(Stage::Bindings, label, format!("{rel} cannot be read: {e}"))
    };
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(dir.join(rel)).map_err(cannot)? {
        let entry = entry.map_err(cannot)?;
        let name = entry.file_name().into_string().map_err(|name| {
            ProfilerError::at(
                Stage::Bindings,
                label,
                format!(
                    "{rel} holds a file name that is not valid UTF-8: {}",
                    name.to_string_lossy()
                ),
            )
        })?;
        let kind = entry.file_type().map_err(cannot)?;
        let kind = if kind.is_symlink() {
            EntryKind::Symlink
        } else if kind.is_dir() {
            EntryKind::Dir
        } else if kind.is_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        };
        entries.push((name, kind));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(entries)
}

/// True when `rel` is relative, uses `/`, and has no empty, `.` or `..` parts.
fn is_plain_relative(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.contains('\\')
        && !rel.contains(':')
        && rel
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// What [`find_regular_file`] found at a path.
#[derive(Debug, PartialEq)]
enum Found {
    /// A regular file reached without symbolic links.
    Regular,
    /// Nothing there, or the path is not a plain relative path.
    Missing,
    /// Something else; the message names the part of the path that is wrong.
    Problem(String),
}

/// Checks that `<dir>/<rel>` is a regular file reached without symbolic
/// links. Problems: "<part> is a symbolic link; binding crates hold only
/// regular files", "<rel> is not a regular file", "<part> is not a directory",
/// "<part> cannot be read: <error>".
fn find_regular_file(dir: &Path, rel: &str) -> Found {
    if !is_plain_relative(rel) {
        return Found::Missing;
    }
    let parts: Vec<&str> = rel.split('/').collect();
    let mut path = dir.to_path_buf();
    for (i, part) in parts.iter().enumerate() {
        path.push(part);
        let shown = parts[..=i].join("/");
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Found::Missing,
            Err(e) => return Found::Problem(format!("{shown} cannot be read: {e}")),
        };
        let last = i + 1 == parts.len();
        if meta.file_type().is_symlink() {
            return Found::Problem(format!(
                "{shown} is a symbolic link; binding crates hold only regular files"
            ));
        }
        if last && !meta.is_file() {
            return Found::Problem(format!("{shown} is not a regular file"));
        }
        if !last && !meta.is_dir() {
            return Found::Problem(format!("{shown} is not a directory"));
        }
    }
    Found::Regular
}

/// Helpers for tests that need real Cargo projects with binding crates.
#[cfg(test)]
pub(crate) mod testkit {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use crate::canonical::sha256_hex;
    use crate::discovery::{FILE_MANIFEST_FILE, Project, RESOURCE_DIR};

    /// The generated crates under `testdata/crates/`.
    pub fn fixture(key: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("testdata")
            .join("crates")
            .join(key)
    }

    /// The keys of every generated crate under `testdata/crates/`, sorted.
    pub fn fixture_keys() -> Vec<String> {
        let mut keys: Vec<String> = std::fs::read_dir(fixture(""))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        keys.sort();
        keys
    }

    /// The `[package] name` of a crate directory.
    pub fn package_name(dir: &Path) -> String {
        let manifest = std::fs::read_to_string(dir.join("Cargo.toml")).unwrap();
        manifest
            .lines()
            .find_map(|line| line.strip_prefix("name = \""))
            .and_then(|rest| rest.strip_suffix('"'))
            .unwrap()
            .to_owned()
    }

    /// A `[dependencies]` line for the copy of a crate in a sandbox:
    /// `<package> = { path = "../crates/<key>" }`.
    pub fn path_dependency(key: &str) -> String {
        format!(
            "{} = {{ path = \"../crates/{key}\" }}\n",
            package_name(&fixture(key))
        )
    }

    pub fn copy_dir(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_dir(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), &target).unwrap();
            }
        }
    }

    /// A temporary directory with copies of binding crates under `crates/<key>`
    /// and a workload under `app/`.
    pub struct Sandbox {
        pub dir: tempfile::TempDir,
    }

    impl Sandbox {
        pub fn new(keys: &[&str]) -> Sandbox {
            let sandbox = Sandbox {
                dir: tempfile::tempdir().unwrap(),
            };
            for key in keys {
                copy_dir(&fixture(key), &sandbox.crate_dir(key));
            }
            sandbox
        }

        pub fn path(&self) -> &Path {
            self.dir.path()
        }

        pub fn crate_dir(&self, key: &str) -> PathBuf {
            self.path().join("crates").join(key)
        }

        pub fn app(&self) -> PathBuf {
            self.path().join("app")
        }

        pub fn write(&self, rel: &str, text: &str) {
            let path = self.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        /// Writes `app/Cargo.toml` (a one-package workspace with the given
        /// `[dependencies]` lines and a `[patch.crates-io]` entry for every
        /// copied crate, because generated crates ask the registry for the
        /// crates they depend on), `app/src/main.rs`, and a lock file.
        pub fn workload(&self, dependencies: &str) -> PathBuf {
            let mut patch = String::new();
            let mut keys: Vec<String> = match std::fs::read_dir(self.path().join("crates")) {
                Ok(entries) => entries
                    .map(|e| e.unwrap().file_name().into_string().unwrap())
                    .collect(),
                Err(_) => Vec::new(),
            };
            keys.sort();
            for key in keys {
                let name = package_name(&self.crate_dir(&key));
                patch.push_str(&format!("{name} = {{ path = \"../crates/{key}\" }}\n"));
            }
            if !patch.is_empty() {
                patch.insert_str(0, "[patch.crates-io]\n");
            }
            self.write(
                "app/Cargo.toml",
                &format!(
                    "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\n{dependencies}\n{patch}\n[workspace]\n"
                ),
            );
            self.write("app/src/main.rs", "fn main() {}\n");
            lock(&self.app());
            self.app()
        }

        pub fn project(&self) -> Project {
            super::load_project(&self.app()).unwrap()
        }

        /// Replaces a file of a copied crate and updates both file manifests,
        /// so only the deeper checks can notice the change.
        pub fn rewrite(&self, key: &str, rel: &str, text: &str) {
            let dir = self.crate_dir(key);
            std::fs::write(dir.join(rel), text).unwrap();
            refresh_manifests(&dir);
        }
    }

    /// Runs `cargo generate-lockfile --offline` in `dir`.
    pub fn lock(dir: &Path) {
        let output = Command::new(crate::cargo::cargo_command())
            .args(["generate-lockfile", "--offline"])
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Recomputes every digest of both file manifests of a crate directory.
    pub fn refresh_manifests(dir: &Path) {
        let resources = dir.join(RESOURCE_DIR);
        let mut names: Vec<String> = std::fs::read_dir(&resources)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n != FILE_MANIFEST_FILE)
            .collect();
        names.sort();
        write_manifest(&resources.join(FILE_MANIFEST_FILE), &resources, &names);
        let root_manifest = dir.join(FILE_MANIFEST_FILE);
        let text = std::fs::read_to_string(&root_manifest).unwrap();
        let listed: Vec<String> = text
            .lines()
            .skip_while(|l| !l.starts_with("files:"))
            .skip(1)
            .filter_map(|l| l.trim().split(": ").next().map(str::to_owned))
            .collect();
        write_manifest(&root_manifest, dir, &listed);
    }

    fn write_manifest(path: &Path, base: &Path, files: &[String]) {
        let mut text = String::from(
            "apiVersion: runtimeconditions.io/file-manifest/v1alpha1\nkind: RuntimeConditionsFileManifest\nfiles:\n",
        );
        for file in files {
            let bytes = std::fs::read(base.join(file)).unwrap();
            text.push_str(&format!("  {file}: {}\n", sha256_hex(&bytes)));
        }
        std::fs::write(path, text).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::testkit::{Sandbox, path_dependency};
    use super::*;

    /// A crate that imports a declaration, and the crate it imports it from.
    const PAIR: [&str; 2] = ["additive-field-base", "additive-field"];
    const BASE: &str = "rc-conformance-additive-field-base";
    const FIELD: &str = "rc-conformance-additive-field";

    /// A crate whose root file manifest lists a README.md.
    const DOCUMENTED: &str = "documented-extension";
    const DOCUMENTED_PACKAGE: &str = "rc-conformance-documented-extension";

    /// A workload that depends on `additive-field`, and so on its base too.
    fn pair() -> Sandbox {
        let sandbox = Sandbox::new(&PAIR);
        sandbox.workload(&path_dependency("additive-field"));
        sandbox
    }

    fn documented() -> Sandbox {
        let sandbox = Sandbox::new(&[DOCUMENTED]);
        sandbox.workload(&path_dependency(DOCUMENTED));
        sandbox
    }

    fn read_err(sandbox: &Sandbox, name: &str) -> ProfilerError {
        let project = sandbox.project();
        let package = binding_packages(&project.metadata)
            .into_iter()
            .find(|p| p.name == name)
            .unwrap()
            .clone();
        read_resources(&package).unwrap_err()
    }

    #[test]
    fn missing_cargo_toml_is_a_cargo_error() {
        let dir = tempfile::tempdir().unwrap();
        let err = load_project(dir.path()).unwrap_err();
        assert_eq!(err.stage, Stage::Cargo);
        assert_eq!(
            err.message,
            format!(
                "no Cargo project found in {}; use --project to point at a directory with a Cargo.toml",
                dir.path().display()
            )
        );
    }

    #[test]
    fn finds_members_and_binding_crates() {
        let sandbox = pair();
        let project = sandbox.project();
        assert_eq!(project.root, sandbox.app().canonicalize().unwrap());
        let members: Vec<&str> = project
            .member_packages()
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(members, ["app"]);
        let found: Vec<&str> = binding_packages(&project.metadata)
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(found, [FIELD, BASE]);
    }

    #[test]
    fn members_outside_the_project_directory_are_left_out() {
        let sandbox = Sandbox::new(&[]);
        sandbox.write(
            "ws/Cargo.toml",
            "[workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"3\"\n",
        );
        for name in ["a", "b"] {
            sandbox.write(
                &format!("ws/{name}/Cargo.toml"),
                &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
            );
            sandbox.write(&format!("ws/{name}/src/lib.rs"), "");
        }
        testkit::lock(&sandbox.path().join("ws"));
        let whole = load_project(&sandbox.path().join("ws")).unwrap();
        let names = |p: &Project| -> Vec<String> {
            p.member_packages().iter().map(|p| p.name.clone()).collect()
        };
        assert_eq!(names(&whole), ["a", "b"]);
        let one = load_project(&sandbox.path().join("ws/b")).unwrap();
        assert_eq!(names(&one), ["b"]);
        assert_eq!(one.relative(&one.root.join("src/lib.rs")), "src/lib.rs");
    }

    #[test]
    fn a_stale_lock_file_fails_in_cargo() {
        let sandbox = pair();
        sandbox.write(
            "app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.2.0\"\nedition = \"2024\"\n[workspace]\n",
        );
        let err = load_project(&sandbox.app()).unwrap_err();
        assert_eq!(err.stage, Stage::Cargo);
        assert!(
            err.message.ends_with(
                "Cargo.lock is out of date; run cargo update in the project and try again"
            ),
            "{}",
            err.message
        );
    }

    #[test]
    fn reads_every_fixture() {
        let keys = testkit::fixture_keys();
        let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
        let sandbox = Sandbox::new(&refs);
        let deps: String = keys.iter().map(|k| path_dependency(k)).collect();
        sandbox.workload(&deps);
        let project = sandbox.project();
        let packages = binding_packages(&project.metadata);
        assert_eq!(packages.len(), keys.len());
        for package in packages {
            let resources = read_resources(package).unwrap();
            assert_eq!(
                resources.label,
                format!("{}@{}", package.name, package.version)
            );
            assert!(resources.manifest.get("package").is_some());
            assert!(resources.lib_rs.contains("pub use bindings::*;"));
        }
    }

    #[test]
    fn a_changed_source_file_is_rejected() {
        let sandbox = pair();
        let path = sandbox
            .crate_dir("additive-field-base")
            .join("src/bindings.rs");
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, text.replace("Declaration(())", "Declaration( ())")).unwrap();
        let err = read_err(&sandbox, BASE);
        assert_eq!(err.stage, Stage::Bindings);
        assert_eq!(err.location.as_deref(), Some(&*format!("{BASE}@1.0.0")));
        assert_eq!(
            err.message,
            "src/bindings.rs differs from its file manifest digest"
        );
    }

    #[test]
    fn a_changed_resource_is_rejected_by_the_resource_manifest() {
        let sandbox = pair();
        let path = sandbox
            .crate_dir("additive-field")
            .join("runtimeconditions/runtimeconditions.extension.yaml");
        let mut text = std::fs::read_to_string(&path).unwrap();
        text.push_str("# changed\n");
        std::fs::write(&path, text).unwrap();
        let err = read_err(&sandbox, FIELD);
        assert_eq!(
            err.message,
            "runtimeconditions/runtimeconditions.extension.yaml differs from its file manifest digest"
        );
    }

    #[test]
    fn extra_and_missing_files_are_rejected() {
        let sandbox = pair();
        let dir = sandbox.crate_dir("additive-field-base");

        std::fs::write(dir.join("runtimeconditions/extra.yaml"), "a: 1\n").unwrap();
        assert_eq!(
            read_err(&sandbox, BASE).message,
            "runtimeconditions/extra.yaml is not listed in the resource file manifest"
        );
        std::fs::remove_file(dir.join("runtimeconditions/extra.yaml")).unwrap();

        std::fs::write(dir.join("src/extra.rs"), "").unwrap();
        assert_eq!(
            read_err(&sandbox, BASE).message,
            "src/extra.rs is not listed in the root file manifest"
        );
        std::fs::remove_file(dir.join("src/extra.rs")).unwrap();

        std::fs::create_dir(dir.join("runtimeconditions/sub")).unwrap();
        assert_eq!(
            read_err(&sandbox, BASE).message,
            "runtimeconditions/sub is a directory; only generated files are allowed there"
        );
        std::fs::remove_dir(dir.join("runtimeconditions/sub")).unwrap();

        std::fs::remove_file(dir.join("src/bindings.rs")).unwrap();
        assert_eq!(
            read_err(&sandbox, BASE).message,
            "src/bindings.rs is listed in the root file manifest but missing"
        );
        std::fs::copy(
            testkit::fixture("additive-field-base").join("src/bindings.rs"),
            dir.join("src/bindings.rs"),
        )
        .unwrap();

        std::fs::remove_file(dir.join(FILE_MANIFEST_FILE)).unwrap();
        assert_eq!(
            read_err(&sandbox, BASE).message,
            "runtimeconditions.file-manifest.yaml is missing"
        );
    }

    #[test]
    fn a_listed_file_outside_src_must_exist() {
        let sandbox = documented();
        let dir = sandbox.crate_dir(DOCUMENTED);
        std::fs::remove_file(dir.join("README.md")).unwrap();
        assert_eq!(
            read_err(&sandbox, DOCUMENTED_PACKAGE).message,
            "README.md is listed in the root file manifest but missing"
        );
        std::fs::copy(
            testkit::fixture(DOCUMENTED).join("README.md"),
            dir.join("README.md"),
        )
        .unwrap();
        let project = sandbox.project();
        for package in binding_packages(&project.metadata) {
            read_resources(package).unwrap();
        }
    }

    #[test]
    fn a_symbolic_link_is_rejected() {
        let sandbox = pair();
        let dir = sandbox.crate_dir("additive-field-base");
        std::os::unix::fs::symlink(dir.join("src/lib.rs"), dir.join("src/link.rs")).unwrap();
        assert_eq!(
            read_err(&sandbox, BASE).message,
            "src/link.rs is a symbolic link; binding crates hold only regular files"
        );
    }

    #[test]
    fn symbolic_links_on_a_listed_path_are_named() {
        let sandbox = documented();
        let dir = sandbox.crate_dir(DOCUMENTED);
        let name = DOCUMENTED_PACKAGE;

        let copy = sandbox.path().join("README.copy.md");
        std::fs::rename(dir.join("README.md"), &copy).unwrap();
        std::os::unix::fs::symlink(&copy, dir.join("README.md")).unwrap();
        assert_eq!(
            read_err(&sandbox, name).message,
            "README.md is a symbolic link; binding crates hold only regular files"
        );
        std::fs::remove_file(dir.join("README.md")).unwrap();
        std::fs::rename(&copy, dir.join("README.md")).unwrap();

        let moved = sandbox.path().join("moved-resources");
        std::fs::rename(dir.join(RESOURCE_DIR), &moved).unwrap();
        std::os::unix::fs::symlink(&moved, dir.join(RESOURCE_DIR)).unwrap();
        assert_eq!(
            read_err(&sandbox, name).message,
            "runtimeconditions is a symbolic link; binding crates hold only regular files"
        );
    }

    #[test]
    fn a_crate_that_lost_its_binding_manifest_is_still_checked() {
        let sandbox = pair();
        let dir = sandbox.crate_dir("additive-field-base");
        std::fs::remove_file(dir.join(RESOURCE_DIR).join(MANIFEST_FILE)).unwrap();
        assert_eq!(
            read_err(&sandbox, BASE).message,
            "runtimeconditions/runtimeconditions.bindings.yaml is listed in the resource file manifest but missing"
        );
        std::fs::create_dir(dir.join(RESOURCE_DIR).join(MANIFEST_FILE)).unwrap();
        assert_eq!(
            read_err(&sandbox, BASE).message,
            "runtimeconditions/runtimeconditions.bindings.yaml is a directory; only generated files are allowed there"
        );
        // Only the root file manifest is left: still a binding crate.
        std::fs::remove_dir_all(dir.join(RESOURCE_DIR)).unwrap();
        assert_eq!(
            read_err(&sandbox, BASE).message,
            "runtimeconditions/runtimeconditions.file-manifest.yaml is missing"
        );
    }

    #[test]
    fn cargo_toml_is_not_hashed() {
        let sandbox = pair();
        let path = sandbox.crate_dir("additive-field-base").join("Cargo.toml");
        let mut text = std::fs::read_to_string(&path).unwrap();
        text.push_str("\n# rewritten by cargo package\n");
        std::fs::write(&path, text).unwrap();
        let project = sandbox.project();
        for package in binding_packages(&project.metadata) {
            read_resources(package).unwrap();
        }
    }

    #[test]
    fn file_manifests_are_schema_checked() {
        let sandbox = pair();
        let path = sandbox
            .crate_dir("additive-field-base")
            .join("runtimeconditions/runtimeconditions.file-manifest.yaml");
        std::fs::write(
            &path,
            "apiVersion: x\nkind: RuntimeConditionsFileManifest\nfiles: {}\n",
        )
        .unwrap();
        let err = read_err(&sandbox, BASE);
        assert!(
            err.message.starts_with(
                "runtimeconditions/runtimeconditions.file-manifest.yaml does not match its schema: "
            ),
            "{}",
            err.message
        );
    }

    #[test]
    fn yaml_errors_point_into_the_file() {
        let sandbox = pair();
        sandbox.rewrite(
            "additive-field-base",
            "runtimeconditions/runtimeconditions.bindings.yaml",
            "a: 1\na: 2\n",
        );
        let err = read_err(&sandbox, BASE);
        assert_eq!(err.stage, Stage::Bindings);
        let location = err.location.unwrap();
        assert!(
            location.starts_with(&format!(
                "{BASE}@1.0.0/runtimeconditions/runtimeconditions.bindings.yaml:"
            )),
            "{location}"
        );
    }

    #[test]
    fn plain_relative_paths() {
        assert!(is_plain_relative("src/lib.rs"));
        for bad in ["", "/etc/passwd", "a//b", "./a", "a/../b", "a\\b", "c:x"] {
            assert!(!is_plain_relative(bad), "{bad}");
        }
    }
}
