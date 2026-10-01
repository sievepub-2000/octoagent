//! Approval policy (§10.5): the approval matrix, session-scoped grants and
//! the pending-approval broker the engine awaits on.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::Risk;

/// User-selected approval strictness (§10.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalPolicy {
    /// Confirm every mutating step.
    EveryStep,
    /// Confirm only dangerous operations (default).
    DangerousOnly,
    /// Fully automatic except `FileSystem` / `Destructive` / first-time network.
    FullAuto,
    /// Nothing is asked (`agent.approval_policy = "full_access"`); every step goes to the
    /// operation log. The protections inside the tools still apply.
    FullAccess,
}

/// Outcome of the approval matrix for one call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Ask,
}

/// Approval matrix (§10.5).
///
/// `granted` means the user already chose "allow for session" for this
/// (risk, scope) pair; it allows everything except `Destructive`, which is
/// *always* confirmed regardless of policy or grants.
pub fn decide(policy: ApprovalPolicy, risk: Risk, granted: bool) -> Decision {
    if policy == ApprovalPolicy::FullAccess {
        return Decision::Allow;
    }
    if risk == Risk::Destructive {
        return Decision::Ask;
    }
    if granted {
        return Decision::Allow;
    }
    let allow = match (risk, policy) {
        (Risk::Read, _) => true,
        (Risk::EditDoc, ApprovalPolicy::EveryStep) => false,
        (Risk::EditDoc, ApprovalPolicy::DangerousOnly | ApprovalPolicy::FullAuto | ApprovalPolicy::FullAccess) => true,
        (Risk::SaveFile, ApprovalPolicy::EveryStep | ApprovalPolicy::DangerousOnly) => false,
        (Risk::SaveFile, ApprovalPolicy::FullAuto | ApprovalPolicy::FullAccess) => true,
        (Risk::FileSystem, _) => false,
        (Risk::Network, _) | (Risk::External, _) => false,
        (Risk::Destructive, _) => false,
    };
    if allow { Decision::Allow } else { Decision::Ask }
}

/// Session-scoped "allow for this risk + scope" grants (§10.5: the
/// "本会话都允许此类操作" checkbox; dies with the session).
#[derive(Default)]
pub struct SessionGrants {
    inner: Mutex<HashSet<(Risk, String)>>,
}

