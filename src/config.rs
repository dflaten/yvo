use std::collections::BTreeMap;
use std::env;
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use toml_edit::{Array, DocumentMut, Formatted, InlineTable, Item, Table, Value};
use uuid::Uuid;

use crate::keybindings;
use crate::model::ProviderKind;

pub const DEFAULT_COMMIT_PROMPT: &str = "\
Write a commit message for the following staged diff.

Rules:
- Subject line: use Conventional Commits (feat:, fix:, refactor:, docs:, test:, chore:, style:, perf:, ci:, build:). Imperative mood, max 72 chars, no period at the end.
- Trivial changes (typo, rename, one-liner): ONLY the subject line, nothing else.
- Small changes (2-3 files, single logical concern): subject line, blank line, then a short paragraph (2-3 sentences max) explaining the motivation and impact. Do NOT use bullet points for this case.
- Larger changes (4+ files or multiple distinct logical concerns): subject line, blank line, then concise bullet points (one per logical change, each under 80 chars). Use \"- \" for bullets.
- This is a plain text commit message, not markdown. NEVER use backticks, asterisks, code fences, or any markdown syntax. Refer to functions and files by name without formatting.
- Focus on intent and impact, not mechanical description of lines added/removed.
- Output ONLY the raw commit message. No preamble, no quotes, no explanation.";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub defaults: Defaults,
    pub agent_control: AgentControlConfig,
    pub orchestration: OrchestrationConfig,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub providers: ProvidersConfig,
    pub terminal: TerminalConfig,
    pub startup_command_terminal: StartupCommandTerminalConfig,
    pub logging: LoggingConfig,
    pub projects: Vec<ProjectConfig>,
    pub ui: UiConfig,
    pub editor: EditorConfig,
    pub keys: KeysConfig,
    pub macros: MacrosConfig,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct KeysConfig {
    pub show_terminal_keys: bool,
    #[serde(flatten)]
    pub bindings: BTreeMap<String, Vec<String>>,
}

/// Which surface(s) a macro is available on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum MacroSurface {
    #[default]
    Agent,
    Terminal,
    Both,
    /// Create a fresh Starting Point agent and send the macro text to it.
    Starting,
}

impl MacroSurface {
    /// Compact label for the macro bar and editor columns.
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Terminal => "terminal",
            Self::Both => "active",
            Self::Starting => "starting",
        }
    }

    /// Cycle to the next variant: Agent -> Terminal -> Both -> Starting -> Agent.
    pub fn next(self) -> Self {
        match self {
            Self::Agent => Self::Terminal,
            Self::Terminal => Self::Both,
            Self::Both => Self::Starting,
            Self::Starting => Self::Agent,
        }
    }

    /// Cycle to the previous variant: Agent -> Starting -> Both -> Terminal -> Agent.
    pub fn prev(self) -> Self {
        match self {
            Self::Agent => Self::Starting,
            Self::Starting => Self::Both,
            Self::Both => Self::Terminal,
            Self::Terminal => Self::Agent,
        }
    }
}

/// A single text macro entry with surface restriction.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MacroEntry {
    pub text: String,
    /// Optional one-line summary shown in the macro bar and editor so the
    /// macro's purpose is obvious without reading its full text.
    #[serde(default)]
    pub description: String,
    pub surface: MacroSurface,
    /// When true, press Enter after sending the macro text so the agent or
    /// terminal runs it immediately.
    #[serde(default)]
    pub submit: bool,
    /// Override `[ui] macro_focus_on_launch` for this macro. `None` inherits
    /// the global setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_on_launch: Option<bool>,
    /// When true, a Starting Point macro asks for the new agent's name before
    /// creating it instead of naming the agent after the macro.
    #[serde(default)]
    pub ask_name: bool,
}

