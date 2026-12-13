//! Command-line parsing, dispatch, and output.

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;

use crate::catalog::VerifiedBinding;
use crate::error::{ProfilerError, Result, Stage, command_name};
use crate::yaml::{Map, Value};

/// The profiler version, from Cargo.toml.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The executable name reported by `--version --json`.
pub const EXECUTABLE: &str = "rc-profiler-rust";

/// The usage text, without a trailing newline. Continuation lines are
/// indented 7 spaces so they line up after `usage: `.
pub fn usage(prefix: &str) -> String {
    format!(
        "usage: {prefix} verify-bindings [--project DIR] [--json]\n\
         \x20      {prefix} generate [--project DIR] --name NAME --workload-uri URI [--workload-version VERSION] [--out FILE] [--json]\n\
         \x20      {prefix} --version [--json]"
    )
}

/// `{"name":"rc-profiler-rust","version":"<v>","coreSchemas":["0.4.0"]}` on one line.
pub fn version_json() -> String {
    let schemas = crate::schema::CORE_SCHEMAS
        .iter()
        .map(|s| format!("\"{s}\""))
        .collect::<Vec<_>>()
        .join(",");
    format!("{{\"name\":\"{EXECUTABLE}\",\"version\":\"{VERSION}\",\"coreSchemas\":[{schemas}]}}")
}

/// A parsed command line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// `-h` / `--help`: usage to stdout, exit 0.
    Help,
    /// `--version [--json]`.
    Version {
        json: bool,
    },
    VerifyBindings {
        project: PathBuf,
        json: bool,
    },
    Generate {
        project: PathBuf,
        name: String,
        workload_uri: String,
        workload_version: Option<String>,
        out: Option<PathBuf>,
        json: bool,
    },
}

/// Parses arguments (stage `usage` on error, exit code 2). Rules:
/// - no arguments: "a command is required";
/// - `--version` only as the first argument, optionally followed by `--json`;
///   anything else after it: "unexpected argument X";
/// - `-h`/`--help` anywhere gives [`Command::Help`], except as the value of a
///   value flag written `--flag -h`;
/// - commands `verify-bindings` and `generate`; other: "unknown command X";
/// - value flags `--project`, `--name`, `--workload-uri`, `--workload-version`,
///   `--out` (generate) and `--project` (verify-bindings), written `--flag value`
///   or `--flag=value`; `--json` takes no value ("--json does not take a value");
/// - unknown flag or positional: "unexpected argument X"; repeated flag:
///   "X is given more than once"; missing or empty value: "X needs a value",
///   except that an empty `--workload-version` is accepted and means no version;
///   missing required flag: "X is required" (`--name`, then `--workload-uri`);
/// - non-UTF-8 argument: "arguments must be valid UTF-8";
/// - `--project` defaults to "."; it must be an existing directory
///   ("the project directory <abs> does not exist", or "... is not a directory");
///   the returned path is absolute.
///
/// Help is checked before everything else except the empty command line, so
/// `--version --help` prints the usage.
pub fn parse(args: &[OsString]) -> Result<Command> {
    let args: Vec<&str> = args
        .iter()
        .map(|a| a.to_str())
        .collect::<Option<_>>()
        .ok_or_else(|| ProfilerError::usage("arguments must be valid UTF-8"))?;
    let Some((&command, rest)) = args.split_first() else {
        return Err(ProfilerError::usage("a command is required"));
    };
    if wants_help(&args) {
        return Ok(Command::Help);
    }
    match command {
        "--version" => match rest {
            [] => Ok(Command::Version { json: false }),
            ["--json"] => Ok(Command::Version { json: true }),
            ["--json", extra, ..] | [extra, ..] => {
                Err(ProfilerError::usage(format!("unexpected argument {extra}")))
            }
        },
        "verify-bindings" => {
            let flags = Flags::parse(rest, &["--project"])?;
            Ok(Command::VerifyBindings {
                project: project_dir(flags.value("--project"))?,
                json: flags.json,
            })
        }
        "generate" => {
            let flags = Flags::parse(
                rest,
                &[
                    "--project",
                    "--name",
                    "--workload-uri",
                    "--workload-version",
                    "--out",
                ],
            )?;
            let name = flags.required("--name")?;
            let workload_uri = flags.required("--workload-uri")?;
            Ok(Command::Generate {
                project: project_dir(flags.value("--project"))?,
                name,
                workload_uri,
                workload_version: flags
                    .value("--workload-version")
                    .filter(|version| !version.is_empty())
                    .map(str::to_owned),
                out: flags.value("--out").map(PathBuf::from),
                json: flags.json,
            })
        }
        other => Err(ProfilerError::usage(format!("unknown command {other}"))),
    }
}