impl SessionGrants {
    /// Empty grant set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Grant a risk class for a scope (typically the document path).
    pub fn grant(&self, risk: Risk, scope: &str) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert((risk, scope.to_string()));
    }

    /// True when this exact (risk, scope) pair was granted before.
    pub fn is_granted(&self, risk: Risk, scope: &str) -> bool {
        self.inner
            .lock()
            .map(|g| g.contains(&(risk, scope.to_string())))
            .unwrap_or(false)
    }

    /// Drop all grants (session close).
    pub fn clear(&self) {
        // A poisoned lock still has to be emptied: leaving the grants behind would let the next
        // session act without asking.
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

/// Pending approval requests. The engine registers one (`request`) and awaits
/// the receiver; the UI resolves it by id when the user clicks.
#[derive(Default)]
pub struct ApprovalBroker {
    inner: Mutex<HashMap<u64, tokio::sync::oneshot::Sender<oa_core::bus::ApprovalDecision>>>,
    next: AtomicU64,
}

impl ApprovalBroker {
    /// Empty broker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a pending request; returns its id and the receiver the
    /// engine awaits on.
    pub fn request(
        &self,
    ) -> (
        u64,
        tokio::sync::oneshot::Receiver<oa_core::bus::ApprovalDecision>,
    ) {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tx);
        (id, rx)
    }

    /// Resolve a pending request; false when the id is unknown (already
    /// resolved or cancelled).
    pub fn resolve(&self, id: u64, d: oa_core::bus::ApprovalDecision) -> bool {
        let tx = self.inner.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        match tx {
            Some(tx) => tx.send(d).is_ok(),
            None => false,
        }
    }

    /// Drop all pending requests; each waiting receiver gets `Err` and the
    /// engine treats that as a denial.
    pub fn cancel_all(&self) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oa_core::bus::ApprovalDecision;

    // --- matrix rows -----------------------------------------------------

    #[test]
    fn full_access_asks_nothing() {
        for risk in [
            Risk::Read,
            Risk::EditDoc,
            Risk::SaveFile,
            Risk::FileSystem,
            Risk::Network,
            Risk::External,
            Risk::Destructive,
        ] {
            assert_eq!(decide(ApprovalPolicy::FullAccess, risk, false), Decision::Allow, "{risk:?}");
        }
        // Every other policy still asks before anything destructive.
        assert_eq!(decide(ApprovalPolicy::FullAuto, Risk::Destructive, true), Decision::Ask);
    }

    #[test]
    fn read_is_always_allowed() {
        for p in [
            ApprovalPolicy::EveryStep,
            ApprovalPolicy::DangerousOnly,
            ApprovalPolicy::FullAuto,
        ] {
            assert_eq!(decide(p, Risk::Read, false), Decision::Allow, "policy {p:?}");
        }
    }

    #[test]
    fn edit_doc_matrix() {
        assert_eq!(
            decide(ApprovalPolicy::EveryStep, Risk::EditDoc, false),
            Decision::Ask
        );
        assert_eq!(
            decide(ApprovalPolicy::DangerousOnly, Risk::EditDoc, false),
            Decision::Allow
        );
        assert_eq!(
            decide(ApprovalPolicy::FullAuto, Risk::EditDoc, false),
            Decision::Allow
        );
    }

    #[test]
    fn save_file_matrix() {
        assert_eq!(
            decide(ApprovalPolicy::EveryStep, Risk::SaveFile, false),
            Decision::Ask
        );
        assert_eq!(
            decide(ApprovalPolicy::DangerousOnly, Risk::SaveFile, false),
            Decision::Ask
        );
        assert_eq!(
            decide(ApprovalPolicy::FullAuto, Risk::SaveFile, false),
            Decision::Allow
        );
    }

    #[test]
    fn file_system_always_asks() {
        for p in [
            ApprovalPolicy::EveryStep,
            ApprovalPolicy::DangerousOnly,
            ApprovalPolicy::FullAuto,
        ] {
            assert_eq!(decide(p, Risk::FileSystem, false), Decision::Ask, "policy {p:?}");
        }
    }

    #[test]
    fn network_external_always_asks_without_grant() {
        for p in [
            ApprovalPolicy::EveryStep,
            ApprovalPolicy::DangerousOnly,
            ApprovalPolicy::FullAuto,
        ] {
            assert_eq!(decide(p, Risk::Network, false), Decision::Ask, "policy {p:?}");
            assert_eq!(decide(p, Risk::External, false), Decision::Ask, "policy {p:?}");
        }
    }

    #[test]
    fn destructive_always_asks() {
        for p in [
            ApprovalPolicy::EveryStep,
            ApprovalPolicy::DangerousOnly,
            ApprovalPolicy::FullAuto,
        ] {
            assert_eq!(decide(p, Risk::Destructive, false), Decision::Ask, "policy {p:?}");
            assert_eq!(
                decide(p, Risk::Destructive, true),
                Decision::Ask,
                "policy {p:?} granted"
            );
        }
    }

    // --- granted behaviour -----------------------------------------------

    #[test]
    fn granted_allows_non_destructive_under_every_policy() {
        let risks = [
            Risk::Read,
            Risk::EditDoc,
            Risk::SaveFile,
            Risk::FileSystem,
            Risk::Network,
            Risk::External,
        ];
        for p in [
            ApprovalPolicy::EveryStep,
            ApprovalPolicy::DangerousOnly,
            ApprovalPolicy::FullAuto,
        ] {
            for r in risks {
                assert_eq!(decide(p, r, true), Decision::Allow, "policy {p:?} risk {r:?}");
            }
        }
    }

    // --- session grants --------------------------------------------------

    #[test]
    fn session_grants_scoped_by_risk_and_scope() {
        let g = SessionGrants::new();
        assert!(!g.is_granted(Risk::EditDoc, "doc1"));
        g.grant(Risk::EditDoc, "doc1");
        assert!(g.is_granted(Risk::EditDoc, "doc1"));
        assert!(!g.is_granted(Risk::EditDoc, "doc2"));
        assert!(!g.is_granted(Risk::SaveFile, "doc1"));
        g.clear();
        assert!(!g.is_granted(Risk::EditDoc, "doc1"));
    }

    // --- broker ----------------------------------------------------------

    #[tokio::test]
    async fn broker_request_resolve() {
        let b = ApprovalBroker::new();
        let (id, rx) = b.request();
        assert!(b.resolve(id, ApprovalDecision::AllowOnce));
        assert_eq!(rx.await.expect("resolved"), ApprovalDecision::AllowOnce);
    }

    #[tokio::test]
    async fn broker_unknown_id() {
        let b = ApprovalBroker::new();
        assert!(!b.resolve(999, ApprovalDecision::AllowOnce));
    }

    #[tokio::test]
    async fn broker_resolve_once_only() {
        let b = ApprovalBroker::new();
        let (id, _rx) = b.request();
        assert!(b.resolve(id, ApprovalDecision::AllowForSession));
        assert!(!b.resolve(id, ApprovalDecision::Deny));
    }

    #[tokio::test]
    async fn broker_cancel_all_denies_waiters() {
        let b = ApprovalBroker::new();
        let (_id1, rx1) = b.request();
        let (_id2, rx2) = b.request();
        b.cancel_all();
        assert!(rx1.await.is_err());
        assert!(rx2.await.is_err());
    }

    #[tokio::test]
    async fn broker_ids_are_unique() {
        let b = ApprovalBroker::new();
        let (id1, _rx1) = b.request();
        let (id2, _rx2) = b.request();
        assert_ne!(id1, id2);
    }
}