/// Text macros: a map from name to entry.
/// Each entry is triggered from the macro bar and routed by its surface.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MacrosConfig {
    #[serde(flatten)]
    pub entries: IndexMap<String, MacroEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Defaults {
    pub provider: String,
    pub start_directory: Option<String>,
    pub commit_prompt: Option<String>,
    pub enable_randomized_pet_name_by_default: bool,
    #[serde(default = "default_true")]
    pub pull_before_creating_agent_by_default: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentControlConfig {
    /// Whether agents running inside yvo may use the local control socket.
    pub enabled: bool,
    /// Whether split-out may add an unregistered repository as a project.
    pub allow_unregistered_repos: bool,
}

impl Default for AgentControlConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_unregistered_repos: true,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct OrchestrationConfig {
    pub enabled: bool,
    pub allow_same_repo: bool,
    pub allow_nested: bool,
    pub max_depth: usize,
    pub max_children_per_agent: usize,
    pub max_active_descendants_per_mission: usize,
    pub max_total_descendants_per_mission: usize,
    pub same_repo_default_base: String,
    pub cross_repo_default_base: String,
    /// Provider launch profile for delegated workers. Empty or `"none"`
    /// launches with plain provider args.
    pub delegated_agent_mode: String,
    /// Optional provider launch profile for orchestrator agents. Empty by
    /// default because most providers' plan/read-only modes also block the
    /// shell command that delegates work.
    pub orchestrator_mode: String,
    pub allow_parent_snapshot: bool,
    pub allow_agent_integration: bool,
    pub wait_default_timeout_secs: usize,
    pub brief_max_bytes: usize,
    pub result_max_bytes: usize,
}

impl Default for OrchestrationConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_same_repo: true,
            allow_nested: true,
            max_depth: 3,
            max_children_per_agent: 6,
            max_active_descendants_per_mission: 8,
            max_total_descendants_per_mission: 24,
            same_repo_default_base: "parent-head".to_string(),
            cross_repo_default_base: "leading".to_string(),
            delegated_agent_mode: "build".to_string(),
            orchestrator_mode: String::new(),
            allow_parent_snapshot: true,
            allow_agent_integration: false,
            wait_default_timeout_secs: 100,
            brief_max_bytes: 8 * 1024 * 1024,
            result_max_bytes: 256 * 1024,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ProvidersConfig {
    #[serde(flatten)]
    pub commands: IndexMap<String, ProviderCommandConfig>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminalConfig {
    pub command: String,
    pub args: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct StartupCommandTerminalConfig {
    pub command: String,
    pub args: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct LoggingConfig {
    pub level: String,
    pub path: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct EditorConfig {
    pub default: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OneshotOutput {
    Stdout,
    Tempfile,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderCommandConfig {
    pub command: String,
    pub args: Vec<String>,
    /// Named launch profiles. Mode args are appended after `args` and before
    /// resume/fork args. yvo uses `[orchestration] delegated_agent_mode` for
    /// delegated workers and `orchestrator_mode` for orchestrator sessions.
    pub launch_modes: BTreeMap<String, Vec<String>>,
    pub resume_args: Option<Vec<String>>,
    pub fork_args: Option<Vec<String>>,
    pub resume_wait_timeout_ms: Option<u64>,
    /// Optional args for starting a fresh interactive session with an initial
    /// prompt. At least one arg must contain the `{prompt}` placeholder. Set
    /// this to an empty list to disable initial-prompt delivery; when it is
    /// absent, yvo fills in stock defaults for stock providers and falls back
    /// to typing for everyone else.
    pub initial_prompt_args: Option<Vec<String>>,
    pub oneshot_args: Vec<String>,
    pub oneshot_output: OneshotOutput,
    pub install_hint: Option<String>,
    pub forward_scroll: bool,
    pub session_discovery: Option<SessionDiscoveryConfig>,
}

/// How yvo finds a provider's own conversation session IDs.
///
/// Providers that expose session IDs in a local store can opt in here. Yvo
/// uses the discovered ID for `{provider_session_id}` placeholders in
/// `resume_args` and `fork_args`, and for auto-reopening agents.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "strategy", rename_all = "snake_case")]
pub enum SessionDiscoveryConfig {
    Sqlite(SqliteSessionDiscoveryConfig),
    Json(JsonSessionDiscoveryConfig),
    #[serde(rename = "none")]
    Disabled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SqliteSessionDiscoveryConfig {
    /// SQLite database files to inspect. Paths support `$VAR` and `~`.
    pub databases: Vec<String>,
    /// Tables to inspect. If several contain a match, the newest row wins.
    pub tables: Vec<String>,
    pub id_column: String,
    pub directory_column: String,
    pub updated_column: String,
}

impl Default for SqliteSessionDiscoveryConfig {
    fn default() -> Self {
        Self {
            databases: Vec::new(),
            tables: vec!["session".to_string()],
            id_column: "id".to_string(),
            directory_column: "directory".to_string(),
            updated_column: "time_updated".to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct JsonSessionDiscoveryConfig {
    /// Directories to search recursively for JSON session files.
    pub roots: Vec<String>,
    pub id_field: String,
    /// Fields to try, in order, when reading the session's working directory.
    pub directory_fields: Vec<String>,
}

impl Default for JsonSessionDiscoveryConfig {
    fn default() -> Self {
        Self {
            roots: Vec::new(),
            id_field: "id".to_string(),
            directory_fields: vec!["directory".to_string(), "path".to_string()],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectConfig {
    #[serde(default = "new_project_id")]
    pub id: String,
    pub path: String,
    pub name: Option<String>,
    pub default_provider: Option<String>,
    pub leading_branch: Option<String>,
    pub auto_reopen_agents: Option<bool>,
    pub startup_command: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

fn new_project_id() -> String {
    Uuid::new_v4().to_string()
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    pub left_width_pct: u16,
    pub right_width_pct: u16,
    #[serde(alias = "hide_scratch_right_pane")]
    pub hide_starting_right_pane: bool,
    pub terminal_pane_height_pct: u16,
    pub empty_project_separator_min_projects: u16,
    pub staged_pane_height_pct: u16,
    pub commit_pane_height_pct: u16,
    pub agent_scrollback_lines: usize,
    pub branch_sync_interval: u16,
    pub base_branch_fetch_interval: u16,
    pub show_diff_line_numbers: bool,
    pub diff_tab_width: u16,
    pub github_integration: bool,
    pub auto_reopen_agents: bool,
    pub deleted_agent_retention_days: u16,
    pub pr_banner_position: String,
    /// Seconds between background PR status refreshes. Clamped to at least 15.
    pub github_poll_interval_seconds: u16,
    /// Show the focusable Pull Requests section above Changes in the right pane.
    pub pr_section: bool,
    /// Maximum PR rows shown before the section scrolls (borders excluded).
    pub pr_section_max_rows: u16,
    /// Include PRs from related agents in other projects in the PR section.
    pub pr_section_show_related: bool,
    pub macro_focus_on_launch: bool,
    pub theme: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            defaults: Defaults::default(),
            agent_control: AgentControlConfig::default(),
            orchestration: OrchestrationConfig::default(),
            env: BTreeMap::new(),
            providers: ProvidersConfig::default(),
            terminal: TerminalConfig::default(),
            startup_command_terminal: StartupCommandTerminalConfig::default(),
            logging: LoggingConfig {
                level: "info".to_string(),
                path: "yvo.log".to_string(),
            },
            projects: Vec::new(),
            ui: UiConfig {
                left_width_pct: 20,
                right_width_pct: 23,
                hide_starting_right_pane: true,
                terminal_pane_height_pct: 35,
                empty_project_separator_min_projects: 5,
                staged_pane_height_pct: 50,
                commit_pane_height_pct: 40,
                agent_scrollback_lines: 10_000,
                branch_sync_interval: 30,
                base_branch_fetch_interval: 300,
                show_diff_line_numbers: false,
                diff_tab_width: 4,
                github_integration: true,
                auto_reopen_agents: false,
                deleted_agent_retention_days: 30,
                pr_banner_position: "bottom".to_string(),
                github_poll_interval_seconds: 45,
                pr_section: true,
                pr_section_max_rows: 6,
                pr_section_show_related: true,
                macro_focus_on_launch: false,
                theme: crate::theme::DEFAULT_THEME_NAME.to_string(),
            },
            editor: EditorConfig::default(),
            keys: KeysConfig::default(),
            macros: MacrosConfig::default(),
        }
    }
}

impl Default for KeysConfig {
    fn default() -> Self {
        let mut bindings = BTreeMap::new();
        for def in keybindings::BINDING_DEFS {
            if def.default_keys.is_empty() {
                continue;
            }
            let keys: Vec<String> = def
                .default_keys
                .iter()
                .map(|k| keybindings::format_key_for_config(*k))
                .collect();
            bindings.insert(def.action.config_name().to_string(), keys);
        }
        Self {
            show_terminal_keys: true,
            bindings,
        }
    }
}

impl Default for Defaults {
    fn default() -> Self {
        let start_directory = home::home_dir().map(|p| p.to_string_lossy().to_string());
        Self {
            provider: "claude".to_string(),
            start_directory,
            commit_prompt: Some(DEFAULT_COMMIT_PROMPT.to_string()),
            enable_randomized_pet_name_by_default: false,
            pull_before_creating_agent_by_default: true,
        }
    }
}

impl Default for ProvidersConfig {
    fn default() -> Self {
        let commands = default_provider_commands()
            .into_iter()
            .map(|(name, config)| (name.to_string(), config))
            .collect();
        Self { commands }
    }
}

impl Default for ProviderCommandConfig {
    fn default() -> Self {
        Self {
            command: String::new(),
            args: Vec::new(),
            launch_modes: BTreeMap::new(),
            resume_args: None,
            fork_args: None,
            resume_wait_timeout_ms: None,
            initial_prompt_args: None,
            oneshot_args: Vec::new(),
            oneshot_output: OneshotOutput::Stdout,
            install_hint: None,
            forward_scroll: false,
            session_discovery: None,
        }
    }
}

impl ProviderCommandConfig {
    /// Build interactive args for an optional launch mode.
    ///
    /// Composition order is `args` → mode args → resume args. Keeping mode
    /// args before resume args lets provider subcommands (`codex resume`,
    /// `opencode --session`) stay in their expected position while still
    /// applying the selected profile.
    pub fn interactive_args_with_mode(
        &self,
        resume_session: bool,
        provider_session_id: Option<&str>,
        mode: Option<&str>,
    ) -> Vec<String> {
        let mut args = self.args.clone();
        if let Some(mode_args) = self.launch_mode_args(mode) {
            args.extend(mode_args.iter().cloned());
        }
        if resume_session && let Some(resume_args) = self.resume_args_for(provider_session_id) {
            args.extend(resume_args);
        }
        args
    }

    /// Expand the configured initial-prompt args for a fresh interactive
    /// session. Returns `None` when the provider has not opted in, the list is
    /// explicitly empty, or no argument contains the required `{prompt}`
    /// placeholder (in that case the caller falls back to typing).
    pub fn initial_prompt_args_for(&self, prompt: &str) -> Option<Vec<String>> {
        let args = self
            .initial_prompt_args
            .as_ref()
            .filter(|args| !args.is_empty())?;
        if !args.iter().any(|arg| arg.contains("{prompt}")) {
            return None;
        }
        Some(
            args.iter()
                .map(|arg| arg.replace("{prompt}", prompt))
                .collect(),
        )
    }

    /// Args configured for a named launch mode. `None` or `"none"` disables
    /// mode args. Unknown names return `None`; callers that need strict
    /// validation check [`Self::has_launch_mode`] first.
    pub fn launch_mode_args(&self, mode: Option<&str>) -> Option<&[String]> {
        let mode = mode?.trim();
        if mode.is_empty() || mode.eq_ignore_ascii_case("none") {
            return None;
        }
        self.configured_launch_mode(mode).map(Vec::as_slice)
    }

    fn configured_launch_mode(&self, mode: &str) -> Option<&Vec<String>> {
        self.launch_modes
            .get(&mode.to_ascii_lowercase())
            .or_else(|| {
                self.launch_modes
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case(mode))
                    .map(|(_, args)| args)
            })
    }

    pub fn has_launch_mode(&self, mode: &str) -> bool {
        let mode = mode.trim();
        !mode.is_empty()
            && !mode.eq_ignore_ascii_case("none")
            && self.configured_launch_mode(mode).is_some()
    }

    pub fn launch_mode_names(&self) -> Vec<&str> {
        self.launch_modes.keys().map(String::as_str).collect()
    }

    pub fn resume_args_for(&self, provider_session_id: Option<&str>) -> Option<Vec<String>> {
        self.session_args_for(self.resume_args.as_deref(), provider_session_id)
    }

    pub fn fork_args_for(&self, provider_session_id: Option<&str>) -> Option<Vec<String>> {
        self.session_args_for(self.fork_args.as_deref(), provider_session_id)
    }

    fn session_args_for(
        &self,
        configured_args: Option<&[String]>,
        provider_session_id: Option<&str>,
    ) -> Option<Vec<String>> {
        let configured_args = configured_args.filter(|args| !args.is_empty())?;
        let requires_provider_session_id = configured_args
            .iter()
            .any(|arg| arg.contains("{provider_session_id}"));
        if requires_provider_session_id && provider_session_id.is_none() {
            return None;
        }
        Some(
            configured_args
                .iter()
                .map(|arg| {
                    arg.replace(
                        "{provider_session_id}",
                        provider_session_id.unwrap_or_default(),
                    )
                })
                .collect(),
        )
    }

    pub fn supports_session_resume(&self) -> bool {
        self.resume_args
            .as_ref()
            .map(|args| !args.is_empty())
            .unwrap_or(false)
    }
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            level: "info".to_string(),
            path: "yvo.log".to_string(),
        }
    }
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            command: default_terminal_command(),
            args: default_terminal_args(),
        }
    }
}

impl Default for StartupCommandTerminalConfig {
    fn default() -> Self {
        Self {
            command: "$SHELL".to_string(),
            args: vec!["-l".to_string(), "-c".to_string()],
        }
    }
}

impl Default for EditorConfig {
    fn default() -> Self {
        Self {
            default: "cursor".to_string(),
        }
    }
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            left_width_pct: 17,
            right_width_pct: 19,
            hide_starting_right_pane: true,
            terminal_pane_height_pct: 35,
            empty_project_separator_min_projects: 5,
            staged_pane_height_pct: 50,
            commit_pane_height_pct: 40,
            agent_scrollback_lines: 10_000,
            branch_sync_interval: 30,
            base_branch_fetch_interval: 300,
            show_diff_line_numbers: false,
            diff_tab_width: 4,
            github_integration: true,
            auto_reopen_agents: false,
            deleted_agent_retention_days: 30,
            pr_banner_position: "bottom".to_string(),
            github_poll_interval_seconds: 45,
            pr_section: true,
            pr_section_max_rows: 6,
            pr_section_show_related: true,
            macro_focus_on_launch: false,
            theme: crate::theme::DEFAULT_THEME_NAME.to_string(),
        }
    }
}

impl Config {
    pub fn default_provider(&self) -> ProviderKind {
        ProviderKind::from_str(&self.defaults.provider)
    }

    pub fn default_commit_prompt(&self) -> String {
        self.defaults
            .commit_prompt
            .as_ref()
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| DEFAULT_COMMIT_PROMPT.to_string())
    }
}

impl ProvidersConfig {
    pub fn get(&self, name: &str) -> Option<&ProviderCommandConfig> {
        self.commands.get(name)
    }

    pub fn ensure_defaults(&mut self) {
        for (name, config) in default_provider_commands() {
            match self.commands.entry(name.to_string()) {
                indexmap::map::Entry::Vacant(entry) => {
                    entry.insert(config);
                }
                indexmap::map::Entry::Occupied(mut entry) => {
                    // Only backfill stock profiles into a block that still
                    // looks like the stock command. A customized provider keeps
                    // whatever mode profiles the user wrote.
                    let stock_initial_prompt_block = entry.get().command == config.command
                        && entry.get().args == config.args
                        && (entry.get().launch_modes.is_empty()
                            || entry.get().launch_modes == config.launch_modes);
                    if entry.get().launch_modes.is_empty()
                        && entry.get().command == config.command
                        && entry.get().args == config.args
                    {
                        entry.get_mut().launch_modes = config.launch_modes;
                    }
                    if entry.get().resume_args.is_none() {
                        entry.get_mut().resume_args = config.resume_args;
                    }
                    if entry.get().fork_args.is_none() {
                        entry.get_mut().fork_args = config.fork_args;
                    }
                    if entry.get().resume_wait_timeout_ms.is_none() {
                        entry.get_mut().resume_wait_timeout_ms = config.resume_wait_timeout_ms;
                    }
                    if entry.get().initial_prompt_args.is_none() && stock_initial_prompt_block {
                        entry.get_mut().initial_prompt_args = config.initial_prompt_args.clone();
                    }
                    if entry.get().session_discovery.is_none() {
                        entry.get_mut().session_discovery = config.session_discovery.clone();
                    }
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct YvoPaths {
    pub root: PathBuf,
    pub config_path: PathBuf,
    pub sessions_db_path: PathBuf,
    pub worktrees_root: PathBuf,
    /// Path to the agent control socket. Agent processes use this to ask the
    /// running yvo instance to create related worktrees.
    pub control_socket_path: PathBuf,
    /// Path to the lockfile that enforces a single yvo instance per
    /// config directory. Contains the PID of the holder.
    pub lock_path: PathBuf,
}

impl YvoPaths {
    pub fn discover() -> Result<Self> {
        let root = resolve_root(
            env::var_os("YVO_HOME"),
            home::home_dir(),
            env::var_os("XDG_CONFIG_HOME"),
        )?;
        let control_socket_path = env::var_os("YVO_SOCKET")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| root.join("yvo.sock"));
        Ok(Self {
            config_path: root.join("config.toml"),
            sessions_db_path: root.join("sessions.sqlite3"),
            worktrees_root: root.join("worktrees"),
            control_socket_path,
            lock_path: root.join("yvo.lock"),
            root,
        })
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        fs::create_dir_all(&self.root)
            .with_context(|| format!("failed to create {}", self.root.display()))?;
        fs::create_dir_all(&self.worktrees_root)
            .with_context(|| format!("failed to create {}", self.worktrees_root.display()))?;
        Ok(())
    }

    /// Root directory for starting agents that are not attached to a project.
    /// Starting folders live under the yvo data directory and are runtime state,
    /// not project configuration.
    pub fn starting_root(&self) -> PathBuf {
        self.root.join("starting")
    }
}

pub fn ensure_config(paths: &YvoPaths) -> Result<Config> {
    paths.ensure_dirs()?;
    if !paths.config_path.exists() {
        fs::write(&paths.config_path, render_default_config())
            .with_context(|| format!("failed to write {}", paths.config_path.display()))?;
    }

    let raw = fs::read_to_string(&paths.config_path)
        .with_context(|| format!("failed to read {}", paths.config_path.display()))?;
    let mut doc: DocumentMut = raw
        .parse()
        .with_context(|| format!("failed to parse {}", paths.config_path.display()))?;
    let deprecations_changed = apply_config_deprecations(&mut doc)?;
    let retired_changed = prune_retired_providers(&mut doc);
    let opencode_resume_changed = disable_unsafe_stock_opencode_resume(&mut doc);
    let opencode_launch_modes_changed = repair_opencode_launch_modes(&mut doc);
    let opencode_initial_prompt_changed = repair_opencode_initial_prompt_args(&mut doc);
    let initial_prompt_args_changed = ensure_stock_initial_prompt_args(&mut doc);
    let launch_modes_changed = ensure_stock_launch_modes(&mut doc);
    if deprecations_changed
        || retired_changed
        || opencode_resume_changed
        || opencode_launch_modes_changed
        || opencode_initial_prompt_changed
        || initial_prompt_args_changed
        || launch_modes_changed
    {
        fs::write(&paths.config_path, doc.to_string())
            .with_context(|| format!("failed to write {}", paths.config_path.display()))?;
    }

    let mut config: Config = toml::from_str(&doc.to_string())
        .with_context(|| format!("failed to parse {}", paths.config_path.display()))?;
    config.providers.ensure_defaults();
    validate_project_envs(&config)?;
    Ok(config)
}

/// Human-readable warnings for providers that opted into initial-prompt
/// delivery without a `{prompt}` placeholder. The launch path falls back to
/// typing, which is safe but timing-sensitive, so callers log these after the
/// logger is initialized.
pub(crate) fn initial_prompt_args_warnings(config: &Config) -> Vec<String> {
    let mut warnings = Vec::new();
    for (name, provider) in &config.providers.commands {
        if let Some(args) = &provider.initial_prompt_args
            && !args.is_empty()
            && !args.iter().any(|arg| arg.contains("{prompt}"))
        {
            warnings.push(format!(
                "provider \"{name}\" has initial_prompt_args without a {{prompt}} placeholder; \
                 yvo will type initial prompts into the PTY instead"
            ));
        }
    }
    warnings
}

/// Write [`initial_prompt_args_warnings`] to the log. Call this only after
/// `logger::init`; warnings emitted before initialization are dropped.
pub(crate) fn log_initial_prompt_args_warnings(config: &Config) {
    for warning in initial_prompt_args_warnings(config) {
        crate::logger::warn(&warning);
    }
}

fn validate_project_envs(config: &Config) -> Result<()> {
    for project in &config.projects {
        resolve_agent_env(&config.env, &project.env).with_context(|| {
            format!(
                "invalid env for project {}",
                project.name.as_deref().unwrap_or(&project.path)
            )
        })?;
    }
    resolve_project_env(&config.env).context("invalid global env")?;
    Ok(())
}

#[derive(Clone, Copy, Debug)]
struct DeprecatedConfigKey {
    section: &'static str,
    key: &'static str,
}

#[derive(Clone, Copy)]
#[allow(dead_code)]
enum DeprecatedConfigKeyAction {
    Replace {
        migrate: fn(&mut DocumentMut, DeprecatedConfigKey, Item) -> Result<()>,
    },
    Remove,
    Fail {
        message: &'static str,
    },
}

#[derive(Clone, Copy)]
struct DeprecatedConfigKeyRule {
    old: DeprecatedConfigKey,
    action: DeprecatedConfigKeyAction,
}

const DEPRECATED_CONFIG_KEYS: &[DeprecatedConfigKeyRule] = &[
    DeprecatedConfigKeyRule {
        old: DeprecatedConfigKey {
            section: "defaults",
            key: "prompt_for_name",
        },
        action: DeprecatedConfigKeyAction::Replace {
            migrate: migrate_prompt_for_name,
        },
    },
    DeprecatedConfigKeyRule {
        old: DeprecatedConfigKey {
            section: "ui",
            key: "hide_scratch_right_pane",
        },
        action: DeprecatedConfigKeyAction::Replace {
            migrate: migrate_hide_scratch_right_pane,
        },
    },
];

fn apply_config_deprecations(doc: &mut DocumentMut) -> Result<bool> {
    apply_config_deprecations_with(doc, DEPRECATED_CONFIG_KEYS)
}

fn apply_config_deprecations_with(
    doc: &mut DocumentMut,
    rules: &[DeprecatedConfigKeyRule],
) -> Result<bool> {
    let mut changed = false;
    for rule in rules {
        let Some(old_item) = remove_table_key_item(doc, rule.old.section, rule.old.key) else {
            continue;
        };
        match rule.action {
            DeprecatedConfigKeyAction::Replace { migrate } => {
                migrate(doc, rule.old, old_item)?;
            }
            DeprecatedConfigKeyAction::Remove => {}
            DeprecatedConfigKeyAction::Fail { message } => {
                bail!(
                    "unsupported config key [{}.{}]: {}",
                    rule.old.section,
                    rule.old.key,
                    message
                );
            }
        }
        changed = true;
    }
    Ok(changed)
}

fn migrate_prompt_for_name(
    doc: &mut DocumentMut,
    old: DeprecatedConfigKey,
    old_item: Item,
) -> Result<()> {
    let Some(prompt_for_name) = old_item.as_value().and_then(Value::as_bool) else {
        bail!(
            "unsupported config key [{}.{}]: expected a boolean value",
            old.section,
            old.key
        );
    };

    let table = ensure_table(doc, "defaults");
    if !table.contains_key("enable_randomized_pet_name_by_default") {
        table["enable_randomized_pet_name_by_default"] = toml_edit::value(!prompt_for_name);
    }
    Ok(())
}

fn migrate_hide_scratch_right_pane(
    doc: &mut DocumentMut,
    old: DeprecatedConfigKey,
    old_item: Item,
) -> Result<()> {
    let Some(hide_pane) = old_item.as_value().and_then(Value::as_bool) else {
        bail!(
            "unsupported config key [{}.{}]: expected a boolean value",
            old.section,
            old.key
        );
    };

    let table = ensure_table(doc, "ui");
    if !table.contains_key("hide_starting_right_pane") {
        table["hide_starting_right_pane"] = toml_edit::value(hide_pane);
    }
    Ok(())
}

/// Providers yvo used to ship as defaults but has since retired. Each entry
/// carries the exact stock config yvo shipped, so an untouched block can be
/// recognized and removed from existing configs while a user-customized block
/// of the same name is preserved (config wins for explicit preferences).
///
/// A retired provider is no longer rendered into new configs and no longer
/// added by [`ProvidersConfig::ensure_defaults`]. A worktree still pinned to it
/// is refused at launch (see the provider availability guard) until the user
/// restores a `[name]` block in config or switches the worktree's provider.
fn retired_providers() -> [(&'static str, ProviderCommandConfig); 1] {
    [("gemini", retired_stock_gemini())]
}

/// The exact `[gemini]` block yvo shipped before Gemini was retired (Google
/// deprecated the Gemini CLI in favor of Antigravity). Used to recognize an
/// untouched stock block so it can be pruned from existing configs.
fn retired_stock_gemini() -> ProviderCommandConfig {
    ProviderCommandConfig {
        command: "gemini".to_string(),
        args: Vec::new(),
        launch_modes: BTreeMap::new(),
        resume_args: Some(vec!["--resume".to_string()]),
        fork_args: None,
        resume_wait_timeout_ms: None,
        initial_prompt_args: None,
        oneshot_args: vec!["-p".to_string(), "{prompt}".to_string()],
        oneshot_output: OneshotOutput::Stdout,
        install_hint: Some("brew install gemini-cli".to_string()),
        forward_scroll: false,
        session_discovery: None,
    }
}

/// The OpenCode block yvo shipped before disabling provider-level resume. Its
/// `--continue` flag resumes OpenCode's most recent global session, so startup
/// auto-reopen could attach several yvo worktrees to the same conversation.
fn unsafe_stock_opencode_resume() -> ProviderCommandConfig {
    ProviderCommandConfig {
        command: "opencode".to_string(),
        args: Vec::new(),
        launch_modes: BTreeMap::new(),
        resume_args: Some(vec!["--continue".to_string()]),
        fork_args: None,
        resume_wait_timeout_ms: Some(3_000),
        initial_prompt_args: None,
        oneshot_args: vec!["run".to_string(), "{prompt}".to_string()],
        oneshot_output: OneshotOutput::Stdout,
        install_hint: Some("curl -fsSL https://opencode.ai/install | bash".to_string()),
        forward_scroll: true,
        session_discovery: None,
    }
}

/// Replace unsafe stock OpenCode resume args in existing configs while
/// preserving customized OpenCode blocks. This keeps auto-reopen from asking
/// OpenCode for its global "last session" for every worktree.
fn disable_unsafe_stock_opencode_resume(doc: &mut DocumentMut) -> bool {
    let Some(providers) = doc.get_mut("providers").and_then(Item::as_table_mut) else {
        return false;
    };
    let Some(table) = providers.get_mut("opencode").and_then(Item::as_table_mut) else {
        return false;
    };
    let Some(provider) = provider_table_config(table) else {
        return false;
    };
    let has_explicit_fork_args = table.contains_key("fork_args");
    let unsafe_stock = unsafe_stock_opencode_resume();
    if provider.command != unsafe_stock.command
        || provider.args != unsafe_stock.args
        || provider.resume_args != unsafe_stock.resume_args
        || has_explicit_fork_args
        || provider.oneshot_args != unsafe_stock.oneshot_args
        || provider.oneshot_output != unsafe_stock.oneshot_output
        || provider.install_hint != unsafe_stock.install_hint
        || provider.forward_scroll != unsafe_stock.forward_scroll
    {
        return false;
    }

    let safe_stock = stock_opencode();
    let mut resume = Array::new();
    for arg in safe_stock.resume_args.as_deref().unwrap_or(&[]) {
        resume.push(arg.as_str());
    }
    table["resume_args"] = toml_edit::value(resume);
    let mut fork = Array::new();
    for arg in safe_stock.fork_args.as_deref().unwrap_or(&[]) {
        fork.push(arg.as_str());
    }
    table["fork_args"] = toml_edit::value(fork);
    table.remove("resume_wait_timeout_ms");
    true
}

/// Remove top-level provider tables for retired providers when they still match
/// the stock block yvo shipped. A customized block (or one a user adds back
/// later) does not match and is left untouched. Returns whether the document
/// changed.
fn prune_retired_providers(doc: &mut DocumentMut) -> bool {
    // Providers live under the `[providers.<name>]` table in config.toml.
    let Some(providers) = doc.get_mut("providers").and_then(Item::as_table_mut) else {
        return false;
    };
    let mut changed = false;
    for (name, stock) in retired_providers() {
        let matches = providers
            .get(name)
            .and_then(Item::as_table)
            .is_some_and(|table| table_matches_provider_config(table, &stock));
        if matches {
            providers.remove(name);
            changed = true;
        }
    }
    changed
}

/// Add the stock `launch_modes` table to existing provider blocks that still
/// match the stock block. A customized provider block is left untouched so a
/// user's own args are never rewritten. Returns whether the document changed.
fn ensure_stock_launch_modes(doc: &mut DocumentMut) -> bool {
    let Some(providers) = doc.get_mut("providers").and_then(Item::as_table_mut) else {
        return false;
    };
    let mut changed = false;
    for (name, stock) in default_provider_commands() {
        if stock.launch_modes.is_empty() {
            continue;
        }
        let Some(table) = providers.get_mut(name).and_then(Item::as_table_mut) else {
            continue;
        };
        if table.contains_key("launch_modes") {
            continue;
        }
        let Some(mut parsed) = provider_table_config(table) else {
            continue;
        };
        let mut stock_without_modes = stock.clone();
        stock_without_modes.launch_modes.clear();
        parsed.launch_modes.clear();
        // Ignore initial-prompt delivery here; a separate migration owns that
        // field, and older configs do not have it yet.
        stock_without_modes.initial_prompt_args = parsed.initial_prompt_args.clone();
        let Some(canonical) = canonical_stock_config(&stock_without_modes) else {
            continue;
        };
        if parsed != canonical {
            continue;
        }
        let mut modes = Table::new();
        for (mode, args) in &stock.launch_modes {
            let mut array = Array::new();
            for arg in args {
                array.push(arg.as_str());
            }
            modes[mode] = toml_edit::value(array);
        }
        modes.decor_mut().set_prefix(
            "# Named launch profiles. Yvo appends the selected profile's args after\n\
             # `args` and before resume/fork args. `[orchestration] delegated_agent_mode`\n\
             # chooses the default for delegated workers; `orchestrator_mode` optionally\n\
             # chooses one for orchestrator agents. Use \"none\" to launch with plain args.\n",
        );
        table.insert("launch_modes", Item::Table(modes));
        changed = true;
    }
    changed
}

/// Add stock `initial_prompt_args` to existing provider blocks that still use
/// the stock command, args, and launch modes. An empty stock list is written
/// explicitly so a provider that relies on typed delivery (such as OpenCode)
/// documents how its initial prompt is delivered. A provider customized in any
/// of those fields is left untouched so yvo never starts sending a prompt
/// through flags the CLI may not support or duplicates a prompt flag already
/// present in a custom launch mode. Returns whether the document changed.
fn ensure_stock_initial_prompt_args(doc: &mut DocumentMut) -> bool {
    let Some(providers) = doc.get_mut("providers").and_then(Item::as_table_mut) else {
        return false;
    };
    let mut changed = false;
    for (name, stock) in default_provider_commands() {
        let Some(stock_args) = stock.initial_prompt_args.as_ref() else {
            continue;
        };
        let Some(table) = providers.get_mut(name).and_then(Item::as_table_mut) else {
            continue;
        };
        if table.contains_key("initial_prompt_args") {
            continue;
        }
        let Some(parsed) = provider_table_config(table) else {
            continue;
        };
        if parsed.command != stock.command || parsed.args != stock.args {
            continue;
        }
        if !parsed.launch_modes.is_empty() && parsed.launch_modes != stock.launch_modes {
            continue;
        }
        set_initial_prompt_args(table, stock_args);
        changed = true;
    }
    changed
}

/// The OpenCode launch profiles yvo shipped before OpenCode v2 removed the
/// root `--agent` flag. Passing them makes the TUI exit with "Unrecognized
/// flag", so an untouched block is repaired when the config is loaded.
fn buggy_stock_opencode_launch_modes() -> BTreeMap<String, Vec<String>> {
    provider_launch_modes(&[
        ("build", &["--agent", "build"]),
        ("plan", &["--agent", "plan"]),
    ])
}

/// Replace the broken stock OpenCode launch profiles with the current stock
/// profiles. A customized `launch_modes` table is left untouched so user args
/// are never rewritten. Returns whether the document changed.
fn repair_opencode_launch_modes(doc: &mut DocumentMut) -> bool {
    let Some(providers) = doc.get_mut("providers").and_then(Item::as_table_mut) else {
        return false;
    };
    let Some(table) = providers.get_mut("opencode").and_then(Item::as_table_mut) else {
        return false;
    };
    let Some(parsed) = provider_table_config(table) else {
        return false;
    };
    if parsed.launch_modes != buggy_stock_opencode_launch_modes() {
        return false;
    }
    patch_launch_modes(table, &stock_opencode().launch_modes);
    true
}

/// The stock OpenCode `initial_prompt_args` yvo shipped when handoff prompts
/// moved to provider launch args. OpenCode's `--prompt` path can create a
/// session on the built-in `build` agent before the configured agents finish
/// loading, so an untouched block is repaired to typed delivery.
fn unsafe_stock_opencode_initial_prompt_args() -> Vec<String> {
    vec!["--prompt".to_string(), "{prompt}".to_string()]
}

/// Replace the unsafe stock OpenCode initial-prompt flags with typed delivery
/// while preserving a customized OpenCode block. Returns whether the document
/// changed.
fn repair_opencode_initial_prompt_args(doc: &mut DocumentMut) -> bool {
    let Some(providers) = doc.get_mut("providers").and_then(Item::as_table_mut) else {
        return false;
    };
    let Some(table) = providers.get_mut("opencode").and_then(Item::as_table_mut) else {
        return false;
    };
    let Some(parsed) = provider_table_config(table) else {
        return false;
    };
    if parsed.initial_prompt_args.as_deref()
        != Some(unsafe_stock_opencode_initial_prompt_args().as_slice())
    {
        return false;
    }
    let stock = stock_opencode();
    // A missing launch_modes table is old but still stock; the launch-mode
    // migration runs separately and will backfill it.
    let stock_launch_modes =
        parsed.launch_modes.is_empty() || parsed.launch_modes == stock.launch_modes;
    if parsed.command != stock.command
        || parsed.args != stock.args
        || !stock_launch_modes
        || parsed.resume_args != stock.resume_args
        || parsed.fork_args != stock.fork_args
        || parsed.oneshot_args != stock.oneshot_args
        || parsed.oneshot_output != stock.oneshot_output
        || parsed.install_hint != stock.install_hint
        || parsed.forward_scroll != stock.forward_scroll
    {
        return false;
    }
    set_initial_prompt_args(table, &[]);
    true
}

fn set_initial_prompt_args(table: &mut Table, args: &[String]) {
    let mut array = Array::new();
    for arg in args {
        array.push(arg.as_str());
    }
    table.insert("initial_prompt_args", toml_edit::value(array));
    if let Some(mut key) = table.key_mut("initial_prompt_args") {
        key.leaf_decor_mut().set_prefix(
            "# Optional args for launching a fresh interactive session with an initial prompt.\n\
             # At least one arg must contain {prompt}. Set this to [] to type the prompt after startup.\n",
        );
    }
}

/// Parse a `[providers.<name>]` table (as it appears in config.toml) into a
/// `ProviderCommandConfig`. Wrapping the table in a standalone document avoids
/// any ambiguity about table headers when serializing it back to a string.
fn provider_table_config(table: &Table) -> Option<ProviderCommandConfig> {
    #[derive(serde::Deserialize)]
    struct Wrapper {
        provider: ProviderCommandConfig,
    }
    let mut doc = DocumentMut::new();
    doc.insert("provider", Item::Table(table.clone()));
    toml::from_str::<Wrapper>(&doc.to_string())
        .ok()
        .map(|wrapper| wrapper.provider)
}

/// The stock provider config yvo shipped, normalized through the same
/// render → parse round-trip a real config undergoes. This matters because the
/// renderer writes optional fields explicitly (e.g. a `None`
/// `resume_wait_timeout_ms` is written as `0`), so the on-disk block parses back
/// with `Some(0)`. Round-tripping the stock the same way keeps the comparison
/// honest instead of mismatching on representation.
fn canonical_stock_config(stock: &ProviderCommandConfig) -> Option<ProviderCommandConfig> {
    let mut rendered = String::new();
    render_provider_config(&mut rendered, "probe", stock);
    let doc: DocumentMut = rendered.parse().ok()?;
    let table = doc.get("providers")?.get("probe")?.as_table()?;
    provider_table_config(table)
}

/// Whether a config's provider table is the stock block yvo shipped (so it can
/// be retired), as opposed to one the user customized (which is preserved).
fn table_matches_provider_config(table: &Table, stock: &ProviderCommandConfig) -> bool {
    match (provider_table_config(table), canonical_stock_config(stock)) {
        (Some(user), Some(canonical)) => user == canonical,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Config schema: defines the layout, comments, and value accessors for the
// TOML config file. Adding a new setting means adding a struct field, its
// Default value, and one entry here — comments live in exactly one place.
// ---------------------------------------------------------------------------

/// A value extracted from [`Config`] for rendering into TOML.
enum FieldValue {
    Str(String),
    OptStr(Option<String>),
    U16(u16),
    Usize(usize),
    Bool(bool),
    MultilineStr(Option<String>),
}

/// A comment source: static string or dynamically built.
enum CommentSource {
    Static(&'static str),
    Dynamic(String),
}

/// One entry in the config file layout.
enum ConfigEntry {
    /// A comment line (must include the leading `#`).
    Comment(&'static str),
    /// A blank line for spacing.
    Blank,
    /// A TOML section header, e.g. `[defaults]`.
    Section(&'static str),
    /// A key = value line with an optional comment above it.
    Field {
        key: &'static str,
        comment: Option<CommentSource>,
        value_fn: fn(&Config) -> FieldValue,
    },
    /// Renders all `[providers.*]` sub-tables dynamically.
    Providers,
    /// Renders `[[projects]]` declarations.
    Projects,
    /// Renders the top-level `[env]` table.
    Env,
    /// Renders the `[terminal]` section.
    Terminal,
    /// Renders the `[startup_command_terminal]` section.
    StartupCommandTerminal,
    /// Renders the `[keys]` section with all keybindings.
    Keys,
    /// Renders the `[macros]` section with text macros.
    Macros,
}

fn config_schema(generate_commit_key: &str) -> Vec<ConfigEntry> {
    vec![
        ConfigEntry::Comment("# yvo configuration"),
        ConfigEntry::Comment(
            "# Every value is materialized here so the file doubles as documentation.",
        ),
        ConfigEntry::Blank,
        ConfigEntry::Section("defaults"),
        ConfigEntry::Field {
            key: "provider",
            comment: Some(CommentSource::Static(
                "# Global fallback provider for new sessions.\n\
                 # Project-specific provider overrides are managed inside yvo, not in this file.",
            )),
            value_fn: |c| FieldValue::Str(c.defaults.provider.clone()),
        },
        ConfigEntry::Field {
            key: "start_directory",
            comment: Some(CommentSource::Static(
                "# Starting directory for the project browser.",
            )),
            value_fn: |c| FieldValue::OptStr(c.defaults.start_directory.clone()),
        },
        ConfigEntry::Blank,
        ConfigEntry::Field {
            key: "commit_prompt",
            comment: Some(CommentSource::Dynamic(format!(
                "# Prompt sent to the AI provider when generating commit messages ({generate_commit_key}).\n\
                 # The staged diff is appended automatically after the prompt text.\n\
                 # This is app-wide; projects do not carry their own commit prompts.",
            ))),
            value_fn: |c| FieldValue::MultilineStr(c.defaults.commit_prompt.clone()),
        },
        ConfigEntry::Blank,
        ConfigEntry::Field {
            key: "enable_randomized_pet_name_by_default",
            comment: Some(CommentSource::Static(
                "# Legacy setting retained for older config files.\n\
                 # New-agent prompts now start empty by default; use the prompt's pet-name checkbox\n\
                 # when you want yvo to fill in a random two-word pet name.",
            )),
            value_fn: |c| FieldValue::Bool(c.defaults.enable_randomized_pet_name_by_default),
        },
        ConfigEntry::Field {
            key: "pull_before_creating_agent_by_default",
            comment: Some(CommentSource::Static(
                "# When true, yvo safely fast-forward pulls the project source checkout\n\
                 # before creating a fresh project agent worktree.\n\
                 # This uses `git pull --ff-only`; it will not create merge commits or rebase.\n\
                 # Set to false to keep fresh agent creation from contacting the remote.",
            )),
            value_fn: |c| FieldValue::Bool(c.defaults.pull_before_creating_agent_by_default),
        },
        ConfigEntry::Blank,
        ConfigEntry::Section("agent_control"),
        ConfigEntry::Field {
            key: "enabled",
            comment: Some(CommentSource::Static(
                "# Allow agents running inside yvo to control yvo through the local socket\n\
                 # at <config_dir>/yvo.sock. The socket is user-only and is used by commands\n\
                 # such as `yvo agent split-out`, which create related worktrees in other repos.\n\
                 # Set to false to disable agent-initiated workspace changes.",
            )),
            value_fn: |c| FieldValue::Bool(c.agent_control.enabled),
        },
        ConfigEntry::Field {
            key: "allow_unregistered_repos",
            comment: Some(CommentSource::Static(
                "# When true, `yvo agent split-out --repo <path>` may add an unregistered git\n\
                 # checkout as a yvo project before creating the related worktree. The repo path\n\
                 # is still validated and the new project is written to config.toml and SQLite.",
            )),
            value_fn: |c| FieldValue::Bool(c.agent_control.allow_unregistered_repos),
        },
        ConfigEntry::Blank,
        ConfigEntry::Section("orchestration"),
        ConfigEntry::Field {
            key: "enabled",
            comment: Some(CommentSource::Static(
                "# Allow agents to delegate work to child agents (`yvo agent delegate`).\n\
                 # The control socket must also be enabled in [agent_control].",
            )),
            value_fn: |c| FieldValue::Bool(c.orchestration.enabled),
        },
        ConfigEntry::Field {
            key: "allow_same_repo",
            comment: Some(CommentSource::Static(
                "# Allow a child delegation to target the parent agent's own repository.",
            )),
            value_fn: |c| FieldValue::Bool(c.orchestration.allow_same_repo),
        },
        ConfigEntry::Field {
            key: "allow_nested",
            comment: Some(CommentSource::Static(
                "# Allow delegated children to create further delegations.",
            )),
            value_fn: |c| FieldValue::Bool(c.orchestration.allow_nested),
        },
        ConfigEntry::Field {
            key: "max_depth",
            comment: Some(CommentSource::Static(
                "# Maximum depth below a mission root. Direct children are depth 1.",
            )),
            value_fn: |c| FieldValue::Usize(c.orchestration.max_depth),
        },
        ConfigEntry::Field {
            key: "max_children_per_agent",
            comment: Some(CommentSource::Static(
                "# Maximum non-terminal direct children of one agent.",
            )),
            value_fn: |c| FieldValue::Usize(c.orchestration.max_children_per_agent),
        },
        ConfigEntry::Field {
            key: "max_active_descendants_per_mission",
            comment: Some(CommentSource::Static(
                "# Maximum non-terminal descendants in one mission.",
            )),
            value_fn: |c| FieldValue::Usize(c.orchestration.max_active_descendants_per_mission),
        },
        ConfigEntry::Field {
            key: "max_total_descendants_per_mission",
            comment: Some(CommentSource::Static(
                "# Maximum non-archived descendants in one mission. Archived history does\n\
                 # not consume this budget.",
            )),
            value_fn: |c| FieldValue::Usize(c.orchestration.max_total_descendants_per_mission),
        },
        ConfigEntry::Field {
            key: "same_repo_default_base",
            comment: Some(CommentSource::Static(
                "# Base mode for same-repo delegations: leading, parent-head, or parent-snapshot.",
            )),
            value_fn: |c| FieldValue::Str(c.orchestration.same_repo_default_base.clone()),
        },
        ConfigEntry::Field {
            key: "cross_repo_default_base",
            comment: Some(CommentSource::Static(
                "# Base mode for cross-repo delegations: leading or ref.",
            )),
            value_fn: |c| FieldValue::Str(c.orchestration.cross_repo_default_base.clone()),
        },
        ConfigEntry::Field {
            key: "delegated_agent_mode",
            comment: Some(CommentSource::Static(
                "# Provider launch mode for delegated workers. \"build\" is appended to the\n\
                 # provider's args when the provider defines a build profile in\n\
                 # [providers.<name>.launch_modes]. Use \"none\" to launch with plain args.",
            )),
            value_fn: |c| FieldValue::Str(c.orchestration.delegated_agent_mode.clone()),
        },
        ConfigEntry::Field {
            key: "orchestrator_mode",
            comment: Some(CommentSource::Static(
                "# Optional provider launch mode for orchestrator agents. Leave empty unless\n\
                 # the mode still allows shell commands: yvo delegates through the `yvo` CLI.\n\
                 # Most providers' plan/read-only modes prevent the delegation command.",
            )),
            value_fn: |c| FieldValue::Str(c.orchestration.orchestrator_mode.clone()),
        },
        ConfigEntry::Field {
            key: "allow_parent_snapshot",
            comment: Some(CommentSource::Static(
                "# Allow --base-mode parent-snapshot. Snapshotting captures the parent's\n\
                 # tracked and untracked, non-ignored files in a synthetic baseline commit.",
            )),
            value_fn: |c| FieldValue::Bool(c.orchestration.allow_parent_snapshot),
        },
        ConfigEntry::Field {
            key: "allow_agent_integration",
            comment: Some(CommentSource::Static(
                "# Allow a parent agent to merge a completed child into its own worktree.\n\
                 # Off by default; humans can still integrate from the CLI or UI.",
            )),
            value_fn: |c| FieldValue::Bool(c.orchestration.allow_agent_integration),
        },
        ConfigEntry::Field {
            key: "wait_default_timeout_secs",
            comment: Some(CommentSource::Static(
                "# Default timeout for `yvo agent wait`. Keep this below your agent CLI's\n\
                 # tool-call timeout; a timeout exits 2 and the caller polls again.",
            )),
            value_fn: |c| FieldValue::Usize(c.orchestration.wait_default_timeout_secs),
        },
        ConfigEntry::Field {
            key: "brief_max_bytes",
            comment: Some(CommentSource::Static(
                "# Maximum delegation brief size accepted by the CLI and TUI.",
            )),
            value_fn: |c| FieldValue::Usize(c.orchestration.brief_max_bytes),
        },
        ConfigEntry::Field {
            key: "result_max_bytes",
            comment: Some(CommentSource::Static(
                "# Maximum result payload stored on disk. Status and wait only return\n\
                 # summaries; `yvo agent result --full` reads the file directly.",
            )),
            value_fn: |c| FieldValue::Usize(c.orchestration.result_max_bytes),
        },
        ConfigEntry::Blank,
        ConfigEntry::Env,
        ConfigEntry::Blank,
        ConfigEntry::Projects,
        ConfigEntry::Blank,
        ConfigEntry::Providers,
        ConfigEntry::Terminal,
        ConfigEntry::StartupCommandTerminal,
        ConfigEntry::Section("logging"),
        ConfigEntry::Field {
            key: "level",
            comment: Some(CommentSource::Static(
                "# Log level can be error, info, or debug.",
            )),
            value_fn: |c| FieldValue::Str(c.logging.level.clone()),
        },
        ConfigEntry::Field {
            key: "path",
            comment: Some(CommentSource::Static(
                "# Relative paths are resolved from the yvo config directory.",
            )),
            value_fn: |c| FieldValue::Str(c.logging.path.clone()),
        },
        ConfigEntry::Blank,
        ConfigEntry::Section("ui"),
        ConfigEntry::Field {
            key: "left_width_pct",
            comment: Some(CommentSource::Static(
                "# Initial pane sizing percentages. They can still be resized at runtime.",
            )),
            value_fn: |c| FieldValue::U16(c.ui.left_width_pct),
        },
        ConfigEntry::Field {
            key: "right_width_pct",
            comment: Some(CommentSource::Static(
                "# Percentage of the terminal width for the right (files/diff) pane (5-80).",
            )),
            value_fn: |c| FieldValue::U16(c.ui.right_width_pct),
        },
        ConfigEntry::Field {
            key: "hide_starting_right_pane",
            comment: Some(CommentSource::Static(
                "# Hide the right files/diff pane while a starting agent is selected.\n\
                 # Starting agents are not attached to a git repository, so there are no\n\
                 # diffs to show. Set to false to always show the Starting Point mission\n\
                 # pane, even before the mission has delegated work or pull requests.",
            )),
            value_fn: |c| FieldValue::Bool(c.ui.hide_starting_right_pane),
        },
        ConfigEntry::Field {
            key: "terminal_pane_height_pct",
            comment: Some(CommentSource::Static(
                "# Maximum height percentage of the left pane used by the companion terminals list.",
            )),
            value_fn: |c| FieldValue::U16(c.ui.terminal_pane_height_pct),
        },
        ConfigEntry::Field {
            key: "empty_project_separator_min_projects",
            comment: Some(CommentSource::Static(
                "# Group projects with no agents under a \"Projects with no agents\" divider at the\n\
                 # bottom of the left pane once the total project count reaches this number.\n\
                 # Set to 0 to disable.",
            )),
            value_fn: |c| FieldValue::U16(c.ui.empty_project_separator_min_projects),
        },
        ConfigEntry::Field {
            key: "staged_pane_height_pct",
            comment: Some(CommentSource::Static(
                "# Height percentage of the right pane used by the staged changes and commit sections.\n# The remaining space goes to the unstaged changes list.",
            )),
            value_fn: |c| FieldValue::U16(c.ui.staged_pane_height_pct),
        },
        ConfigEntry::Field {
            key: "commit_pane_height_pct",
            comment: Some(CommentSource::Static(
                "# Height percentage of the staged section used by the commit message input.\n# The remaining space goes to the staged changes list.",
            )),
            value_fn: |c| FieldValue::U16(c.ui.commit_pane_height_pct),
        },
        ConfigEntry::Field {
            key: "agent_scrollback_lines",
            comment: Some(CommentSource::Static(
                "# Maximum number of lines retained in the embedded agent terminal scrollback.",
            )),
            value_fn: |c| FieldValue::Usize(c.ui.agent_scrollback_lines),
        },
        ConfigEntry::Field {
            key: "branch_sync_interval",
            comment: Some(CommentSource::Static(
                "# Interval in seconds for syncing git branch names in the background.\n# Keeps yvo in sync if a branch is renamed outside the app.\n# Set to 0 to disable.",
            )),
            value_fn: |c| FieldValue::U16(c.ui.branch_sync_interval),
        },
        ConfigEntry::Field {
            key: "base_branch_fetch_interval",
            comment: Some(CommentSource::Static(
                "# Interval in seconds for fetching the selected agent's base branch from origin.\n# This keeps the rebase banner aware of remote main/default-branch commits.\n# Set to 0 to disable remote fetch polling.",
            )),
            value_fn: |c| FieldValue::U16(c.ui.base_branch_fetch_interval),
        },
        ConfigEntry::Field {
            key: "show_diff_line_numbers",
            comment: Some(CommentSource::Static(
                "# Show old/new line numbers in the diff gutter.\n# Toggle at runtime from the command palette.",
            )),
            value_fn: |c| FieldValue::Bool(c.ui.show_diff_line_numbers),
        },
        ConfigEntry::Field {
            key: "diff_tab_width",
            comment: Some(CommentSource::Static(
                "# Number of spaces used to render tab characters in diffs.\n# Set to 0 to leave tabs as-is (they may render as zero-width).",
            )),
            value_fn: |c| FieldValue::U16(c.ui.diff_tab_width),
        },
        ConfigEntry::Field {
            key: "github_integration",
            comment: Some(CommentSource::Static(
                "# Enable GitHub PR tracking for agent sessions.\n# Requires the `gh` CLI installed and authenticated (`gh auth login`).\n# When enabled, a PR pill is shown in the agent pane for branches with\n# an open, merged, or closed pull request. Toggle at runtime from the\n# command palette.",
            )),
            value_fn: |c| FieldValue::Bool(c.ui.github_integration),
        },
        ConfigEntry::Field {
            key: "auto_reopen_agents",
            comment: Some(CommentSource::Static(
                "# Reopen agent PTYs that were still running when yvo last exited.\n# Disabled by default. Toggle project-level and agent-level opt-outs from the command palette.",
            )),
            value_fn: |c| FieldValue::Bool(c.ui.auto_reopen_agents),
        },
        ConfigEntry::Field {
            key: "deleted_agent_retention_days",
            comment: Some(CommentSource::Static(
                "# Number of days deleted agents remain recoverable. Their startup-command logs are removed with the archive.\n# Set to 0 to discard deleted agents the next time you open recover-deleted-agent.",
            )),
            value_fn: |c| FieldValue::U16(c.ui.deleted_agent_retention_days),
        },
        ConfigEntry::Field {
            key: "pr_banner_position",
            comment: Some(CommentSource::Static(
                "# Position of the PR banner in the agent pane: \"top\" or \"bottom\".\n# Toggle at runtime from the command palette.",
            )),
            value_fn: |c| FieldValue::Str(c.ui.pr_banner_position.clone()),
        },
        ConfigEntry::Field {
            key: "github_poll_interval_seconds",
            comment: Some(CommentSource::Static(
                "# Seconds between background PR refreshes for running agents.\n# Minimum 15. Lower values use more GitHub API calls.",
            )),
            value_fn: |c| FieldValue::U16(c.ui.github_poll_interval_seconds),
        },
        ConfigEntry::Field {
            key: "pr_section",
            comment: Some(CommentSource::Static(
                "# Show a focusable Pull Requests section above Changes in the right pane.\n# The section only appears when the selected agent has associated PRs.",
            )),
            value_fn: |c| FieldValue::Bool(c.ui.pr_section),
        },
        ConfigEntry::Field {
            key: "pr_section_max_rows",
            comment: Some(CommentSource::Static(
                "# Maximum PR rows shown in the right-pane section before it scrolls.\n# Borders add two more rows. Values below 1 are treated as 1.",
            )),
            value_fn: |c| FieldValue::U16(c.ui.pr_section_max_rows),
        },
        ConfigEntry::Field {
            key: "pr_section_show_related",
            comment: Some(CommentSource::Static(
                "# Include PRs from other agents in the same Orchestrated work group\n# in the right-pane Pull Requests section.",
            )),
            value_fn: |c| FieldValue::Bool(c.ui.pr_section_show_related),
        },
        ConfigEntry::Field {
            key: "macro_focus_on_launch",
            comment: Some(CommentSource::Static(
                "# When true, jump to the agent or terminal pane after a macro runs in it.\n\
                 # When false, macros run in the background and yvo shows a session badge\n\
                 # plus a status hint with the key to view the target pane.",
            )),
            value_fn: |c| FieldValue::Bool(c.ui.macro_focus_on_launch),
        },
        ConfigEntry::Field {
            key: "theme",
            comment: Some(CommentSource::Static(
                "# Visual theme for the yvo interface.\n# Built-in options include \"yvo_dark\" (the default), plus any theme\n# bundled with the opaline engine, for example: \"catppuccin_mocha\",\n# \"catppuccin_frappe\", \"nord\", \"dracula\", \"gruvbox_dark\",\n# \"tokyo_night\", \"solarized_dark\", \"one_dark\", \"rose_pine\", and others.\n# To use a custom theme, drop a TOML file into <config_dir>/themes/<name>.toml\n# (with the same token format as opaline themes) and reference it here\n# by file stem. Unknown names fall back to yvo_dark with a warning.\n# Use the `change-theme` command in the palette (Ctrl-p) for an interactive picker.",
            )),
            value_fn: |c| FieldValue::Str(c.ui.theme.clone()),
        },
        ConfigEntry::Blank,
        ConfigEntry::Section("editor"),
        ConfigEntry::Field {
            key: "default",
            comment: Some(CommentSource::Static(
                "# Preferred editor when opening a selected agent worktree.\n# Supported values are matched against popular editor CLIs on PATH\n# (for example: cursor, vscode/code, zed, antigravity).",
            )),
            value_fn: |c| FieldValue::Str(c.editor.default.clone()),
        },
        ConfigEntry::Blank,
        ConfigEntry::Keys,
        ConfigEntry::Blank,
        ConfigEntry::Macros,
    ]
}

fn render_config(config: &Config, bindings: &crate::keybindings::RuntimeBindings) -> String {
    let generate_commit_key = bindings.label_for(crate::keybindings::Action::GenerateCommitMessage);
    let mut out = String::new();
    for entry in config_schema(&generate_commit_key) {
        match entry {
            ConfigEntry::Comment(text) => {
                out.push_str(text);
                out.push('\n');
            }
            ConfigEntry::Blank => out.push('\n'),
            ConfigEntry::Section(name) => {
                let _ = writeln!(out, "[{name}]");
            }
            ConfigEntry::Field {
                key,
                comment,
                value_fn,
            } => {
                if let Some(c) = comment {
                    match c {
                        CommentSource::Static(s) => out.push_str(s),
                        CommentSource::Dynamic(s) => out.push_str(&s),
                    }
                    out.push('\n');
                }
                match value_fn(config) {
                    FieldValue::Str(s) => {
                        let _ = writeln!(out, "{key} = \"{}\"", escape_toml_string(&s));
                    }
                    FieldValue::OptStr(Some(s)) => {
                        let _ = writeln!(out, "{key} = \"{}\"", escape_toml_string(&s));
                    }
                    FieldValue::OptStr(None) => {
                        let _ = writeln!(out, "{key} = \"\"");
                    }
                    FieldValue::U16(n) => {
                        let _ = writeln!(out, "{key} = {n}");
                    }
                    FieldValue::Usize(n) => {
                        let _ = writeln!(out, "{key} = {n}");
                    }
                    FieldValue::Bool(b) => {
                        let _ = writeln!(out, "{key} = {b}");
                    }
                    FieldValue::MultilineStr(Some(s)) => {
                        let escaped = escape_toml_multiline(&s);
                        let _ = writeln!(out, "{key} = \"\"\"\n{escaped}\"\"\"");
                    }
                    FieldValue::MultilineStr(None) => {
                        let _ = writeln!(out, "{key} = \"\"");
                    }
                }
            }
            ConfigEntry::Providers => render_provider_configs(&mut out, &config.providers),
            ConfigEntry::Env => render_env_config(&mut out, &config.env),
            ConfigEntry::Projects => render_project_configs(&mut out, &config.projects),
            ConfigEntry::Terminal => render_terminal_config(&mut out, &config.terminal),
            ConfigEntry::StartupCommandTerminal => {
                render_startup_command_terminal_config(&mut out, &config.startup_command_terminal);
            }
            ConfigEntry::Keys => render_keys_config(&mut out, &config.keys, bindings),
            ConfigEntry::Macros => render_macros_config(&mut out, &config.macros, bindings),
        }
    }
    out
}

pub fn render_default_config() -> String {
    let bindings = crate::keybindings::RuntimeBindings::from_keys_config(&KeysConfig::default());
    render_config(&Config::default(), &bindings)
}

/// Render a config through the canonical renderer (public for CLI diff).
pub fn render_config_with(
    config: &Config,
    bindings: &crate::keybindings::RuntimeBindings,
) -> String {
    render_config(config, bindings)
}

/// Persist the in-memory `Config` to disk using surgical edits via `toml_edit`.
///
/// If the config file already exists, it is parsed as a TOML document and only
/// the keys that differ from the on-disk version are updated.  User comments,
/// formatting, and unknown keys are preserved.  If the file does not yet exist,
/// a fresh canonical config is rendered instead.
pub fn save_config(
    config_path: &Path,
    config: &Config,
    _bindings: &crate::keybindings::RuntimeBindings,
) -> Result<()> {
    let raw = match fs::read_to_string(config_path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // No existing file — write the full canonical config.
            let bindings = crate::keybindings::RuntimeBindings::from_keys_config(&config.keys);
            let body = render_config(config, &bindings);
            fs::write(config_path, body)
                .with_context(|| format!("failed to write {}", config_path.display()))?;
            return Ok(());
        }
        Err(e) => {
            return Err(e).with_context(|| format!("failed to read {}", config_path.display()));
        }
    };

    let mut doc: DocumentMut = raw
        .parse()
        .with_context(|| format!("failed to parse {}", config_path.display()))?;

    // --- [defaults] ---
    patch_table_str(&mut doc, "defaults", "provider", &config.defaults.provider);
    patch_table_opt_str(
        &mut doc,
        "defaults",
        "start_directory",
        config.defaults.start_directory.as_deref(),
    );
    patch_table_opt_multiline(
        &mut doc,
        "defaults",
        "commit_prompt",
        config.defaults.commit_prompt.as_deref(),
    );
    patch_table_bool(
        &mut doc,
        "defaults",
        "enable_randomized_pet_name_by_default",
        config.defaults.enable_randomized_pet_name_by_default,
    );
    patch_table_bool(
        &mut doc,
        "defaults",
        "pull_before_creating_agent_by_default",
        config.defaults.pull_before_creating_agent_by_default,
    );
    remove_table_key(&mut doc, "defaults", "prompt_for_name");

    // --- [agent_control] ---
    patch_table_bool(
        &mut doc,
        "agent_control",
        "enabled",
        config.agent_control.enabled,
    );
    patch_table_bool(
        &mut doc,
        "agent_control",
        "allow_unregistered_repos",
        config.agent_control.allow_unregistered_repos,
    );

    // --- [orchestration] ---
    patch_table_bool(
        &mut doc,
        "orchestration",
        "enabled",
        config.orchestration.enabled,
    );
    patch_table_bool(
        &mut doc,
        "orchestration",
        "allow_same_repo",
        config.orchestration.allow_same_repo,
    );
    patch_table_bool(
        &mut doc,
        "orchestration",
        "allow_nested",
        config.orchestration.allow_nested,
    );
    patch_table_usize(
        &mut doc,
        "orchestration",
        "max_depth",
        config.orchestration.max_depth,
    );
    patch_table_usize(
        &mut doc,
        "orchestration",
        "max_children_per_agent",
        config.orchestration.max_children_per_agent,
    );
    patch_table_usize(
        &mut doc,
        "orchestration",
        "max_active_descendants_per_mission",
        config.orchestration.max_active_descendants_per_mission,
    );
    patch_table_usize(
        &mut doc,
        "orchestration",
        "max_total_descendants_per_mission",
        config.orchestration.max_total_descendants_per_mission,
    );
    patch_table_str(
        &mut doc,
        "orchestration",
        "same_repo_default_base",
        &config.orchestration.same_repo_default_base,
    );
    patch_table_str(
        &mut doc,
        "orchestration",
        "cross_repo_default_base",
        &config.orchestration.cross_repo_default_base,
    );
    patch_table_str(
        &mut doc,
        "orchestration",
        "delegated_agent_mode",
        &config.orchestration.delegated_agent_mode,
    );
    patch_table_str(
        &mut doc,
        "orchestration",
        "orchestrator_mode",
        &config.orchestration.orchestrator_mode,
    );
    patch_table_bool(
        &mut doc,
        "orchestration",
        "allow_parent_snapshot",
        config.orchestration.allow_parent_snapshot,
    );
    patch_table_bool(
        &mut doc,
        "orchestration",
        "allow_agent_integration",
        config.orchestration.allow_agent_integration,
    );
    patch_table_usize(
        &mut doc,
        "orchestration",
        "wait_default_timeout_secs",
        config.orchestration.wait_default_timeout_secs,
    );
    patch_table_usize(
        &mut doc,
        "orchestration",
        "brief_max_bytes",
        config.orchestration.brief_max_bytes,
    );
    patch_table_usize(
        &mut doc,
        "orchestration",
        "result_max_bytes",
        config.orchestration.result_max_bytes,
    );

    // --- [env] ---
    patch_env_table(&mut doc, "env", &config.env);

    // --- [logging] ---
    patch_table_str(&mut doc, "logging", "level", &config.logging.level);
    patch_table_str(&mut doc, "logging", "path", &config.logging.path);

    // --- [ui] ---
    patch_table_u16(&mut doc, "ui", "left_width_pct", config.ui.left_width_pct);
    patch_table_u16(&mut doc, "ui", "right_width_pct", config.ui.right_width_pct);
    patch_table_bool(
        &mut doc,
        "ui",
        "hide_starting_right_pane",
        config.ui.hide_starting_right_pane,
    );
    patch_table_u16(
        &mut doc,
        "ui",
        "terminal_pane_height_pct",
        config.ui.terminal_pane_height_pct,
    );
    patch_table_u16(
        &mut doc,
        "ui",
        "empty_project_separator_min_projects",
        config.ui.empty_project_separator_min_projects,
    );
    patch_table_u16(
        &mut doc,
        "ui",
        "staged_pane_height_pct",
        config.ui.staged_pane_height_pct,
    );
    patch_table_u16(
        &mut doc,
        "ui",
        "commit_pane_height_pct",
        config.ui.commit_pane_height_pct,
    );
    patch_table_usize(
        &mut doc,
        "ui",
        "agent_scrollback_lines",
        config.ui.agent_scrollback_lines,
    );
    patch_table_u16(
        &mut doc,
        "ui",
        "branch_sync_interval",
        config.ui.branch_sync_interval,
    );
    patch_table_u16(
        &mut doc,
        "ui",
        "base_branch_fetch_interval",
        config.ui.base_branch_fetch_interval,
    );
    patch_table_bool(
        &mut doc,
        "ui",
        "show_diff_line_numbers",
        config.ui.show_diff_line_numbers,
    );
    patch_table_u16(&mut doc, "ui", "diff_tab_width", config.ui.diff_tab_width);
    patch_table_bool(
        &mut doc,
        "ui",
        "github_integration",
        config.ui.github_integration,
    );
    patch_table_bool(
        &mut doc,
        "ui",
        "auto_reopen_agents",
        config.ui.auto_reopen_agents,
    );
    patch_table_u16(
        &mut doc,
        "ui",
        "deleted_agent_retention_days",
        config.ui.deleted_agent_retention_days,
    );
    patch_table_str(
        &mut doc,
        "ui",
        "pr_banner_position",
        &config.ui.pr_banner_position,
    );
    patch_table_u16(
        &mut doc,
        "ui",
        "github_poll_interval_seconds",
        config.ui.github_poll_interval_seconds,
    );
    patch_table_bool(&mut doc, "ui", "pr_section", config.ui.pr_section);
    patch_table_u16(
        &mut doc,
        "ui",
        "pr_section_max_rows",
        config.ui.pr_section_max_rows,
    );
    patch_table_bool(
        &mut doc,
        "ui",
        "pr_section_show_related",
        config.ui.pr_section_show_related,
    );
    patch_table_bool(
        &mut doc,
        "ui",
        "macro_focus_on_launch",
        config.ui.macro_focus_on_launch,
    );
    patch_table_str(&mut doc, "ui", "theme", &config.ui.theme);

    // --- [editor] ---
    patch_table_str(&mut doc, "editor", "default", &config.editor.default);

    // --- [terminal] ---
    patch_table_str(&mut doc, "terminal", "command", &config.terminal.command);
    patch_table_string_array(&mut doc, "terminal", "args", &config.terminal.args);

    // --- [startup_command_terminal] ---
    patch_table_str(
        &mut doc,
        "startup_command_terminal",
        "command",
        &config.startup_command_terminal.command,
    );
    patch_table_string_array(
        &mut doc,
        "startup_command_terminal",
        "args",
        &config.startup_command_terminal.args,
    );

    // --- [keys] ---
    patch_table_bool(
        &mut doc,
        "keys",
        "show_terminal_keys",
        config.keys.show_terminal_keys,
    );
    {
        let keys_table = doc
            .entry("keys")
            .or_insert_with(|| Item::Table(Table::new()))
            .as_table_mut()
            .unwrap();
        for (action, key_strs) in &config.keys.bindings {
            let mut arr = Array::new();
            for s in key_strs {
                arr.push(s.as_str());
            }
            keys_table[action] = toml_edit::value(arr);
        }
    }

    // --- [providers.*] ---
    patch_providers(&mut doc, &config.providers);

    // --- [[projects]] ---
    patch_projects(&mut doc, &config.projects);

    // --- [macros] ---
    patch_macros(&mut doc, &config.macros);

    fs::write(config_path, doc.to_string())
        .with_context(|| format!("failed to write {}", config_path.display()))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// toml_edit patch helpers
// ---------------------------------------------------------------------------

fn ensure_table<'a>(doc: &'a mut DocumentMut, section: &str) -> &'a mut Table {
    doc.entry(section)
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_mut()
        .unwrap()
}

fn patch_table_str(doc: &mut DocumentMut, section: &str, key: &str, value: &str) {
    let table = ensure_table(doc, section);
    table[key] = toml_edit::value(value);
}

fn patch_table_opt_str(doc: &mut DocumentMut, section: &str, key: &str, value: Option<&str>) {
    let table = ensure_table(doc, section);
    table[key] = toml_edit::value(value.unwrap_or(""));
}

fn patch_table_opt_multiline(doc: &mut DocumentMut, section: &str, key: &str, value: Option<&str>) {
    let table = ensure_table(doc, section);
    match value {
        Some(s) => {
            // Build a tiny TOML document with a triple-quoted string and extract
            // the parsed value so the repr uses the multiline form.
            let escaped = escape_toml_multiline(s);
            let snippet = format!("v = \"\"\"\n{escaped}\"\"\"");
            if let Ok(mini) = snippet.parse::<DocumentMut>()
                && let Some(item) = mini.get("v")
            {
                table[key] = item.clone();
                return;
            }
            // Fallback: regular string (newlines escaped as \n).
            table[key] = toml_edit::value(s);
        }
        None => {
            table[key] = toml_edit::value("");
        }
    }
}

fn patch_table_u16(doc: &mut DocumentMut, section: &str, key: &str, value: u16) {
    let table = ensure_table(doc, section);
    table[key] = toml_edit::value(i64::from(value));
}

fn patch_table_usize(doc: &mut DocumentMut, section: &str, key: &str, value: usize) {
    let table = ensure_table(doc, section);
    table[key] = toml_edit::value(value as i64);
}

fn patch_table_bool(doc: &mut DocumentMut, section: &str, key: &str, value: bool) {
    let table = ensure_table(doc, section);
    table[key] = toml_edit::value(value);
}

fn remove_table_key(doc: &mut DocumentMut, section: &str, key: &str) {
    let _ = remove_table_key_item(doc, section, key);
}

fn remove_table_key_item(doc: &mut DocumentMut, section: &str, key: &str) -> Option<Item> {
    doc.get_mut(section)
        .and_then(Item::as_table_mut)
        .and_then(|table| table.remove(key))
}

fn patch_table_string_array(doc: &mut DocumentMut, section: &str, key: &str, values: &[String]) {
    let table = ensure_table(doc, section);
    let mut arr = Array::new();
    for v in values {
        arr.push(v.as_str());
    }
    table[key] = toml_edit::value(arr);
}

fn patch_providers(doc: &mut DocumentMut, providers: &ProvidersConfig) {
    let providers_table = doc
        .entry("providers")
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_mut()
        .unwrap();

    for (name, config) in &providers.commands {
        let tbl = providers_table
            .entry(name)
            .or_insert_with(|| Item::Table(Table::new()))
            .as_table_mut()
            .unwrap();

        tbl["command"] = toml_edit::value(&config.command);

        let mut args = Array::new();
        for a in &config.args {
            args.push(a.as_str());
        }
        tbl["args"] = toml_edit::value(args);

        let mut resume = Array::new();
        for a in config.resume_args.as_deref().unwrap_or(&[]) {
            resume.push(a.as_str());
        }
        tbl["resume_args"] = toml_edit::value(resume);
        let mut fork = Array::new();
        for a in config.fork_args.as_deref().unwrap_or(&[]) {
            fork.push(a.as_str());
        }
        tbl["fork_args"] = toml_edit::value(fork);
        if let Some(timeout_ms) = config.resume_wait_timeout_ms {
            tbl["resume_wait_timeout_ms"] = toml_edit::value(timeout_ms as i64);
        }

        if let Some(initial_prompt_args) = &config.initial_prompt_args {
            let mut initial = Array::new();
            for a in initial_prompt_args {
                initial.push(a.as_str());
            }
            tbl["initial_prompt_args"] = toml_edit::value(initial);
        } else {
            tbl.remove("initial_prompt_args");
        }

        let mut oneshot = Array::new();
        for a in &config.oneshot_args {
            oneshot.push(a.as_str());
        }
        tbl["oneshot_args"] = toml_edit::value(oneshot);

        let output = match config.oneshot_output {
            OneshotOutput::Stdout => "stdout",
            OneshotOutput::Tempfile => "tempfile",
        };
        tbl["oneshot_output"] = toml_edit::value(output);

        if let Some(hint) = &config.install_hint {
            tbl["install_hint"] = toml_edit::value(hint.as_str());
        }

        tbl["forward_scroll"] = toml_edit::value(config.forward_scroll);
        patch_launch_modes(tbl, &config.launch_modes);
        patch_session_discovery(tbl, config.session_discovery.as_ref());
    }
}

fn patch_launch_modes(tbl: &mut Table, modes: &BTreeMap<String, Vec<String>>) {
    if modes.is_empty() {
        tbl.remove("launch_modes");
        return;
    }
    // Convert an inline table to a standard table once, then mutate it in
    // place so the documentation comment above the table and user comments
    // inside it survive subsequent saves.
    if !tbl.get("launch_modes").is_some_and(|item| item.is_table()) {
        tbl.remove("launch_modes");
    }
    let table = tbl
        .entry("launch_modes")
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_mut()
        .expect("launch_modes must be a table");
    let stale: Vec<String> = table
        .iter()
        .map(|(mode, _)| mode.to_string())
        .filter(|mode| !modes.contains_key(mode))
        .collect();
    for mode in stale {
        table.remove(&mode);
    }
    for (mode, args) in modes {
        if let Some(value) = table.get_mut(mode).and_then(Item::as_value_mut)
            && let Some(existing) = value.as_array_mut()
        {
            existing.clear();
            for arg in args {
                existing.push(arg.as_str());
            }
            continue;
        }
        let mut array = Array::new();
        for arg in args {
            array.push(arg.as_str());
        }
        table[mode] = toml_edit::value(array);
    }
}

fn patch_session_discovery(tbl: &mut Table, discovery: Option<&SessionDiscoveryConfig>) {
    let Some(discovery) = discovery else {
        tbl.remove("session_discovery");
        return;
    };

    // Replacing an inline table with a standard table also needs a fresh key,
    // otherwise toml_edit keeps the inline value's key decoration.
    if !tbl
        .get("session_discovery")
        .is_some_and(|item| item.is_table())
    {
        tbl.remove("session_discovery");
    }
    let discovery_table = tbl
        .entry("session_discovery")
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_mut()
        .expect("session_discovery must be a table");

    let keep: &[&str] = match discovery {
        SessionDiscoveryConfig::Sqlite(_) => &[
            "strategy",
            "databases",
            "tables",
            "id_column",
            "directory_column",
            "updated_column",
        ],
        SessionDiscoveryConfig::Json(_) => &["strategy", "roots", "id_field", "directory_fields"],
        SessionDiscoveryConfig::Disabled => &["strategy"],
    };
    for key in [
        "strategy",
        "databases",
        "tables",
        "id_column",
        "directory_column",
        "updated_column",
        "roots",
        "id_field",
        "directory_fields",
    ] {
        if !keep.contains(&key) {
            discovery_table.remove(key);
        }
    }

    match discovery {
        SessionDiscoveryConfig::Sqlite(config) => {
            discovery_table["strategy"] = toml_edit::value("sqlite");
            discovery_table["databases"] = toml_edit::value(array_of(&config.databases));
            discovery_table["tables"] = toml_edit::value(array_of(&config.tables));
            discovery_table["id_column"] = toml_edit::value(config.id_column.as_str());
            discovery_table["directory_column"] =
                toml_edit::value(config.directory_column.as_str());
            discovery_table["updated_column"] = toml_edit::value(config.updated_column.as_str());
        }
        SessionDiscoveryConfig::Json(config) => {
            discovery_table["strategy"] = toml_edit::value("json");
            discovery_table["roots"] = toml_edit::value(array_of(&config.roots));
            discovery_table["id_field"] = toml_edit::value(config.id_field.as_str());
            discovery_table["directory_fields"] =
                toml_edit::value(array_of(&config.directory_fields));
        }
        SessionDiscoveryConfig::Disabled => {
            discovery_table["strategy"] = toml_edit::value("none");
        }
    }
}

fn array_of(values: &[String]) -> Array {
    let mut array = Array::new();
    for value in values {
        array.push(value.as_str());
    }
    array
}

fn patch_macros(doc: &mut DocumentMut, macros: &MacrosConfig) {
    let table = ensure_table(doc, "macros");

    // Remove entries that no longer exist in config.
    let existing_keys: Vec<String> = table
        .iter()
        .filter(|(_, v)| v.is_inline_table())
        .map(|(k, _)| k.to_string())
        .collect();
    for key in &existing_keys {
        if !macros.entries.contains_key(key) {
            table.remove(key);
        }
    }

    // Add or update entries.
    for (name, entry) in &macros.entries {
        let mut inline = InlineTable::new();
        inline.insert("text", Value::String(Formatted::new(entry.text.clone())));
        if !entry.description.is_empty() {
            inline.insert(
                "description",
                Value::String(Formatted::new(entry.description.clone())),
            );
        }
        let surface_str = match entry.surface {
            MacroSurface::Agent => "agent",
            MacroSurface::Terminal => "terminal",
            MacroSurface::Both => "both",
            MacroSurface::Starting => "starting",
        };
        inline.insert(
            "surface",
            Value::String(Formatted::new(surface_str.to_string())),
        );
        if entry.submit {
            inline.insert("submit", Value::Boolean(Formatted::new(true)));
        }
        if let Some(focus_on_launch) = entry.focus_on_launch {
            inline.insert(
                "focus_on_launch",
                Value::Boolean(Formatted::new(focus_on_launch)),
            );
        }
        if entry.ask_name {
            inline.insert("ask_name", Value::Boolean(Formatted::new(true)));
        }
        table[name] = toml_edit::value(Value::InlineTable(inline));
    }
}

fn patch_projects(doc: &mut DocumentMut, projects: &[ProjectConfig]) {
    let _ = doc.remove("projects");
    if projects.is_empty() {
        return;
    }

    let mut array = toml_edit::ArrayOfTables::new();
    for project in projects {
        let mut table = Table::new();
        table["id"] = toml_edit::value(project.id.as_str());
        table["path"] = toml_edit::value(project.path.as_str());
        if let Some(name) = project.name.as_deref() {
            table["name"] = toml_edit::value(name);
        }
        if let Some(provider) = project.default_provider.as_deref() {
            table["default_provider"] = toml_edit::value(provider);
        }
        if let Some(auto_reopen_agents) = project.auto_reopen_agents {
            table["auto_reopen_agents"] = toml_edit::value(auto_reopen_agents);
        }
        if let Some(command) = project.startup_command.as_deref() {
            table["startup_command"] = toml_edit::value(command);
        }
        if !project.env.is_empty() {
            let mut inline = InlineTable::new();
            for (name, value) in &project.env {
                inline.insert(name, Value::String(Formatted::new(value.clone())));
            }
            table["env"] = toml_edit::value(Value::InlineTable(inline));
        }
        array.push(table);
    }
    doc["projects"] = Item::ArrayOfTables(array);
}

fn patch_env_table(doc: &mut DocumentMut, section: &str, env: &BTreeMap<String, String>) {
    let table = ensure_table(doc, section);
    let existing = table
        .iter()
        .map(|(key, _)| key.to_string())
        .collect::<Vec<_>>();
    for key in existing {
        table.remove(&key);
    }
    for (name, value) in env {
        table[name] = toml_edit::value(value.as_str());
    }
}

fn render_keys_config(
    out: &mut String,
    keys: &KeysConfig,
    bindings: &crate::keybindings::RuntimeBindings,
) {
    out.push_str("[keys]\n");
    out.push_str("# Keybindings configuration. Each action maps to one or more key combos.\n");
    out.push_str(
        "# Key format: single chars (\"j\"), special names (\"up\", \"enter\", \"space\",\n",
    );
    out.push_str(
        "# \"tab\", \"shift-tab\", \"pageup\", \"esc\"), or modifier combos (\"Ctrl-d\").\n",
    );
    out.push_str("#\n");
    out.push_str("# Some keys shown in hints are terminal conventions (e.g. Ctrl-j for newline)\n");
    out.push_str("# that yvo documents but does not control. Set this to false to hide them.\n");
    let _ = writeln!(out, "show_terminal_keys = {}", keys.show_terminal_keys);
    out.push('\n');

    let mut last_section: Option<&str> = None;
    for def in keybindings::BINDING_DEFS {
        if def.default_keys.is_empty() {
            continue;
        }
        let config_name = def.action.config_name();

        // Section header based on help section.
        let section = def.action.help_section().unwrap_or("Other");
        if last_section != Some(section) {
            if last_section.is_some() {
                out.push('\n');
            }
            let _ = writeln!(out, "# -- {section} --");
            last_section = Some(section);
        }

        // Description comment — dynamic override for actions that reference other keys.
        let desc = if def.action == keybindings::Action::ToggleResizeMode {
            format!(
                "Enter resize mode ({} to resize side panes).",
                bindings.combined_label(
                    keybindings::Action::ResizeGrow,
                    keybindings::Action::ResizeShrink,
                ),
            )
        } else {
            def.action.config_description().to_string()
        };
        let _ = writeln!(out, "# {desc}");

        // Value from config (or defaults if missing).
        let key_strs = keys.bindings.get(config_name).cloned().unwrap_or_else(|| {
            def.default_keys
                .iter()
                .map(|k| keybindings::format_key_for_config(*k))
                .collect()
        });
        let _ = writeln!(out, "{config_name} = {}", render_string_list(&key_strs));
    }
    out.push('\n');
}

fn render_macros_config(
    out: &mut String,
    macros: &MacrosConfig,
    bindings: &crate::keybindings::RuntimeBindings,
) {
    let macro_key = bindings.label_for(crate::keybindings::Action::OpenMacroBar);
    out.push_str("[macros]\n");
    let _ = writeln!(
        out,
        "# Text macros: press {macro_key} to open the macro bar and select one to send.\n\
         # Each macro runs in the agent, the companion terminal, or a new Starting\n\
         # Point agent, and yvo creates the target first when it is not already\n\
         # running. Each entry is a name mapped to its text, an optional\n\
         # description, and a routing target.\n\
         # description = \"...\"  — optional one-line summary shown in the macro bar and\n\
         #                        editor so you can see what a macro does at a glance.\n\
         # surface = \"agent\"    — always send to the agent, launching it if needed.\n\
         # surface = \"terminal\" — always send to a companion terminal, opening one if needed.\n\
         # surface = \"both\"     — send to whichever pane is active when the macro runs.\n\
         # surface = \"starting\" — create a new Starting Point agent named after the\n\
         #                        macro and send the text to it.\n\
         # submit = true        — press Enter after sending so the text runs immediately.\n\
         #                        Omit or set false to leave the text unsubmitted.\n\
         # focus_on_launch = true — override [ui] macro_focus_on_launch for this\n\
         #                        macro. Omit to use the global setting.\n\
         # ask_name = true      — for surface = \"starting\", ask for the new agent's\n\
         #                        name before creating it instead of naming it after\n\
         #                        the macro.\n\
         # Newlines in text values are translated to Alt+Enter (ESC + CR) so\n\
         # multi-line macros are entered as a single prompt.",
    );
    if macros.entries.is_empty() {
        out.push_str(
            "# \"Review\" = { text = \"review this code for bugs\", description = \"Review the current diff\", surface = \"agent\", submit = true }\n\
             # \"Build\" = { text = \"cargo build --release\", description = \"Compile a release binary\", surface = \"terminal\" }\n\
             # \"Plan\" = { text = \"run the planning skill\", description = \"Start a Starting Point mission\", surface = \"starting\", submit = true }\n",
        );
    } else {
        out.push('\n');
        for (name, entry) in &macros.entries {
            let text = escape_toml_string(&entry.text);
            let description = if entry.description.is_empty() {
                String::new()
            } else {
                format!(
                    ", description = \"{}\"",
                    escape_toml_string(&entry.description)
                )
            };
            let surface = match entry.surface {
                MacroSurface::Agent => "agent",
                MacroSurface::Terminal => "terminal",
                MacroSurface::Both => "both",
                MacroSurface::Starting => "starting",
            };
            let submit = if entry.submit { ", submit = true" } else { "" };
            let focus_on_launch = match entry.focus_on_launch {
                Some(true) => ", focus_on_launch = true",
                Some(false) => ", focus_on_launch = false",
                None => "",
            };
            let ask_name = if entry.ask_name {
                ", ask_name = true"
            } else {
                ""
            };
            let _ = writeln!(
                out,
                "\"{}\" = {{ text = \"{}\"{}, surface = \"{}\"{}{}{} }}",
                escape_toml_string(name),
                text,
                description,
                surface,
                submit,
                focus_on_launch,
                ask_name
            );
        }
    }
}

/// Escape triple-quotes in a TOML multiline basic string.
/// Per the TOML spec, `"""` inside `"""..."""` can be included by escaping
/// at least one quote: `""\"`.
fn escape_toml_multiline(value: &str) -> String {
    value.replace("\"\"\"", "\"\"\\\"")
}

fn escape_toml_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                out.push_str(&format!("\\u{:04X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

fn render_string_list(values: &[String]) -> String {
    let rendered = values
        .iter()
        .map(|value| format!("\"{}\"", escape_toml_string(value)))
        .collect::<Vec<_>>()
        .join(", ");
    format!("[{rendered}]")
}

fn default_terminal_command() -> String {
    env::var("SHELL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "/bin/sh".to_string())
}

fn default_terminal_args() -> Vec<String> {
    // Launch as a login shell so the user's profile, aliases, and prompt
    // are loaded. The -l flag is supported by bash, zsh, fish, dash, and
    // all POSIX shells.
    vec!["-l".to_string()]
}

/// Whether a launch mode name is syntactically valid. `none` is reserved for
/// "use plain provider args".
pub fn is_valid_launch_mode_name(mode: &str) -> bool {
    let mode = mode.trim();
    mode.eq_ignore_ascii_case("none")
        || (!mode.is_empty()
            && mode
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_'))
}

fn provider_launch_modes(entries: &[(&str, &[&str])]) -> BTreeMap<String, Vec<String>> {
    entries
        .iter()
        .map(|(name, args)| {
            (
                (*name).to_string(),
                args.iter().map(|arg| (*arg).to_string()).collect(),
            )
        })
        .collect()
}

fn default_provider_commands() -> [(&'static str, ProviderCommandConfig); 4] {
    [
        (
            "claude",
            ProviderCommandConfig {
                command: "claude".to_string(),
                args: Vec::new(),
                launch_modes: provider_launch_modes(&[
                    ("build", &[]),
                    ("plan", &["--permission-mode", "plan"]),
                ]),
                resume_args: Some(vec!["--continue".to_string()]),
                fork_args: None,
                resume_wait_timeout_ms: None,
                initial_prompt_args: Some(vec!["{prompt}".to_string()]),
                oneshot_args: vec![
                    "--bare".to_string(),
                    "-p".to_string(),
                    "{prompt}".to_string(),
                    "--tools".to_string(),
                    String::new(),
                    "--max-turns".to_string(),
                    "1".to_string(),
                ],
                oneshot_output: OneshotOutput::Stdout,
                install_hint: Some("curl -fsSL https://claude.ai/install.sh | bash".to_string()),
                forward_scroll: false,
                session_discovery: None,
            },
        ),
        (
            "codex",
            ProviderCommandConfig {
                command: "codex".to_string(),
                args: Vec::new(),
                launch_modes: provider_launch_modes(&[
                    (
                        "build",
                        &[
                            "--sandbox",
                            "workspace-write",
                            "--ask-for-approval",
                            "never",
                        ],
                    ),
                    ("plan", &["--sandbox", "read-only"]),
                ]),
                resume_args: Some(vec!["resume".to_string(), "--last".to_string()]),
                fork_args: None,
                resume_wait_timeout_ms: None,
                initial_prompt_args: Some(vec!["{prompt}".to_string()]),
                oneshot_args: vec![
                    "exec".to_string(),
                    "--ephemeral".to_string(),
                    "--full-auto".to_string(),
                    "--color".to_string(),
                    "never".to_string(),
                    "-o".to_string(),
                    "{tempfile}".to_string(),
                    "{prompt}".to_string(),
                ],
                oneshot_output: OneshotOutput::Tempfile,
                install_hint: Some("brew install --cask codex".to_string()),
                forward_scroll: false,
                session_discovery: None,
            },
        ),
        ("opencode", stock_opencode()),
        (
            "copilot",
            ProviderCommandConfig {
                command: "copilot".to_string(),
                args: Vec::new(),
                launch_modes: provider_launch_modes(&[("build", &[]), ("plan", &[])]),
                // Copilot's --continue resumes the most recent session
                // globally, not scoped to the current working directory.
                // Unlike claude/codex, there is no flag to limit resume to the
                // CWD, so we disable it.
                resume_args: None,
                fork_args: None,
                resume_wait_timeout_ms: None,
                initial_prompt_args: Some(vec!["-i".to_string(), "{prompt}".to_string()]),
                oneshot_args: vec![
                    "-p".to_string(),
                    "{prompt}".to_string(),
                    "--allow-all-tools".to_string(),
                ],
                oneshot_output: OneshotOutput::Stdout,
                install_hint: Some("curl -fsSL https://gh.io/copilot-install | bash".to_string()),
                forward_scroll: false,
                session_discovery: None,
            },
        ),
    ]
}

fn stock_opencode() -> ProviderCommandConfig {
    ProviderCommandConfig {
        command: "opencode".to_string(),
        args: Vec::new(),
        // OpenCode v2's full-screen TUI has no `--agent` flag; it starts with
        // its default primary agent (`build`) and exits with "Unrecognized
        // flag" if `--agent` is passed. Keep `build` as an explicit no-op
        // profile so `--mode build` stays valid. `plan` is selected through
        // `default_agent` in opencode.json, not through yvo's launch args.
        launch_modes: provider_launch_modes(&[("build", &[])]),
        resume_args: Some(vec![
            "--session".to_string(),
            "{provider_session_id}".to_string(),
        ]),
        fork_args: Some(vec![
            "--session".to_string(),
            "{provider_session_id}".to_string(),
            "--fork".to_string(),
        ]),
        resume_wait_timeout_ms: None,
        // OpenCode 2 can create a `--prompt` session on the built-in `build`
        // agent before its configured agents finish loading, which ignores the
        // user's `default_agent` and custom agents. Launch it the same way a
        // plain `opencode` session starts and type the initial prompt after the
        // TUI is ready instead.
        initial_prompt_args: Some(Vec::new()),
        oneshot_args: vec!["run".to_string(), "{prompt}".to_string()],
        oneshot_output: OneshotOutput::Stdout,
        install_hint: Some("curl -fsSL https://opencode.ai/install | bash".to_string()),
        forward_scroll: true,
        session_discovery: Some(opencode_session_discovery()),
    }
}

fn opencode_session_discovery() -> SessionDiscoveryConfig {
    SessionDiscoveryConfig::Sqlite(SqliteSessionDiscoveryConfig {
        databases: vec![
            "$XDG_DATA_HOME/opencode/opencode.db".to_string(),
            "~/.local/share/opencode/opencode.db".to_string(),
            "~/.opencode/opencode.db".to_string(),
        ],
        // OpenCode v2 renamed the live table to session_v2. Older installs and
        // migrated databases may still have a legacy session table, so inspect
        // both and let the newest row win.
        tables: vec!["session_v2".to_string(), "session".to_string()],
        ..Default::default()
    })
}

fn render_provider_configs(out: &mut String, providers: &ProvidersConfig) {
    for (name, config) in &providers.commands {
        render_provider_config(out, name, config);
    }
}

fn render_project_configs(out: &mut String, projects: &[ProjectConfig]) {
    out.push_str(
        "# Projects are mirrored with yvo's runtime database.\n\
         # Paths may use $HOME, ${HOME}, or ~ for portability across machines.\n\
         # startup_command runs in each new agent worktree before the provider launches.\n\
         # env defines per-project variables passed to agent and companion terminal PTYs.\n\
         # Values may reference existing environment variables with $VAR or ${VAR}.\n",
    );
    if projects.is_empty() {
        out.push_str(
            "# [[projects]]\n\
             # id = \"00000000-0000-0000-0000-000000000000\"\n\
             # path = \"$HOME/projects/example\"\n\
             # name = \"example\"\n\
             # default_provider = \"codex\"\n\
             # auto_reopen_agents = true\n\
             # startup_command = \"npm install\"\n\
             # env = { EDITOR = \"true\", API_KEY = \"${FOOBAR_API_KEY}\" }\n\n",
        );
        return;
    }

    for project in projects {
        out.push_str("[[projects]]\n");
        out.push_str(&format!("id = \"{}\"\n", escape_toml_string(&project.id)));
        out.push_str(&format!(
            "path = \"{}\"\n",
            escape_toml_string(&project.path)
        ));
        if let Some(name) = &project.name {
            out.push_str(&format!("name = \"{}\"\n", escape_toml_string(name)));
        }
        if let Some(provider) = &project.default_provider {
            out.push_str(&format!(
                "default_provider = \"{}\"\n",
                escape_toml_string(provider)
            ));
        }
        if let Some(auto_reopen_agents) = project.auto_reopen_agents {
            out.push_str(&format!("auto_reopen_agents = {auto_reopen_agents}\n"));
        }
        if let Some(command) = &project.startup_command {
            out.push_str(&format!(
                "startup_command = \"{}\"\n",
                escape_toml_string(command)
            ));
        }
        if !project.env.is_empty() {
            out.push_str("env = { ");
            for (index, (key, value)) in project.env.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                out.push_str(&format!("{} = \"{}\"", key, escape_toml_string(value)));
            }
            out.push_str(" }\n");
        }
        out.push('\n');
    }
}

fn render_env_config(out: &mut String, env: &BTreeMap<String, String>) {
    out.push_str("[env]\n");
    out.push_str(
        "# Environment variables passed to every agent PTY, companion terminal,\n\
         # and startup command. Project-level env overrides keys defined here.\n\
         # Values may reference existing environment variables with $VAR or ${VAR}.\n",
    );
    if env.is_empty() {
        out.push_str(
            "# EDITOR = \"true\"\n\
             # API_KEY = \"${FOOBAR_API_KEY}\"\n\n",
        );
        return;
    }
    for (name, value) in env {
        out.push_str(&format!("{} = \"{}\"\n", name, escape_toml_string(value)));
    }
    out.push('\n');
}

fn render_terminal_config(out: &mut String, terminal: &TerminalConfig) {
    out.push_str("[terminal]\n");
    out.push_str(
        "# CLI command yvo should use for the companion terminal bound to an agent session.\n",
    );
    out.push_str(&format!(
        "command = \"{}\"\n",
        escape_toml_string(&terminal.command)
    ));
    out.push_str(
        "# Arguments for the companion terminal command. The default [\"-l\"] launches a login\n# shell so your profile, aliases, and prompt are loaded.\n",
    );
    out.push_str(&format!(
        "args = {}\n\n",
        render_string_list(&terminal.args)
    ));
}

fn render_startup_command_terminal_config(
    out: &mut String,
    terminal: &StartupCommandTerminalConfig,
) {
    out.push_str("[startup_command_terminal]\n");
    out.push_str(
        "# Shell used to run project startup commands before launching a new agent.\n\
         # \"$SHELL\" is expanded when the command runs and falls back to /bin/sh if unset.\n",
    );
    out.push_str(&format!(
        "command = \"{}\"\n",
        escape_toml_string(&terminal.command)
    ));
    out.push_str(
        "# Arguments passed before the configured project startup command.\n\
         # The default [\"-l\", \"-c\"] runs a login shell without interactive job-control warnings.\n",
    );
    out.push_str(&format!(
        "args = {}\n\n",
        render_string_list(&terminal.args)
    ));
}

fn render_provider_config(out: &mut String, name: &str, config: &ProviderCommandConfig) {
    out.push_str(&format!("[providers.{name}]\n"));
    out.push_str(&format!("# CLI command for {name} sessions.\n"));
    out.push_str(&format!(
        "command = \"{}\"\n",
        escape_toml_string(&config.command)
    ));
    out.push_str(
        "# Arguments passed to the provider command when launching an interactive PTY session.\n",
    );
    out.push_str(&format!("args = {}\n", render_string_list(&config.args)));
    out.push_str(
        "# Optional args yvo should use when reconnecting a detached session.\n\
         # Use {provider_session_id} for CLIs that need their own persisted session id.\n\
         # Leave this empty for CLIs that do not support scoped session resume.\n",
    );
    out.push_str(&format!(
        "resume_args = {}\n",
        render_string_list(config.resume_args.as_deref().unwrap_or(&[]))
    ));
    out.push_str(
        "# Optional args yvo should use to fork a source agent's provider context into a new worktree.\n\
         # Use {provider_session_id} for CLIs that need the source provider session id.\n\
         # Leave this empty to copy only the worktree when an agent is forked.\n",
    );
    out.push_str(&format!(
        "fork_args = {}\n",
        render_string_list(config.fork_args.as_deref().unwrap_or(&[]))
    ));
    out.push_str(
        "# Optional timeout for resumed sessions that produce no visible output.\n\
         # If resume hangs before rendering anything, yvo kills it and retries fresh after this many milliseconds.\n\
         # Set to 0 to disable the timeout.\n",
    );
    out.push_str(&format!(
        "resume_wait_timeout_ms = {}\n",
        config.resume_wait_timeout_ms.unwrap_or(0)
    ));
    if let Some(initial_prompt_args) = &config.initial_prompt_args {
        out.push_str(
            "# Optional args for launching a fresh interactive session with an initial prompt.\n\
             # At least one arg must contain {prompt}. Set this to [] to type the prompt after startup.\n",
        );
        out.push_str(&format!(
            "initial_prompt_args = {}\n",
            render_string_list(initial_prompt_args)
        ));
    }
    out.push_str("# Oneshot args for non-interactive use (e.g. AI commit messages).\n");
    out.push_str("# Placeholders: {prompt} = the prompt text, {tempfile} = temp file path.\n");
    out.push_str(&format!(
        "oneshot_args = {}\n",
        render_string_list(&config.oneshot_args)
    ));
    let output_str = match config.oneshot_output {
        OneshotOutput::Stdout => "stdout",
        OneshotOutput::Tempfile => "tempfile",
    };
    out.push_str("# Where to read the provider's oneshot response: \"stdout\" or \"tempfile\".\n");
    out.push_str(&format!("oneshot_output = \"{output_str}\"\n"));
    if let Some(hint) = &config.install_hint {
        out.push_str("# Hint shown to the user when the provider command is not found on PATH.\n");
        out.push_str(&format!(
            "install_hint = \"{}\"\n",
            escape_toml_string(hint)
        ));
    }
    out.push_str(
        "# When true, scroll events are forwarded to the provider instead of being\n\
         # handled as yvo host scrollback. Enable this for agents that manage their\n\
         # own scrollback buffer (e.g. opencode).\n",
    );
    out.push_str(&format!("forward_scroll = {}\n", config.forward_scroll));
    if !config.launch_modes.is_empty() {
        out.push('\n');
        render_launch_modes_config(out, name, &config.launch_modes);
    }
    if let Some(discovery) = &config.session_discovery {
        out.push('\n');
        render_session_discovery_config(out, name, discovery);
    }
    out.push('\n');
}

fn render_launch_modes_config(out: &mut String, name: &str, modes: &BTreeMap<String, Vec<String>>) {
    out.push_str(
        "# Named launch profiles. Yvo appends the selected profile's args after\n\
         # `args` and before resume/fork args. `[orchestration] delegated_agent_mode`\n\
         # chooses the default for delegated workers; `orchestrator_mode` optionally\n\
         # chooses one for orchestrator agents. Use \"none\" to launch with plain args.\n",
    );
    out.push_str(&format!("[providers.{name}.launch_modes]\n"));
    for (mode, args) in modes {
        out.push_str(&format!(
            "{} = {}\n",
            render_toml_key(mode),
            render_string_list(args)
        ));
    }
}

fn render_toml_key(key: &str) -> String {
    if !key.is_empty()
        && key
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
    {
        key.to_string()
    } else {
        format!("\"{}\"", escape_toml_string(key))
    }
}

fn render_session_discovery_config(
    out: &mut String,
    name: &str,
    discovery: &SessionDiscoveryConfig,
) {
    out.push_str(
        "# Optional lookup for the provider's own conversation session ids.\n\
         # Yvo uses a discovered id for the {provider_session_id} placeholder in\n\
         # resume_args and fork_args, and for auto-reopening agents. Set\n\
         # strategy = \"none\" to disable discovery for this provider.\n",
    );
    out.push_str(&format!("[providers.{name}.session_discovery]\n"));
    match discovery {
        SessionDiscoveryConfig::Sqlite(config) => {
            out.push_str("strategy = \"sqlite\"\n");
            out.push_str("# SQLite database files to inspect. Paths support $VAR and ~.\n");
            out.push_str(&format!(
                "databases = {}\n",
                render_string_list(&config.databases)
            ));
            out.push_str(
                "# Tables to inspect. If several tables contain a match, the newest row wins.\n",
            );
            out.push_str(&format!(
                "tables = {}\n",
                render_string_list(&config.tables)
            ));
            out.push_str("# Column names in those tables.\n");
            out.push_str(&format!(
                "id_column = \"{}\"\n",
                escape_toml_string(&config.id_column)
            ));
            out.push_str(&format!(
                "directory_column = \"{}\"\n",
                escape_toml_string(&config.directory_column)
            ));
            out.push_str(&format!(
                "updated_column = \"{}\"\n",
                escape_toml_string(&config.updated_column)
            ));
        }
        SessionDiscoveryConfig::Json(config) => {
            out.push_str("strategy = \"json\"\n");
            out.push_str("# Directories searched recursively for JSON session files.\n");
            out.push_str(&format!("roots = {}\n", render_string_list(&config.roots)));
            out.push_str("# JSON fields containing the session id and working directory.\n");
            out.push_str(&format!(
                "id_field = \"{}\"\n",
                escape_toml_string(&config.id_field)
            ));
            out.push_str(&format!(
                "directory_fields = {}\n",
                render_string_list(&config.directory_fields)
            ));
        }
        SessionDiscoveryConfig::Disabled => {
            out.push_str("strategy = \"none\"\n");
        }
    }
}

/// Validate all key bindings in the config. Returns a descriptive error on failure.
///
/// Checks:
/// 1. Every action name is known (present in `BINDING_DEFS`).
/// 2. Every key string parses successfully after normalization
///    (bare uppercase letters like `"P"` are rewritten to `"shift-p"`).
/// 3. No two actions bind the same normalized key in overlapping scopes.
pub fn validate_keys(keys: &KeysConfig) -> Result<(), String> {
    for (name, key_strs) in &keys.bindings {
        let valid = keybindings::BINDING_DEFS
            .iter()
            .any(|d| d.action.config_name() == name);
        if !valid {
            return Err(format!("[keys] unknown action: \"{name}\""));
        }
        for s in key_strs {
            let normalized = keybindings::normalize_key_string(s);
            crokey::parse(&normalized)
                .map_err(|_| format!("[keys] invalid key \"{s}\" for action \"{name}\""))?;
        }
    }

    // Detect conflicting bindings (same key in overlapping scopes).
    let conflicts = keybindings::detect_conflicts(keys);
    if !conflicts.is_empty() {
        let mut msg = String::from("[keys] conflicting keybindings detected:");
        for c in &conflicts {
            msg.push_str(&format!(
                "\n  - \"{}\" is bound to both \"{}\" and \"{}\" in {}",
                c.key_label,
                c.action_a,
                c.action_b,
                c.scope.display_name(),
            ));
        }
        msg.push_str(
            "\nCheck your [keys.bindings] configuration and ensure each key is unique within its scope.",
        );
        return Err(msg);
    }

    Ok(())
}

/// Check whether a provider command is available on PATH.
/// Returns `Ok(())` if found, or `Err(message)` with a user-friendly install hint.
pub fn check_provider_available(config: &ProviderCommandConfig) -> std::result::Result<(), String> {
    if provider_command_available(&config.command) {
        return Ok(());
    }

    let hint = config
        .install_hint
        .as_ref()
        .map(|h| format!("Install with: {h}"))
        .unwrap_or_else(|| {
            format!(
                "Make sure '{}' is installed and on your PATH.",
                config.command
            )
        });
    Err(format!(
        "CLI tool '{}' not found on PATH. {hint}",
        config.command
    ))
}

fn provider_command_available(command: &str) -> bool {
    if command.trim().is_empty() {
        return false;
    }

    let path = Path::new(command);
    if path.components().count() > 1 {
        return is_executable_file(path);
    }

    env::var_os("PATH")
        .map(|paths| provider_command_available_in_path(command, &paths))
        .unwrap_or(false)
}

fn provider_command_available_in_path(command: &str, paths: &std::ffi::OsStr) -> bool {
    env::split_paths(paths).any(|dir| {
        let candidate = dir.join(command);
        is_executable_file(&candidate)
    })
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }

    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

fn resolve_root(
    yvo_home: Option<std::ffi::OsString>,
    home: Option<PathBuf>,
    xdg_config_home: Option<std::ffi::OsString>,
) -> Result<PathBuf> {
    if let Some(yvo_home) = yvo_home.map(PathBuf::from) {
        if yvo_home.is_absolute() {
            return Ok(yvo_home);
        }
        bail!(
            "YVO_HOME must be an absolute path, got: {}",
            yvo_home.display()
        );
    }

    let home = home.ok_or_else(|| anyhow!("failed to determine user home directory"))?;
    Ok(discover_root(&home, xdg_config_home, "yvo"))
}

/// Root used by the pre-rename `dux` binary. This is only for the one-time
/// migration path; normal startup uses [`YvoPaths::discover`].
pub fn legacy_root() -> Result<PathBuf> {
    if let Some(dir) = env::var_os("DUX_HOME") {
        let path = PathBuf::from(dir);
        if !path.is_absolute() {
            bail!("DUX_HOME must be an absolute path, got: {}", path.display());
        }
        return Ok(path);
    }

    let home =
        home::home_dir().ok_or_else(|| anyhow!("failed to determine user home directory"))?;
    Ok(discover_root(&home, env::var_os("XDG_CONFIG_HOME"), "dux"))
}

/// Return the legacy root when real dux state is waiting to be migrated into a
/// still-unused yvo directory. An explicit `YVO_HOME` always opts out: that is
/// a deliberate separate workspace, not an upgrade.
pub fn legacy_data_pending(paths: &YvoPaths) -> Result<Option<PathBuf>> {
    if env::var_os("YVO_HOME").is_some() {
        return Ok(None);
    }

    let old_root = legacy_root()?;
    if old_root == paths.root || !has_legacy_state(&old_root) {
        return Ok(None);
    }
    if paths.root.join("config.toml").exists() || paths.root.join("sessions.sqlite3").exists() {
        return Ok(None);
    }
    Ok(Some(old_root))
}

/// True when the legacy directory actually owns yvo-relevant state. A bare
/// directory left over from an old experiment should not block startup.
pub fn has_legacy_state(root: &Path) -> bool {
    root.join("config.toml").exists()
        || root.join("sessions.sqlite3").exists()
        || root.join("worktrees").exists()
}

fn discover_root(
    home: &Path,
    xdg_config_home: Option<std::ffi::OsString>,
    app_dir: &str,
) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        let _ = xdg_config_home;
        home.join(format!(".{app_dir}"))
    }

    #[cfg(not(target_os = "macos"))]
    {
        if let Some(xdg) = xdg_config_home.map(PathBuf::from)
            && xdg.is_absolute()
        {
            return xdg.join(app_dir);
        }
        home.join(".config").join(app_dir)
    }
}

/// Expand environment variables (`$VAR`, `${VAR}`) in a config string.
/// Returns `None` when variable syntax is invalid.
pub fn expand_env_vars(raw: &str) -> Option<String> {
    let mut result = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '$' {
            let braced = chars.peek() == Some(&'{');
            if braced {
                chars.next();
            }
            let mut var_name = String::new();
            while let Some(&c) = chars.peek() {
                if braced {
                    if c == '}' {
                        chars.next();
                        break;
                    }
                } else if !c.is_ascii_alphanumeric() && c != '_' {
                    break;
                }
                var_name.push(c);
                chars.next();
            }
            if var_name.is_empty() || !is_valid_var_name(&var_name) {
                return None;
            }
            match std::env::var(&var_name) {
                Ok(value) => result.push_str(&value),
                Err(_) => {
                    result.push('$');
                    if braced {
                        result.push('{');
                    }
                    result.push_str(&var_name);
                    if braced {
                        result.push('}');
                    }
                }
            }
        } else {
            result.push(ch);
        }
    }

    Some(result)
}

pub fn resolve_project_env(env: &BTreeMap<String, String>) -> Result<Vec<(String, String)>> {
    let mut resolved = Vec::with_capacity(env.len());
    for (name, value) in env {
        validate_project_env_name(name)?;
        let expanded = expand_env_vars(value)
            .ok_or_else(|| anyhow!("environment variable {name} has invalid expansion syntax"))?;
        if expanded.contains('\0') {
            bail!("environment variable {name} contains a NUL byte");
        }
        resolved.push((name.clone(), expanded));
    }
    Ok(resolved)
}

pub fn resolve_agent_env(
    global_env: &BTreeMap<String, String>,
    project_env: &BTreeMap<String, String>,
) -> Result<Vec<(String, String)>> {
    let mut merged = global_env.clone();
    merged.extend(project_env.clone());
    resolve_project_env(&merged)
}

pub fn project_env_to_lines(env: &BTreeMap<String, String>) -> String {
    env.iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn parse_project_env_lines(raw: &str) -> Result<BTreeMap<String, String>> {
    let mut env = BTreeMap::new();
    for (index, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((name, value)) = trimmed.split_once('=') else {
            bail!("line {} must use KEY=value syntax", index + 1);
        };
        let name = name.trim();
        validate_project_env_name(name)
            .with_context(|| format!("line {} has an invalid variable name", index + 1))?;
        if value.contains('\0') {
            bail!("line {} contains a NUL byte", index + 1);
        }
        expand_env_vars(value).ok_or_else(|| {
            anyhow!(
                "line {} has invalid environment variable expansion syntax",
                index + 1
            )
        })?;
        env.insert(name.to_string(), value.to_string());
    }
    Ok(env)
}

fn validate_project_env_name(name: &str) -> Result<()> {
    if is_valid_var_name(name) {
        Ok(())
    } else {
        bail!("expected [A-Za-z_][A-Za-z0-9_]*")
    }
}

/// Expand environment variables (`$VAR`, `${VAR}`) and tilde (`~`) in a path
/// string.  Returns `None` when the result is unsafe (relative path, directory
/// traversal via `..`, or invalid variable names).
pub fn expand_path(raw: &str) -> Option<String> {
    let mut result = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();

    // Handle leading tilde.
    if chars.peek() == Some(&'~') {
        chars.next(); // consume '~'
        let home = home::home_dir()?;
        result.push_str(&home.to_string_lossy());
        // Allow `~/...` but also bare `~`.
        if chars.peek() == Some(&'/') {
            // keep the slash – the next iteration will push it
        } else if chars.peek().is_some() {
            // `~user` style – not supported, reject.
            return None;
        }
    }

    while let Some(ch) = chars.next() {
        if ch == '$' {
            // Try `${VAR}` or `$VAR`.
            let braced = chars.peek() == Some(&'{');
            if braced {
                chars.next(); // consume '{'
            }
            let mut var_name = String::new();
            while let Some(&c) = chars.peek() {
                if braced {
                    if c == '}' {
                        chars.next(); // consume '}'
                        break;
                    }
                } else if !c.is_ascii_alphanumeric() && c != '_' {
                    break;
                }
                var_name.push(c);
                chars.next();
            }
            // Validate variable name: [A-Za-z_][A-Za-z0-9_]*
            if var_name.is_empty() || !is_valid_var_name(&var_name) {
                return None;
            }
            match std::env::var(&var_name) {
                Ok(value) => result.push_str(&value),
                Err(_) => {
                    // Unresolved variable – keep the literal token so the user
                    // can see which variable failed in the warning message.
                    result.push('$');
                    if braced {
                        result.push('{');
                    }
                    result.push_str(&var_name);
                    if braced {
                        result.push('}');
                    }
                }
            }
        } else {
            result.push(ch);
        }
    }

    let path = std::path::Path::new(&result);

    // Must be absolute.
    if !path.is_absolute() {
        return None;
    }

    // Reject directory traversal (`..`).
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return None;
    }

    Some(result)
}

/// Returns `true` when `name` matches `[A-Za-z_][A-Za-z0-9_]*`.
fn is_valid_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    /// Render config using default keybinding labels (for tests that don't need custom bindings).
    fn render_config_default(config: &Config) -> String {
        let bindings =
            crate::keybindings::RuntimeBindings::from_keys_config(&KeysConfig::default());
        render_config(config, &bindings)
    }

    fn write_executable(path: &Path) {
        std::fs::write(path, "#!/bin/sh\nexit 0\n").expect("write fixture command");
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(path)
            .expect("fixture metadata")
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(path, permissions).expect("chmod fixture command");
    }

    #[test]
    fn default_config_is_commented_and_complete() {
        let rendered = render_default_config();
        assert!(rendered.contains("# yvo configuration"));
        assert!(rendered.contains("[defaults]"));
        assert!(rendered.contains("provider = \"claude\""));
        assert!(rendered.contains("enable_randomized_pet_name_by_default = false"));
        assert!(rendered.contains("pull_before_creating_agent_by_default = true"));
        assert!(!rendered.contains("prompt_for_name"));
        assert!(rendered.contains("[providers.claude]"));
        assert!(rendered.contains("[providers.codex]"));
        assert!(rendered.contains("[providers.copilot]"));
        assert!(rendered.contains("oneshot_args = "));
        assert!(rendered.contains("oneshot_output = "));
        assert!(rendered.contains("resume_args = "));
        assert!(rendered.contains("[terminal]"));
        assert!(rendered.contains("command = "));
        assert!(rendered.contains("args = []"));
        assert!(rendered.contains("[startup_command_terminal]"));
        assert!(rendered.contains("command = \"$SHELL\""));
        assert!(rendered.contains("args = [\"-l\", \"-c\"]"));
        assert!(rendered.contains("[agent_control]"));
        assert!(rendered.contains("allow_unregistered_repos = true"));
        assert!(rendered.contains("[ui]"));
        assert!(rendered.contains("agent_scrollback_lines = 10000"));
        assert!(rendered.contains("base_branch_fetch_interval = 300"));
        assert!(rendered.contains("hide_starting_right_pane = true"));
        assert!(rendered.contains("empty_project_separator_min_projects = 5"));
        assert!(rendered.contains("auto_reopen_agents = false"));
        assert!(rendered.contains("deleted_agent_retention_days = 30"));
        assert!(rendered.contains("staged_pane_height_pct = "));
        assert!(rendered.contains("commit_pane_height_pct = "));
        assert!(rendered.contains("[editor]"));
        assert!(rendered.contains("default = \"cursor\""));
        assert!(rendered.contains("[keys]"));
        assert!(rendered.contains("show_terminal_keys = true"));
        assert!(rendered.contains("move_down = "));
        assert!(rendered.contains("quit = "));
        assert!(rendered.contains("commit_prompt = \"\"\""));
        assert!(rendered.contains("Conventional Commits"));
    }

    #[test]
    fn validate_keys_accepts_valid_config() {
        let keys = KeysConfig::default();
        assert!(validate_keys(&keys).is_ok());
    }

    #[test]
    fn validate_keys_rejects_bad_key() {
        let mut keys = KeysConfig::default();
        keys.bindings
            .insert("quit".to_string(), vec!["badkey!!!".to_string()]);
        let result = validate_keys(&keys);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("badkey!!!"));
    }

    #[test]
    fn validate_keys_rejects_unknown_action() {
        let mut keys = KeysConfig::default();
        keys.bindings
            .insert("nonexistent_action".to_string(), vec!["q".to_string()]);
        let result = validate_keys(&keys);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("nonexistent_action"));
    }

    #[test]
    fn render_config_omits_legacy_projects() {
        let mut config = Config::default();
        config.projects.push(ProjectConfig {
            id: new_project_id(),
            path: "/home/user/project".to_string(),
            name: Some("test".to_string()),
            default_provider: None,
            leading_branch: Some("main".to_string()),
            auto_reopen_agents: None,
            startup_command: Some("npm install".to_string()),
            env: Default::default(),
        });
        let rendered = render_config_default(&config);
        assert!(rendered.contains("[[projects]]"));
        assert!(rendered.contains("startup_command = \"npm install\""));
        assert!(!rendered.contains("leading_branch"));
        let parsed: Config = toml::from_str(&rendered).expect("should parse back");
        assert_eq!(parsed.projects.len(), 1);
    }

    #[test]
    fn legacy_projects_still_parse_for_migration() {
        let parsed: Config = toml::from_str(
            r#"
[[projects]]
id = "project-1"
path = "/home/user/project"
name = "test"
default_provider = "codex"
leading_branch = "main"
"#,
        )
        .expect("legacy projects should parse");
        assert_eq!(parsed.projects.len(), 1);
        assert_eq!(parsed.projects[0].id, "project-1");
        assert_eq!(parsed.projects[0].path, "/home/user/project");
        assert_eq!(
            parsed.projects[0].default_provider.as_deref(),
            Some("codex")
        );
        assert_eq!(parsed.projects[0].leading_branch.as_deref(), Some("main"));
    }

    #[test]
    fn old_config_missing_pull_before_create_defaults_to_true() {
        let parsed: Config = toml::from_str(
            r#"
[defaults]
provider = "claude"
start_directory = "/tmp"
commit_prompt = ""
enable_randomized_pet_name_by_default = false
"#,
        )
        .expect("config should parse");

        assert!(parsed.defaults.pull_before_creating_agent_by_default);
    }

    #[test]
    fn old_config_missing_base_branch_fetch_interval_defaults_to_five_minutes() {
        let parsed: Config = toml::from_str(
            r#"
[defaults]
provider = "claude"

[ui]
branch_sync_interval = 30
"#,
        )
        .expect("config should parse");

        assert_eq!(parsed.ui.base_branch_fetch_interval, 300);
    }

    #[test]
    fn old_config_missing_startup_command_terminal_uses_portable_default() {
        let parsed: Config = toml::from_str(
            r#"
[defaults]
provider = "claude"
"#,
        )
        .expect("config should parse");

        assert_eq!(parsed.startup_command_terminal.command, "$SHELL");
        assert_eq!(parsed.startup_command_terminal.args, ["-l", "-c"]);
    }

    #[test]
    fn save_config_strips_legacy_projects() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let config_path = dir.path().join("config.toml");
        fs::write(
            &config_path,
            r#"
[[projects]]
id = "project-1"
path = "/home/user/project"
name = "test"
"#,
        )
        .expect("write config");

        let mut config = Config::default();
        config.projects.push(ProjectConfig {
            id: "project-1".to_string(),
            path: "/home/user/path\nwith\nnewlines".to_string(),
            name: Some("name\twith\ttabs".to_string()),
            default_provider: None,
            leading_branch: None,
            auto_reopen_agents: None,
            startup_command: Some("echo ready".to_string()),
            env: Default::default(),
        });
        let bindings = crate::keybindings::RuntimeBindings::from_keys_config(&config.keys);
        save_config(&config_path, &config, &bindings).expect("save config");

        let saved = fs::read_to_string(config_path).expect("read config");
        assert!(saved.contains("[[projects]]"));
        assert!(saved.contains("project-1"));
        assert!(saved.contains("startup_command = \"echo ready\""));
    }

    #[test]
    fn default_config_round_trips_through_toml() {
        let rendered = render_default_config();
        let parsed: Config = toml::from_str(&rendered).expect("default config should parse");
        let re_rendered = render_config_default(&parsed);
        assert_eq!(
            rendered, re_rendered,
            "render → parse → render should be stable"
        );
    }

    #[test]
    fn default_config_round_trips_agent_scrollback_lines() {
        let mut config = Config::default();
        config.ui.agent_scrollback_lines = 12_345;
        let rendered = render_config_default(&config);
        let parsed: Config = toml::from_str(&rendered).expect("config should parse");
        assert_eq!(parsed.ui.agent_scrollback_lines, 12_345);
    }

    #[test]
    fn default_config_round_trips_base_branch_fetch_interval() {
        let mut config = Config::default();
        config.ui.base_branch_fetch_interval = 0;
        let rendered = render_config_default(&config);
        let parsed: Config = toml::from_str(&rendered).expect("config should parse");
        assert_eq!(parsed.ui.base_branch_fetch_interval, 0);
    }

    #[test]
    fn default_config_round_trips_auto_reopen_options() {
        let mut config = Config::default();
        config.ui.auto_reopen_agents = true;

        let rendered = render_config_default(&config);
        let parsed: Config = toml::from_str(&rendered).expect("config should parse");

        assert!(parsed.ui.auto_reopen_agents);
    }

    #[test]
    fn default_config_round_trips_default_editor() {
        let mut config = Config::default();
        config.editor.default = "zed".to_string();
        let rendered = render_config_default(&config);
        let parsed: Config = toml::from_str(&rendered).expect("config should parse");
        assert_eq!(parsed.editor.default, "zed");
    }

    #[test]
    fn default_config_round_trips_terminal_command() {
        let mut config = Config::default();
        config.terminal.command = "fish".to_string();
        config.terminal.args = vec!["-l".to_string()];
        let rendered = render_config_default(&config);
        let parsed: Config = toml::from_str(&rendered).expect("config should parse");
        assert_eq!(parsed.terminal.command, "fish");
        assert_eq!(parsed.terminal.args, vec!["-l"]);
    }

    #[test]
    fn default_config_round_trips_startup_command_terminal() {
        let mut config = Config::default();
        config.startup_command_terminal.command = "/bin/bash".to_string();
        config.startup_command_terminal.args = vec!["-l".to_string(), "-c".to_string()];
        let rendered = render_config_default(&config);
        let parsed: Config = toml::from_str(&rendered).expect("config should parse");
        assert_eq!(parsed.startup_command_terminal.command, "/bin/bash");
        assert_eq!(parsed.startup_command_terminal.args, vec!["-l", "-c"]);
    }

    #[test]
    fn default_config_round_trips_staged_pane_height() {
        let mut config = Config::default();
        config.ui.staged_pane_height_pct = 65;
        let rendered = render_config_default(&config);
        let parsed: Config = toml::from_str(&rendered).expect("config should parse");
        assert_eq!(parsed.ui.staged_pane_height_pct, 65);
    }

    #[test]
    fn hide_starting_right_pane_round_trips() {
        let mut config = Config::default();
        config.ui.hide_starting_right_pane = false;
        let rendered = render_config_default(&config);
        let parsed: Config = toml::from_str(&rendered).expect("config should parse");
        assert!(!parsed.ui.hide_starting_right_pane);
    }

    #[test]
    fn old_config_missing_hide_starting_right_pane_defaults_to_hidden() {
        let toml_str = r#"
[ui]
left_width_pct = 20
right_width_pct = 23
terminal_pane_height_pct = 35
"#;
        let parsed: Config = toml::from_str(toml_str).expect("should parse");
        assert!(parsed.ui.hide_starting_right_pane);
    }

    #[test]
    fn old_hide_scratch_right_pane_key_still_parses() {
        let toml_str = r#"
[ui]
hide_scratch_right_pane = false
"#;
        let parsed: Config = toml::from_str(toml_str).expect("legacy key should parse");
        assert!(!parsed.ui.hide_starting_right_pane);
    }

    #[test]
    fn old_config_missing_staged_pane_height_defaults_to_50() {
        let toml_str = r#"
[ui]
left_width_pct = 20
right_width_pct = 23
terminal_pane_height_pct = 35
agent_scrollback_lines = 10000
"#;
        let parsed: Config = toml::from_str(toml_str).expect("should parse");
        assert_eq!(parsed.ui.empty_project_separator_min_projects, 5);
        assert_eq!(parsed.ui.staged_pane_height_pct, 50);
        assert_eq!(parsed.ui.commit_pane_height_pct, 40);
    }

    #[test]
    fn prune_retired_providers_removes_stock_gemini_block() {
        // Render the stock gemini block with the real renderer (exactly how yvo
        // wrote it into existing configs), then confirm the migration prunes it.
        let mut providers = ProvidersConfig::default();
        providers
            .commands
            .insert("gemini".to_string(), retired_stock_gemini());
        let mut rendered = String::new();
        render_provider_configs(&mut rendered, &providers);
        let mut doc: DocumentMut = rendered.parse().expect("parse rendered providers");
        assert!(
            doc["providers"].get("gemini").is_some(),
            "precondition: the rendered config carries a gemini block"
        );

        let changed = prune_retired_providers(&mut doc);

        assert!(changed, "stock gemini block should be pruned");
        assert!(
            doc["providers"].get("gemini").is_none(),
            "stock gemini table should be removed from [providers]"
        );
        assert!(
            doc["providers"].get("claude").is_some(),
            "other provider tables must be left intact"
        );
    }

    #[test]
    fn prune_retired_providers_keeps_customized_gemini_block() {
        // A user who points gemini at their own command keeps it (config wins).
        let mut doc: DocumentMut = r#"
[providers.gemini]
command = "my-gemini-wrapper"
oneshot_args = ["-p", "{prompt}"]
oneshot_output = "stdout"
"#
        .parse()
        .expect("parse doc");

        let changed = prune_retired_providers(&mut doc);

        assert!(!changed, "a customized gemini block must not be pruned");
        assert!(
            doc["providers"].get("gemini").is_some(),
            "a customized gemini block must be preserved"
        );
    }

    #[test]
    fn disable_unsafe_stock_opencode_resume_replaces_stock_continue() {
        let mut rendered = String::new();
        render_provider_config(&mut rendered, "opencode", &unsafe_stock_opencode_resume());
        let mut doc: DocumentMut = rendered.parse().expect("parse opencode provider");
        doc["providers"]["opencode"]
            .as_table_mut()
            .expect("opencode table")
            .remove("fork_args");

        let changed = disable_unsafe_stock_opencode_resume(&mut doc);

        assert!(changed, "stock opencode resume args should be replaced");
        let provider = provider_table_config(
            doc["providers"]["opencode"]
                .as_table()
                .expect("opencode table"),
        )
        .expect("parse migrated opencode provider");
        assert_eq!(
            provider.resume_args,
            Some(vec![
                "--session".to_string(),
                "{provider_session_id}".to_string()
            ])
        );
        assert_eq!(provider.resume_wait_timeout_ms, None);
        assert!(provider.supports_session_resume());
    }

    #[test]
    fn disable_unsafe_stock_opencode_resume_keeps_customized_block() {
        let mut doc: DocumentMut = r#"
[providers.opencode]
command = "opencode-wrapper"
args = []
resume_args = ["--continue"]
fork_args = ["--custom-fork"]
resume_wait_timeout_ms = 3000
oneshot_args = ["run", "{prompt}"]
oneshot_output = "stdout"
install_hint = "curl -fsSL https://opencode.ai/install | bash"
forward_scroll = true
"#
        .parse()
        .expect("parse customized opencode provider");

        let changed = disable_unsafe_stock_opencode_resume(&mut doc);

        assert!(!changed, "customized opencode block must be preserved");
        let provider = provider_table_config(
            doc["providers"]["opencode"]
                .as_table()
                .expect("opencode table"),
        )
        .expect("parse preserved opencode provider");
        assert_eq!(provider.resume_args, Some(vec!["--continue".to_string()]));
        assert_eq!(provider.fork_args, Some(vec!["--custom-fork".to_string()]));
        assert_eq!(provider.resume_wait_timeout_ms, Some(3_000));
    }

    #[test]
    fn disable_unsafe_stock_opencode_resume_preserves_explicit_fork_disable() {
        let mut doc: DocumentMut = r#"
[providers.opencode]
command = "opencode"
args = []
resume_args = ["--continue"]
fork_args = []
resume_wait_timeout_ms = 3000
oneshot_args = ["run", "{prompt}"]
oneshot_output = "stdout"
install_hint = "curl -fsSL https://opencode.ai/install | bash"
forward_scroll = true
"#
        .parse()
        .expect("parse explicit fork disable");

        assert!(!disable_unsafe_stock_opencode_resume(&mut doc));
        let provider = provider_table_config(
            doc["providers"]["opencode"]
                .as_table()
                .expect("opencode table"),
        )
        .expect("parse preserved opencode provider");
        assert_eq!(provider.resume_args, Some(vec!["--continue".to_string()]));
        assert_eq!(provider.fork_args, Some(Vec::new()));
    }

    #[test]
    fn disable_unsafe_stock_opencode_resume_handles_missing_timeout() {
        let mut doc: DocumentMut = r#"
[providers.opencode]
command = "opencode"
args = []
resume_args = ["--continue"]
oneshot_args = ["run", "{prompt}"]
oneshot_output = "stdout"
install_hint = "curl -fsSL https://opencode.ai/install | bash"
forward_scroll = true
"#
        .parse()
        .expect("parse older opencode provider");

        let changed = disable_unsafe_stock_opencode_resume(&mut doc);

        assert!(changed, "older stock opencode block should be migrated");
        let provider = provider_table_config(
            doc["providers"]["opencode"]
                .as_table()
                .expect("opencode table"),
        )
        .expect("parse migrated opencode provider");
        assert_eq!(
            provider.resume_args,
            Some(vec![
                "--session".to_string(),
                "{provider_session_id}".to_string()
            ])
        );
        assert_eq!(provider.resume_wait_timeout_ms, None);
    }

    #[test]
    fn ensure_config_prunes_stock_gemini_from_existing_config() {
        use tempfile::tempdir;
        let tmp = tempdir().expect("tempdir");
        let paths = YvoPaths {
            config_path: tmp.path().join("config.toml"),
            sessions_db_path: tmp.path().join("sessions.sqlite3"),
            worktrees_root: tmp.path().join("worktrees"),
            control_socket_path: tmp.path().to_path_buf().join("yvo.sock"),
            lock_path: tmp.path().join("yvo.lock"),
            root: tmp.path().to_path_buf(),
        };

        // Seed an existing config that still ships the stock gemini provider,
        // rendered exactly as yvo would have written it.
        let mut config = Config::default();
        config
            .providers
            .commands
            .insert("gemini".to_string(), retired_stock_gemini());
        std::fs::write(&paths.config_path, render_config_default(&config)).expect("seed config");

        let loaded = ensure_config(&paths).expect("load config");

        assert!(
            loaded.providers.get("gemini").is_none(),
            "the loaded config must no longer expose the retired gemini provider"
        );
        assert!(
            loaded.providers.get("claude").is_some(),
            "surviving providers stay configured"
        );
        let on_disk = std::fs::read_to_string(&paths.config_path).expect("read config");
        assert!(
            !on_disk.contains("[providers.gemini]"),
            "config.toml should be rewritten without the gemini block, got:\n{on_disk}"
        );
    }

    #[test]
    fn config_deprecation_replace_migrates_prompt_for_name() {
        let mut doc: DocumentMut = r#"
[defaults]
provider = "claude"
prompt_for_name = false
"#
        .parse()
        .expect("parse doc");

        let changed = apply_config_deprecations(&mut doc).expect("migrate");

        assert!(changed);
        let defaults = doc["defaults"].as_table().expect("defaults table");
        assert!(!defaults.contains_key("prompt_for_name"));
        assert_eq!(
            defaults["enable_randomized_pet_name_by_default"]
                .as_value()
                .and_then(Value::as_bool),
            Some(true),
        );
    }

    #[test]
    fn config_deprecation_replace_preserves_explicit_new_key() {
        let mut doc: DocumentMut = r#"
[defaults]
prompt_for_name = false
enable_randomized_pet_name_by_default = false
"#
        .parse()
        .expect("parse doc");

        apply_config_deprecations(&mut doc).expect("migrate");

        let defaults = doc["defaults"].as_table().expect("defaults table");
        assert!(!defaults.contains_key("prompt_for_name"));
        assert_eq!(
            defaults["enable_randomized_pet_name_by_default"]
                .as_value()
                .and_then(Value::as_bool),
            Some(false),
        );
    }

    #[test]
    fn config_deprecation_remove_discards_old_key() {
        let mut doc: DocumentMut = r#"
[defaults]
obsolete = true
"#
        .parse()
        .expect("parse doc");
        let rules = [DeprecatedConfigKeyRule {
            old: DeprecatedConfigKey {
                section: "defaults",
                key: "obsolete",
            },
            action: DeprecatedConfigKeyAction::Remove,
        }];

        let changed = apply_config_deprecations_with(&mut doc, &rules).expect("remove");

        assert!(changed);
        assert!(!doc["defaults"].as_table().unwrap().contains_key("obsolete"));
    }

    #[test]
    fn config_deprecation_renames_hide_scratch_right_pane() {
        let mut doc: DocumentMut = r#"
[ui]
hide_scratch_right_pane = false
"#
        .parse()
        .expect("parse doc");

        let changed = apply_config_deprecations(&mut doc).expect("rename");

        assert!(changed);
        let ui = doc["ui"].as_table().expect("ui table");
        assert!(!ui.contains_key("hide_scratch_right_pane"));
        assert_eq!(
            ui["hide_starting_right_pane"].as_bool(),
            Some(false),
            "the value should be preserved under the new key"
        );
    }

    #[test]
    fn config_deprecation_fail_rejects_old_key() {
        let mut doc: DocumentMut = r#"
[defaults]
dangerous = true
"#
        .parse()
        .expect("parse doc");
        let rules = [DeprecatedConfigKeyRule {
            old: DeprecatedConfigKey {
                section: "defaults",
                key: "dangerous",
            },
            action: DeprecatedConfigKeyAction::Fail {
                message: "remove it manually",
            },
        }];

        let err = apply_config_deprecations_with(&mut doc, &rules).expect_err("should fail");

        assert!(err.to_string().contains("unsupported config key"));
        assert!(err.to_string().contains("remove it manually"));
    }

    #[test]
    fn default_config_round_trips_commit_pane_height() {
        let mut config = Config::default();
        config.ui.commit_pane_height_pct = 30;
        let rendered = render_config_default(&config);
        let parsed: Config = toml::from_str(&rendered).expect("config should parse");
        assert_eq!(parsed.ui.commit_pane_height_pct, 30);
    }

    #[test]
    fn built_in_cwd_scoped_providers_ship_resume_args() {
        let config = Config::default();
        assert_eq!(config.defaults.provider, "claude");
        let claude = config
            .providers
            .get("claude")
            .expect("claude provider should exist");
        assert_eq!(
            claude.resume_args.clone(),
            Some(vec!["--continue".to_string()])
        );
        assert!(claude.supports_session_resume());

        let codex = config
            .providers
            .get("codex")
            .expect("codex provider should exist");
        assert_eq!(
            codex.resume_args.clone(),
            Some(vec!["resume".to_string(), "--last".to_string()])
        );
        assert!(codex.supports_session_resume());
    }

    #[test]
    fn stock_providers_declare_initial_prompt_args() {
        let providers: BTreeMap<_, _> = default_provider_commands().into_iter().collect();
        let args = |name: &str| {
            providers
                .get(name)
                .and_then(|provider| provider.initial_prompt_args.clone())
        };

        assert_eq!(args("claude"), Some(vec!["{prompt}".to_string()]));
        assert_eq!(args("codex"), Some(vec!["{prompt}".to_string()]));
        assert_eq!(
            args("opencode"),
            Some(Vec::new()),
            "OpenCode uses typed delivery so its configured default agent finishes loading first"
        );
        assert_eq!(
            args("copilot"),
            Some(vec!["-i".to_string(), "{prompt}".to_string()])
        );
    }

    #[test]
    fn initial_prompt_args_expand_the_prompt_placeholder() {
        let cfg = ProviderCommandConfig {
            command: "example".to_string(),
            initial_prompt_args: Some(vec!["--prompt".to_string(), "{prompt}".to_string()]),
            ..Default::default()
        };

        assert_eq!(
            cfg.initial_prompt_args_for("do the work"),
            Some(vec!["--prompt".to_string(), "do the work".to_string()])
        );
    }

    #[test]
    fn initial_prompt_args_require_the_prompt_placeholder() {
        let cfg = ProviderCommandConfig {
            command: "example".to_string(),
            initial_prompt_args: Some(vec!["--initial-prompt".to_string()]),
            ..Default::default()
        };

        assert_eq!(
            cfg.initial_prompt_args_for("do the work"),
            None,
            "without {{prompt}} the caller must fall back to typing the prompt"
        );
    }

    #[test]
    fn initial_prompt_args_warnings_report_missing_placeholders() {
        let mut config = Config::default();
        config
            .providers
            .commands
            .get_mut("claude")
            .expect("claude")
            .initial_prompt_args = Some(vec!["--initial-prompt".to_string()]);

        let warnings = initial_prompt_args_warnings(&config);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("claude"));
        assert!(warnings[0].contains("{prompt}"));

        config
            .providers
            .commands
            .get_mut("claude")
            .expect("claude")
            .initial_prompt_args = Some(vec!["{prompt}".to_string()]);
        assert!(initial_prompt_args_warnings(&config).is_empty());

        config
            .providers
            .commands
            .get_mut("claude")
            .expect("claude")
            .initial_prompt_args = Some(Vec::new());
        assert!(initial_prompt_args_warnings(&config).is_empty());
    }

    #[test]
    fn initial_prompt_args_can_be_disabled_explicitly() {
        let cfg = ProviderCommandConfig {
            command: "example".to_string(),
            initial_prompt_args: Some(Vec::new()),
            ..Default::default()
        };

        assert_eq!(cfg.initial_prompt_args_for("do the work"), None);
        assert_eq!(
            ProviderCommandConfig::default().initial_prompt_args_for("do the work"),
            None
        );
    }

    #[test]
    fn renderer_documents_initial_prompt_args() {
        let rendered = render_default_config();
        assert!(rendered.contains("initial_prompt_args = [\"{prompt}\"]"));
        assert!(rendered.contains("initial_prompt_args = []"));
        assert!(rendered.contains("initial_prompt_args = [\"-i\", \"{prompt}\"]"));
        assert!(!rendered.contains("initial_prompt_args = [\"--prompt\", \"{prompt}\"]"));

        let parsed: Config = toml::from_str(&rendered).expect("rendered config should parse");
        let opencode = parsed.providers.get("opencode").expect("opencode");
        assert_eq!(opencode.initial_prompt_args, Some(Vec::new()));
    }

    #[test]
    fn repair_opencode_initial_prompt_args_rewrites_the_unsafe_stock_flags() {
        let mut rendered = String::new();
        let mut unsafe_stock = stock_opencode();
        unsafe_stock.initial_prompt_args = Some(unsafe_stock_opencode_initial_prompt_args());
        render_provider_config(&mut rendered, "opencode", &unsafe_stock);
        let mut doc: DocumentMut = rendered.parse().expect("parse provider");

        assert!(repair_opencode_initial_prompt_args(&mut doc));

        let parsed = provider_table_config(
            doc["providers"]["opencode"]
                .as_table()
                .expect("opencode table"),
        )
        .expect("parse repaired provider");
        assert_eq!(parsed.initial_prompt_args, Some(Vec::new()));
    }

    #[test]
    fn repair_opencode_initial_prompt_args_handles_a_missing_launch_modes_table() {
        let mut rendered = String::new();
        let mut unsafe_stock = stock_opencode();
        unsafe_stock.initial_prompt_args = Some(unsafe_stock_opencode_initial_prompt_args());
        unsafe_stock.launch_modes.clear();
        render_provider_config(&mut rendered, "opencode", &unsafe_stock);
        let mut doc: DocumentMut = rendered.parse().expect("parse provider");

        assert!(repair_opencode_initial_prompt_args(&mut doc));

        let parsed = provider_table_config(
            doc["providers"]["opencode"]
                .as_table()
                .expect("opencode table"),
        )
        .expect("parse repaired provider");
        assert_eq!(parsed.initial_prompt_args, Some(Vec::new()));
    }

    #[test]
    fn repair_opencode_initial_prompt_args_leaves_a_customized_block_alone() {
        let mut rendered = String::new();
        let mut customized = stock_opencode();
        customized.command = "my-opencode-wrapper".to_string();
        customized.initial_prompt_args = Some(unsafe_stock_opencode_initial_prompt_args());
        render_provider_config(&mut rendered, "opencode", &customized);
        let mut doc: DocumentMut = rendered.parse().expect("parse provider");

        assert!(!repair_opencode_initial_prompt_args(&mut doc));

        let parsed = provider_table_config(
            doc["providers"]["opencode"]
                .as_table()
                .expect("opencode table"),
        )
        .expect("parse preserved provider");
        assert_eq!(
            parsed.initial_prompt_args,
            Some(unsafe_stock_opencode_initial_prompt_args())
        );
    }

    #[test]
    fn ensure_stock_initial_prompt_args_adds_the_stock_flags() {
        let mut doc: DocumentMut = render_default_config().parse().expect("render parses");
        doc["providers"]["opencode"]
            .as_table_mut()
            .expect("opencode table")
            .remove("initial_prompt_args");

        assert!(ensure_stock_initial_prompt_args(&mut doc));

        let parsed: Config = toml::from_str(&doc.to_string()).expect("migrated config parses");
        assert_eq!(
            parsed
                .providers
                .get("opencode")
                .expect("opencode")
                .initial_prompt_args,
            Some(Vec::new())
        );
    }

    #[test]
    fn ensure_stock_initial_prompt_args_preserves_explicit_empty() {
        let mut doc: DocumentMut = render_default_config().parse().expect("render parses");
        doc["providers"]["opencode"]["initial_prompt_args"] = toml_edit::value(Array::new());

        assert!(!ensure_stock_initial_prompt_args(&mut doc));

        let parsed: Config = toml::from_str(&doc.to_string()).expect("config parses");
        assert_eq!(
            parsed
                .providers
                .get("opencode")
                .expect("opencode")
                .initial_prompt_args,
            Some(Vec::new())
        );
    }

    #[test]
    fn ensure_stock_initial_prompt_args_adds_to_a_legacy_stock_block() {
        let mut doc: DocumentMut = r#"
[providers.opencode]
command = "opencode"
args = []
resume_args = ["--session", "{provider_session_id}"]
fork_args = ["--session", "{provider_session_id}", "--fork"]
oneshot_args = ["run", "{prompt}"]
oneshot_output = "stdout"
forward_scroll = true
"#
        .parse()
        .expect("legacy config parses");

        assert!(ensure_stock_initial_prompt_args(&mut doc));

        let parsed: Config = toml::from_str(&doc.to_string()).expect("migrated config parses");
        assert_eq!(
            parsed
                .providers
                .get("opencode")
                .expect("opencode")
                .initial_prompt_args,
            Some(Vec::new())
        );
    }

    #[test]
    fn ensure_stock_initial_prompt_args_leaves_customized_commands_alone() {
        let mut doc: DocumentMut = render_default_config().parse().expect("render parses");
        doc["providers"]["opencode"]
            .as_table_mut()
            .expect("opencode table")
            .remove("initial_prompt_args");
        doc["providers"]["opencode"]["command"] = toml_edit::value("my-opencode-wrapper");

        assert!(!ensure_stock_initial_prompt_args(&mut doc));
        assert!(
            !doc["providers"]["opencode"]
                .as_table()
                .expect("opencode table")
                .contains_key("initial_prompt_args")
        );
    }

    #[test]
    fn ensure_stock_initial_prompt_args_leaves_customized_args_alone() {
        let mut doc: DocumentMut = render_default_config().parse().expect("render parses");
        doc["providers"]["opencode"]
            .as_table_mut()
            .expect("opencode table")
            .remove("initial_prompt_args");
        doc["providers"]["opencode"]["args"] = toml_edit::value({
            let mut args = Array::new();
            args.push("--custom");
            args
        });

        assert!(!ensure_stock_initial_prompt_args(&mut doc));
        assert!(
            !doc["providers"]["opencode"]
                .as_table()
                .expect("opencode table")
                .contains_key("initial_prompt_args")
        );
    }

    #[test]
    fn ensure_stock_initial_prompt_args_leaves_custom_launch_modes_alone() {
        let mut doc: DocumentMut = render_default_config().parse().expect("render parses");
        doc["providers"]["opencode"]
            .as_table_mut()
            .expect("opencode table")
            .remove("initial_prompt_args");
        doc["providers"]["opencode"]["launch_modes"]["build"] = toml_edit::value({
            let mut args = Array::new();
            args.push("--prompt");
            args.push("static");
            args
        });

        assert!(!ensure_stock_initial_prompt_args(&mut doc));
        assert!(
            !doc["providers"]["opencode"]
                .as_table()
                .expect("opencode table")
                .contains_key("initial_prompt_args"),
            "a custom launch mode may already pass a prompt flag"
        );
    }

    #[test]
    fn provider_command_config_appends_resume_args_when_available() {
        let cfg = ProviderCommandConfig {
            command: "example".to_string(),
            args: vec!["--interactive".to_string()],
            launch_modes: Default::default(),
            resume_args: Some(vec!["--resume".to_string(), "--last".to_string()]),
            fork_args: None,
            resume_wait_timeout_ms: Some(2_000),
            initial_prompt_args: None,
            oneshot_args: Vec::new(),
            oneshot_output: OneshotOutput::Stdout,
            install_hint: None,
            forward_scroll: false,
            session_discovery: None,
        };
        assert_eq!(
            cfg.interactive_args_with_mode(false, None, None),
            ["--interactive"]
        );
        assert_eq!(
            cfg.interactive_args_with_mode(true, None, None),
            ["--interactive", "--resume", "--last"]
        );

        let unsupported = ProviderCommandConfig {
            command: "example".to_string(),
            args: vec!["--interactive".to_string()],
            launch_modes: Default::default(),
            resume_args: None,
            fork_args: None,
            resume_wait_timeout_ms: None,
            initial_prompt_args: None,
            oneshot_args: Vec::new(),
            oneshot_output: OneshotOutput::Stdout,
            install_hint: None,
            forward_scroll: false,
            session_discovery: None,
        };
        assert_eq!(
            unsupported.interactive_args_with_mode(true, None, None),
            ["--interactive"]
        );
        assert!(!unsupported.supports_session_resume());
    }

    #[test]
    fn provider_command_config_expands_provider_session_id_resume_args() {
        let cfg = ProviderCommandConfig {
            command: "example".to_string(),
            args: Vec::new(),
            launch_modes: Default::default(),
            resume_args: Some(vec![
                "--session".to_string(),
                "{provider_session_id}".to_string(),
            ]),
            ..Default::default()
        };

        assert_eq!(cfg.resume_args_for(None), None);
        assert_eq!(
            cfg.resume_args_for(Some("ses_123")),
            Some(vec!["--session".to_string(), "ses_123".to_string()])
        );
        assert_eq!(
            cfg.interactive_args_with_mode(true, Some("ses_123"), None),
            vec!["--session".to_string(), "ses_123".to_string()]
        );
    }

    #[test]
    fn provider_command_config_expands_provider_session_id_fork_args() {
        let cfg = ProviderCommandConfig {
            command: "example".to_string(),
            fork_args: Some(vec![
                "--session".to_string(),
                "{provider_session_id}".to_string(),
                "--fork".to_string(),
            ]),
            ..Default::default()
        };

        assert_eq!(cfg.fork_args_for(None), None);
        assert_eq!(
            cfg.fork_args_for(Some("ses_123")),
            Some(vec![
                "--session".to_string(),
                "ses_123".to_string(),
                "--fork".to_string(),
            ])
        );
    }

    #[test]
    fn provider_command_path_lookup_accepts_executable_from_path() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let command = dir.path().join("custom-tool");
        write_executable(&command);
        let paths = std::env::join_paths([dir.path()]).expect("join path");

        assert!(provider_command_available_in_path(
            "custom-tool",
            paths.as_os_str()
        ));
    }

    #[test]
    fn provider_command_path_lookup_rejects_missing_command() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let paths = std::env::join_paths([dir.path()]).expect("join path");

        assert!(!provider_command_available_in_path(
            "missing-tool",
            paths.as_os_str()
        ));
    }

    #[test]
    fn provider_command_path_lookup_accepts_absolute_executable() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let command = dir.path().join("custom-tool");
        write_executable(&command);

        assert!(provider_command_available(&command.to_string_lossy()));
    }

    #[test]
    fn provider_command_path_lookup_rejects_non_executable_path() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let command = dir.path().join("custom-tool");
        std::fs::write(&command, "#!/bin/sh\n").expect("write fixture command");

        assert!(!provider_command_available(&command.to_string_lossy()));
    }

    #[test]
    fn provider_availability_error_uses_install_hint() {
        let cfg = ProviderCommandConfig {
            command: "definitely-missing-provider-command".to_string(),
            install_hint: Some("install custom-tool".to_string()),
            ..Default::default()
        };

        let err = check_provider_available(&cfg).expect_err("command should be missing");
        assert!(err.contains("definitely-missing-provider-command"));
        assert!(err.contains("Install with: install custom-tool"));
    }

    #[test]
    fn ensure_defaults_backfills_missing_resume_args_for_builtins() {
        let mut providers = ProvidersConfig {
            commands: IndexMap::from([(
                "claude".to_string(),
                ProviderCommandConfig {
                    command: "claude".to_string(),
                    args: Vec::new(),
                    launch_modes: Default::default(),
                    resume_args: None,
                    fork_args: None,
                    resume_wait_timeout_ms: None,
                    initial_prompt_args: None,
                    oneshot_args: Vec::new(),
                    oneshot_output: OneshotOutput::Stdout,
                    install_hint: None,
                    forward_scroll: false,
                    session_discovery: None,
                },
            )]),
        };

        providers.ensure_defaults();

        let claude = providers
            .get("claude")
            .expect("claude provider should still exist");
        assert_eq!(
            claude.resume_args.clone(),
            Some(vec!["--continue".to_string()])
        );
        assert_eq!(
            claude.initial_prompt_args,
            Some(vec!["{prompt}".to_string()]),
            "stock command and args should receive the stock initial-prompt flags"
        );
    }

    #[test]
    fn ensure_defaults_preserves_explicit_resume_disable() {
        let mut providers = ProvidersConfig {
            commands: IndexMap::from([(
                "claude".to_string(),
                ProviderCommandConfig {
                    command: "claude".to_string(),
                    args: Vec::new(),
                    launch_modes: Default::default(),
                    resume_args: Some(Vec::new()),
                    fork_args: None,
                    resume_wait_timeout_ms: None,
                    initial_prompt_args: None,
                    oneshot_args: Vec::new(),
                    oneshot_output: OneshotOutput::Stdout,
                    install_hint: None,
                    forward_scroll: false,
                    session_discovery: None,
                },
            )]),
        };

        providers.ensure_defaults();

        let claude = providers
            .get("claude")
            .expect("claude provider should still exist");
        assert_eq!(claude.resume_args, Some(Vec::new()));
        assert!(!claude.supports_session_resume());
    }

    #[test]
    fn ensure_defaults_skips_initial_prompt_args_for_custom_launch_modes() {
        let mut providers = ProvidersConfig {
            commands: IndexMap::from([(
                "opencode".to_string(),
                ProviderCommandConfig {
                    command: "opencode".to_string(),
                    launch_modes: BTreeMap::from([(
                        "build".to_string(),
                        vec!["--prompt".to_string(), "static".to_string()],
                    )]),
                    ..Default::default()
                },
            )]),
        };

        providers.ensure_defaults();

        assert_eq!(
            providers
                .get("opencode")
                .expect("opencode")
                .initial_prompt_args,
            None,
            "a custom launch mode may already pass a prompt flag"
        );
    }

    #[test]
    fn ensure_defaults_skips_initial_prompt_args_for_custom_args() {
        let mut providers = ProvidersConfig {
            commands: IndexMap::from([(
                "opencode".to_string(),
                ProviderCommandConfig {
                    command: "opencode".to_string(),
                    args: vec!["--custom".to_string()],
                    ..Default::default()
                },
            )]),
        };

        providers.ensure_defaults();

        assert_eq!(
            providers
                .get("opencode")
                .expect("opencode")
                .initial_prompt_args,
            None
        );
    }

    #[test]
    fn built_in_opencode_resumes_with_provider_session_id() {
        let config = Config::default();
        let opencode = config
            .providers
            .get("opencode")
            .expect("opencode provider should exist");
        assert_eq!(
            opencode.resume_args,
            Some(vec![
                "--session".to_string(),
                "{provider_session_id}".to_string()
            ])
        );
        assert_eq!(opencode.resume_wait_timeout_ms, None);
        assert!(opencode.supports_session_resume());
        assert_eq!(
            opencode.fork_args,
            Some(vec![
                "--session".to_string(),
                "{provider_session_id}".to_string(),
                "--fork".to_string(),
            ])
        );
    }

    #[test]
    fn provider_configs_without_resume_args_still_parse() {
        let parsed: Config = toml::from_str(
            r#"
            [defaults]
            provider = "claude"

            [logging]
            level = "info"
            path = "yvo.log"

            [ui]
            left_width_pct = 20
            right_width_pct = 23
            agent_scrollback_lines = 10000

            [editor]
            default = "cursor"

            [keys]
            show_terminal_keys = true

            [providers.custom]
            command = "custom-agent"
            args = ["chat"]
            oneshot_args = ["ask", "{prompt}"]
            oneshot_output = "stdout"
            "#,
        )
        .expect("legacy provider config should parse");

        let provider = parsed
            .providers
            .get("custom")
            .expect("custom provider should exist");
        assert_eq!(provider.resume_args, None);
        assert_eq!(provider.resume_wait_timeout_ms, None);
        assert_eq!(
            provider.interactive_args_with_mode(true, None, None),
            ["chat"]
        );
    }

    #[test]
    fn legacy_provider_config_without_resume_args_still_parses() {
        let parsed: ProviderCommandConfig = toml::from_str(
            r#"
command = "legacy-agent"
args = ["serve"]
oneshot_args = ["--prompt", "{prompt}"]
oneshot_output = "stdout"
"#,
        )
        .expect("legacy provider config should parse");
        assert_eq!(parsed.command, "legacy-agent");
        assert_eq!(parsed.args, vec!["serve"]);
        assert_eq!(parsed.resume_args, None);
        assert_eq!(parsed.resume_wait_timeout_ms, None);
        assert!(!parsed.supports_session_resume());
    }

    #[test]
    fn default_opencode_discovers_v2_and_legacy_session_tables() {
        let providers = default_provider_commands();
        let opencode = providers
            .iter()
            .find(|(name, _)| *name == "opencode")
            .unwrap();
        let discovery = opencode
            .1
            .session_discovery
            .as_ref()
            .expect("opencode should ship with session discovery");
        let SessionDiscoveryConfig::Sqlite(config) = discovery else {
            panic!("opencode should use sqlite session discovery");
        };
        assert_eq!(config.tables, vec!["session_v2", "session"]);
        assert!(
            config
                .databases
                .iter()
                .any(|path| path.contains("opencode.db"))
        );
    }

    #[test]
    fn session_discovery_round_trips_through_config_renderer() {
        let rendered = render_default_config();
        assert!(rendered.contains("[providers.opencode.session_discovery]"));
        assert!(rendered.contains("tables = [\"session_v2\", \"session\"]"));

        let parsed: Config = toml::from_str(&rendered).expect("rendered config should parse");
        let discovery = parsed
            .providers
            .get("opencode")
            .and_then(|provider| provider.session_discovery.as_ref())
            .expect("opencode discovery should survive the round trip");
        assert!(matches!(discovery, SessionDiscoveryConfig::Sqlite(_)));
    }

    #[test]
    fn ensure_defaults_backfills_missing_session_discovery_for_opencode() {
        let mut providers = ProvidersConfig {
            commands: IndexMap::from([(
                "opencode".to_string(),
                ProviderCommandConfig {
                    command: "opencode".to_string(),
                    session_discovery: None,
                    ..Default::default()
                },
            )]),
        };

        providers.ensure_defaults();

        assert!(
            providers
                .get("opencode")
                .unwrap()
                .session_discovery
                .is_some()
        );
    }

    #[test]
    fn ensure_defaults_preserves_explicit_session_discovery_disable() {
        let mut providers = ProvidersConfig {
            commands: IndexMap::from([(
                "opencode".to_string(),
                ProviderCommandConfig {
                    command: "opencode".to_string(),
                    session_discovery: Some(SessionDiscoveryConfig::Disabled),
                    ..Default::default()
                },
            )]),
        };

        providers.ensure_defaults();

        assert_eq!(
            providers.get("opencode").unwrap().session_discovery,
            Some(SessionDiscoveryConfig::Disabled)
        );
    }

    #[test]
    fn custom_provider_can_configure_session_discovery() {
        let parsed: Config = toml::from_str(
            r#"
[providers.custom]
command = "custom-agent"
session_discovery = { strategy = "json", roots = ["/tmp/custom-sessions"] }
"#,
        )
        .expect("custom provider config should parse");
        let discovery = parsed
            .providers
            .get("custom")
            .and_then(|provider| provider.session_discovery.as_ref())
            .expect("custom discovery should parse");
        let SessionDiscoveryConfig::Json(config) = discovery else {
            panic!("custom provider should use json discovery");
        };
        assert_eq!(config.roots, vec!["/tmp/custom-sessions"]);
        assert_eq!(config.id_field, "id");
        assert_eq!(config.directory_fields, vec!["directory", "path"]);
    }

    #[test]
    fn session_discovery_can_be_disabled_explicitly() {
        let parsed: Config = toml::from_str(
            r#"
[providers.opencode]
command = "opencode"

[providers.opencode.session_discovery]
strategy = "none"
"#,
        )
        .expect("disabled discovery should parse");
        assert_eq!(
            parsed
                .providers
                .get("opencode")
                .and_then(|provider| provider.session_discovery.clone()),
            Some(SessionDiscoveryConfig::Disabled)
        );
    }

    #[test]
    fn has_legacy_state_requires_real_state_not_a_bare_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(!has_legacy_state(dir.path()));
        std::fs::write(dir.path().join("config.toml"), "").expect("write config");
        assert!(has_legacy_state(dir.path()));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn config_root_uses_hidden_home_dir_on_macos() {
        let root = discover_root(
            Path::new("/example/home"),
            Some("/tmp/ignored".into()),
            "yvo",
        );
        assert_eq!(root, PathBuf::from("/example/home/.yvo"));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn config_root_uses_xdg_config_home_when_absolute() {
        let root = discover_root(Path::new("/example/home"), Some("/tmp/xdg".into()), "yvo");
        assert_eq!(root, PathBuf::from("/tmp/xdg/yvo"));
    }

    #[test]
    fn default_config_keys_valid_after_round_trip() {
        let rendered = render_default_config();
        let parsed: Config = toml::from_str(&rendered).expect("default config should parse");
        validate_keys(&parsed.keys).expect("round-tripped keys should be valid");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn config_root_falls_back_to_dot_config_when_xdg_missing() {
        let root = discover_root(Path::new("/example/home"), None, "yvo");
        assert_eq!(root, PathBuf::from("/example/home/.config/yvo"));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn config_root_ignores_relative_xdg_config_home() {
        let root = discover_root(
            Path::new("/example/home"),
            Some("relative/path".into()),
            "yvo",
        );
        assert_eq!(root, PathBuf::from("/example/home/.config/yvo"));
    }

    #[test]
    fn resolve_root_uses_yvo_home_when_absolute() {
        let root = resolve_root(Some("/custom/yvo".into()), None, None).unwrap();
        assert_eq!(root, PathBuf::from("/custom/yvo"));
    }

    #[test]
    fn resolve_root_errors_on_relative_yvo_home() {
        let err = resolve_root(
            Some("relative/path".into()),
            Some(PathBuf::from("/home")),
            None,
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("YVO_HOME must be an absolute path"),
            "unexpected error: {err}"
        );
        assert!(
            err.to_string().contains("relative/path"),
            "error should contain the bad path: {err}"
        );
    }

    #[test]
    fn resolve_root_errors_on_empty_yvo_home() {
        let err = resolve_root(Some("".into()), Some(PathBuf::from("/home")), None).unwrap_err();
        assert!(
            err.to_string()
                .contains("YVO_HOME must be an absolute path"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn resolve_root_falls_through_when_yvo_home_unset() {
        let root = resolve_root(None, Some(PathBuf::from("/example/home")), None).unwrap();
        // Should delegate to discover_root with platform defaults
        #[cfg(target_os = "macos")]
        assert_eq!(root, PathBuf::from("/example/home/.yvo"));
        #[cfg(not(target_os = "macos"))]
        assert_eq!(root, PathBuf::from("/example/home/.config/yvo"));
    }

    #[test]
    fn default_commit_prompt_uses_system_default() {
        let mut config = Config::default();
        config.defaults.commit_prompt = Some("custom system prompt".to_string());
        assert_eq!(config.default_commit_prompt(), "custom system prompt");

        // Empty system prompt falls back to hardcoded constant.
        config.defaults.commit_prompt = Some(String::new());
        assert_eq!(config.default_commit_prompt(), DEFAULT_COMMIT_PROMPT);

        // None falls back to hardcoded constant.
        config.defaults.commit_prompt = None;
        assert_eq!(config.default_commit_prompt(), DEFAULT_COMMIT_PROMPT);
    }

    #[test]
    fn multiline_string_with_triple_quotes_roundtrips() {
        let mut config = Config::default();
        config.defaults.commit_prompt =
            Some("Use triple \"\"\" quotes in your prompt.".to_string());
        let rendered = render_config_default(&config);
        let parsed: Config = toml::from_str(&rendered).expect("should parse back");
        assert_eq!(
            parsed.defaults.commit_prompt.as_deref(),
            Some("Use triple \"\"\" quotes in your prompt."),
        );
    }

    #[test]
    fn config_comment_uses_dynamic_keybinding_label() {
        let rendered = render_default_config();
        // The default binding for GenerateCommitMessage is Ctrl-g.
        assert!(
            rendered.contains("(Ctrl-g)"),
            "config comment should include the dynamic keybinding label"
        );
        assert!(
            !rendered.contains("(Ctrl+G)"),
            "config comment should NOT contain hardcoded Ctrl+G"
        );
    }

    #[test]
    fn default_claude_oneshot_uses_bare_and_no_tools() {
        let providers = default_provider_commands();
        let claude = &providers[0].1;
        assert!(
            claude.oneshot_args.contains(&"--bare".to_string()),
            "claude oneshot_args should include --bare"
        );
        assert!(
            claude.oneshot_args.contains(&"--tools".to_string()),
            "claude oneshot_args should include --tools flag"
        );
        // --tools is followed by an empty string to disable all tools
        let tools_idx = claude
            .oneshot_args
            .iter()
            .position(|a| a == "--tools")
            .unwrap();
        assert_eq!(
            claude.oneshot_args[tools_idx + 1],
            "",
            "--tools should be followed by empty string to disable tools"
        );
        assert!(
            claude.oneshot_args.contains(&"--max-turns".to_string()),
            "claude oneshot_args should include --max-turns"
        );
    }

    #[test]
    fn default_opencode_oneshot_uses_run_subcommand() {
        let providers = default_provider_commands();
        let opencode = providers.iter().find(|(n, _)| *n == "opencode").unwrap();
        let cfg = &opencode.1;
        assert_eq!(cfg.command, "opencode");
        assert_eq!(cfg.oneshot_args, vec!["run", "{prompt}"]);
        assert!(matches!(cfg.oneshot_output, OneshotOutput::Stdout));
        assert_eq!(
            cfg.resume_args,
            Some(vec![
                "--session".to_string(),
                "{provider_session_id}".to_string()
            ])
        );
        assert!(cfg.supports_session_resume());
    }

    #[test]
    fn default_provider_commands_excludes_retired_gemini() {
        let providers = default_provider_commands();
        assert!(
            providers.iter().all(|(name, _)| *name != "gemini"),
            "gemini was retired and must not ship as a default provider"
        );
    }

    #[test]
    fn default_copilot_oneshot_uses_prompt_flag_with_allow_all_tools() {
        let providers = default_provider_commands();
        let copilot = providers.iter().find(|(n, _)| *n == "copilot").unwrap();
        let cfg = &copilot.1;
        assert_eq!(cfg.command, "copilot");
        assert_eq!(
            cfg.oneshot_args,
            vec!["-p", "{prompt}", "--allow-all-tools"]
        );
        assert!(matches!(cfg.oneshot_output, OneshotOutput::Stdout));
        assert_eq!(cfg.resume_args, None);
        assert!(!cfg.supports_session_resume());
    }

    #[test]
    fn ensure_defaults_adds_opencode_and_copilot_but_not_retired_gemini() {
        let mut providers = ProvidersConfig {
            commands: indexmap::IndexMap::from([(
                "claude".to_string(),
                ProviderCommandConfig {
                    command: "claude".to_string(),
                    args: Vec::new(),
                    launch_modes: Default::default(),
                    resume_args: Some(vec!["--continue".to_string()]),
                    fork_args: None,
                    resume_wait_timeout_ms: None,
                    initial_prompt_args: None,
                    oneshot_args: vec!["-p".to_string(), "{prompt}".to_string()],
                    oneshot_output: OneshotOutput::Stdout,
                    install_hint: None,
                    forward_scroll: false,
                    session_discovery: None,
                },
            )]),
        };

        providers.ensure_defaults();

        assert!(
            providers.get("opencode").is_some(),
            "opencode should be added"
        );
        assert!(providers.get("codex").is_some(), "codex should be added");
        assert!(
            providers.get("copilot").is_some(),
            "copilot should be added"
        );
        assert!(
            providers.get("gemini").is_none(),
            "gemini was retired and must not be re-added by ensure_defaults"
        );
        assert_eq!(providers.get("opencode").unwrap().command, "opencode");
        assert_eq!(providers.get("copilot").unwrap().command, "copilot");
    }

    #[test]
    fn validate_keys_normalizes_bare_uppercase() {
        let mut keys = KeysConfig::default();
        keys.bindings
            .insert("quit".to_string(), vec!["P".to_string()]);
        // Should succeed — "P" is normalized to "shift-p" before parsing.
        assert!(
            validate_keys(&keys).is_ok(),
            "bare uppercase 'P' should be normalized to 'shift-p' and accepted"
        );
    }

    #[test]
    fn validate_keys_detects_conflict() {
        let mut keys = KeysConfig::default();
        // Bind the same key to two actions that share the Left scope.
        keys.bindings
            .insert("toggle_project".to_string(), vec!["x".to_string()]);
        keys.bindings
            .insert("new_agent".to_string(), vec!["x".to_string()]);
        let result = validate_keys(&keys);
        assert!(result.is_err(), "duplicate key in same scope should error");
        let msg = result.unwrap_err();
        assert!(
            msg.contains("conflicting"),
            "error should mention conflict: {msg}"
        );
        assert!(
            msg.contains("toggle_project"),
            "error should name first action: {msg}"
        );
        assert!(
            msg.contains("new_agent"),
            "error should name second action: {msg}"
        );
    }

    // ── MacrosConfig tests ────────────────────────────────────────

    #[test]
    fn macros_config_default_is_empty() {
        let config = MacrosConfig::default();
        assert!(config.entries.is_empty());
    }

    #[test]
    fn macros_config_entry_round_trip() {
        let toml_str = r#"
"Review" = { text = "review this code", surface = "agent" }
"#;
        let config: MacrosConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.entries.len(), 1);
        assert_eq!(config.entries["Review"].text, "review this code");
        assert_eq!(config.entries["Review"].surface, MacroSurface::Agent);
    }

    #[test]
    fn macros_config_multiple_entries() {
        let toml_str = r#"
"Explain" = { text = "explain what this function does", surface = "agent" }
"Review" = { text = "review this code for bugs", surface = "both" }
"Build" = { text = "cargo build", surface = "terminal" }
"#;
        let config: MacrosConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.entries.len(), 3);
        assert_eq!(
            config.entries["Explain"].text,
            "explain what this function does"
        );
        assert_eq!(config.entries["Explain"].surface, MacroSurface::Agent);
        assert_eq!(config.entries["Review"].surface, MacroSurface::Both);
        assert_eq!(config.entries["Build"].surface, MacroSurface::Terminal);
    }

    #[test]
    fn macros_config_entry_parses_starting_surface() {
        let toml_str = r#"
"Plan" = { text = "run the planning skill", surface = "starting", submit = true }
"#;
        let config: MacrosConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.entries["Plan"].surface, MacroSurface::Starting);
        assert!(config.entries["Plan"].submit);
    }

    #[test]
    fn macros_config_preserves_declaration_order() {
        // Names are deliberately non-alphabetical to verify we get declaration
        // order (IndexMap) rather than sorted order (BTreeMap).
        let toml_str = r#"
"Zebra" = { text = "z cmd", surface = "agent" }
"Alpha" = { text = "a cmd", surface = "terminal" }
"Middle" = { text = "m cmd", surface = "both" }
"#;
        let config: MacrosConfig = toml::from_str(toml_str).unwrap();
        let names: Vec<&str> = config.entries.keys().map(|s| s.as_str()).collect();
        assert_eq!(names, vec!["Zebra", "Alpha", "Middle"]);
    }

    #[test]
    fn macros_config_order_survives_serialize_round_trip() {
        let toml_str = r#"
"Zebra" = { text = "z cmd", surface = "agent" }
"Alpha" = { text = "a cmd", surface = "terminal" }
"Middle" = { text = "m cmd", surface = "both" }
"#;
        let config: MacrosConfig = toml::from_str(toml_str).unwrap();
        let serialized = toml::to_string(&config).unwrap();
        let round_tripped: MacrosConfig = toml::from_str(&serialized).unwrap();
        let names: Vec<&str> = round_tripped.entries.keys().map(|s| s.as_str()).collect();
        assert_eq!(names, vec!["Zebra", "Alpha", "Middle"]);
    }

    #[test]
    fn macros_config_insert_order_preserved() {
        let mut config = MacrosConfig::default();
        config.entries.insert(
            "Zulu".into(),
            MacroEntry {
                text: "z".into(),
                description: String::new(),
                surface: MacroSurface::Agent,
                submit: false,
                focus_on_launch: None,
                ask_name: false,
            },
        );
        config.entries.insert(
            "Alpha".into(),
            MacroEntry {
                text: "a".into(),
                description: String::new(),
                surface: MacroSurface::Agent,
                submit: false,
                focus_on_launch: None,
                ask_name: false,
            },
        );
        config.entries.insert(
            "Mike".into(),
            MacroEntry {
                text: "m".into(),
                description: String::new(),
                surface: MacroSurface::Agent,
                submit: false,
                focus_on_launch: None,
                ask_name: false,
            },
        );
        let names: Vec<&str> = config.entries.keys().map(|s| s.as_str()).collect();
        assert_eq!(names, vec!["Zulu", "Alpha", "Mike"]);
    }

    #[test]
    fn macros_surface_default_is_agent() {
        assert_eq!(MacroSurface::default(), MacroSurface::Agent);
    }

    #[test]
    fn macros_surface_next_cycles() {
        assert_eq!(MacroSurface::Agent.next(), MacroSurface::Terminal);
        assert_eq!(MacroSurface::Terminal.next(), MacroSurface::Both);
        assert_eq!(MacroSurface::Both.next(), MacroSurface::Starting);
        assert_eq!(MacroSurface::Starting.next(), MacroSurface::Agent);
    }

    #[test]
    fn macros_surface_prev_cycles() {
        assert_eq!(MacroSurface::Agent.prev(), MacroSurface::Starting);
        assert_eq!(MacroSurface::Starting.prev(), MacroSurface::Both);
        assert_eq!(MacroSurface::Both.prev(), MacroSurface::Terminal);
        assert_eq!(MacroSurface::Terminal.prev(), MacroSurface::Agent);
    }

    #[test]
    fn macros_config_entry_defaults_submit_to_false() {
        let toml_str = r#"
"Review" = { text = "review this code", surface = "agent" }
"#;
        let config: MacrosConfig = toml::from_str(toml_str).unwrap();
        assert!(!config.entries["Review"].submit);
    }

    #[test]
    fn macros_config_entry_defaults_description_to_empty() {
        let toml_str = r#"
"Review" = { text = "review this code", surface = "agent" }
"#;
        let config: MacrosConfig = toml::from_str(toml_str).unwrap();
        assert!(config.entries["Review"].description.is_empty());
    }

    #[test]
    fn macros_config_entry_parses_description() {
        let toml_str = r#"
"Review" = { text = "review this code", description = "Check the diff", surface = "agent" }
"#;
        let config: MacrosConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.entries["Review"].description, "Check the diff");
    }

    #[test]
    fn macros_surface_short_labels_are_compact() {
        assert_eq!(MacroSurface::Agent.short_label(), "agent");
        assert_eq!(MacroSurface::Terminal.short_label(), "terminal");
        assert_eq!(MacroSurface::Both.short_label(), "active");
        assert_eq!(MacroSurface::Starting.short_label(), "starting");
    }

    #[test]
    fn macros_config_entry_parses_submit() {
        let toml_str = r#"
"Review" = { text = "review this code", surface = "agent", submit = true }
"#;
        let config: MacrosConfig = toml::from_str(toml_str).unwrap();
        assert!(config.entries["Review"].submit);
    }

    #[test]
    fn macros_config_entry_defaults_focus_and_ask_name() {
        let toml_str = r#"
"Plan" = { text = "run the planning skill", surface = "starting" }
"#;
        let config: MacrosConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.entries["Plan"].focus_on_launch, None);
        assert!(!config.entries["Plan"].ask_name);
    }

    #[test]
    fn macros_config_entry_parses_focus_and_ask_name() {
        let toml_str = r#"
"Plan" = { text = "run the planning skill", surface = "starting", focus_on_launch = false, ask_name = true }
"#;
        let config: MacrosConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.entries["Plan"].focus_on_launch, Some(false));
        assert!(config.entries["Plan"].ask_name);
    }

    #[test]
    fn macros_config_entry_focus_and_ask_name_survive_round_trip() {
        let toml_str = r#"
"Plan" = { text = "run the planning skill", surface = "starting", focus_on_launch = true, ask_name = true }
"#;
        let config: MacrosConfig = toml::from_str(toml_str).unwrap();
        let serialized = toml::to_string(&config).unwrap();
        let round_tripped: MacrosConfig = toml::from_str(&serialized).unwrap();
        assert_eq!(round_tripped.entries["Plan"].focus_on_launch, Some(true));
        assert!(round_tripped.entries["Plan"].ask_name);
    }

    #[test]
    fn macros_config_entry_submit_survives_serialize_round_trip() {
        let toml_str = r#"
"Review" = { text = "review this code", surface = "agent", submit = true }
"#;
        let config: MacrosConfig = toml::from_str(toml_str).unwrap();
        let serialized = toml::to_string(&config).unwrap();
        let round_tripped: MacrosConfig = toml::from_str(&serialized).unwrap();
        assert!(round_tripped.entries["Review"].submit);
    }

    #[test]
    fn render_macros_config_empty() {
        let config = Config::default();
        let rendered = render_config_default(&config);
        assert!(rendered.contains("[macros]"));
        assert!(rendered.contains("# \"Review\" = { text = \"review this code"));
        assert!(rendered.contains("surface = \"agent\""));
        assert!(rendered.contains("submit = true"));
    }

    #[test]
    fn render_macros_config_with_entries() {
        let mut config = Config::default();
        config.macros.entries.insert(
            "Review".to_string(),
            MacroEntry {
                text: "hello world".to_string(),
                description: "Greet the agent".to_string(),
                surface: MacroSurface::Agent,
                submit: false,
                focus_on_launch: None,
                ask_name: false,
            },
        );
        config.macros.entries.insert(
            "Test".to_string(),
            MacroEntry {
                text: "foo bar".to_string(),
                description: String::new(),
                surface: MacroSurface::Terminal,
                submit: true,
                focus_on_launch: None,
                ask_name: false,
            },
        );
        let rendered = render_config_default(&config);
        assert!(rendered.contains(
            "\"Review\" = { text = \"hello world\", description = \"Greet the agent\", surface = \"agent\" }"
        ));
        assert!(
            rendered.contains(
                "\"Test\" = { text = \"foo bar\", surface = \"terminal\", submit = true }"
            )
        );
        config.macros.entries.insert(
            "Plan".to_string(),
            MacroEntry {
                text: "run the skill".to_string(),
                description: String::new(),
                surface: MacroSurface::Starting,
                submit: true,
                focus_on_launch: None,
                ask_name: false,
            },
        );
        let rendered = render_config_default(&config);
        assert!(rendered.contains(
            "\"Plan\" = { text = \"run the skill\", surface = \"starting\", submit = true }"
        ));
    }

    #[test]
    fn patch_macros_writes_and_removes_description() {
        let mut config = Config::default();
        config.macros.entries.insert(
            "Review".to_string(),
            MacroEntry {
                text: "review".to_string(),
                description: "Check the diff".to_string(),
                surface: MacroSurface::Agent,
                submit: false,
                focus_on_launch: None,
                ask_name: false,
            },
        );
        let mut doc: DocumentMut = "[macros]\n".parse().expect("doc");
        patch_macros(&mut doc, &config.macros);
        let rendered = doc.to_string();
        assert!(rendered.contains(
            "Review = { text = \"review\", description = \"Check the diff\", surface = \"agent\" }"
        ));

        config.macros.entries["Review"].description.clear();
        patch_macros(&mut doc, &config.macros);
        let rendered = doc.to_string();
        assert_eq!(
            rendered,
            "[macros]\nReview = { text = \"review\", surface = \"agent\" }\n"
        );
    }

    #[test]
    fn patch_macros_writes_and_removes_focus_and_ask_name() {
        let mut config = Config::default();
        config.macros.entries.insert(
            "Plan".to_string(),
            MacroEntry {
                text: "plan".to_string(),
                description: String::new(),
                surface: MacroSurface::Starting,
                submit: true,
                focus_on_launch: Some(true),
                ask_name: true,
            },
        );
        let mut doc: DocumentMut = "[macros]\n".parse().expect("doc");
        patch_macros(&mut doc, &config.macros);
        let rendered = doc.to_string();
        assert!(rendered.contains(
            "Plan = { text = \"plan\", surface = \"starting\", submit = true, focus_on_launch = true, ask_name = true }"
        ));

        config.macros.entries["Plan"].focus_on_launch = None;
        config.macros.entries["Plan"].ask_name = false;
        patch_macros(&mut doc, &config.macros);
        let rendered = doc.to_string();
        assert_eq!(
            rendered,
            "[macros]\nPlan = { text = \"plan\", surface = \"starting\", submit = true }\n"
        );
    }

    #[test]
    fn render_macros_config_documents_focus_and_ask_name() {
        let rendered = render_config_default(&Config::default());
        assert!(rendered.contains("focus_on_launch = true"));
        assert!(rendered.contains("ask_name = true"));
    }

    #[test]
    fn patch_macros_writes_and_removes_submit() {
        let mut config = Config::default();
        config.macros.entries.insert(
            "Review".to_string(),
            MacroEntry {
                text: "review".to_string(),
                description: String::new(),
                surface: MacroSurface::Agent,
                submit: true,
                focus_on_launch: None,
                ask_name: false,
            },
        );
        let mut doc: DocumentMut = "[macros]\n".parse().expect("doc");
        patch_macros(&mut doc, &config.macros);
        let rendered = doc.to_string();
        assert!(
            rendered.contains("Review = { text = \"review\", surface = \"agent\", submit = true }")
        );

        config.macros.entries["Review"].submit = false;
        patch_macros(&mut doc, &config.macros);
        let rendered = doc.to_string();
        assert_eq!(
            rendered,
            "[macros]\nReview = { text = \"review\", surface = \"agent\" }\n"
        );
    }

    #[test]
    fn macro_focus_on_launch_defaults_to_false() {
        assert!(!Config::default().ui.macro_focus_on_launch);
        assert!(!UiConfig::default().macro_focus_on_launch);
    }

    #[test]
    fn render_ui_config_documents_macro_focus_on_launch() {
        let rendered = render_config_default(&Config::default());
        assert!(rendered.contains("macro_focus_on_launch = false"));
    }

    #[test]
    fn render_macros_config_escapes_special_chars() {
        let mut config = Config::default();
        config.macros.entries.insert(
            "Multi".to_string(),
            MacroEntry {
                text: "line1\nline2".to_string(),
                description: String::new(),
                surface: MacroSurface::Both,
                submit: false,
                focus_on_launch: None,
                ask_name: false,
            },
        );
        let rendered = render_config_default(&config);
        assert!(rendered.contains("\"Multi\" = { text = \"line1\\nline2\", surface = \"both\" }"));
    }

    #[test]
    fn save_config_preserves_user_comments() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let config_path = dir.path().join("config.toml");

        // Write a config with a user comment.
        let initial = "\
# My custom note about this config
[ui]
left_width_pct = 20
right_width_pct = 23
terminal_pane_height_pct = 35
staged_pane_height_pct = 50
commit_pane_height_pct = 40
agent_scrollback_lines = 10000
branch_sync_interval = 30
show_diff_line_numbers = false
github_integration = true

[logging]
level = \"info\"
path = \"yvo.log\"

[defaults]
provider = \"claude\"

[editor]
default = \"cursor\"

[keys]
show_terminal_keys = true

[terminal]
command = \"/bin/sh\"
args = [\"-l\"]
";
        fs::write(&config_path, initial).expect("write initial");

        // Modify a value and save.
        let mut config = Config::default();
        config.ui.left_width_pct = 25;
        let bindings = crate::keybindings::RuntimeBindings::from_keys_config(&config.keys);
        save_config(&config_path, &config, &bindings).expect("save");

        let saved = fs::read_to_string(&config_path).expect("read back");
        // The user comment must still be present.
        assert!(
            saved.contains("# My custom note about this config"),
            "user comment was lost: {saved}"
        );
        // The value must be updated.
        assert!(
            saved.contains("left_width_pct = 25"),
            "value not updated: {saved}"
        );
    }

    #[test]
    fn save_config_round_trips_values() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let config_path = dir.path().join("config.toml");

        // Start from canonical default.
        let default_body = render_default_config();
        fs::write(&config_path, &default_body).expect("write");

        // Modify and save.
        let mut config: Config = toml::from_str(&default_body).expect("parse");
        config.ui.right_width_pct = 30;
        config.ui.auto_reopen_agents = true;
        config.defaults.pull_before_creating_agent_by_default = false;
        config.editor.default = "zed".to_string();
        config.agent_control.enabled = false;
        config.agent_control.allow_unregistered_repos = false;
        let bindings = crate::keybindings::RuntimeBindings::from_keys_config(&config.keys);
        save_config(&config_path, &config, &bindings).expect("save");

        // Re-read and verify values round-tripped.
        let saved = fs::read_to_string(&config_path).expect("read");
        let reloaded: Config = toml::from_str(&saved).expect("parse saved");
        assert_eq!(reloaded.ui.right_width_pct, 30);
        assert!(reloaded.ui.auto_reopen_agents);
        assert!(!reloaded.defaults.pull_before_creating_agent_by_default);
        assert_eq!(reloaded.editor.default, "zed");
        assert!(!reloaded.agent_control.enabled);
        assert!(!reloaded.agent_control.allow_unregistered_repos);
    }

    #[test]
    fn save_config_round_trips_initial_prompt_args() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let config_path = dir.path().join("config.toml");
        fs::write(&config_path, render_default_config()).expect("write");

        let mut config: Config = toml::from_str(&render_default_config()).expect("parse");
        config
            .providers
            .commands
            .get_mut("claude")
            .expect("claude")
            .initial_prompt_args = Some(vec!["--initial".to_string(), "{prompt}".to_string()]);
        let bindings = crate::keybindings::RuntimeBindings::from_keys_config(&config.keys);
        save_config(&config_path, &config, &bindings).expect("save");

        let reloaded: Config =
            toml::from_str(&fs::read_to_string(&config_path).expect("read")).expect("parse saved");
        assert_eq!(
            reloaded
                .providers
                .get("claude")
                .expect("claude")
                .initial_prompt_args,
            Some(vec!["--initial".to_string(), "{prompt}".to_string()])
        );

        config
            .providers
            .commands
            .get_mut("claude")
            .expect("claude")
            .initial_prompt_args = None;
        save_config(&config_path, &config, &bindings).expect("save again");

        let saved = fs::read_to_string(&config_path).expect("read");
        assert!(
            !saved.contains("initial_prompt_args = [\"--initial\""),
            "setting None must remove the stale key: {saved}"
        );
    }

    #[test]
    fn save_config_writes_session_discovery_table() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let config_path = dir.path().join("config.toml");
        fs::write(
            &config_path,
            r#"
[providers.opencode]
command = "opencode"
"#,
        )
        .expect("write");

        let config = Config::default();
        let bindings = crate::keybindings::RuntimeBindings::from_keys_config(&config.keys);
        save_config(&config_path, &config, &bindings).expect("save");

        let saved = fs::read_to_string(&config_path).expect("read");
        assert!(
            saved.contains("[providers.opencode.session_discovery]"),
            "session discovery table missing: {saved}"
        );
        let reloaded: Config = toml::from_str(&saved).expect("parse saved");
        assert!(
            reloaded
                .providers
                .get("opencode")
                .unwrap()
                .session_discovery
                .is_some()
        );
    }

    #[test]
    fn save_config_removes_stale_session_discovery_keys_when_strategy_changes() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let config_path = dir.path().join("config.toml");
        fs::write(&config_path, render_default_config()).expect("write");

        let mut config: Config = toml::from_str(&render_default_config()).expect("parse");
        config
            .providers
            .commands
            .get_mut("opencode")
            .unwrap()
            .session_discovery = Some(SessionDiscoveryConfig::Json(JsonSessionDiscoveryConfig {
            roots: vec!["/tmp/sessions".to_string()],
            ..Default::default()
        }));
        let bindings = crate::keybindings::RuntimeBindings::from_keys_config(&config.keys);
        save_config(&config_path, &config, &bindings).expect("save");

        let saved = fs::read_to_string(&config_path).expect("read");
        let opencode_block = saved
            .split("[providers.opencode.session_discovery]")
            .nth(1)
            .expect("opencode discovery block");
        assert!(opencode_block.contains("strategy = \"json\""));
        assert!(opencode_block.contains("roots = [\"/tmp/sessions\"]"));
        assert!(!opencode_block.contains("databases ="));
        assert!(!opencode_block.contains("tables ="));
    }

    #[test]
    fn save_config_replaces_inline_session_discovery_with_table() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let config_path = dir.path().join("config.toml");
        fs::write(
            &config_path,
            r#"
[providers.opencode]
command = "opencode"
session_discovery = { strategy = "json", roots = ["/tmp/sessions"] }
"#,
        )
        .expect("write");

        let config: Config =
            toml::from_str(&fs::read_to_string(&config_path).unwrap()).expect("parse initial");
        let bindings = crate::keybindings::RuntimeBindings::from_keys_config(&config.keys);
        save_config(&config_path, &config, &bindings).expect("save");

        let saved = fs::read_to_string(&config_path).expect("read");
        assert!(saved.contains("[providers.opencode.session_discovery]"));
        assert!(!saved.contains("session_discovery = {"));
        let reloaded: Config = toml::from_str(&saved).expect("parse saved");
        assert!(matches!(
            reloaded
                .providers
                .get("opencode")
                .unwrap()
                .session_discovery
                .as_ref()
                .unwrap(),
            SessionDiscoveryConfig::Json(_)
        ));
    }

    // ── expand_path tests ────────────────────────────────────────────────

    #[test]
    fn expand_path_absolute_unchanged() {
        assert_eq!(
            expand_path("/absolute/path").as_deref(),
            Some("/absolute/path")
        );
    }

    #[test]
    fn expand_path_tilde() {
        let home = home::home_dir().expect("home dir");
        let result = expand_path("~/projects/foo").unwrap();
        assert_eq!(result, format!("{}/projects/foo", home.display()));
    }

    #[test]
    fn expand_path_bare_tilde() {
        let home = home::home_dir().expect("home dir");
        assert_eq!(expand_path("~").unwrap(), home.to_string_lossy());
    }

    #[test]
    fn expand_path_dollar_var() {
        // SAFETY: test-only env manipulation; tests are run with --test-threads=1
        // or use unique variable names to avoid races.
        unsafe { std::env::set_var("YVO_TEST_VAR_1", "/test/value") };
        let result = expand_path("$YVO_TEST_VAR_1/subdir").unwrap();
        assert_eq!(result, "/test/value/subdir");
        unsafe { std::env::remove_var("YVO_TEST_VAR_1") };
    }

    #[test]
    fn expand_path_braced_var() {
        unsafe { std::env::set_var("YVO_TEST_VAR_2", "/braced") };
        let result = expand_path("${YVO_TEST_VAR_2}/sub").unwrap();
        assert_eq!(result, "/braced/sub");
        unsafe { std::env::remove_var("YVO_TEST_VAR_2") };
    }

    #[test]
    fn expand_path_unresolved_var_kept_literal() {
        // Unresolved var is preserved literally; if the overall path is still
        // absolute the function succeeds (the path just won't exist on disk).
        let result = expand_path("/prefix/$NONEXISTENT_YVO_VAR_999/suffix");
        assert_eq!(
            result.as_deref(),
            Some("/prefix/$NONEXISTENT_YVO_VAR_999/suffix")
        );
    }

    #[test]
    fn expand_path_rejects_relative() {
        assert!(expand_path("relative/path").is_none());
    }

    #[test]
    fn expand_path_rejects_dotdot_relative() {
        assert!(expand_path("../relative/path").is_none());
    }

    #[test]
    fn expand_path_rejects_traversal() {
        unsafe { std::env::set_var("YVO_TEST_VAR_3", "/safe") };
        assert!(expand_path("$YVO_TEST_VAR_3/../etc/passwd").is_none());
        unsafe { std::env::remove_var("YVO_TEST_VAR_3") };
    }

    #[test]
    fn expand_path_rejects_command_substitution() {
        assert!(expand_path("$(whoami)/foo").is_none());
    }

    #[test]
    fn expand_path_rejects_tilde_user() {
        // `~otheruser/foo` is not supported.
        assert!(expand_path("~otheruser/foo").is_none());
    }

    #[test]
    fn expand_path_rejects_empty_var_name() {
        assert!(expand_path("$/foo").is_none());
    }

    #[test]
    fn expand_path_rejects_empty_braced_var_name() {
        assert!(expand_path("${}/foo").is_none());
    }

    #[test]
    fn project_env_lines_parse_and_expand() {
        unsafe { std::env::set_var("YVO_TEST_PROJECT_ENV_SOURCE", "secret") };
        let env = parse_project_env_lines("EDITOR=true\nAPI_KEY=${YVO_TEST_PROJECT_ENV_SOURCE}")
            .expect("parse env");
        let resolved = resolve_project_env(&env).expect("resolve env");
        assert!(resolved.contains(&("EDITOR".to_string(), "true".to_string())));
        assert!(resolved.contains(&("API_KEY".to_string(), "secret".to_string())));
        unsafe { std::env::remove_var("YVO_TEST_PROJECT_ENV_SOURCE") };
    }

    #[test]
    fn project_env_lines_reject_invalid_names_and_expansions() {
        assert!(parse_project_env_lines("1BAD=value").is_err());
        assert!(parse_project_env_lines("GOOD=${}").is_err());
        assert!(parse_project_env_lines("MISSING_EQUALS").is_err());
    }

    #[test]
    fn agent_env_merges_global_and_project_with_project_override() {
        let global = BTreeMap::from([
            ("EDITOR".to_string(), "true".to_string()),
            ("API_KEY".to_string(), "global".to_string()),
        ]);
        let project = BTreeMap::from([("API_KEY".to_string(), "project".to_string())]);

        let resolved = resolve_agent_env(&global, &project).expect("resolve env");

        assert!(resolved.contains(&("EDITOR".to_string(), "true".to_string())));
        assert!(resolved.contains(&("API_KEY".to_string(), "project".to_string())));
        assert!(!resolved.contains(&("API_KEY".to_string(), "global".to_string())));
    }

    #[test]
    fn rendered_default_config_documents_global_env() {
        let rendered = render_default_config();

        assert!(rendered.contains("[env]"));
        assert!(rendered.contains("# EDITOR = \"true\""));
        assert!(rendered.contains("# API_KEY = \"${FOOBAR_API_KEY}\""));
    }

    #[test]
    fn stock_providers_define_build_launch_modes() {
        let config = Config::default();
        let opencode = config.providers.get("opencode").expect("opencode");
        assert_eq!(
            opencode
                .launch_mode_args(Some("build"))
                .map(|args| args.to_vec()),
            Some(Vec::new())
        );
        assert!(
            !opencode.has_launch_mode("plan"),
            "OpenCode v2 selects plan through opencode.json, not a CLI flag"
        );
        assert!(
            config
                .providers
                .get("claude")
                .unwrap()
                .has_launch_mode("plan")
        );
        assert!(
            config
                .providers
                .get("codex")
                .unwrap()
                .has_launch_mode("build")
        );
    }

    #[test]
    fn delegated_agent_mode_defaults_to_build() {
        assert_eq!(
            Config::default().orchestration.delegated_agent_mode,
            "build"
        );
        assert!(Config::default().orchestration.orchestrator_mode.is_empty());
    }

    #[test]
    fn launch_mode_args_compose_between_base_and_resume_args() {
        let cfg = ProviderCommandConfig {
            command: "example".to_string(),
            args: vec!["--model".to_string(), "m".to_string()],
            launch_modes: provider_launch_modes(&[("build", &["--mode", "build"])]),
            resume_args: Some(vec!["--resume".to_string()]),
            ..Default::default()
        };

        assert_eq!(
            cfg.interactive_args_with_mode(false, None, Some("build")),
            ["--model", "m", "--mode", "build"]
        );
        assert_eq!(
            cfg.interactive_args_with_mode(true, None, Some("build")),
            ["--model", "m", "--mode", "build", "--resume"]
        );
        assert_eq!(
            cfg.interactive_args_with_mode(true, None, Some("none")),
            ["--model", "m", "--resume"]
        );
        assert_eq!(
            cfg.interactive_args_with_mode(false, None, Some("missing")),
            ["--model", "m"]
        );
    }

    #[test]
    fn launch_mode_names_are_validated() {
        assert!(is_valid_launch_mode_name("build"));
        assert!(is_valid_launch_mode_name("read_only"));
        assert!(is_valid_launch_mode_name("none"));
        assert!(!is_valid_launch_mode_name(""));
        assert!(!is_valid_launch_mode_name("build mode"));
        assert!(!is_valid_launch_mode_name("build/plan"));
    }

    #[test]
    fn rendered_provider_config_includes_launch_modes() {
        let mut rendered = String::new();
        render_provider_config(&mut rendered, "opencode", &stock_opencode());

        assert!(rendered.contains("[providers.opencode.launch_modes]"));
        assert!(rendered.contains("build = []"));
        assert!(!rendered.contains("--agent"));
    }

    #[test]
    fn ensure_config_writes_stock_launch_modes_to_an_existing_provider() {
        use tempfile::tempdir;
        let tmp = tempdir().expect("tempdir");
        let paths = YvoPaths {
            config_path: tmp.path().join("config.toml"),
            sessions_db_path: tmp.path().join("sessions.sqlite3"),
            worktrees_root: tmp.path().join("worktrees"),
            control_socket_path: tmp.path().to_path_buf().join("yvo.sock"),
            lock_path: tmp.path().join("yvo.lock"),
            root: tmp.path().to_path_buf(),
        };
        let mut stock = stock_opencode();
        stock.launch_modes.clear();
        let mut rendered = String::new();
        render_provider_config(&mut rendered, "opencode", &stock);
        std::fs::write(&paths.config_path, rendered).expect("seed provider");

        ensure_config(&paths).expect("load config");

        let saved = std::fs::read_to_string(&paths.config_path).expect("read config");
        assert!(saved.contains("# Named launch profiles."));
        assert!(saved.contains("[providers.opencode.launch_modes]"));
        assert!(saved.contains("build = []"));
        assert!(!saved.contains("--agent"));
    }

    #[test]
    fn ensure_config_writes_initial_prompt_args_and_launch_modes_together() {
        use tempfile::tempdir;
        let tmp = tempdir().expect("tempdir");
        let paths = YvoPaths {
            config_path: tmp.path().join("config.toml"),
            sessions_db_path: tmp.path().join("sessions.sqlite3"),
            worktrees_root: tmp.path().join("worktrees"),
            control_socket_path: tmp.path().to_path_buf().join("yvo.sock"),
            lock_path: tmp.path().join("yvo.lock"),
            root: tmp.path().to_path_buf(),
        };
        let mut stock = stock_opencode();
        stock.launch_modes.clear();
        stock.initial_prompt_args = None;
        let mut rendered = String::new();
        render_provider_config(&mut rendered, "opencode", &stock);
        std::fs::write(&paths.config_path, rendered).expect("seed legacy provider");

        ensure_config(&paths).expect("load config");

        let saved = std::fs::read_to_string(&paths.config_path).expect("read config");
        assert!(saved.contains("[providers.opencode.launch_modes]"));
        assert!(saved.contains("initial_prompt_args = []"));
        let loaded: Config = toml::from_str(&saved).expect("parse saved config");
        let opencode = loaded.providers.get("opencode").expect("opencode");
        assert_eq!(opencode.initial_prompt_args, Some(Vec::new()));
        assert_eq!(opencode.launch_modes, stock_opencode().launch_modes);
    }

    #[test]
    fn ensure_config_repairs_unsafe_stock_opencode_initial_prompt_args() {
        use tempfile::tempdir;
        let tmp = tempdir().expect("tempdir");
        let paths = YvoPaths {
            config_path: tmp.path().join("config.toml"),
            sessions_db_path: tmp.path().join("sessions.sqlite3"),
            worktrees_root: tmp.path().join("worktrees"),
            control_socket_path: tmp.path().to_path_buf().join("yvo.sock"),
            lock_path: tmp.path().join("yvo.lock"),
            root: tmp.path().to_path_buf(),
        };
        let mut stock = stock_opencode();
        stock.initial_prompt_args = Some(unsafe_stock_opencode_initial_prompt_args());
        let mut rendered = String::new();
        render_provider_config(&mut rendered, "opencode", &stock);
        std::fs::write(&paths.config_path, rendered).expect("seed unsafe provider");

        ensure_config(&paths).expect("load config");

        let saved = std::fs::read_to_string(&paths.config_path).expect("read config");
        assert!(saved.contains("initial_prompt_args = []"));
        assert!(!saved.contains("initial_prompt_args = [\"--prompt\""));
        let loaded: Config = toml::from_str(&saved).expect("parse saved config");
        assert_eq!(
            loaded
                .providers
                .get("opencode")
                .expect("opencode")
                .initial_prompt_args,
            Some(Vec::new())
        );
    }

    #[test]
    fn ensure_stock_launch_modes_backfills_an_untouched_provider() {
        let mut rendered = String::new();
        render_provider_config(&mut rendered, "opencode", &stock_opencode());
        let mut doc: DocumentMut = rendered.parse().expect("parse provider");
        doc["providers"]["opencode"]
            .as_table_mut()
            .expect("opencode table")
            .remove("launch_modes");

        assert!(ensure_stock_launch_modes(&mut doc));
        assert!(doc["providers"]["opencode"]["launch_modes"].is_table());
    }

    #[test]
    fn ensure_stock_launch_modes_leaves_a_customized_provider_alone() {
        let mut doc: DocumentMut = r#"
            [providers.opencode]
            command = "opencode"
            args = ["--custom"]
        "#
        .parse()
        .expect("parse custom provider");

        assert!(!ensure_stock_launch_modes(&mut doc));
        assert!(doc["providers"]["opencode"].get("launch_modes").is_none());
    }

    #[test]
    fn repair_opencode_launch_modes_rewrites_the_buggy_stock_profiles() {
        let mut doc: DocumentMut = r#"
            [providers.opencode]
            command = "opencode"
            args = []

            [providers.opencode.launch_modes]
            build = ["--agent", "build"]
            plan = ["--agent", "plan"]
        "#
        .parse()
        .expect("parse buggy stock");

        assert!(repair_opencode_launch_modes(&mut doc));

        let modes = doc["providers"]["opencode"]["launch_modes"]
            .as_table()
            .expect("launch modes");
        assert!(modes.get("plan").is_none());
        assert_eq!(
            modes
                .get("build")
                .and_then(|item| item.as_array())
                .map(|args| args.len()),
            Some(0)
        );
    }

    #[test]
    fn repair_opencode_launch_modes_leaves_customized_profiles_alone() {
        let mut doc: DocumentMut = r#"
            [providers.opencode]
            command = "opencode"
            args = []

            [providers.opencode.launch_modes]
            build = ["--agent", "build"]
            plan = ["--agent", "plan"]
            review = ["--agent", "review"]
        "#
        .parse()
        .expect("parse customized profiles");

        assert!(!repair_opencode_launch_modes(&mut doc));
        assert!(
            doc["providers"]["opencode"]["launch_modes"]
                .as_table()
                .expect("launch modes")
                .get("review")
                .is_some()
        );
    }

    #[test]
    fn ensure_config_repairs_broken_stock_opencode_launch_modes() {
        use tempfile::tempdir;
        let tmp = tempdir().expect("tempdir");
        let paths = YvoPaths {
            config_path: tmp.path().join("config.toml"),
            sessions_db_path: tmp.path().join("sessions.sqlite3"),
            worktrees_root: tmp.path().join("worktrees"),
            control_socket_path: tmp.path().to_path_buf().join("yvo.sock"),
            lock_path: tmp.path().join("yvo.lock"),
            root: tmp.path().to_path_buf(),
        };
        let mut rendered = String::new();
        render_provider_config(&mut rendered, "opencode", &stock_opencode());
        let rendered = rendered.replace(
            "build = []\n",
            "build = [\"--agent\", \"build\"]\nplan = [\"--agent\", \"plan\"]\n",
        );
        std::fs::write(&paths.config_path, rendered).expect("seed buggy config");

        ensure_config(&paths).expect("load config");

        let saved = std::fs::read_to_string(&paths.config_path).expect("read config");
        assert!(saved.contains("build = []"));
        assert!(!saved.contains("--agent"));
        assert!(!saved.contains("plan ="));
    }

    #[test]
    fn render_launch_modes_quotes_non_bare_keys() {
        let modes = BTreeMap::from([("read only".to_string(), vec!["--read".to_string()])]);
        let mut rendered = String::new();
        render_launch_modes_config(&mut rendered, "example", &modes);

        assert!(rendered.contains("\"read only\" = [\"--read\"]"));
    }

    #[test]
    fn patch_providers_preserves_launch_mode_comments() {
        let mut doc: DocumentMut = r#"
            [providers.example]
            command = "example"
            args = []

            # This comment documents the launch profiles.
            [providers.example.launch_modes]
            # Keep the build note.
            build = ["--old"]
        "#
        .parse()
        .expect("parse provider");

        let mut providers = ProvidersConfig::default();
        providers.commands.insert(
            "example".to_string(),
            ProviderCommandConfig {
                command: "example".to_string(),
                launch_modes: provider_launch_modes(&[("build", &["--new"])]),
                ..Default::default()
            },
        );
        patch_providers(&mut doc, &providers);

        let rendered = doc.to_string();
        assert!(rendered.contains("# This comment documents the launch profiles."));
        assert!(rendered.contains("# Keep the build note."));
        assert!(rendered.contains("--new"));
        assert!(!rendered.contains("--old"));
    }

    #[test]
    fn patch_providers_removes_stale_launch_mode_keys() {
        let mut doc: DocumentMut = r#"
            [providers.example]
            command = "example"
            args = []

            [providers.example.launch_modes]
            old = ["--old"]
        "#
        .parse()
        .expect("parse provider");

        let mut providers = ProvidersConfig::default();
        providers.commands.insert(
            "example".to_string(),
            ProviderCommandConfig {
                command: "example".to_string(),
                launch_modes: provider_launch_modes(&[("build", &["--build"])]),
                ..Default::default()
            },
        );
        patch_providers(&mut doc, &providers);

        let table = doc["providers"]["example"]["launch_modes"]
            .as_table()
            .expect("launch_modes table");
        assert!(table.get("build").is_some());
        assert!(table.get("old").is_none());
    }
}
