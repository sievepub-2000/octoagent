//! Approval policy (§10.5): the approval matrix, session-scoped grants and
//! the pending-approval broker the engine awaits on.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::Risk;

/// User-selected approval strictness (§10.5), the three permission modes of the chat bar
/// (modelled on Claude Code's ask / accept-edits / bypass and Codex's read-only / auto / full
/// access).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ApprovalPolicy {
    /// 逐步确认: every step that changes anything is confirmed; only reading runs on its own.
    EveryStep,
    /// 智能授权 (default): edits and saves in the user's documents run on their own; file
    /// operations, the network, other programs and windows, and anything destructive ask first.
    #[default]
    DangerousOnly,
    /// 完全自主 (`agent.approval_policy = "full_access"`): nothing is asked; every step goes to
    /// the operation log. The protections inside the tools still apply.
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
/// confirmed every time unless the policy is full access.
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
        (Risk::EditDoc | Risk::SaveFile, ApprovalPolicy::DangerousOnly) => true,
        (Risk::EditDoc | Risk::SaveFile, _) => false,
        // System-level: moving and copying files, the network, other programs and windows.
        (Risk::FileSystem | Risk::Network | Risk::External | Risk::Destructive, _) => false,
    };
    if allow { Decision::Allow } else { Decision::Ask }
}

/// The policy the user can switch while a task runs (the chat-bar permission selector): the host
/// sets it, and every tool call of the running task reads it before deciding. Empty until the
/// host first sets it; the task's own [`crate::engine::AgentConfig::policy`] applies meanwhile.
#[derive(Clone, Debug, Default)]
pub struct LivePolicy(std::sync::Arc<Mutex<Option<ApprovalPolicy>>>);

impl LivePolicy {
    /// Switch the policy for the calls still to come.
    pub fn set(&self, p: ApprovalPolicy) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(p);
    }

    /// The policy last set, if any.
    pub fn get(&self) -> Option<ApprovalPolicy> {
        *self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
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
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);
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

    const ALL: [Risk; 7] = [
        Risk::Read,
        Risk::EditDoc,
        Risk::SaveFile,
        Risk::FileSystem,
        Risk::Network,
        Risk::External,
        Risk::Destructive,
    ];

    fn asks(p: ApprovalPolicy) -> Vec<Risk> {
        ALL.into_iter()
            .filter(|r| decide(p, *r, false) == Decision::Ask)
            .collect()
    }

    #[test]
    fn every_step_asks_before_anything_but_reading() {
        assert_eq!(asks(ApprovalPolicy::EveryStep), &ALL[1..]);
    }

    #[test]
    fn smart_approval_asks_only_before_system_level_steps() {
        assert_eq!(
            asks(ApprovalPolicy::DangerousOnly),
            [Risk::FileSystem, Risk::Network, Risk::External, Risk::Destructive]
        );
    }

    #[test]
    fn full_access_asks_nothing() {
        assert!(asks(ApprovalPolicy::FullAccess).is_empty());
        for risk in ALL {
            assert_eq!(
                decide(ApprovalPolicy::FullAccess, risk, true),
                Decision::Allow,
                "{risk:?}"
            );
        }
    }

    #[test]
    fn the_default_is_smart_approval() {
        assert_eq!(ApprovalPolicy::default(), ApprovalPolicy::DangerousOnly);
    }

    #[test]
    fn destructive_asks_even_when_granted() {
        for p in [ApprovalPolicy::EveryStep, ApprovalPolicy::DangerousOnly] {
            assert_eq!(decide(p, Risk::Destructive, true), Decision::Ask, "policy {p:?}");
        }
    }

    // --- granted behaviour -----------------------------------------------

    #[test]
    fn granted_allows_non_destructive_under_every_policy() {
        for p in [ApprovalPolicy::EveryStep, ApprovalPolicy::DangerousOnly] {
            for r in &ALL[..6] {
                assert_eq!(decide(p, *r, true), Decision::Allow, "policy {p:?} risk {r:?}");
            }
        }
    }

    #[test]
    fn live_policy_is_empty_until_set_and_shared_by_clones() {
        let live = LivePolicy::default();
        assert_eq!(live.get(), None);
        let other = live.clone();
        other.set(ApprovalPolicy::FullAccess);
        assert_eq!(live.get(), Some(ApprovalPolicy::FullAccess));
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
