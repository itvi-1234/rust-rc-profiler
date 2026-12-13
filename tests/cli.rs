//! Runs the rc-profiler-rust binary as a user would.

mod common;

use common::{Sandbox, expected, generate_args, profiler, run, text, workload};

const PREFIX: &str = "rc profile rust";

fn usage(prefix: &str) -> String {
    format!(
        "usage: {prefix} verify-bindings [--project DIR] [--json]\n       {prefix} generate [--project DIR] --name NAME --workload-uri URI [--workload-version VERSION] [--out FILE] [--json]\n       {prefix} --version [--json]\n"
    )
}

#[test]
fn version_text_and_json() {
    let output = run(&["--version"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        text(&output.stdout),
        format!("{}\n", env!("CARGO_PKG_VERSION"))
    );

    let output = run(&["--version", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        parsed,
        serde_json::json!({
            "name": "rc-profiler-rust",
            "version": env!("CARGO_PKG_VERSION"),
            "coreSchemas": ["0.4.0"]
        })
    );
    assert!(output.stderr.is_empty());
}

#[test]
fn help_uses_the_command_prefix() {
    let output = profiler(&["generate", "-h"])
        .env("RC_COMMAND_PREFIX", PREFIX)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(text(&output.stdout), usage(PREFIX));

    let output = run(&["--help"]);
    assert_eq!(text(&output.stdout), usage("rc-profiler-rust"));
}

#[test]
fn usage_errors_exit_2() {
    let output = profiler(&["generate", "--name", "svc"])
        .env("RC_COMMAND_PREFIX", PREFIX)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert_eq!(
        text(&output.stderr),
        format!(
            "{PREFIX}: error: usage: --workload-uri is required\n{}",
            usage(PREFIX)
        )
    );

    let output = run(&["--json", "--bogus"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        text(&output.stderr),
        "{\"error\":{\"stage\":\"usage\",\"message\":\"unknown command --json\"}}\n"
    );

    let output = run::<&str>(&[]);
    assert_eq!(output.status.code(), Some(2));
    assert!(
        text(&output.stderr).starts_with("rc-profiler-rust: error: usage: a command is required\n")
    );
}

#[test]
fn a_directory_without_cargo_toml_is_a_cargo_error() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().to_str().unwrap();
    let output = run(&[
        "generate",
        "--project",
        project,
        "--name",
        "x",
        "--workload-uri",
        "u",
        "--json",
    ]);
    assert_eq!(output.status.code(), Some(1));
    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["stage"], "cargo");
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("no Cargo project found in "),
        "{error}"
    );
}

#[test]
fn verify_bindings_lists_direct_and_dependency_crates() {
    let project = workload("documented");
    let output = run(&["verify-bindings", "--project", project.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(
        text(&output.stdout),
        "rc-conformance-documented-dependent@1.0.0 https://runtimeconditions.io/conformance/documented-dependent:1.0.0\n\
         rc-conformance-documented-extension@1.0.0 https://runtimeconditions.io/conformance/documented-extension:1.0.0\n"
    );

    let output = run(&[
        "verify-bindings",
        "--json",
        "--project",
        project.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let root = project.canonicalize().unwrap();
    assert_eq!(parsed["project"], root.to_str().unwrap());
    assert_eq!(parsed["bindings"].as_array().unwrap().len(), 2);
    assert_eq!(
        parsed["bindings"][0],
        serde_json::json!({
            "package": "rc-conformance-documented-dependent",
            "version": "1.0.0",
            "extension": "https://runtimeconditions.io/conformance/documented-dependent:1.0.0",
            "direct": true
        })
    );
    assert!(text(&output.stdout).starts_with("{\n  \"project\": "));
}

#[test]
fn generate_writes_the_expected_profile() {
    let project = workload("documented");
    let args = generate_args(&project, "documented", Some("1.0.0"));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = run(&args);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), expected("documented"));
    // The same input gives the same bytes.
    assert_eq!(run(&args).stdout, output.stdout);
}

#[test]
fn generate_out_writes_atomically() {
    let project = workload("documented");
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("profile.yaml");
    std::fs::write(&target, "old\n").unwrap();
    let mut args = generate_args(&project, "documented", Some("1.0.0"));
    args.push(format!("--out={}", target.display()));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = run(&args);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        expected("documented")
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);

    let missing = dir.path().join("missing").join("profile.yaml");
    let mut args = generate_args(&project, "documented", Some("1.0.0"));
    args.push("--out".to_owned());
    args.push(missing.to_str().unwrap().to_owned());
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = run(&args);
    assert_eq!(output.status.code(), Some(1));
    let err = text(&output.stderr);
    assert!(
        err.starts_with(&format!(
            "rc-profiler-rust: error: output: {}: cannot be written: ",
            missing.display()
        )),
        "{err}"
    );
    assert!(!missing.exists());
}

/// The owned workload with a source that has no declaration.
fn without_declarations() -> Sandbox {
    let sandbox = Sandbox::of("owned");
    sandbox.write("src/lib.rs", "pub fn nothing() {}\n");
    sandbox
}

#[test]
fn a_failed_generate_leaves_an_existing_out_file_untouched() {
    let sandbox = without_declarations();
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("profile.yaml");
    std::fs::write(&target, "old\n").unwrap();
    let mut args = generate_args(&sandbox.project(), "owned", None);
    args.push("--out".to_owned());
    args.push(target.to_str().unwrap().to_owned());
    let output = run(&args);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(
        text(&output.stderr),
        "rc-profiler-rust: error: extract: no declaration from a binding crate was found in the project\n"
    );
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "old\n");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn errors_start_with_the_command_prefix() {
    let sandbox = without_declarations();
    let args = generate_args(&sandbox.project(), "owned", None);
    let output = profiler(&args)
        .env("RC_COMMAND_PREFIX", PREFIX)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        text(&output.stderr),
        format!(
            "{PREFIX}: error: extract: no declaration from a binding crate was found in the project\n"
        )
    );

    // An empty prefix falls back to the executable name.
    let output = profiler(&args)
        .env("RC_COMMAND_PREFIX", "")
        .output()
        .unwrap();
    assert!(text(&output.stderr).starts_with("rc-profiler-rust: error: extract: "));
}

