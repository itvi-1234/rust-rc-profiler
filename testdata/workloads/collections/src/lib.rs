//! A collection with a list of strings, a list of objects and a map.

use std::collections::BTreeMap;

use rc_conformance_collections_and_maps::{
    Entries, EntriesItem, EntriesValue, Items, Labels, LabelsValue, Tags, TagsValue, collection,
};

pub fn declare() {
    collection(&[
        &Items {},
        &Tags {
            value: TagsValue(vec!["blue".to_owned(), "green".to_owned()]),
        },
        &Entries {
            value: EntriesValue(vec![
                EntriesItem {
                    key: "first".to_owned(),
                    value: 1,
                },
                EntriesItem {
                    key: "second".to_owned(),
                    value: 2,
                },
            ]),
        },
        &Labels {
            value: LabelsValue(BTreeMap::from([
                ("tier".to_owned(), "gold".to_owned()),
                ("team".to_owned(), "core".to_owned()),
            ])),
        },
    ]);
}
