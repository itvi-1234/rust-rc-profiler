//! Two services. The mode field allows different values for each interface
//! type, and base_url is a field name with an underscore.

use rc_conformance_scoped_domains_collisions::{
    BaseUrl, Grpc, GrpcMode, GrpcModeValue, Http, HttpMode, HttpModeValue, service,
};

pub fn declare() {
    service(&[
        &Http {},
        &HttpMode {
            value: HttpModeValue::Proxy,
        },
        &BaseUrl {
            value: "https://gateway.example.com".to_owned(),
        },
    ]);
    service(&[
        &Grpc {},
        &GrpcMode {
            value: GrpcModeValue::Streaming,
        },
    ]);
}
