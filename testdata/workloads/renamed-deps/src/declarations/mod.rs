//! What the service needs from the platform.

mod backend;
mod storage;

pub fn declare() {
    storage::declare();
    backend::declare();
}
