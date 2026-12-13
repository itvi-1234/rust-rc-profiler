//! A service that reads items from an HTTP API, sends mail and keeps data in a
//! key/value cache. The configuration fields come from a second extension.

use std::collections::BTreeMap;

use rc_conformance_documented_dependent::{
    HttpConfiguration, HttpConfigurationEnv, HttpConfigurationEnvItem, KeyValueConfiguration,
    KeyValueConfigurationAlternatives, KeyValueConfigurationAlternativesItem,
    KeyValueConfigurationAlternativesItemEnv,
    KeyValueConfigurationAlternativesItemEnvItem as Var,
};
use rc_conformance_documented_extension::{
    Format, Http, HttpOperations, HttpOperationsItem, KeyValue, Method, ResponseSchema,
    ResponseSchemaVariant2, SimpleSchema, SimpleSchemaVariant3, Smtp, SmtpOperations,
    SmtpOperationsItem, Spec, api, cache,
};

pub fn declare() {
    api(&[
        &Http {
            operations: Some(HttpOperations(vec![HttpOperationsItem {
                method: Method::Get,
                path: "/items/{id}".to_owned(),
                request_body_schema: None,
                response_schema: Some(ResponseSchema::Variant2(ResponseSchemaVariant2(
                    BTreeMap::from([
                        (
                            "id".to_owned(),
                            SimpleSchema::Variant3(SimpleSchemaVariant3::Integer),
                        ),
                        (
                            "done".to_owned(),
                            SimpleSchema::Variant3(SimpleSchemaVariant3::Boolean),
                        ),
                        (
                            "title".to_owned(),
                            SimpleSchema::Variant3(SimpleSchemaVariant3::String),
                        ),
                    ]),
                ))),
            }])),
            spec: Some(Spec {
                format: Format::Openapi,
                uri: "catalog://api/default/items-api".to_owned(),
                version: Some("1.0.0".to_owned()),
            }),
        },
        &HttpConfiguration {
            alternatives: None,
            env: Some(HttpConfigurationEnv(vec![HttpConfigurationEnvItem {
                name: "ITEMS_API_URL".to_owned(),
                property: "baseUrl".to_owned(),
                required: Some(true),
                sensitive: None,
            }])),
        },
    ]);
    api(&[&Smtp {
        operations: SmtpOperations(vec![SmtpOperationsItem::Send]),
    }]);
    cache(&[
        &KeyValue { engine: None },
        &KeyValueConfiguration {
            alternatives: Some(KeyValueConfigurationAlternatives(vec![
                KeyValueConfigurationAlternativesItem {
                    env: KeyValueConfigurationAlternativesItemEnv(vec![Var {
                        name: "CACHE_URL".to_owned(),
                        property: "url".to_owned(),
                        required: None,
                        sensitive: Some(true),
                    }]),
                },
                KeyValueConfigurationAlternativesItem {
                    env: KeyValueConfigurationAlternativesItemEnv(vec![
                        Var {
                            name: "CACHE_HOST".to_owned(),
                            property: "hostname".to_owned(),
                            required: None,
                            sensitive: None,
                        },
                        Var {
                            name: "CACHE_PORT".to_owned(),
                            property: "port".to_owned(),
                            required: None,
                            sensitive: None,
                        },
                    ]),
                },
            ])),
            env: None,
        },
    ]);
}
