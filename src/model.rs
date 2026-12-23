use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// GitHub CLI availability status, checked once at startup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GhStatus {
    /// Not yet checked.
    #[default]
    Unknown,
    /// `gh` binary not found on PATH.
    NotInstalled,
    /// `gh` found but `gh auth status` failed.
    NotAuthenticated,
    /// `gh` installed and authenticated.
    Available,
}

/// State of a GitHub pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrState {
    Open,
    Merged,
    Closed,
}

/// Stable identity for a pull request, independent of any agent session.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PrKey {
    /// Lowercased GitHub host.
    pub host: String,
    /// Lowercased `owner/repo` of the repository the PR was opened against.
    pub owner_repo: String,
    pub number: u64,
}

impl PrKey {
    pub fn new(host: impl Into<String>, owner_repo: impl Into<String>, number: u64) -> Self {
        Self {
            host: host.into().trim().to_ascii_lowercase(),
            owner_repo: owner_repo.into().trim().to_ascii_lowercase(),
            number,
        }
    }
}

/// Cached information about a GitHub pull request.
#[derive(Clone, Debug)]
pub struct PrInfo {
    pub number: u64,
    pub state: PrState,
    pub title: String,
    pub host: String,
    pub owner_repo: String,
    pub url: String,
    pub is_draft: bool,
    pub head_ref: String,
    pub base_ref: String,
    /// Repository containing the head branch. Empty means it matches
    /// `owner_repo` (same-repository branch, not a fork).
    pub head_repo: String,
}

impl PrInfo {
    pub fn key(&self) -> PrKey {
        PrKey::new(self.host.clone(), self.owner_repo.clone(), self.number)
    }

    /// Ordering used to choose the PR to display for a worktree. Active PRs
    /// beat merged/closed history; drafts are still open but rank after a
    /// regular open PR.
    pub fn state_rank(&self) -> u8 {
        match self.state {
            PrState::Open if !self.is_draft => 4,
            PrState::Open => 3,
            PrState::Merged => 2,
            PrState::Closed => 1,
        }
    }
}

impl PrState {
    pub fn as_db_str(&self) -> &'static str {
        match self {
            Self::Open => "OPEN",
            Self::Merged => "MERGED",
            Self::Closed => "CLOSED",
        }
    }

    pub fn from_db_str(value: &str) -> Option<Self> {
        match value {
            "OPEN" => Some(Self::Open),
            "MERGED" => Some(Self::Merged),
            "CLOSED" => Some(Self::Closed),
            _ => None,
        }
    }
}

/// How a pull request became associated with a worktree session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrLinkSource {
    Discovered,
    Created,
    Imported,
    Manual,
}

impl PrLinkSource {
    pub fn as_db_str(self) -> &'static str {
        match self {
            Self::Discovered => "discovered",
            Self::Created => "created",
            Self::Imported => "imported",
            Self::Manual => "manual",
        }
    }

    pub fn from_db_str(value: &str) -> Self {
        match value {
            "created" => Self::Created,
            "imported" => Self::Imported,
            "manual" => Self::Manual,
            _ => Self::Discovered,
        }
    }
}

/// How a parent relationship between two stacked PRs was established.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrRelationSource {
    Detected,
    Manual,
}

impl PrRelationSource {
    pub fn as_db_str(self) -> &'static str {
        match self {
            Self::Detected => "detected",
            Self::Manual => "manual",
        }
    }

    pub fn from_db_str(value: &str) -> Self {
        if value == "manual" {
            Self::Manual
        } else {
            Self::Detected
        }
    }
}

/// A PR-to-PR stack edge: `child` is based on `parent`'s head branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrStackEdge {
    pub child: PrKey,
    pub parent: PrKey,
    pub source: PrRelationSource,
}

/// Reserved project id for the built-in Starting Point workspace. Starting
/// agents are stored in SQLite like any other agent but are never written to
/// `config.toml`, so the workspace stays runtime-only state.
pub const STARTING_PROJECT_ID: &str = "__yvo_starting__";

