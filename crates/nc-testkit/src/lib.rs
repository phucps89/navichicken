//! Test doubles and fixtures shared by Navichicken crates.

#[cfg(feature = "integration")]
pub mod containers;
mod fake_driver;

pub use fake_driver::{FakeDriver, TxEvent};