/// Every flag that takes a value, for any command.
const VALUE_FLAGS: &[&str] = &[
    "--project",
    "--name",
    "--workload-uri",
    "--workload-version",
    "--out",
];

/// True when `-h` or `--help` appears as an argument of its own, not as the
/// value of a value flag written `--flag -h`.
fn wants_help(args: &[&str]) -> bool {
    let mut index = 0;
    while index < args.len() {
        let arg = args[index];
        if VALUE_FLAGS.contains(&arg) {
            index += 2;
            continue;
        }
        if arg == "-h" || arg == "--help" {
            return true;
        }
        index += 1;
    }
    false
}

/// The flags of one command.
struct Flags<'a> {
    values: Vec<(&'a str, &'a str)>,
    json: bool,
}

impl<'a> Flags<'a> {
    fn parse(args: &[&'a str], allowed: &[&'a str]) -> Result<Flags<'a>> {
        let mut flags = Flags {
            values: Vec::new(),
            json: false,
        };
        let mut index = 0;
        while index < args.len() {
            let arg = args[index];
            index += 1;
            if arg == "--json" {
                if flags.json {
                    return Err(ProfilerError::usage("--json is given more than once"));
                }
                flags.json = true;
                continue;
            }
            if arg.starts_with("--json=") {
                return Err(ProfilerError::usage("--json does not take a value"));
            }
            let (name, inline) = match arg.split_once('=') {
                Some((name, value)) if name.starts_with("--") => (name, Some(value)),
                _ => (arg, None),
            };
            let Some(&name) = allowed.iter().find(|&&flag| flag == name) else {
                return Err(ProfilerError::usage(format!("unexpected argument {arg}")));
            };
            if flags.value(name).is_some() {
                return Err(ProfilerError::usage(format!(
                    "{name} is given more than once"
                )));
            }
            let value = match inline {
                Some(value) => Some(value),
                None => args.get(index).inspect(|_| index += 1).copied(),
            };
            // An empty `--workload-version` means "no version", so scripts can
            // always pass `--workload-version "$VERSION"`.
            let value = match value {
                Some(value) if !value.is_empty() || name == "--workload-version" => value,
                _ => return Err(ProfilerError::usage(format!("{name} needs a value"))),
            };
            flags.values.push((name, value));
        }
        Ok(flags)
    }

    fn value(&self, name: &str) -> Option<&'a str> {
        self.values
            .iter()
            .find(|(flag, _)| *flag == name)
            .map(|(_, value)| *value)
    }

    fn required(&self, name: &str) -> Result<String> {
        self.value(name)
            .map(str::to_owned)
            .ok_or_else(|| ProfilerError::usage(format!("{name} is required")))
    }
}

/// `--project` (default `.`) as an absolute path to an existing directory.
fn project_dir(given: Option<&str>) -> Result<PathBuf> {
    let given = PathBuf::from(given.unwrap_or("."));
    let absolute = std::path::absolute(&given).unwrap_or(given);
    if !absolute.is_dir() {
        let problem = if absolute.exists() {
            "is not a directory"
        } else {
            "does not exist"
        };
        return Err(ProfilerError::usage(format!(
            "the project directory {} {problem}",
            absolute.display()
        )));
    }
    Ok(absolute)
}

