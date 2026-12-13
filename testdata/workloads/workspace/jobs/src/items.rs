use rc_conformance_collections_and_maps::*;
use shared::names;

const PRIMARY: i64 = 1;

pub fn declare() {
    collection(&[
        &Items {},
        &Tags {
            value: TagsValue(vec![names::FIRST.to_owned(), names::SECOND.to_string()]),
        },
        &Entries {
            value: EntriesValue(vec![EntriesItem {
                key: names::FIRST.to_owned(),
                value: PRIMARY,
            }]),
        },
    ]);
}