#[test]
fn json_errors_carry_the_stage_and_the_location() {
    let sandbox = without_declarations();
    let mut args = generate_args(&sandbox.project(), "owned", None);
    args.push("--json".to_owned());
    let output = profiler(&args)
        .env("RC_COMMAND_PREFIX", PREFIX)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(
        text(&output.stderr),
        "{\"error\":{\"stage\":\"extract\",\"message\":\"no declaration from a binding crate was found in the project\"}}\n"
    );

    sandbox.write(
        "src/lib.rs",
        "use rc_conformance_owned_kind_interface::{Http, Region, service};\n\n\
         #[cfg(feature = \"remote\")]\n\
         pub fn declare() {\n    service(&[&Http { endpoint: \"/\".to_owned() }, &Region { value: \"eu\".to_owned() }]);\n}\n",
    );
    let output = run(&args);
    assert_eq!(output.status.code(), Some(1));
    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(
        error,
        serde_json::json!({"error": {
            "stage": "extract",
            "message": "a declaration under #[cfg(...)] cannot be read statically",
            "location": "src/lib.rs:5:5"
        }})
    );
}

#[test]
fn an_empty_workload_version_leaves_the_version_out() {
    let project = workload("documented");
    let without = run(&generate_args(&project, "documented", None));
    assert_eq!(without.status.code(), Some(0), "{}", text(&without.stderr));
    assert!(!text(&without.stdout).contains("version: \"\""));
    let mut separate = generate_args(&project, "documented", None);
    separate.extend(["--workload-version".to_owned(), String::new()]);
    for args in [separate, generate_args(&project, "documented", Some(""))] {
        let output = run(&args);
        assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
        assert_eq!(output.stdout, without.stdout);
    }
}

#[test]
fn flags_take_their_value_in_either_form() {
    let project = workload("documented");
    let project = project.to_str().unwrap();
    let separate = run(&[
        "generate",
        "--project",
        project,
        "--name",
        "documented",
        "--workload-uri",
        "https://example.com/documented",
        "--workload-version",
        "1.0.0",
    ]);
    let joined = run(&[
        "generate",
        &format!("--project={project}"),
        "--name=documented",
        "--workload-uri=https://example.com/documented",
        "--workload-version=1.0.0",
    ]);
    assert_eq!(
        separate.status.code(),
        Some(0),
        "{}",
        text(&separate.stderr)
    );
    assert_eq!(joined.status.code(), Some(0), "{}", text(&joined.stderr));
    assert_eq!(text(&separate.stdout), expected("documented"));
    assert_eq!(separate.stdout, joined.stdout);
}

#[test]
fn more_usage_errors() {
    let cases: &[(&[&str], &str)] = &[
        (&["profile", "generate"], "unknown command profile"),
        (&["generate", "--workload-uri", "u"], "--name is required"),
        (
            &[
                "generate",
                "--name",
                "a",
                "--name",
                "b",
                "--workload-uri",
                "u",
            ],
            "--name is given more than once",
        ),
        (&["generate", "--name"], "--name needs a value"),
        (&["verify-bindings", "extra"], "unexpected argument extra"),
        (
            &["verify-bindings", "--json=yes"],
            "--json does not take a value",
        ),
        (&["--version", "--name", "x"], "unexpected argument --name"),
    ];
    for (args, message) in cases {
        let output = run(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        assert_eq!(
            text(&output.stderr),
            format!(
                "rc-profiler-rust: error: usage: {message}\n{}",
                usage("rc-profiler-rust")
            ),
            "{args:?}"
        );
    }

    let missing = workload("does-not-exist");
    let output = run(&[
        "verify-bindings",
        "--json",
        "--project",
        missing.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(2));
    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["stage"], "usage");
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .ends_with("does-not-exist does not exist"),
        "{error}"
    );
}
