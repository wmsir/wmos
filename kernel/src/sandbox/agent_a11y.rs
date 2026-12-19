#![allow(dead_code)]

//! Transparent, User-Consented, Auditable OS-Level Agentic Accessibility Protocol.
//!
//! Enforces three non-negotiable invariants on every automated UI interaction:
//! 1. **Authentic Automated Provenance**: [`IS_AUTOMATED_INVARIANT`] is always `true`.
//!    Every [`AgentUiEvent`] and [`AgentA11yAuditEntry`] records `is_automated = true`;
//!    any forged envelope claiming `is_automated = false` is rejected at the boundary.
//! 2. **Explicit TCC User Consent**: Every node query and UI action requires a valid,
//!    unrevoked, unexpired [`ConsentGrant`] scoped to the exact agent ID, target app,
//!    and action bitmask. Missing, revoked, mismatched, or expired tokens fail closed
//!    with `Err("TCC_CONSENT_DENIED")`.
//! 3. **Pre-Action Checkpoints & Hash-Chained Audit**: Before every state-mutating UI
//!    action, a SHA-256 integrity-verified [`PreActionSnapshot`] covering both the
//!    [`A11yTree`] and workspace file map is captured for instant 1-call rollback, and
//!    every allow/deny/rollback event is appended to a tamper-evident SHA-256 hash chain.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::auth::keychain;
use crate::crypto::sha256;
use crate::gfx::a11y::{A11yNode, A11yRole, A11yTree};
use crate::serial_println;

/// Non-negotiable invariant: every agent-driven UI event reports authentic automated origin.
pub const IS_AUTOMATED_INVARIANT: bool = true;

/// System TCC capability name checked when `require_system_tcc` is enabled.
pub const AGENT_A11Y_TCC_CAP: &str = "a11y_agent";

/// Genesis `prev_hash` for sequence 1 in the accessibility agent audit chain.
pub const GENESIS_A11Y_AUDIT_HASH: [u8; 32] = [0u8; 32];

/// Scope bit allowing semantic accessibility tree inspection.
pub const A11Y_ACT_QUERY: u32 = 1 << 0;
/// Scope bit allowing keyboard focus changes.
pub const A11Y_ACT_FOCUS: u32 = 1 << 1;
/// Scope bit allowing button/toggle/menu/list activations.
pub const A11Y_ACT_CLICK: u32 = 1 << 2;
/// Scope bit allowing appending sanitized text into text fields.
pub const A11Y_ACT_TYPE_TEXT: u32 = 1 << 3;
/// Scope bit allowing replacing a control's semantic value.
pub const A11Y_ACT_SET_VALUE: u32 = 1 << 4;
/// Scope bit allowing integer scroll deltas.
pub const A11Y_ACT_SCROLL: u32 = 1 << 5;
/// Bitmask covering all supported agentic accessibility actions.
pub const A11Y_ACT_ALL: u32 = A11Y_ACT_QUERY
    | A11Y_ACT_FOCUS
    | A11Y_ACT_CLICK
    | A11Y_ACT_TYPE_TEXT
    | A11Y_ACT_SET_VALUE
    | A11Y_ACT_SCROLL;

const MAX_TEXT_INPUT_BYTES: usize = 4096;
const CONSENT_DOMAIN_TAG: &[u8] = b"WMOS-AGENT-A11Y-CONSENT-V1\0";
const SNAPSHOT_DOMAIN_TAG: &[u8] = b"WMOS-AGENT-A11Y-SNAP-V1\0";
const AUDIT_DOMAIN_TAG: &[u8] = b"WMOS-AGENT-A11Y-AUDIT-V1\0";

/// Explicit, user-consented TCC grant authorizing scoped automated accessibility access.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsentGrant {
    pub grant_id: u64,
    pub agent_id: String,
    pub target_app: String,
    pub allowed_actions_mask: u32,
    pub issued_at_tick: u64,
    pub expires_at_tick: u64,
    pub revoked: bool,
    pub token_hash: [u8; 32],
}

/// Filter criteria for querying the [`A11yTree`] under an active consent grant.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct A11yNodeQuery {
    pub role: Option<A11yRole>,
    pub label_contains: Option<String>,
    pub enabled_only: bool,
    pub focusable_only: bool,
}

/// Supported semantic UI operations dispatched through the accessibility protocol.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentUiAction {
    Focus,
    Click,
    TypeText(String),
    SetValue(String),
    Scroll { delta_y: i32 },
}

impl AgentUiAction {
    /// Returns the TCC action scope bit required to execute this action.
    pub const fn scope_bit(&self) -> u32 {
        match self {
            Self::Focus => A11Y_ACT_FOCUS,
            Self::Click => A11Y_ACT_CLICK,
            Self::TypeText(_) => A11Y_ACT_TYPE_TEXT,
            Self::SetValue(_) => A11Y_ACT_SET_VALUE,
            Self::Scroll { .. } => A11Y_ACT_SCROLL,
        }
    }

    /// Returns the canonical audit label for this action.
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Focus => "focus",
            Self::Click => "click",
            Self::TypeText(_) => "type_text",
            Self::SetValue(_) => "set_value",
            Self::Scroll { .. } => "scroll",
        }
    }

    /// Returns `true` for actions that mutate UI or application state.
    pub const fn is_mutating(&self) -> bool {
        true
    }
}

