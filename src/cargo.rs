//! Runs `cargo metadata` and reads the parts of its output the profiler needs.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::error::{ProfilerError, Result, Stage};

/// A cargo package id, exactly as `cargo metadata` prints it.
pub type PackageId = String;

/// The parsed `cargo metadata --format-version 1` output.
#[derive(Clone, Debug, PartialEq)]
pub struct Metadata {
    pub workspace_root: PathBuf,
    /// `workspace_members`, in cargo's order.
    pub workspace_members: Vec<PackageId>,
    /// Every package in the resolved graph, in cargo's order.
    pub packages: Vec<Package>,
    /// `resolve.nodes`. Empty only if cargo printed `"resolve": null`.
    pub resolve: Vec<ResolveNode>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Package {
    pub id: PackageId,
    pub name: String,
    pub version: String,
    /// `registry+...`, `git+...`, or `None` for path and workspace packages.
    pub source: Option<String>,
    /// Absolute path of the package's Cargo.toml.
    pub manifest_path: PathBuf,
    /// The `rust-version` field, when set.
    pub rust_version: Option<String>,
    pub edition: String,
    pub targets: Vec<Target>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    /// The target name as cargo reports it (a lib target name already uses `_`).
    pub name: String,
    /// For example `["lib"]`, `["bin"]`, `["proc-macro"]`, `["test"]`, `["custom-build"]`.
    pub kind: Vec<String>,
    pub crate_types: Vec<String>,
    pub src_path: PathBuf,
    pub edition: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolveNode {
    pub id: PackageId,
    pub deps: Vec<NodeDep>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NodeDep {
    /// The extern crate name the dependent uses (after any `package = ".."`
    /// rename, with `-` replaced by `_`).
    pub name: String,
    pub pkg: PackageId,
    pub dep_kinds: Vec<DepKind>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DepKind {
    /// `None` for a normal dependency, else `"dev"` or `"build"`.
    pub kind: Option<String>,
    /// A platform cfg such as `cfg(unix)`, when the dependency is platform-specific.
    pub target: Option<String>,
}

impl Package {
    /// The directory that holds the package's Cargo.toml.
    pub fn dir(&self) -> &Path {
        self.manifest_path.parent().unwrap_or(Path::new("."))
    }

    /// The library target (kind `lib`, `rlib`, `dylib`, `cdylib`, `staticlib`
    /// or `proc-macro`), when there is one.
    pub fn lib_target(&self) -> Option<&Target> {
        self.targets.iter().find(|t| t.is_lib())
    }
}

impl Target {
    pub fn is_lib(&self) -> bool {
        self.kind.iter().any(|k| {
            matches!(
                k.as_str(),
                "lib" | "rlib" | "dylib" | "cdylib" | "staticlib" | "proc-macro"
            )
        })
    }

    pub fn is_bin(&self) -> bool {
        self.kind.iter().any(|k| k == "bin")
    }
}

impl NodeDep {
    /// True when at least one kind is a normal (not dev, not build) dependency.
    pub fn is_normal(&self) -> bool {
        self.dep_kinds.iter().any(|k| k.kind.is_none())
    }
}

impl Metadata {
    pub fn package(&self, id: &str) -> Option<&Package> {
        self.packages.iter().find(|p| p.id == id)
    }

    pub fn node(&self, id: &str) -> Option<&ResolveNode> {
        self.resolve.iter().find(|n| n.id == id)
    }

    /// Normal dependencies of a package from the resolve graph, as
    /// (extern name, package id), sorted by extern name.
    pub fn normal_deps(&self, id: &str) -> Vec<(&str, &str)> {
        let mut deps: Vec<(&str, &str)> = self
            .node(id)
            .map(|n| {
                n.deps
                    .iter()
                    .filter(|d| d.is_normal())
                    .map(|d| (d.name.as_str(), d.pkg.as_str()))
                    .collect()
            })
            .unwrap_or_default();
        deps.sort();
        deps
    }
}

/// The cargo executable: the `CARGO` environment variable when set and not
/// empty, otherwise `cargo` from PATH.
pub fn cargo_command() -> OsString {
    match std::env::var_os("CARGO") {
        Some(cargo) if !cargo.is_empty() => cargo,
        _ => OsString::from("cargo"),
    }
}

/// Runs `<cargo> metadata --format-version 1 --locked` with the working
/// directory `project` and `CARGO_TERM_COLOR=never`, then parses the output.
///
/// Errors (stage `cargo`, no location):
/// - "cargo was not found; install Rust from https://rustup.rs"
/// - [`lock_file_problem`] when cargo refused to create or update `Cargo.lock`
/// - "cargo metadata failed: <cargo's stderr, trimmed>"
/// - parse errors from [`parse_metadata`]
pub fn run_metadata(project: &Path) -> Result<Metadata> {
    let mut command = std::process::Command::new(cargo_command());
    command
        .args(["metadata", "--format-version", "1", "--locked"])
        .current_dir(project)
        .env("CARGO_TERM_COLOR", "never")
        .stdin(std::process::Stdio::null());
    let output = match command.output() {
        Ok(output) => output,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ProfilerError::new(
                Stage::Cargo,
                "cargo was not found; install Rust from https://rustup.rs",
            ));
        }
        Err(e) => {
            return Err(ProfilerError::new(
                Stage::Cargo,
                format!("cargo metadata could not be started: {e}"),
            ));
        }
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if let Some(message) = lock_file_problem(&stderr) {
            return Err(ProfilerError::new(Stage::Cargo, message));
        }
        let detail = stderr.trim();
        let detail = if detail.is_empty() {
            format!("cargo exited with {}", output.status)
        } else {
            detail.to_owned()
        };
        return Err(ProfilerError::new(
            Stage::Cargo,
            format!("cargo metadata failed: {detail}"),
        ));
    }
    parse_metadata(&output.stdout)
}

/// A message the user can act on when cargo stopped because `Cargo.lock` is
/// missing or out of date. The profiler passes `--locked` itself, so cargo's
/// own advice to remove that flag does not apply.
/// - "the lock file <path> is missing; run cargo generate-lockfile in the project and try again"
/// - "the lock file <path> is out of date; run cargo update in the project and try again"
pub fn lock_file_problem(stderr: &str) -> Option<String> {
    let line = stderr
        .lines()
        .find(|line| line.contains("--locked was passed"))?;
    let path = |before: &str, after: &str| {
        let start = line.find(before)? + before.len();
        let end = start + line[start..].find(after)?;
        Some(line[start..end].to_owned())
    };
    if let Some(path) = path("cannot create the lock file ", " because") {
        return Some(format!(
            "the lock file {path} is missing; run cargo generate-lockfile in the project and try again"
        ));
    }
    let path =
        path("the lock file ", " needs to be updated").unwrap_or_else(|| "Cargo.lock".to_owned());
    Some(format!(
        "the lock file {path} is out of date; run cargo update in the project and try again"
    ))
}

/// Parses `cargo metadata --format-version 1` JSON.
/// Error (stage `cargo`): "cargo metadata printed output that cannot be read: <detail>".
pub fn parse_metadata(json: &[u8]) -> Result<Metadata> {
    let root: serde_json::Value =
        serde_json::from_slice(json).map_err(|e| bad_output(e.to_string()))?;
    let root = Json::new(&root, "");
    let workspace_root = PathBuf::from(root.field("workspace_root")?.string()?);
    let workspace_members = root
        .field("workspace_members")?
        .array()?
        .iter()
        .map(|m| m.string().map(str::to_owned))
        .collect::<Result<Vec<_>>>()?;
    let packages = root
        .field("packages")?
        .array()?
        .iter()
        .map(parse_package)
        .collect::<Result<Vec<_>>>()?;
    let resolve = match root.optional("resolve") {
        None => Vec::new(),
        Some(resolve) => resolve
            .field("nodes")?
            .array()?
            .iter()
            .map(parse_node)
            .collect::<Result<Vec<_>>>()?,
    };
    Ok(Metadata {
        workspace_root,
        workspace_members,
        packages,
        resolve,
    })
}

fn bad_output(detail: impl std::fmt::Display) -> ProfilerError {
    ProfilerError::new(
        Stage::Cargo,
        format!("cargo metadata printed output that cannot be read: {detail}"),
    )
}

fn parse_package(json: &Json<'_>) -> Result<Package> {
    let targets = json
        .field("targets")?
        .array()?
        .iter()
        .map(parse_target)
        .collect::<Result<Vec<_>>>()?;
    Ok(Package {
        id: json.field("id")?.string()?.to_owned(),
        name: json.field("name")?.string()?.to_owned(),
        version: json.field("version")?.string()?.to_owned(),
        source: json
            .optional("source")
            .map(|s| s.string().map(str::to_owned))
            .transpose()?,
        manifest_path: PathBuf::from(json.field("manifest_path")?.string()?),
        rust_version: json
            .optional("rust_version")
            .map(|s| s.string().map(str::to_owned))
            .transpose()?,
        edition: json.field("edition")?.string()?.to_owned(),
        targets,
    })
}

fn parse_target(json: &Json<'_>) -> Result<Target> {
    Ok(Target {
        name: json.field("name")?.string()?.to_owned(),
        kind: json.field("kind")?.strings()?,
        crate_types: match json.optional("crate_types") {
            Some(types) => types.strings()?,
            None => Vec::new(),
        },
        src_path: PathBuf::from(json.field("src_path")?.string()?),
        edition: json.field("edition")?.string()?.to_owned(),
    })
}

fn parse_node(json: &Json<'_>) -> Result<ResolveNode> {
    let deps = match json.optional("deps") {
        None => Vec::new(),
        Some(deps) => deps
            .array()?
            .iter()
            .map(|dep| {
                let dep_kinds = match dep.optional("dep_kinds") {
                    // Cargo older than 1.41 did not print dep_kinds; every dependency was normal.
                    None => vec![DepKind {
                        kind: None,
                        target: None,
                    }],
                    Some(kinds) => kinds
                        .array()?
                        .iter()
                        .map(|k| {
                            Ok(DepKind {
                                kind: k
                                    .optional("kind")
                                    .map(|s| s.string().map(str::to_owned))
                                    .transpose()?,
                                target: k
                                    .optional("target")
                                    .map(|s| s.string().map(str::to_owned))
                                    .transpose()?,
                            })
                        })
                        .collect::<Result<Vec<_>>>()?,
                };
                Ok(NodeDep {
                    name: dep.field("name")?.string()?.to_owned(),
                    pkg: dep.field("pkg")?.string()?.to_owned(),
                    dep_kinds,
                })
            })
            .collect::<Result<Vec<_>>>()?,
    };
    Ok(ResolveNode {
        id: json.field("id")?.string()?.to_owned(),
        deps,
    })
}

/// A JSON value with the path it was reached by, for error messages.
struct Json<'a> {
    value: &'a serde_json::Value,
    path: String,
}

impl<'a> Json<'a> {
    fn new(value: &'a serde_json::Value, path: &str) -> Self {
        Json {
            value,
            path: path.to_owned(),
        }
    }

