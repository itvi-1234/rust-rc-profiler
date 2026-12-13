//! Jobs that sort work items and call a service.

pub mod calls;
mod items;

pub fn declare() {
    calls::declare();
    items::declare();
    shared::declare_target();
}

#[cfg(test)]
mod tests {
    use rc_conformance_collections_and_maps::{Items, Tags, TagsValue, collection};

    #[test]
    fn declares_a_tag() {
        let tag = format!("tag-{}", 1 + 1);
        collection(&[
            &Items {},
            &Tags {
                value: TagsValue(vec![tag]),
            },
        ]);
    }
}
