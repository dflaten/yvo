use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::fs;
use std::io::stdout;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::Utc;
use crossterm::event::{
    self, DisableMouseCapture, Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use crossterm::{Command, execute};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::prelude::{Color, Modifier, Style};
use ratatui::symbols::border;
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Clear, List, ListItem, ListState, Paragraph, StatefulWidget, Widget, Wrap,
};
use uuid::Uuid;

use crate::clipboard::Clipboard;
use crate::config::{
    Config, MacroSurface, ProviderCommandConfig, YvoPaths, check_provider_available, ensure_config,
    save_config, validate_keys,
};
use crate::diff::SyntaxCache;
use crate::editor::DetectedEditor;
use crate::git;
use crate::ipc::{
    ControlCommand, ControlResponse, ControlServer, IncomingControlRequest, RelatedAgentInfo,
    SplitOutParams,
};
use crate::keybindings::{
    Action, BindingScope, HintContext, InteractiveBytePatterns, RuntimeBindings,
};
use crate::lockfile::SingleInstanceLock;
use crate::logger;
use crate::model::{
    AgentGroup, AgentSession, BaseMode, ChangedFile, CompanionTerminalStatus, Delegation,
    DelegationResult, DelegationState, LEGACY_STARTING_PROJECT_ID, Project, ProjectBranchStatus,
    ProviderKind, STARTING_PROJECT_ID, STARTING_PROJECT_NAME, SessionStatus, SessionSurface,
};
use crate::provider;
use crate::pty::PtyClient;
use crate::pty::TerminalSnapshot;
use crate::statusline::{StatusLine, StatusTone};
use crate::storage::SessionStore;
use crate::theme::Theme;

use text_input::TextInput;

const YVO_ENABLE_MOUSE_CAPTURE_SEQUENCE: &str = concat!(
    // Normal tracking: report button press/release and scroll events.
    "\x1b[?1000h",
    // Button-event tracking: report drag motion while a button is held.
    "\x1b[?1002h",
    // RXVT coordinates for terminals that still prefer them.
    "\x1b[?1015h",
    // SGR coordinates, preferred by crossterm and our raw input parser.
    "\x1b[?1006h",
);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct YvoEnableMouseCapture;

impl Command for YvoEnableMouseCapture {
    fn write_ansi(&self, f: &mut impl fmt::Write) -> fmt::Result {
        f.write_str(YVO_ENABLE_MOUSE_CAPTURE_SEQUENCE)
    }
}

pub struct App {
    pub(crate) config: Config,
    pub(crate) paths: YvoPaths,
    pub(crate) bindings: RuntimeBindings,
    pub(crate) session_store: SessionStore,
    pub(crate) projects: Vec<Project>,
    pub(crate) sessions: Vec<AgentSession>,
    /// Archived agent sessions retained for recovery. PR views include their
    /// associations so project and related-work history stays visible.
    pub(crate) archived_sessions: Vec<AgentSession>,
    pub(crate) groups: Vec<AgentGroup>,
    pub(crate) delegations: Vec<Delegation>,
    /// Delegations waiting for the single creation pipeline slot.
    pub(crate) delegation_queue: VecDeque<QueuedDelegation>,
    /// Prepared delegations waiting for an unrelated create to finish.
    pub(crate) pending_delegation_plans: VecDeque<SplitOutPlan>,
    /// request id -> delegation id for in-flight control requests.
    pub(crate) delegation_request_ids: HashMap<String, String>,
    pub(crate) staged_files: Vec<ChangedFile>,
    pub(crate) unstaged_files: Vec<ChangedFile>,
    pub(crate) selected_left: usize,
    pub(crate) left_section: LeftSection,
    pub(crate) left_search: TextInput,
    pub(crate) left_search_active: bool,
    /// Selection captured when the sidebar search opens, so `Esc` can put
    /// the cursor back where it was before the search started.
    pub(crate) left_search_origin: Option<LeftSelectionTarget>,
    pub(crate) selected_terminal_index: usize,
    pub(crate) right_section: RightSection,
    pub(crate) files_index: usize,
    pub(crate) files_search: TextInput,
    pub(crate) files_search_active: bool,
    pub(crate) commit_input: TextInput,
    pub(crate) left_width_pct: u16,
    pub(crate) right_width_pct: u16,
    pub(crate) terminal_pane_height_pct: u16,
    pub(crate) staged_pane_height_pct: u16,
    pub(crate) commit_pane_height_pct: u16,
    pub(crate) focus: FocusPane,
    pub(crate) center_mode: CenterMode,
    pub(crate) left_collapsed: bool,
    pub(crate) right_collapsed: bool,
    pub(crate) right_hidden: bool,
    pub(crate) resize_mode: bool,
    pub(crate) help_scroll: Option<u16>,
    pub(crate) last_help_height: u16,
    pub(crate) last_help_lines: u16,
    pub(crate) fullscreen_overlay: FullscreenOverlay,
    pub(crate) startup_log_viewer: Option<StartupLogViewer>,
    pub(crate) status: StatusLine,
    pub(crate) prompt: PromptState,
    pub(crate) input_target: InputTarget,
    pub(crate) session_surface: SessionSurface,
    pub(crate) clipboard: Clipboard,
    pub(crate) worker_tx: Sender<WorkerEvent>,
    pub(crate) worker_rx: Receiver<WorkerEvent>,
    pub(crate) control_rx: Option<Receiver<IncomingControlRequest>>,
    pub(crate) control_server: Option<ControlServer>,
    /// Responses waiting for a background split-out to finish, keyed by request id.
    pub(crate) pending_control_responses: HashMap<String, Sender<ControlResponse>>,
    pub(crate) split_out_in_flight: bool,
    /// True once a split-out request has actually entered the create-agent
    /// worker. Prepare/registration failures must not clear a normal create's
    /// in-flight flag.
    pub(crate) split_out_create_started: bool,
    pub(crate) pending_split_out: Option<SplitOutPlan>,
    pub(crate) providers: HashMap<String, PtyClient>,
    pub(crate) provider_session_discovery_cancellations: HashMap<String, Arc<AtomicBool>>,
    pub(crate) provider_session_discovery_lifetime: Arc<()>,
    /// When a provider swap happens while the agent's PTY is still running,
    /// the currently-spawned provider is pinned here so UI labels keep
    /// showing what's actually running until the user exits and relaunches
    /// the agent. Cleared whenever the PTY is torn down.
    pub(crate) running_provider_pins: HashMap<String, ProviderKind>,
    pub(crate) companion_terminals: HashMap<String, CompanionTerminal>,
    pub(crate) active_terminal_id: Option<String>,
    pub(crate) terminal_return_to_list: bool,
    pub(crate) terminal_counter: usize,
    pub(crate) create_agent_in_flight: bool,
    pub(crate) starting_conversion_in_flight: bool,
    pub(crate) agent_launches_in_flight: HashSet<String>,
    pub(crate) pulls_in_flight: HashSet<String>,
    pub(crate) rebases_in_flight: HashSet<String>,
    pub(crate) force_pushes_in_flight: HashSet<String>,
    pub(crate) resource_stats_in_flight: bool,
    pub(crate) worktree_cleanup_pending: usize,
    pub(crate) worktree_cleanup_removed: Vec<WorktreeCleanupCandidate>,
    pub(crate) worktree_cleanup_failed: Vec<WorktreeCleanupFailure>,
    pub(crate) worktree_cleanup_visible_candidates: usize,
    pub(crate) last_pty_size: (u16, u16),
    /// Tracks when each agent last received PTY data, for the streaming
    /// activity spinner in the left pane.
    pub(crate) last_pty_activity: HashMap<String, Instant>,
    pub(crate) prev_scrollback_offset: usize,
    pub(crate) show_diff_line_numbers: bool,
    pub(crate) last_diff_height: u16,
    pub(crate) last_diff_visual_lines: u16,
    pub(crate) last_diff_visual_map: Vec<usize>,
    pub(crate) diff_cursor: usize,
    pub(crate) diff_selection: Option<DiffSelectionState>,
    pub(crate) queued_diff_comments: Vec<QueuedDiffComment>,
    pub(crate) change_bases: HashMap<String, BranchChangeBase>,
    pub(crate) theme: Theme,
    pub(crate) tick_count: u64,
    /// Wall-clock reference for time-based animations (spinners). Using
    /// elapsed time instead of `tick_count` keeps animation speed constant
    /// regardless of how fast the event loop is running.
    pub(crate) start_time: Instant,
    pub(crate) readonly_nudge_tick: Option<u64>,
    pub(crate) watched_worktree: Arc<Mutex<Option<WatchedWorktree>>>,
    pub(crate) has_active_processes: Arc<AtomicBool>,
    pub(crate) collapsed_projects: HashSet<String>,
    pub(crate) left_items_cache: Vec<LeftItem>,
    pub(crate) mouse_layout: MouseLayoutState,
    pub(crate) overlay_layout: OverlayMouseLayoutState,
    pub(crate) mouse_drag: Option<ResizeDragState>,
    pub(crate) last_mouse_click: Option<RecentMouseClick>,
    /// Tracks an in-flight modal-button press: which button received
    /// mouse-down and whether the cursor is still inside it. Set on
    /// `MouseEventKind::Down(Left)` over a button, updated on `Drag`,
    /// cleared on `Up` (firing the button's action only when the cursor
    /// is still inside) and on any keystroke or modal-close event.
    pub(crate) pressed_button: Option<components::PressedButton>,
    pub(crate) interactive_patterns: InteractiveBytePatterns,
    pub(crate) raw_input_parser: crate::raw_input::RawInputParser,
    pub(crate) raw_input_buf: Vec<u8>,
    /// Separate buffer for scanning ExitInteractive during the loading phase.
    /// Kept independent of `raw_input_buf` so that suppressed keystrokes
    /// cannot leak into the first post-loading `process_raw_input_bytes` call.
    pub(crate) loading_input_buf: Vec<u8>,
    /// True while processing bytes between bracket-paste markers
    /// (`ESC[200~` … `ESC[201~`). Inside a paste, intercept matching is
    /// skipped so pasted text doesn't trigger keybindings.
    pub(crate) in_bracket_paste: bool,
    pub(crate) macro_bar: Option<MacroBarState>,
    /// Transient per-session delivery indicators for macros that target a
    /// pane other than the one that is currently visible.
    pub(crate) macro_deliveries: HashMap<String, MacroDelivery>,
    /// Macros waiting for an agent launch to finish before they can be sent.
    pub(crate) pending_macro_sends: Vec<PendingMacroSend>,
    /// A macro waiting for the Starting Point agent it triggered to launch.
    pub(crate) pending_starting_macro: Option<PendingStartingMacro>,
    pub(crate) sigwinch_flag: Arc<AtomicBool>,
    pub(crate) force_redraw: bool,
    pub(crate) welcome_tip_index: usize,
    /// Whether the ASCII logo was rendered in the previous frame.
    pub(crate) welcome_logo_visible: bool,
    /// The left-pane selection index when the logo last rendered a tip.
    pub(crate) welcome_tip_selection: usize,
    pub(crate) branch_sync_sessions: Arc<Mutex<Vec<BranchSyncEntry>>>,
    pub(crate) gh_status: crate::model::GhStatus,
    pub(crate) github_integration_enabled: bool,
    pub(crate) pr_banner_at_bottom: bool,
    /// Canonical PR data, keyed by repository identity + number.
    pub(crate) pull_requests: HashMap<crate::model::PrKey, crate::model::PrInfo>,
    /// PRs associated with each worktree session.
    pub(crate) pr_links: HashMap<String, Vec<crate::storage::StoredPrLink>>,
    /// Stack edges, keyed by child PR.
    pub(crate) pr_stacks: HashMap<crate::model::PrKey, crate::model::PrStackEdge>,
    /// Current PR per session, derived from `pr_links` for callers that only
    /// need the selected/current PR.
    pub(crate) pr_statuses: HashMap<String, crate::model::PrInfo>,
    pub(crate) pr_sync_sessions: Arc<Mutex<Vec<PrSyncEntry>>>,
    pub(crate) pr_sync_enabled: Arc<AtomicBool>,
    /// Guards against spawning more than one long-lived poller.
    pub(crate) pr_poller_running: Arc<AtomicBool>,
    /// Current poll interval in seconds, shared with the running poller so a
    /// config reload takes effect without restarting the thread.
    pub(crate) pr_poll_interval_secs: Arc<AtomicU64>,
    /// Timestamps of the last PR check per session, to avoid hammering on rapid
    /// state transitions.
    pub(crate) pr_last_checked: HashMap<String, Instant>,
    /// Base-branch PR lookups currently in flight, keyed by
    /// `(host, owner_repo, base_ref)`.
    pub(crate) pr_base_lookups: HashSet<(String, String, String)>,
    /// Last time an untracked base branch was checked, to avoid repeated
    /// lookups for branches that do not have a PR.
    pub(crate) pr_base_last_checked: HashMap<(String, String, String), Instant>,
    /// Row cursor inside the right-pane Pull Requests section.
    pub(crate) pr_index: usize,
    /// Session the PR row cursor was last initialized for.
    pub(crate) pr_section_session: Option<String>,
    /// File-system watcher for `.git/refs/heads/` directories. `None` if the
    /// watcher could not be created (graceful fallback to poll-only).
    pub(crate) refs_watcher: Option<Arc<Mutex<notify::RecommendedWatcher>>>,
    /// Maps watched refs directories back to session IDs so the refs watcher
    /// can route change events. A shared repository refs directory maps to
    /// every worktree session in that project.
    pub(crate) refs_watch_paths: HashMap<PathBuf, Vec<String>>,
    /// Session IDs spawned with resume args and the wall-clock time the resume
    /// attempt began. Used for one-shot fallbacks when resume exits quickly or
    /// hangs without rendering visible output.
    pub(crate) resume_fallback_candidates: HashMap<String, Instant>,
    /// Session IDs whose worktree is currently being removed by a background
    /// worker. Prevents duplicate delete requests from spawning a second
    /// worker while the first is still running; also drives the dimmed
    /// visual cue on the left pane row so the user can see the in-flight
    /// state.
    pub(crate) pending_deletions: HashSet<String>,
    /// Deleted sessions currently being restored, keyed by session ID with
    /// their owning project ID. Project removal must wait for these workers
    /// so a completion cannot recreate a session for a removed project.
    pub(crate) pending_restorations: HashMap<String, String>,
    /// Projects being removed from the workspace. Restores are rejected while
    /// this is set so a persistence worker cannot race a recovery worker.
    pub(crate) pending_project_removals: HashSet<String>,
    /// Maps session IDs to the exact Busy message set by
    /// `begin_delete_session`. Used by the worker event handler to decide
    /// whether the current status-line content was set by this deletion (and
    /// should be cleared) or by an unrelated operation (and should be left
    /// alone). Cleared per-session when the worker event arrives.
    pub(crate) deletion_busy_messages: HashMap<String, String>,
    /// Cached syntax highlighting resources shared across diff computations.
    pub(crate) syntax_cache: SyntaxCache,
    /// Reusable snapshot buffer to avoid per-frame allocation of terminal cells.
    pub(crate) snapshot_buf: TerminalSnapshot,
    /// ID of the provider that last populated `snapshot_buf`, used to detect
    /// agent switches and force a snapshot rebuild.
    last_snapshot_id: Option<String>,
    /// Active text selection in the terminal viewport, if any.
    pub(crate) terminal_selection: Option<TerminalSelection>,
    /// Text captured from the most recent completed agent output selection.
    pub(crate) terminal_selection_text: Option<String>,
    /// Active text selection in the startup command log output pane, if any.
    pub(crate) startup_log_selection: Option<TerminalSelection>,
    /// Exclusive lock held for the lifetime of this `App` so only one yvo
    /// instance runs against a given config directory. Released
    /// automatically on drop (including crashes), so there is nothing to
    /// clean up on exit.
    _single_instance_lock: SingleInstanceLock,
    /// Keeps test temp directories alive for the lifetime of a test `App`.
    #[cfg(test)]
    _test_tempdir: Option<tempfile::TempDir>,
}

/// Snapshot of session data shared with the branch-sync background worker.
#[derive(Clone, Debug)]
pub(crate) struct BranchSyncEntry {
    pub(crate) session_id: String,
    pub(crate) worktree_path: String,
    pub(crate) branch_name: String,
    pub(crate) base_ref: String,
    pub(crate) fetch_branch: String,
}

/// Snapshot of session data shared with the PR-sync background worker.
#[derive(Clone, Debug)]
pub(crate) struct PrSyncEntry {
    pub(crate) session_id: String,
    pub(crate) branch_name: String,
    pub(crate) worktree_path: String,
    /// If we already know a PR for this session, the worker can use `gh pr view`
    /// (works even after branch deletion) and skip terminal states (merged/closed).
    pub(crate) known_pr: Option<crate::model::PrInfo>,
    /// Whether the agent process has exited. Used to skip PR discovery calls
    /// for sessions that are both exited and in a terminal PR state — nobody
    /// is pushing to that branch anymore.
    pub(crate) agent_exited: bool,
}