/// The old scratch workspace id. Sessions under this id are ignored at load
/// time now that Starting Point uses its own id.
pub const LEGACY_STARTING_PROJECT_ID: &str = "__yvo_scratch__";

/// Display name for the built-in Starting Point workspace.
pub const STARTING_PROJECT_NAME: &str = "Starting Point";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderKind(String);

impl ProviderKind {
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn from_str(value: &str) -> Self {
        Self(value.to_string())
    }
}

#[derive(Clone, Debug)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub path: String,
    pub explicit_default_provider: Option<ProviderKind>,
    pub default_provider: ProviderKind,
    pub leading_branch: Option<String>,
    pub auto_reopen_agents: Option<bool>,
    pub startup_command: Option<String>,
    pub env: BTreeMap<String, String>,
    pub current_branch: String,
    pub branch_status: ProjectBranchStatus,
    pub path_missing: bool,
}

impl Project {
    /// Whether this is the built-in Starting Point workspace rather than a user
    /// project.
    pub fn is_starting(&self) -> bool {
        self.id == STARTING_PROJECT_ID
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectBranchStatus {
    Leading,
    NotLeading,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionStatus {
    Active,
    Detached,
    Exited,
}

impl SessionStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Detached => "detached",
            Self::Exited => "exited",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value {
            "active" => Self::Active,
            "exited" => Self::Exited,
            _ => Self::Detached,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompanionTerminalStatus {
    NotLaunched,
    Running,
    Exited,
}

impl CompanionTerminalStatus {
    pub fn is_running(self) -> bool {
        matches!(self, Self::Running)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionSurface {
    Agent,
    Terminal,
}

/// A group of agent sessions that represent one piece of work spanning
/// multiple worktrees or repositories.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentGroup {
    pub id: String,
    /// Fallback label used when the origin session no longer exists.
    pub label: String,
    pub origin_session_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl AgentGroup {
    pub fn new(label: String, origin_session_id: Option<String>) -> Self {
        let now = Utc::now();
        Self {
            id: Uuid::new_v4().to_string(),
            label,
            origin_session_id,
            created_at: now,
            updated_at: now,
        }
    }
}

/// What kind of work an agent session owns.
///
/// Orchestrators coordinate a mission that can span repositories. They should
/// not edit their own worktree; every code change belongs to a worker.
/// Workers own the changes in their worktree and may still delegate independent
/// sub-tasks of their own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AgentRole {
    #[default]
    Worker,
    Orchestrator,
}

impl AgentRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Worker => "worker",
            Self::Orchestrator => "orchestrator",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "orchestrator" => Self::Orchestrator,
            _ => Self::Worker,
        }
    }

    pub fn is_orchestrator(self) -> bool {
        matches!(self, Self::Orchestrator)
    }
}

#[derive(Clone, Debug)]
pub struct AgentSession {
    pub id: String,
    pub project_id: String,
    pub project_path: Option<String>,
    pub provider: ProviderKind,
    pub source_branch: String,
    pub branch_name: String,
    pub worktree_path: String,
    pub title: Option<String>,
    pub role: AgentRole,
    /// Provider launch profile selected when this session was created.
    /// Persisted so reconnects and resumes keep the same mode.
    pub launch_mode: Option<String>,
    pub started_providers: Vec<String>,
    pub provider_session_ids: BTreeMap<String, String>,
    pub desired_running: bool,
    pub auto_reopen_enabled: bool,
    pub status: SessionStatus,
    pub group_id: Option<String>,
    pub parent_session_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl AgentSession {
    /// Whether this agent runs in the built-in Starting Point workspace instead
    /// of a project worktree.
    pub fn is_starting(&self) -> bool {
        self.project_id == STARTING_PROJECT_ID
    }

    /// Human-facing name for an agent row or status message.
    ///
    /// Orchestrators span repositories and use their branch (agent) name. A
    /// starting orchestrator has no repository branch, so it keeps its title.
    pub fn display_name(&self) -> String {
        if self.role.is_orchestrator() && !self.is_starting() {
            self.branch_name.clone()
        } else {
            self.title
                .clone()
                .unwrap_or_else(|| self.branch_name.clone())
        }
    }

    /// Label for a mission root and its Orchestrated work heading.
    ///
    /// Repository missions use the branch name so the label stays repo-neutral.
    /// A starting mission has no repository branch and keeps its title.
    pub fn mission_name(&self) -> String {
        if self.is_starting() {
            self.title
                .clone()
                .unwrap_or_else(|| self.branch_name.clone())
        } else {
            self.branch_name.clone()
        }
    }

    pub fn has_started_provider(&self, provider: &ProviderKind) -> bool {
        self.started_providers
            .iter()
            .any(|started| started == provider.as_str())
    }

    pub fn mark_provider_started(&mut self, provider: &ProviderKind) -> bool {
        if self.has_started_provider(provider) {
            return false;
        }
        self.started_providers.push(provider.as_str().to_string());
        true
    }

    pub fn provider_session_id(&self, provider: &ProviderKind) -> Option<&str> {
        self.provider_session_ids
            .get(provider.as_str())
            .map(String::as_str)
            .filter(|id| !id.trim().is_empty())
    }

    pub fn set_provider_session_id(&mut self, provider: &ProviderKind, session_id: String) -> bool {
        if session_id.trim().is_empty() {
            return false;
        }
        let key = provider.as_str().to_string();
        if self.provider_session_ids.get(&key) == Some(&session_id) {
            return false;
        }
        self.provider_session_ids.insert(key, session_id);
        true
    }
}

/// How a delegated child worktree chooses its starting point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BaseMode {
    Leading,
    Ref,
    ParentHead,
    ParentSnapshot,
    SiblingHead,
}

impl BaseMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Leading => "leading",
            Self::Ref => "ref",
            Self::ParentHead => "parent-head",
            Self::ParentSnapshot => "parent-snapshot",
            Self::SiblingHead => "sibling-head",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "leading" | "project" => Some(Self::Leading),
            "ref" | "branch" | "commit" => Some(Self::Ref),
            "parent-head" | "parent" => Some(Self::ParentHead),
            "parent-snapshot" | "snapshot" => Some(Self::ParentSnapshot),
            "sibling-head" | "sibling" => Some(Self::SiblingHead),
            _ => None,
        }
    }

    pub fn requires_same_repo(self) -> bool {
        matches!(
            self,
            Self::ParentHead | Self::ParentSnapshot | Self::SiblingHead
        )
    }
}

