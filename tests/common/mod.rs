//! Helpers shared by the integration tests: running the binary, reading the
//! test data, and building throwaway copies of workloads to change.

#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use runtimeconditions_rust_profiler::canonical::sha256_hex;

/// One workload under testdata/workloads.
pub struct Workload {
    /// The directory name, also passed to `generate` as `--name`.
    pub name: &'static str,
    /// The binding crates under testdata/crates it uses, with the crates they
    /// depend on.
    pub crates: &'static [&'static str],
    /// The workload version passed to `generate` (left out when None).
    pub version: Option<&'static str>,
}

/// Every workload under testdata/workloads.
pub const WORKLOADS: &[Workload] = &[
    Workload {
        name: "additive",
        crates: &["additive-field", "additive-field-base"],
        version: None,
    },
    Workload {
        name: "alternatives",
        crates: &["object-alternatives"],
        version: None,
    },
    Workload {
        name: "collections",
        crates: &["collections-and-maps"],
        version: None,
    },
    Workload {
        name: "documented",
        crates: &["documented-dependent", "documented-extension"],
        version: Some("1.0.0"),
    },
    Workload {
        name: "names",
        crates: &["source-name-preservation"],
        version: None,
    },
    Workload {
        name: "owned",
        crates: &["owned-kind-interface"],
        version: None,
    },
    Workload {
        name: "recursive",
        crates: &["recursive-reference"],
        version: None,
    },
    Workload {
        name: "renamed-deps",
        crates: &["documented-dependent", "documented-extension"],
        version: None,
    },
    Workload {
        name: "schema-only",
        crates: &[
            "dependency-schema-only-dependency",
            "dependency-schema-only-root",
        ],
        version: None,
    },
    Workload {
        name: "scoped",
        crates: &["scoped-domains-collisions"],
        version: None,
    },
    Workload {
        name: "union",
        crates: &["heterogeneous-union"],
        version: None,
    },
    Workload {
        name: "workspace",
        crates: &[
            "additive-field",
            "additive-field-base",
            "collections-and-maps",
            "heterogeneous-union",
        ],
        version: None,
    },
];

/// The entry of WORKLOADS with this name.
pub fn workload_entry(name: &str) -> &'static Workload {
    WORKLOADS
        .iter()
        .find(|w| w.name == name)
        .unwrap_or_else(|| panic!("no workload {name}"))
}

/// The root of this repository.
pub fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// A workload under testdata/workloads.
pub fn workload(name: &str) -> PathBuf {
    repo().join("testdata").join("workloads").join(name)
}

/// The expected profile of a workload, from testdata/expected.
pub fn expected(name: &str) -> String {
    let path = repo()
        .join("testdata")
        .join("expected")
        .join(format!("{name}.profile.yaml"));
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The profiler command with a clean environment: no prefix, no backtrace,
/// and cargo kept offline.
pub fn profiler<S: AsRef<std::ffi::OsStr>>(args: &[S]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rc-profiler-rust"));
    command
        .args(args)
        .env("CARGO_NET_OFFLINE", "true")
        .env_remove("RC_COMMAND_PREFIX")
        .env_remove("RUST_BACKTRACE");
    command
}

pub fn run<S: AsRef<std::ffi::OsStr>>(args: &[S]) -> Output {
    profiler(args).output().expect("the profiler runs")
}

pub fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).expect("UTF-8 output")
}

/// The arguments of `generate` for a project. The workload version is only
/// given when `version` is set.
pub fn generate_args(project: &Path, name: &str, version: Option<&str>) -> Vec<String> {
    let mut args = vec![
        "generate".to_owned(),
        "--project".to_owned(),
        project.to_str().unwrap().to_owned(),
        "--name".to_owned(),
        name.to_owned(),
        "--workload-uri".to_owned(),
        format!("https://example.com/{name}"),
    ];
    if let Some(version) = version {
        args.push(format!("--workload-version={version}"));
    }
    args
}

/// Copies a directory tree.
pub fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

/// A throwaway copy of one workload and the binding crates it uses, laid
/// out like testdata (`crates/<key>`, `workloads/<case>`) so that the
/// relative path dependencies and the committed Cargo.lock still work.
pub struct Sandbox {
    _dir: tempfile::TempDir,
    root: PathBuf,
    case: String,
}

impl Sandbox {
    pub fn new(case: &str, crates: &[&str]) -> Sandbox {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for key in crates {
            copy_tree(
                &repo().join("testdata").join("crates").join(key),
                &root.join("crates").join(key),
            );
        }
        copy_tree(&workload(case), &root.join("workloads").join(case));
        Sandbox {
            _dir: dir,
            root,
            case: case.to_owned(),
        }
    }

    /// A copy of a workload of WORKLOADS with the crates it lists.
    pub fn of(case: &str) -> Sandbox {
        Sandbox::new(case, workload_entry(case).crates)
    }

    /// The copied workload directory.
    pub fn project(&self) -> PathBuf {
        self.root.join("workloads").join(&self.case)
    }

    /// A copied binding crate.
    pub fn krate(&self, key: &str) -> PathBuf {
        self.root.join("crates").join(key)
    }

