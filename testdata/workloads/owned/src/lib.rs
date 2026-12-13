//! A service that is reached over HTTP and runs in one region. The kind, the
//! interface type and both fields come from one extension.

use rc_conformance_owned_kind_interface::{Http, Region, service};

pub fn declare() {
    service(&[
        &Http {
            endpoint: "https://api.example.com/v1".to_owned(),
        },
        &Region {
            value: "eu-west".to_owned(),
        },
    ]);
}
