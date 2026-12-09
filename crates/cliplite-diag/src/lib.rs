//! Shared, platform-independent diagnostics code used by the desktop app and
//! the diagnostics server. Must never depend on the `windows` crate.
//!
//! # Rules for callers
//! - `manifest.json` must be redacted with [`redact_leaks_json`], never with the plain-text
//!   [`redact_leaks`]: free text cannot tell a driver version (`27.20.100.9`) from an IPv4
//!   address. Plain-text logs go through [`Scrubber::scrub`] / [`redact_leaks`].
//! - Schema evolution: later `schema_version` 1 fields must be optional with
//!   `#[serde(default)]`, so older clients and newer servers keep interoperating.

pub mod api;
pub mod fingerprint;
pub mod leak;
pub mod schema;
pub mod scrub;
pub mod timing;

pub use api::*;
pub use fingerprint::*;
pub use leak::*;
pub use schema::*;
pub use scrub::*;
pub use timing::*;