/// Runs the profiler and returns the exit code (0, 1, or 2).
///
/// - JSON error mode when any argument is exactly `--json`;
/// - errors go to stderr: text `ProfilerError::text(command_name())`, and for usage
///   errors a newline plus [`usage`]; or `ProfilerError::json()` in JSON mode;
///   always followed by a newline;
/// - `--version`: `VERSION` + newline, or [`version_json`] + newline;
/// - `verify-bindings`: text lines `<package>@<version> <extension id>` with
///   ` (dependency)` when not direct, sorted by package; with `--json` the pretty
///   JSON `{"project": "<abs>", "bindings": [{"package","version","extension","direct"}]}`
///   + newline;
/// - `generate`: YAML to stdout, or [`crate::writer::write_atomic`] to `--out`
///   (nothing written on failure, nothing printed on success).
///
/// A panic inside the profiler is reported as a stage `internal` error.
pub fn run(args: &[OsString], stdout: &mut dyn Write, stderr: &mut dyn Write) -> i32 {
    let json = args.iter().any(|a| a == "--json");
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let command = parse(args)?;
        execute(command, &mut *stdout)
    }))
    .unwrap_or_else(|payload| {
        let detail = payload
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "a panic without a message".to_owned());
        Err(ProfilerError::new(
            Stage::Internal,
            format!("unexpected failure: {detail}"),
        ))
    });
    match outcome {
        Ok(()) => 0,
        Err(error) => {
            let _ = stderr.write_all(error_text(&error, json).as_bytes());
            let _ = stderr.flush();
            error.exit_code()
        }
    }
}

/// The text written to stderr for an error, with its trailing newline.
pub fn error_text(error: &ProfilerError, json: bool) -> String {
    if json {
        return format!("{}\n", error.json());
    }
    let prefix = command_name();
    if error.stage == Stage::Usage {
        format!("{}\n{}\n", error.text(&prefix), usage(&prefix))
    } else {
        format!("{}\n", error.text(&prefix))
    }
}

/// Runs a parsed command, writing its normal output to `stdout`.
pub fn execute(command: Command, stdout: &mut dyn Write) -> Result<()> {
    match command {
        Command::Help => emit(stdout, &format!("{}\n", usage(&command_name()))),
        Command::Version { json: false } => emit(stdout, &format!("{VERSION}\n")),
        Command::Version { json: true } => emit(stdout, &format!("{}\n", version_json())),
        Command::VerifyBindings { project, json } => {
            crate::schema::check_core_pin()?;
            let project = crate::discovery::load_project(&project)?;
            let catalog = crate::catalog::Catalog::load(&project)?;
            let rows = catalog.summary(&project);
            let text = if json {
                verify_json(&project.root.to_string_lossy(), &rows)
            } else {
                verify_text(&rows)
            };
            emit(stdout, &text)
        }
        Command::Generate {
            project,
            name,
            workload_uri,
            workload_version,
            out,
            json: _,
        } => {
            let request = crate::profile::Request {
                project,
                name,
                workload_uri,
                workload_version,
            };
            let text = crate::profile::generate(&request)?;
            match out {
                Some(path) => crate::writer::write_atomic(&path, text.as_bytes()),
                None => emit(stdout, &text),
            }
        }
    }
}

/// `verify-bindings` text: one line per crate.
pub fn verify_text(rows: &[VerifiedBinding]) -> String {
    rows.iter()
        .map(|row| {
            format!(
                "{}@{} {}{}\n",
                row.package,
                row.version,
                row.extension,
                if row.direct { "" } else { " (dependency)" }
            )
        })
        .collect()
}

/// `verify-bindings --json` output, pretty JSON with a trailing newline.
pub fn verify_json(project_root: &str, rows: &[VerifiedBinding]) -> String {
    let bindings = rows
        .iter()
        .map(|row| {
            let mut entry = Map::new();
            entry.insert("package", Value::String(row.package.clone()));
            entry.insert("version", Value::String(row.version.clone()));
            entry.insert("extension", Value::String(row.extension.clone()));
            entry.insert("direct", Value::Bool(row.direct));
            Value::Map(entry)
        })
        .collect();
    let mut top = Map::new();
    top.insert("project", Value::String(project_root.to_owned()));
    top.insert("bindings", Value::Seq(bindings));
    format!("{}\n", crate::canonical::json_text(&Value::Map(top), true))
}

