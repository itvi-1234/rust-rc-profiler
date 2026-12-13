//! A tree whose nodes hold more nodes of the same type.

use rc_conformance_recursive_reference::{
    InterfaceNode, NodeChildren, NodeNode, Root, RootChildren, tree,
};

pub fn declare() {
    tree(&[
        &InterfaceNode {},
        &Root {
            name: "root".to_owned(),
            children: Some(RootChildren(vec![
                NodeNode {
                    name: "left".to_owned(),
                    children: Some(NodeChildren(vec![NodeNode {
                        name: "left-leaf".to_owned(),
                        children: None,
                    }])),
                },
                NodeNode {
                    name: "right".to_owned(),
                    children: None,
                },
            ])),
        },
    ]);
}