    fn describe(&self) -> &str {
        if self.path.is_empty() {
            "the top level"
        } else {
            &self.path
        }
    }

    fn child_path(&self, key: &str) -> String {
        if self.path.is_empty() {
            key.to_owned()
        } else {
            format!("{}.{key}", self.path)
        }
    }

    /// A field that must be present (null counts as missing).
    fn field(&self, key: &str) -> Result<Json<'a>> {
        self.optional(key)
            .ok_or_else(|| bad_output(format!("{} is missing", self.child_path(key))))
    }

    /// A field that may be absent or null.
    fn optional(&self, key: &str) -> Option<Json<'a>> {
        match self.value.get(key) {
            None | Some(serde_json::Value::Null) => None,
            Some(value) => Some(Json::new(value, &self.child_path(key))),
        }
    }

    fn string(&self) -> Result<&'a str> {
        self.value
            .as_str()
            .ok_or_else(|| bad_output(format!("{} is not a string", self.describe())))
    }

    fn array(&self) -> Result<Vec<Json<'a>>> {
        let items = self
            .value
            .as_array()
            .ok_or_else(|| bad_output(format!("{} is not an array", self.describe())))?;
        Ok(items
            .iter()
            .enumerate()
            .map(|(i, v)| Json::new(v, &format!("{}[{i}]", self.path)))
            .collect())
    }

    fn strings(&self) -> Result<Vec<String>> {
        self.array()?
            .iter()
            .map(|s| s.string().map(str::to_owned))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Stage;

    const SAMPLE: &str = r#"{
      "packages": [
        {"name": "app", "version": "0.1.0", "id": "path+file:///w/app#0.1.0", "source": null,
         "manifest_path": "/w/app/Cargo.toml", "rust_version": null, "edition": "2024",
         "targets": [
           {"kind": ["bin"], "crate_types": ["bin"], "name": "app", "src_path": "/w/app/src/main.rs", "edition": "2024"},
           {"kind": ["lib"], "crate_types": ["lib"], "name": "app", "src_path": "/w/app/src/lib.rs", "edition": "2024"}
         ]},
        {"name": "runtimeconditions-x", "version": "1.2.3", "id": "registry+https://github.com/rust-lang/crates.io-index#runtimeconditions-x@1.2.3",
         "source": "registry+https://github.com/rust-lang/crates.io-index",
         "manifest_path": "/r/x/Cargo.toml", "rust_version": "1.85", "edition": "2024",
         "targets": [{"kind": ["lib"], "crate_types": ["lib"], "name": "runtimeconditions_x", "src_path": "/r/x/src/lib.rs", "edition": "2024"}]}
      ],
      "workspace_members": ["path+file:///w/app#0.1.0"],
      "workspace_root": "/w",
      "resolve": {"nodes": [
        {"id": "path+file:///w/app#0.1.0", "dependencies": [], "deps": [
          {"name": "rc", "pkg": "registry+https://github.com/rust-lang/crates.io-index#runtimeconditions-x@1.2.3",
           "dep_kinds": [{"kind": null, "target": null}]},
          {"name": "dev_only", "pkg": "z", "dep_kinds": [{"kind": "dev", "target": null}]}
        ]},
        {"id": "registry+https://github.com/rust-lang/crates.io-index#runtimeconditions-x@1.2.3", "deps": []}
      ]},
      "version": 1
    }"#;

    #[test]
    fn parses_packages_targets_and_renamed_deps() {
        let meta = parse_metadata(SAMPLE.as_bytes()).unwrap();
        assert_eq!(meta.workspace_root, PathBuf::from("/w"));
        assert_eq!(meta.workspace_members, ["path+file:///w/app#0.1.0"]);
        let app = meta.package("path+file:///w/app#0.1.0").unwrap();
        assert_eq!(app.source, None);
        assert_eq!(app.rust_version, None);
        assert_eq!(app.dir(), Path::new("/w/app"));
        assert!(app.targets[0].is_bin());
        assert_eq!(
            app.lib_target().unwrap().src_path,
            PathBuf::from("/w/app/src/lib.rs")
        );
        let x = &meta.packages[1];
        assert_eq!(x.rust_version.as_deref(), Some("1.85"));
        assert_eq!(x.lib_target().unwrap().name, "runtimeconditions_x");
        assert_eq!(
            meta.normal_deps("path+file:///w/app#0.1.0"),
            [(
                "rc",
                "registry+https://github.com/rust-lang/crates.io-index#runtimeconditions-x@1.2.3"
            )]
        );
        assert_eq!(meta.node("path+file:///w/app#0.1.0").unwrap().deps.len(), 2);
    }

    #[test]
    fn null_resolve_gives_no_nodes() {
        let text = SAMPLE.replace(
            &SAMPLE[SAMPLE.find("\"resolve\"").unwrap()..SAMPLE.find("\"version\": 1").unwrap()],
            "\"resolve\": null,\n      ",
        );
        let meta = parse_metadata(text.as_bytes()).unwrap();
        assert!(meta.resolve.is_empty());
    }

    #[test]
    fn bad_output_is_a_cargo_error() {
        let err = parse_metadata(b"not json").unwrap_err();
        assert_eq!(err.stage, Stage::Cargo);
        assert!(
            err.message
                .starts_with("cargo metadata printed output that cannot be read: ")
        );
        let err =
            parse_metadata(br#"{"packages": [], "workspace_members": [], "workspace_root": 3}"#)
                .unwrap_err();
        assert_eq!(
            err.message,
            "cargo metadata printed output that cannot be read: workspace_root is not a string"
        );
        let err = parse_metadata(
            br#"{"packages": [{"name": "a"}], "workspace_members": [], "workspace_root": "/"}"#,
        )
        .unwrap_err();
        assert_eq!(
            err.message,
            "cargo metadata printed output that cannot be read: packages[0].targets is missing"
        );
    }

    #[test]
    fn lock_file_problems_get_their_own_message() {
        assert_eq!(
            lock_file_problem(
                "error: cannot create the lock file /w/Cargo.lock because --locked was passed to prevent this\nhelp: to generate the lock file without accessing the network, remove the --locked flag and use --offline instead.\n"
            )
            .unwrap(),
            "the lock file /w/Cargo.lock is missing; run cargo generate-lockfile in the project and try again"
        );
        assert_eq!(
            lock_file_problem(
                "error: the lock file /w/Cargo.lock needs to be updated but --locked was passed to prevent this\nIf you want to try to generate the lock file without accessing the network, remove the --locked flag and use --offline instead.\n"
            )
            .unwrap(),
            "the lock file /w/Cargo.lock is out of date; run cargo update in the project and try again"
        );
        assert_eq!(lock_file_problem("error: failed to parse manifest"), None);
    }

    #[test]
    fn a_missing_lock_file_gets_a_message_without_cargo_advice() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/lib.rs"), "").unwrap();
        let err = run_metadata(dir.path()).unwrap_err();
        assert_eq!(err.stage, Stage::Cargo);
        assert!(
            err.message.starts_with("the lock file ")
                && err.message.ends_with(
                    "Cargo.lock is missing; run cargo generate-lockfile in the project and try again"
                ),
            "{}",
            err.message
        );
    }

    #[test]
    fn cargo_failure_reports_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let err = run_metadata(dir.path()).unwrap_err();
        assert_eq!(err.stage, Stage::Cargo);
        assert!(
            err.message.starts_with("cargo metadata failed: "),
            "{}",
            err.message
        );
        assert!(err.message.contains("Cargo.toml"), "{}", err.message);
    }
}