/// Authentic automated UI action envelope delivered to target apps and audit logs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentUiEvent {
    pub event_id: u64,
    pub agent_id: String,
    pub target_app: String,
    pub node_id: u32,
    pub action: AgentUiAction,
    /// Always `true` ([`IS_AUTOMATED_INVARIANT`]). Forged `false` envelopes are rejected.
    pub is_automated: bool,
    pub consent_token_hash: [u8; 32],
    pub pre_action_snapshot_id: u64,
    pub timestamp_tick: u64,
}

impl AgentUiEvent {
    /// Constructs an event envelope pinned to [`IS_AUTOMATED_INVARIANT`].
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        event_id: u64,
        agent_id: &str,
        target_app: &str,
        node_id: u32,
        action: AgentUiAction,
        consent_token_hash: [u8; 32],
        pre_action_snapshot_id: u64,
        timestamp_tick: u64,
    ) -> Self {
        Self {
            event_id,
            agent_id: String::from(agent_id),
            target_app: String::from(target_app),
            node_id,
            action,
            is_automated: IS_AUTOMATED_INVARIANT,
            consent_token_hash,
            pre_action_snapshot_id,
            timestamp_tick,
        }
    }
}

/// Result returned after a consented automated UI action executes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentUiOutcome {
    pub event: AgentUiEvent,
    pub announcement: String,
    pub previous_value: String,
    pub new_value: String,
    pub pre_action_snapshot_id: u64,
}

/// SHA-256 verified pre-action snapshot covering both UI tree nodes and workspace files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreActionSnapshot {
    pub id: u64,
    pub tree_nodes: Vec<A11yNode>,
    pub files: Vec<(String, Vec<u8>)>,
    pub reason: String,
    pub state_hash: [u8; 32],
}

/// Single link in the tamper-evident SHA-256 audit hash chain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentA11yAuditEntry {
    pub seq: u64,
    pub timestamp_tick: u64,
    pub agent_id: String,
    pub target_app: String,
    pub node_id: u32,
    pub action_name: String,
    pub is_automated: bool,
    pub consent_token_hash: [u8; 32],
    pub pre_action_snapshot_id: u64,
    pub allowed: bool,
    pub outcome: String,
    pub prev_hash: [u8; 32],
    pub entry_hash: [u8; 32],
}

#[inline]
fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

#[inline]
const fn role_tag(role: A11yRole) -> u8 {
    match role {
        A11yRole::Window => 1,
        A11yRole::Button => 2,
        A11yRole::TextField => 3,
        A11yRole::Menu => 4,
        A11yRole::ListItem => 5,
        A11yRole::Slider => 6,
        A11yRole::Toggle => 7,
        A11yRole::Heading => 8,
    }
}

fn push_len_bytes(buf: &mut Vec<u8>, data: &[u8]) {
    buf.extend_from_slice(&(data.len() as u64).to_le_bytes());
    buf.extend_from_slice(data);
}

fn has_disallowed_control_bytes(s: &str) -> bool {
    s.len() > MAX_TEXT_INPUT_BYTES
        || s.bytes()
            .any(|b| b == 0 || (b < 0x20 && b != b'\t' && b != b'\n' && b != b'\r'))
}

