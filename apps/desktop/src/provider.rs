//! Coalesces account and model probes and rejects superseded replies.

use harn_protocol::{ProbeFreshness, ProviderInstanceHealth, ProviderInstanceId};
use std::collections::HashMap;

/// Identifies an account or a model-specific probe within one catalog projection.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ProbeKey {
    /// Separates results across account edits.
    pub(crate) revision: u64,
    /// Identifies the configured account.
    pub(crate) provider: ProviderInstanceId,
    /// Narrows capability discovery to a single model.
    pub(crate) model: Option<String>,
}

impl ProbeKey {
    /// Targets the current account revision without narrowing discovery to a model.
    pub(crate) fn account(instance: &harn_protocol::ProviderInstance) -> Self {
        Self {
            provider: instance.id.clone(),
            revision: instance.revision,
            model: None,
        }
    }
}

/// Identifies a probe within a session and projection owned by the caller.
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq)]
pub(crate) struct ProbeGeneration(u64);

/// Tracks a single key without imposing another freshness timeout.
#[derive(Debug, Default)]
pub(crate) enum ProbeState {
    /// Has no observation in this projection.
    #[default]
    Unknown,
    /// Awaits a reply for the specified generation.
    Loading(ProbeGeneration),
    /// Retains the probed health including unavailable drivers.
    Ready(Box<ProviderInstanceHealth>),
    /// Preserves the failure for explicit retry.
    Failed(String),
}

/// Scopes all responses to their key and request generation.
#[derive(Default)]
pub(crate) struct Probes {
    generation: ProbeGeneration,
    states: HashMap<ProbeKey, ProbeState>,
}

impl Probes {
    /// Reads the current state without starting I/O.
    pub(crate) fn state(&self, key: &ProbeKey) -> &ProbeState {
        self.states.get(key).unwrap_or(&ProbeState::Unknown)
    }

    /// Issues one ticket per concurrent key and permits an explicit refresh.
    pub(crate) fn begin(
        &mut self,
        key: ProbeKey,
        freshness: ProbeFreshness,
    ) -> Option<ProbeGeneration> {
        if matches!(self.state(&key), ProbeState::Loading(_))
            && freshness != ProbeFreshness::ForceRefresh
        {
            return None;
        }
        if freshness == ProbeFreshness::ForceRefresh && key.model.is_none() {
            self.states.retain(|k, _| k.provider != key.provider);
        }
        self.generation.0 += 1;
        self.states
            .insert(key, ProbeState::Loading(self.generation));
        Some(self.generation)
    }

    /// Retires account and model probes when an account changes or disappears.
    pub(crate) fn prune_stale_providers(&mut self, catalog: &crate::catalog::CatalogState) {
        self.states.retain(|key, _| {
            catalog
                .provider(&key.provider)
                .is_some_and(|p| p.revision == key.revision)
        });
    }

    /// Accepts a reply only for the current generation and account.
    pub(crate) fn finish(
        &mut self,
        key: &ProbeKey,
        generation: ProbeGeneration,
        result: Result<ProviderInstanceHealth, String>,
    ) -> bool {
        if !matches!(self.state(key),ProbeState::Loading(g) if *g==generation) {
            return false;
        }
        let state = match result {
            Ok(health) if health.instance_id == key.provider => ProbeState::Ready(Box::new(health)),
            Ok(_) => ProbeState::Failed("Provider mismatch".into()),
            Err(error) => ProbeState::Failed(error),
        };
        self.states.insert(key.clone(), state);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn model_results_remain_scoped_to_the_requested_account_and_model() {
        let mut probes = Probes::default();
        let key = ProbeKey {
            revision: 1,
            provider: "provider".parse().unwrap(),
            model: Some("model".into()),
        };
        let generation = probes
            .begin(key.clone(), ProbeFreshness::CachedOrProbe)
            .unwrap();
        let health = ProviderInstanceHealth {
            instance_id: key.provider.clone(),

            health: harn_protocol::ProviderHealthStatus::Unavailable {
                error: harn_protocol::RpcErrorObject::internal_error("missing driver"),
            },
        };
        assert!(probes.finish(&key, generation, Ok(health.clone())));
        assert!(matches!(probes.state(&key),ProbeState::Ready(observed) if **observed==health));
        assert!(matches!(
            probes.state(&ProbeKey { model: None, ..key }),
            ProbeState::Unknown
        ));
    }

    #[test]
    fn coalesces_per_key_and_rejects_late_replies_after_reset() {
        let key = ProbeKey {
            revision: 1,
            provider: "provider".parse().unwrap(),
            model: None,
        };
        let mut probes = Probes::default();
        let old = probes
            .begin(key.clone(), ProbeFreshness::CachedOrProbe)
            .unwrap();
        assert!(
            probes
                .begin(key.clone(), ProbeFreshness::CachedOrProbe)
                .is_none()
        );
        probes.prune_stale_providers(&Default::default());
        let next = probes
            .begin(key.clone(), ProbeFreshness::ForceRefresh)
            .unwrap();
        assert!(!probes.finish(&key, old, Err("old".into())));
        assert!(probes.finish(&key, next, Err("offline".into())));
        assert!(matches!(probes.state(&key),ProbeState::Failed(reason) if reason=="offline"));
    }
}