/// Writes normal output; a failure (for example a closed pipe) is an output error.
fn emit(stdout: &mut dyn Write, text: &str) -> Result<()> {
    stdout
        .write_all(text.as_bytes())
        .and_then(|()| stdout.flush())
        .map_err(|e| {
            ProfilerError::new(
                Stage::Output,
                format!("cannot write to standard output: {e}"),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    fn parsed(list: &[&str]) -> Result<Command> {
        parse(&args(list))
    }

    fn usage_message(list: &[&str]) -> String {
        let error = parsed(list).unwrap_err();
        assert_eq!(error.stage, Stage::Usage, "{list:?}");
        assert_eq!(error.exit_code(), 2);
        error.message
    }

    fn cwd() -> PathBuf {
        std::env::current_dir().unwrap()
    }

    fn run_capture(list: &[&str]) -> (i32, String, String) {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run(&args(list), &mut out, &mut err);
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    #[test]
    fn usage_text_lines_up() {
        assert_eq!(
            usage("rc profile rust"),
            "usage: rc profile rust verify-bindings [--project DIR] [--json]\n       rc profile rust generate [--project DIR] --name NAME --workload-uri URI [--workload-version VERSION] [--out FILE] [--json]\n       rc profile rust --version [--json]"
        );
    }

    #[test]
    fn version_json_has_the_handshake_shape() {
        assert_eq!(
            version_json(),
            format!(
                "{{\"name\":\"rc-profiler-rust\",\"version\":\"{VERSION}\",\"coreSchemas\":[\"0.4.0\"]}}"
            )
        );
        let parsed: serde_json::Value = serde_json::from_str(&version_json()).unwrap();
        assert_eq!(parsed["coreSchemas"][0], "0.4.0");
    }

    #[test]
    fn parses_version_and_help() {
        assert_eq!(
            parsed(&["--version"]).unwrap(),
            Command::Version { json: false }
        );
        assert_eq!(
            parsed(&["--version", "--json"]).unwrap(),
            Command::Version { json: true }
        );
        assert_eq!(usage_message(&["--version", "x"]), "unexpected argument x");
        assert_eq!(
            usage_message(&["--version", "--json", "--json"]),
            "unexpected argument --json"
        );
        assert_eq!(parsed(&["-h"]).unwrap(), Command::Help);
        assert_eq!(parsed(&["--help"]).unwrap(), Command::Help);
        assert_eq!(parsed(&["generate", "--help"]).unwrap(), Command::Help);
        assert_eq!(parsed(&["nonsense", "-h"]).unwrap(), Command::Help);
        assert_eq!(parsed(&["--version", "-h"]).unwrap(), Command::Help);
    }

    #[test]
    fn help_after_a_value_flag_is_a_value() {
        let command = parsed(&["generate", "--name", "-h", "--workload-uri", "u"]).unwrap();
        match command {
            Command::Generate { name, .. } => assert_eq!(name, "-h"),
            other => panic!("{other:?}"),
        }
        // `--flag=value` keeps the next argument free.
        assert_eq!(
            parsed(&["generate", "--name=x", "-h"]).unwrap(),
            Command::Help
        );
    }

    #[test]
    fn parses_generate_in_both_flag_forms() {
        let command = parsed(&[
            "generate",
            "--name",
            "svc",
            "--workload-uri=https://example.com/svc",
            "--workload-version",
            "1.2.3",
            "--out=profile.yaml",
            "--json",
        ])
        .unwrap();
        assert_eq!(
            command,
            Command::Generate {
                project: cwd(),
                name: "svc".to_owned(),
                workload_uri: "https://example.com/svc".to_owned(),
                workload_version: Some("1.2.3".to_owned()),
                out: Some(PathBuf::from("profile.yaml")),
                json: true,
            }
        );
        let command = parsed(&["generate", "--workload-uri", "u", "--name", "n"]).unwrap();
        assert_eq!(
            command,
            Command::Generate {
                project: cwd(),
                name: "n".to_owned(),
                workload_uri: "u".to_owned(),
                workload_version: None,
                out: None,
                json: false,
            }
        );
    }

    #[test]
    fn an_empty_workload_version_means_no_version() {
        for args in [
            &[
                "generate",
                "--name=n",
                "--workload-uri=u",
                "--workload-version",
                "",
            ][..],
            &[
                "generate",
                "--name=n",
                "--workload-uri=u",
                "--workload-version=",
            ][..],
        ] {
            match parsed(args).unwrap() {
                Command::Generate {
                    workload_version, ..
                } => assert_eq!(workload_version, None),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn parses_verify_bindings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap();
        assert_eq!(
            parsed(&["verify-bindings", "--project", path]).unwrap(),
            Command::VerifyBindings {
                project: dir.path().to_path_buf(),
                json: false,
            }
        );
        assert_eq!(
            parsed(&["verify-bindings", "--json", &format!("--project={path}")]).unwrap(),
            Command::VerifyBindings {
                project: dir.path().to_path_buf(),
                json: true,
            }
        );
        assert_eq!(
            parsed(&["verify-bindings"]).unwrap(),
            Command::VerifyBindings {
                project: cwd(),
                json: false,
            }
        );
    }

    #[test]
    fn relative_projects_become_absolute() {
        match parsed(&["verify-bindings", "--project", "src"]).unwrap() {
            Command::VerifyBindings { project, .. } => assert_eq!(project, cwd().join("src")),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn reports_usage_errors() {
        assert_eq!(usage_message(&[]), "a command is required");
        assert_eq!(usage_message(&["build"]), "unknown command build");
        assert_eq!(
            usage_message(&["profile", "generate"]),
            "unknown command profile"
        );
        assert_eq!(usage_message(&["--json"]), "unknown command --json");
        assert_eq!(
            usage_message(&["verify-bindings", "--name", "x"]),
            "unexpected argument --name"
        );
        assert_eq!(
            usage_message(&["verify-bindings", "extra"]),
            "unexpected argument extra"
        );
        assert_eq!(
            usage_message(&["generate", "--nmae=x"]),
            "unexpected argument --nmae=x"
        );
        assert_eq!(
            usage_message(&["generate", "-n", "x"]),
            "unexpected argument -n"
        );
        assert_eq!(
            usage_message(&["generate", "--name", "a", "--name", "b"]),
            "--name is given more than once"
        );
        assert_eq!(
            usage_message(&["generate", "--name=a", "--name=b"]),
            "--name is given more than once"
        );
        assert_eq!(
            usage_message(&["generate", "--json", "--json"]),
            "--json is given more than once"
        );
        assert_eq!(
            usage_message(&["generate", "--json=true"]),
            "--json does not take a value"
        );
        assert_eq!(
            usage_message(&["generate", "--name"]),
            "--name needs a value"
        );
        assert_eq!(
            usage_message(&["generate", "--name="]),
            "--name needs a value"
        );
        assert_eq!(
            usage_message(&["generate", "--name", ""]),
            "--name needs a value"
        );
        assert_eq!(
            usage_message(&["generate", "--name", "n", "--workload-version"]),
            "--workload-version needs a value"
        );
        assert_eq!(usage_message(&["generate"]), "--name is required");
        assert_eq!(
            usage_message(&["generate", "--name", "n"]),
            "--workload-uri is required"
        );
        assert_eq!(
            usage_message(&["generate", "--workload-uri", "u"]),
            "--name is required"
        );
    }

    #[test]
    fn reports_a_missing_project_directory() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope");
        assert_eq!(
            usage_message(&[
                "generate",
                "--project",
                missing.to_str().unwrap(),
                "--name",
                "n",
                "--workload-uri",
                "u"
            ]),
            format!("the project directory {} does not exist", missing.display())
        );
        let file = dir.path().join("file");
        std::fs::write(&file, "").unwrap();
        assert_eq!(
            usage_message(&["verify-bindings", "--project", file.to_str().unwrap()]),
            format!(
                "the project directory {} is not a directory",
                file.display()
            )
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_arguments_that_are_not_utf8() {
        use std::os::unix::ffi::OsStringExt;
        let list = vec![
            OsString::from("generate"),
            OsString::from_vec(vec![0x2d, 0x2d, 0xff]),
        ];
        let error = parse(&list).unwrap_err();
        assert_eq!(error.message, "arguments must be valid UTF-8");
        assert_eq!(error.exit_code(), 2);
    }

    #[test]
    fn run_prints_help_and_version() {
        let prefix = command_name();
        assert_eq!(
            run_capture(&["--help"]),
            (0, format!("{}\n", usage(&prefix)), String::new())
        );
        assert_eq!(
            run_capture(&["--version"]),
            (0, format!("{VERSION}\n"), String::new())
        );
        assert_eq!(
            run_capture(&["--version", "--json"]),
            (0, format!("{}\n", version_json()), String::new())
        );
    }

    #[test]
    fn run_reports_usage_errors_with_usage_text() {
        let prefix = command_name();
        let (code, out, err) = run_capture(&["bogus"]);
        assert_eq!(code, 2);
        assert_eq!(out, "");
        assert_eq!(
            err,
            format!(
                "{prefix}: error: usage: unknown command bogus\n{}\n",
                usage(&prefix)
            )
        );
    }

    #[test]
    fn run_reports_json_errors() {
        let (code, out, err) = run_capture(&["generate", "--json"]);
        assert_eq!(code, 2);
        assert_eq!(out, "");
        assert_eq!(
            err,
            "{\"error\":{\"stage\":\"usage\",\"message\":\"--name is required\"}}\n"
        );
    }

    #[test]
    fn error_text_forms() {
        let prefix = command_name();
        let error = ProfilerError::at(Stage::Extract, "src/lib.rs:3:5", "bad \"call\"");
        assert_eq!(
            error_text(&error, false),
            format!("{prefix}: error: extract: src/lib.rs:3:5: bad \"call\"\n")
        );
        assert_eq!(
            error_text(&error, true),
            "{\"error\":{\"stage\":\"extract\",\"message\":\"bad \\\"call\\\"\",\"location\":\"src/lib.rs:3:5\"}}\n"
        );
        assert_eq!(error.exit_code(), 1);
    }

    #[test]
    fn verify_text_marks_dependencies() {
        let rows = vec![
            VerifiedBinding {
                package: "rc-conformance-additive-field-base".to_owned(),
                version: "1.0.0".to_owned(),
                extension: "https://runtimeconditions.io/conformance/additive-field-base:1.0.0"
                    .to_owned(),
                direct: false,
            },
            VerifiedBinding {
                package: "rc-conformance-additive-field".to_owned(),
                version: "1.0.0".to_owned(),
                extension: "https://runtimeconditions.io/conformance/additive-field:1.0.0"
                    .to_owned(),
                direct: true,
            },
        ];
        assert_eq!(
            verify_text(&rows),
            "rc-conformance-additive-field-base@1.0.0 https://runtimeconditions.io/conformance/additive-field-base:1.0.0 (dependency)\n\
             rc-conformance-additive-field@1.0.0 https://runtimeconditions.io/conformance/additive-field:1.0.0\n"
        );
        assert_eq!(verify_text(&[]), "");
    }

    #[test]
    fn verify_json_keeps_key_order() {
        let rows = vec![VerifiedBinding {
            package: "p".to_owned(),
            version: "0.1.0".to_owned(),
            extension: "urn:x".to_owned(),
            direct: true,
        }];
        assert_eq!(
            verify_json("/w", &rows),
            "{\n  \"project\": \"/w\",\n  \"bindings\": [\n    {\n      \"package\": \"p\",\n      \"version\": \"0.1.0\",\n      \"extension\": \"urn:x\",\n      \"direct\": true\n    }\n  ]\n}\n"
        );
    }

    #[test]
    fn closed_output_is_an_output_error() {
        struct Closed;
        impl Write for Closed {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "closed",
                ))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut err = Vec::new();
        let code = run(&args(&["--version"]), &mut Closed, &mut err);
        assert_eq!(code, 1);
        let err = String::from_utf8(err).unwrap();
        assert!(
            err.ends_with(": error: output: cannot write to standard output: closed\n"),
            "{err}"
        );
    }
}
