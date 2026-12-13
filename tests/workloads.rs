//! Runs `generate` and `verify-bindings` on every workload under
//! testdata/workloads and compares the output with testdata/expected.

mod common;

use common::{Sandbox, WORKLOADS, expected, generate_args, repo, run, text, workload};
use runtimeconditions_rust_profiler::error::Stage;
use runtimeconditions_rust_profiler::schema::{Bundled, Validator, describe};
use runtimeconditions_rust_profiler::yaml::{self, Limits};

fn generate(case: &str, version: Option<&str>) -> Vec<u8> {
    let output = run(&generate_args(&workload(case), case, version));
    assert_eq!(
        output.status.code(),
        Some(0),
        "{case}: {}",
        text(&output.stderr)
    );
    assert!(output.stderr.is_empty(), "{case}: {}", text(&output.stderr));
    output.stdout
}

/// The `verify-bindings` text of a project.
fn verify_bindings(project: &std::path::Path) -> String {
    let output = run(&["verify-bindings", "--project", project.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    text(&output.stdout)
}

#[test]
fn every_workload_matches_its_expected_profile() {
    for case in WORKLOADS {
        assert_eq!(
            text(&generate(case.name, case.version)),
            expected(case.name),
            "{}",
            case.name
        );
    }
}

#[test]
fn every_workload_has_an_expected_profile_and_a_lock_file() {
    let mut names: Vec<String> = std::fs::read_dir(repo().join("testdata").join("workloads"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    let listed: Vec<&str> = WORKLOADS.iter().map(|w| w.name).collect();
    assert_eq!(names, listed);
    for name in names {
        assert!(workload(&name).join("Cargo.lock").is_file(), "{name}");
        expected(&name);
    }
}

#[test]
fn output_is_the_same_on_every_run() {
    for case in WORKLOADS {
        let first = generate(case.name, case.version);
        let second = generate(case.name, case.version);
        assert_eq!(first, second, "{}", case.name);
    }
}

#[test]
fn output_does_not_depend_on_where_the_project_is() {
    for case in WORKLOADS {
        let sandbox = Sandbox::of(case.name);
        let output = run(&generate_args(&sandbox.project(), case.name, case.version));
        assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
        assert_eq!(text(&output.stdout), expected(case.name), "{}", case.name);
    }
}

#[test]
fn every_expected_profile_is_valid_against_the_core_schema() {
    let validator = Validator::bundled(Bundled::Core).unwrap();
    let dir = repo().join("testdata").join("expected");
    let mut checked = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let source = std::fs::read_to_string(&path).unwrap();
        let origin = path.file_name().unwrap().to_str().unwrap();
        let document = yaml::parse(&source, origin, Stage::Internal, &Limits::NO_ALIASES).unwrap();
        let issues = validator.issues(&document);
        assert!(issues.is_empty(), "{origin}: {}", describe(&issues));
        checked += 1;
    }
    assert_eq!(checked, WORKLOADS.len());
}

#[test]
fn expected_profiles_have_the_required_layout() {
    for case in WORKLOADS {
        let profile = expected(case.name);
        let top: Vec<&str> = profile
            .lines()
            .filter(|l| !l.starts_with(' '))
            .map(|l| l.split(':').next().unwrap())
            .collect();
        assert_eq!(
            top,
            [
                "apiVersion",
                "kind",
                "metadata",
                "workload",
                "extensions",
                "conditions"
            ],
            "{}",
            case.name
        );
        assert!(profile.ends_with('\n') && !profile.ends_with("\n\n"));
        assert!(!profile.contains('\t') && !profile.contains("\r"));
        assert_eq!(
            profile.contains("\n  version: "),
            case.version.is_some(),
            "{}: workload.version is written only when it is given",
            case.name
        );
    }
}

#[test]
fn extension_ids_are_written_whole() {
    for case in WORKLOADS {
        let profile = expected(case.name);
        let ids: Vec<&str> = profile
            .lines()
            .skip_while(|l| *l != "extensions:")
            .skip(1)
            .take_while(|l| l.starts_with("  - "))
            .map(|l| &l[4..])
            .collect();
        assert!(!ids.is_empty(), "{}", case.name);
        for id in ids {
            let key = id
                .strip_prefix("https://runtimeconditions.io/conformance/")
                .and_then(|rest| rest.strip_suffix(":1.0.0"))
                .unwrap_or_else(|| panic!("{}: {id}", case.name));
            assert!(case.crates.contains(&key), "{}: {id}", case.name);
        }
    }
}

#[test]
fn a_schema_only_dependency_is_not_listed() {
    // The dependency only limits the length of the command; the root
    // extension owns every word of the Condition.
    let profile = expected("schema-only");
    assert!(profile.contains("/dependency-schema-only-root:1.0.0\n"));
    assert!(!profile.contains("/dependency-schema-only-dependency:"));
    assert_eq!(
        verify_bindings(&workload("schema-only")),
        "rc-conformance-dependency-schema-only-dependency@1.0.0 https://runtimeconditions.io/conformance/dependency-schema-only-dependency:1.0.0 (dependency)\n\
         rc-conformance-dependency-schema-only-root@1.0.0 https://runtimeconditions.io/conformance/dependency-schema-only-root:1.0.0\n"
    );
}

#[test]
fn core_name_and_optional_fields_are_written_with_the_other_fields_sorted_by_key() {
    let sandbox = Sandbox::of("additive");
    sandbox.add_core_fields();
    sandbox.write(
        "src/lib.rs",
        "use rc_conformance_additive_field::{Credential, service};\n\
         use rc_conformance_additive_field_base::{Http, Name, Optional};\n\n\
         pub fn declare() {\n\
         \x20   service(&[&Optional { value: true }, &Name { value: \"backup\".to_owned() }, &Http {}, &Credential { token: \"BACKUP_TOKEN\".to_owned() }]);\n\
         \x20   service(&[&Http {}, &Name { value: \"primary\".to_owned() }]);\n\
         }\n",
    );
    let output = sandbox.generate();
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(
        text(&output.stdout),
        "apiVersion: runtimeconditions.io/v1alpha1\n\
         kind: RuntimeConditionsProfile\n\
         metadata:\n  name: additive\n\
         workload:\n  uri: https://example.com/additive\n\
         extensions:\n\
         \x20 - https://runtimeconditions.io/conformance/additive-field-base:1.0.0\n\
         \x20 - https://runtimeconditions.io/conformance/additive-field:1.0.0\n\
         conditions:\n\
         \x20 - kind: service\n    interface:\n      type: http\n    credential:\n      token: BACKUP_TOKEN\n    name: backup\n    optional: true\n\
         \x20 - kind: service\n    interface:\n      type: http\n    name: primary\n"
    );
}

#[test]
fn verify_bindings_on_a_renamed_dependency() {
    assert_eq!(
        verify_bindings(&workload("renamed-deps")),
        "rc-conformance-documented-dependent@1.0.0 https://runtimeconditions.io/conformance/documented-dependent:1.0.0\n\
         rc-conformance-documented-extension@1.0.0 https://runtimeconditions.io/conformance/documented-extension:1.0.0\n"
    );
}

#[test]
fn verify_bindings_on_a_workspace() {
    let project = workload("workspace");
    assert_eq!(
        verify_bindings(&project),
        "rc-conformance-additive-field@1.0.0 https://runtimeconditions.io/conformance/additive-field:1.0.0\n\
         rc-conformance-additive-field-base@1.0.0 https://runtimeconditions.io/conformance/additive-field-base:1.0.0\n\
         rc-conformance-collections-and-maps@1.0.0 https://runtimeconditions.io/conformance/collections-and-maps:1.0.0\n\
         rc-conformance-heterogeneous-union@1.0.0 https://runtimeconditions.io/conformance/heterogeneous-union:1.0.0\n"
    );

    // Only the jobs member: heterogeneous-union comes in through the shared
    // crate, so it is a dependency there.
    let jobs = project.join("jobs");
    let output = run(&[
        "verify-bindings",
        "--json",
        "--project",
        jobs.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let rows: Vec<(String, bool)> = report["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| {
            (
                b["package"].as_str().unwrap().to_owned(),
                b["direct"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("rc-conformance-additive-field".to_owned(), true),
            ("rc-conformance-additive-field-base".to_owned(), true),
            ("rc-conformance-collections-and-maps".to_owned(), true),
            ("rc-conformance-heterogeneous-union".to_owned(), false),
        ]
    );
}

#[test]
fn a_workspace_member_alone_gives_only_its_own_conditions() {
    let project = workload("workspace").join("shared");
    let output = run(&generate_args(&project, "shared", None));
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(
        text(&output.stdout),
        "apiVersion: runtimeconditions.io/v1alpha1\n\
         kind: RuntimeConditionsProfile\n\
         metadata:\n  name: shared\n\
         workload:\n  uri: https://example.com/shared\n\
         extensions:\n  - https://runtimeconditions.io/conformance/heterogeneous-union:1.0.0\n\
         conditions:\n  - kind: selector\n    interface:\n      type: target\n    target: first\n"
    );
}
