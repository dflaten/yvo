use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, mpsc};

use tempfile::tempdir;

use super::*;
use crate::config::{Config, YvoPaths};
use crate::keybindings::{BINDING_DEFS, RuntimeBindings};
use crate::lockfile::SingleInstanceLock;
use crate::model::{Project, ProviderKind, SessionStatus};
use crate::storage::SessionStore;
use crate::theme::Theme;

pub(crate) fn test_change_base(upstream_ahead: usize) -> BranchChangeBase {
    BranchChangeBase {
        base_label: "main".to_string(),
        fork_commit: "abc1234".to_string(),
        upstream_ref: "origin/main".to_string(),
        upstream_ahead,
    }
}

pub(crate) fn test_bindings() -> RuntimeBindings {
    RuntimeBindings::new(
        |action| {
            BINDING_DEFS
                .iter()
                .find(|d| d.action == action)
                .map(|d| d.default_keys.to_vec())
                .unwrap_or_default()
        },
        true,
    )
}

/// Build an isolated `App` backed by a temp directory that is owned by the
/// `App` and cleaned up when the test drops it. Tests should use this instead
/// of constructing an `App` literal or leaking a `TempDir`.
pub(crate) fn new_test_app(
    bindings: RuntimeBindings,
    projects: Vec<Project>,
    sessions: Vec<AgentSession>,
) -> App {
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();

    let paths = YvoPaths {
        config_path: root.join("config.toml"),
        sessions_db_path: root.join("sessions.sqlite3"),
        worktrees_root: root.join("worktrees"),
        control_socket_path: root.join("yvo.sock"),
        lock_path: root.join("yvo.lock"),
        root: root.clone(),
    };
    std::fs::create_dir_all(&paths.worktrees_root).expect("worktrees dir");
    let session_store = SessionStore::open(&paths.sessions_db_path).expect("session store");
    let (worker_tx, worker_rx) = mpsc::channel();
    let single_instance_lock =
        SingleInstanceLock::acquire(&paths.lock_path).expect("single-instance lock for test App");
    let mut app = App {
        config: Config::default(),
        paths,
        bindings,
        session_store,
        projects,
        sessions,
        archived_sessions: Vec::new(),
        groups: Vec::new(),
        delegations: Vec::new(),
        delegation_queue: VecDeque::new(),
        pending_delegation_plans: VecDeque::new(),
        delegation_request_ids: HashMap::new(),
        staged_files: Vec::new(),
        unstaged_files: Vec::new(),
        selected_left: 0,
        left_section: crate::app::LeftSection::Projects,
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
        show_diff_line_numbers: false,
        left_width_pct: 20,
        right_width_pct: 23,
        terminal_pane_height_pct: 35,
        staged_pane_height_pct: 50,
        commit_pane_height_pct: 40,
        focus: FocusPane::Left,
        center_mode: CenterMode::Agent,
        left_collapsed: false,
        right_collapsed: false,
        right_hidden: false,
        resize_mode: false,
        help_scroll: None,
        last_help_height: 0,
        last_help_lines: 0,
        fullscreen_overlay: FullscreenOverlay::None,
        startup_log_viewer: None,
        status: StatusLine::new("ready"),
        prompt: PromptState::None,
        input_target: InputTarget::None,
        session_surface: crate::model::SessionSurface::Agent,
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
        theme: Theme::default_dark(),
        tick_count: 0,
        start_time: std::time::Instant::now(),
        readonly_nudge_tick: None,
        watched_worktree: Arc::new(Mutex::new(None::<WatchedWorktree>)),
        has_active_processes: Arc::new(AtomicBool::new(false)),
        collapsed_projects: HashSet::new(),
        left_items_cache: Vec::new(),
        mouse_layout: MouseLayoutState::default(),
        overlay_layout: OverlayMouseLayoutState::default(),
        mouse_drag: None,
        last_mouse_click: None,
        pressed_button: None,
        interactive_patterns: crate::keybindings::InteractiveBytePatterns {
            bindings: Vec::new(),
        },
        raw_input_parser: crate::raw_input::RawInputParser::default(),
        raw_input_buf: Vec::new(),
        loading_input_buf: Vec::new(),
        in_bracket_paste: false,
        macro_bar: None,
        macro_deliveries: HashMap::new(),
        pending_macro_sends: Vec::new(),
        pending_starting_macro: None,
        sigwinch_flag: Arc::new(AtomicBool::new(false)),
        force_redraw: false,
        welcome_tip_index: 0,
        welcome_logo_visible: false,
        welcome_tip_selection: usize::MAX,
        branch_sync_sessions: Arc::new(Mutex::new(Vec::new())),
        gh_status: crate::model::GhStatus::Unknown,
        github_integration_enabled: false,
        pr_banner_at_bottom: true,
        pull_requests: HashMap::new(),
        pr_links: HashMap::new(),
        pr_stacks: HashMap::new(),
        pr_statuses: HashMap::new(),
        pr_sync_sessions: Arc::new(Mutex::new(Vec::new())),
        pr_sync_enabled: Arc::new(AtomicBool::new(false)),
        pr_poller_running: Arc::new(AtomicBool::new(false)),
        pr_poll_interval_secs: Arc::new(std::sync::atomic::AtomicU64::new(45)),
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
        syntax_cache: crate::diff::SyntaxCache::new(),
        snapshot_buf: crate::pty::TerminalSnapshot::empty(),
        last_snapshot_id: None,
        terminal_selection: None,
        terminal_selection_text: None,
        startup_log_selection: None,
        _single_instance_lock: single_instance_lock,
        _test_tempdir: Some(tmp),
    };
    app.interactive_patterns = app.bindings.interactive_byte_patterns();
    app.rebuild_left_items();
    app
}

pub(crate) fn test_project(id: &str, name: &str, path: &str) -> Project {
    Project {
        id: id.to_string(),
        name: name.to_string(),
        path: path.to_string(),
        explicit_default_provider: None,
        default_provider: ProviderKind::from_str("codex"),
        leading_branch: Some("main".to_string()),
        auto_reopen_agents: None,
        startup_command: None,
        env: Default::default(),
        current_branch: "main".to_string(),
        branch_status: crate::model::ProjectBranchStatus::Unknown,
        path_missing: false,
    }
}

pub(crate) fn test_session(id: &str, project_id: &str, worktree: &str) -> AgentSession {
    let now = Utc::now();
    AgentSession {
        id: id.to_string(),
        project_id: project_id.to_string(),
        project_path: Some("/tmp/project".to_string()),
        provider: ProviderKind::from_str("codex"),
        source_branch: "main".to_string(),
        branch_name: format!("branch-{id}"),
        worktree_path: worktree.to_string(),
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