fn truncate_str(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Computes the canonical SHA-256 hash identifying a TCC user consent token.
pub fn compute_consent_token_hash(
    grant_id: u64,
    agent_id: &str,
    target_app: &str,
    allowed_actions_mask: u32,
    issued_at_tick: u64,
    expires_at_tick: u64,
    token_secret: &[u8],
) -> [u8; 32] {
    let mut preimage = Vec::new();
    preimage.extend_from_slice(CONSENT_DOMAIN_TAG);
    preimage.extend_from_slice(&grant_id.to_le_bytes());
    push_len_bytes(&mut preimage, agent_id.as_bytes());
    push_len_bytes(&mut preimage, target_app.as_bytes());
    preimage.extend_from_slice(&allowed_actions_mask.to_le_bytes());
    preimage.extend_from_slice(&issued_at_tick.to_le_bytes());
    preimage.extend_from_slice(&expires_at_tick.to_le_bytes());
    push_len_bytes(&mut preimage, token_secret);
    sha256::digest(&preimage)
}

/// Computes the canonical SHA-256 digest of a [`PreActionSnapshot`].
pub fn compute_snapshot_hash(
    id: u64,
    reason: &str,
    tree_nodes: &[A11yNode],
    files: &[(String, Vec<u8>)],
) -> [u8; 32] {
    let mut preimage = Vec::new();
    preimage.extend_from_slice(SNAPSHOT_DOMAIN_TAG);
    preimage.extend_from_slice(&id.to_le_bytes());
    push_len_bytes(&mut preimage, reason.as_bytes());
    preimage.extend_from_slice(&(tree_nodes.len() as u64).to_le_bytes());
    for node in tree_nodes {
        preimage.extend_from_slice(&node.id.to_le_bytes());
        preimage.push(role_tag(node.role));
        push_len_bytes(&mut preimage, node.label.as_bytes());
        push_len_bytes(&mut preimage, node.value.as_bytes());
        preimage.extend_from_slice(&node.x.to_le_bytes());
        preimage.extend_from_slice(&node.y.to_le_bytes());
        preimage.extend_from_slice(&node.w.to_le_bytes());
        preimage.extend_from_slice(&node.h.to_le_bytes());
        preimage.push(if node.focused { 1 } else { 0 });
        preimage.push(if node.enabled { 1 } else { 0 });
    }
    preimage.extend_from_slice(&(files.len() as u64).to_le_bytes());
    for (path, bytes) in files {
        push_len_bytes(&mut preimage, path.as_bytes());
        push_len_bytes(&mut preimage, bytes);
    }
    sha256::digest(&preimage)
}

/// Verifies the SHA-256 state hash of `snapshot`.
pub fn verify_snapshot_integrity(snapshot: &PreActionSnapshot) -> bool {
    let expected = compute_snapshot_hash(
        snapshot.id,
        &snapshot.reason,
        &snapshot.tree_nodes,
        &snapshot.files,
    );
    ct_eq_32(&expected, &snapshot.state_hash)
}

/// Computes the canonical SHA-256 digest of an [`AgentA11yAuditEntry`].
#[allow(clippy::too_many_arguments)]
pub fn compute_a11y_audit_hash(
    seq: u64,
    timestamp_tick: u64,
    agent_id: &str,
    target_app: &str,
    node_id: u32,
    action_name: &str,
    is_automated: bool,
    consent_token_hash: &[u8; 32],
    pre_action_snapshot_id: u64,
    allowed: bool,
    outcome: &str,
    prev_hash: &[u8; 32],
) -> [u8; 32] {
    let mut preimage = Vec::new();
    preimage.extend_from_slice(AUDIT_DOMAIN_TAG);
    preimage.extend_from_slice(prev_hash);
    preimage.extend_from_slice(&seq.to_le_bytes());
    preimage.extend_from_slice(&timestamp_tick.to_le_bytes());
    push_len_bytes(&mut preimage, agent_id.as_bytes());
    push_len_bytes(&mut preimage, target_app.as_bytes());
    preimage.extend_from_slice(&node_id.to_le_bytes());
    push_len_bytes(&mut preimage, action_name.as_bytes());
    preimage.push(if is_automated { 1 } else { 0 });
    preimage.extend_from_slice(consent_token_hash);
    preimage.extend_from_slice(&pre_action_snapshot_id.to_le_bytes());
    preimage.push(if allowed { 1 } else { 0 });
    push_len_bytes(&mut preimage, outcome.as_bytes());
    sha256::digest(&preimage)
}

/// Verifies sequence monotonicity, authentic automated provenance, hash-link continuity,
/// and SHA-256 digest integrity across `entries`.
pub fn verify_a11y_audit_slice(entries: &[AgentA11yAuditEntry]) -> bool {
    let mut expected_prev = GENESIS_A11Y_AUDIT_HASH;
    for (idx, entry) in entries.iter().enumerate() {
        if entry.seq != (idx as u64) + 1 {
            return false;
        }
        if entry.is_automated != IS_AUTOMATED_INVARIANT {
            return false;
        }
        if !ct_eq_32(&entry.prev_hash, &expected_prev) {
            return false;
        }
        let expected_hash = compute_a11y_audit_hash(
            entry.seq,
            entry.timestamp_tick,
            &entry.agent_id,
            &entry.target_app,
            entry.node_id,
            &entry.action_name,
            entry.is_automated,
            &entry.consent_token_hash,
            entry.pre_action_snapshot_id,
            entry.allowed,
            &entry.outcome,
            &entry.prev_hash,
        );
        if !ct_eq_32(&entry.entry_hash, &expected_hash) {
            return false;
        }
        expected_prev = entry.entry_hash;
    }
    true
}

/// Checks WMOS's system TCC database (`/disk/tcc.cfg`) for the `a11y_agent` capability.
pub fn check_system_tcc_grant(agent_id: &str) -> bool {
    keychain::tcc_enforce(agent_id, AGENT_A11Y_TCC_CAP)
}

/// Broker coordinating explicit TCC consent grants, semantic UI queries, pre-action
/// SHA-256 snapshots, instant rollback, and hash-chained automated action auditing.
pub struct AgentA11yBroker {
    next_grant_id: u64,
    next_event_id: u64,
    next_snapshot_id: u64,
    require_system_tcc: bool,
    grants: Vec<ConsentGrant>,
    snapshots: BTreeMap<u64, PreActionSnapshot>,
    audit_log: Vec<AgentA11yAuditEntry>,
}

impl Default for AgentA11yBroker {
    fn default() -> Self {
        Self::new()
    }
}

impl AgentA11yBroker {
    /// Creates an empty broker with a fresh genesis audit chain and no active grants.
    pub fn new() -> Self {
        Self {
            next_grant_id: 1,
            next_event_id: 1,
            next_snapshot_id: 1,
            require_system_tcc: false,
            grants: Vec::new(),
            snapshots: BTreeMap::new(),
            audit_log: Vec::new(),
        }
    }

    /// Enables or disables additional enforcement against `/disk/tcc.cfg` (`a11y_agent`).
    pub fn set_require_system_tcc(&mut self, required: bool) {
        self.require_system_tcc = required;
    }

    /// Issues an explicit, time-bounded, scoped user consent grant and logs it to the chain.
    pub fn issue_consent(
        &mut self,
        agent_id: &str,
        target_app: &str,
        allowed_actions_mask: u32,
        issued_at_tick: u64,
        expires_at_tick: u64,
        token_secret: &[u8],
    ) -> Result<ConsentGrant, &'static str> {
        let masked = allowed_actions_mask & A11Y_ACT_ALL;
        if agent_id.is_empty()
            || target_app.is_empty()
            || masked == 0
            || expires_at_tick <= issued_at_tick
            || token_secret.is_empty()
        {
            return Err("INVALID_CONSENT_PARAMETERS");
        }
        let grant_id = self.next_grant_id;
        self.next_grant_id = self.next_grant_id.saturating_add(1);
        let token_hash = compute_consent_token_hash(
            grant_id,
            agent_id,
            target_app,
            masked,
            issued_at_tick,
            expires_at_tick,
            token_secret,
        );
        let grant = ConsentGrant {
            grant_id,
            agent_id: String::from(agent_id),
            target_app: String::from(target_app),
            allowed_actions_mask: masked,
            issued_at_tick,
            expires_at_tick,
            revoked: false,
            token_hash,
        };
        self.grants.push(grant.clone());
        self.append_audit(
            issued_at_tick,
            agent_id,
            target_app,
            0,
            "consent_issue",
            &token_hash,
            0,
            true,
            format!(
                "grant_id={} mask=0x{:02x} exp={}",
                grant_id, masked, expires_at_tick
            ),
        );
        Ok(grant)
    }

    /// Immediately revokes an existing consent grant by ID.
    pub fn revoke_consent(&mut self, grant_id: u64, now_tick: u64) -> bool {
        let Some(pos) = self.grants.iter().position(|g| g.grant_id == grant_id) else {
            return false;
        };
        self.grants[pos].revoked = true;
        let agent_id = self.grants[pos].agent_id.clone();
        let target_app = self.grants[pos].target_app.clone();
        let token_hash = self.grants[pos].token_hash;
        self.append_audit(
            now_tick,
            &agent_id,
            &target_app,
            0,
            "consent_revoke",
            &token_hash,
            0,
            true,
            format!("grant_id={}", grant_id),
        );
        true
    }

    /// Verifies that `token_hash` references an active, unrevoked, unexpired consent grant
    /// covering `agent_id`, `target_app`, and `action_bit`.
    pub fn verify_consent(
        &self,
        token_hash: &[u8; 32],
        agent_id: &str,
        target_app: &str,
        action_bit: u32,
        now_tick: u64,
    ) -> Result<u64, &'static str> {
        if self.require_system_tcc && !check_system_tcc_grant(agent_id) {
            return Err("TCC_CONSENT_DENIED");
        }
        let mut matched: Option<&ConsentGrant> = None;
        for grant in &self.grants {
            if ct_eq_32(&grant.token_hash, token_hash) {
                matched = Some(grant);
                break;
            }
        }
        let grant = matched.ok_or("TCC_CONSENT_DENIED")?;
        if grant.revoked {
            return Err("TCC_CONSENT_DENIED");
        }
        if grant.agent_id != agent_id {
            return Err("TCC_CONSENT_DENIED");
        }
        if grant.target_app != target_app && grant.target_app != "*" {
            return Err("TCC_CONSENT_DENIED");
        }
        if action_bit == 0 || (grant.allowed_actions_mask & action_bit) != action_bit {
            return Err("TCC_CONSENT_DENIED");
        }
        if now_tick < grant.issued_at_tick || now_tick >= grant.expires_at_tick {
            return Err("TCC_CONSENT_DENIED");
        }
        Ok(grant.grant_id)
    }

    /// Queries nodes from `tree` matching `query` only after verifying active TCC consent.
    pub fn query_a11y_nodes(
        &mut self,
        tree: &A11yTree,
        token_hash: &[u8; 32],
        agent_id: &str,
        target_app: &str,
        now_tick: u64,
        query: &A11yNodeQuery,
    ) -> Result<Vec<A11yNode>, &'static str> {
        if let Err(err) =
            self.verify_consent(token_hash, agent_id, target_app, A11Y_ACT_QUERY, now_tick)
        {
            self.append_audit(
                now_tick,
                agent_id,
                target_app,
                0,
                "query",
                token_hash,
                0,
                false,
                String::from(err),
            );
            return Err(err);
        }

        let needle_lower = query
            .label_contains
            .as_deref()
            .map(|s| s.to_ascii_lowercase());
        let matches: Vec<A11yNode> = tree
            .nodes()
            .iter()
            .filter(|n| {
                if let Some(role) = query.role {
                    if n.role != role {
                        return false;
                    }
                }
                if query.enabled_only && !n.enabled {
                    return false;
                }
                if query.focusable_only && !n.is_focusable() {
                    return false;
                }
                if let Some(ref needle) = needle_lower {
                    if !n.label.to_ascii_lowercase().contains(needle.as_str()) {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .collect();

        self.append_audit(
            now_tick,
            agent_id,
            target_app,
            0,
            "query",
            token_hash,
            0,
            true,
            format!("matched={}", matches.len()),
        );
        Ok(matches)
    }

    /// Dispatches a caller-constructed [`AgentUiEvent`] after validating authentic automated
    /// provenance (`is_automated == true`) and explicit TCC user consent.
    pub fn dispatch_event_envelope(
        &mut self,
        tree: &mut A11yTree,
        live_files: &mut BTreeMap<String, Vec<u8>>,
        mut event: AgentUiEvent,
    ) -> Result<AgentUiOutcome, &'static str> {
        let action_name = event.action.name();
        if event.is_automated != IS_AUTOMATED_INVARIANT {
            self.append_audit(
                event.timestamp_tick,
                &event.agent_id,
                &event.target_app,
                event.node_id,
                action_name,
                &event.consent_token_hash,
                0,
                false,
                String::from("AUTOMATED_PROVENANCE_REQUIRED"),
            );
            return Err("AUTOMATED_PROVENANCE_REQUIRED");
        }

        if let Err(err) = self.verify_consent(
            &event.consent_token_hash,
            &event.agent_id,
            &event.target_app,
            event.action.scope_bit(),
            event.timestamp_tick,
        ) {
            self.append_audit(
                event.timestamp_tick,
                &event.agent_id,
                &event.target_app,
                event.node_id,
                action_name,
                &event.consent_token_hash,
                0,
                false,
                String::from(err),
            );
            return Err(err);
        }

        let Some(existing) = tree.node(event.node_id) else {
            self.append_audit(
                event.timestamp_tick,
                &event.agent_id,
                &event.target_app,
                event.node_id,
                action_name,
                &event.consent_token_hash,
                0,
                false,
                String::from("A11Y_NODE_NOT_FOUND"),
            );
            return Err("A11Y_NODE_NOT_FOUND");
        };
        if !existing.enabled {
            self.append_audit(
                event.timestamp_tick,
                &event.agent_id,
                &event.target_app,
                event.node_id,
                action_name,
                &event.consent_token_hash,
                0,
                false,
                String::from("A11Y_NODE_DISABLED"),
            );
            return Err("A11Y_NODE_DISABLED");
        }
        let previous_value = existing.value.clone();
        let target_role = existing.role;

        if let Err(err) = validate_action_for_role(target_role, &event.action) {
            self.append_audit(
                event.timestamp_tick,
                &event.agent_id,
                &event.target_app,
                event.node_id,
                action_name,
                &event.consent_token_hash,
                0,
                false,
                String::from(err),
            );
            return Err(err);
        }

        // Capture a SHA-256 verified pre-action checkpoint before every mutating action.
        let snap_id = if event.action.is_mutating() {
            self.capture_snapshot(
                tree,
                live_files,
                format!("pre:{}:node={}", action_name, event.node_id),
            )
        } else {
            0
        };
        if event.event_id == 0 {
            event.event_id = self.alloc_event_id();
        }
        event.pre_action_snapshot_id = snap_id;

        // Apply the validated semantic action to the accessibility tree.
        match &event.action {
            AgentUiAction::Focus => {
                if !tree.set_focus(event.node_id) {
                    return Err("A11Y_NODE_NOT_FOCUSABLE");
                }
            }
            AgentUiAction::Click => {
                let _ = tree.set_focus(event.node_id);
                let next_val = match target_role {
                    A11yRole::Toggle | A11yRole::Button => toggle_or_activate(&previous_value),
                    _ => String::from("Activated"),
                };
                tree.set_value(event.node_id, &next_val);
            }
            AgentUiAction::TypeText(text) => {
                let mut combined = previous_value.clone();
                combined.push_str(text);
                if combined.len() > MAX_TEXT_INPUT_BYTES {
                    return Err("A11Y_TEXT_OVERFLOW");
                }
                let _ = tree.set_focus(event.node_id);
                tree.set_value(event.node_id, &combined);
            }
            AgentUiAction::SetValue(val) => {
                let _ = tree.set_focus(event.node_id);
                tree.set_value(event.node_id, val);
            }
            AgentUiAction::Scroll { delta_y } => {
                let cur = previous_value.parse::<i32>().unwrap_or(0);
                let next = cur.saturating_add(*delta_y);
                tree.set_value(event.node_id, &format!("{}", next));
            }
        }

        let (new_value, announcement) = match tree.node(event.node_id) {
            Some(node) => (node.value.clone(), node.format_announcement()),
            None => (String::new(), String::new()),
        };

        self.append_audit(
            event.timestamp_tick,
            &event.agent_id,
            &event.target_app,
            event.node_id,
            action_name,
            &event.consent_token_hash,
            snap_id,
            true,
            format!("snap={} {}", snap_id, truncate_str(&announcement, 96)),
        );

        Ok(AgentUiOutcome {
            event,
            announcement,
            previous_value,
            new_value,
            pre_action_snapshot_id: snap_id,
        })
    }

    /// Constructs an authentic `is_automated = true` event envelope and dispatches it
    /// after TCC consent verification and SHA-256 pre-action checkpointing.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_consented_action(
        &mut self,
        tree: &mut A11yTree,
        live_files: &mut BTreeMap<String, Vec<u8>>,
        token_hash: &[u8; 32],
        agent_id: &str,
        target_app: &str,
        node_id: u32,
        action: AgentUiAction,
        now_tick: u64,
    ) -> Result<AgentUiOutcome, &'static str> {
        let event_id = self.alloc_event_id();
        let envelope = AgentUiEvent::new(
            event_id,
            agent_id,
            target_app,
            node_id,
            action,
            *token_hash,
            0,
            now_tick,
        );
        self.dispatch_event_envelope(tree, live_files, envelope)
    }

    /// Instant 1-call rollback restoring both `tree` and `live_files` to `snapshot_id`
    /// after verifying the snapshot's SHA-256 state hash.
    pub fn rollback_snapshot(
        &mut self,
        snapshot_id: u64,
        tree: &mut A11yTree,
        live_files: &mut BTreeMap<String, Vec<u8>>,
        now_tick: u64,
    ) -> Result<usize, &'static str> {
        let Some(snap) = self.snapshots.get(&snapshot_id).cloned() else {
            self.append_audit(
                now_tick,
                "system",
                "a11y",
                0,
                "rollback",
                &GENESIS_A11Y_AUDIT_HASH,
                snapshot_id,
                false,
                String::from("SNAPSHOT_NOT_FOUND"),
            );
            return Err("SNAPSHOT_NOT_FOUND");
        };
        if !verify_snapshot_integrity(&snap) {
            self.append_audit(
                now_tick,
                "system",
                "a11y",
                0,
                "rollback",
                &GENESIS_A11Y_AUDIT_HASH,
                snapshot_id,
                false,
                String::from("SNAPSHOT_INTEGRITY_FAILED"),
            );
            return Err("SNAPSHOT_INTEGRITY_FAILED");
        }

        let mut restored_tree = A11yTree::new();
        for node in &snap.tree_nodes {
            restored_tree.add_node(node.clone());
        }
        let mut restored_files = BTreeMap::new();
        for (path, bytes) in &snap.files {
            restored_files.insert(path.clone(), bytes.clone());
        }
        let file_count = restored_files.len();
        *tree = restored_tree;
        *live_files = restored_files;

        self.append_audit(
            now_tick,
            "system",
            "a11y",
            0,
            "rollback",
            &GENESIS_A11Y_AUDIT_HASH,
            snapshot_id,
            true,
            format!(
                "restored_nodes={} restored_files={}",
                snap.tree_nodes.len(),
                file_count
            ),
        );
        Ok(file_count)
    }

    /// Returns a stored pre-action snapshot by ID.
    pub fn snapshot(&self, snapshot_id: u64) -> Option<&PreActionSnapshot> {
        self.snapshots.get(&snapshot_id)
    }

    /// Returns the immutable slice of SHA-256 hash-chained audit entries.
    pub fn audit_entries(&self) -> &[AgentA11yAuditEntry] {
        &self.audit_log
    }

    /// Verifies cryptographic integrity and `is_automated == true` across the entire audit chain.
    pub fn verify_audit_chain(&self) -> bool {
        verify_a11y_audit_slice(&self.audit_log)
    }

    fn alloc_event_id(&mut self) -> u64 {
        let id = self.next_event_id;
        self.next_event_id = self.next_event_id.saturating_add(1);
        id
    }

    fn capture_snapshot(
        &mut self,
        tree: &A11yTree,
        live_files: &BTreeMap<String, Vec<u8>>,
        reason: String,
    ) -> u64 {
        let id = self.next_snapshot_id;
        self.next_snapshot_id = self.next_snapshot_id.saturating_add(1);
        let tree_nodes: Vec<A11yNode> = tree.nodes().to_vec();
        let files: Vec<(String, Vec<u8>)> = live_files
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let state_hash = compute_snapshot_hash(id, &reason, &tree_nodes, &files);
        self.snapshots.insert(
            id,
            PreActionSnapshot {
                id,
                tree_nodes,
                files,
                reason,
                state_hash,
            },
        );
        id
    }

    #[allow(clippy::too_many_arguments)]
    fn append_audit(
        &mut self,
        timestamp_tick: u64,
        agent_id: &str,
        target_app: &str,
        node_id: u32,
        action_name: &str,
        consent_token_hash: &[u8; 32],
        pre_action_snapshot_id: u64,
        allowed: bool,
        outcome: String,
    ) {
        let seq = (self.audit_log.len() as u64) + 1;
        let prev_hash = self
            .audit_log
            .last()
            .map(|e| e.entry_hash)
            .unwrap_or(GENESIS_A11Y_AUDIT_HASH);
        let entry_hash = compute_a11y_audit_hash(
            seq,
            timestamp_tick,
            agent_id,
            target_app,
            node_id,
            action_name,
            IS_AUTOMATED_INVARIANT,
            consent_token_hash,
            pre_action_snapshot_id,
            allowed,
            &outcome,
            &prev_hash,
        );
        self.audit_log.push(AgentA11yAuditEntry {
            seq,
            timestamp_tick,
            agent_id: String::from(agent_id),
            target_app: String::from(target_app),
            node_id,
            action_name: String::from(action_name),
            is_automated: IS_AUTOMATED_INVARIANT,
            consent_token_hash: *consent_token_hash,
            pre_action_snapshot_id,
            allowed,
            outcome,
            prev_hash,
            entry_hash,
        });
    }
}

