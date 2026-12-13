//! A condition whose interface type and field names have digits, underscores
//! and a non-ASCII letter. The profile must use the names of the extension,
//! not the Rust names.

use rc_conformance_source_name_preservation::{ApiUrl, Café, HttpServer2Url, Patch9, class};

pub fn declare() {
    class(&[
        &HttpServer2Url {},
        &Patch9 {
            value: "9.1".to_owned(),
        },
        &Café {
            value: "au lait".to_owned(),
        },
        &ApiUrl {
            value: "https://api.example.com".to_owned(),
        },
    ]);
}