/// Result of a background PR lookup. Kept distinct from `Option` so a
/// transient `gh` failure never looks like "this branch has no PR".
#[derive(Clone, Debug)]
pub(crate) enum PrLookup {
    Found(crate::model::PrInfo),
    NotFound {
        host: String,
        owner_repo: String,
        branch: String,
    },
    Unavailable(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FocusPane {
    Left,
    Center,
    Files,
}

impl FocusPane {
    pub(crate) fn next(self) -> Self {
        match self {
            Self::Left => Self::Center,
            Self::Center => Self::Files,
            Self::Files => Self::Left,
        }
    }

    pub(crate) fn previous(self) -> Self {
        match self {
            Self::Left => Self::Files,
            Self::Center => Self::Left,
            Self::Files => Self::Center,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RightSection {
    PullRequests,
    Unstaged,
    Staged,
    CommitInput,
}

impl RightSection {
    /// Returns the next section, or `None` to exit the pane.
    /// Pull Requests is the top section; Changes is the bottom section. Staged
    /// and commit state remain for legacy actions but are not focusable.
    pub(crate) fn next(self, has_prs: bool, _has_staged: bool) -> Option<Self> {
        match self {
            Self::PullRequests if has_prs => Some(Self::Unstaged),
            Self::PullRequests => None,
            Self::Unstaged => None,
            Self::Staged | Self::CommitInput => None,
        }
    }

    /// Returns the previous section, or `None` to exit the pane.
    pub(crate) fn previous(self, has_prs: bool) -> Option<Self> {
        match self {
            Self::Unstaged if has_prs => Some(Self::PullRequests),
            Self::Unstaged | Self::PullRequests => None,
            Self::Staged | Self::CommitInput => Some(Self::Unstaged),
        }
    }

    /// First section when entering the pane from the top.
    pub(crate) fn first(has_prs: bool) -> Self {
        if has_prs {
            Self::PullRequests
        } else {
            Self::Unstaged
        }
    }

    /// Last section when entering the pane from the bottom. Changes is always
    /// the bottom section.
    pub(crate) fn last(_has_staged: bool) -> Self {
        Self::Unstaged
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FullscreenOverlay {
    None,
    Agent,
    Terminal,
    StartupLog,
}

#[derive(Clone, Debug)]
pub(crate) enum CenterMode {
    Agent,
    Diff {
        lines: Arc<Vec<Line<'static>>>,
        meta: Arc<Vec<crate::diff::DiffLineMeta>>,
        scroll: u16,
        /// Display-column width of the gutter (0 when line numbers are off).
        gutter_width: usize,
        /// Source paths for re-generating the diff on setting changes.
        worktree_path: String,
        rel_path: String,
        base_ref: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DiffSelectionState {
    pub(crate) anchor: usize,
    pub(crate) cursor: usize,
    pub(crate) dragging: bool,
}

impl DiffSelectionState {
    pub(crate) fn ordered_range(&self) -> (usize, usize) {
        if self.anchor <= self.cursor {
            (self.anchor, self.cursor)
        } else {
            (self.cursor, self.anchor)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QueuedDiffComment {
    pub(crate) session_id: String,
    pub(crate) file_path: String,
    pub(crate) start_line: usize,
    pub(crate) end_line: usize,
    pub(crate) command: String,
    pub(crate) context: Vec<crate::diff::DiffLineMeta>,
}

#[derive(Clone, Debug)]
pub(crate) struct WatchedWorktree {
    pub(crate) session_id: String,
    pub(crate) path: PathBuf,
    /// Configured base ref from the project or delegation (branch name or commit).
    pub(crate) base_ref: String,
    /// Base branch to fetch from origin; empty for pinned delegation bases.
    pub(crate) fetch_branch: String,
}

/// Resolved comparison baseline for a branch's changes pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BranchChangeBase {
    /// Human-readable configured base name, e.g. `main` or a short commit SHA.
    pub(crate) base_label: String,
    /// Commit the branch diverged from; all file lists and diffs use this ref.
    pub(crate) fork_commit: String,
    /// Upstream ref used to detect new base-branch commits, e.g. `origin/main`.
    pub(crate) upstream_ref: String,
    /// Number of commits on `upstream_ref` that are not in `HEAD`.
    pub(crate) upstream_ahead: usize,
}

pub(crate) fn is_pinned_base_ref(base_ref: &str) -> bool {
    base_ref.len() >= 7 && base_ref.len() <= 64 && base_ref.chars().all(|ch| ch.is_ascii_hexdigit())
}

pub(crate) fn base_label_for_ref(base_ref: &str) -> String {
    if is_pinned_base_ref(base_ref) {
        base_ref.chars().take(7).collect()
    } else {
        base_ref.to_string()
    }
}

pub(crate) fn resolve_change_base_for_watched(
    path: &Path,
    base_ref: &str,
    fetch_branch: &str,
) -> anyhow::Result<BranchChangeBase> {
    let track_upstream = !fetch_branch.trim().is_empty();
    let upstream_ref = if track_upstream {
        git::preferred_rebase_base_ref(path, fetch_branch)
    } else {
        base_ref.to_string()
    };
    let fork_commit = git::merge_base(path, "HEAD", &upstream_ref)?
        .ok_or_else(|| anyhow::anyhow!("HEAD and {upstream_ref} have no common ancestor"))?;
    let upstream_ahead = if track_upstream {
        git::ahead_behind(path, "HEAD", &upstream_ref)?.1
    } else {
        0
    };
    Ok(BranchChangeBase {
        base_label: base_label_for_ref(base_ref),
        fork_commit,
        upstream_ref,
        upstream_ahead,
    })
}

pub(crate) fn branch_changes_for_watched(
    path: &Path,
    base_ref: &str,
    fetch_branch: &str,
) -> anyhow::Result<(BranchChangeBase, Vec<ChangedFile>, Vec<ChangedFile>)> {
    let change_base = resolve_change_base_for_watched(path, base_ref, fetch_branch)?;
    let (staged, unstaged) = git::changed_files_against_base(path, &change_base.fork_commit)?;
    Ok((change_base, staged, unstaged))
}

/// Result of a push after checking the remote branch first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PushOutcome {
    Pushed,
    /// The branch was rebased locally; a normal push would be rejected.
    NeedsForcePush {
        remote_ref: String,
    },
    /// The remote has commits that were never part of the local branch.
    Blocked {
        divergence: git::RemoteDivergence,
    },
    Failed(String),
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum KillableRuntimeKind {
    Agent,
    Terminal,
}

impl KillableRuntimeKind {
    pub(crate) fn noun(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Terminal => "terminal",
        }
    }

    pub(crate) fn badge(self) -> &'static str {
        match self {
            Self::Agent => "AGENT",
            Self::Terminal => "TERM",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum RuntimeTargetId {
    Agent(String),
    Terminal(String),
}

#[derive(Clone, Debug)]
pub(crate) struct KillableRuntime {
    pub(crate) id: RuntimeTargetId,
    pub(crate) kind: KillableRuntimeKind,
    pub(crate) label: String,
    pub(crate) context: String,
    pub(crate) search_text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KillRunningAction {
    Hovered,
    Selected,
    Visible,
}

impl KillRunningAction {
    pub(crate) fn button_label(self) -> &'static str {
        match self {
            Self::Hovered => "Kill Hovered",
            Self::Selected => "Kill Selected",
            Self::Visible => "Kill Visible",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KillRunningFooterAction {
    Cancel,
    Hovered,
    Selected,
    Visible,
}

impl KillRunningFooterAction {
    pub(crate) fn button_label(self) -> &'static str {
        match self {
            Self::Cancel => "Cancel",
            Self::Hovered => KillRunningAction::Hovered.button_label(),
            Self::Selected => KillRunningAction::Selected.button_label(),
            Self::Visible => KillRunningAction::Visible.button_label(),
        }
    }

    pub(crate) fn action(self) -> Option<KillRunningAction> {
        match self {
            Self::Cancel => None,
            Self::Hovered => Some(KillRunningAction::Hovered),
            Self::Selected => Some(KillRunningAction::Selected),
            Self::Visible => Some(KillRunningAction::Visible),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KillRunningFocus {
    List,
    Footer(KillRunningFooterAction),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChangeAgentProviderFocus {
    List,
    Cancel,
    Apply,
}

#[derive(Clone, Debug)]
pub(crate) struct KillRunningPrompt {
    pub(crate) runtimes: Vec<KillableRuntime>,
    pub(crate) filter: TextInput,
    pub(crate) searching: bool,
    pub(crate) hovered_visible_index: usize,
    pub(crate) selected_ids: HashSet<RuntimeTargetId>,
    pub(crate) focus: KillRunningFocus,
}

#[derive(Clone, Debug)]
pub(crate) struct ChangeAgentProviderOption {
    pub(crate) provider: ProviderKind,
    /// True when this provider's config has `resume_args`. Providers
    /// without resume support (e.g. Copilot CLI) always start fresh.
    pub(crate) supports_resume: bool,
    /// True when `supports_resume` AND this provider has been launched on
    /// this worktree before, so the next launch will actually resume.
    pub(crate) resume_available: bool,
    pub(crate) is_current: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ChangeAgentProviderPrompt {
    pub(crate) session_id: String,
    pub(crate) session_label: String,
    pub(crate) worktree_path: String,
    pub(crate) options: Vec<ChangeAgentProviderOption>,
    pub(crate) selected: usize,
    pub(crate) focus: ChangeAgentProviderFocus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChangeDefaultProviderFocus {
    List,
    Cancel,
    Apply,
}

#[derive(Clone, Debug)]
pub(crate) struct ChangeDefaultProviderOption {
    pub(crate) provider: ProviderKind,
    pub(crate) is_current: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ChangeDefaultProviderPrompt {
    pub(crate) current: ProviderKind,
    pub(crate) options: Vec<ChangeDefaultProviderOption>,
    pub(crate) selected: usize,
    pub(crate) focus: ChangeDefaultProviderFocus,
}

#[derive(Clone, Debug)]
pub(crate) struct ChangeProjectDefaultProviderOption {
    pub(crate) provider: Option<ProviderKind>,
    pub(crate) is_current: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ChangeProjectDefaultProviderPrompt {
    pub(crate) project_id: String,
    pub(crate) project_name: String,
    pub(crate) current: ProviderKind,
    pub(crate) global_default: ProviderKind,
    pub(crate) inherits_global_default: bool,
    pub(crate) options: Vec<ChangeProjectDefaultProviderOption>,
    pub(crate) selected: usize,
    pub(crate) focus: ChangeDefaultProviderFocus,
}

#[derive(Clone, Debug)]
pub(crate) struct ChangeThemePrompt {
    pub(crate) options: Vec<crate::theme::ThemeListing>,
    pub(crate) selected: usize,
    pub(crate) current: String,
}

#[derive(Clone, Debug)]
pub(crate) struct StartupCommandLogPrompt {
    pub(crate) scope_label: String,
    pub(crate) entries: Vec<crate::startup::StartupCommandLogEntry>,
    pub(crate) selected: usize,
    pub(crate) filter: TextInput,
    pub(crate) searching: bool,
    pub(crate) content: String,
    pub(crate) scroll_offset: u16,
}

#[derive(Clone, Debug)]
pub(crate) struct StartupLogViewer {
    pub(crate) scope_label: String,
    pub(crate) path: Option<PathBuf>,
    pub(crate) display_name: String,
    pub(crate) content: String,
    pub(crate) scroll_offset: u16,
    pub(crate) search: TextInput,
    pub(crate) searching: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ProjectWorktreeEntry {
    pub(crate) path: PathBuf,
    pub(crate) branch_name: String,
    pub(crate) is_managed_by_yvo: bool,
    pub(crate) existing_session_id: Option<String>,
    pub(crate) is_external: bool,
    pub(crate) is_project_checkout: bool,
    pub(crate) is_selectable: bool,
}

impl ProjectWorktreeEntry {
    pub(crate) fn display_name(&self) -> String {
        self.path
            .file_name()
            .and_then(|part| part.to_str())
            .map(str::to_string)
            .unwrap_or_else(|| self.path.display().to_string())
    }
}

#[derive(Clone, Debug)]
pub(crate) enum ProjectWorktreeVisualRow {
    Header(&'static str),
    Empty(String),
    Entry(usize),
}

#[derive(Clone, Debug)]
pub(crate) struct PickProjectWorktreePrompt {
    pub(crate) project: Project,
    pub(crate) entries: Vec<ProjectWorktreeEntry>,
    pub(crate) filter: TextInput,
    pub(crate) loading: bool,
    pub(crate) selected: Option<usize>,
    pub(crate) error: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct RecoverDeletedAgentPrompt {
    pub(crate) entries: Vec<crate::storage::DeletedAgentSession>,
    pub(crate) filter: TextInput,
    pub(crate) loading: bool,
    pub(crate) selected: Option<usize>,
    pub(crate) error: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct ConfirmKillRunningPrompt {
    pub(crate) previous: KillRunningPrompt,
    pub(crate) action: KillRunningAction,
    pub(crate) target_ids: Vec<RuntimeTargetId>,
    pub(crate) confirm_selected: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConfigReloadFailedFocus {
    Close,
    Apply,
    Checkbox,
}

/// Which button has focus in the Delete Agent confirmation modal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeleteAgentFocus {
    Cancel,
    Delete,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorktreeCleanupCandidate {
    pub(crate) session_ids: Vec<String>,
    pub(crate) project_id: String,
    pub(crate) project_name: String,
    pub(crate) branch_name: String,
    pub(crate) worktree_path: String,
    pub(crate) last_commit_at: chrono::DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorktreeCleanupFailure {
    pub(crate) candidate: WorktreeCleanupCandidate,
    pub(crate) message: String,
}

/// Which selectable element has focus in the Non-Default Branch confirmation
/// modal. `Checkbox` is only reachable when `BranchWarningKind::Known` — the
/// heuristic path has no checkbox to focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConfirmNonDefaultBranchFocus {
    Cancel,
    Add,
    Checkbox,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NameNewAgentFocus {
    Input,
    OrchestratorCheckbox,
    RandomizedNameCheckbox,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PullRequestLookup {
    pub(crate) host: String,
    pub(crate) owner_repo: String,
    pub(crate) number: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct ResolvedPullRequest {
    pub(crate) project: Project,
    pub(crate) host: String,
    pub(crate) owner_repo: String,
    pub(crate) number: u64,
    pub(crate) title: String,
    pub(crate) state: String,
    pub(crate) head_ref_name: String,
    pub(crate) base_ref_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PullRequestPromptPurpose {
    NewAgent,
    LinkStackParent { child: crate::model::PrKey },
}

#[derive(Clone, Debug)]
pub(crate) enum PromptState {
    None,
    Command {
        input: TextInput,
        selected: usize,
    },
    BrowseProjects {
        current_dir: PathBuf,
        entries: Vec<BrowserEntry>,
        loading: bool,
        selected: usize,
        filter: TextInput,
        searching: bool,
        editing_path: bool,
        path_input: TextInput,
        tab_completions: Vec<String>,
        tab_index: usize,
    },
    AddProjectFailed {
        message: String,
        return_prompt: Box<PromptState>,
    },
    ChangeAgentProvider(ChangeAgentProviderPrompt),
    ChangeDefaultProvider(ChangeDefaultProviderPrompt),
    ChangeProjectDefaultProvider(ChangeProjectDefaultProviderPrompt),
    ChangeTheme(ChangeThemePrompt),
    ConfigureStartupCommand {
        project_id: String,
        project_name: String,
        input: TextInput,
    },
    ConfigureProjectEnv {
        project_id: String,
        project_name: String,
        input: TextInput,
    },
    ConfigureGlobalEnv {
        project_name: String,
        input: TextInput,
    },
    DiffCommentInput {
        session_id: String,
        file_path: String,
        start_line: usize,
        end_line: usize,
        context: Vec<crate::diff::DiffLineMeta>,
        input: TextInput,
    },
    #[allow(dead_code)]
    StartupCommandLogs(StartupCommandLogPrompt),
    PickProjectWorktree(PickProjectWorktreePrompt),
    RecoverDeletedAgent(RecoverDeletedAgentPrompt),
    KillRunning(KillRunningPrompt),
    ConfirmKillRunning(ConfirmKillRunningPrompt),
    ConfigReloadFailed {
        error: String,
        recover_old_config: bool,
        focus: ConfigReloadFailedFocus,
    },
    ConfirmDeleteAgent {
        session_id: String,
        branch_name: String,
        focus: DeleteAgentFocus,
    },
    ConfirmWorktreeCleanup {
        candidates: Vec<WorktreeCleanupCandidate>,
        selected: Vec<bool>,
        cursor: usize,
        scroll_offset: u16,
    },
    WorktreeCleanupStart,
    WorktreeCleanupSummary {
        removed: Vec<WorktreeCleanupCandidate>,
        failed: Vec<WorktreeCleanupFailure>,
        scroll_offset: u16,
    },
    ConfirmDeleteTerminal {
        terminal_id: String,
        terminal_label: String,
        confirm_selected: bool, // false = Cancel (default), true = Delete
    },
    ConfirmQuit {
        agent_count: usize,
        terminal_count: usize,
        confirm_selected: bool, // false = Cancel (default), true = Quit
    },
    ConfirmDiscardFile {
        file_path: String,
        is_untracked: bool,
        confirm_selected: bool, // false = Cancel (default), true = Discard
    },
    RenameSession {
        session_id: String,
        input: TextInput,
        rename_branch: bool,
    },
    PromoteStartingPoint {
        session_id: String,
        session_label: String,
        input: TextInput,
    },
    PickStartingProject {
        session_id: String,
        session_label: String,
        projects: Vec<Project>,
        selected: usize,
        filter: TextInput,
    },
    PullRequestInput {
        project: Project,
        input: TextInput,
        purpose: PullRequestPromptPurpose,
    },
    NameNewAgent {
        request: CreateAgentRequest,
        input: TextInput,
        role: crate::model::AgentRole,
        randomize_name: bool,
        randomized_name: Option<String>,
        focus: NameNewAgentFocus,
        /// Set when a Starting Point macro opened this prompt to ask for the
        /// new agent's name. Moved into `App::pending_starting_macro` only
        /// after the user confirms, so cancelling the prompt drops the macro.
        pending_macro: Option<PendingStartingMacro>,
    },
    PickEditor {
        session_label: String,
        worktree_path: String,
        editors: Vec<DetectedEditor>,
        selected: usize,
    },
    EditMacros {
        entries: Vec<MacroEditorEntry>,
        selected: usize,
        editing: Option<MacroEditState>,
        pending_delete: Option<PendingMacroDelete>,
    },
    ConfirmNonDefaultBranch {
        action: NonDefaultBranchAction,
        current_branch: String,
        kind: BranchWarningKind,
        focus: ConfirmNonDefaultBranchFocus,
        /// When true and `kind == Known`, yvo runs `git switch
        /// <default_branch>` in the source repo before registering the project.
        /// Ignored for `BranchWarningKind::Heuristic` because we can't
        /// confidently identify the target.
        checkout_default: bool,
    },
    ConfirmUseExistingBranch {
        request: CreateAgentRequest,
        branch_name: String,
        location: crate::git::BranchLocation,
        role: crate::model::AgentRole,
        confirm_selected: bool, // false = Cancel (default), true = Use Existing
    },
    DebugInput {
        lines: Vec<Line<'static>>,
        scroll_offset: u16,
    },
    ResourceMonitor {
        rows: Vec<ResourceStats>,
        scroll_offset: u16,
        selected_row: usize,
        expanded: HashSet<u32>,
        last_refresh: Instant,
        first_sample: bool,
    },
}

#[derive(Clone, Debug)]
pub(crate) enum BranchWarningKind {
    /// We resolved `origin/HEAD` and know the default branch for certain.
    Known { default_branch: String },
    /// `origin/HEAD` unavailable; current branch is not `main` or `master`.
    Heuristic,
}

pub(crate) fn branch_warning_kind(path: &Path, branch: &str) -> Option<BranchWarningKind> {
    match git::remote_default_branch(path) {
        Some(default) if default != branch => Some(BranchWarningKind::Known {
            default_branch: default,
        }),
        Some(_) => None,
        None if branch != "main" && branch != "master" => Some(BranchWarningKind::Heuristic),
        None => None,
    }
}

pub(crate) fn branch_status_from_warning(
    warning_kind: Option<&BranchWarningKind>,
) -> ProjectBranchStatus {
    match warning_kind {
        Some(_) => ProjectBranchStatus::NotLeading,
        None => ProjectBranchStatus::Leading,
    }
}

pub(crate) fn leading_branch_for_project(path: &Path, current_branch: &str) -> String {
    match git::remote_default_branch(path) {
        Some(default) => default,
        None => current_branch.to_string(),
    }
}

#[derive(Clone, Debug)]
pub(crate) enum NonDefaultBranchAction {
    AddProject {
        path: String,
        name: String,
        leading_branch: String,
    },
    CheckoutProjectDefault {
        project: Project,
    },
}

impl NonDefaultBranchAction {
    pub(crate) fn repo_path(&self) -> &str {
        match self {
            Self::AddProject { path, .. } => path,
            Self::CheckoutProjectDefault { project } => &project.path,
        }
    }

    pub(crate) fn allows_add_anyway(&self) -> bool {
        matches!(self, Self::AddProject { .. })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CreateAgentBranchInspection {
    pub(crate) current_branch: String,
    pub(crate) leading_branch: String,
}

#[derive(Clone, Debug)]
pub(crate) struct ProcessInfo {
    pub(crate) name: String,
    pub(crate) pid: u32,
    pub(crate) cpu_percent: f32,
    pub(crate) rss_bytes: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct ResourceStats {
    pub(crate) label: String,
    pub(crate) pid: Option<u32>,
    pub(crate) cpu_percent: f32,
    pub(crate) rss_bytes: u64,
    pub(crate) process_count: usize,
    pub(crate) children: Vec<ProcessInfo>,
}

#[derive(Clone, Debug)]
pub(crate) enum VisualRow {
    /// Index into the `ResourceStats` rows vec.
    Parent(usize),
    /// (parent row index, child index within that parent's `children`).
    Child(usize, usize),
}

pub(crate) fn build_visual_rows(rows: &[ResourceStats], expanded: &HashSet<u32>) -> Vec<VisualRow> {
    let mut visual = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        visual.push(VisualRow::Parent(i));
        if let Some(pid) = row.pid
            && expanded.contains(&pid)
        {
            for (j, _) in row.children.iter().enumerate() {
                visual.push(VisualRow::Child(i, j));
            }
        }
    }
    visual
}

pub(crate) fn project_worktree_visual_rows(
    entries: &[ProjectWorktreeEntry],
    loading: bool,
    error: Option<&str>,
    filter: &str,
) -> Vec<ProjectWorktreeVisualRow> {
    if loading {
        return vec![ProjectWorktreeVisualRow::Empty(
            "Loading project worktrees...".to_string(),
        )];
    }
    if let Some(error) = error {
        return vec![ProjectWorktreeVisualRow::Empty(format!(
            "Could not load worktrees: {error}"
        ))];
    }

    let matches = entries
        .iter()
        .map(|entry| project_worktree_matches_filter(entry, filter))
        .collect::<Vec<_>>();
    let available = entries
        .iter()
        .enumerate()
        .filter(|(index, entry)| matches[*index] && entry.is_selectable)
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let disabled = entries
        .iter()
        .enumerate()
        .filter(|(index, entry)| {
            matches[*index] && !entry.is_selectable && !entry.is_project_checkout
        })
        .map(|(index, _)| index)
        .collect::<Vec<_>>();

    let mut rows = Vec::new();
    rows.push(ProjectWorktreeVisualRow::Header("Available Worktrees"));
    if available.is_empty() {
        let message = if filter.trim().is_empty() {
            "No available worktrees. Worktrees that already have agents are shown below."
        } else {
            "No available worktrees match this search."
        };
        rows.push(ProjectWorktreeVisualRow::Empty(message.to_string()));
    } else {
        rows.extend(available.into_iter().map(ProjectWorktreeVisualRow::Entry));
    }
    if !disabled.is_empty() {
        rows.push(ProjectWorktreeVisualRow::Header("Already Has Agent"));
        rows.extend(disabled.into_iter().map(ProjectWorktreeVisualRow::Entry));
    }
    rows
}

pub(crate) fn project_worktree_matches_filter(entry: &ProjectWorktreeEntry, filter: &str) -> bool {
    let needle = filter.trim();
    if needle.is_empty() {
        return true;
    }

    let candidates = [
        entry.display_name(),
        entry.branch_name.clone(),
        entry.path.display().to_string(),
    ];
    candidates
        .iter()
        .any(|candidate| fuzzy_subsequence_match(candidate, needle))
}

pub(crate) fn fuzzy_subsequence_match(candidate: &str, needle: &str) -> bool {
    let mut chars = candidate.chars().flat_map(char::to_lowercase);
    needle
        .chars()
        .flat_map(char::to_lowercase)
        .all(|needle_ch| chars.by_ref().any(|candidate_ch| candidate_ch == needle_ch))
}

pub(crate) fn selectable_project_worktree_indices_for_filter(
    entries: &[ProjectWorktreeEntry],
    filter: &str,
) -> Vec<usize> {
    entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            (entry.is_selectable && project_worktree_matches_filter(entry, filter)).then_some(index)
        })
        .collect()
}

pub(crate) fn deleted_agent_matches_filter(
    entry: &crate::storage::DeletedAgentSession,
    filter: &str,
) -> bool {
    let needle = filter.trim();
    needle.is_empty()
        || [
            entry.session.title.as_deref().unwrap_or_default(),
            entry.session.branch_name.as_str(),
            entry.session.provider.as_str(),
            entry.session.project_path.as_deref().unwrap_or_default(),
            entry.session.worktree_path.as_str(),
        ]
        .iter()
        .any(|candidate| fuzzy_subsequence_match(candidate, needle))
}

pub(crate) fn deleted_agent_indices_for_filter(
    entries: &[crate::storage::DeletedAgentSession],
    filter: &str,
) -> Vec<usize> {
    entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| deleted_agent_matches_filter(entry, filter).then_some(index))
        .collect()
}

fn canonical_or_original(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

pub(crate) fn classify_project_worktrees(
    project: &Project,
    paths: &YvoPaths,
    sessions: &[AgentSession],
    worktrees: Vec<git::GitWorktree>,
) -> Vec<ProjectWorktreeEntry> {
    let managed_project_root = paths.worktrees_root.join(&project.name);
    let project_checkout_path = canonical_or_original(Path::new(&project.path));
    let session_by_path = sessions
        .iter()
        .map(|session| {
            (
                canonical_or_original(Path::new(&session.worktree_path)),
                session.id.clone(),
            )
        })
        .collect::<HashMap<_, _>>();

    let mut entries = worktrees
        .into_iter()
        .map(|worktree| {
            let canonical_path = canonical_or_original(&worktree.path);
            let existing_session_id = session_by_path.get(&canonical_path).cloned();
            let is_project_checkout = canonical_path == project_checkout_path;
            let is_managed_by_yvo = git::is_under(&managed_project_root, &worktree.path);
            let is_external = !is_managed_by_yvo;
            let is_selectable = existing_session_id.is_none() && !is_project_checkout;
            ProjectWorktreeEntry {
                path: canonical_path,
                branch_name: worktree.label(),
                is_managed_by_yvo,
                existing_session_id,
                is_external,
                is_project_checkout,
                is_selectable,
            }
        })
        .collect::<Vec<_>>();

    entries.sort_by(|a, b| {
        a.is_selectable
            .cmp(&b.is_selectable)
            .reverse()
            .then_with(|| a.is_project_checkout.cmp(&b.is_project_checkout))
            .then_with(|| {
                a.branch_name
                    .to_lowercase()
                    .cmp(&b.branch_name.to_lowercase())
            })
            .then_with(|| a.path.cmp(&b.path))
    });
    entries
}

#[derive(Clone, Debug)]
pub(crate) struct MacroBarState {
    pub(crate) input: TextInput,
    pub(crate) selected: usize,
    pub(crate) previous_input_target: InputTarget,
}

#[derive(Clone, Debug)]
pub(crate) struct MacroEditState {
    pub(crate) id: Option<String>,
    pub(crate) name_input: TextInput,
    pub(crate) description_input: TextInput,
    pub(crate) text_input: TextInput,
    pub(crate) surface: MacroSurface,
    pub(crate) submit: bool,
    pub(crate) focus_on_launch: Option<bool>,
    pub(crate) ask_name: bool,
    pub(crate) stage: MacroEditStage,
}

#[derive(Clone, Debug)]
pub(crate) struct MacroEditorEntry {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) text: String,
    pub(crate) surface: MacroSurface,
    pub(crate) submit: bool,
    pub(crate) focus_on_launch: Option<bool>,
    pub(crate) ask_name: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct PendingMacroSend {
    pub(crate) session_id: String,
    pub(crate) macro_name: String,
    pub(crate) payload: Vec<u8>,
    pub(crate) submit: bool,
    pub(crate) focus_on_ready: bool,
    pub(crate) queued_at: Instant,
    pub(crate) ready_at: Option<Instant>,
}

#[derive(Clone, Debug)]
pub(crate) struct PendingStartingMacro {
    pub(crate) macro_name: String,
    pub(crate) payload: Vec<u8>,
    pub(crate) submit: bool,
    pub(crate) focus_on_ready: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MacroDeliveryState {
    Queued,
    Sent,
}

#[derive(Clone, Debug)]
pub(crate) struct MacroDelivery {
    pub(crate) terminal_id: Option<String>,
    pub(crate) target: SessionSurface,
    pub(crate) state: MacroDeliveryState,
    pub(crate) updated_at: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MacroEditStage {
    Name,
    Description,
    Text,
}

#[derive(Clone, Debug)]
pub(crate) struct PendingMacroDelete {
    pub(crate) name: String,
    pub(crate) confirm_selected: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct BrowserEntry {
    pub(crate) path: PathBuf,
    pub(crate) label: String,
    pub(crate) is_git_repo: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InputTarget {
    None,
    Agent,
    Terminal,
    CommitMessage,
    StartupCommand,
}

#[derive(Clone, Copy)]
pub(crate) enum ScrollDirection {
    Up,
    Down,
}

/// A position within the terminal grid (0-based row and column).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TermGridPos {
    pub row: u16,
    pub col: u16,
}

/// Active text selection in the terminal viewport.
#[derive(Clone, Debug)]
pub(crate) struct TerminalSelection {
    /// Where the drag started (anchor). Fixed during drag.
    pub anchor: TermGridPos,
    /// Current end of selection. Moves during drag.
    pub end: TermGridPos,
    /// True while the mouse button is held (still dragging).
    pub dragging: bool,
}

impl TerminalSelection {
    /// Returns (start, end) in reading order (top-left to bottom-right).
    pub fn ordered(&self) -> (TermGridPos, TermGridPos) {
        if self.anchor.row < self.end.row
            || (self.anchor.row == self.end.row && self.anchor.col <= self.end.col)
        {
            (self.anchor, self.end)
        } else {
            (self.end, self.anchor)
        }
    }

    /// Returns true if the given (row, col) is within the selection.
    /// Uses line-based (not rectangular) selection semantics.
    pub fn contains(&self, row: u16, col: u16) -> bool {
        let (start, end) = self.ordered();
        if row < start.row || row > end.row {
            return false;
        }
        if start.row == end.row {
            return col >= start.col && col <= end.col;
        }
        if row == start.row {
            return col >= start.col;
        }
        if row == end.row {
            return col <= end.col;
        }
        true // middle rows are fully selected
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct MouseLayoutState {
    pub(crate) body: Rect,
    pub(crate) left: Rect,
    pub(crate) center: Rect,
    pub(crate) right: Rect,
    pub(crate) left_list: Rect,
    /// Index of the first row visible in the projects list, used to map mouse
    /// clicks back to items when the list is scrolled.
    pub(crate) left_list_offset: usize,
    pub(crate) terminal_list: Rect,
    pub(crate) agent_term: Option<Rect>,
    pub(crate) pr_list: Option<Rect>,
    pub(crate) pr_list_offset: usize,
    pub(crate) unstaged_list: Option<Rect>,
    pub(crate) staged_list: Option<Rect>,
    pub(crate) commit_area: Option<Rect>,
    pub(crate) commit_text_area: Option<Rect>,
}

impl MouseLayoutState {
    pub(crate) fn reset(&mut self, body: Rect, left: Rect, center: Rect, right: Rect) {
        self.body = body;
        self.left = left;
        self.center = center;
        self.right = right;
        self.left_list = Rect::default();
        self.left_list_offset = 0;
        self.terminal_list = Rect::default();
        self.agent_term = None;
        self.pr_list = None;
        self.pr_list_offset = 0;
        self.unstaged_list = None;
        self.staged_list = None;
        self.commit_area = None;
        self.commit_text_area = None;
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct OverlayMouseLayoutState {
    pub(crate) active: OverlayMouseLayout,
}

impl OverlayMouseLayoutState {
    pub(crate) fn reset(&mut self) {
        self.active = OverlayMouseLayout::None;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OverlayCheckboxId {
    RenameSessionBranch,
    NonDefaultBranchCheckoutDefault,
    NameNewAgentOrchestrator,
    NameNewAgentRandomizedPetName,
    ConfigReloadRecoverOldConfig,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OverlayCheckbox {
    pub(crate) id: OverlayCheckboxId,
    pub(crate) rect: Rect,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) enum OverlayMouseLayout {
    #[default]
    None,
    Help,
    Command {
        input: Rect,
        list: Rect,
        items: usize,
        offset: usize,
    },
    BrowseProjects {
        input: Option<Rect>,
        list: Rect,
        items: usize,
        offset: usize,
    },
    AddProjectFailed {
        ok_button: Rect,
    },
    ChangeAgentProvider {
        list: Rect,
        items: usize,
        offset: usize,
        cancel_button: Rect,
        apply_button: Rect,
    },
    ChangeDefaultProvider {
        list: Rect,
        items: usize,
        offset: usize,
        cancel_button: Rect,
        apply_button: Rect,
    },
    ChangeProjectDefaultProvider {
        list: Rect,
        items: usize,
        offset: usize,
        cancel_button: Rect,
        apply_button: Rect,
    },
    PickEditor {
        list: Rect,
        items: usize,
        offset: usize,
    },
    PickProjectWorktree {
        list: Rect,
        items: usize,
        offset: usize,
    },
    ChangeTheme {
        list: Rect,
        items: usize,
        offset: usize,
    },
    ResourceMonitor {
        list: Rect,
        items: usize,
        offset: usize,
    },
    StartupCommandLogs {
        area: Rect,
        list: Rect,
        body: Rect,
        items: usize,
        offset: usize,
        close_button: Rect,
    },
    ConfigureStartupCommand {
        input: Rect,
    },
    KillRunning {
        input: Option<Rect>,
        list: Rect,
        items: usize,
        offset: usize,
        cancel_button: Rect,
        hovered_button: Rect,
        selected_button: Rect,
        visible_button: Rect,
    },
    ConfirmKillRunning {
        cancel_button: Rect,
        kill_button: Rect,
    },
    ConfirmDeleteAgent {
        cancel_button: Rect,
        delete_button: Rect,
    },
    ConfirmDeleteTerminal {
        cancel_button: Rect,
        delete_button: Rect,
    },
    ConfirmDeleteMacro {
        cancel_button: Rect,
        delete_button: Rect,
    },
    ConfirmQuit {
        cancel_button: Rect,
        quit_button: Rect,
    },
    ConfirmDiscardFile {
        cancel_button: Rect,
        discard_button: Rect,
    },
    ConfirmNonDefaultBranch {
        cancel_button: Rect,
        add_button: Rect,
        checkbox: Option<OverlayCheckbox>,
    },
    ConfirmUseExistingBranch {
        cancel_button: Rect,
        use_button: Rect,
    },
    ConfigReloadFailed {
        close_button: Rect,
        apply_button: Rect,
        checkbox: OverlayCheckbox,
    },
    RenameSession {
        input: Rect,
        checkbox: Option<OverlayCheckbox>,
    },
    NameNewAgent {
        input: Rect,
        orchestrator_checkbox: Option<OverlayCheckbox>,
        checkbox: Option<OverlayCheckbox>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)]
pub(crate) enum ResizeDragState {
    LeftDivider,
    RightDivider,
    TerminalDivider,
    StagedDivider,
    CommitDivider,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MouseClickTarget {
    LeftPane,
    CenterPane,
    UnstagedPane,
    StagedPane,
    PullRequestsPane,
    CommandPalette,
    StartupCommandInput,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct RecentMouseClick {
    pub(crate) target: MouseClickTarget,
    pub(crate) item_index: Option<usize>,
    pub(crate) at: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LeftSection {
    Projects,
    Terminals,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LeftItem {
    Project(usize),
    Session(usize),
    /// A delegation that does not have a child session yet. Active entries
    /// keep their group visible so queued work can be seen without a separate
    /// right-pane section. The row is not selectable until the child session
    /// exists.
    Delegation(usize),
    EmptyProjectsSpacer,
    EmptyProjectsSeparator,
    RelatedSeparator,
    RelatedGroupLabel(usize),
    StartingHeader,
    /// The single create row shown when Starting Point has no agents.
    StartingEmpty,
    StartingSeparator,
}

impl LeftItem {
    pub(crate) fn is_selectable(self) -> bool {
        matches!(
            self,
            LeftItem::Project(_)
                | LeftItem::Session(_)
                | LeftItem::StartingHeader
                | LeftItem::StartingEmpty
        )
    }
}

/// A stable identity for the row selected in the left pane.
///
/// The left pane stores its selection as an index into the rendered item
/// list, but that index shifts whenever the list is rebuilt (a background
/// worker refreshing sessions, a filter narrowing the tree, ...). Keeping
/// the identity around lets the selection survive those rebuilds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LeftSelectionTarget {
    /// A regular project, identified by its project id.
    Project(String),
    /// An agent session, identified by its session id.
    Session(String),
    /// The built-in Starting Point workspace header.
    Starting,
}

#[cfg(test)]
pub(crate) fn build_left_items(
    projects: &[Project],
    sessions: &[AgentSession],
    groups: &[AgentGroup],
    collapsed_projects: &HashSet<String>,
    empty_project_separator_min_projects: u16,
) -> Vec<LeftItem> {
    build_left_items_with_delegations(
        projects,
        sessions,
        groups,
        &[],
        collapsed_projects,
        empty_project_separator_min_projects,
    )
}

pub(crate) fn build_left_items_with_delegations(
    projects: &[Project],
    sessions: &[AgentSession],
    groups: &[AgentGroup],
    delegations: &[Delegation],
    collapsed_projects: &HashSet<String>,
    empty_project_separator_min_projects: u16,
) -> Vec<LeftItem> {
    let project_count = projects
        .iter()
        .filter(|project| !project.is_starting())
        .count();
    let split_empty_projects = empty_project_separator_min_projects > 0
        && project_count >= usize::from(empty_project_separator_min_projects);
    let related_groups = related_group_indices_with_pending(groups, sessions, delegations);
    let related_group_ids = related_section_group_ids(groups, &related_groups);
    let mut items = Vec::new();
    let mut empty_projects = Vec::new();

    // Starting Point is the entry point, so it stays at the top of the sidebar
    // above the project groups. An agent can be created here before the work
    // has a project; when the section is empty it shows one create row.
    if projects.iter().any(|project| project.is_starting()) {
        items.push(LeftItem::StartingHeader);
        if !collapsed_projects.contains(STARTING_PROJECT_ID) {
            let mut starting_sessions = 0usize;
            for (session_index, session) in sessions.iter().enumerate() {
                if session.is_starting() && !session_in_related_section(session, &related_group_ids)
                {
                    items.push(LeftItem::Session(session_index));
                    starting_sessions += 1;
                }
            }
            if starting_sessions == 0 {
                items.push(LeftItem::StartingEmpty);
            }
        }
        // Delimit the section from the project groups below it. The header is
        // the label, so the separator is a plain rule.
        let has_more =
            projects.iter().any(|project| !project.is_starting()) || !related_groups.is_empty();
        if has_more {
            items.push(LeftItem::StartingSeparator);
        }
    }

    for (project_index, project) in projects.iter().enumerate() {
        if project.is_starting() {
            continue;
        }
        let has_sessions = project_has_visible_sessions(sessions, &project.id, &related_group_ids);
        if split_empty_projects && !has_sessions {
            empty_projects.push(project_index);
            continue;
        }
        push_project_left_items(
            &mut items,
            project_index,
            project,
            sessions,
            &related_group_ids,
            collapsed_projects,
        );
    }

    if !related_groups.is_empty() {
        if !items.is_empty() {
            items.push(LeftItem::RelatedSeparator);
        }
        for group_index in related_groups {
            let group = &groups[group_index];
            let origin_index = related_origin_session_index(sessions, group);
            match origin_index {
                Some(index) => items.push(LeftItem::Session(index)),
                None => items.push(LeftItem::RelatedGroupLabel(group_index)),
            }
            let mut visited = HashSet::new();
            if let Some(origin_index) = origin_index {
                let origin_id = sessions[origin_index].id.clone();
                visited.insert(origin_id.clone());
                push_related_children(
                    &mut items,
                    sessions,
                    delegations,
                    group.id.as_str(),
                    &origin_id,
                    &mut visited,
                );
            } else {
                // The origin was deleted. Promote surviving members whose
                // parent no longer exists to mission roots.
                for (session_index, session) in sessions.iter().enumerate() {
                    if session.group_id.as_deref() != Some(group.id.as_str()) {
                        continue;
                    }
                    let parent_missing =
                        session.parent_session_id.as_deref().is_none_or(|parent| {
                            !sessions.iter().any(|candidate| candidate.id == parent)
                        });
                    if parent_missing && visited.insert(session.id.clone()) {
                        items.push(LeftItem::Session(session_index));
                        push_related_children(
                            &mut items,
                            sessions,
                            delegations,
                            group.id.as_str(),
                            &session.id,
                            &mut visited,
                        );
                    }
                }
            }
            // A pending delegation whose parent session was deleted still
            // belongs to this group. Surface it rather than dropping the
            // queued work from the sidebar.
            for (delegation_index, delegation) in delegations.iter().enumerate() {
                if pending_delegation_parent_is_missing(sessions, delegation, group.id.as_str())
                    && !items.contains(&LeftItem::Delegation(delegation_index))
                {
                    items.push(LeftItem::Delegation(delegation_index));
                }
            }
        }
    }

    // Projects with no agents are always the last group in the list.
    if !empty_projects.is_empty() {
        if !items.is_empty() {
            items.push(LeftItem::EmptyProjectsSpacer);
            items.push(LeftItem::EmptyProjectsSeparator);
        }
        for project_index in empty_projects {
            let project = &projects[project_index];
            push_project_left_items(
                &mut items,
                project_index,
                project,
                sessions,
                &related_group_ids,
                collapsed_projects,
            );
        }
    }

    items
}

fn push_related_children(
    items: &mut Vec<LeftItem>,
    sessions: &[AgentSession],
    delegations: &[Delegation],
    group_id: &str,
    parent_session_id: &str,
    visited: &mut HashSet<String>,
) {
    for (session_index, session) in sessions.iter().enumerate() {
        if session.group_id.as_deref() != Some(group_id)
            || session.parent_session_id.as_deref() != Some(parent_session_id)
            || !visited.insert(session.id.clone())
        {
            continue;
        }
        items.push(LeftItem::Session(session_index));
        push_related_children(items, sessions, delegations, group_id, &session.id, visited);
    }
    // Pending delegations are siblings of the sessions above. They stay
    // non-selectable rows until the child session exists.
    for (delegation_index, delegation) in delegations.iter().enumerate() {
        if delegation.group_id == group_id
            && delegation.child_session_id.is_none()
            && delegation.parent_session_id == parent_session_id
        {
            items.push(LeftItem::Delegation(delegation_index));
        }
    }
}

/// Whether a pending delegation belongs to `group_id` but its parent session
/// no longer exists, so the recursive child walk cannot reach it.
fn pending_delegation_parent_is_missing(
    sessions: &[AgentSession],
    delegation: &Delegation,
    group_id: &str,
) -> bool {
    delegation.group_id == group_id
        && delegation.child_session_id.is_none()
        && !sessions.iter().any(|session| {
            session.group_id.as_deref() == Some(group_id)
                && session.id == delegation.parent_session_id
        })
}

/// Depth of a session inside its related-work tree. Project sessions and
/// mission origins are depth 0.
pub(crate) fn related_session_depth(sessions: &[AgentSession], session: &AgentSession) -> usize {
    let mut depth = 0;
    let mut current = session;
    let mut guard = 0;
    while let Some(parent_id) = current.parent_session_id.as_deref() {
        guard += 1;
        if guard > 32 {
            break;
        }
        let Some(parent) = sessions.iter().find(|candidate| candidate.id == parent_id) else {
            break;
        };
        depth += 1;
        current = parent;
    }
    depth
}

pub(crate) fn related_group_index(groups: &[AgentGroup], session: &AgentSession) -> Option<usize> {
    session.parent_session_id.as_ref()?;
    let group_id = session.group_id.as_deref()?;
    groups.iter().position(|group| group.id == group_id)
}

pub(crate) fn related_group_indices(
    groups: &[AgentGroup],
    sessions: &[AgentSession],
) -> Vec<usize> {
    let mut indices = Vec::new();
    for session in sessions {
        if let Some(index) = related_group_index(groups, session)
            && !indices.contains(&index)
        {
            indices.push(index);
        }
    }
    indices
}

/// Whether a group currently has work that belongs in Orchestrated work: a
/// split-out child session, or an active/interrupted delegation that has not
/// produced a session yet.
pub(crate) fn group_has_delegated_work(
    group_id: &str,
    sessions: &[AgentSession],
    delegations: &[Delegation],
) -> bool {
    sessions.iter().any(|session| {
        session.group_id.as_deref() == Some(group_id) && session.parent_session_id.is_some()
    }) || delegations.iter().any(|delegation| {
        delegation.group_id == group_id
            && delegation.child_session_id.is_none()
            && (delegation.state.is_active() || delegation.state == DelegationState::Interrupted)
    })
}

/// Like [`related_group_indices`], but also includes groups that only have
/// active or interrupted delegations waiting for a child session. Such a
/// delegation would otherwise be hidden from the sidebar because there is no
/// session row yet.
pub(crate) fn related_group_indices_with_pending(
    groups: &[AgentGroup],
    sessions: &[AgentSession],
    delegations: &[Delegation],
) -> Vec<usize> {
    let mut indices = related_group_indices(groups, sessions);
    for (index, group) in groups.iter().enumerate() {
        if indices.contains(&index) {
            continue;
        }
        if group_has_delegated_work(&group.id, sessions, delegations) {
            indices.push(index);
        }
    }
    indices
}

/// The ids of groups that currently have at least one split-out child and
/// therefore render under the Orchestrated work section.
pub(crate) fn related_section_group_ids<'a>(
    groups: &'a [AgentGroup],
    related_groups: &[usize],
) -> HashSet<&'a str> {
    related_groups
        .iter()
        .filter_map(|index| groups.get(*index).map(|group| group.id.as_str()))
        .collect()
}

/// Whether a session is displayed under Orchestrated work instead of its
/// project tree.
pub(crate) fn session_in_related_section(
    session: &AgentSession,
    group_ids: &HashSet<&str>,
) -> bool {
    session
        .group_id
        .as_deref()
        .is_some_and(|group_id| group_ids.contains(group_id))
}

/// Whether a project still has at least one session rendered under its own
/// project header. Orchestrated work origins and split-out members live in their
/// own section, so they do not count as visible project sessions.
pub(crate) fn project_has_visible_sessions(
    sessions: &[AgentSession],
    project_id: &str,
    related_group_ids: &HashSet<&str>,
) -> bool {
    sessions.iter().any(|session| {
        session.project_id == project_id && !session_in_related_section(session, related_group_ids)
    })
}

/// The session that anchors a related group, if it still exists in that group.
pub(crate) fn related_origin_session_index(
    sessions: &[AgentSession],
    group: &AgentGroup,
) -> Option<usize> {
    if let Some(origin_id) = group.origin_session_id.as_deref()
        && let Some(index) = sessions.iter().position(|session| session.id == origin_id)
        && sessions[index].group_id.as_deref() == Some(group.id.as_str())
        && sessions[index].parent_session_id.is_none()
    {
        return Some(index);
    }
    sessions.iter().position(|session| {
        session.group_id.as_deref() == Some(group.id.as_str())
            && session.parent_session_id.is_none()
    })
}

pub(crate) fn related_group_label_for(sessions: &[AgentSession], group: &AgentGroup) -> String {
    if let Some(origin_id) = group.origin_session_id.as_deref()
        && let Some(origin) = sessions.iter().find(|session| session.id == origin_id)
    {
        // A mission can span repositories, so its label is the origin agent's
        // branch name rather than a project-scoped title. Starting missions have
        // no repository branch and keep their title.
        return origin.mission_name();
    }
    if group.label.trim().is_empty() {
        "Orchestrated work".to_string()
    } else {
        group.label.clone()
    }
}

fn push_project_left_items(
    items: &mut Vec<LeftItem>,
    project_index: usize,
    project: &Project,
    sessions: &[AgentSession],
    related_group_ids: &HashSet<&str>,
    collapsed_projects: &HashSet<String>,
) {
    items.push(LeftItem::Project(project_index));
    if project.path_missing || collapsed_projects.contains(&project.id) {
        return;
    }
    for (session_index, session) in sessions.iter().enumerate() {
        if session.project_id == project.id
            && !session_in_related_section(session, related_group_ids)
        {
            items.push(LeftItem::Session(session_index));
        }
    }
}

pub(crate) struct CompanionTerminal {
    pub(crate) session_id: String,
    pub(crate) label: String,
    pub(crate) foreground_cmd: Option<String>,
    pub(crate) client: PtyClient,
}

#[derive(Clone, Debug)]
pub(crate) enum AgentLaunchKind {
    Create {
        status_message: String,
        repo_path: String,
        owns_worktree: bool,
        startup_result: Option<crate::startup::StartupCommandResult>,
        /// Set for agent-initiated split-out requests so success/failure can be
        /// returned to the waiting CLI.
        request_id: Option<String>,
        /// Whether to focus/select the newly created agent when it launches.
        focus_on_ready: bool,
        /// Optional initial handoff prompt for a split-out child agent.
        handoff_prompt: Option<String>,
        /// Whether split-out registered the target project for this request.
        project_added: bool,
        /// Delegation row to update when the child launches.
        delegation_id: Option<String>,
    },
    Reconnect {
        status_message: String,
        /// When true, switch the visible pane to the agent after launch.
        focus: bool,
    },
    ForceReconnect {
        status_message: String,
    },
    ResumeFallback {
        status_message: String,
    },
    StartupAutoReopen,
}

#[derive(Clone, Debug)]
pub(crate) struct AgentLaunchRequest {
    pub(crate) session: AgentSession,
    pub(crate) provider_config: ProviderCommandConfig,
    pub(crate) provider_session_id: Option<String>,
    pub(crate) env: Vec<(String, String)>,
    pub(crate) resume: bool,
    pub(crate) fork_provider_session: bool,
    pub(crate) pty_size: (u16, u16),
    pub(crate) scrollback_lines: usize,
    /// Source PR when this agent was created from a pull request.
    pub(crate) source_pr: Option<crate::model::PrInfo>,
    pub(crate) kind: AgentLaunchKind,
}

pub(crate) struct AgentLaunchReadyData {
    pub(crate) request: AgentLaunchRequest,
    pub(crate) client: PtyClient,
    pub(crate) previous_provider_session_ids: HashSet<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct AgentLaunchFailedData {
    pub(crate) request: AgentLaunchRequest,
    pub(crate) message: String,
}

#[derive(Clone, Debug)]
pub(crate) enum CreateAgentRequest {
    NewProject {
        project: Project,
        custom_name: Option<String>,
        use_existing_branch: bool,
        pull_before_create: bool,
    },
    Starting {
        project: Project,
        custom_name: Option<String>,
        /// Whether to focus/select the new starting agent when it launches.
        focus_on_ready: bool,
        /// Optional prompt to deliver through the provider's configured
        /// `initial_prompt_args` at launch. Set by a `submit = true` Starting
        /// Point macro so the provider receives it without PTY typing.
        initial_prompt: Option<String>,
    },
    PullRequest {
        project: Project,
        host: String,
        owner_repo: String,
        number: u64,
        title: String,
        state: String,
        head_branch: String,
        base_branch: String,
        custom_name: Option<String>,
        use_existing_branch: bool,
    },
    ForkSession {
        project: Project,
        source_session: Box<AgentSession>,
        source_label: String,
        custom_name: Option<String>,
    },
    ExistingManagedWorktree {
        project: Project,
        worktree_path: PathBuf,
        branch_name: String,
        custom_name: Option<String>,
    },
    ForkExternalWorktree {
        project: Project,
        source_worktree_path: PathBuf,
        source_label: String,
        source_branch: String,
        custom_name: Option<String>,
    },
    SplitOut {
        request_id: String,
        delegation_id: String,
        source_session_id: String,
        source_session: Box<AgentSession>,
        group_id: String,
        parent_session_id: String,
        root_session_id: String,
        depth: u32,
        brief_path: String,
        project: Project,
        custom_name: Option<String>,
        base_branch: Option<String>,
        base_ref: Option<String>,
        base_label: String,
        provider: Option<ProviderKind>,
        launch_mode: Option<String>,
        handoff_prompt: Option<String>,
        project_added: bool,
    },
}

/// A delegation request waiting for the single creation pipeline slot.
pub(crate) struct QueuedDelegation {
    pub(crate) request_id: String,
    pub(crate) delegation_id: String,
    pub(crate) params: SplitOutParams,
    pub(crate) source_session: Option<AgentSession>,
}

/// Inputs for the background delegation preparation step.
pub(crate) struct SplitOutPrepareRequest {
    pub(crate) request_id: String,
    pub(crate) delegation_id: String,
    pub(crate) depth: u32,
    pub(crate) brief_path: String,
    pub(crate) params: SplitOutParams,
    pub(crate) source_session: Option<AgentSession>,
    pub(crate) projects: Vec<Project>,
    pub(crate) sessions: Vec<AgentSession>,
    pub(crate) config: Config,
    pub(crate) paths: YvoPaths,
}

/// A resolved split-out request. It becomes executable immediately when the
/// target project already exists, or after quiet project registration when it
/// does not.
#[derive(Clone, Debug)]
pub(crate) struct SplitOutPlan {
    pub(crate) request_id: String,
    pub(crate) delegation_id: String,
    pub(crate) source_session_id: String,
    pub(crate) project: Project,
    pub(crate) project_is_new: bool,
    pub(crate) base_branch: Option<String>,
    pub(crate) base_ref: Option<String>,
    pub(crate) base_label: String,
    pub(crate) depth: u32,
    pub(crate) brief_path: String,
    pub(crate) name: Option<String>,
    pub(crate) provider: Option<ProviderKind>,
    pub(crate) launch_mode: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct SplitOutCreateRequest {
    pub(crate) request_id: String,
    pub(crate) delegation_id: String,
    pub(crate) source_session_id: String,
    pub(crate) source_session: AgentSession,
    pub(crate) group_id: String,
    pub(crate) parent_session_id: String,
    pub(crate) root_session_id: String,
    pub(crate) depth: u32,
    pub(crate) brief_path: String,
    pub(crate) project: Project,
    pub(crate) name: String,
    pub(crate) base_branch: String,
    pub(crate) base_ref: Option<String>,
    pub(crate) base_label: String,
    pub(crate) provider: ProviderKind,
    pub(crate) launch_mode: Option<String>,
    pub(crate) handoff_prompt: Option<String>,
    pub(crate) project_added: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct DelegationIntegrationOutcome {
    pub(crate) commit: Option<String>,
    pub(crate) strategy: String,
    pub(crate) message: String,
}

#[derive(Clone, Debug)]
pub(crate) enum StartingConversionTarget {
    NewProject { destination: PathBuf },
    ExistingProject { project: Project },
}

#[derive(Clone, Debug)]
pub(crate) struct StartingConversionRequest {
    pub(crate) session: AgentSession,
    pub(crate) target: StartingConversionTarget,
}

#[derive(Clone, Debug)]
pub(crate) struct StartingConversionOutcome {
    pub(crate) session: AgentSession,
    pub(crate) new_project: Option<Project>,
    pub(crate) status_message: String,
}

pub(crate) fn filtered_project_indices(projects: &[Project], filter: &str) -> Vec<usize> {
    let needle = filter.trim().to_lowercase();
    projects
        .iter()
        .enumerate()
        .filter(|(_, project)| {
            needle.is_empty()
                || project.name.to_lowercase().contains(&needle)
                || project.path.to_lowercase().contains(&needle)
        })
        .map(|(index, _)| index)
        .collect()
}

pub(crate) enum WorkerEvent {
    CreateAgentProgress(String),
    CreateAgentFailed(String),
    SplitOutPrepared {
        plan: Box<SplitOutPlan>,
    },
    SplitOutFailed {
        request_id: String,
        code: String,
        message: String,
    },
    DelegationIntegrated {
        request_id: String,
        delegation_id: String,
        result: std::result::Result<DelegationIntegrationOutcome, String>,
    },
    StartingConversionCompleted {
        result: Box<std::result::Result<StartingConversionOutcome, String>>,
    },
    AgentLaunchReady(Box<AgentLaunchReadyData>),
    AgentLaunchFailed(Box<AgentLaunchFailedData>),
    ProviderSessionIdDiscovered {
        session_id: String,
        provider: ProviderKind,
        provider_session_id: String,
        cancellation: Arc<AtomicBool>,
    },
    ChangedFilesReady {
        watched: WatchedWorktree,
        quiet: bool,
        staged: Vec<ChangedFile>,
        unstaged: Vec<ChangedFile>,
        change_base: BranchChangeBase,
    },
    ChangedFilesFailed {
        watched: WatchedWorktree,
        quiet: bool,
        message: String,
    },
    CommitMessageGenerated(String),
    CommitMessageFailed(String),
    PushCompleted {
        session_id: String,
        branch_name: String,
        force: bool,
        outcome: PushOutcome,
    },
    PullCompleted {
        repo_path: String,
        target: PullTarget,
        result: Result<Option<String>, String>,
    },
    RebaseCompleted {
        session_id: String,
        branch_name: String,
        base_ref: String,
        /// True when the remote branch still points at pre-rebase commits and
        /// a normal push would be rejected.
        needs_force_push: bool,
        result: Result<(), String>,
    },
    RebaseBlockedByRemote {
        session_id: String,
        branch_name: String,
        divergence: git::RemoteDivergence,
    },
    BrowserEntriesReady {
        dir: PathBuf,
        entries: Vec<BrowserEntry>,
    },
    ProjectWorktreesReady {
        project_id: String,
        result: Result<Vec<ProjectWorktreeEntry>, String>,
    },
    DeletedAgentsReady(Result<Vec<crate::storage::DeletedAgentSession>, String>),
    DeletedAgentRestored {
        session_id: String,
        result: Result<AgentSession, String>,
    },
    ClipboardCopyCompleted {
        /// Human-readable success message shown in the status bar.
        label: String,
        result: Result<(), String>,
    },
    BranchSyncReady(Vec<(String, String)>),
    BranchBaseStatusesReady(Vec<(String, Option<BranchChangeBase>)>),
    BranchRenameCompleted {
        session_id: String,
        new_branch: String,
        previous_title: Option<String>,
        result: Result<(), String>,
    },
    ResourceStatsReady(Vec<ResourceStats>),
    GhStatusChecked(crate::model::GhStatus),
    PrStatusReady(Vec<(String, PrLookup)>),
    /// A parent PR was discovered lazily from a stack child's base branch.
    PrBaseLookupFinished {
        lookup: (String, String, String),
        result: Option<crate::model::PrInfo>,
    },
    PrStackParentResolved {
        child: crate::model::PrKey,
        result: Result<crate::model::PrInfo, String>,
    },
    PrLinkResolved {
        request_id: String,
        session_id: String,
        result: Result<crate::model::PrInfo, String>,
    },
    PullRequestResolved {
        result: Result<ResolvedPullRequest, String>,
    },
    RefsChanged(String),
    /// Background `git worktree remove` for a session-initiated delete has
    /// finished. On `Ok`, the boolean indicates whether the branch was
    /// already gone (used for the status message). On `Err`, the message is
    /// the formatted error; the session record must be preserved so the user
    /// can retry.
    WorktreeRemoveCompleted {
        session_id: String,
        result: Result<bool, String>,
    },
    /// Background worktree removals for an orchestrator cascade delete have
    /// finished. `results` maps each target session id whose worktree was
    /// removed to whether its branch was already gone.
    WorktreeRemoveBatchCompleted {
        session_id: String,
        session_ids: Vec<String>,
        results: std::result::Result<HashMap<String, bool>, String>,
    },
    WorktreeCleanupRemoveCompleted {
        candidate: WorktreeCleanupCandidate,
        result: Result<bool, String>,
    },
    WorktreeCleanupCandidatesReady {
        candidates: Vec<WorktreeCleanupCandidate>,
    },
    /// Background `git switch <target_branch>` run from a non-default branch
    /// warning modal has finished. On `Ok`, the main loop continues the
    /// original action. On `Err`, the formatted git error is surfaced.
    NonDefaultBranchCheckoutCompleted {
        action: NonDefaultBranchAction,
        target_branch: String,
        result: Result<(), String>,
    },
    /// Background inspection of the selected project checkout before opening
    /// the New Agent prompt.
    CreateAgentBranchInspected {
        project: Project,
        result: Result<CreateAgentBranchInspection, String>,
    },
    ProjectBranchStatusReady {
        project_id: String,
        result: Result<(String, ProjectBranchStatus), String>,
    },
    CheckoutProjectDefaultBranchInspected {
        project: Project,
        result: Result<(String, Option<BranchWarningKind>), String>,
    },
    ConfigReloadReady(Box<Result<Config, String>>),
    ConfigRecoverCompleted(Result<(), String>),
    ProjectPersistenceCompleted {
        action: ProjectPersistenceAction,
        result: Result<(), String>,
    },
    GlobalEnvPersistenceCompleted {
        env: std::collections::BTreeMap<String, String>,
        result: Result<(), String>,
    },
    StartupCommandRerunCompleted(crate::startup::StartupCommandResult),
    StartupCommandLogsLoaded {
        scope_label: String,
        result: Result<crate::startup::StartupCommandLatestLog, String>,
    },
    OpenPathCompleted {
        target: String,
        result: Result<(), String>,
    },
}

#[derive(Clone, Debug)]
pub(crate) enum PullTarget {
    Project {
        project_id: String,
        project_name: String,
        leading_branch: Option<String>,
    },
    Session,
}

#[derive(Clone, Debug)]
pub(crate) enum ProjectPersistenceAction {
    Add {
        project: Project,
        status_message: String,
        /// When true, do not move the sidebar selection to the new project.
        /// Used by agent-initiated split-out so the user stays on the source agent.
        quiet: bool,
    },
    Remove {
        project_id: String,
        project_name: String,
    },
    Delete {
        project_id: String,
        project_name: String,
    },
    UpdateDefaultProvider {
        project_id: String,
        project_name: String,
        provider: Option<ProviderKind>,
        global_default: ProviderKind,
    },
    UpdateAutoReopen {
        project_id: String,
        project_name: String,
        auto_reopen_agents: Option<bool>,
    },
    UpdateStartupCommand {
        project_id: String,
        project_name: String,
        startup_command: Option<String>,
    },
    UpdateEnv {
        project_id: String,
        project_name: String,
        env: std::collections::BTreeMap<String, String>,
    },
}

mod components;
mod control;
mod input;
mod left_search;
mod pull_requests;
mod render;
mod sessions;
mod terminal_links;
#[cfg(test)]
pub(crate) mod test_support;
pub(crate) mod text_input;
mod workers;

impl App {
    /// Bootstrap the TUI. The caller must have already resolved `paths`,
    /// created its directories, and acquired the single-instance lock.
    /// This ensures the lock covers every entrypoint (TUI + config
    /// subcommands) and that a losing process never touches shared state.
    pub fn bootstrap_with_lock(
        paths: YvoPaths,
        single_instance_lock: SingleInstanceLock,
    ) -> Result<Self> {
        let mut config = ensure_config(&paths)?;

        logger::init(&config.logging, &paths);
        crate::config::log_initial_prompt_args_warnings(&config);
        logger::info("bootstrapping yvo");

        // Validate and build runtime keybindings from config.
        if let Err(msg) = validate_keys(&config.keys) {
            eprintln!(
                "Configuration error in {}: {msg}",
                paths.config_path.display()
            );
            std::process::exit(1);
        }
        let bindings = RuntimeBindings::from_keys_config(&config.keys);
        let interactive_patterns = bindings.interactive_byte_patterns();

        // Register SIGWINCH handler so we can detect terminal resizes even when
        // bypassing crossterm's event reader during interactive mode.
        let sigwinch_flag = Arc::new(AtomicBool::new(false));
        signal_hook::flag::register(signal_hook::consts::SIGWINCH, Arc::clone(&sigwinch_flag))?;

        let session_store = SessionStore::open(&paths.sessions_db_path)?;
        sync_config_projects_with_store(&mut config, &paths, &bindings, &session_store)?;
        let mut projects = load_projects(&session_store.load_projects()?, &config);
        persist_runtime_projects_to_config_and_store(
            &projects,
            &mut config,
            &paths,
            &bindings,
            &session_store,
        )?;
        projects.push(starting_project(&paths, &config)?);
        let loaded_sessions = session_store.load_sessions()?;
        let loaded_archived = session_store.load_deleted_sessions()?;
        let legacy_session_ids: HashSet<String> = loaded_sessions
            .iter()
            .chain(loaded_archived.iter().map(|entry| &entry.session))
            .filter(|session| session.project_id == LEGACY_STARTING_PROJECT_ID)
            .map(|session| session.id.clone())
            .collect();
        if !legacy_session_ids.is_empty() {
            logger::warn(&format!(
                "ignoring {} legacy scratch session(s); the old data is under {} and can be deleted",
                legacy_session_ids.len(),
                paths.root.join("scratch").display()
            ));
        }
        let sessions = drop_legacy_starting_sessions(loaded_sessions);
        let archived_sessions = drop_legacy_starting_sessions(
            loaded_archived
                .into_iter()
                .map(|entry| entry.session)
                .collect::<Vec<_>>(),
        );
        session_store.purge_empty_groups()?;
        let groups = session_store.load_groups()?;
        let delegations = drop_legacy_starting_delegations(
            session_store.load_delegations()?,
            &legacy_session_ids,
        );
        let (worker_tx, worker_rx) = mpsc::channel();
        let watched_worktree: Arc<Mutex<Option<WatchedWorktree>>> = Arc::new(Mutex::new(None));
        let initial_status = format!(
            "Press {} to add a project, {} to create an agent, {} for help.",
            bindings.label_for(Action::OpenProjectBrowser),
            bindings.label_for(Action::NewAgent),
            bindings.label_for(Action::ToggleHelp),
        );
        let (theme, theme_warning) = crate::theme::load_or_fallback(&config.ui.theme, &paths);
        let mut status = StatusLine::new(initial_status);
        if let Some(message) = theme_warning {
            status.warning(message);
        }
        let gh_integration_val = config.ui.github_integration;
        let pr_banner_at_bottom = config.ui.pr_banner_position == "bottom";
        let pr_poll_interval_secs = config.ui.github_poll_interval_seconds.max(15);
        let mut app = Self {
            show_diff_line_numbers: config.ui.show_diff_line_numbers,
            left_width_pct: config.ui.left_width_pct,
            right_width_pct: config.ui.right_width_pct,
            terminal_pane_height_pct: config.ui.terminal_pane_height_pct,
            staged_pane_height_pct: config.ui.staged_pane_height_pct,
            commit_pane_height_pct: config.ui.commit_pane_height_pct,
            bindings,
            config,
            paths,
            session_store,
            projects,
            sessions,
            archived_sessions,
            groups,
            delegations,
            delegation_queue: VecDeque::new(),
            pending_delegation_plans: VecDeque::new(),
            delegation_request_ids: HashMap::new(),
            staged_files: Vec::new(),
            unstaged_files: Vec::new(),
            selected_left: 0,
            left_section: LeftSection::Projects,
            selected_terminal_index: 0,
            right_section: RightSection::Unstaged,
            files_index: 0,
            files_search: TextInput::new(),
            files_search_active: false,
            left_search: TextInput::new(),
            left_search_active: false,
            left_search_origin: None,
            commit_input: TextInput::new()
                .with_multiline(4)
                .with_placeholder("Type your commit message\u{2026}"),
            left_collapsed: false,
            right_collapsed: false,
            right_hidden: false,
            focus: FocusPane::Left,
            center_mode: CenterMode::Agent,
            resize_mode: false,
            help_scroll: None,
            last_help_height: 0,
            last_help_lines: 0,
            fullscreen_overlay: FullscreenOverlay::None,
            startup_log_viewer: None,
            status,
            prompt: PromptState::None,
            input_target: InputTarget::None,
            session_surface: SessionSurface::Agent,
            clipboard: Clipboard::new(),
            worker_tx,
            worker_rx,
            control_rx: None,
            control_server: None,
            pending_control_responses: HashMap::new(),
            split_out_in_flight: false,
            split_out_create_started: false,
            pending_split_out: None,
            providers: HashMap::new(),
            provider_session_discovery_cancellations: HashMap::new(),
            provider_session_discovery_lifetime: Arc::new(()),
            running_provider_pins: HashMap::new(),
            companion_terminals: HashMap::new(),
            active_terminal_id: None,
            terminal_return_to_list: false,
            terminal_counter: 0,
            create_agent_in_flight: false,
            starting_conversion_in_flight: false,
            agent_launches_in_flight: HashSet::new(),
            pulls_in_flight: HashSet::new(),
            rebases_in_flight: HashSet::new(),
            force_pushes_in_flight: HashSet::new(),
            resource_stats_in_flight: false,
            worktree_cleanup_pending: 0,
            worktree_cleanup_removed: Vec::new(),
            worktree_cleanup_failed: Vec::new(),
            worktree_cleanup_visible_candidates: 1,
            last_pty_size: (0, 0),
            last_pty_activity: HashMap::new(),
            prev_scrollback_offset: 0,
            last_diff_height: 0,
            last_diff_visual_lines: 0,
            last_diff_visual_map: Vec::new(),
            diff_cursor: 0,
            diff_selection: None,
            queued_diff_comments: Vec::new(),
            change_bases: HashMap::new(),
            theme,
            tick_count: 0,
            start_time: Instant::now(),
            readonly_nudge_tick: None,
            watched_worktree: Arc::clone(&watched_worktree),
            has_active_processes: Arc::new(AtomicBool::new(false)),
            collapsed_projects: HashSet::new(),
            left_items_cache: Vec::new(),
            mouse_layout: MouseLayoutState::default(),
            overlay_layout: OverlayMouseLayoutState::default(),
            mouse_drag: None,
            last_mouse_click: None,
            pressed_button: None,
            interactive_patterns,
            raw_input_parser: crate::raw_input::RawInputParser::default(),
            raw_input_buf: Vec::new(),
            loading_input_buf: Vec::new(),
            in_bracket_paste: false,
            macro_bar: None,
            macro_deliveries: HashMap::new(),
            pending_macro_sends: Vec::new(),
            pending_starting_macro: None,
            sigwinch_flag,
            force_redraw: false,
            welcome_tip_index: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as usize)
                .unwrap_or(0),
            welcome_logo_visible: false,
            welcome_tip_selection: usize::MAX,
            branch_sync_sessions: Arc::new(Mutex::new(Vec::new())),
            gh_status: crate::model::GhStatus::Unknown,
            github_integration_enabled: gh_integration_val,
            pr_banner_at_bottom,
            pull_requests: HashMap::new(),
            pr_links: HashMap::new(),
            pr_stacks: HashMap::new(),
            pr_statuses: HashMap::new(),
            pr_sync_sessions: Arc::new(Mutex::new(Vec::new())),
            pr_sync_enabled: Arc::new(AtomicBool::new(false)),
            pr_poller_running: Arc::new(AtomicBool::new(false)),
            pr_poll_interval_secs: Arc::new(AtomicU64::new(u64::from(pr_poll_interval_secs))),
            pr_last_checked: HashMap::new(),
            pr_base_lookups: HashSet::new(),
            pr_base_last_checked: HashMap::new(),
            pr_index: 0,
            pr_section_session: None,
            refs_watcher: None,
            refs_watch_paths: HashMap::new(),
            resume_fallback_candidates: HashMap::new(),
            pending_deletions: HashSet::new(),
            pending_restorations: HashMap::new(),
            pending_project_removals: HashSet::new(),
            deletion_busy_messages: HashMap::new(),
            syntax_cache: SyntaxCache::new(),
            snapshot_buf: TerminalSnapshot::empty(),
            last_snapshot_id: None,
            terminal_selection: None,
            terminal_selection_text: None,
            startup_log_selection: None,
            _single_instance_lock: single_instance_lock,
            #[cfg(test)]
            _test_tempdir: None,
        };
        app.restore_sessions();
        app.reconcile_delegations_after_restore();
        app.reload_pull_request_state();
        app.select_current_pr_row();
        app.rebuild_left_items();
        app.reload_changed_files();
        app.update_branch_sync_sessions();
        Ok(app)
    }

    pub fn run(&mut self) -> Result<()> {
        self.spawn_changed_files_poller();
        self.spawn_base_branch_fetch_poller();
        self.spawn_branch_sync_worker();
        self.spawn_project_branch_status_checks();
        self.spawn_gh_status_check();
        self.start_control_server();
        let mut terminal = ratatui::init();
        execute!(stdout(), YvoEnableMouseCapture)?;

        let result: Result<()> = {
            loop {
                self.drain_events();
                self.drain_control_requests();
                self.poll_pty_activity();
                self.flush_pending_macro_sends();
                self.expire_macro_deliveries();
                self.tick_count = self.tick_count.wrapping_add(1);

                // Check SIGWINCH — needed when bypassing crossterm's event
                // reader (which would otherwise deliver Resize events).
                if self.sigwinch_flag.swap(false, Ordering::Relaxed)
                    && let Err(err) = crate::io_retry::retry_on_interrupt(|| terminal.autoresize())
                {
                    self.report_runtime_error("terminal resize failed", &err);
                }

                if self.force_redraw {
                    self.force_redraw = false;
                    if let Err(err) = terminal.clear() {
                        self.report_runtime_error("force redraw failed", &err);
                    }
                    // Re-enable mouse capture — terminal.clear() resets
                    // terminal state which drops the mouse capture mode.
                    let _ = execute!(stdout(), YvoEnableMouseCapture);
                }

                if let Err(err) = terminal.draw(|frame| self.render(frame)) {
                    self.report_runtime_error("terminal draw failed", &err);
                    thread::sleep(Duration::from_millis(100));
                    continue;
                }

                if self.should_poll_raw_input() {
                    // Interactive mode: read raw stdin and forward to PTY.
                    // crossterm's event reader is not called — all bytes
                    // (keyboard, mouse, paste) go to the child process
                    // except intercepted bindings.
                    let should_exit = match self.poll_and_forward_raw_input() {
                        Ok(should_exit) => should_exit,
                        Err(err) => {
                            self.report_runtime_error(
                                "interactive input failed; staying in the current session",
                                err.as_ref(),
                            );
                            false
                        }
                    };
                    if should_exit {
                        break;
                    }
                } else {
                    // Normal UI mode: use crossterm's structured event reader.
                    // Block up to 100ms for the first event, then drain any
                    // remaining queued events before rendering so that
                    // intermediate events (Up, scroll, etc.) don't each cost
                    // a full render cycle.  This keeps double-click timestamps
                    // close to wall-clock time.
                    let ready = match crate::io_retry::retry_on_interrupt(|| {
                        event::poll(Duration::from_millis(100))
                    }) {
                        Ok(ready) => ready,
                        Err(err) => {
                            self.report_runtime_error(
                                "event polling failed; input handling was skipped",
                                &err,
                            );
                            false
                        }
                    };
                    if ready {
                        let mut should_exit = false;
                        loop {
                            let event = match crate::io_retry::retry_on_interrupt(event::read) {
                                Ok(event) => event,
                                Err(err) => {
                                    self.report_runtime_error(
                                        "event read failed; input handling was skipped",
                                        &err,
                                    );
                                    break;
                                }
                            };
                            match event {
                                Event::Key(key) => {
                                    should_exit = match self.handle_key(key) {
                                        Ok(exit) => exit,
                                        Err(err) => {
                                            self.report_runtime_error(
                                                "key handling failed",
                                                err.as_ref(),
                                            );
                                            false
                                        }
                                    };
                                }
                                Event::Mouse(mouse) => {
                                    should_exit = self.handle_mouse(mouse);
                                }
                                Event::Resize(_, _) => {}
                                _ => {}
                            }

                            // Stop draining if exit was requested.
                            if should_exit {
                                break;
                            }

                            // Stop draining if we switched to interactive
                            // mode — remaining events must go through the
                            // raw stdin path.
                            if matches!(
                                self.input_target,
                                InputTarget::Agent | InputTarget::Terminal
                            ) {
                                break;
                            }

                            // Check for more queued events without blocking.
                            match crate::io_retry::retry_on_interrupt(|| {
                                event::poll(Duration::ZERO)
                            }) {
                                Ok(true) => continue,
                                _ => break,
                            }
                        }
                        if should_exit {
                            break;
                        }
                    }
                }
            }
            Ok(())
        };

        let _ = execute!(stdout(), DisableMouseCapture);
        ratatui::restore();
        result
    }

    fn should_poll_raw_input(&self) -> bool {
        matches!(self.prompt, PromptState::None)
            && !matches!(self.fullscreen_overlay, FullscreenOverlay::StartupLog)
            && matches!(
                self.input_target,
                InputTarget::Agent | InputTarget::Terminal
            )
    }

    fn restore_sessions(&mut self) {
        logger::info(&format!(
            "restoring {} persisted sessions",
            self.sessions.len()
        ));
        let ids: Vec<(String, bool)> = self
            .sessions
            .iter()
            .map(|s| (s.id.clone(), Path::new(&s.worktree_path).exists()))
            .collect();
        for (id, exists) in ids {
            if exists {
                self.mark_session_status(&id, SessionStatus::Detached);
            } else {
                self.mark_session_status(&id, SessionStatus::Exited);
            }
        }
        self.auto_reopen_eligible_sessions();
    }

    fn auto_reopen_eligible_sessions(&mut self) {
        if !self.config.ui.auto_reopen_agents {
            return;
        }

        let sessions = self.sessions.clone();
        for session in sessions {
            if !session.desired_running
                || !session.auto_reopen_enabled
                || !Path::new(&session.worktree_path).exists()
                || !self.project_allows_auto_reopen(&session.project_id)
            {
                continue;
            }

            if !self.should_resume_session(&session) {
                continue;
            }

            let request =
                self.agent_launch_request(session, true, AgentLaunchKind::StartupAutoReopen);
            self.dispatch_agent_launch(request);
        }
    }

    pub(crate) fn close_top_overlay(&mut self) -> bool {
        if matches!(self.fullscreen_overlay, FullscreenOverlay::Terminal) {
            let return_to_list = self.terminal_return_to_list;
            self.fullscreen_overlay = FullscreenOverlay::None;
            self.session_surface = SessionSurface::Agent;
            self.input_target = InputTarget::None;
            if return_to_list {
                self.left_section = LeftSection::Terminals;
                self.clamp_terminal_cursor();
                self.focus = FocusPane::Left;
            }
            let key = self.bindings.label_for(Action::ToggleFullscreen);
            self.set_info(format!(
                "Closed fullscreen terminal. Press {key} to reopen."
            ));
            return true;
        }
        if matches!(self.fullscreen_overlay, FullscreenOverlay::StartupLog) {
            self.fullscreen_overlay = FullscreenOverlay::None;
            self.startup_log_viewer = None;
            self.terminal_selection = None;
            self.startup_log_selection = None;
            self.set_info("Closed startup command log.");
            return true;
        }
        if !matches!(self.prompt, PromptState::None) {
            self.prompt = PromptState::None;
            self.set_info("Dismissed dialog. Resume your work in the current pane.");
            return true;
        }
        if self.help_scroll.is_some() {
            self.help_scroll = None;
            let key = self.bindings.label_for(Action::ToggleHelp);
            self.set_info(format!("Closed help overlay. Press {key} to reopen."));
            return true;
        }
        if matches!(self.center_mode, CenterMode::Diff { .. }) {
            self.center_mode = CenterMode::Agent;
            self.diff_selection = None;
            self.last_diff_visual_map.clear();
            self.focus = FocusPane::Files;
            self.set_info("Closed diff view, returned to agent output.");
            return true;
        }
        false
    }

    /// Closes the diff overlay if one is open, leaving other state (focus,
    /// input target, status line) untouched. Called when the left-pane
    /// selection moves to a different item so the middle pane falls back
    /// to the newly-selected agent's terminal. Silent by design: the user
    /// moved a cursor, they did not dismiss a dialog.
    pub(crate) fn close_diff_view(&mut self) {
        if matches!(self.center_mode, CenterMode::Diff { .. }) {
            self.center_mode = CenterMode::Agent;
            self.diff_selection = None;
            self.last_diff_visual_map.clear();
        }
    }

    /// Returns the current braille spinner frame index based on wall-clock
    /// time (80ms per frame). Unlike `tick_count`, this stays constant-speed
    /// regardless of event loop frequency.
    pub(crate) fn spinner_frame_index(&self) -> usize {
        ((self.start_time.elapsed().as_millis() / 80) as usize) % crate::theme::SPINNER_FRAMES.len()
    }

    /// Poll each PTY provider for recent data and update the per-agent
    /// activity timestamp used by the left-pane streaming indicator.
    fn poll_pty_activity(&mut self) {
        let now = Instant::now();
        for (session_id, provider) in &self.providers {
            if provider.take_received_data() {
                self.last_pty_activity.insert(session_id.clone(), now);
            }
        }
    }

    /// Returns `true` if the given agent received PTY data within the last
    /// second, indicating it is actively streaming output.
    pub(crate) fn is_agent_streaming(&self, session_id: &str) -> bool {
        self.last_pty_activity
            .get(session_id)
            .is_some_and(|t| t.elapsed() < Duration::from_secs(1))
    }

    pub(crate) fn set_info(&mut self, message: impl Into<String>) {
        self.status.info(message);
    }

    pub(crate) fn set_busy(&mut self, message: impl Into<String>) {
        self.status.busy(message);
    }

    pub(crate) fn set_warning(&mut self, message: impl Into<String>) {
        self.status.warning(message);
    }

    pub(crate) fn set_error(&mut self, message: impl Into<String>) {
        self.status.error(message);
    }

    /// Show a status-line warning when a missing project is highlighted, or
    /// clear the warning when the selection moves away from one.
    pub(crate) fn update_missing_project_warning(&mut self) {
        let missing_path = self
            .left_items()
            .get(self.selected_left)
            .copied()
            .and_then(|item| match item {
                LeftItem::Project(idx) => {
                    let p = self.projects.get(idx)?;
                    p.path_missing.then(|| p.path.clone())
                }
                _ => None,
            });
        if let Some(path) = missing_path {
            self.set_warning(format!("Project path not found: {path}"));
            return;
        }
        // Only clear if the current tone is Warning – don't clobber Info/Busy/Error.
        if matches!(self.status.tone(), crate::statusline::StatusTone::Warning) {
            self.set_info("");
        }
    }

    const NUDGE_DURATION_TICKS: u64 = 15; // ~1.5s at 100ms/tick

    pub(crate) fn is_nudge_active(&self) -> bool {
        self.readonly_nudge_tick
            .is_some_and(|t| self.tick_count.wrapping_sub(t) < Self::NUDGE_DURATION_TICKS)
    }

    fn report_runtime_error(&mut self, context: &str, err: &dyn std::error::Error) {
        logger::error(&format!("{context}: {err}"));
        self.set_error(format!("{context}: {err}"));
    }

    pub(crate) fn open_resource_monitor(&mut self) {
        self.prompt = PromptState::ResourceMonitor {
            rows: Vec::new(),
            scroll_offset: 0,
            selected_row: 0,
            expanded: HashSet::new(),
            last_refresh: Instant::now(),
            first_sample: true,
        };
        self.spawn_resource_stats_worker();
    }

    fn is_palette_action_available(&self, action: Action) -> bool {
        match action {
            Action::OpenCurrentPullRequest => self.current_pr_info().is_some(),
            Action::CopyPullRequestUrl
            | Action::GoToPullRequestAgent
            | Action::LinkStackParent
            | Action::ClearStackParent => self.selected_pr_section_row().is_some(),
            Action::PasteSelectionToTerminal => self.selected_session().is_some(),
            Action::PasteSelectionToAgent => self.active_terminal_id.is_some(),
            Action::OpenMacroBar => !self.config.macros.entries.is_empty(),
            Action::RebaseCurrentBranch => self.selected_session().is_some_and(|session| {
                self.change_bases
                    .get(&session.id)
                    .is_some_and(|change_base| change_base.upstream_ahead > 0)
                    && !self.force_pushes_in_flight.contains(&session.id)
            }),
            Action::ForcePushToRemote => self.selected_session().is_some_and(|session| {
                !session.is_starting()
                    && !self.rebases_in_flight.contains(&session.id)
                    && !self.force_pushes_in_flight.contains(&session.id)
            }),
            Action::PromoteStartingPoint | Action::AttachStartingPoint => {
                self.selected_session()
                    .is_some_and(|session| session.is_starting())
                    && !self.starting_conversion_in_flight
            }
            Action::NextRelatedAgent => self
                .selected_session()
                .and_then(|session| self.group_for_session(session))
                .is_some_and(|group| {
                    self.sessions
                        .iter()
                        .filter(|session| session.group_id.as_deref() == Some(group.id.as_str()))
                        .count()
                        > 1
                }),
            Action::CancelSelectedDelegation => self
                .selected_session()
                .and_then(|session| self.delegation_for_session(&session.id))
                .is_some_and(|delegation| delegation.state.is_active()),
            Action::IntegrateSelectedDelegation => self
                .selected_session()
                .and_then(|session| self.delegation_for_session(&session.id))
                .is_some_and(|delegation| delegation.state == DelegationState::Completed),
            _ => true,
        }
    }

    /// Gather the labeled PIDs that the resource monitor should report on.
    /// Each entry is `(label, root_pid)` — the worker will aggregate the
    /// full process tree under each root.
    fn resource_monitor_targets(&self) -> Vec<(String, u32)> {
        let mut targets = Vec::new();
        for session in &self.sessions {
            if let Some(pty) = self.providers.get(&session.id)
                && let Some(pid) = pty.child_process_id()
            {
                let title = session.display_name();
                let provider = session.provider.as_str();
                targets.push((format!("Agent ({provider}): {title}"), pid));
            }
        }
        for terminal in self.companion_terminals.values() {
            if let Some(pid) = terminal.client.child_process_id() {
                let label = match &terminal.foreground_cmd {
                    Some(cmd) => format!("Terminal ({cmd}): {}", terminal.label),
                    None => format!("Terminal: {}", terminal.label),
                };
                targets.push((label, pid));
            }
        }
        targets
    }

    pub(crate) fn spawn_resource_stats_worker(&mut self) {
        if self.resource_stats_in_flight {
            return;
        }
        self.resource_stats_in_flight = true;
        let targets = self.resource_monitor_targets();
        let tx = self.worker_tx.clone();
        thread::spawn(move || {
            let rows = collect_resource_stats(targets);
            let _ = tx.send(WorkerEvent::ResourceStatsReady(rows));
        });
    }

    pub(crate) fn github_pr_agent_command_available(&self) -> bool {
        self.github_integration_enabled
            && matches!(self.gh_status, crate::model::GhStatus::Available)
    }

    pub(crate) fn persist_config_projects_from_runtime(&mut self) -> Result<()> {
        let existing_projects = self.config.projects.clone();
        self.config.projects = self
            .projects
            .iter()
            .filter(|project| !project.is_starting())
            .map(|project| runtime_project_to_config(project, &existing_projects))
            .collect();
        save_config(&self.paths.config_path, &self.config, &self.bindings)
    }

    pub(crate) fn persist_projects_to_config_and_store(&mut self) -> Result<()> {
        persist_runtime_projects_to_config_and_store(
            &self.projects,
            &mut self.config,
            &self.paths,
            &self.bindings,
            &self.session_store,
        )
    }

    pub(crate) fn filtered_palette_commands(
        &self,
        input: &str,
    ) -> Vec<&crate::keybindings::RuntimeBinding> {
        self.bindings
            .filtered_palette(input)
            .into_iter()
            .filter(|binding| {
                self.is_palette_action_available(binding.action)
                    && (binding.action != Action::NewAgentFromPr
                        || self.github_pr_agent_command_available())
            })
            .collect()
    }

    pub(crate) fn execute_command(&mut self, command: String) -> Result<()> {
        let command = command.trim();
        match command {
            "new-agent" => self.create_agent_for_selected_project(),
            "new-starting-agent" | "new-scratch-agent" => self.create_starting_agent(),
            "promote-starting-point"
            | "convert-starting-to-project"
            | "convert-scratch-to-project" => self.open_convert_starting_to_project_prompt(),
            "attach-starting-point" | "move-starting-to-project" | "move-scratch-to-project" => {
                self.open_move_starting_to_project_prompt()
            }
            "new-agent-from-pr" => self.open_new_agent_from_pr_prompt(),
            "new-agent-from-worktree" => self.create_agent_from_existing_worktree(),
            "fork-agent" => self.fork_selected_session(),
            "change-agent-provider" => self.open_change_agent_provider_prompt(),
            "change-default-provider" => self.open_change_default_provider_prompt(),
            "change-project-default-provider" => self.open_change_project_default_provider_prompt(),
            "change-theme" => self.open_change_theme_prompt(),
            "reload-config" => self.reload_config_from_disk(),
            "toggle-project-auto-reopen-agents" => self.toggle_project_auto_reopen_agents(),
            "toggle-agent-auto-reopen" => self.toggle_agent_auto_reopen(),
            "cleanup-worktrees" => self.open_worktree_cleanup(),
            "configure-startup-command" => self.open_configure_startup_command(),
            "configure-global-env" => self.open_configure_global_env(),
            "configure-project-env" => self.open_configure_project_env(),
            "rerun-startup-command-on-agent" => self.rerun_startup_command_on_agent(),
            "read-startup-command-logs" => self.open_startup_command_logs(),
            "pull-project" => self.refresh_selected_project(),
            "rebase-current-branch" => {
                self.rebase_selected_session_onto_base();
                Ok(())
            }
            "force-push-to-remote" => self.force_push_selected_session(),
            "delete-project" => self.delete_selected_project(),
            "remove-project" => self.remove_selected_project(),
            "delete-agent" => self.confirm_delete_selected_session(),
            "recover-deleted-agent" => self.open_recover_deleted_agent_prompt(),
            "next-related-agent" => self.select_next_related_agent(),
            "cancel-delegation" => self.cancel_selected_delegation(),
            "integrate-delegation" => self.integrate_selected_delegation(),
            "rename-agent" => self.open_rename_session(),
            "kill-running" => self.open_kill_running(),
            "reconnect-agent" => self.reconnect_selected_session(),
            "force-reconnect-agent" => self.force_reconnect_agent(),
            "show-agent" => self.activate_center_agent(),
            "show-terminal" => self.show_or_open_first_terminal(),
            "open-macro-bar" => self.open_macro_bar(),
            "paste-selection-to-terminal" => self.paste_selection_to_terminal(),
            "paste-selection-to-agent" => self.paste_selection_to_agent(),
            "new-terminal" => self.new_companion_terminal(),
            "add-project" => self.open_project_browser(),
            "search-projects" => {
                self.open_left_search();
                Ok(())
            }
            "copy-path" => self.copy_selected_path(),
            "open-worktree" => self.open_selected_worktree_in_default_editor(),
            "open-worktree-with" => self.open_worktree_editor_picker(),
            "open-current-pr" => self.open_current_pr_in_browser(),
            "copy-pr-url" => self.copy_selected_pr_url(),
            "go-to-pr-agent" => self.go_to_selected_pr_agent(),
            "link-stack-parent" => self.open_link_pr_stack_parent_prompt(),
            "clear-stack-parent" => self.clear_selected_pr_stack_parent(),
            "toggle-project" => {
                self.toggle_collapse_selected_project();
                Ok(())
            }
            "toggle-sidebar" => {
                self.left_collapsed = !self.left_collapsed;
                Ok(())
            }
            "toggle-git-pane" => {
                self.right_collapsed = !self.right_collapsed;
                if self.right_collapsed && self.focus == FocusPane::Files {
                    self.focus = FocusPane::Center;
                }
                Ok(())
            }
            "toggle-remove-git-pane" => {
                self.right_hidden = !self.right_hidden;
                self.normalize_focus_for_hidden_right_pane();
                Ok(())
            }
            "help" => {
                self.help_scroll = Some(0);
                Ok(())
            }
            "sort-agents-by-updated" => {
                self.sort_sessions_by_updated();
                Ok(())
            }
            "sort-agents-by-created" => {
                self.sort_sessions_by_created();
                Ok(())
            }
            "sort-agents-by-name" => {
                self.sort_sessions_by_name();
                Ok(())
            }
            "edit-macros" => {
                self.open_edit_macros();
                Ok(())
            }
            "input-debugging" => {
                self.prompt = PromptState::DebugInput {
                    lines: Vec::new(),
                    scroll_offset: 0,
                };
                Ok(())
            }
            "resource-monitor" => {
                self.open_resource_monitor();
                Ok(())
            }
            "toggle-diff-line-numbers" => {
                self.show_diff_line_numbers = !self.show_diff_line_numbers;
                self.config.ui.show_diff_line_numbers = self.show_diff_line_numbers;
                let save_result =
                    save_config(&self.paths.config_path, &self.config, &self.bindings);
                let _ = self.refresh_current_diff();
                let state = if self.show_diff_line_numbers {
                    "enabled"
                } else {
                    "disabled"
                };
                if let Err(err) = save_result {
                    self.set_error(format!(
                        "Diff line numbers {state} for this session, but couldn't persist the change to config: {err:#}"
                    ));
                } else {
                    let palette_key = self.bindings.label_for(Action::OpenPalette);
                    self.set_info(format!(
                        "Diff line numbers {state}. Press {palette_key} to open the palette and toggle back."
                    ));
                }
                Ok(())
            }
            "toggle-github-integration" => {
                self.github_integration_enabled = !self.github_integration_enabled;
                self.config.ui.github_integration = self.github_integration_enabled;
                let save_result =
                    save_config(&self.paths.config_path, &self.config, &self.bindings);
                if self.github_integration_enabled {
                    self.reload_pull_request_state();
                    self.activate_github_integration();
                    self.rebuild_left_items();
                } else {
                    self.pr_sync_enabled.store(false, Ordering::Relaxed);
                    self.reload_pull_request_state();
                    self.rebuild_left_items();
                }
                let state = if self.github_integration_enabled {
                    "enabled"
                } else {
                    "disabled"
                };
                if let Err(err) = save_result {
                    self.set_error(format!(
                        "GitHub integration {state} for this session, but couldn't persist the change to config: {err:#}"
                    ));
                } else {
                    self.set_info(format!("GitHub integration {state}."));
                }
                Ok(())
            }
            "toggle-randomized-pet-name-default" => {
                self.config.defaults.enable_randomized_pet_name_by_default =
                    !self.config.defaults.enable_randomized_pet_name_by_default;
                let save_result =
                    save_config(&self.paths.config_path, &self.config, &self.bindings);
                let state = if self.config.defaults.enable_randomized_pet_name_by_default {
                    "enabled — new agent prompts start with a random pet name"
                } else {
                    "disabled — new agent prompts start empty"
                };
                if let Err(err) = save_result {
                    self.set_error(format!(
                        "Random pet-name defaults {state} for this session, but couldn't persist the change to config: {err:#}"
                    ));
                } else {
                    let palette_key = self.bindings.label_for(Action::OpenPalette);
                    self.set_info(format!(
                        "Random pet-name defaults {state}. Press {palette_key} to toggle back."
                    ));
                }
                Ok(())
            }
            "toggle-pr-banner-position" => {
                self.pr_banner_at_bottom = !self.pr_banner_at_bottom;
                let pos = if self.pr_banner_at_bottom {
                    "bottom"
                } else {
                    "top"
                };
                self.config.ui.pr_banner_position = pos.to_string();
                if let Err(err) = save_config(&self.paths.config_path, &self.config, &self.bindings)
                {
                    self.set_error(format!(
                        "PR banner moved to {pos} for this session, but couldn't persist the change to config: {err:#}"
                    ));
                } else {
                    self.set_info(format!("PR banner moved to {pos} of agent pane."));
                }
                Ok(())
            }
            "force-redraw" => {
                self.force_redraw = true;
                self.set_info("Interface redrawn. All screen contents have been repainted.");
                Ok(())
            }
            "" => Ok(()),
            other => {
                self.set_error(format!("Unknown command: \"{other}\""));
                Ok(())
            }
        }
    }

    pub(crate) fn reload_config_from_disk(&mut self) -> Result<()> {
        self.spawn_config_reload_worker();
        self.set_busy("Reloading config.toml.");
        Ok(())
    }

    fn open_config_reload_failed_modal(&mut self, error: String) {
        self.prompt = PromptState::ConfigReloadFailed {
            error,
            recover_old_config: false,
            focus: ConfigReloadFailedFocus::Close,
        };
    }

    fn apply_reloaded_config(&mut self, mut config: Config) -> Result<()> {
        let bindings = RuntimeBindings::from_keys_config(&config.keys);
        self.interactive_patterns = bindings.interactive_byte_patterns();
        self.bindings = bindings;

        let (theme, theme_warning) = crate::theme::load_or_fallback(&config.ui.theme, &self.paths);
        self.theme = theme;
        self.show_diff_line_numbers = config.ui.show_diff_line_numbers;
        self.left_width_pct = config.ui.left_width_pct;
        self.right_width_pct = config.ui.right_width_pct;
        self.terminal_pane_height_pct = config.ui.terminal_pane_height_pct;
        self.staged_pane_height_pct = config.ui.staged_pane_height_pct;
        self.commit_pane_height_pct = config.ui.commit_pane_height_pct;
        self.github_integration_enabled = config.ui.github_integration;
        self.pr_banner_at_bottom = config.ui.pr_banner_position == "bottom";
        self.projects = load_projects(&self.session_store.load_projects()?, &config);
        persist_runtime_projects_to_config_and_store(
            &self.projects,
            &mut config,
            &self.paths,
            &self.bindings,
            &self.session_store,
        )?;
        self.projects.push(starting_project(&self.paths, &config)?);
        self.config = config;

        refresh_project_defaults(&mut self.projects, &self.config);
        self.clamp_files_cursor();
        self.selected_left = self
            .selected_left
            .min(self.projects.len().saturating_sub(1));
        self.rebuild_left_items();
        if self.selected_left >= self.left_items_cache.len() {
            self.selected_left = self.left_items_cache.len().saturating_sub(1);
        }
        self.update_branch_sync_sessions();
        if self.github_integration_enabled {
            self.reload_pull_request_state();
            self.activate_github_integration();
        } else {
            self.pr_sync_enabled.store(false, Ordering::Relaxed);
            self.reload_pull_request_state();
        }
        self.reload_changed_files();
        self.refresh_current_diff()?;
        if let Some(message) = theme_warning {
            self.set_warning(message);
        }
        Ok(())
    }

    pub(crate) fn open_edit_macros(&mut self) {
        let entries: Vec<MacroEditorEntry> = self
            .config
            .macros
            .entries
            .iter()
            .map(|(k, v)| MacroEditorEntry {
                name: k.clone(),
                description: v.description.clone(),
                text: v.text.clone(),
                surface: v.surface,
                submit: v.submit,
                focus_on_launch: v.focus_on_launch,
                ask_name: v.ask_name,
            })
            .collect();
        // Preserve declaration order from config file (IndexMap iteration order).
        self.prompt = PromptState::EditMacros {
            entries,
            selected: 0,
            editing: None,
            pending_delete: None,
        };
    }

    /// Return every macro matching `query`, searching name first, then the
    /// short description, then the full text in config declaration order.
    /// `surface` is a routing target, so the active pane does not filter the
    /// list. Macros that can run in the current context are always listed
    /// before unavailable ones, while preserving the existing order within
    /// each group.
    pub(crate) fn filtered_macros(&self, query: &str) -> Vec<(&str, &crate::config::MacroEntry)> {
        let needle = query.trim().to_lowercase();
        let mut matches = if needle.is_empty() {
            self.config
                .macros
                .entries
                .iter()
                .map(|(name, entry)| (name.as_str(), entry))
                .collect()
        } else {
            let mut name_matches = Vec::new();
            let mut description_matches = Vec::new();
            let mut text_matches = Vec::new();
            for (name, entry) in &self.config.macros.entries {
                if name.to_lowercase().contains(&needle) {
                    name_matches.push((name.as_str(), entry));
                } else if entry.description.to_lowercase().contains(&needle) {
                    description_matches.push((name.as_str(), entry));
                } else if entry.text.to_lowercase().contains(&needle) {
                    text_matches.push((name.as_str(), entry));
                }
            }
            name_matches.extend(description_matches);
            name_matches.extend(text_matches);
            name_matches
        };
        // Stable sort keeps declaration order (and search match quality) within
        // the available and unavailable groups.
        matches.sort_by_key(|(_, entry)| self.macro_unavailable_reason(entry).is_some());
        matches
    }

    pub(crate) fn left_items(&self) -> &[LeftItem] {
        &self.left_items_cache
    }

    /// Rebuild the sidebar while keeping the selected row stable by identity.
    ///
    /// Delegation lifecycle changes can move an origin between the project
    /// tree and Orchestrated work, or add/remove pending rows, which shifts every
    /// index below the change. Index-only selection would silently jump to a
    /// different agent.
    pub(crate) fn rebuild_left_items_preserving_selection(&mut self) {
        let target = self.selected_left_target();
        self.rebuild_left_items();
        if let Some(target) = target
            && !self.select_left_target(&target)
        {
            self.ensure_selectable_left_item();
        }
    }

    pub(crate) fn rebuild_left_items(&mut self) {
        // While a search filter is applied the rendered list is a subset of
        // the real tree, so the selected index can silently drift to a
        // different row whenever the list is rebuilt. Remember the selected
        // row by identity and restore it after the rebuild.
        let target = if self.left_search_is_filtering() {
            self.selected_left_target()
        } else {
            None
        };
        self.left_items_cache = left_search::build_filtered_left_items_with_delegations(
            &self.projects,
            &self.sessions,
            &self.groups,
            &self.delegations,
            &self.collapsed_projects,
            self.config.ui.empty_project_separator_min_projects,
            self.left_search_query(),
        );
        if let Some(target) = target
            && self.select_left_target(&target)
        {
            return;
        }
        self.ensure_selectable_left_item();
    }

    pub(crate) fn is_selectable_left_item(&self, index: usize) -> bool {
        self.left_items()
            .get(index)
            .is_some_and(|item| item.is_selectable())
    }

    pub(crate) fn next_selectable_left_item_after(&self, index: usize) -> Option<usize> {
        self.left_items()
            .iter()
            .enumerate()
            .skip(index.saturating_add(1))
            .find_map(|(idx, item)| item.is_selectable().then_some(idx))
    }

    pub(crate) fn previous_selectable_left_item_before(&self, index: usize) -> Option<usize> {
        self.left_items()
            .iter()
            .enumerate()
            .take(index)
            .rev()
            .find_map(|(idx, item)| item.is_selectable().then_some(idx))
    }

    pub(crate) fn ensure_selectable_left_item(&mut self) {
        if self.left_items_cache.is_empty() {
            self.selected_left = 0;
            return;
        }
        if self.selected_left >= self.left_items_cache.len() {
            self.selected_left = self.left_items_cache.len().saturating_sub(1);
        }
        if self.left_items_cache[self.selected_left].is_selectable() {
            return;
        }
        if let Some(next) = self.next_selectable_left_item_after(self.selected_left) {
            self.selected_left = next;
        } else if let Some(prev) = self.previous_selectable_left_item_before(self.selected_left) {
            self.selected_left = prev;
        }
    }

    pub(crate) fn sort_sessions_by_updated(&mut self) {
        let target = self.selected_left_target();
        self.sessions
            .sort_by_key(|b| std::cmp::Reverse(b.updated_at));
        self.rebuild_left_items();
        if let Some(target) = target {
            self.select_left_target(&target);
        }
        self.set_info("Agents sorted by most recently updated.");
    }

    pub(crate) fn sort_sessions_by_created(&mut self) {
        let target = self.selected_left_target();
        self.sessions
            .sort_by_key(|b| std::cmp::Reverse(b.created_at));
        self.rebuild_left_items();
        if let Some(target) = target {
            self.select_left_target(&target);
        }
        self.set_info("Agents sorted by creation date (newest first).");
    }

    pub(crate) fn sort_sessions_by_name(&mut self) {
        let target = self.selected_left_target();
        self.sessions.sort_by(|a, b| {
            a.display_name()
                .to_lowercase()
                .cmp(&b.display_name().to_lowercase())
        });
        self.rebuild_left_items();
        if let Some(target) = target {
            self.select_left_target(&target);
        }
        self.set_info("Agents sorted alphabetically by name.");
    }

    pub(crate) fn toggle_collapse_selected_project(&mut self) {
        if self.left_search_is_filtering() {
            self.set_info(
                "Projects stay expanded while a project filter is applied. Press Esc to clear the filter, then collapse a project.",
            );
            return;
        }
        // `selected_project` resolves the parent group for a selected session
        // row as well as for project and starting headers, so toggling works
        // from anywhere inside a group.
        let Some(project_id) = self.selected_project().map(|project| project.id.clone()) else {
            return;
        };
        let related_groups =
            related_group_indices_with_pending(&self.groups, &self.sessions, &self.delegations);
        let related_group_ids = related_section_group_ids(&self.groups, &related_groups);
        let has_visible_sessions =
            project_has_visible_sessions(&self.sessions, &project_id, &related_group_ids);
        if !has_visible_sessions {
            return;
        }
        if self.collapsed_projects.contains(&project_id) {
            self.collapsed_projects.remove(&project_id);
        } else {
            self.collapsed_projects.insert(project_id.clone());
        }
        self.rebuild_left_items();

        // Move selection to the toggled group so collapsing from a child
        // session leaves the cursor on the parent header.
        if let Some(new_index) = self.left_items().iter().position(|item| match item {
            LeftItem::Project(pi) => self.projects[*pi].id == project_id,
            LeftItem::StartingHeader | LeftItem::StartingEmpty => project_id == STARTING_PROJECT_ID,
            _ => false,
        }) {
            self.selected_left = new_index;
        }
    }

    pub(crate) fn selected_project(&self) -> Option<&Project> {
        match self.left_items().get(self.selected_left) {
            Some(LeftItem::Project(index)) => self.projects.get(*index),
            Some(LeftItem::Session(index)) => self.sessions.get(*index).and_then(|session| {
                self.projects
                    .iter()
                    .find(|project| project.id == session.project_id)
            }),
            Some(LeftItem::StartingHeader) | Some(LeftItem::StartingEmpty) => {
                self.projects.iter().find(|project| project.is_starting())
            }
            Some(LeftItem::EmptyProjectsSpacer)
            | Some(LeftItem::EmptyProjectsSeparator)
            | Some(LeftItem::Delegation(_))
            | Some(LeftItem::RelatedSeparator)
            | Some(LeftItem::RelatedGroupLabel(_))
            | Some(LeftItem::StartingSeparator) => None,
            None => None,
        }
    }

    pub(crate) fn project_explicit_default_provider(
        &self,
        project_id: &str,
    ) -> Option<ProviderKind> {
        self.projects
            .iter()
            .find(|project| project.id == project_id)
            .and_then(|project| project.explicit_default_provider.clone())
    }

    pub(crate) fn project_uses_explicit_default_provider(&self, project_id: &str) -> bool {
        self.project_explicit_default_provider(project_id).is_some()
    }

    pub(crate) fn project_allows_auto_reopen(&self, project_id: &str) -> bool {
        self.projects
            .iter()
            .find(|project| project.id == project_id)
            .and_then(|project| project.auto_reopen_agents)
            .unwrap_or(true)
    }

    pub(crate) fn selected_session(&self) -> Option<&AgentSession> {
        match self.left_items().get(self.selected_left) {
            Some(LeftItem::Session(index)) => self.sessions.get(*index),
            _ => None,
        }
    }

    /// Whether the right files/diff pane is hidden for the current selection.
    ///
    /// The user's global pane toggle always wins. In addition, starting
    /// workspaces are not git repositories, so the diff pane is hidden by
    /// default (and can be opted back in via config for the info pane).
    pub(crate) fn right_pane_hidden(&self) -> bool {
        if self.right_hidden {
            return true;
        }
        if !self.config.ui.hide_starting_right_pane
            || !self
                .selected_project()
                .is_some_and(|project| project.is_starting())
        {
            return false;
        }
        // Keep the starting pane hidden until the mission has something to
        // show: delegated children, pending delegations, or pull requests.
        // Once it does, the right pane is the only place that content appears.
        !self.selected_starting_mission_has_content()
    }

    /// Whether the selected starting mission has content worth showing in the
    /// right pane: pull requests, delegated children, or pending delegations.
    pub(crate) fn selected_starting_mission_has_content(&self) -> bool {
        let Some(session) = self.selected_session() else {
            return false;
        };
        if !session.is_starting() {
            return false;
        }
        if !self.selected_pr_section_rows().is_empty() {
            return true;
        }
        let group_ids = self.mission_group_ids_for(session);
        self.delegations.iter().any(|delegation| {
            delegation.parent_session_id == session.id || group_ids.contains(&delegation.group_id)
        }) || self.sessions.iter().any(|other| {
            other.id != session.id
                && (other.parent_session_id.as_deref() == Some(session.id.as_str())
                    || other
                        .group_id
                        .as_deref()
                        .is_some_and(|id| group_ids.iter().any(|gid| gid == id)))
        })
    }

    /// Group ids that belong to the mission rooted at `session`: its own group
    /// plus every group whose origin is the session. The origin does not always
    /// carry `group_id`, so both sources are needed.
    pub(crate) fn mission_group_ids_for(&self, session: &AgentSession) -> Vec<String> {
        let mut ids: Vec<String> = session.group_id.clone().into_iter().collect();
        for group in &self.groups {
            if group.origin_session_id.as_deref() == Some(session.id.as_str())
                && !ids.iter().any(|id| id == &group.id)
            {
                ids.push(group.id.clone());
            }
        }
        ids
    }

    /// Keeps pane focus valid when the right pane is hidden for the current
    /// selection. Without this, a starting agent selected by a background
    /// worker while the files pane was focused would leave keyboard input
    /// routed to a pane that is no longer visible.
    pub(crate) fn normalize_focus_for_hidden_right_pane(&mut self) {
        if self.focus == FocusPane::Files && self.right_pane_hidden() {
            self.focus = FocusPane::Center;
        }
    }

    pub(crate) fn project_name_for_session(&self, session: &AgentSession) -> String {
        self.projects
            .iter()
            .find(|p| p.id == session.project_id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "unknown".to_string())
    }

    pub(crate) fn configured_base_ref_for_session(&self, session: &AgentSession) -> String {
        if let Some(delegation) = self.delegation_for_session(&session.id)
            && let Some(base_ref) = delegation.base_ref.as_deref()
        {
            return base_ref.to_string();
        }
        self.projects
            .iter()
            .find(|p| p.id == session.project_id)
            .and_then(|p| p.leading_branch.clone())
            .unwrap_or_else(|| session.source_branch.clone())
    }

    pub(crate) fn fetch_branch_for_session(&self, session: &AgentSession) -> String {
        if self.delegation_for_session(&session.id).is_some() {
            return String::new();
        }
        let configured_base = self.configured_base_ref_for_session(session);
        if is_pinned_base_ref(&configured_base) {
            String::new()
        } else {
            configured_base
        }
    }

    pub(crate) fn change_base_for_session(
        &self,
        session: &AgentSession,
    ) -> Option<&BranchChangeBase> {
        self.change_bases.get(&session.id)
    }

    pub(crate) fn fork_commit_for_session(&self, session: &AgentSession) -> anyhow::Result<String> {
        self.change_bases
            .get(&session.id)
            .map(|change_base| change_base.fork_commit.clone())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Changes for \"{}\" are still refreshing. Try opening the diff again once the changes pane finishes loading.",
                    session.branch_name
                )
            })
    }

    /// Provider currently driving the session's live PTY, if any. After an
    /// in-place provider swap while the agent is still running, this returns
    /// the *original* provider until the user exits and relaunches — so the
    /// pane title doesn't lie about what's actually on screen.
    pub(crate) fn running_provider_for(&self, session: &AgentSession) -> ProviderKind {
        self.running_provider_pins
            .get(&session.id)
            .cloned()
            .unwrap_or_else(|| session.provider.clone())
    }

    pub(crate) fn reload_changed_files(&mut self) {
        self.reload_changed_files_with_status(true);
    }

    pub(crate) fn reload_changed_files_quiet(&mut self) {
        self.reload_changed_files_with_status(false);
    }

    fn reload_changed_files_with_status(&mut self, show_status: bool) {
        if self
            .selected_session()
            .is_some_and(|session| session.is_starting())
        {
            if let Ok(mut guard) = self.watched_worktree.lock() {
                *guard = None;
            }
            self.staged_files.clear();
            self.unstaged_files.clear();
            self.clamp_files_cursor();
            return;
        }
        let selected = self.selected_session().map(|s| {
            let configured_base_ref = self.configured_base_ref_for_session(s);
            let fetch_branch = self.fetch_branch_for_session(s);
            (
                s.id.clone(),
                PathBuf::from(&s.worktree_path),
                configured_base_ref,
                fetch_branch,
            )
        });
        let selected_id = selected
            .as_ref()
            .map(|(session_id, _, _, _)| session_id.clone());
        if selected_id != self.pr_section_session {
            self.pr_section_session = selected_id;
            self.select_current_pr_row();
        } else {
            self.clamp_pr_index();
        }
        // Keep the background poller in sync with the currently selected session.
        if let Ok(mut guard) = self.watched_worktree.lock() {
            *guard = selected
                .as_ref()
                .map(
                    |(session_id, path, base_ref, fetch_branch)| WatchedWorktree {
                        session_id: session_id.clone(),
                        path: path.clone(),
                        base_ref: base_ref.clone(),
                        fetch_branch: fetch_branch.clone(),
                    },
                );
        }
        match selected.as_ref() {
            Some((session_id, path, base_ref, fetch_branch)) => {
                let watched = WatchedWorktree {
                    session_id: session_id.clone(),
                    path: path.clone(),
                    base_ref: base_ref.clone(),
                    fetch_branch: fetch_branch.clone(),
                };
                let tx = self.worker_tx.clone();
                if show_status {
                    self.set_busy(format!(
                        "Refreshing changes against {} for {}.",
                        base_label_for_ref(&watched.base_ref),
                        watched.path.display()
                    ));
                }
                std::thread::spawn(move || {
                    let event = match branch_changes_for_watched(
                        &watched.path,
                        &watched.base_ref,
                        &watched.fetch_branch,
                    ) {
                        Ok((change_base, staged, unstaged)) => WorkerEvent::ChangedFilesReady {
                            watched,
                            quiet: !show_status,
                            staged,
                            unstaged,
                            change_base,
                        },
                        Err(err) => WorkerEvent::ChangedFilesFailed {
                            watched,
                            quiet: !show_status,
                            message: format!("Failed to refresh changes against base: {err}"),
                        },
                    };
                    let _ = tx.send(event);
                });
            }
            None => {
                self.staged_files.clear();
                self.unstaged_files.clear();
                self.clamp_files_cursor();
            }
        }
        // Opportunistically check PR status for the newly-selected session.
        if let Some((sid, _, _, _)) = selected {
            self.spawn_pr_check_for_session(&sid);
        }
    }

    pub(crate) fn selected_changed_file(&self) -> Option<&ChangedFile> {
        match self.right_section {
            RightSection::Staged => self.staged_files.get(self.files_index),
            RightSection::Unstaged => self.unstaged_files.get(self.files_index),
            RightSection::PullRequests | RightSection::CommitInput => None,
        }
    }

    pub(crate) fn current_files_len(&self) -> usize {
        match self.right_section {
            RightSection::Staged => self.staged_files.len(),
            RightSection::Unstaged => self.unstaged_files.len(),
            RightSection::PullRequests | RightSection::CommitInput => 0,
        }
    }

    pub(crate) fn clamp_files_cursor(&mut self) {
        if self.right_section == RightSection::PullRequests {
            if !self.pr_section_visible() {
                self.right_section = RightSection::Unstaged;
            }
            self.clamp_pr_index();
            return;
        }
        if self.right_section == RightSection::CommitInput {
            return;
        }
        let len = self.current_files_len();
        if len == 0 {
            self.files_index = 0;
        } else if self.files_index >= len {
            self.files_index = len.saturating_sub(1);
        }
    }

    pub(crate) fn has_files_search(&self) -> bool {
        !self.files_search.is_empty()
    }

    pub(crate) fn clear_files_search(&mut self) {
        self.files_search.clear();
        self.files_search_active = false;
    }

    pub(crate) fn update_files_search(&mut self, query: String) -> bool {
        self.files_search.set_text(query);
        if self.files_search.is_empty() {
            return false;
        }
        self.select_files_search_match(0)
    }

    pub(crate) fn advance_files_search_match(&mut self) -> bool {
        let matches = self.files_search_matches();
        if matches.is_empty() {
            return false;
        }

        let current = (self.right_section, self.files_index);
        let next_index = matches
            .iter()
            .position(|candidate| *candidate == current)
            .map(|index| (index + 1) % matches.len())
            .unwrap_or(0);

        self.apply_files_match(matches[next_index]);
        true
    }

    fn select_files_search_match(&mut self, match_index: usize) -> bool {
        let matches = self.files_search_matches();
        if matches.is_empty() {
            return false;
        }

        let target = matches[match_index.min(matches.len().saturating_sub(1))];
        self.apply_files_match(target);
        true
    }

    fn apply_files_match(&mut self, target: (RightSection, usize)) {
        self.right_section = target.0;
        self.files_index = target.1;
        self.clamp_files_cursor();
    }

    fn files_search_matches(&self) -> Vec<(RightSection, usize)> {
        if self.files_search.is_empty() {
            return Vec::new();
        }

        let needle = self.files_search.text.to_lowercase();
        let mut matches = Vec::new();
        matches.extend(
            self.unstaged_files
                .iter()
                .enumerate()
                .filter(|(_, file)| file.path.to_lowercase().contains(&needle))
                .map(|(index, _)| (RightSection::Unstaged, index)),
        );
        matches
    }

    pub(crate) fn open_rename_session(&mut self) -> Result<()> {
        if let Some(session) = self.selected_session().cloned() {
            let current_name = session
                .title
                .clone()
                .unwrap_or_else(|| session.branch_name.clone());
            let rename_branch = !session.is_starting();
            self.input_target = InputTarget::None;
            self.fullscreen_overlay = FullscreenOverlay::None;
            self.prompt = PromptState::RenameSession {
                session_id: session.id,
                input: TextInput::with_text(current_name)
                    .with_char_map(crate::git::agent_name_char_map),
                rename_branch,
            };
        } else {
            self.set_error("No agent session selected.");
        }
        Ok(())
    }

    pub(crate) fn apply_rename_session(
        &mut self,
        session_id: &str,
        new_name: String,
        rename_branch: bool,
    ) {
        let name = new_name.trim().to_string();
        if name.is_empty() {
            self.set_error("Name cannot be empty.");
            return;
        }
        if !git::is_valid_agent_name(&name) {
            self.set_error(
                "Agent name may only contain letters, digits, dashes, underscores, or slashes. \
                 It cannot start with \"-\" or \"/\", end with \"/\", or contain \"//\".",
            );
            return;
        }

        let is_starting = self
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .is_some_and(|s| s.is_starting());

        // Capture the previous title before mutating, in case we need to
        // revert on a failed branch rename.
        let previous_title = self
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .and_then(|s| s.title.clone());

        // Always update the display title immediately.
        if let Some(session) = self.sessions.iter_mut().find(|s| s.id == session_id) {
            session.title = Some(name.clone());
            session.updated_at = Utc::now();
        }
        if let Some(session) = self.sessions.iter().find(|s| s.id == session_id) {
            let _ = self.session_store.upsert_session(session);
        }
        self.rebuild_left_items();

        // Optionally rename the git branch in a background worker. Starting
        // agents have no branch; only their display title changes.
        if rename_branch && !is_starting {
            let Some(session) = self.sessions.iter().find(|s| s.id == session_id) else {
                return;
            };
            let old_branch = session.branch_name.clone();
            if name == old_branch {
                self.set_info(format!("Renamed agent to \"{name}\"."));
                return;
            }
            let worktree = session.worktree_path.clone();
            let sid = session.id.clone();
            let new_branch = name.clone();
            let tx = self.worker_tx.clone();
            std::thread::spawn(move || {
                let result = git::rename_branch(Path::new(&worktree), &old_branch, &new_branch)
                    .map_err(|e| e.to_string());
                let _ = tx.send(WorkerEvent::BranchRenameCompleted {
                    session_id: sid,
                    new_branch,
                    previous_title,
                    result,
                });
            });
            self.set_busy(format!("Renaming branch to \"{name}\"\u{2026}"));
        } else {
            self.set_info(format!("Renamed agent to \"{name}\"."));
            self.update_branch_sync_sessions();
        }
    }

    pub(crate) fn mark_session_status(&mut self, session_id: &str, status: SessionStatus) {
        if let Some(session) = self
            .sessions
            .iter_mut()
            .find(|candidate| candidate.id == session_id)
        {
            if session.status == status {
                return;
            }
            session.status = status;
            session.updated_at = Utc::now();
            let _ = self.session_store.upsert_session(session);
        }
    }

    pub(crate) fn mark_session_desired_running(&mut self, session_id: &str, desired: bool) {
        if let Some(session) = self
            .sessions
            .iter_mut()
            .find(|candidate| candidate.id == session_id)
        {
            if session.desired_running == desired {
                return;
            }
            session.desired_running = desired;
            session.updated_at = Utc::now();
            let _ = self.session_store.upsert_session(session);
        } else {
            let _ = self.session_store.set_desired_running(session_id, desired);
        }
    }

    pub(crate) fn mark_session_provider_started(&mut self, session_id: &str) {
        let Some(session) = self
            .sessions
            .iter_mut()
            .find(|candidate| candidate.id == session_id)
        else {
            return;
        };

        let provider = session.provider.clone();
        if !session.mark_provider_started(&provider) {
            return;
        }

        session.updated_at = Utc::now();
        let _ = self.session_store.upsert_session(session);
    }

    /// Refreshes the shared session snapshot used by the branch-sync worker.
    pub(crate) fn update_branch_sync_sessions(&self) {
        if let Ok(mut guard) = self.branch_sync_sessions.lock() {
            *guard = self
                .sessions
                .iter()
                .filter(|session| !session.is_starting())
                .map(|s| BranchSyncEntry {
                    session_id: s.id.clone(),
                    worktree_path: s.worktree_path.clone(),
                    branch_name: s.branch_name.clone(),
                    base_ref: self.configured_base_ref_for_session(s),
                    fetch_branch: self.fetch_branch_for_session(s),
                })
                .collect();
        }
    }

    /// Derives a companion terminal status for a session from the multi-terminal map.
    /// Running if any terminal exists for this session, NotLaunched otherwise.
    pub(crate) fn companion_terminal_status(&self, session_id: &str) -> CompanionTerminalStatus {
        if self.session_terminal_count(session_id) > 0 {
            CompanionTerminalStatus::Running
        } else {
            CompanionTerminalStatus::NotLaunched
        }
    }

    pub(crate) fn selected_companion_terminal_status(&self) -> CompanionTerminalStatus {
        self.selected_session()
            .map(|session| self.companion_terminal_status(&session.id))
            .unwrap_or(CompanionTerminalStatus::NotLaunched)
    }

    pub(crate) fn clear_companion_terminals_for_session(&mut self, session_id: &str) {
        self.companion_terminals
            .retain(|_, t| t.session_id != session_id);
        if let Some(ref id) = self.active_terminal_id
            && !self.companion_terminals.contains_key(id)
        {
            self.active_terminal_id = None;
        }
    }

    pub(crate) fn running_process_count(&self) -> usize {
        self.providers.len() + self.companion_terminals.len()
    }

    pub(crate) fn running_companion_terminal_count(&self) -> usize {
        self.companion_terminals.len()
    }

    /// Returns all running companion terminals as (terminal_id, terminal) pairs,
    /// sorted by creation order (terminal_id encodes the counter).
    pub(crate) fn terminal_items(&self) -> Vec<(&String, &CompanionTerminal)> {
        let mut items: Vec<_> = self.companion_terminals.iter().collect();
        items.sort_by_key(|(id, _)| (*id).clone());
        items
    }

    pub(crate) fn has_terminal_items(&self) -> bool {
        !self.companion_terminals.is_empty()
    }

    pub(crate) fn clamp_terminal_cursor(&mut self) {
        let count = self.terminal_items().len();
        if count == 0 {
            self.selected_terminal_index = 0;
            if self.left_section == LeftSection::Terminals {
                self.left_section = LeftSection::Projects;
            }
        } else if self.selected_terminal_index >= count {
            self.selected_terminal_index = count.saturating_sub(1);
        }
    }

    pub(crate) fn next_terminal_id(&mut self) -> String {
        self.terminal_counter += 1;
        format!("term-{}", self.terminal_counter)
    }

    /// Returns the number of running companion terminals for a given session.
    pub(crate) fn session_terminal_count(&self, session_id: &str) -> usize {
        self.companion_terminals
            .values()
            .filter(|t| t.session_id == session_id)
            .count()
    }

    pub(crate) fn selected_terminal_surface_client(&self) -> Option<&PtyClient> {
        match self.session_surface {
            SessionSurface::Agent => {
                let session_id = self.selected_session()?.id.as_str();
                self.providers.get(session_id)
            }
            SessionSurface::Terminal => {
                let id = self.active_terminal_id.as_ref()?;
                self.companion_terminals.get(id).map(|t| &t.client)
            }
        }
    }

    /// Refresh `self.snapshot_buf` from the currently selected terminal
    /// surface, reusing the existing cell allocation. Returns `true` if a
    /// provider was found and the snapshot was updated.
    pub(crate) fn refresh_snapshot_buf(&mut self) -> bool {
        let (client_id, client): (String, Option<&PtyClient>) = match self.session_surface {
            SessionSurface::Agent => {
                let session_id = match self.selected_session() {
                    Some(s) => s.id.clone(),
                    None => return false,
                };
                let provider = self.providers.get(&session_id);
                (session_id, provider)
            }
            SessionSurface::Terminal => {
                let id = match self.active_terminal_id.as_ref() {
                    Some(id) => id.clone(),
                    None => return false,
                };
                let provider = self.companion_terminals.get(&id).map(|t| &t.client);
                (id, provider)
            }
        };
        if let Some(provider) = client {
            if self.last_snapshot_id.as_deref() != Some(&client_id) {
                provider.mark_dirty();
                self.last_snapshot_id = Some(client_id);
                self.terminal_selection = None;
                self.terminal_selection_text = None;
            }
            provider.snapshot_into(&mut self.snapshot_buf);
            true
        } else {
            false
        }
    }
}

/// Re-resolve the in-memory `default_provider` for each project against the
/// current config. Projects with an explicit `default_provider` keep their
/// override; projects without one pick up the new global default.
pub(crate) fn refresh_project_defaults(projects: &mut [Project], config: &Config) {
    let fallback = config.default_provider();
    for project in projects.iter_mut() {
        project.default_provider = project
            .explicit_default_provider
            .clone()
            .unwrap_or_else(|| fallback.clone());
    }
}

pub(crate) fn load_projects(
    project_configs: &[crate::config::ProjectConfig],
    config: &Config,
) -> Vec<Project> {
    let mut projects = Vec::new();
    for project in project_configs {
        let (path, missing) = match crate::config::expand_path(&project.path) {
            Some(expanded) => {
                let p = PathBuf::from(&expanded);
                let missing = !p.exists() || !git::is_git_repo(&p);
                (p, missing)
            }
            None => {
                // Unsafe or invalid path – treat as missing.
                (PathBuf::from(&project.path), true)
            }
        };
        let provider = project
            .default_provider
            .as_deref()
            .map(ProviderKind::from_str)
            .unwrap_or_else(|| config.default_provider());
        let current_branch = if missing {
            String::new()
        } else {
            git::current_branch(&path).unwrap_or_else(|_| "main".to_string())
        };
        let leading_branch = project
            .leading_branch
            .clone()
            .or_else(|| (!missing).then(|| leading_branch_for_project(&path, &current_branch)));
        projects.push(Project {
            id: project.id.clone(),
            name: project.name.clone().unwrap_or_else(|| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("project")
                    .to_string()
            }),
            path: path.to_string_lossy().to_string(),
            explicit_default_provider: project
                .default_provider
                .as_deref()
                .map(ProviderKind::from_str),
            default_provider: provider,
            leading_branch,
            auto_reopen_agents: project.auto_reopen_agents,
            startup_command: project.startup_command.clone(),
            env: project.env.clone(),
            current_branch,
            branch_status: ProjectBranchStatus::Unknown,
            path_missing: missing,
        });
    }
    projects
}

/// Turn an agent name into a safe directory component for the starting root.
/// Slashes and other path separators are collapsed into dashes so a starting
/// agent can never escape its workspace directory.
pub(crate) fn starting_workspace_dir_name(requested: &str) -> String {
    let mut name = String::new();
    for ch in requested.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            name.push(ch);
        } else if !name.ends_with('-') {
            name.push('-');
        }
    }
    let trimmed = name.trim_matches(['-', '_']);
    if trimmed.is_empty() {
        "starting".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Pick the default destination shown when converting a starting agent into a
/// new project. Prefers `~/<sanitized label>` and adds a numeric suffix when
/// that path already exists or is registered as a project, so the prompt opens
/// with a usable default instead of an error the user only discovers after
/// pressing Enter.
pub(crate) fn default_starting_project_destination(
    home: &Path,
    label: &str,
    projects: &[Project],
) -> PathBuf {
    let base = starting_workspace_dir_name(label);
    let registered = projects
        .iter()
        .filter(|project| !project.is_starting())
        .map(|project| PathBuf::from(&project.path))
        .collect::<Vec<_>>();
    for attempt in 1..=999u16 {
        let name = if attempt == 1 {
            base.clone()
        } else {
            format!("{base}-{attempt}")
        };
        let candidate = home.join(name);
        let candidate_key = candidate
            .canonicalize()
            .unwrap_or_else(|_| candidate.clone());
        let taken = std::fs::symlink_metadata(&candidate).is_ok()
            || registered
                .iter()
                .any(|path| path.canonicalize().unwrap_or_else(|_| path.clone()) == candidate_key);
        if !taken {
            return candidate;
        }
    }
    home.join(base)
}

/// Drop sessions from the old scratch workspace. Those rows are legacy now;
/// keeping them would let auto-reopen launch an invisible provider process
/// because their project id no longer resolves.
pub(crate) fn drop_legacy_starting_sessions(sessions: Vec<AgentSession>) -> Vec<AgentSession> {
    sessions
        .into_iter()
        .filter(|session| session.project_id != LEGACY_STARTING_PROJECT_ID)
        .collect()
}

/// Drop delegations that referenced a legacy scratch session. Keeping them
/// could surface stale pending work under Orchestrated work with no parent.
pub(crate) fn drop_legacy_starting_delegations(
    delegations: Vec<Delegation>,
    legacy_session_ids: &HashSet<String>,
) -> Vec<Delegation> {
    delegations
        .into_iter()
        .filter(|delegation| {
            !legacy_session_ids.contains(&delegation.parent_session_id)
                && delegation
                    .child_session_id
                    .as_deref()
                    .is_none_or(|id| !legacy_session_ids.contains(id))
        })
        .collect()
}

/// Build the built-in starting folder. It is added to the runtime project
/// list on boot and config reload, but intentionally omitted from every
/// config/SQLite project write.
pub(crate) fn starting_project(paths: &YvoPaths, config: &Config) -> Result<Project> {
    let root = paths.starting_root();
    std::fs::create_dir_all(&root).map_err(|err| {
        anyhow::anyhow!(
            "failed to create starting folder directory {}: {err}",
            root.display()
        )
    })?;
    Ok(Project {
        id: STARTING_PROJECT_ID.to_string(),
        name: STARTING_PROJECT_NAME.to_string(),
        path: root.to_string_lossy().to_string(),
        explicit_default_provider: None,
        default_provider: config.default_provider(),
        leading_branch: None,
        auto_reopen_agents: None,
        startup_command: None,
        env: std::collections::BTreeMap::new(),
        current_branch: String::new(),
        branch_status: ProjectBranchStatus::Unknown,
        path_missing: false,
    })
}

pub(crate) fn persist_runtime_projects_to_config_and_store(
    projects: &[Project],
    config: &mut Config,
    paths: &YvoPaths,
    bindings: &RuntimeBindings,
    session_store: &SessionStore,
) -> Result<()> {
    let existing_projects = config.projects.clone();
    let stored_project_configs = projects
        .iter()
        .filter(|project| !project.is_starting())
        .map(|project| runtime_project_to_config(project, &existing_projects))
        .collect::<Vec<_>>();
    let config_project_configs = stored_project_configs
        .iter()
        .cloned()
        .map(|mut project| {
            project.leading_branch = None;
            project
        })
        .collect::<Vec<_>>();

    let stored_projects = session_store.load_projects()?;
    for (index, project_config) in stored_project_configs.iter().enumerate() {
        let stored_project = stored_projects.iter().find(|stored| {
            stored.id == project_config.id || same_expanded_project_path(stored, project_config)
        });
        if stored_project != Some(project_config) {
            session_store.upsert_project_at(project_config, index as i64)?;
        }
    }

    if config.projects != config_project_configs {
        config.projects = config_project_configs;
        save_config(&paths.config_path, config, bindings)?;
    }

    Ok(())
}

pub(crate) fn sync_config_projects_with_store(
    config: &mut Config,
    paths: &YvoPaths,
    bindings: &RuntimeBindings,
    session_store: &SessionStore,
) -> Result<()> {
    validate_project_records("config.toml", &config.projects)?;
    let mut stored = session_store.load_projects()?;
    validate_project_records("SQLite", &stored)?;

    let mut changed_config = false;
    let mut changed_store = false;
    let mut merged = config.projects.clone();

    for (index, cfg_project) in config.projects.iter().enumerate() {
        match stored.iter().position(|stored_project| {
            stored_project.id == cfg_project.id
                || same_expanded_project_path(stored_project, cfg_project)
        }) {
            Some(stored_index) => {
                let stored_project = &stored[stored_index];
                let (merged_config_project, merged_stored_project) =
                    merge_project_records(cfg_project, stored_project)?;
                if &merged_config_project != cfg_project {
                    merged[index] = merged_config_project;
                    changed_config = true;
                }
                if &merged_stored_project != stored_project {
                    session_store.upsert_project_at(&merged_stored_project, stored_index as i64)?;
                    stored[stored_index] = merged_stored_project;
                    changed_store = true;
                }
            }
            None => {
                session_store.upsert_project_at(cfg_project, index as i64)?;
                changed_store = true;
                stored.push(cfg_project.clone());
            }
        }
    }

    for stored_project in stored {
        let exists = merged.iter().any(|cfg_project| {
            cfg_project.id == stored_project.id
                || same_expanded_project_path(cfg_project, &stored_project)
        });
        if !exists {
            let mut portable = stored_project;
            portable.path = portable_project_path(&portable.path);
            merged.push(portable);
            changed_config = true;
        }
    }

    if changed_config {
        config.projects = merged;
        save_config(&paths.config_path, config, bindings)?;
    } else if changed_store {
        // Keep the on-disk config normalized when the database was repaired
        // from config-only projects.
        save_config(&paths.config_path, config, bindings)?;
    }
    Ok(())
}

fn validate_project_records(source: &str, projects: &[crate::config::ProjectConfig]) -> Result<()> {
    for (index, project) in projects.iter().enumerate() {
        if project.id == STARTING_PROJECT_ID || project.id == LEGACY_STARTING_PROJECT_ID {
            anyhow::bail!(
                "Project sync conflict in {source}: project id \"{}\" is reserved. Choose a different id in config.toml.",
                project.id
            );
        }
        for other in projects.iter().skip(index + 1) {
            if project.id == other.id {
                anyhow::bail!(
                    "Project sync conflict in {source}: duplicate project id \"{}\". Remove or rename one [[projects]] entry, then restart yvo.",
                    project.id
                );
            }
            if same_expanded_project_path(project, other) {
                anyhow::bail!(
                    "Project sync conflict in {source}: duplicate project path \"{}\". Remove one duplicate project entry, then restart yvo.",
                    expanded_project_path(project).unwrap_or_else(|| project.path.clone())
                );
            }
        }
    }
    Ok(())
}

fn merge_project_records(
    config_project: &crate::config::ProjectConfig,
    stored_project: &crate::config::ProjectConfig,
) -> Result<(crate::config::ProjectConfig, crate::config::ProjectConfig)> {
    let config_path = expanded_project_path(config_project);
    let stored_path = expanded_project_path(stored_project);
    if config_project.id == stored_project.id && config_path != stored_path {
        anyhow::bail!(
            "Project sync conflict for id \"{}\": config.toml points to \"{}\" but SQLite points to \"{}\". Edit config.toml or remove/re-add the project so both stores agree.",
            config_project.id,
            config_project.path,
            stored_project.path
        );
    }
    if config_path == stored_path && config_project.id != stored_project.id {
        anyhow::bail!(
            "Project sync conflict for path \"{}\": config.toml uses id \"{}\" but SQLite uses id \"{}\". Edit config.toml or remove/re-add the project so both stores agree.",
            config_path.unwrap_or_else(|| config_project.path.clone()),
            config_project.id,
            stored_project.id
        );
    }

    let mut merged_config = config_project.clone();
    let mut merged_stored = stored_project.clone();

    sync_config_authoritative_project_field(&mut merged_config.name, &mut merged_stored.name);
    sync_config_authoritative_project_field(
        &mut merged_config.default_provider,
        &mut merged_stored.default_provider,
    );
    if merged_stored.leading_branch.is_none() {
        merged_stored.leading_branch = merged_config.leading_branch.clone();
    }
    merged_config.leading_branch = None;
    sync_config_authoritative_project_field(
        &mut merged_config.startup_command,
        &mut merged_stored.startup_command,
    );
    sync_config_authoritative_project_field(
        &mut merged_config.auto_reopen_agents,
        &mut merged_stored.auto_reopen_agents,
    );
    merged_stored.env = merged_config.env.clone();

    Ok((merged_config, merged_stored))
}

fn sync_config_authoritative_project_field<T>(
    config_value: &mut Option<T>,
    stored_value: &mut Option<T>,
) where
    T: Clone,
{
    match config_value.as_ref() {
        Some(config) => {
            *stored_value = Some(config.clone());
        }
        None => {
            *config_value = stored_value.clone();
        }
    }
}

fn same_expanded_project_path(
    left: &crate::config::ProjectConfig,
    right: &crate::config::ProjectConfig,
) -> bool {
    expanded_project_path(left).is_some_and(|left_path| {
        expanded_project_path(right).is_some_and(|right_path| left_path == right_path)
    })
}

fn expanded_project_path(project: &crate::config::ProjectConfig) -> Option<String> {
    crate::config::expand_path(&project.path)
}

pub(crate) fn portable_project_path(path: &str) -> String {
    let Some(home) = home::home_dir() else {
        return path.to_string();
    };
    let path_buf = Path::new(path);
    if let Ok(relative) = path_buf.strip_prefix(&home) {
        let relative = relative.to_string_lossy();
        if relative.is_empty() {
            "$HOME".to_string()
        } else {
            format!("$HOME/{}", relative)
        }
    } else {
        path.to_string()
    }
}

pub(crate) fn runtime_project_to_config(
    project: &Project,
    existing_projects: &[crate::config::ProjectConfig],
) -> crate::config::ProjectConfig {
    let path = existing_projects
        .iter()
        .find(|existing| {
            existing.id == project.id
                && expanded_project_path(existing).is_some_and(|expanded| expanded == project.path)
        })
        .map(|existing| existing.path.clone())
        .unwrap_or_else(|| portable_project_path(&project.path));

    crate::config::ProjectConfig {
        id: project.id.clone(),
        path,
        name: Some(project.name.clone()),
        default_provider: project
            .explicit_default_provider
            .as_ref()
            .map(|provider| provider.as_str().to_string()),
        leading_branch: project.leading_branch.clone(),
        auto_reopen_agents: project.auto_reopen_agents,
        startup_command: project.startup_command.clone(),
        env: project.env.clone(),
    }
}

// ── Resource monitor helpers ───────────────────────────────────────────────

/// Collect CPU and memory stats for yvo itself plus each labeled target
/// process tree. Runs on a background thread — no `&self` needed.
fn collect_resource_stats(targets: Vec<(String, u32)>) -> Vec<ResourceStats> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

    let mut sys = System::new();
    let refresh_kind = ProcessRefreshKind::nothing().with_cpu().with_memory();
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh_kind);

    let mut rows = Vec::new();

    // Row: yvo itself.
    let self_pid = Pid::from_u32(std::process::id());
    if let Some(proc_info) = sys.process(self_pid) {
        rows.push(ResourceStats {
            label: "yvo (this process)".into(),
            pid: Some(std::process::id()),
            cpu_percent: proc_info.cpu_usage(),
            rss_bytes: proc_info.memory(),
            process_count: 1,
            children: Vec::new(),
        });
    }

    // Rows: each labeled target (agents and companion terminals).
    for (label, root_pid) in &targets {
        let (cpu, rss, count, children) = aggregate_tree(&sys, Pid::from_u32(*root_pid));
        rows.push(ResourceStats {
            label: label.clone(),
            pid: Some(*root_pid),
            cpu_percent: cpu,
            rss_bytes: rss,
            process_count: count,
            children,
        });
    }

    // Total row.
    let total_cpu: f32 = rows.iter().map(|r| r.cpu_percent).sum();
    let total_rss: u64 = rows.iter().map(|r| r.rss_bytes).sum();
    let total_procs: usize = rows.iter().map(|r| r.process_count).sum();
    rows.push(ResourceStats {
        label: "TOTAL".into(),
        pid: None,
        cpu_percent: total_cpu,
        rss_bytes: total_rss,
        process_count: total_procs,
        children: Vec::new(),
    });

    rows
}

/// Check whether `pid` is a descendant (child, grandchild, ...) of `ancestor`
/// by walking up the process tree.
fn is_descendant_of(sys: &sysinfo::System, pid: sysinfo::Pid, ancestor: sysinfo::Pid) -> bool {
    use sysinfo::Pid;

    let mut current = pid;
    // Depth limit prevents infinite loops if the tree has a cycle (shouldn't
    // happen, but be defensive).
    for _ in 0..64 {
        if let Some(proc) = sys.process(current) {
            if let Some(parent) = proc.parent() {
                if parent == ancestor {
                    return true;
                }
                if parent == Pid::from_u32(0) {
                    return false;
                }
                current = parent;
            } else {
                return false;
            }
        } else {
            return false;
        }
    }
    false
}

/// Aggregate CPU% and RSS across a root PID and all its descendants.
/// Returns `(total_cpu, total_rss, process_count, top_children)` where
/// `top_children` contains the top 10 individual processes by RSS.
fn aggregate_tree(
    sys: &sysinfo::System,
    root: sysinfo::Pid,
) -> (f32, u64, usize, Vec<ProcessInfo>) {
    let mut cpu = 0.0f32;
    let mut rss = 0u64;
    let mut count = 0usize;
    let mut children = Vec::new();
    for (pid, proc_info) in sys.processes() {
        if *pid == root || is_descendant_of(sys, *pid, root) {
            cpu += proc_info.cpu_usage();
            rss += proc_info.memory();
            count += 1;
            children.push(ProcessInfo {
                name: proc_info.name().to_string_lossy().into_owned(),
                pid: pid.as_u32(),
                cpu_percent: proc_info.cpu_usage(),
                rss_bytes: proc_info.memory(),
            });
        }
    }
    children.sort_by_key(|b| std::cmp::Reverse(b.rss_bytes));
    children.truncate(10);
    (cpu, rss, count, children)
}

pub(crate) fn provider_config(config: &Config, provider: &ProviderKind) -> ProviderCommandConfig {
    config
        .providers
        .get(provider.as_str())
        .cloned()
        .unwrap_or_else(|| ProviderCommandConfig {
            command: provider.as_str().to_string(),
            ..Default::default()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yvo_mouse_capture_keeps_hover_motion_untracked() {
        assert!(YVO_ENABLE_MOUSE_CAPTURE_SEQUENCE.contains("\x1b[?1000h"));
        assert!(YVO_ENABLE_MOUSE_CAPTURE_SEQUENCE.contains("\x1b[?1002h"));
        assert!(YVO_ENABLE_MOUSE_CAPTURE_SEQUENCE.contains("\x1b[?1006h"));
        assert!(
            !YVO_ENABLE_MOUSE_CAPTURE_SEQUENCE.contains("\x1b[?1003h"),
            "all-motion tracking competes with terminal-side link hover detection"
        );
    }

    fn test_project(id: &str) -> Project {
        Project {
            id: id.to_string(),
            name: id.to_string(),
            path: format!("/tmp/{id}"),
            explicit_default_provider: None,
            default_provider: ProviderKind::from_str("codex"),
            leading_branch: Some("main".to_string()),
            auto_reopen_agents: None,
            startup_command: None,
            env: Default::default(),
            current_branch: "main".to_string(),
            branch_status: ProjectBranchStatus::Unknown,
            path_missing: false,
        }
    }

    fn test_session(id: &str, project_id: &str, created_offset: i64) -> AgentSession {
        let now = Utc::now() + chrono::Duration::seconds(created_offset);
        AgentSession {
            id: id.to_string(),
            project_id: project_id.to_string(),
            project_path: Some(format!("/tmp/{project_id}")),
            provider: ProviderKind::from_str("codex"),
            source_branch: "main".to_string(),
            branch_name: id.to_string(),
            worktree_path: format!("/tmp/worktrees/{id}"),
            title: None,
            role: crate::model::AgentRole::Worker,
            launch_mode: None,
            started_providers: Vec::new(),
            provider_session_ids: Default::default(),
            desired_running: false,
            auto_reopen_enabled: true,
            status: SessionStatus::Detached,
            group_id: None,
            parent_session_id: None,
            created_at: now,
            updated_at: now,
        }
    }

    fn test_pending_delegation(
        id: &str,
        group_id: &str,
        parent_session_id: &str,
        project_id: &str,
        title: &str,
    ) -> Delegation {
        let now = Utc::now();
        Delegation {
            id: id.to_string(),
            group_id: group_id.to_string(),
            parent_session_id: parent_session_id.to_string(),
            child_session_id: None,
            depth: 1,
            iteration: 1,
            title: title.to_string(),
            request_key: None,
            brief_path: format!("/tmp/delegations/{id}/brief.md"),
            project_id: Some(project_id.to_string()),
            repo_path: Some(format!("/tmp/{project_id}")),
            base_mode: BaseMode::ParentHead,
            base_ref: Some("abc123".to_string()),
            base_label: Some("parent @ abc123".to_string()),
            requested_name: Some(id.to_string()),
            provider: Some("codex".to_string()),
            launch_mode: None,
            state: DelegationState::Queued,
            state_reason: Some("waiting for a worker slot".to_string()),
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

    #[test]
    fn deleted_agent_filter_matches_title_branch_provider_and_path() {
        let mut session = test_session("recover-branch", "project-1", 0);
        session.title = Some("Refactor search picker".to_string());
        session.provider = ProviderKind::from_str("opencode");
        session.worktree_path = "/tmp/worktrees/search-picker".to_string();
        let entries = vec![crate::storage::DeletedAgentSession {
            session,
            deleted_at: Utc::now(),
        }];

        for filter in ["refactor", "branch", "open", "picker"] {
            assert_eq!(deleted_agent_indices_for_filter(&entries, filter), vec![0]);
        }
        assert!(deleted_agent_indices_for_filter(&entries, "missing").is_empty());
    }

    #[test]
    fn build_left_items_does_not_split_below_threshold() {
        let projects = vec![
            test_project("project-1"),
            test_project("project-2"),
            test_project("project-3"),
            test_project("project-4"),
        ];
        let sessions = vec![test_session("session-1", "project-2", 0)];

        let items = build_left_items(&projects, &sessions, &[], &HashSet::new(), 5);

        assert_eq!(
            items,
            vec![
                LeftItem::Project(0),
                LeftItem::Project(1),
                LeftItem::Session(0),
                LeftItem::Project(2),
                LeftItem::Project(3),
            ]
        );
    }

    fn test_starting_project() -> Project {
        let mut project = test_project(STARTING_PROJECT_ID);
        project.name = STARTING_PROJECT_NAME.to_string();
        project.path = "/tmp/yvo-starting".to_string();
        project.current_branch = String::new();
        project.leading_branch = None;
        project
    }

    #[test]
    fn default_starting_project_destination_skips_existing_paths_and_projects() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let home = dir.path();
        std::fs::create_dir_all(home.join("demo")).expect("existing destination");

        let mut registered = test_project("project-1");
        registered.path = home.join("demo-2").to_string_lossy().to_string();
        let projects = vec![registered, test_starting_project()];

        assert_eq!(
            default_starting_project_destination(home, "demo", &projects),
            home.join("demo-3")
        );
        assert_eq!(
            default_starting_project_destination(home, "Other Agent", &projects),
            home.join("Other-Agent")
        );
        assert_eq!(
            default_starting_project_destination(home, "!!!", &projects),
            home.join("starting")
        );
    }

    #[test]
    fn starting_project_ids_are_reserved_in_config() {
        let project = |id: &str| crate::config::ProjectConfig {
            id: id.to_string(),
            path: "/tmp/example".to_string(),
            name: Some("example".to_string()),
            default_provider: None,
            leading_branch: None,
            auto_reopen_agents: None,
            startup_command: None,
            env: Default::default(),
        };

        assert!(validate_project_records("config.toml", &[project(STARTING_PROJECT_ID)]).is_err());
        assert!(
            validate_project_records("config.toml", &[project(LEGACY_STARTING_PROJECT_ID)])
                .is_err()
        );
    }

    #[test]
    fn legacy_scratch_sessions_are_dropped_at_load() {
        let sessions = vec![
            test_session("legacy", LEGACY_STARTING_PROJECT_ID, 0),
            test_session("current", STARTING_PROJECT_ID, 1),
        ];

        let kept = drop_legacy_starting_sessions(sessions);

        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].id, "current");
        assert_eq!(kept[0].project_id, STARTING_PROJECT_ID);
    }

    #[test]
    fn legacy_scratch_delegations_are_dropped_at_load() {
        let legacy_ids = HashSet::from(["legacy".to_string()]);
        let pending = test_pending_delegation(
            "pending-1",
            "group-1",
            "legacy",
            "project-1",
            "Stale scratch work",
        );

        let kept = drop_legacy_starting_delegations(vec![pending], &legacy_ids);

        assert!(kept.is_empty());
    }

    #[test]
    fn build_left_items_shows_a_create_row_when_starting_is_empty() {
        let projects = vec![test_project("project-1"), test_starting_project()];

        let items = build_left_items(&projects, &[], &[], &HashSet::new(), 5);

        assert_eq!(
            items,
            vec![
                LeftItem::StartingHeader,
                LeftItem::StartingEmpty,
                LeftItem::StartingSeparator,
                LeftItem::Project(0),
            ]
        );
    }

    #[test]
    fn build_left_items_places_starting_above_empty_projects() {
        let projects = vec![test_project("project-1"), test_starting_project()];
        let sessions = vec![test_session("starting-session", STARTING_PROJECT_ID, 0)];

        let items = build_left_items(&projects, &sessions, &[], &HashSet::new(), 1);

        assert_eq!(
            items,
            vec![
                LeftItem::StartingHeader,
                LeftItem::Session(0),
                LeftItem::StartingSeparator,
                LeftItem::EmptyProjectsSpacer,
                LeftItem::EmptyProjectsSeparator,
                LeftItem::Project(0),
            ]
        );
    }

    #[test]
    fn build_left_items_renders_nested_delegation_sessions_depth_first() {
        let projects = vec![test_project("project-1")];
        let mut sessions = vec![
            test_session("origin", "project-1", 0),
            test_session("child", "project-1", -1),
            test_session("grandchild", "project-1", -2),
        ];
        let mut group = AgentGroup::new("origin".to_string(), Some("origin".to_string()));
        group.id = "group-1".to_string();
        sessions[0].group_id = Some(group.id.clone());
        sessions[1].group_id = Some(group.id.clone());
        sessions[1].parent_session_id = Some("origin".to_string());
        sessions[2].group_id = Some(group.id.clone());
        sessions[2].parent_session_id = Some("child".to_string());

        let items = build_left_items(&projects, &sessions, &[group], &HashSet::new(), 0);
        let session_order = items
            .iter()
            .filter_map(|item| match item {
                LeftItem::Session(index) => Some(*index),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(session_order, vec![0, 1, 2]);
        assert_eq!(related_session_depth(&sessions, &sessions[0]), 0);
        assert_eq!(related_session_depth(&sessions, &sessions[1]), 1);
        assert_eq!(related_session_depth(&sessions, &sessions[2]), 2);
    }

    #[test]
    fn build_left_items_renders_pending_delegations_as_non_selectable_rows() {
        let projects = vec![test_project("project-1")];
        let mut sessions = vec![
            test_session("origin", "project-1", 0),
            test_session("child", "project-1", -1),
        ];
        let mut group = AgentGroup::new("origin".to_string(), Some("origin".to_string()));
        group.id = "group-1".to_string();
        sessions[0].group_id = Some(group.id.clone());
        sessions[1].group_id = Some(group.id.clone());
        sessions[1].parent_session_id = Some("origin".to_string());
        let delegations = vec![test_pending_delegation(
            "pending-1",
            "group-1",
            "origin",
            "project-1",
            "Wait for the ledger API",
        )];

        let items = build_left_items_with_delegations(
            &projects,
            &sessions,
            &[group],
            &delegations,
            &HashSet::new(),
            0,
        );

        assert_eq!(
            items,
            vec![
                LeftItem::Project(0),
                LeftItem::RelatedSeparator,
                LeftItem::Session(0),
                LeftItem::Session(1),
                LeftItem::Delegation(0),
            ]
        );
        assert!(
            !LeftItem::Delegation(0).is_selectable(),
            "a queued delegation has no session to act on yet"
        );
    }

    #[test]
    fn build_left_items_keeps_pending_delegations_from_groups_without_sessions() {
        let projects = vec![test_project("project-1")];
        let mut group = AgentGroup::new(
            "deleted-origin".to_string(),
            Some("deleted-origin".to_string()),
        );
        group.id = "group-1".to_string();
        let delegations = vec![test_pending_delegation(
            "pending-1",
            "group-1",
            "deleted-origin",
            "project-1",
            "Recover the queued work",
        )];

        let items = build_left_items_with_delegations(
            &projects,
            &[],
            &[group],
            &delegations,
            &HashSet::new(),
            0,
        );

        assert_eq!(
            items,
            vec![
                LeftItem::Project(0),
                LeftItem::RelatedSeparator,
                LeftItem::RelatedGroupLabel(0),
                LeftItem::Delegation(0),
            ]
        );
    }

    #[test]
    fn build_left_items_moves_the_origin_for_an_active_pending_delegation() {
        let projects = vec![test_project("project-1")];
        let mut origin = test_session("origin", "project-1", 0);
        origin.group_id = Some("group-1".to_string());
        let mut group = AgentGroup::new("origin".to_string(), Some("origin".to_string()));
        group.id = "group-1".to_string();
        let delegations = vec![test_pending_delegation(
            "pending-1",
            "group-1",
            "origin",
            "project-1",
            "Wait for the ledger API",
        )];

        let items = build_left_items_with_delegations(
            &projects,
            &[origin],
            &[group],
            &delegations,
            &HashSet::new(),
            0,
        );

        assert_eq!(
            items,
            vec![
                LeftItem::Project(0),
                LeftItem::RelatedSeparator,
                LeftItem::Session(0),
                LeftItem::Delegation(0),
            ]
        );
    }

    #[test]
    fn build_left_items_leaves_the_origin_in_place_for_a_failed_childless_delegation() {
        let projects = vec![test_project("project-1")];
        let mut origin = test_session("origin", "project-1", 0);
        origin.group_id = Some("group-1".to_string());
        let mut group = AgentGroup::new("origin".to_string(), Some("origin".to_string()));
        group.id = "group-1".to_string();
        let mut delegation = test_pending_delegation(
            "pending-1",
            "group-1",
            "origin",
            "project-1",
            "Failed before launch",
        );
        delegation.state = DelegationState::Failed;

        let items = build_left_items_with_delegations(
            &projects,
            &[origin],
            &[group],
            &[delegation],
            &HashSet::new(),
            0,
        );

        assert_eq!(items, vec![LeftItem::Project(0), LeftItem::Session(0)]);
    }

    #[test]
    fn group_has_delegated_work_tracks_pending_delegations() {
        let mut origin = test_session("origin", "project-1", 0);
        origin.group_id = Some("group-1".to_string());
        let pending = test_pending_delegation(
            "pending-1",
            "group-1",
            "origin",
            "project-1",
            "Wait for the ledger API",
        );
        let mut failed = pending.clone();
        failed.state = DelegationState::Failed;

        assert!(group_has_delegated_work(
            "group-1",
            &[origin.clone()],
            &[pending]
        ));
        assert!(
            !group_has_delegated_work("group-1", &[origin], &[failed]),
            "a delegation that failed before launch should not move the origin out of its project"
        );
    }

    #[test]
    fn build_left_items_orders_starting_projects_multi_repo_and_empty_projects() {
        let projects = vec![
            test_project("alpha"),
            test_project("beta"),
            test_project("gamma"),
            test_starting_project(),
        ];
        let mut sessions = vec![
            test_session("plain", "alpha", 0),
            test_session("origin", "beta", -1),
            test_session("child", "alpha", -2),
            test_session("starting-session", STARTING_PROJECT_ID, -3),
        ];
        let mut group = AgentGroup::new("origin".to_string(), Some("origin".to_string()));
        group.id = "group-1".to_string();
        sessions[1].group_id = Some(group.id.clone());
        sessions[2].group_id = Some(group.id.clone());
        sessions[2].parent_session_id = Some("origin".to_string());

        let items = build_left_items(
            &projects,
            &sessions,
            std::slice::from_ref(&group),
            &HashSet::new(),
            3,
        );

        assert_eq!(
            items,
            vec![
                LeftItem::StartingHeader,
                LeftItem::Session(3),
                LeftItem::StartingSeparator,
                LeftItem::Project(0),
                LeftItem::Session(0),
                LeftItem::RelatedSeparator,
                LeftItem::Session(1),
                LeftItem::Session(2),
                LeftItem::EmptyProjectsSpacer,
                LeftItem::EmptyProjectsSeparator,
                LeftItem::Project(1),
                LeftItem::Project(2),
            ],
            "Starting Point comes first, then projects with agents, then multi-repo work, then projects with no agents"
        );
    }

    #[test]
    fn build_left_items_shows_empty_starting_group_and_respects_collapse() {
        let projects = vec![test_project("project-1"), test_starting_project()];
        let sessions = vec![test_session("starting-session", STARTING_PROJECT_ID, 0)];

        let expanded = build_left_items(&projects, &sessions, &[], &HashSet::new(), 1);
        assert!(expanded.contains(&LeftItem::StartingHeader));
        assert!(expanded.contains(&LeftItem::Session(0)));

        let mut collapsed = HashSet::new();
        collapsed.insert(STARTING_PROJECT_ID.to_string());
        let collapsed_items = build_left_items(&projects, &sessions, &[], &collapsed, 1);
        assert!(collapsed_items.contains(&LeftItem::StartingHeader));
        assert!(!collapsed_items.contains(&LeftItem::Session(0)));

        let empty_items = build_left_items(&projects, &[], &[], &HashSet::new(), 1);
        assert!(empty_items.contains(&LeftItem::StartingHeader));
    }

    #[test]
    fn build_left_items_splits_empty_projects_at_threshold() {
        let projects = vec![
            test_project("project-1"),
            test_project("project-2"),
            test_project("project-3"),
            test_project("project-4"),
            test_project("project-5"),
        ];
        let sessions = vec![
            test_session("session-1", "project-2", 0),
            test_session("session-2", "project-4", 0),
        ];

        let items = build_left_items(&projects, &sessions, &[], &HashSet::new(), 5);

        assert_eq!(
            items,
            vec![
                LeftItem::Project(1),
                LeftItem::Session(0),
                LeftItem::Project(3),
                LeftItem::Session(1),
                LeftItem::EmptyProjectsSpacer,
                LeftItem::EmptyProjectsSeparator,
                LeftItem::Project(0),
                LeftItem::Project(2),
                LeftItem::Project(4),
            ]
        );
    }

    #[test]
    fn build_left_items_moves_the_origin_into_multi_repo_work() {
        let projects = vec![test_project("alpha"), test_project("beta")];
        let mut sessions = vec![
            test_session("origin", "alpha", 0),
            test_session("child", "beta", -1),
        ];
        let mut group = AgentGroup::new("origin".to_string(), Some("origin".to_string()));
        group.id = "group-1".to_string();
        sessions[0].group_id = Some(group.id.clone());
        sessions[1].group_id = Some(group.id.clone());
        sessions[1].parent_session_id = Some("origin".to_string());

        let items = build_left_items(
            &projects,
            &sessions,
            std::slice::from_ref(&group),
            &HashSet::new(),
            5,
        );
        assert_eq!(
            items,
            vec![
                LeftItem::Project(0),
                LeftItem::Project(1),
                LeftItem::RelatedSeparator,
                LeftItem::Session(0),
                LeftItem::Session(1),
            ]
        );
        // The origin is on the section's first level, directly under the
        // separator; its split-out member follows underneath it.
        assert_eq!(
            items
                .iter()
                .filter(|item| **item == LeftItem::Session(0))
                .count(),
            1
        );
    }

    #[test]
    fn each_multi_repo_origin_leads_its_own_members() {
        let projects = vec![test_project("alpha"), test_project("beta")];
        let mut sessions = vec![
            test_session("origin-a", "alpha", 0),
            test_session("child-a", "beta", -1),
            test_session("origin-b", "alpha", -2),
            test_session("child-b", "beta", -3),
        ];
        let mut group_a = AgentGroup::new("origin-a".to_string(), Some("origin-a".to_string()));
        group_a.id = "group-a".to_string();
        let mut group_b = AgentGroup::new("origin-b".to_string(), Some("origin-b".to_string()));
        group_b.id = "group-b".to_string();
        sessions[0].group_id = Some(group_a.id.clone());
        sessions[1].group_id = Some(group_a.id.clone());
        sessions[1].parent_session_id = Some("origin-a".to_string());
        sessions[2].group_id = Some(group_b.id.clone());
        sessions[3].group_id = Some(group_b.id.clone());
        sessions[3].parent_session_id = Some("origin-b".to_string());

        let items = build_left_items(
            &projects,
            &sessions,
            &[group_a, group_b],
            &HashSet::new(),
            5,
        );

        assert_eq!(
            items,
            vec![
                LeftItem::Project(0),
                LeftItem::Project(1),
                LeftItem::RelatedSeparator,
                LeftItem::Session(0),
                LeftItem::Session(1),
                LeftItem::Session(2),
                LeftItem::Session(3),
            ],
            "each driver should sit directly above its own split-out agents"
        );
    }

    #[test]
    fn origin_stays_in_its_project_until_the_group_has_a_child() {
        let projects = vec![test_project("alpha"), test_project("beta")];
        let mut sessions = vec![test_session("origin", "alpha", 0)];
        let mut group = AgentGroup::new("origin".to_string(), Some("origin".to_string()));
        group.id = "group-1".to_string();
        sessions[0].group_id = Some(group.id.clone());

        let items = build_left_items(
            &projects,
            &sessions,
            std::slice::from_ref(&group),
            &HashSet::new(),
            5,
        );

        assert_eq!(
            items,
            vec![
                LeftItem::Project(0),
                LeftItem::Session(0),
                LeftItem::Project(1),
            ]
        );
    }

    #[test]
    fn related_group_without_an_origin_uses_its_fallback_label() {
        let projects = vec![test_project("alpha"), test_project("beta")];
        let mut sessions = vec![test_session("child", "beta", 0)];
        sessions[0].group_id = Some("group-1".to_string());
        sessions[0].parent_session_id = Some("deleted-origin".to_string());
        let mut group = AgentGroup::new("gone".to_string(), Some("deleted-origin".to_string()));
        group.id = "group-1".to_string();

        let items = build_left_items(
            &projects,
            &sessions,
            std::slice::from_ref(&group),
            &HashSet::new(),
            5,
        );

        assert!(items.contains(&LeftItem::RelatedGroupLabel(0)));
        assert!(items.contains(&LeftItem::Session(0)));
    }

    #[test]
    fn orchestrator_labels_use_the_branch_except_for_starting_missions() {
        let mut session = test_session("frontend-orchestrator", "frontend", 0);
        session.role = crate::model::AgentRole::Orchestrator;
        session.branch_name = "add-address-field".to_string();
        session.title = Some("Address form work".to_string());

        assert_eq!(session.display_name(), "add-address-field");
        assert_eq!(session.mission_name(), "add-address-field");

        session.project_id = STARTING_PROJECT_ID.to_string();
        assert_eq!(session.display_name(), "Address form work");
        assert_eq!(session.mission_name(), "Address form work");
    }

    #[test]
    fn mission_group_label_uses_the_origin_branch_not_a_project_or_title() {
        let mut origin = test_session("origin", "frontend", 0);
        origin.branch_name = "add-address-field".to_string();
        origin.title = Some("Address form work".to_string());
        let group = AgentGroup::new("Address form work".to_string(), Some(origin.id.clone()));

        assert_eq!(
            related_group_label_for(std::slice::from_ref(&origin), &group),
            "add-address-field"
        );
    }

    #[test]
    fn origin_only_project_is_grouped_with_empty_projects_at_the_bottom() {
        let projects = (0..5)
            .map(|index| test_project(&format!("project-{index}")))
            .collect::<Vec<_>>();
        let mut sessions = vec![
            test_session("origin", "project-0", 0),
            test_session("child", "project-4", -1),
            test_session("plain-1", "project-1", -2),
            test_session("plain-2", "project-2", -3),
            test_session("plain-3", "project-3", -4),
        ];
        let mut group = AgentGroup::new("origin".to_string(), Some("origin".to_string()));
        group.id = "group-1".to_string();
        sessions[0].group_id = Some(group.id.clone());
        sessions[1].group_id = Some(group.id.clone());
        sessions[1].parent_session_id = Some("origin".to_string());

        let items = build_left_items(
            &projects,
            &sessions,
            std::slice::from_ref(&group),
            &HashSet::new(),
            5,
        );

        let separator = items
            .iter()
            .position(|item| matches!(item, LeftItem::EmptyProjectsSeparator))
            .expect("empty project separator");
        let origin_project = items
            .iter()
            .position(|item| matches!(item, LeftItem::Project(0)))
            .expect("origin project");
        let child_project = items
            .iter()
            .position(|item| matches!(item, LeftItem::Project(4)))
            .expect("child project");
        let related_section = items
            .iter()
            .position(|item| matches!(item, LeftItem::RelatedSeparator))
            .expect("multi-repo section separator");
        assert!(related_section < separator);
        assert!(separator < origin_project);
        assert!(separator < child_project);
        assert_eq!(items[related_section + 1], LeftItem::Session(0));
        assert_eq!(items[related_section + 2], LeftItem::Session(1));
    }

    #[test]
    fn build_left_items_moves_project_above_separator_when_session_is_added() {
        let projects = vec![
            test_project("project-1"),
            test_project("project-2"),
            test_project("project-3"),
            test_project("project-4"),
            test_project("project-5"),
        ];
        let sessions = vec![
            test_session("session-1", "project-2", 0),
            test_session("session-2", "project-4", 0),
            test_session("session-3", "project-3", 0),
        ];

        let items = build_left_items(&projects, &sessions, &[], &HashSet::new(), 5);

        assert_eq!(
            items,
            vec![
                LeftItem::Project(1),
                LeftItem::Session(0),
                LeftItem::Project(2),
                LeftItem::Session(2),
                LeftItem::Project(3),
                LeftItem::Session(1),
                LeftItem::EmptyProjectsSpacer,
                LeftItem::EmptyProjectsSeparator,
                LeftItem::Project(0),
                LeftItem::Project(4),
            ]
        );
    }

    #[test]
    fn build_left_items_keeps_session_sort_order_within_project_grouping() {
        let projects = vec![
            test_project("project-1"),
            test_project("project-2"),
            test_project("project-3"),
            test_project("project-4"),
            test_project("project-5"),
        ];
        let mut sessions = vec![
            test_session("older", "project-2", 0),
            test_session("newer", "project-2", 10),
            test_session("other", "project-4", 5),
        ];
        sessions.sort_by_key(|session| std::cmp::Reverse(session.created_at));

        let items = build_left_items(&projects, &sessions, &[], &HashSet::new(), 5);

        assert_eq!(
            items,
            vec![
                LeftItem::Project(1),
                LeftItem::Session(0),
                LeftItem::Session(2),
                LeftItem::Project(3),
                LeftItem::Session(1),
                LeftItem::EmptyProjectsSpacer,
                LeftItem::EmptyProjectsSeparator,
                LeftItem::Project(0),
                LeftItem::Project(2),
                LeftItem::Project(4),
            ]
        );
    }

    #[test]
    fn build_left_items_can_disable_empty_project_split() {
        let projects = vec![
            test_project("project-1"),
            test_project("project-2"),
            test_project("project-3"),
            test_project("project-4"),
            test_project("project-5"),
        ];
        let sessions = vec![test_session("session-1", "project-2", 0)];

        let items = build_left_items(&projects, &sessions, &[], &HashSet::new(), 0);

        assert!(!items.contains(&LeftItem::EmptyProjectsSeparator));
        assert!(!items.contains(&LeftItem::EmptyProjectsSpacer));
        assert_eq!(items[0], LeftItem::Project(0));
    }

    #[test]
    fn build_left_items_omits_separator_when_no_project_has_sessions() {
        let projects = vec![
            test_project("project-1"),
            test_project("project-2"),
            test_project("project-3"),
            test_project("project-4"),
            test_project("project-5"),
        ];

        let items = build_left_items(&projects, &[], &[], &HashSet::new(), 5);

        assert_eq!(
            items,
            vec![
                LeftItem::Project(0),
                LeftItem::Project(1),
                LeftItem::Project(2),
                LeftItem::Project(3),
                LeftItem::Project(4),
            ]
        );
    }

    #[test]
    fn config_only_project_is_synced_to_sqlite_and_preserved() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let root = dir.path().to_path_buf();
        let paths = YvoPaths {
            config_path: root.join("config.toml"),
            sessions_db_path: root.join("sessions.sqlite3"),
            worktrees_root: root.join("worktrees"),
            control_socket_path: root.clone().join("yvo.sock"),
            lock_path: root.join("yvo.lock"),
            root: root.clone(),
        };
        std::fs::create_dir_all(&paths.worktrees_root).expect("worktrees");
        std::fs::write(
            &paths.config_path,
            r#"
[defaults]
provider = "codex"

[[projects]]
id = "project-1"
path = "$CODE/yvo"
name = "yvo"
default_provider = "claude"
leading_branch = "main"
"#,
        )
        .expect("write config");

        let mut config = ensure_config(&paths).expect("load config");
        let bindings = RuntimeBindings::from_keys_config(&config.keys);
        let store = SessionStore::open(&paths.sessions_db_path).expect("store");

        sync_config_projects_with_store(&mut config, &paths, &bindings, &store)
            .expect("sync projects");

        assert_eq!(config.projects.len(), 1);
        let projects = store.load_projects().expect("load projects");
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].id, "project-1");
        assert_eq!(projects[0].path, "$CODE/yvo");
        assert_eq!(projects[0].name.as_deref(), Some("yvo"));
        assert_eq!(projects[0].default_provider.as_deref(), Some("claude"));
        assert_eq!(projects[0].leading_branch.as_deref(), Some("main"));

        let saved = std::fs::read_to_string(&paths.config_path).expect("read config");
        assert!(saved.contains("[[projects]]"));
        assert!(saved.contains("project-1"));
        assert!(!saved.contains("leading_branch"));
    }

    #[test]
    fn sqlite_only_project_is_written_to_config() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let root = dir.path().to_path_buf();
        let paths = YvoPaths {
            config_path: root.join("config.toml"),
            sessions_db_path: root.join("sessions.sqlite3"),
            worktrees_root: root.join("worktrees"),
            control_socket_path: root.clone().join("yvo.sock"),
            lock_path: root.join("yvo.lock"),
            root: root.clone(),
        };
        paths.ensure_dirs().expect("dirs");
        std::fs::write(&paths.config_path, "[defaults]\nprovider = \"codex\"\n").expect("config");
        let mut config = ensure_config(&paths).expect("load config");
        let bindings = RuntimeBindings::from_keys_config(&config.keys);
        let store = SessionStore::open(&paths.sessions_db_path).expect("store");
        store
            .upsert_project(&crate::config::ProjectConfig {
                id: "project-db".to_string(),
                path: root.join("repo").to_string_lossy().to_string(),
                name: Some("repo".to_string()),
                default_provider: Some("codex".to_string()),
                leading_branch: Some("main".to_string()),
                auto_reopen_agents: None,
                startup_command: Some("npm install".to_string()),
                env: Default::default(),
            })
            .expect("seed project");

        sync_config_projects_with_store(&mut config, &paths, &bindings, &store)
            .expect("sync projects");

        assert_eq!(config.projects.len(), 1);
        let saved = std::fs::read_to_string(&paths.config_path).expect("read config");
        assert!(saved.contains("id = \"project-db\""));
        assert!(saved.contains("startup_command = \"npm install\""));
        assert!(!saved.contains("leading_branch"));
    }

    #[test]
    fn config_project_backfills_missing_sqlite_optional_fields() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let root = dir.path().to_path_buf();
        let paths = YvoPaths {
            config_path: root.join("config.toml"),
            sessions_db_path: root.join("sessions.sqlite3"),
            worktrees_root: root.join("worktrees"),
            control_socket_path: root.clone().join("yvo.sock"),
            lock_path: root.join("yvo.lock"),
            root: root.clone(),
        };
        paths.ensure_dirs().expect("dirs");
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).expect("repo");
        std::fs::write(
            &paths.config_path,
            format!(
                "[defaults]\nprovider = \"codex\"\n\n[[projects]]\nid = \"project-1\"\npath = \"{}\"\nname = \"repo\"\nleading_branch = \"main\"\n",
                repo.display()
            ),
        )
        .expect("config");
        let mut config = ensure_config(&paths).expect("load config");
        let bindings = RuntimeBindings::from_keys_config(&config.keys);
        let store = SessionStore::open(&paths.sessions_db_path).expect("store");
        store
            .upsert_project(&crate::config::ProjectConfig {
                id: "project-1".to_string(),
                path: repo.to_string_lossy().to_string(),
                name: Some("repo".to_string()),
                default_provider: None,
                leading_branch: None,
                auto_reopen_agents: None,
                startup_command: None,
                env: Default::default(),
            })
            .expect("seed project");

        sync_config_projects_with_store(&mut config, &paths, &bindings, &store)
            .expect("sync projects");

        let projects = store.load_projects().expect("load projects");
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].leading_branch.as_deref(), Some("main"));
        let saved = std::fs::read_to_string(&paths.config_path).expect("read config");
        assert!(!saved.contains("leading_branch"));
    }

    #[test]
    fn derived_project_leading_branch_is_persisted_to_sqlite_only() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let root = dir.path().to_path_buf();
        let paths = YvoPaths {
            config_path: root.join("config.toml"),
            sessions_db_path: root.join("sessions.sqlite3"),
            worktrees_root: root.join("worktrees"),
            control_socket_path: root.clone().join("yvo.sock"),
            lock_path: root.join("yvo.lock"),
            root: root.clone(),
        };
        paths.ensure_dirs().expect("dirs");
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).expect("repo");
        std::process::Command::new("git")
            .arg("init")
            .arg(&repo)
            .output()
            .expect("git init");
        std::process::Command::new("git")
            .arg("checkout")
            .arg("-b")
            .arg("main")
            .current_dir(&repo)
            .output()
            .expect("git checkout main");
        std::fs::write(
            &paths.config_path,
            format!(
                "[defaults]\nprovider = \"codex\"\n\n[[projects]]\nid = \"project-1\"\npath = \"{}\"\nname = \"repo\"\n",
                repo.display()
            ),
        )
        .expect("config");
        let mut config = ensure_config(&paths).expect("load config");
        let bindings = RuntimeBindings::from_keys_config(&config.keys);
        let store = SessionStore::open(&paths.sessions_db_path).expect("store");
        store
            .upsert_project(&crate::config::ProjectConfig {
                id: "project-1".to_string(),
                path: repo.to_string_lossy().to_string(),
                name: Some("repo".to_string()),
                default_provider: None,
                leading_branch: None,
                auto_reopen_agents: None,
                startup_command: None,
                env: Default::default(),
            })
            .expect("seed project");

        sync_config_projects_with_store(&mut config, &paths, &bindings, &store)
            .expect("sync projects");
        let projects = load_projects(&store.load_projects().expect("load projects"), &config);
        assert_eq!(projects[0].leading_branch.as_deref(), Some("main"));

        persist_runtime_projects_to_config_and_store(
            &projects,
            &mut config,
            &paths,
            &bindings,
            &store,
        )
        .expect("persist derived projects");

        let saved = std::fs::read_to_string(&paths.config_path).expect("read config");
        assert!(!saved.contains("leading_branch"));
        let stored = store.load_projects().expect("reload projects");
        assert_eq!(stored[0].leading_branch.as_deref(), Some("main"));
    }

    #[test]
    fn config_project_values_update_sqlite_on_sync() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let root = dir.path().to_path_buf();
        let paths = YvoPaths {
            config_path: root.join("config.toml"),
            sessions_db_path: root.join("sessions.sqlite3"),
            worktrees_root: root.join("worktrees"),
            control_socket_path: root.clone().join("yvo.sock"),
            lock_path: root.join("yvo.lock"),
            root: root.clone(),
        };
        paths.ensure_dirs().expect("dirs");
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).expect("repo");
        std::fs::write(
            &paths.config_path,
            format!(
                "[defaults]\nprovider = \"codex\"\n\n[[projects]]\nid = \"project-1\"\npath = \"{}\"\nname = \"repo\"\nstartup_command = \"npm install\"\n",
                repo.display()
            ),
        )
        .expect("config");
        let mut config = ensure_config(&paths).expect("load config");
        let bindings = RuntimeBindings::from_keys_config(&config.keys);
        let store = SessionStore::open(&paths.sessions_db_path).expect("store");
        store
            .upsert_project(&crate::config::ProjectConfig {
                id: "project-1".to_string(),
                path: repo.to_string_lossy().to_string(),
                name: Some("repo".to_string()),
                default_provider: None,
                leading_branch: None,
                auto_reopen_agents: None,
                startup_command: Some("pnpm install".to_string()),
                env: Default::default(),
            })
            .expect("seed project");

        sync_config_projects_with_store(&mut config, &paths, &bindings, &store)
            .expect("sync projects");

        let projects = store.load_projects().expect("load projects");
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].startup_command.as_deref(), Some("npm install"));
    }

    #[test]
    fn current_process_is_descendant_of_pid_1() {
        use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

        let mut sys = System::new();
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing(),
        );
        let self_pid = Pid::from_u32(std::process::id());
        let init_pid = Pid::from_u32(1);
        assert!(
            is_descendant_of(&sys, self_pid, init_pid),
            "current process should be a descendant of PID 1"
        );
    }

    #[test]
    fn aggregate_tree_includes_self_process() {
        use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

        let mut sys = System::new();
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().with_memory(),
        );
        let self_pid = Pid::from_u32(std::process::id());
        let (_cpu, rss, count, _children) = aggregate_tree(&sys, self_pid);
        assert!(count >= 1, "should include at least the root process");
        assert!(rss > 0, "current process should have nonzero RSS");
    }

    #[test]
    fn is_descendant_of_returns_false_for_unrelated_pid() {
        use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

        let mut sys = System::new();
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing(),
        );
        // PID 1 is not a descendant of the current process.
        let self_pid = Pid::from_u32(std::process::id());
        let init_pid = Pid::from_u32(1);
        assert!(!is_descendant_of(&sys, init_pid, self_pid));
    }

    #[test]
    fn build_visual_rows_respects_expansion() {
        let rows = vec![
            ResourceStats {
                label: "yvo".into(),
                pid: Some(1),
                cpu_percent: 0.0,
                rss_bytes: 0,
                process_count: 1,
                children: Vec::new(),
            },
            ResourceStats {
                label: "Agent".into(),
                pid: Some(100),
                cpu_percent: 5.0,
                rss_bytes: 1024,
                process_count: 3,
                children: vec![
                    ProcessInfo {
                        name: "node".into(),
                        pid: 101,
                        cpu_percent: 3.0,
                        rss_bytes: 512,
                    },
                    ProcessInfo {
                        name: "claude".into(),
                        pid: 102,
                        cpu_percent: 2.0,
                        rss_bytes: 256,
                    },
                ],
            },
            ResourceStats {
                label: "TOTAL".into(),
                pid: None,
                cpu_percent: 5.0,
                rss_bytes: 1024,
                process_count: 4,
                children: Vec::new(),
            },
        ];

        // Nothing expanded: 3 visual rows (one per parent).
        let visual = build_visual_rows(&rows, &HashSet::new());
        assert_eq!(visual.len(), 3);

        // Expand PID 100: 3 parents + 2 children = 5 visual rows.
        let mut expanded = HashSet::new();
        expanded.insert(100);
        let visual = build_visual_rows(&rows, &expanded);
        assert_eq!(visual.len(), 5);
        assert!(matches!(visual[0], VisualRow::Parent(0)));
        assert!(matches!(visual[1], VisualRow::Parent(1)));
        assert!(matches!(visual[2], VisualRow::Child(1, 0)));
        assert!(matches!(visual[3], VisualRow::Child(1, 1)));
        assert!(matches!(visual[4], VisualRow::Parent(2)));

        // Expanding a PID that doesn't match any row: no effect.
        let mut expanded = HashSet::new();
        expanded.insert(999);
        let visual = build_visual_rows(&rows, &expanded);
        assert_eq!(visual.len(), 3);
    }

    #[test]
    fn classify_project_worktrees_marks_managed_external_and_existing_agent() {
        let root =
            std::env::temp_dir().join(format!("yvo-classify-worktrees-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let repo = root.join("repo");
        let managed = root.join("worktrees").join("demo").join("managed-orphan");
        let external = root.join("external checkout");
        let existing = root.join("worktrees").join("demo").join("existing-agent");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&managed).unwrap();
        fs::create_dir_all(&external).unwrap();
        fs::create_dir_all(&existing).unwrap();

        let project = Project {
            id: "project-1".to_string(),
            name: "demo".to_string(),
            path: repo.to_string_lossy().to_string(),
            explicit_default_provider: None,
            default_provider: ProviderKind::new("codex"),
            leading_branch: Some("main".to_string()),
            auto_reopen_agents: None,
            startup_command: None,
            env: Default::default(),
            current_branch: "main".to_string(),
            branch_status: ProjectBranchStatus::Leading,
            path_missing: false,
        };
        let paths = YvoPaths {
            root: root.clone(),
            config_path: root.join("config.toml"),
            sessions_db_path: root.join("sessions.sqlite"),
            worktrees_root: root.join("worktrees"),
            control_socket_path: root.clone().join("yvo.sock"),
            lock_path: root.join("lock"),
        };
        let sessions = vec![AgentSession {
            id: "session-1".to_string(),
            project_id: project.id.clone(),
            project_path: Some(project.path.clone()),
            provider: ProviderKind::new("codex"),
            source_branch: "main".to_string(),
            branch_name: "existing".to_string(),
            worktree_path: existing.to_string_lossy().to_string(),
            title: None,
            role: crate::model::AgentRole::Worker,
            launch_mode: None,
            started_providers: Vec::new(),
            provider_session_ids: Default::default(),
            desired_running: false,
            auto_reopen_enabled: true,
            status: SessionStatus::Detached,
            group_id: None,
            parent_session_id: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }];
        let worktrees = vec![
            git::GitWorktree {
                path: repo.clone(),
                head: Some("0000000".to_string()),
                branch_name: Some("main".to_string()),
                detached: false,
            },
            git::GitWorktree {
                path: managed.clone(),
                head: Some("1111111".to_string()),
                branch_name: Some("managed-orphan".to_string()),
                detached: false,
            },
            git::GitWorktree {
                path: external.clone(),
                head: Some("2222222".to_string()),
                branch_name: Some("feature".to_string()),
                detached: false,
            },
            git::GitWorktree {
                path: existing.clone(),
                head: Some("3333333".to_string()),
                branch_name: Some("existing".to_string()),
                detached: false,
            },
        ];

        let entries = classify_project_worktrees(&project, &paths, &sessions, worktrees);
        let managed_entry = entries
            .iter()
            .find(|entry| entry.path == managed.canonicalize().unwrap())
            .unwrap();
        assert!(managed_entry.is_managed_by_yvo);
        assert!(!managed_entry.is_external);
        assert!(managed_entry.is_selectable);

        let external_entry = entries
            .iter()
            .find(|entry| entry.path == external.canonicalize().unwrap())
            .unwrap();
        assert!(!external_entry.is_managed_by_yvo);
        assert!(external_entry.is_external);
        assert!(external_entry.is_selectable);

        let existing_entry = entries
            .iter()
            .find(|entry| entry.path == existing.canonicalize().unwrap())
            .unwrap();
        assert_eq!(
            existing_entry.existing_session_id.as_deref(),
            Some("session-1")
        );
        assert!(!existing_entry.is_selectable);

        let project_checkout_entry = entries
            .iter()
            .find(|entry| entry.path == repo.canonicalize().unwrap())
            .unwrap();
        assert!(project_checkout_entry.is_project_checkout);
        assert!(!project_checkout_entry.is_selectable);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn project_worktree_visual_rows_omit_project_checkout() {
        let entries = vec![
            ProjectWorktreeEntry {
                path: PathBuf::from("/repo/managed"),
                branch_name: "feature".to_string(),
                is_managed_by_yvo: true,
                existing_session_id: None,
                is_external: false,
                is_project_checkout: false,
                is_selectable: true,
            },
            ProjectWorktreeEntry {
                path: PathBuf::from("/repo/main"),
                branch_name: "main".to_string(),
                is_managed_by_yvo: false,
                existing_session_id: None,
                is_external: true,
                is_project_checkout: true,
                is_selectable: false,
            },
        ];

        let rows = project_worktree_visual_rows(&entries, false, None, "");

        assert!(matches!(
            rows.first(),
            Some(ProjectWorktreeVisualRow::Header("Available Worktrees"))
        ));
        assert_eq!(
            rows.iter()
                .filter(|row| matches!(row, ProjectWorktreeVisualRow::Entry(_)))
                .count(),
            1
        );
        assert!(
            !rows
                .iter()
                .any(|row| matches!(row, ProjectWorktreeVisualRow::Header("Project Checkout")))
        );
        assert_eq!(
            selectable_project_worktree_indices_for_filter(&entries, ""),
            vec![0]
        );
    }

    #[test]
    fn project_worktree_filter_matches_name_branch_and_path_fuzzily() {
        let entry = ProjectWorktreeEntry {
            path: PathBuf::from("/repos/yvo/worktrees/customer-search"),
            branch_name: "feature/recover-agent".to_string(),
            is_managed_by_yvo: true,
            existing_session_id: None,
            is_external: false,
            is_project_checkout: false,
            is_selectable: true,
        };

        assert!(project_worktree_matches_filter(&entry, "csr"));
        assert!(project_worktree_matches_filter(&entry, "RCV"));
        assert!(project_worktree_matches_filter(&entry, "wtcus"));
        assert!(!project_worktree_matches_filter(&entry, "zzq"));
    }

    #[test]
    fn project_worktree_visual_rows_show_empty_when_filter_has_no_available_matches() {
        let entries = vec![ProjectWorktreeEntry {
            path: PathBuf::from("/repo/managed"),
            branch_name: "feature".to_string(),
            is_managed_by_yvo: true,
            existing_session_id: None,
            is_external: false,
            is_project_checkout: false,
            is_selectable: true,
        }];

        let rows = project_worktree_visual_rows(&entries, false, None, "nomatch");

        assert!(rows.iter().any(|row| matches!(
            row,
            ProjectWorktreeVisualRow::Empty(message)
                if message == "No available worktrees match this search."
        )));
        assert!(selectable_project_worktree_indices_for_filter(&entries, "nomatch").is_empty());
    }

    #[test]
    fn terminal_selection_ordered_forward() {
        let sel = TerminalSelection {
            anchor: TermGridPos { row: 2, col: 5 },
            end: TermGridPos { row: 4, col: 10 },
            dragging: false,
        };
        let (start, end) = sel.ordered();
        assert_eq!(start, TermGridPos { row: 2, col: 5 });
        assert_eq!(end, TermGridPos { row: 4, col: 10 });
    }

    #[test]
    fn terminal_selection_ordered_reverse() {
        let sel = TerminalSelection {
            anchor: TermGridPos { row: 4, col: 10 },
            end: TermGridPos { row: 2, col: 5 },
            dragging: false,
        };
        let (start, end) = sel.ordered();
        assert_eq!(start, TermGridPos { row: 2, col: 5 });
        assert_eq!(end, TermGridPos { row: 4, col: 10 });
    }

    #[test]
    fn terminal_selection_ordered_same_row() {
        let sel = TerminalSelection {
            anchor: TermGridPos { row: 3, col: 15 },
            end: TermGridPos { row: 3, col: 5 },
            dragging: false,
        };
        let (start, end) = sel.ordered();
        assert_eq!(start, TermGridPos { row: 3, col: 5 });
        assert_eq!(end, TermGridPos { row: 3, col: 15 });
    }

    #[test]
    fn terminal_selection_contains_single_row() {
        let sel = TerminalSelection {
            anchor: TermGridPos { row: 3, col: 5 },
            end: TermGridPos { row: 3, col: 10 },
            dragging: false,
        };
        assert!(sel.contains(3, 5));
        assert!(sel.contains(3, 7));
        assert!(sel.contains(3, 10));
        assert!(!sel.contains(3, 4));
        assert!(!sel.contains(3, 11));
        assert!(!sel.contains(2, 7));
        assert!(!sel.contains(4, 7));
    }

    #[test]
    fn terminal_selection_contains_multi_row() {
        let sel = TerminalSelection {
            anchor: TermGridPos { row: 2, col: 10 },
            end: TermGridPos { row: 4, col: 5 },
            dragging: false,
        };
        // First row: from anchor col to end of line.
        assert!(sel.contains(2, 10));
        assert!(sel.contains(2, 50));
        assert!(!sel.contains(2, 9));
        // Middle row: fully selected.
        assert!(sel.contains(3, 0));
        assert!(sel.contains(3, 100));
        // Last row: from start of line to end col.
        assert!(sel.contains(4, 0));
        assert!(sel.contains(4, 5));
        assert!(!sel.contains(4, 6));
        // Outside rows.
        assert!(!sel.contains(1, 10));
        assert!(!sel.contains(5, 0));
    }

    #[test]
    fn terminal_selection_contains_reverse_anchor() {
        // Anchor after end — should still work via ordered().
        let sel = TerminalSelection {
            anchor: TermGridPos { row: 4, col: 5 },
            end: TermGridPos { row: 2, col: 10 },
            dragging: false,
        };
        assert!(sel.contains(2, 10));
        assert!(sel.contains(3, 0));
        assert!(sel.contains(4, 5));
        assert!(!sel.contains(2, 9));
        assert!(!sel.contains(4, 6));
    }
    #[test]
    fn bootstrap_with_lock_creates_config_and_starting_project() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("yvo");
        fs::create_dir_all(&root).expect("root dir");
        let paths = YvoPaths {
            config_path: root.join("config.toml"),
            sessions_db_path: root.join("sessions.sqlite3"),
            worktrees_root: root.join("worktrees"),
            control_socket_path: root.join("yvo.sock"),
            lock_path: root.join("yvo.lock"),
            root: root.clone(),
        };
        let lock = SingleInstanceLock::acquire(&paths.lock_path).expect("lock");
        let app = App::bootstrap_with_lock(paths.clone(), lock).expect("bootstrap");
        assert!(paths.config_path.exists());
        assert!(paths.sessions_db_path.exists());
        assert!(app.projects.iter().any(|project| project.is_starting()));
        assert!(app.groups.is_empty());
        assert_eq!(app.status.tone(), StatusTone::Info);
        assert!(app.status.message().contains("add a project"));
    }

    #[test]
    fn execute_command_handles_toggles_help_debug_and_unknown_commands() {
        let project = crate::app::test_support::test_project("project-1", "demo", "/tmp/demo");
        let mut first = crate::app::test_support::test_session("b", "project-1", "/tmp/b");
        let mut second = crate::app::test_support::test_session("a", "project-1", "/tmp/a");
        first.updated_at = Utc::now() - chrono::Duration::seconds(10);
        second.updated_at = Utc::now();
        first.created_at = Utc::now();
        second.created_at = Utc::now() - chrono::Duration::seconds(10);
        let mut app = crate::app::test_support::new_test_app(
            crate::app::test_support::test_bindings(),
            vec![project],
            vec![first, second],
        );

        app.execute_command("sort-agents-by-updated".to_string())
            .unwrap();
        assert_eq!(app.sessions[0].id, "a");
        assert!(app.status.message().contains("most recently updated"));
        app.execute_command("sort-agents-by-created".to_string())
            .unwrap();
        assert_eq!(app.sessions[0].id, "b");
        assert!(app.status.message().contains("creation date"));
        app.execute_command("sort-agents-by-name".to_string())
            .unwrap();
        assert_eq!(app.sessions[0].id, "a");
        assert!(app.status.message().contains("alphabetically"));

        app.execute_command("help".to_string()).unwrap();
        assert_eq!(app.help_scroll, Some(0));
        app.execute_command("toggle-sidebar".to_string()).unwrap();
        assert!(app.left_collapsed);
        app.execute_command("toggle-sidebar".to_string()).unwrap();
        assert!(!app.left_collapsed);

        app.focus = FocusPane::Files;
        app.execute_command("toggle-git-pane".to_string()).unwrap();
        assert!(app.right_collapsed);
        assert_eq!(app.focus, FocusPane::Center);
        app.execute_command("toggle-git-pane".to_string()).unwrap();
        assert!(!app.right_collapsed);

        app.execute_command("force-redraw".to_string()).unwrap();
        assert!(app.force_redraw);
        app.execute_command("input-debugging".to_string()).unwrap();
        assert!(matches!(app.prompt, PromptState::DebugInput { .. }));
        app.prompt = PromptState::None;
        app.execute_command("edit-macros".to_string()).unwrap();
        assert!(matches!(app.prompt, PromptState::EditMacros { .. }));
        app.prompt = PromptState::None;
        app.execute_command("configure-global-env".to_string())
            .unwrap();
        assert!(matches!(app.prompt, PromptState::ConfigureGlobalEnv { .. }));
        app.prompt = PromptState::None;

        app.execute_command("toggle-diff-line-numbers".to_string())
            .unwrap();
        assert!(app.show_diff_line_numbers);
        app.execute_command("toggle-diff-line-numbers".to_string())
            .unwrap();
        assert!(!app.show_diff_line_numbers);

        let before_random = app.config.defaults.enable_randomized_pet_name_by_default;
        app.execute_command("toggle-randomized-pet-name-default".to_string())
            .unwrap();
        assert_ne!(
            app.config.defaults.enable_randomized_pet_name_by_default,
            before_random
        );

        let before_banner = app.pr_banner_at_bottom;
        app.execute_command("toggle-pr-banner-position".to_string())
            .unwrap();
        assert_ne!(app.pr_banner_at_bottom, before_banner);

        app.execute_command("".to_string()).unwrap();
        app.execute_command("not-a-real-command".to_string())
            .unwrap();
        assert_eq!(app.status.tone(), StatusTone::Error);
        assert!(app.status.message().contains("Unknown command"));
    }

    #[test]
    fn filtered_macros_prioritizes_name_then_description_then_text() {
        let mut app = crate::app::test_support::new_test_app(
            crate::app::test_support::test_bindings(),
            Vec::new(),
            Vec::new(),
        );
        let entry = |text: &str, description: &str| crate::config::MacroEntry {
            text: text.to_string(),
            description: description.to_string(),
            surface: MacroSurface::Agent,
            submit: false,
            focus_on_launch: None,
            ask_name: false,
        };
        app.config
            .macros
            .entries
            .insert("name-match".to_string(), entry("nothing", "nothing"));
        app.config
            .macros
            .entries
            .insert("other".to_string(), entry("no", "description match"));
        app.config
            .macros
            .entries
            .insert("third".to_string(), entry("text match only", "none"));

        let names = app
            .filtered_macros("match")
            .into_iter()
            .map(|(name, _)| name)
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["name-match", "other", "third"]);
        assert_eq!(app.filtered_macros("  ").len(), 3);
        assert!(app.filtered_macros("missing").is_empty());
    }
}