fn validate_action_for_role(role: A11yRole, action: &AgentUiAction) -> Result<(), &'static str> {
    match action {
        AgentUiAction::Focus => {
            if !role.is_interactive() {
                return Err("A11Y_NODE_NOT_FOCUSABLE");
            }
            Ok(())
        }
        AgentUiAction::Click => {
            if !role.is_interactive() {
                return Err("A11Y_ACTION_UNSUPPORTED_ROLE");
            }
            Ok(())
        }
        AgentUiAction::TypeText(text) => {
            if role != A11yRole::TextField {
                return Err("A11Y_ACTION_UNSUPPORTED_ROLE");
            }
            if has_disallowed_control_bytes(text) {
                return Err("A11Y_INVALID_TEXT_INPUT");
            }
            Ok(())
        }
        AgentUiAction::SetValue(val) => {
            if !role.is_interactive() {
                return Err("A11Y_ACTION_UNSUPPORTED_ROLE");
            }
            if has_disallowed_control_bytes(val) {
                return Err("A11Y_INVALID_TEXT_INPUT");
            }
            Ok(())
        }
        AgentUiAction::Scroll { .. } => Ok(()),
    }
}

fn toggle_or_activate(current: &str) -> String {
    if current.eq_ignore_ascii_case("on") {
        String::from("Off")
    } else if current.eq_ignore_ascii_case("off") {
        String::from("On")
    } else if current.eq_ignore_ascii_case("true") {
        String::from("false")
    } else if current.eq_ignore_ascii_case("false") {
        String::from("true")
    } else {
        String::from("Activated")
    }
}

