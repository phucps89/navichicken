//! Test doubles and fixtures shared by Navichicken crates.

#[cfg(feature = "integration")]
pub mod containers;
mod fake_docs;
mod fake_driver;
mod fake_kv;

pub use fake_docs::FakeDocs;
pub use fake_driver::{FAKE_ALGORITHM, FAKE_LOCK_TIMEOUT, FakeDriver, TxEvent};
pub use fake_kv::FakeKv;
