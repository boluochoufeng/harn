//! Pluggable registry of [`AgentDriver`] implementations hosted by `harnd`.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use harn_agent::AgentDriver;
use harn_agent::acp::{AcpAgent, AcpDriver};
use harn_agent::codex::CodexDriver;
use harn_protocol::DriverKind;

/// Registry mapping each supported [`DriverKind`] to its live [`AgentDriver`] backend.
///
/// Production daemons use [`DriverRegistry::default_live`], while integration tests may construct
/// [`DriverRegistry::empty`] and register fake/mock drivers with [`DriverRegistry::with_driver`].
#[derive(Clone, Default)]
pub struct DriverRegistry {
    drivers: BTreeMap<DriverKind, Arc<dyn AgentDriver>>,
}

impl fmt::Debug for DriverRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kinds: Vec<DriverKind> = self.drivers.keys().copied().collect();
        f.debug_struct("DriverRegistry")
            .field("drivers", &kinds)
            .finish()
    }
}

impl DriverRegistry {
    /// Creates an empty [`DriverRegistry`] with no drivers registered.
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Registers a live driver for each supported agent.
    #[must_use]
    pub fn default_live() -> Self {
        Self::empty()
            .with_driver(Arc::new(CodexDriver::new()))
            .with_driver(Arc::new(AcpDriver::new(AcpAgent::Agy)))
            .with_driver(Arc::new(AcpDriver::new(AcpAgent::Qwen)))
            .with_driver(Arc::new(AcpDriver::new(AcpAgent::Cursor)))
    }

    /// Registers `driver` under `driver.kind()`, replacing any existing entry for that kind.
    #[must_use]
    pub fn with_driver(mut self, driver: Arc<dyn AgentDriver>) -> Self {
        self.register(driver);
        self
    }

    /// Registers or replaces `driver` for `driver.kind()`.
    pub fn register(&mut self, driver: Arc<dyn AgentDriver>) {
        self.drivers.insert(driver.kind(), driver);
    }

    /// Looks up the registered driver for `kind`, if available.
    #[must_use]
    pub fn get(&self, kind: DriverKind) -> Option<Arc<dyn AgentDriver>> {
        self.drivers.get(&kind).map(Arc::clone)
    }
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<DriverRegistry>();
};