    /// Writes a file inside the workload.
    pub fn write(&self, relative: &str, contents: &str) {
        let path = self.project().join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    /// Runs `generate` on the copied workload.
    pub fn generate(&self) -> Output {
        run(&generate_args(&self.project(), &self.case, None))
    }

    /// Changes a file of a copied binding crate and, when `refresh` is set,
    /// writes the new sha256 into both file manifests so that only the
    /// change itself is wrong.
    pub fn change_crate_file(
        &self,
        key: &str,
        relative: &str,
        change: impl FnOnce(String) -> String,
        refresh: bool,
    ) {
        let dir = self.krate(key);
        let path = dir.join(relative);
        let old = fs::read_to_string(&path).unwrap();
        let new = change(old.clone());
        assert_ne!(old, new, "the change must change {relative}");
        fs::write(&path, new).unwrap();
        if refresh {
            refresh_manifests(&dir);
        }
    }

    /// Gives the copied additive-field-base crate the two core Condition
    /// fields `name` (a string) and `optional` (a bool), as `Name` and
    /// `Optional` types that `service` accepts. A generated crate has such
    /// types when its extension schema lists these fields; no conformance
    /// case does, so they are added here by hand: the two types in
    /// src/bindings.rs, their root bindings and types in the binding
    /// manifest, and fresh file digests. The schema of the crate allows any
    /// other Condition field, so the extension itself stays as it is.
    pub fn add_core_fields(&self) {
        const KEY: &str = "additive-field-base";
        const SCHEMA: &str = "https://runtimeconditions.io/conformance/additive-field-base:1.0.0#schema:base-service-http";
        const MARKER: &str = "rc_marker_f8100995494ceaf6";
        let fields = [("name", "Name", "String"), ("optional", "Optional", "bool")];
        let dir = self.krate(KEY);

        let mut bindings = String::new();
        let mut roots = String::new();
        let mut types = String::new();
        for (field, native, builtin) in fields {
            bindings.push_str(&format!(
                "\n#[derive(Clone, Debug, PartialEq)]\npub struct {native} {{\n    pub value: {builtin},\n}}\n\n\
                 impl ServiceField for {native} {{\n    fn {MARKER}(&self) {{}}\n}}\n"
            ));
            roots.push_str(&format!(
                "  - role: schema-field\n    modelRef:\n      coordinate: {SCHEMA}\n      jsonPointer: /properties/{field}\n\
                 \x20   declarationCoordinate: kind:service\n    scope:\n      kind: service\n      interfaceType: http\n\
                 \x20   sourceName: {field}\n    path:\n      - name: {field}\n    value:\n      type: {native}\n\
                 \x20   schemaCoordinate: {SCHEMA}\n"
            ));
            types.push_str(&format!(
                "  - modelRef:\n      coordinate: {SCHEMA}\n      jsonPointer: /properties/{field}\n\
                 \x20   sourceName: {field}\n    nativeName: {native}\n    construct: wrapper\n    file: bindings.rs\n\
                 \x20   fields:\n      - modelRef:\n          coordinate: {SCHEMA}\n          jsonPointer: /properties/{field}\n\
                 \x20       sourceName: {field}\n        nativeName: value\n        required: true\n\
                 \x20       value:\n          builtin: {builtin}\n        synthetic: true\n\
                 \x20   implements:\n      - declarationCoordinate: kind:service\n        markerMethod: {MARKER}\n"
            ));
        }

        let rs = dir.join("src/bindings.rs");
        let source = fs::read_to_string(&rs).unwrap();
        fs::write(&rs, source + &bindings).unwrap();
        let yaml = dir.join("runtimeconditions/runtimeconditions.bindings.yaml");
        let manifest = fs::read_to_string(&yaml).unwrap();
        assert!(manifest.contains("\ntypes:\n") && manifest.ends_with('\n'));
        let manifest = manifest.replacen("\ntypes:\n", &format!("\n{roots}types:\n"), 1) + &types;
        fs::write(&yaml, manifest).unwrap();
        refresh_manifests(&dir);
    }
}

/// Writes the current sha256 of every file into both file manifests of a
/// binding crate.
fn refresh_manifests(dir: &Path) {
    refresh_manifest(
        &dir.join("runtimeconditions"),
        "runtimeconditions.file-manifest.yaml",
    );
    refresh_manifest(dir, "runtimeconditions.file-manifest.yaml");
}

/// Rewrites every `<path>: <sha256>` line of a file manifest with the
/// current digest of the file.
fn refresh_manifest(base: &Path, name: &str) {
    let path = base.join(name);
    let text = fs::read_to_string(&path).unwrap();
    let mut out = String::new();
    for line in text.lines() {
        match line.strip_prefix("    ").and_then(|l| l.rsplit_once(": ")) {
            Some((file, digest)) if digest.len() == 64 => {
                let bytes = fs::read(base.join(file)).unwrap();
                out.push_str(&format!("    {file}: {}\n", sha256_hex(&bytes)));
            }
            _ => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    fs::write(&path, out).unwrap();
}
