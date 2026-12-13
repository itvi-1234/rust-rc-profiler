//! Two deployments. The configuration takes either a command or an image, so
//! each one sets one field and leaves the other out.

use rc_conformance_object_alternatives::{Configuration, Process, deployment};

pub fn declare() {
    deployment(&[
        &Process {},
        &Configuration {
            command: Some("serve --port 8080".to_owned()),
            image: None,
        },
    ]);
    deployment(&[
        &Process {},
        &Configuration {
            image: Some("registry.example.com/worker:1.0.0".to_owned()),
            ..Default::default()
        },
    ]);
}
