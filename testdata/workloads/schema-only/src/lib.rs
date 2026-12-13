//! A job. Its extension depends on an extension that has only a schema: it
//! limits the length of the command and owns no vocabulary.

use rc_conformance_dependency_schema_only_root::{Command, Process, job};

pub fn declare() {
    job(&[
        &Process {},
        &Command {
            value: "build".to_owned(),
        },
    ]);
}
