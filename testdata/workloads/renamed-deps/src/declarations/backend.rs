use super::super::config;

pub fn declare() {
    ::rc::api(&[
        &::rc::Http {
            operations: None,
            spec: Some(::rc::Spec {
                format: ::rc::Format::Openapi,
                uri: config::SPEC_URI.into(),
                version: None,
            }),
        },
        &envcfg::HttpConfiguration {
            alternatives: None,
            env: Some(envcfg::HttpConfigurationEnv(vec![
                envcfg::HttpConfigurationEnvItem {
                    name: config::BACKEND_URL.into(),
                    property: String::from("baseUrl"),
                    required: Some(true),
                    sensitive: None,
                },
                envcfg::HttpConfigurationEnvItem {
                    name: String::from(config::BACKEND_TOKEN),
                    property: "token".to_string(),
                    required: Some(true),
                    sensitive: Some(true),
                },
            ])),
        },
    ]);
}