/// Lifecycle of one parent-to-child delegation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DelegationState {
    Queued,
    Preparing,
    Starting,
    Resuming,
    Running,
    Completed,
    Failed,
    Blocked,
    Cancelled,
    Exited,
    Interrupted,
}

impl DelegationState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Preparing => "preparing",
            Self::Starting => "starting",
            Self::Resuming => "resuming",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Blocked => "blocked",
            Self::Cancelled => "cancelled",
            Self::Exited => "exited",
            Self::Interrupted => "interrupted",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        match value {
            "queued" => Some(Self::Queued),
            "preparing" => Some(Self::Preparing),
            "starting" => Some(Self::Starting),
            "resuming" => Some(Self::Resuming),
            "running" => Some(Self::Running),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "blocked" => Some(Self::Blocked),
            "cancelled" => Some(Self::Cancelled),
            "exited" => Some(Self::Exited),
            "interrupted" => Some(Self::Interrupted),
            _ => None,
        }
    }

    /// States a `wait` call returns on. `blocked` is terminal for a wait but
    /// resumable with a follow-up.
    pub fn is_wait_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed
                | Self::Failed
                | Self::Blocked
                | Self::Cancelled
                | Self::Exited
                | Self::Interrupted
        )
    }

    pub fn is_resumable(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Blocked)
    }

    pub fn is_active(self) -> bool {
        !self.is_wait_terminal()
    }
}

