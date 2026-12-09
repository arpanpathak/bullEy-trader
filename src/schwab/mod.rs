//! Charles Schwab Trader API v1, Market Data API v1, and OAuth 2.0 client.
//!
//! Uses `reqwest` with `rustls-tls` exclusively so binaries cross-compile cleanly
//! to Linux `aarch64` edge hardware without system OpenSSL dependencies.

pub mod auth;
pub mod client;
pub mod types;

pub use auth::{SchwabAuth, SchwabCredentials, TokenBundle};
pub use client::{PriceHistoryParams, SchwabClient};
pub use types::*;
