//! Names and a target shared by the jobs.

use rc_conformance_heterogeneous_union::{InterfaceTarget, TargetTarget, TargetValue, selector};

pub mod names {
    pub const FIRST: &str = "first";
    pub static SECOND: &str = "second";
}

pub fn declare_target() {
    selector(&[
        &InterfaceTarget {},
        &TargetTarget {
            value: TargetValue::Variant2(names::FIRST.to_owned()),
        },
    ]);
}
