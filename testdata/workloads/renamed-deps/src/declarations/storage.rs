use crate::config::CACHE_URL;
use envcfg::{
    KeyValueConfiguration, KeyValueConfigurationEnv,
    KeyValueConfigurationEnvItem as Variable,
};
use rc::RelationalEngine as Engine;

const DATABASE: rc::Relational = rc::Relational {
    engine: Some(Engine::Postgres),
};

pub fn declare() {
    envcfg::datastore(&[&DATABASE]);
    envcfg::cache(&[
        &rc::KeyValue::default(),
        &KeyValueConfiguration {
            alternatives: None,
            env: Some(KeyValueConfigurationEnv(vec![Variable {
                name: CACHE_URL.to_owned(),
                property: "url".to_owned(),
                required: Some(true),
                sensitive: None,
            }])),
        },
    ]);
}