/// One task edge from a parent agent to a delegated child agent.
#[derive(Clone, Debug)]
pub struct Delegation {
    pub id: String,
    pub group_id: String,
    pub parent_session_id: String,
    pub child_session_id: Option<String>,
    pub depth: u32,
    pub iteration: u32,
    pub title: String,
    pub request_key: Option<String>,
    pub brief_path: String,
    pub project_id: Option<String>,
    pub repo_path: Option<String>,
    pub base_mode: BaseMode,
    pub base_ref: Option<String>,
    pub base_label: Option<String>,
    pub requested_name: Option<String>,
    pub provider: Option<String>,
    /// Raw provider launch profile requested for the child. This keeps an
    /// explicit `"none"` so retries do not fall back to the configured default.
    pub launch_mode: Option<String>,
    pub state: DelegationState,
    pub state_reason: Option<String>,
    pub result_id: Option<String>,
    pub result_status: Option<String>,
    pub result_summary: Option<String>,
    pub result_path: Option<String>,
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub integrated_at: Option<DateTime<Utc>>,
    pub integration_commit: Option<String>,
}

impl Delegation {
    pub fn label(&self) -> &str {
        if self.title.trim().is_empty() {
            self.requested_name.as_deref().unwrap_or(&self.id)
        } else {
            &self.title
        }
    }

    pub fn is_for_session(&self, session_id: &str) -> bool {
        self.child_session_id.as_deref() == Some(session_id)
    }
}

/// The durable result a delegated child reports through `yvo agent finish`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DelegationResult {
    #[serde(default)]
    pub result_id: String,
    pub status: String,
    pub summary: String,
    #[serde(default)]
    pub details: String,
    #[serde(default)]
    pub tests: Vec<DelegationTestResult>,
    #[serde(default)]
    pub blockers: Vec<String>,
    #[serde(default)]
    pub suggested_followups: Vec<String>,
    #[serde(default)]
    pub artifacts: Vec<String>,
    #[serde(default)]
    pub reported_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DelegationTestResult {
    pub command: String,
    pub status: String,
}

