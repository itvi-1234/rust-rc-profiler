use rc_conformance_collections_and_maps::{Entries, EntriesItem, EntriesValue, Items, collection};

#[test]
fn declares_any_entry() {
    for value in 1..3 {
        collection(&[
            &Items {},
            &Entries {
                value: EntriesValue(vec![EntriesItem {
                    key: "any".to_owned(),
                    value,
                }]),
            },
        ]);
    }
}
