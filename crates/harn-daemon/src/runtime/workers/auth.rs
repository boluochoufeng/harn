//! Binds one-shot bridge credentials to the lifetime of a parent session.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, Read as _};
use std::sync::{Arc, Mutex};

use harn_protocol::ThreadId;

/// Supplies 256 bits of entropy for the one-shot Unix handshake.
const TOKEN_BYTES: usize = 32;

/// Identifies the sole parent and session authorized on a bridge connection.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct BridgeIdentity {
    /// Limits requests to the initiating conversation.
    pub(in crate::runtime) parent_thread_id: ThreadId,
    /// Distinguishes replacement sessions on the same thread.
    pub(in crate::runtime) session_generation: u64,
}

enum Phase {
    PendingStartup,
    Active,
}

struct Generation {
    phase: Phase,
    token: Option<String>,
}

/// Serializes redemption with activation and revocation.
#[derive(Default)]
pub(in crate::runtime) struct WorkerBridgeAuth {
    generations: Mutex<HashMap<BridgeIdentity, Generation>>,
}

/// Transfers revocation responsibility from the startup future to the installed slot.
pub(in crate::runtime) struct BridgeLease {
    auth: Arc<WorkerBridgeAuth>,
    identity: BridgeIdentity,
}

impl Drop for BridgeLease {
    fn drop(&mut self) {
        self.auth.revoke_generation(
            &self.identity.parent_thread_id,
            self.identity.session_generation,
        );
    }
}

impl WorkerBridgeAuth {
    fn generations(&self) -> std::sync::MutexGuard<'_, HashMap<BridgeIdentity, Generation>> {
        self.generations.lock().expect("bridge auth lock poisoned")
    }

    /// Registers a launch before the driver can initiate the handshake.
    fn reserve_for_launch(
        &self,
        parent_thread_id: ThreadId,
        generation: u64,
    ) -> io::Result<String> {
        let mut bytes = [0; TOKEN_BYTES];
        File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        let mut token = String::with_capacity(TOKEN_BYTES * 2);
        for byte in bytes {
            write!(token, "{byte:02x}").expect("String writes are infallible");
        }
        self.generations().insert(
            BridgeIdentity {
                parent_thread_id,
                session_generation: generation,
            },
            Generation {
                phase: Phase::PendingStartup,
                token: Some(token.clone()),
            },
        );
        Ok(token)
    }

    /// Couples the reservation to a guard so dropping a stalled launch revokes it.
    pub(in crate::runtime) fn reserve(
        self: &Arc<Self>,
        identity: BridgeIdentity,
    ) -> io::Result<(String, BridgeLease)> {
        let token = self.reserve_for_launch(
            identity.parent_thread_id.clone(),
            identity.session_generation,
        )?;
        Ok((
            token,
            BridgeLease {
                auth: Arc::clone(self),
                identity,
            },
        ))
    }

    /// Consumes the credential once, including during driver startup.
    pub(in crate::runtime) fn redeem_bootstrap(&self, token: &str) -> Option<BridgeIdentity> {
        let mut generations = self.generations();
        let (identity, generation) = generations
            .iter_mut()
            .find(|(_, g)| g.token.as_deref() == Some(token))?;
        generation.token = None;
        Some(identity.clone())
    }

    /// Enables RPCs without restoring credentials revoked during startup.
    pub(in crate::runtime) fn activate_generation(&self, thread_id: &ThreadId, generation: u64) {
        if let Some(state) = self.generations().get_mut(&BridgeIdentity {
            parent_thread_id: thread_id.clone(),
            session_generation: generation,
        }) {
            state.phase = Phase::Active;
        }
    }

    /// Admits only installed generations still owned by the runtime.
    pub(in crate::runtime) fn is_active(&self, identity: &BridgeIdentity) -> bool {
        self.generations()
            .get(identity)
            .is_some_and(|g| matches!(g.phase, Phase::Active))
    }

    fn revoke_generation(&self, thread_id: &ThreadId, generation: u64) {
        self.generations().remove(&BridgeIdentity {
            parent_thread_id: thread_id.clone(),
            session_generation: generation,
        });
    }

    /// Invalidates all live connections and outstanding tokens for one thread.
    pub(in crate::runtime) fn revoke_thread(&self, thread_id: &ThreadId) {
        self.generations()
            .retain(|id, _| id.parent_thread_id != *thread_id);
    }

    /// Disables every credential during shutdown.
    pub(in crate::runtime) fn revoke_all(&self) {
        self.generations().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn early_and_lazy_handshakes_are_one_shot() {
        let auth = WorkerBridgeAuth::default();
        let thread = ThreadId::try_new("parent").unwrap();
        let token = auth.reserve_for_launch(thread.clone(), 1).unwrap();
        assert_eq!(token.len(), 64);
        assert!(
            token
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        );
        let early = auth.redeem_bootstrap(&token).unwrap();
        assert!(auth.redeem_bootstrap(&token).is_none());
        assert!(!auth.is_active(&early));
        auth.activate_generation(&thread, 1);
        assert!(auth.is_active(&early));
        let lazy = auth.reserve_for_launch(thread.clone(), 2).unwrap();
        auth.activate_generation(&thread, 2);
        assert!(auth.is_active(&auth.redeem_bootstrap(&lazy).unwrap()));
        assert!(auth.redeem_bootstrap(&lazy).is_none());
    }

    #[test]
    fn dropping_an_uninstalled_launch_invalidates_the_token() {
        let auth = Arc::new(WorkerBridgeAuth::default());
        let identity = BridgeIdentity {
            parent_thread_id: ThreadId::try_new("parent").unwrap(),
            session_generation: 1,
        };
        let (token, lease) = auth.reserve(identity.clone()).unwrap();
        drop(lease);
        auth.activate_generation(&identity.parent_thread_id, identity.session_generation);
        assert!(auth.redeem_bootstrap(&token).is_none());
        assert!(!auth.is_active(&identity));
    }

    #[test]
    fn revocation_clears_connections_and_outstanding_tokens() {
        let auth = WorkerBridgeAuth::default();
        let thread = ThreadId::try_new("parent").unwrap();
        for scope in 0..3 {
            let token = auth.reserve_for_launch(thread.clone(), 1).unwrap();
            let identity = auth.redeem_bootstrap(&token).unwrap();
            auth.activate_generation(&thread, 1);
            let pending = auth.reserve_for_launch(thread.clone(), 2).unwrap();
            match scope {
                0 => {
                    auth.revoke_generation(&thread, 2);
                    assert!(auth.is_active(&identity));
                    auth.revoke_generation(&thread, 1);
                }
                1 => auth.revoke_thread(&thread),
                _ => auth.revoke_all(),
            }
            auth.activate_generation(&thread, 2);
            assert!(!auth.is_active(&identity));
            assert!(auth.redeem_bootstrap(&pending).is_none());
        }
    }
}