impl DelegationResult {
    pub fn state(&self) -> DelegationState {
        match self.status.as_str() {
            "success" | "completed" => DelegationState::Completed,
            "blocked" => DelegationState::Blocked,
            _ => DelegationState::Failed,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ChangedFile {
    pub status: String,
    pub path: String,
    pub additions: usize,
    pub deletions: usize,
    pub binary: bool,
    pub branch_only: bool,
}

impl ChangedFile {
    pub fn is_branch_only(&self) -> bool {
        self.branch_only
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_session() -> AgentSession {
        let now = Utc::now();
        AgentSession {
            id: "session-1".to_string(),
            project_id: "project-1".to_string(),
            project_path: Some("/tmp/project".to_string()),
            provider: ProviderKind::new("codex"),
            source_branch: "main".to_string(),
            branch_name: "agent-branch".to_string(),
            worktree_path: "/tmp/worktree".to_string(),
            title: None,
            role: AgentRole::Worker,
            launch_mode: None,
            started_providers: Vec::new(),
            provider_session_ids: BTreeMap::new(),
            desired_running: false,
            auto_reopen_enabled: true,
            status: SessionStatus::Detached,
            group_id: None,
            parent_session_id: None,
            created_at: now,
            updated_at: now,
        }
    }

    fn sample_delegation() -> Delegation {
        let now = Utc::now();
        Delegation {
            id: "delegation-1".to_string(),
            group_id: "group-1".to_string(),
            parent_session_id: "parent-1".to_string(),
            child_session_id: Some("child-1".to_string()),
            depth: 1,
            iteration: 1,
            title: "Fix the thing".to_string(),
            request_key: None,
            brief_path: "/tmp/brief.md".to_string(),
            project_id: None,
            repo_path: None,
            base_mode: BaseMode::Leading,
            base_ref: None,
            base_label: None,
            requested_name: None,
            provider: None,
            launch_mode: None,
            state: DelegationState::Queued,
            state_reason: None,
            result_id: None,
            result_status: None,
            result_summary: None,
            result_path: None,
            error: None,
            created_at: now,
            updated_at: now,
            started_at: None,
            finished_at: None,
            integrated_at: None,
            integration_commit: None,
        }
    }

    fn pr_info(state: PrState, is_draft: bool) -> PrInfo {
        PrInfo {
            number: 7,
            state,
            title: "PR".to_string(),
            host: "GitHub.COM".to_string(),
            owner_repo: "Owner/Repo".to_string(),
            url: "https://example.test/pr/7".to_string(),
            is_draft,
            head_ref: "feature".to_string(),
            base_ref: "main".to_string(),
            head_repo: String::new(),
        }
    }

    #[test]
    fn pr_key_lowercases_and_trims_identity_fields() {
        let key = PrKey::new(" GitHub.COM ", " Owner/Repo ", 42);
        assert_eq!(key.host, "github.com");
        assert_eq!(key.owner_repo, "owner/repo");
        assert_eq!(key.number, 42);
        assert_eq!(key, PrKey::new("github.com", "owner/repo", 42));
    }

    #[test]
    fn pr_state_and_link_sources_round_trip_database_strings() {
        for state in [PrState::Open, PrState::Merged, PrState::Closed] {
            assert_eq!(PrState::from_db_str(state.as_db_str()), Some(state));
        }
        assert_eq!(PrState::from_db_str("open"), None);
        assert_eq!(PrState::from_db_str("UNKNOWN"), None);

        for source in [
            PrLinkSource::Discovered,
            PrLinkSource::Created,
            PrLinkSource::Imported,
            PrLinkSource::Manual,
        ] {
            assert_eq!(PrLinkSource::from_db_str(source.as_db_str()), source);
        }
        assert_eq!(
            PrLinkSource::from_db_str("lowercase"),
            PrLinkSource::Discovered
        );

        for source in [PrRelationSource::Detected, PrRelationSource::Manual] {
            assert_eq!(PrRelationSource::from_db_str(source.as_db_str()), source);
        }
        assert_eq!(
            PrRelationSource::from_db_str("anything-else"),
            PrRelationSource::Detected
        );
    }

    #[test]
    fn pr_info_state_rank_prefers_open_prs_then_merged_then_closed() {
        assert_eq!(pr_info(PrState::Open, false).state_rank(), 4);
        assert_eq!(pr_info(PrState::Open, true).state_rank(), 3);
        assert_eq!(pr_info(PrState::Merged, false).state_rank(), 2);
        assert_eq!(pr_info(PrState::Closed, false).state_rank(), 1);

        let info = pr_info(PrState::Open, false);
        assert_eq!(info.key(), PrKey::new("github.com", "owner/repo", 7));
    }

    #[test]
    fn project_and_session_status_helpers() {
        let mut project = Project {
            id: STARTING_PROJECT_ID.to_string(),
            name: STARTING_PROJECT_NAME.to_string(),
            path: "/tmp/starting".to_string(),
            explicit_default_provider: None,
            default_provider: ProviderKind::new("codex"),
            leading_branch: None,
            auto_reopen_agents: None,
            startup_command: None,
            env: BTreeMap::new(),
            current_branch: String::new(),
            branch_status: ProjectBranchStatus::Unknown,
            path_missing: false,
        };
        assert!(project.is_starting());
        project.id = "project-1".to_string();
        assert!(!project.is_starting());

        for status in [
            SessionStatus::Active,
            SessionStatus::Detached,
            SessionStatus::Exited,
        ] {
            assert_eq!(SessionStatus::from_str(status.as_str()), status);
        }
        assert_eq!(SessionStatus::from_str("unknown"), SessionStatus::Detached);

        assert!(CompanionTerminalStatus::Running.is_running());
        assert!(!CompanionTerminalStatus::NotLaunched.is_running());
        assert!(!CompanionTerminalStatus::Exited.is_running());
    }

    #[test]
    fn agent_group_new_populates_identity_and_timestamps() {
        let group = AgentGroup::new("Mission".to_string(), Some("origin".to_string()));
        assert!(!group.id.is_empty());
        assert_eq!(group.label, "Mission");
        assert_eq!(group.origin_session_id.as_deref(), Some("origin"));
        assert_eq!(group.created_at, group.updated_at);
    }

    #[test]
    fn agent_role_round_trips_and_defaults_to_worker() {
        let session = sample_session();
        assert_eq!(session.provider, ProviderKind::new("codex"));
        assert_eq!(ProviderKind::from_str("claude").as_str(), "claude");
        assert_eq!(
            ProviderKind::from_str("claude"),
            ProviderKind::new("claude")
        );

        assert_eq!(AgentRole::Worker.as_str(), "worker");
        assert_eq!(AgentRole::Orchestrator.as_str(), "orchestrator");
        assert_eq!(
            AgentRole::from_str("  ORCHESTRATOR "),
            AgentRole::Orchestrator
        );
        assert_eq!(AgentRole::from_str("worker"), AgentRole::Worker);
        assert_eq!(AgentRole::from_str("nonsense"), AgentRole::Worker);
        assert!(AgentRole::Orchestrator.is_orchestrator());
        assert!(!AgentRole::Worker.is_orchestrator());
        assert_eq!(AgentRole::default(), AgentRole::Worker);
    }

    #[test]
    fn agent_session_names_distinguish_workers_and_orchestrators() {
        let mut session = sample_session();
        assert_eq!(session.display_name(), "agent-branch");
        session.title = Some("Human title".to_string());
        assert_eq!(session.display_name(), "Human title");
        assert_eq!(session.mission_name(), "agent-branch");

        session.role = AgentRole::Orchestrator;
        assert_eq!(session.display_name(), "agent-branch");
        assert_eq!(session.mission_name(), "agent-branch");

        session.project_id = STARTING_PROJECT_ID.to_string();
        assert!(session.is_starting());
        assert_eq!(session.display_name(), "Human title");
        assert_eq!(session.mission_name(), "Human title");
        session.title = None;
        assert_eq!(session.display_name(), "agent-branch");
        assert_eq!(session.mission_name(), "agent-branch");
    }

    #[test]
    fn agent_session_tracks_started_providers_and_provider_session_ids() {
        let mut session = sample_session();
        let codex = ProviderKind::new("codex");
        let claude = ProviderKind::new("claude");
        assert!(!session.has_started_provider(&codex));
        assert!(session.mark_provider_started(&codex));
        assert!(!session.mark_provider_started(&codex));
        assert!(session.has_started_provider(&codex));
        assert!(!session.has_started_provider(&claude));
        assert_eq!(session.started_providers, vec!["codex".to_string()]);

        assert!(session.provider_session_id(&codex).is_none());
        assert!(!session.set_provider_session_id(&codex, "   ".to_string()));
        assert!(session.provider_session_id(&codex).is_none());
        assert!(session.set_provider_session_id(&codex, "session-a".to_string()));
        assert_eq!(session.provider_session_id(&codex), Some("session-a"));
        assert!(!session.set_provider_session_id(&codex, "session-a".to_string()));
        assert!(session.set_provider_session_id(&codex, "session-b".to_string()));
        assert_eq!(session.provider_session_id(&codex), Some("session-b"));

        session
            .provider_session_ids
            .insert("claude".to_string(), "  ".to_string());
        assert!(session.provider_session_id(&claude).is_none());
    }

    #[test]
    fn base_mode_round_trips_aliases_and_repo_requirements() {
        let modes = [
            (BaseMode::Leading, "leading", false),
            (BaseMode::Ref, "ref", false),
            (BaseMode::ParentHead, "parent-head", true),
            (BaseMode::ParentSnapshot, "parent-snapshot", true),
            (BaseMode::SiblingHead, "sibling-head", true),
        ];
        for (mode, text, same_repo) in modes {
            assert_eq!(mode.as_str(), text);
            assert_eq!(BaseMode::from_str(text), Some(mode));
            assert_eq!(mode.requires_same_repo(), same_repo);
        }
        for alias in ["project", "LEADING"] {
            assert_eq!(BaseMode::from_str(alias), Some(BaseMode::Leading));
        }
        for alias in ["branch", "commit", "ref"] {
            assert_eq!(BaseMode::from_str(alias), Some(BaseMode::Ref));
        }
        assert_eq!(
            BaseMode::from_str("parent_head"),
            Some(BaseMode::ParentHead)
        );
        assert_eq!(BaseMode::from_str("parent"), Some(BaseMode::ParentHead));
        assert_eq!(
            BaseMode::from_str("snapshot"),
            Some(BaseMode::ParentSnapshot)
        );
        assert_eq!(BaseMode::from_str("sibling"), Some(BaseMode::SiblingHead));
        assert_eq!(BaseMode::from_str("unknown"), None);
    }

    #[test]
    fn delegation_state_round_trips_and_classifies_lifecycle_groups() {
        let states = [
            DelegationState::Queued,
            DelegationState::Preparing,
            DelegationState::Starting,
            DelegationState::Resuming,
            DelegationState::Running,
            DelegationState::Completed,
            DelegationState::Failed,
            DelegationState::Blocked,
            DelegationState::Cancelled,
            DelegationState::Exited,
            DelegationState::Interrupted,
        ];
        for state in states {
            assert_eq!(DelegationState::from_str(state.as_str()), Some(state));
        }
        assert_eq!(DelegationState::from_str("bogus"), None);
        assert_eq!(DelegationState::from_str("Queued"), None);

        for active in [
            DelegationState::Queued,
            DelegationState::Preparing,
            DelegationState::Starting,
            DelegationState::Resuming,
            DelegationState::Running,
        ] {
            assert!(active.is_active());
            assert!(!active.is_wait_terminal());
        }
        for terminal in [
            DelegationState::Completed,
            DelegationState::Failed,
            DelegationState::Blocked,
            DelegationState::Cancelled,
            DelegationState::Exited,
            DelegationState::Interrupted,
        ] {
            assert!(!terminal.is_active());
            assert!(terminal.is_wait_terminal());
        }
        for resumable in [
            DelegationState::Completed,
            DelegationState::Failed,
            DelegationState::Blocked,
        ] {
            assert!(resumable.is_resumable());
        }
        for not_resumable in [
            DelegationState::Queued,
            DelegationState::Running,
            DelegationState::Cancelled,
            DelegationState::Exited,
            DelegationState::Interrupted,
        ] {
            assert!(!not_resumable.is_resumable());
        }
    }

    #[test]
    fn delegation_label_and_membership_helpers() {
        let mut delegation = sample_delegation();
        assert_eq!(delegation.label(), "Fix the thing");
        assert!(delegation.is_for_session("child-1"));
        assert!(!delegation.is_for_session("other"));

        delegation.title = "   ".to_string();
        assert_eq!(delegation.label(), "delegation-1");
        delegation.requested_name = Some("requested-name".to_string());
        assert_eq!(delegation.label(), "requested-name");

        delegation.child_session_id = None;
        assert!(!delegation.is_for_session("child-1"));
    }

    #[test]
    fn delegation_result_state_maps_status_strings() {
        let result = |status: &str| DelegationResult {
            result_id: String::new(),
            status: status.to_string(),
            summary: String::new(),
            details: String::new(),
            tests: Vec::new(),
            blockers: Vec::new(),
            suggested_followups: Vec::new(),
            artifacts: Vec::new(),
            reported_at: None,
        };
        assert_eq!(result("success").state(), DelegationState::Completed);
        assert_eq!(result("completed").state(), DelegationState::Completed);
        assert_eq!(result("blocked").state(), DelegationState::Blocked);
        assert_eq!(result("failed").state(), DelegationState::Failed);
        assert_eq!(result("anything").state(), DelegationState::Failed);
    }

    #[test]
    fn changed_file_delegates_branch_only_flag() {
        let file = ChangedFile {
            status: "M".to_string(),
            path: "src/lib.rs".to_string(),
            additions: 1,
            deletions: 2,
            binary: false,
            branch_only: false,
        };
        assert!(!file.is_branch_only());
        let branch_only = ChangedFile {
            branch_only: true,
            ..file
        };
        assert!(branch_only.is_branch_only());
    }
}
