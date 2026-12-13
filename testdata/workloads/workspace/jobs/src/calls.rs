use rc_conformance_additive_field::{Credential, service as call};
use rc_conformance_additive_field_base::Http;

const TOKEN: &str = "JOBS_TOKEN";

pub fn declare() {
    call(&[
        &Http {},
        &Credential {
            token: TOKEN.to_owned(),
        },
    ]);
}