/// Top-level convenience entry point querying semantic accessibility nodes under TCC consent.
pub fn query_a11y_nodes(
    broker: &mut AgentA11yBroker,
    tree: &A11yTree,
    token_hash: &[u8; 32],
    agent_id: &str,
    target_app: &str,
    now_tick: u64,
    query: &A11yNodeQuery,
) -> Result<Vec<A11yNode>, &'static str> {
    broker.query_a11y_nodes(tree, token_hash, agent_id, target_app, now_tick, query)
}

/// Top-level convenience entry point dispatching a consented, checkpointed, audited UI action.
#[allow(clippy::too_many_arguments)]
pub fn dispatch_consented_action(
    broker: &mut AgentA11yBroker,
    tree: &mut A11yTree,
    live_files: &mut BTreeMap<String, Vec<u8>>,
    token_hash: &[u8; 32],
    agent_id: &str,
    target_app: &str,
    node_id: u32,
    action: AgentUiAction,
    now_tick: u64,
) -> Result<AgentUiOutcome, &'static str> {
    broker.dispatch_consented_action(
        tree,
        live_files,
        token_hash,
        agent_id,
        target_app,
        node_id,
        action,
        now_tick,
    )
}

/// End-to-end self-test verifying:
/// 1. Unconsented, expired, revoked, out-of-scope, and forged `is_automated = false` rejection.
/// 2. Consented semantic node query plus `Click` and `TypeText` execution with `is_automated == true`.
/// 3. SHA-256 hash-chain audit integrity and tamper detection.
/// 4. Instant 1-call rollback restoring both UI tree state and workspace files byte-for-byte.
pub fn agent_a11y_selftest() -> bool {
    let mut tree = A11yTree::new();
    let _win_id = tree.push_node(A11yRole::Window, "Settings", "", 0, 0, 800, 600, true);
    let wifi_id = tree.push_node(A11yRole::Toggle, "Wi-Fi", "On", 24, 64, 140, 32, true);
    let search_id = tree.push_node(A11yRole::TextField, "Search", "dns", 24, 112, 220, 28, true);

    let mut live_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    live_files.insert(String::from("/workspace/net.cfg"), b"wifi=on\n".to_vec());

    let mut broker = AgentA11yBroker::new();
    let bogus_token = [0xAAu8; 32];

    // 1. Unconsented query and action must fail closed with TCC_CONSENT_DENIED.
    if query_a11y_nodes(
        &mut broker,
        &tree,
        &bogus_token,
        "copilot",
        "settings",
        10,
        &A11yNodeQuery::default(),
    ) != Err("TCC_CONSENT_DENIED")
    {
        return false;
    }
    if dispatch_consented_action(
        &mut broker,
        &mut tree,
        &mut live_files,
        &bogus_token,
        "copilot",
        "settings",
        wifi_id,
        AgentUiAction::Click,
        10,
    ) != Err("TCC_CONSENT_DENIED")
    {
        return false;
    }

    // Issue a scoped grant valid for ticks [10, 100).
    let grant = match broker.issue_consent(
        "copilot",
        "settings",
        A11Y_ACT_QUERY | A11Y_ACT_CLICK | A11Y_ACT_TYPE_TEXT,
        10,
        100,
        b"user-approved-session-secret-v1",
    ) {
        Ok(g) => g,
        Err(_) => return false,
    };

    // Forged stealth envelope claiming is_automated = false must be rejected.
    let forged = AgentUiEvent {
        event_id: 99,
        agent_id: String::from("copilot"),
        target_app: String::from("settings"),
        node_id: wifi_id,
        action: AgentUiAction::Click,
        is_automated: false,
        consent_token_hash: grant.token_hash,
        pre_action_snapshot_id: 0,
        timestamp_tick: 15,
    };
    if broker.dispatch_event_envelope(&mut tree, &mut live_files, forged)
        != Err("AUTOMATED_PROVENANCE_REQUIRED")
    {
        return false;
    }

    // Wrong app scope and expired tick must fail with TCC_CONSENT_DENIED.
    if dispatch_consented_action(
        &mut broker,
        &mut tree,
        &mut live_files,
        &grant.token_hash,
        "copilot",
        "banking",
        wifi_id,
        AgentUiAction::Click,
        20,
    ) != Err("TCC_CONSENT_DENIED")
    {
        return false;
    }
    if dispatch_consented_action(
        &mut broker,
        &mut tree,
        &mut live_files,
        &grant.token_hash,
        "copilot",
        "settings",
        wifi_id,
        AgentUiAction::Click,
        100,
    ) != Err("TCC_CONSENT_DENIED")
    {
        return false;
    }

    // 2. Valid consented node query.
    let interactive_nodes = match query_a11y_nodes(
        &mut broker,
        &tree,
        &grant.token_hash,
        "copilot",
        "settings",
        25,
        &A11yNodeQuery {
            enabled_only: true,
            focusable_only: true,
            ..A11yNodeQuery::default()
        },
    ) {
        Ok(n) => n,
        Err(_) => return false,
    };
    if interactive_nodes.len() != 2 {
        return false;
    }

    // Valid consented Click toggles Wi-Fi On -> Off and records snapshot + is_automated == true.
    let click_out = match dispatch_consented_action(
        &mut broker,
        &mut tree,
        &mut live_files,
        &grant.token_hash,
        "copilot",
        "settings",
        wifi_id,
        AgentUiAction::Click,
        30,
    ) {
        Ok(out) => out,
        Err(_) => return false,
    };
    if !click_out.event.is_automated
        || click_out.pre_action_snapshot_id == 0
        || click_out.previous_value != "On"
        || click_out.new_value != "Off"
        || tree.node(wifi_id).map(|n| n.value.as_str()) != Some("Off")
    {
        return false;
    }

    // Simulate a side-effect file mutation alongside a second consented TypeText action.
    live_files.insert(String::from("/workspace/net.cfg"), b"wifi=off\n".to_vec());
    live_files.insert(String::from("/workspace/extra.tmp"), b"scratch".to_vec());

    let type_out = match dispatch_consented_action(
        &mut broker,
        &mut tree,
        &mut live_files,
        &grant.token_hash,
        "copilot",
        "settings",
        search_id,
        AgentUiAction::TypeText(String::from(" 1.1.1.1")),
        35,
    ) {
        Ok(out) => out,
        Err(_) => return false,
    };
    if !type_out.event.is_automated
        || type_out.new_value != "dns 1.1.1.1"
        || tree.node(search_id).map(|n| n.value.as_str()) != Some("dns 1.1.1.1")
    {
        return false;
    }

    // Revoking the grant immediately blocks further actions.
    if !broker.revoke_consent(grant.grant_id, 40) {
        return false;
    }
    if dispatch_consented_action(
        &mut broker,
        &mut tree,
        &mut live_files,
        &grant.token_hash,
        "copilot",
        "settings",
        wifi_id,
        AgentUiAction::Click,
        41,
    ) != Err("TCC_CONSENT_DENIED")
    {
        return false;
    }

    // 3. Instant 1-call rollback to pre-Click snapshot restores both UI tree and files.
    let restored_files = match broker.rollback_snapshot(
        click_out.pre_action_snapshot_id,
        &mut tree,
        &mut live_files,
        45,
    ) {
        Ok(n) => n,
        Err(_) => return false,
    };
    if restored_files != 1
        || tree.node(wifi_id).map(|n| n.value.as_str()) != Some("On")
        || tree.node(search_id).map(|n| n.value.as_str()) != Some("dns")
        || live_files.get("/workspace/net.cfg").map(Vec::as_slice) != Some(b"wifi=on\n".as_slice())
        || live_files.contains_key("/workspace/extra.tmp")
    {
        return false;
    }

    // Tampered snapshot must be rejected without mutating live state.
    if let Some(snap) = broker.snapshots.get_mut(&click_out.pre_action_snapshot_id) {
        snap.tree_nodes[1].value.push('!');
    }
    if broker.rollback_snapshot(
        click_out.pre_action_snapshot_id,
        &mut tree,
        &mut live_files,
        46,
    ) != Err("SNAPSHOT_INTEGRITY_FAILED")
    {
        return false;
    }

    // 4. Verify SHA-256 audit hash-chain integrity and tamper detection.
    if !broker.verify_audit_chain() {
        return false;
    }
    let mut tampered = broker.audit_entries().to_vec();
    if tampered.len() < 8 {
        return false;
    }
    tampered[2].is_automated = false;
    if verify_a11y_audit_slice(&tampered) {
        return false;
    }
    tampered[2].is_automated = true;
    tampered[3].prev_hash[0] ^= 0x01;
    if verify_a11y_audit_slice(&tampered) {
        return false;
    }

    serial_println!(
        "[wmos] agent_a11y selftest ok is_automated=true tcc=enforced chain=verified rollback=ok"
    );
    true
}
