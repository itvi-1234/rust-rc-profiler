//! Reads Runtime Conditions declarations from a Rust project and writes a
//! RuntimeConditionsProfile.
//!
//! The profiler finds generated binding crates through `cargo metadata`,
//! checks that each one is complete and unchanged, reads the project's source
//! with `syn` without building or running it, and turns every call to a
//! generated declaration function into a Condition.

pub mod binding;
pub mod canonical;
pub mod cargo;
pub mod catalog;
pub mod cli;
pub mod discovery;
pub mod error;
pub mod extractor;
pub mod profile;
pub mod read;
pub mod resolver;
pub mod schema;
pub mod semantic;
pub mod source;
pub mod validator;
pub mod values;
pub mod writer;
pub mod yaml;
