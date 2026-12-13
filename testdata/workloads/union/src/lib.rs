//! Two selectors. The target is either a plain string or an object with an id.

use rc_conformance_heterogeneous_union::{
    InterfaceTarget, TargetTarget, TargetValue, TargetValueVariant1, selector,
};

pub fn declare() {
    selector(&[
        &InterfaceTarget {},
        &TargetTarget {
            value: TargetValue::Variant2("primary".to_owned()),
        },
    ]);
    selector(&[
        &InterfaceTarget {},
        &TargetTarget {
            value: TargetValue::Variant1(TargetValueVariant1 {
                id: "replica-2".to_owned(),
            }),
        },
    ]);
}
