//! Inputs the profiler must refuse, with the exact error it prints. Each
//! test changes a throwaway copy of a workload or of a binding crate.

mod common;

use common::{Sandbox, text};

/// Runs `generate` and checks that it fails with exit code 1, prints nothing
/// on stdout, and prints exactly `expected` (plus a line break) on stderr.
fn assert_fails(sandbox: &Sandbox, expected: &str) {
    let output = sandbox.generate();
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(output.stdout.is_empty());
    assert_eq!(stderr, format!("{expected}\n"));
}

/// Runs `generate` and `verify-bindings`; both must fail with `expected`.
fn assert_both_fail(sandbox: &Sandbox, expected: &str) {
    assert_fails(sandbox, expected);
    let project = sandbox.project();
    let output = common::run(&["verify-bindings", "--project", project.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(text(&output.stderr), format!("{expected}\n"));
}

/// A workload with `src/lib.rs` replaced.
fn workload_with(case: &str, source: &str) -> Sandbox {
    let sandbox = Sandbox::of(case);
    sandbox.write("src/lib.rs", source);
    sandbox
}

/// The owned workload with `src/lib.rs` replaced.
fn owned_with(source: &str) -> Sandbox {
    workload_with("owned", source)
}

const SERVICE_IMPORTS: &str = "use rc_conformance_owned_kind_interface::{Http, Region, service};\n";

/// A source with one valid declaration.
fn one_service() -> String {
    format!(
        "{SERVICE_IMPORTS}\npub fn declare() {{\n    service(&[&Http {{ endpoint: \"/\".to_owned() }}, &Region {{ value: \"eu\".to_owned() }}]);\n}}\n"
    )
}

#[test]
fn a_value_computed_at_run_time() {
    let sandbox = owned_with(&format!(
        "{SERVICE_IMPORTS}\n\
         fn region() -> String {{\n    \"eu\".to_owned()\n}}\n\n\
         pub fn declare() {{\n    service(&[&Http {{ endpoint: \"/\".to_owned() }}, &Region {{ value: region() }}]);\n}}\n"
    ));
    assert_fails(
        &sandbox,
        "rc-profiler-rust: error: extract: src/lib.rs:8:68: this value cannot be determined statically",
    );
}

#[test]
fn a_function_parameter_as_a_value() {
    let sandbox = owned_with(&format!(
        "{SERVICE_IMPORTS}\n\
         pub fn declare(region: String) {{\n    service(&[&Http {{ endpoint: \"/\".to_owned() }}, &Region {{ value: region }}]);\n}}\n"
    ));
    assert_fails(
        &sandbox,
        "rc-profiler-rust: error: extract: src/lib.rs:4:68: region is not a value the profiler can read; use an immutable let, a const or a static with a literal value",
    );
}

#[test]
fn a_declaration_inside_an_unknown_macro() {
    let sandbox = owned_with(&format!(
        "{SERVICE_IMPORTS}\n\
         pub fn declare() {{\n    println!(\"{{:?}}\", service(&[&Http {{ endpoint: \"/\".to_owned() }}, &Region {{ value: \"eu\".to_owned() }}]));\n}}\n"
    ));
    assert_fails(
        &sandbox,
        "rc-profiler-rust: error: extract: src/lib.rs:4:5: a declaration inside a macro cannot be read statically",
    );
}

#[test]
fn a_declaration_under_cfg() {
    let sandbox = owned_with(&format!(
        "{SERVICE_IMPORTS}\n\
         #[cfg(feature = \"remote\")]\n\
         pub fn declare() {{\n    service(&[&Http {{ endpoint: \"/\".to_owned() }}, &Region {{ value: \"eu\".to_owned() }}]);\n}}\n"
    ));
    assert_fails(
        &sandbox,
        "rc-profiler-rust: error: extract: src/lib.rs:5:5: a declaration under #[cfg(...)] cannot be read statically",
    );
}

#[test]
fn a_declaration_under_cfg_test_is_skipped() {
    let sandbox = owned_with(&format!(
        "{}\n\
         #[cfg(test)]\n\
         mod tests {{\n    use super::*;\n\n    #[test]\n    fn another_region() {{\n        let value = \"us\".to_owned();\n        service(&[&Http {{ endpoint: \"/\".to_owned() }}, &Region {{ value }}]);\n    }}\n}}\n",
        one_service()
    ));
    let output = sandbox.generate();
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let profile = text(&output.stdout);
    assert!(
        profile.ends_with(
            "conditions:\n  - kind: service\n    interface:\n      type: http\n      endpoint: /\n    region: eu\n"
        ),
        "{profile}"
    );
}

#[test]
fn no_declaration_at_all() {
    let sandbox = owned_with("pub fn nothing() {}\n");
    assert_fails(
        &sandbox,
        "rc-profiler-rust: error: extract: no declaration from a binding crate was found in the project",
    );
}

#[test]
fn a_source_file_that_does_not_parse() {
    let sandbox = owned_with("pub fn broken( {}\n");
    assert_fails(
        &sandbox,
        "rc-profiler-rust: error: extract: src/lib.rs:1:14: syntax error: cannot parse string into token stream",
    );
}

#[test]
fn a_changed_binding_crate_file() {
    let sandbox = owned_with(&one_service());
    sandbox.change_crate_file(
        "owned-kind-interface",
        "src/bindings.rs",
        |s| s + "// changed\n",
        false,
    );
    assert_both_fail(
        &sandbox,
        "rc-profiler-rust: error: bindings: rc-conformance-owned-kind-interface@1.0.0: src/bindings.rs differs from its file manifest digest",
    );
}

#[test]
fn a_changed_binding_model_with_fresh_file_digests() {
    let sandbox = owned_with(&one_service());
    sandbox.change_crate_file(
        "owned-kind-interface",
        "runtimeconditions/runtimeconditions.binding-model.yaml",
        |s| s.replacen("        version: 0.1.0\n", "        version: 0.1.1\n", 1),
        true,
    );
    assert_both_fail(
        &sandbox,
        "rc-profiler-rust: error: bindings: rc-conformance-owned-kind-interface@1.0.0: runtimeconditions/runtimeconditions.binding-model.yaml records the digest ed92fb578576d93e2e6d42f094841840638399d4e9405afd6e72f387f0c18d26, but its content gives 1037b426dc25d4966ab046001ce78769611f5f6704f1782a8477ffe2fa92f662",
    );
}

#[test]
fn a_changed_extension_with_fresh_file_digests() {
    let sandbox = owned_with(&one_service());
    // The schema no longer requires a region.
    sandbox.change_crate_file(
        "owned-kind-interface",
        "runtimeconditions/runtimeconditions.extension.yaml",
        |s| {
            s.replacen(
                "required: [kind, interface, region]",
                "required: [kind, interface]",
                1,
            )
        },
        true,
    );
    assert_both_fail(
        &sandbox,
        "rc-profiler-rust: error: bindings: rc-conformance-owned-kind-interface@1.0.0: the model root extension https://runtimeconditions.io/conformance/owned-kind-interface:1.0.0 1.0.0 (4449bb839a41610fa77149495a6c373a5877cc1c1e03eb91895c8e60fa76b8e7) does not match the extension definition https://runtimeconditions.io/conformance/owned-kind-interface:1.0.0 1.0.0 (1d5cb4266487b97cf47b5547da4911f66906aad4615e5c592e8711d7f0ff38e7)",
    );
}

#[test]
fn a_dependency_extension_without_a_binding_crate() {
    let sandbox = Sandbox::of("documented");
    // Replace documented-extension, which documented-dependent depends on,
    // with a plain crate of the same name and version.
    let dir = sandbox.krate("documented-extension");
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"rc-conformance-documented-extension\"\nversion = \"1.0.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("src/lib.rs"), "").unwrap();
    assert_both_fail(
        &sandbox,
        "rc-profiler-rust: error: bindings: rc-conformance-documented-dependent@1.0.0: the dependency https://runtimeconditions.io/conformance/documented-extension:1.0.0 of rc-conformance-documented-dependent@1.0.0 has no binding crate in the project",
    );
}

#[test]
fn two_conditions_with_the_same_name() {
    // A new file in a workspace member. The error names the file by its path
    // from the workspace root, and the condition number also counts the
    // conditions of calls.rs and items.rs, which come before it.
    let sandbox = Sandbox::of("workspace");
    sandbox.add_core_fields();
    sandbox.write(
        "jobs/src/routes.rs",
        "use rc_conformance_additive_field::service;\n\
         use rc_conformance_additive_field_base::{Http, Name};\n\n\
         pub fn declare() {\n\
         \x20   service(&[&Http {}, &Name { value: \"primary\".to_owned() }]);\n\
         \x20   service(&[&Http {}, &Name { value: \"primary\".to_owned() }]);\n\
         }\n",
    );
    sandbox.write(
        "jobs/src/lib.rs",
        "pub mod calls;\nmod items;\nmod routes;\n\n\
         pub fn declare() {\n\
         \x20   calls::declare();\n\
         \x20   items::declare();\n\
         \x20   routes::declare();\n\
         \x20   shared::declare_target();\n\
         }\n",
    );
    assert_fails(
        &sandbox,
        "rc-profiler-rust: error: validate: jobs/src/routes.rs:6:5: condition 4 has duplicate name \"primary\"",
    );
}

#[test]
fn a_value_outside_the_extension_schema_in_a_workspace_member() {
    // The error names the member file, and the condition number counts the
    // condition of calls.rs first.
    let sandbox = Sandbox::of("workspace");
    let items = sandbox.project().join("jobs/src/items.rs");
    let source = std::fs::read_to_string(&items).unwrap();
    let changed = source.replace("const PRIMARY: i64 = 1;", "const PRIMARY: i64 = 3;");
    assert_ne!(changed, source);
    std::fs::write(&items, changed).unwrap();
    assert_fails(
        &sandbox,
        "rc-profiler-rust: error: validate: jobs/src/items.rs:7:5: condition 2 (collection) does not satisfy https://runtimeconditions.io/conformance/collections-and-maps:1.0.0#schema:collection-shapes: /entries/0/value 3 is not one of 1 or 2",
    );
}

#[test]
fn a_value_outside_the_extension_schema() {
    // The root extension allows any command; the extension it depends on
    // allows at most six characters.
    let sandbox = workload_with(
        "schema-only",
        "use rc_conformance_dependency_schema_only_root::{Command, Process, job};\n\n\
         pub fn declare() {\n\
         \x20   job(&[&Process {}, &Command { value: \"compile\".to_owned() }]);\n\
         }\n",
    );
    assert_fails(
        &sandbox,
        "rc-profiler-rust: error: validate: src/lib.rs:4:5: condition 1 (job) does not satisfy https://runtimeconditions.io/conformance/dependency-schema-only-dependency:1.0.0#schema:command-limit: /command \"compile\" is longer than 6 characters",
    );
}

#[test]
fn a_type_from_another_declaration() {
    let sandbox = workload_with(
        "documented",
        "use rc_conformance_documented_extension::{KeyValue, Relational, cache};\n\n\
         pub fn declare() {\n    cache(&[&KeyValue { engine: None }, &Relational { engine: None }]);\n}\n",
    );
    assert_fails(
        &sandbox,
        "rc-profiler-rust: error: extract: src/lib.rs:4:41: Relational is not a field of the cache declaration",
    );
}

#[test]
fn a_declaration_in_an_included_file() {
    let sandbox = owned_with(&format!(
        "{SERVICE_IMPORTS}\n\
         pub fn declare() {{\n    service(&[&Http {{ endpoint: \"/\".to_owned() }}, &Region {{ value: \"eu\".to_owned() }}]);\n    include!(\"decl.rs\");\n}}\n"
    ));
    sandbox.write(
        "src/decl.rs",
        "service(&[&Http { endpoint: \"/\".to_owned() }, &Region { value: \"us\".to_owned() }])\n",
    );
    assert_fails(
        &sandbox,
        "rc-profiler-rust: error: extract: src/lib.rs:5:5: a declaration inside an included file cannot be read statically",
    );
    sandbox.write("src/decl.rs", "let _unused = 1;\n");
    let output = sandbox.generate();
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    std::fs::remove_file(sandbox.project().join("src/decl.rs")).unwrap();
    assert_fails(
        &sandbox,
        "rc-profiler-rust: error: extract: src/lib.rs:5:5: the file decl.rs named by include! cannot be read",
    );
}

/// `fn z() -> u8 { ((..(1)..)) }` with `depth` parentheses.
fn deeply_nested(depth: usize) -> String {
    format!(
        "pub fn z() -> u8 {{ {}1{} }}\n",
        "(".repeat(depth),
        ")".repeat(depth)
    )
}

#[test]
fn deeply_nested_workload_code() {
    for depth in [1000, 50_000] {
        let sandbox = owned_with(&deeply_nested(depth));
        assert_fails(
            &sandbox,
            "rc-profiler-rust: error: extract: src/lib.rs:1:147: is nested too deeply to be read (more than 128 levels)",
        );
    }
}

#[test]
fn deeply_nested_binding_crate_code() {
    let sandbox = owned_with(&one_service());
    let mut line = 0;
    sandbox.change_crate_file(
        "owned-kind-interface",
        "src/bindings.rs",
        |s| {
            line = s.lines().count() + 1;
            s + &deeply_nested(3000)
        },
        true,
    );
    assert_both_fail(
        &sandbox,
        &format!(
            "rc-profiler-rust: error: bindings: rc-conformance-owned-kind-interface@1.0.0/src/bindings.rs:{line}:147: is nested too deeply to be read (more than 128 levels)"
        ),
    );
}

#[test]
fn a_binding_crate_without_its_bindings_file() {
    let sandbox = Sandbox::of("documented");
    std::fs::remove_file(
        sandbox
            .krate("documented-dependent")
            .join("runtimeconditions/runtimeconditions.bindings.yaml"),
    )
    .unwrap();
    assert_both_fail(
        &sandbox,
        "rc-profiler-rust: error: bindings: rc-conformance-documented-dependent@1.0.0: runtimeconditions/runtimeconditions.bindings.yaml is listed in the resource file manifest but missing",
    );
}

#[test]
fn a_missing_lock_file() {
    let sandbox = owned_with(&one_service());
    let lock = sandbox.project().join("Cargo.lock");
    std::fs::remove_file(&lock).unwrap();
    assert_both_fail(
        &sandbox,
        &format!(
            "rc-profiler-rust: error: cargo: the lock file {} is missing; run cargo generate-lockfile in the project and try again",
            lock.display()
        ),
    );
}
