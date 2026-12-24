//! Multi-account credential isolation, quota tracking, and cross-driver token/cost ledger for Harn.
//!
//! Decoupled from agent wire protocols so any [`harn_protocol::DriverKind`] can share isolated
//! account homes, sparse-merged [`harn_protocol::QuotaSnapshot`] state, and deduplicated token
//! usage accounting.

mod error;
mod isolation;
mod pricing;
mod quota;
mod usage;

pub use error::LedgerError;
pub use isolation::{ACCOUNTS_DIR_NAME, AccountHomes};
pub use pricing::{ModelPricing, PricingTable};
pub use quota::{PersistedQuotaState, QuotaDisplayState, QuotaTracker, TrackedQuota};
pub use usage::{AccountUsageSummary, ThreadUsageSummary, UsageLedger, UsageTotals};
