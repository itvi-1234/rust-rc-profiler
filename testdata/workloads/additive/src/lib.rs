//! A service whose kind and interface type come from one extension and whose
//! credential field comes from an extension that depends on it.

use rc_conformance_additive_field::{Credential, service};
use rc_conformance_additive_field_base::Http;

pub fn declare() {
    service(&[
        &Http {},
        &Credential {
            token: "SERVICE_TOKEN".to_owned(),
        },
    ]);
}
