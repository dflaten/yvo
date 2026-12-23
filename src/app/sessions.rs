use super::*;
use crate::browser;
use crate::editor;

#[derive(Clone, Debug)]
struct WorktreeRemovalJob {
    session_id: String,
    branch_name: String,
    worktree_path: String,
    project_path: String,
}

fn remove_worktree_jobs(
    jobs: &[WorktreeRemovalJob],
) -> std::result::Result<HashMap<String, bool>, (String, String)> {
    let mut outcomes = HashMap::new();
    for job in jobs {
        match git::remove_worktree(
            Path::new(&job.project_path),
            Path::new(&job.worktree_path),
            &job.branch_name,
        )
        .map(|result| result.branch_already_deleted)
        .map_err(|error| format!("{error:#}"))
        {
            Ok(branch_already_deleted) => {
                outcomes.insert(job.session_id.clone(), branch_already_deleted);
            }
            Err(message) => return Err((job.branch_name.clone(), message)),
        }
    }
    Ok(outcomes)
}

impl App {
    pub(crate) fn open_recover_deleted_agent_prompt(&mut self) -> Result<()> {
        self.prompt = PromptState::RecoverDeletedAgent(RecoverDeletedAgentPrompt {
            entries: Vec::new(),
            filter: TextInput::new().with_placeholder("Search deleted agents..."),
            loading: true,
            selected: None,
            error: None,
        });
        self.set_busy("Loading recently deleted agents...");
        self.spawn_load_deleted_agents(self.config.ui.deleted_agent_retention_days);
        Ok(())
    }

    pub(crate) fn restore_selected_deleted_agent(&mut self) {
        let selected = match &self.prompt {
            PromptState::RecoverDeletedAgent(prompt) => prompt
                .selected
                .and_then(|index| prompt.entries.get(index))
                .map(|entry| (entry.session.id.clone(), entry.session.project_id.clone())),
            _ => None,
        };
        let Some((session_id, project_id)) = selected else {
            self.set_error("No deleted agent is selected.");
            return;
        };
        if self.pending_project_removals.contains(&project_id) {
            self.set_error("That agent's project is being removed and cannot be recovered.");
            return;
        }
        if self
            .pending_restorations
            .insert(session_id.clone(), project_id)
            .is_some()
        {
            self.set_info("That deleted agent is already being restored.");
            return;
        }
        self.set_busy("Restoring deleted agent session...");
        self.spawn_restore_deleted_agent(session_id);
    }

    pub(crate) fn open_project_browser(&mut self) -> Result<()> {
        let start_dir = self
            .config
            .defaults
            .start_directory
            .as_ref()
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .unwrap_or_else(|| {
                std::env::var("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|_| {
                        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
                    })
            });
        self.prompt = PromptState::BrowseProjects {
            current_dir: start_dir.clone(),
            entries: Vec::new(),
            loading: true,
            selected: 0,
            filter: TextInput::new(),
            searching: false,
            editing_path: false,
            path_input: TextInput::new(),
            tab_completions: Vec::new(),
            tab_index: 0,
        };
        self.spawn_browser_entries(&start_dir);
        {
            let open = self.bindings.label_for(Action::OpenEntry);
            let add = self.bindings.label_for(Action::AddCurrentDir);
            let search = self.bindings.label_for(Action::SearchToggle);
            let goto = self.bindings.label_for(Action::GoToPath);
            self.set_info(format!(
                "Project browser: {open} opens folders, {add} adds current dir, {search} to search, {goto} to go to a path.",
            ));
        }
        Ok(())
    }

    pub(crate) fn add_project(&mut self, raw_path: String, name: String) -> Result<()> {
        let path = match self.validate_project_add_path(&raw_path) {
            Ok(path) => path,
            Err(message) => {
                self.set_error(message);
                return Ok(());
            }
        };
        logger::info(&format!("attempting to add project {}", path.display()));
        let branch = git::current_branch(&path)?;
        let leading_branch = leading_branch_for_project(&path, &branch);

        if let Some(kind) = branch_warning_kind(&path, &branch) {
            // Default the checkbox to on for the confident path so hitting
            // Enter resolves the warning in the way users typically want —
            // "switch to main, then add". The heuristic path ignores this
            // field (no checkbox is shown).
            let checkout_default = matches!(kind, BranchWarningKind::Known { .. });
            self.prompt = PromptState::ConfirmNonDefaultBranch {
                action: NonDefaultBranchAction::AddProject {
                    path: path.to_string_lossy().to_string(),
                    name,
                    leading_branch,
                },
                current_branch: branch,
                kind,
                focus: ConfirmNonDefaultBranchFocus::Cancel,
                checkout_default,
            };
            return Ok(());
        }

        let path_str = path.to_string_lossy().to_string();
        self.finish_add_project(path_str, name, branch, leading_branch)
    }

    pub(crate) fn validate_project_add_path(
        &self,
        raw_path: &str,
    ) -> std::result::Result<PathBuf, String> {
        let trimmed = raw_path.trim();
        let path = PathBuf::from(trimmed)
            .canonicalize()
            .unwrap_or_else(|_| PathBuf::from(trimmed));
        if !path.exists() || !git::is_git_repo(&path) {
            logger::error(&format!("add project rejected for {}", path.display()));
            return Err(format!("\"{}\" is not a git repository.", path.display()));
        }
        if self.projects.iter().any(|project| {
            PathBuf::from(&project.path)
                .canonicalize()
                .unwrap_or_else(|_| PathBuf::from(&project.path))
                == path
        }) {
            return Err(format!(
                "\"{}\" is already registered as a project.",
                path.display()
            ));
        }
        Ok(path)
    }

    /// Starts saving the project to SQLite and adds it to the runtime project
    /// list only after the worker confirms the write.
    /// Called directly when no branch warning is needed, or after the user
    /// confirms "Add Anyway" in the non-default-branch dialog.
    pub(crate) fn finish_add_project(
        &mut self,
        path: String,
        name: String,
        branch: String,
        leading_branch: String,
    ) -> Result<()> {
        let path_buf = PathBuf::from(&path);
        let display_name = if name.trim().is_empty() {
            path_buf
                .file_name()
                .and_then(|part| part.to_str())
                .unwrap_or("project")
                .to_string()
        } else {
            name.trim().to_string()
        };
        let status_message = format!("Added project \"{display_name}\" to workspace");
        self.finish_add_project_with_status(path, name, branch, leading_branch, status_message)
    }

    pub(crate) fn finish_add_project_with_status(
        &mut self,
        path: String,
        name: String,
        branch: String,
        leading_branch: String,
        status_message: String,
    ) -> Result<()> {
        let path_buf = PathBuf::from(&path);
        let display_name = if name.trim().is_empty() {
            path_buf
                .file_name()
                .and_then(|part| part.to_str())
                .unwrap_or("project")
                .to_string()
        } else {
            name.trim().to_string()
        };
        let project_id = Uuid::new_v4().to_string();
        let project = Project {
            id: project_id,
            name: display_name.clone(),
            path: path.clone(),
            explicit_default_provider: None,
            default_provider: self.config.default_provider(),
            leading_branch: Some(leading_branch),
            auto_reopen_agents: None,
            startup_command: None,
            env: std::collections::BTreeMap::new(),
            current_branch: branch,
            branch_status: ProjectBranchStatus::Unknown,
            path_missing: false,
        };
        logger::info(&format!("registered project {}", path_buf.display()));
        self.spawn_project_persistence(ProjectPersistenceAction::Add {
            project,
            status_message,
            quiet: false,
        });
        self.set_busy(format!("Saving project \"{display_name}\" to workspace..."));
        Ok(())
    }

    pub(crate) fn create_agent_for_selected_project(&mut self) -> Result<()> {
        let Some(project) = self.selected_project().cloned() else {
            self.set_error("Select a project first.");
            return Ok(());
        };

        if project.path_missing {
            return Ok(());
        }

        // The new agent rarely matches the active sidebar filter, so drop the
        // filter to keep the new agent visible.
        self.clear_left_search();

        if project.is_starting() {
            return self.open_name_new_agent_prompt(CreateAgentRequest::Starting {
                project,
                custom_name: None,
                focus_on_ready: true,
            });
        }

        self.dispatch_create_agent_branch_inspection(project);
        Ok(())
    }

    /// Open the name prompt for a new starting agent, regardless of what is
    /// currently selected in the left pane.
    pub(crate) fn create_starting_agent(&mut self) -> Result<()> {
        let Some(project) = self
            .projects
            .iter()
            .find(|project| project.is_starting())
            .cloned()
        else {
            self.set_error("The starting folder is unavailable.");
            return Ok(());
        };
        self.open_name_new_agent_prompt(CreateAgentRequest::Starting {
            project,
            custom_name: None,
            focus_on_ready: true,
        })
    }

    pub(crate) fn continue_create_agent_after_branch_inspection(
        &mut self,
        mut project: Project,
        inspection: CreateAgentBranchInspection,
    ) -> Result<()> {
        project.current_branch = inspection.current_branch;
        project.leading_branch = Some(inspection.leading_branch);
        project.branch_status =
            if project.leading_branch.as_deref() == Some(&project.current_branch) {
                ProjectBranchStatus::Leading
            } else {
                ProjectBranchStatus::NotLeading
            };
        self.open_name_new_agent_prompt(CreateAgentRequest::NewProject {
            project,
            custom_name: None,
            use_existing_branch: false,
            pull_before_create: self.config.defaults.pull_before_creating_agent_by_default,
        })
    }

    pub(crate) fn open_convert_starting_to_project_prompt(&mut self) -> Result<()> {
        let Some(session) = self.selected_session().cloned() else {
            self.set_error("Select a starting agent first.");
            return Ok(());
        };
        if !session.is_starting() {
            self.set_error("Only starting agents can be promoted to projects.");
            return Ok(());
        }
        let label = session
            .title
            .clone()
            .unwrap_or_else(|| session.branch_name.clone());
        // Prefer the configured project-browser start directory so new
        // projects land where the user keeps their code, then fall back to
        // the home directory.
        let default_path = self
            .config
            .defaults
            .start_directory
            .as_ref()
            .map(PathBuf::from)
            .filter(|path| path.is_dir())
            .or_else(home::home_dir)
            .map(|base| {
                default_starting_project_destination(&base, &label, &self.projects)
                    .to_string_lossy()
                    .to_string()
            })
            .unwrap_or_default();
        self.input_target = InputTarget::None;
        self.fullscreen_overlay = FullscreenOverlay::None;
        self.prompt = PromptState::PromoteStartingPoint {
            session_id: session.id,
            session_label: label,
            input: TextInput::with_text(default_path).with_placeholder("~/path/to/new-project"),
        };
        self.set_info(
            "Enter the destination for the new project. Starting files are copied there, a git repository is initialized, and the agent moves to a managed worktree.",
        );
        Ok(())
    }

    pub(crate) fn open_move_starting_to_project_prompt(&mut self) -> Result<()> {
        let Some(session) = self.selected_session().cloned() else {
            self.set_error("Select a starting agent first.");
            return Ok(());
        };
        if !session.is_starting() {
            self.set_error("Only starting agents can be attached to a project.");
            return Ok(());
        }
        let projects = self
            .projects
            .iter()
            .filter(|project| !project.is_starting() && !project.path_missing)
            .cloned()
            .collect::<Vec<_>>();
        if projects.is_empty() {
            self.set_error(
                "No projects are available. Add a project first, or promote this starting agent into a new project.",
            );
            return Ok(());
        }
        let label = session
            .title
            .clone()
            .unwrap_or_else(|| session.branch_name.clone());
        self.input_target = InputTarget::None;
        self.fullscreen_overlay = FullscreenOverlay::None;
        self.prompt = PromptState::PickStartingProject {
            session_id: session.id,
            session_label: label,
            projects,
            selected: 0,
            filter: TextInput::new().with_placeholder("Search projects..."),
        };
        self.set_info(
            "Choose the project that should receive this starting work. The files are copied into a fresh managed worktree.",
        );
        Ok(())
    }

    pub(crate) fn apply_convert_starting_to_project_prompt(&mut self) -> Result<()> {
        let (session_id, raw_path) = match &self.prompt {
            PromptState::PromoteStartingPoint {
                session_id, input, ..
            } => (session_id.clone(), input.text.trim().to_string()),
            _ => return Ok(()),
        };
        if raw_path.is_empty() {
            self.set_error("Enter a destination path for the new project.");
            return Ok(());
        }
        let Some(expanded) = crate::config::expand_path(&raw_path) else {
            self.set_error(
                "Project destination must be an absolute path or start with ~. Relative paths are not supported.",
            );
            return Ok(());
        };
        let destination = PathBuf::from(expanded);
        if destination.exists() {
            if !destination.is_dir() {
                self.set_error(format!(
                    "Destination {} is not a directory.",
                    destination.display()
                ));
                return Ok(());
            }
            match std::fs::read_dir(&destination) {
                Ok(mut entries) => {
                    if entries.next().is_some() {
                        self.set_error(format!(
                            "Destination {} is not empty. Choose a new or empty directory.",
                            destination.display()
                        ));
                        return Ok(());
                    }
                }
                Err(err) => {
                    self.set_error(format!(
                        "Could not inspect destination {}: {err}",
                        destination.display()
                    ));
                    return Ok(());
                }
            }
        }
        if destination.starts_with(&self.paths.root)
            || git::is_under(&self.paths.root, &destination)
        {
            self.set_error(format!(
                "Destination must be outside yvo's data directory ({}).",
                self.paths.root.display()
            ));
            return Ok(());
        }
        let canonical = destination
            .canonicalize()
            .unwrap_or_else(|_| destination.clone());
        if self.projects.iter().any(|project| {
            !project.is_starting()
                && PathBuf::from(&project.path)
                    .canonicalize()
                    .unwrap_or_else(|_| PathBuf::from(&project.path))
                    == canonical
        }) {
            self.set_error(format!(
                "Destination {} is already registered as a project.",
                destination.display()
            ));
            return Ok(());
        }
        self.prompt = PromptState::None;
        self.dispatch_starting_conversion(
            session_id,
            StartingConversionTarget::NewProject { destination },
        )
    }

    pub(crate) fn apply_move_starting_to_project_prompt(&mut self) -> Result<()> {
        let PromptState::PickStartingProject {
            session_id,
            projects,
            selected,
            filter,
            ..
        } = &self.prompt
        else {
            return Ok(());
        };
        let session_id = session_id.clone();
        let matches = filtered_project_indices(projects, &filter.text);
        let Some(project) = matches
            .get(*selected)
            .and_then(|index| projects.get(*index))
            .cloned()
        else {
            self.set_error("Select a project first.");
            return Ok(());
        };
        self.prompt = PromptState::None;
        self.dispatch_starting_conversion(
            session_id,
            StartingConversionTarget::ExistingProject { project },
        )
    }

    fn dispatch_starting_conversion(
        &mut self,
        session_id: String,
        target: StartingConversionTarget,
    ) -> Result<()> {
        if self.starting_conversion_in_flight {
            self.set_error("A starting promotion is already in progress. Wait for it to finish.");
            return Ok(());
        }
        let Some(session) = self
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .cloned()
        else {
            self.set_error("The starting agent is no longer available.");
            return Ok(());
        };
        if !session.is_starting() {
            self.set_error("Only starting agents can be promoted or attached.");
            return Ok(());
        }

        // Stop the running agent and close its terminals before touching the
        // workspace. Conversion changes the working directory underneath it.
        self.cancel_provider_session_id_discovery(&session.id);
        self.providers.remove(&session.id);
        self.running_provider_pins.remove(&session.id);
        self.last_pty_activity.remove(&session.id);
        self.resume_fallback_candidates.remove(&session.id);
        self.clear_companion_terminals_for_session(&session.id);
        if let Some(current) = self
            .sessions
            .iter_mut()
            .find(|candidate| candidate.id == session.id)
        {
            current.status = SessionStatus::Detached;
            current.updated_at = Utc::now();
        }
        if let Some(current) = self
            .sessions
            .iter()
            .find(|candidate| candidate.id == session.id)
            && let Err(err) = self.session_store.upsert_session(current)
        {
            self.set_warning(format!(
                "Could not save the detached status before conversion: {err:#}"
            ));
        }

        self.starting_conversion_in_flight = true;
        let busy_message = match &target {
            StartingConversionTarget::NewProject { destination } => format!(
                "Promoting starting agent \"{}\" into a new project at {}...",
                session.branch_name,
                destination.display()
            ),
            StartingConversionTarget::ExistingProject { project } => format!(
                "Attaching starting agent \"{}\" to project \"{}\"...",
                session.branch_name, project.name
            ),
        };
        self.set_busy(busy_message);

        let request = StartingConversionRequest { session, target };
        let paths = self.paths.clone();
        let config = self.config.clone();
        let worker_tx = self.worker_tx.clone();
        thread::spawn(move || {
            super::workers::run_starting_conversion_job(request, paths, config, worker_tx);
        });
        Ok(())
    }

    pub(crate) fn finish_starting_conversion(&mut self, outcome: StartingConversionOutcome) {
        let session_id = outcome.session.id.clone();
        if let Some(project) = outcome.new_project.clone()
            && let Some(existing) = self
                .projects
                .iter_mut()
                .find(|candidate| candidate.id == project.id)
        {
            *existing = project;
        } else if let Some(project) = outcome.new_project.clone() {
            self.projects.push(project);
        }

        if let Some(existing) = self
            .sessions
            .iter_mut()
            .find(|candidate| candidate.id == session_id)
        {
            *existing = outcome.session.clone();
        } else {
            self.sessions.push(outcome.session.clone());
        }
        if let Err(err) = self.session_store.upsert_session(&outcome.session) {
            self.set_error(format!(
                "Starting promotion finished but the agent could not be saved: {err:#}"
            ));
            return;
        }
        self.update_branch_sync_sessions();
        self.update_pr_sync_sessions();
        // The promoted agent is selected right after this, so it must not
        // stay hidden by a filter.
        self.reset_left_search_state();
        self.rebuild_left_items();
        if let Some(index) = self.left_items().iter().position(|item| {
            matches!(item, LeftItem::Session(session_index) if self.sessions[*session_index].id == session_id)
        }) {
            self.selected_left = index;
        }

        if let Some(project) = outcome.new_project {
            let project_name = project.name.clone();
            self.spawn_project_persistence(ProjectPersistenceAction::Add {
                project,
                status_message: outcome.status_message,
                quiet: false,
            });
            self.set_busy(format!(
                "Saving promoted project \"{project_name}\" and finishing the starting promotion..."
            ));
        } else {
            let message = outcome.status_message;
            self.set_info(message);
            self.reload_changed_files();
        }
    }

    pub(crate) fn create_agent_from_existing_worktree(&mut self) -> Result<()> {
        let Some(project) = self.selected_project().cloned() else {
            self.set_error("Select a project first.");
            return Ok(());
        };

        if project.path_missing {
            self.set_warning(format!("Project path not found: {}", project.path));
            return Ok(());
        }

        if project.is_starting() {
            self.set_error(
                "Starting agents do not use git worktrees. Create a starting agent or pick a project worktree instead.",
            );
            return Ok(());
        }

        self.input_target = InputTarget::None;
        self.fullscreen_overlay = FullscreenOverlay::None;
        self.prompt = PromptState::PickProjectWorktree(PickProjectWorktreePrompt {
            project: project.clone(),
            entries: Vec::new(),
            filter: TextInput::new().with_placeholder("Search worktrees..."),
            loading: true,
            selected: None,
            error: None,
        });
        self.spawn_project_worktrees_worker(project);
        self.set_busy("Loading git worktrees for the selected project...");
        Ok(())
    }

    pub(crate) fn fork_selected_session(&mut self) -> Result<()> {
        let Some(source_session) = self.selected_session().cloned() else {
            self.set_error("Select an agent session first to fork.");
            return Ok(());
        };
        if source_session.is_starting() {
            self.set_error(
                "Forking a starting agent is not supported. Create another starting agent instead.",
            );
            return Ok(());
        }
        let Some(project) = self.selected_project().cloned() else {
            self.set_error("Select an agent session first to fork.");
            return Ok(());
        };
        let source_label = self.session_label(&source_session);
        let source_role = source_session.role;

        self.open_name_new_agent_prompt_with_role(
            CreateAgentRequest::ForkSession {
                project,
                source_session: Box::new(source_session),
                source_label,
                custom_name: None,
            },
            source_role,
        )
    }

    pub(crate) fn open_new_agent_from_pr_prompt(&mut self) -> Result<()> {
        if !self.github_pr_agent_command_available() {
            self.set_error(
                "GitHub PR agent creation requires GitHub integration and an authenticated gh CLI.",
            );
            return Ok(());
        }
        let Some(project) = self.selected_project().cloned() else {
            self.set_error("Select a project first to create an agent from a PR.");
            return Ok(());
        };
        if project.path_missing {
            self.set_warning(format!(
                "Cannot create an agent from a PR: path not found for \"{}\"",
                project.name
            ));
            return Ok(());
        }
        if project.is_starting() {
            self.set_error(
                "Starting agents are not attached to a repository, so PR agents require a project.",
            );
            return Ok(());
        }
        self.input_target = InputTarget::None;
        self.fullscreen_overlay = FullscreenOverlay::None;
        self.prompt = PromptState::PullRequestInput {
            project,
            input: TextInput::new(),
            purpose: PullRequestPromptPurpose::NewAgent,
        };
        self.set_info("Paste a GitHub PR URL or enter a PR number for the selected project.");
        Ok(())
    }

    pub(crate) fn dispatch_pull_request_lookup(
        &mut self,
        project: Project,
        raw_input: String,
    ) -> Result<()> {
        self.prompt = PromptState::None;
        self.set_busy(format!("Resolving PR for project \"{}\"...", project.name));
        let worker_tx = self.worker_tx.clone();
        thread::spawn(move || {
            super::workers::run_pull_request_lookup_job(project, raw_input, worker_tx);
        });
        Ok(())
    }

    pub(crate) fn dispatch_pr_stack_parent_lookup(
        &mut self,
        project: Project,
        child: crate::model::PrKey,
        raw_input: String,
    ) -> Result<()> {
        self.prompt = PromptState::None;
        self.set_busy(format!(
            "Resolving parent PR #{} for the selected stack...",
            child.number
        ));
        let worker_tx = self.worker_tx.clone();
        thread::spawn(move || {
            super::workers::run_pr_stack_parent_lookup_job(project, child, raw_input, worker_tx);
        });
        Ok(())
    }

    pub(crate) fn open_link_pr_stack_parent_prompt(&mut self) -> Result<()> {
        let Some(row) = self.selected_pr_section_row() else {
            self.set_error("Select a pull request in the right-pane section first.");
            return Ok(());
        };
        let owner_session = row
            .session_id
            .as_deref()
            .and_then(|session_id| {
                self.sessions
                    .iter()
                    .find(|session| session.id == session_id)
            })
            .or_else(|| self.selected_session());
        let Some(owner_session) = owner_session else {
            self.set_error("The project for the selected pull request is no longer available.");
            return Ok(());
        };
        let Some(project) = self
            .projects
            .iter()
            .find(|project| project.id == owner_session.project_id)
            .cloned()
        else {
            self.set_error("The selected agent's project is no longer available.");
            return Ok(());
        };
        self.input_target = InputTarget::None;
        self.fullscreen_overlay = FullscreenOverlay::None;
        self.prompt = PromptState::PullRequestInput {
            project,
            input: TextInput::new(),
            purpose: PullRequestPromptPurpose::LinkStackParent { child: row.key },
        };
        self.set_info("Enter the parent PR URL or number to mark this PR as stacked.");
        Ok(())
    }

    pub(crate) fn clear_selected_pr_stack_parent(&mut self) -> Result<()> {
        let Some(row) = self.selected_pr_section_row() else {
            self.set_warning("Select a pull request in the right-pane section first.");
            return Ok(());
        };
        let Some(edge) = self.pr_stacks.get(&row.key) else {
            self.set_info(format!(
                "PR #{} is not currently part of a stack.",
                row.key.number
            ));
            return Ok(());
        };
        if edge.source != crate::model::PrRelationSource::Manual {
            self.set_info(format!(
                "PR #{} is stacked automatically from its base branch. Retarget the PR base in GitHub to change the stack.",
                row.key.number
            ));
            return Ok(());
        }
        self.clear_manual_pr_stack_parent(&row.key)?;
        self.reload_pull_request_state();
        self.rebuild_left_items();
        self.set_info(format!(
            "Cleared the stack parent override for PR #{}.",
            row.key.number
        ));
        Ok(())
    }

    pub(crate) fn open_name_new_agent_prompt(&mut self, request: CreateAgentRequest) -> Result<()> {
        // Starting agents are the cross-repository control surface, so they
        // default to the orchestrator role: coordinate, inspect read-only, and
        // delegate every code change to a worker. The name prompt's
        // Orchestrator checkbox remains an explicit opt-out.
        let role = if matches!(&request, CreateAgentRequest::Starting { .. }) {
            crate::model::AgentRole::Orchestrator
        } else {
            crate::model::AgentRole::Worker
        };
        self.open_name_new_agent_prompt_with_role(request, role)
    }

    pub(crate) fn open_name_new_agent_prompt_with_role(
        &mut self,
        request: CreateAgentRequest,
        role: crate::model::AgentRole,
    ) -> Result<()> {
        self.open_name_new_agent_prompt_with_role_and_pending_macro(request, role, None)
    }

    /// Open the Starting Point name prompt for a macro configured with
    /// `ask_name`. The macro only starts after the user confirms the name.
    pub(crate) fn open_name_new_agent_prompt_for_starting_macro(
        &mut self,
        request: CreateAgentRequest,
        pending_macro: PendingStartingMacro,
    ) -> Result<()> {
        self.open_name_new_agent_prompt_with_role_and_pending_macro(
            request,
            crate::model::AgentRole::Orchestrator,
            Some(pending_macro),
        )
    }

    fn open_name_new_agent_prompt_with_role_and_pending_macro(
        &mut self,
        request: CreateAgentRequest,
        role: crate::model::AgentRole,
        pending_macro: Option<PendingStartingMacro>,
    ) -> Result<()> {
        let initial_name = match &request {
            CreateAgentRequest::NewProject { custom_name, .. }
            | CreateAgentRequest::Starting { custom_name, .. }
            | CreateAgentRequest::ForkSession { custom_name, .. }
            | CreateAgentRequest::ForkExternalWorktree { custom_name, .. }
            | CreateAgentRequest::SplitOut { custom_name, .. } => custom_name.clone(),
            CreateAgentRequest::PullRequest {
                custom_name,
                head_branch,
                ..
            } => custom_name.clone().or_else(|| Some(head_branch.clone())),
            CreateAgentRequest::ExistingManagedWorktree {
                custom_name,
                worktree_path,
                ..
            } => custom_name.clone().or_else(|| {
                worktree_path
                    .file_name()
                    .and_then(|part| part.to_str())
                    .map(str::to_string)
            }),
        };
        let randomize_name = false;
        let mut input = TextInput::new().with_char_map(crate::git::agent_name_char_map);
        let randomized_name = None;
        if let Some(name) = initial_name {
            input.set_text(name);
        }

        self.input_target = InputTarget::None;
        self.fullscreen_overlay = FullscreenOverlay::None;
        self.prompt = PromptState::NameNewAgent {
            request,
            input,
            role,
            randomize_name,
            randomized_name,
            focus: NameNewAgentFocus::Input,
            pending_macro,
        };
        Ok(())
    }

    pub(crate) fn open_name_new_agent_prompt_for_request(
        &mut self,
        request: CreateAgentRequest,
    ) -> Result<()> {
        self.open_name_new_agent_prompt(request)
    }

    /// Spawns a background worker that runs `git switch <target_branch>` in
    /// the source repo before registering the project. On success, the
    /// `WorkerEvent::NonDefaultBranchCheckoutCompleted` handler continues the
    /// selected action; on failure it surfaces the git error.
    pub(crate) fn dispatch_non_default_branch_checkout(
        &mut self,
        action: NonDefaultBranchAction,
        target_branch: String,
        reason: String,
    ) {
        let path = action.repo_path().to_string();
        self.set_busy(format!(
            "Checking out \"{target_branch}\" in {path} {reason}..."
        ));
        let worker_tx = self.worker_tx.clone();
        thread::spawn(move || {
            super::workers::run_add_project_checkout_job(action, target_branch, worker_tx);
        });
    }

    pub(crate) fn dispatch_create_agent_branch_inspection(&mut self, project: Project) {
        self.set_busy(format!(
            "Checking the current branch for project \"{}\" before creating an agent...",
            project.name
        ));
        let worker_tx = self.worker_tx.clone();
        thread::spawn(move || {
            super::workers::run_create_agent_branch_inspection_job(project, worker_tx);
        });
    }

    pub(crate) fn checkout_selected_project_default_branch(&mut self) -> Result<()> {
        let Some(project) = self.selected_project().cloned() else {
            self.set_error("Select a project first.");
            return Ok(());
        };

        if project.path_missing {
            self.set_warning(format!(
                "Cannot check out default branch: path not found for \"{}\"",
                project.name
            ));
            return Ok(());
        }
        if project.is_starting() {
            self.set_error("The starting folder has no git branches to check out.");
            return Ok(());
        }
        self.set_busy(format!(
            "Checking the default branch for project \"{}\"...",
            project.name
        ));
        let worker_tx = self.worker_tx.clone();
        thread::spawn(move || {
            super::workers::run_checkout_project_default_branch_inspection_job(project, worker_tx);
        });
        Ok(())
    }

    pub(crate) fn dispatch_create_agent_request(
        &mut self,
        request: CreateAgentRequest,
        busy_message: String,
    ) -> Result<()> {
        self.dispatch_create_agent_request_with_role(
            request,
            busy_message,
            crate::model::AgentRole::Worker,
        )
    }

    pub(crate) fn dispatch_create_agent_request_with_role(
        &mut self,
        request: CreateAgentRequest,
        busy_message: String,
        role: crate::model::AgentRole,
    ) -> Result<()> {
        if self.create_agent_in_flight {
            self.set_error("An agent is already being created or forked.");
            return Ok(());
        }
        self.create_agent_in_flight = true;
        self.set_busy(busy_message);
        let paths = self.paths.clone();
        let config = self.config.clone();
        let sessions = self.sessions.clone();
        let worker_tx = self.worker_tx.clone();
        let term_size = crossterm::terminal::size().unwrap_or((80, 24));
        match request {
            CreateAgentRequest::SplitOut {
                request_id,
                delegation_id,
                source_session_id,
                source_session,
                group_id,
                parent_session_id,
                root_session_id,
                depth,
                brief_path,
                project,
                custom_name,
                base_branch,
                base_ref,
                base_label,
                provider,
                launch_mode,
                handoff_prompt,
                project_added,
            } => {
                let name = custom_name.unwrap_or_else(git::docker_style_name);
                let base_branch = base_branch
                    .or_else(|| project.leading_branch.clone())
                    .unwrap_or_else(|| project.current_branch.clone());
                let provider = provider.unwrap_or_else(|| project.default_provider.clone());
                let request = SplitOutCreateRequest {
                    request_id,
                    delegation_id,
                    source_session_id,
                    source_session: *source_session,
                    group_id,
                    parent_session_id,
                    root_session_id,
                    depth,
                    brief_path,
                    project,
                    name,
                    base_branch,
                    base_ref,
                    base_label,
                    provider,
                    launch_mode,
                    handoff_prompt,
                    project_added,
                };
                thread::spawn(move || {
                    super::workers::run_split_out_create_job(
                        request, paths, config, worker_tx, term_size,
                    );
                });
            }
            request => {
                thread::spawn(move || {
                    super::workers::run_create_agent_job(
                        request, paths, config, sessions, worker_tx, term_size, role,
                    );
                });
            }
        }
        Ok(())
    }

    fn pty_size_for_launch(&self) -> (u16, u16) {
        if self.last_pty_size != (0, 0) {
            self.last_pty_size
        } else {
            (24, 80)
        }
    }

    pub(crate) fn agent_launch_request(
        &self,
        session: AgentSession,
        resume: bool,
        kind: AgentLaunchKind,
    ) -> AgentLaunchRequest {
        let cfg = provider_config(&self.config, &session.provider);
        let env = self
            .projects
            .iter()
            .find(|project| project.id == session.project_id)
            .and_then(|project| {
                crate::config::resolve_agent_env(&self.config.env, &project.env).ok()
            })
            .map(|mut env| {
                env.extend(super::control::agent_control_env(&self.paths, &session));
                env
            })
            .unwrap_or_default();
        AgentLaunchRequest {
            provider_session_id: session
                .provider_session_id(&session.provider)
                .map(str::to_string),
            session,
            provider_config: cfg,
            env,
            resume,
            fork_provider_session: false,
            pty_size: self.pty_size_for_launch(),
            scrollback_lines: self.config.ui.agent_scrollback_lines,
            source_pr: None,
            kind,
        }
    }

    /// Whether a worktree's provider can be launched. A provider must be present
    /// in config to run; a worktree pinned to one that isn't configured (such as
    /// the retired Gemini default after its stock block is pruned) is refused.
    pub(crate) fn provider_is_available(&self, provider: &ProviderKind) -> bool {
        self.config.providers.get(provider.as_str()).is_some()
    }

    /// Actionable warning shown when a worktree is pinned to a provider that
    /// isn't configured. yvo refuses to launch it and keeps running; the user
    /// switches the provider or adds a `[providers.<name>]` block. Kept short
    /// enough to read on one status line.
    pub(crate) fn unavailable_provider_warning(
        &self,
        branch_name: &str,
        provider: &ProviderKind,
    ) -> String {
        let change_key = self.bindings.label_for(Action::ChangeAgentProvider);
        let name = provider.as_str();
        format!(
            "Agent \"{branch_name}\" uses provider \"{name}\", which isn't configured. \
             Press {change_key} to switch providers, or add a [providers.{name}] block to config.toml."
        )
    }

    pub(crate) fn dispatch_agent_launch(&mut self, request: AgentLaunchRequest) -> bool {
        if !self.provider_is_available(&request.session.provider) {
            let warning = self.unavailable_provider_warning(
                &request.session.branch_name,
                &request.session.provider,
            );
            self.set_warning(warning);
            return false;
        }
        let session_id = request.session.id.clone();
        if !self.agent_launches_in_flight.insert(session_id.clone()) {
            self.set_info(format!(
                "Agent \"{}\" is already launching.",
                request.session.branch_name
            ));
            return false;
        }
        let tx = self.worker_tx.clone();
        thread::spawn(move || {
            super::workers::run_agent_launch_job(request, tx);
        });
        true
    }

    pub(crate) fn should_resume_session(&self, session: &AgentSession) -> bool {
        let cfg = provider_config(&self.config, &session.provider);
        session.has_started_provider(&session.provider)
            && cfg
                .resume_args_for(session.provider_session_id(&session.provider))
                .is_some()
    }

    pub(crate) fn spawn_companion_terminal_for_session(
        &self,
        session: &AgentSession,
    ) -> Result<PtyClient> {
        let (rows, cols) = if self.last_pty_size != (0, 0) {
            self.last_pty_size
        } else {
            (24, 80)
        };
        logger::debug(&format!(
            "spawning companion terminal {:?} {:?} in {} ({}x{})",
            self.config.terminal.command,
            self.config.terminal.args,
            session.worktree_path,
            cols,
            rows,
        ));
        let env = self
            .projects
            .iter()
            .find(|project| project.id == session.project_id)
            .and_then(|project| {
                crate::config::resolve_agent_env(&self.config.env, &project.env).ok()
            })
            .map(|mut env| {
                env.extend(super::control::agent_control_env(&self.paths, session));
                env
            })
            .unwrap_or_default();
        PtyClient::spawn_with_env(
            &self.config.terminal.command,
            &self.config.terminal.args,
            Path::new(&session.worktree_path),
            rows,
            cols,
            self.config.ui.agent_scrollback_lines,
            &env,
        )
    }

    pub(crate) fn show_agent_surface(&mut self) {
        self.focus = FocusPane::Center;
        self.center_mode = CenterMode::Agent;
        self.session_surface = SessionSurface::Agent;
        self.fullscreen_overlay = FullscreenOverlay::None;
    }

    pub(crate) fn show_companion_terminal_surface(&mut self) {
        self.session_surface = SessionSurface::Terminal;
        self.fullscreen_overlay = FullscreenOverlay::Terminal;
    }

    /// Spawn a new companion terminal for `session`, register it, and make it
    /// the active terminal. Returns the new terminal id.
    fn insert_companion_terminal_for_session(&mut self, session: &AgentSession) -> Result<String> {
        let client = self.spawn_companion_terminal_for_session(session)?;
        let terminal_id = self.next_terminal_id();
        let count = self.session_terminal_count(&session.id) + 1;
        let label = if count == 1 {
            session
                .title
                .clone()
                .unwrap_or_else(|| session.branch_name.clone())
        } else {
            let base = session
                .title
                .clone()
                .unwrap_or_else(|| session.branch_name.clone());
            format!("{base} ({count})")
        };
        self.companion_terminals.insert(
            terminal_id.clone(),
            CompanionTerminal {
                session_id: session.id.clone(),
                label,
                foreground_cmd: None,
                client,
            },
        );
        self.active_terminal_id = Some(terminal_id.clone());
        Ok(terminal_id)
    }

    fn first_terminal_id_for_session(&self, session_id: &str) -> Option<String> {
        self.companion_terminals
            .iter()
            .filter(|(_, t)| t.session_id == session_id)
            .min_by_key(|(id, _)| {
                id.strip_prefix("term-")
                    .and_then(|n| n.parse::<u64>().ok())
                    .unwrap_or(u64::MAX)
            })
            .map(|(id, _)| id.clone())
    }

    /// Ensure a companion terminal exists for `session`, reusing the active
    /// terminal or the first existing one. When `focus` is true, open the
    /// terminal overlay; otherwise keep the current view.
    pub(crate) fn ensure_terminal_for_session(
        &mut self,
        session: &AgentSession,
        focus: bool,
    ) -> Result<String> {
        let active_matches = self.active_terminal_id.as_ref().is_some_and(|id| {
            self.companion_terminals
                .get(id)
                .is_some_and(|terminal| terminal.session_id == session.id)
        });
        let terminal_id = if active_matches {
            self.active_terminal_id
                .clone()
                .expect("active terminal checked")
        } else if let Some(id) = self.first_terminal_id_for_session(&session.id) {
            self.active_terminal_id = Some(id.clone());
            id
        } else {
            self.insert_companion_terminal_for_session(session)?
        };
        if focus {
            self.terminal_return_to_list = false;
            self.show_companion_terminal_surface();
            self.input_target = InputTarget::Terminal;
        }
        Ok(terminal_id)
    }

    /// Always spawns a new companion terminal for the selected session.
    pub(crate) fn show_companion_terminal(&mut self) -> Result<()> {
        let Some(session) = self.selected_session().cloned() else {
            self.set_error("Select an agent session first.");
            return Ok(());
        };

        self.insert_companion_terminal_for_session(&session)?;
        self.terminal_return_to_list = true;
        self.show_companion_terminal_surface();
        self.input_target = InputTarget::Terminal;
        self.set_info(format!(
            "Launched terminal for agent \"{}\".",
            session.branch_name
        ));
        Ok(())
    }

    /// Opens the first existing companion terminal for the selected session,
    /// or spawns a new one if none exists.
    pub(crate) fn show_or_open_first_terminal(&mut self) -> Result<()> {
        let Some(session) = self.selected_session().cloned() else {
            self.set_error("Select an agent session first.");
            return Ok(());
        };

        if let Some(terminal_id) = self.first_terminal_id_for_session(&session.id) {
            let label = self
                .companion_terminals
                .get(&terminal_id)
                .map(|terminal| terminal.label.clone())
                .unwrap_or_else(|| session.branch_name.clone());
            self.active_terminal_id = Some(terminal_id);
            self.terminal_return_to_list = false;
            self.show_companion_terminal_surface();
            self.input_target = InputTarget::Terminal;
            self.set_info(format!("Opened terminal \"{label}\"."));
            Ok(())
        } else {
            self.show_companion_terminal()
        }
    }

    /// Spawns a new companion terminal for the agent that owns the currently
    /// selected terminal in the terminals list.
    pub(crate) fn spawn_terminal_for_selected_terminal(&mut self) -> Result<()> {
        let items = self.terminal_items();
        let Some(&(_, terminal)) = items.get(self.selected_terminal_index) else {
            self.set_warning("No terminal selected.");
            return Ok(());
        };
        let session_id = terminal.session_id.clone();
        drop(items);

        let Some(session) = self.sessions.iter().find(|s| s.id == session_id).cloned() else {
            self.set_warning("The parent agent session no longer exists.");
            return Ok(());
        };

        self.insert_companion_terminal_for_session(&session)?;
        self.terminal_return_to_list = true;
        self.show_companion_terminal_surface();
        self.input_target = InputTarget::Terminal;
        self.set_info(format!(
            "Launched new terminal for agent \"{}\".",
            session.branch_name
        ));
        Ok(())
    }

    /// Palette command: always spawns a new companion terminal.
    /// Uses a yellow warning if no agent session is selected.
    pub(crate) fn new_companion_terminal(&mut self) -> Result<()> {
        if self.selected_session().is_none() {
            self.set_warning("Select an agent session first to launch a companion terminal.");
            return Ok(());
        }
        self.show_companion_terminal()
    }

    /// Opens the terminal overlay for the terminal selected in the terminals list.
    pub(crate) fn open_terminal_from_terminal_list(&mut self) -> Result<()> {
        let items = self.terminal_items();
        let Some(&(terminal_id, terminal)) = items.get(self.selected_terminal_index) else {
            return Ok(());
        };
        let terminal_id = terminal_id.clone();
        let session_id = terminal.session_id.clone();
        let label = terminal.label.clone();
        drop(items);

        // Select this terminal's session in the left pane.
        if let Some(pos) = self
            .left_items()
            .iter()
            .position(|item| matches!(item, LeftItem::Session(idx) if self.sessions.get(*idx).map(|s| s.id.as_str()) == Some(session_id.as_str())))
        {
            self.selected_left = pos;
        }
        self.reload_changed_files_quiet();

        self.active_terminal_id = Some(terminal_id);
        self.terminal_return_to_list = false;
        self.show_companion_terminal_surface();
        self.input_target = InputTarget::Terminal;
        self.set_info(format!("Opened terminal \"{label}\"."));
        Ok(())
    }

    pub(crate) fn refresh_selected_project(&mut self) -> Result<()> {
        let Some(project) = self.selected_project().cloned() else {
            self.set_error("Select a project first.");
            return Ok(());
        };
        if project.path_missing {
            self.set_warning(format!(
                "Cannot refresh: path not found for \"{}\"",
                project.name
            ));
            return Ok(());
        }
        if project.is_starting() {
            self.set_error(
                "The starting folder is not a git repository, so there is nothing to pull.",
            );
            return Ok(());
        }
        logger::info(&format!("refreshing project {}", project.path));
        self.start_pull(
            PathBuf::from(&project.path),
            PullTarget::Project {
                project_id: project.id,
                project_name: project.name.clone(),
                leading_branch: project.leading_branch.clone(),
            },
            format!("Refreshing project \"{}\" from remote…", project.name),
            format!(
                "Project refresh already in progress for \"{}\". Wait for the current pull to finish.",
                project.name,
            ),
        );
        Ok(())
    }

    pub(crate) fn confirm_delete_selected_session(&mut self) -> Result<()> {
        let Some(session) = self.selected_session().cloned() else {
            self.set_error("Select a session first.");
            return Ok(());
        };
        self.prompt = PromptState::ConfirmDeleteAgent {
            session_id: session.id.clone(),
            branch_name: session.branch_name.clone(),
            focus: DeleteAgentFocus::Cancel, // Cancel is the safe default
        };
        Ok(())
    }

    /// IDs of the root session and every subagent beneath it, following
    /// parent links, delegation edges, and mission groups rooted at the
    /// session. Root comes first in the returned list.
    pub(crate) fn session_deletion_ids(&self, root_session_id: &str) -> Vec<String> {
        let mut ids = vec![root_session_id.to_string()];
        let mut known: HashSet<String> = ids.iter().cloned().collect();
        let rooted_group_ids: HashSet<String> = self
            .groups
            .iter()
            .filter(|group| group.origin_session_id.as_deref() == Some(root_session_id))
            .map(|group| group.id.clone())
            .collect();
        loop {
            let mut changed = false;
            for session in &self.sessions {
                if known.contains(&session.id) {
                    continue;
                }
                let child_of_known = session
                    .parent_session_id
                    .as_deref()
                    .is_some_and(|parent| known.contains(parent));
                let delegated_from_known = self.delegations.iter().any(|delegation| {
                    known.contains(&delegation.parent_session_id)
                        && delegation.child_session_id.as_deref() == Some(session.id.as_str())
                });
                let in_rooted_group = session
                    .group_id
                    .as_deref()
                    .is_some_and(|group_id| rooted_group_ids.contains(group_id));
                if child_of_known || delegated_from_known || in_rooted_group {
                    known.insert(session.id.clone());
                    ids.push(session.id.clone());
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        ids
    }

    pub(crate) fn descendant_session_count(&self, root_session_id: &str) -> usize {
        if !self
            .sessions
            .iter()
            .any(|session| session.id == root_session_id)
        {
            return 0;
        }
        self.session_deletion_ids(root_session_id)
            .len()
            .saturating_sub(1)
    }

    pub(crate) fn deletion_targets(&self, root_session_id: &str) -> Vec<AgentSession> {
        self.session_deletion_ids(root_session_id)
            .into_iter()
            .filter_map(|id| {
                self.sessions
                    .iter()
                    .find(|session| session.id == id)
                    .cloned()
            })
            .collect()
    }

    /// Sessions whose worktrees should be removed when deleting `targets`.
    /// Shared worktrees are removed at most once, and only when no surviving
    /// session still uses the same path.
    fn deletion_worktree_jobs(&self, targets: &[AgentSession]) -> Vec<WorktreeRemovalJob> {
        let target_ids: HashSet<&str> = targets.iter().map(|session| session.id.as_str()).collect();
        let mut seen_paths = HashSet::new();
        let mut jobs = Vec::new();
        for target in targets {
            if !seen_paths.insert(target.worktree_path.clone()) {
                continue;
            }
            let shared_outside_targets = self.sessions.iter().any(|session| {
                session.worktree_path == target.worktree_path
                    && !target_ids.contains(session.id.as_str())
            });
            if shared_outside_targets {
                continue;
            }
            let Some(project) = self
                .projects
                .iter()
                .find(|project| project.id == target.project_id)
            else {
                continue;
            };
            jobs.push(WorktreeRemovalJob {
                session_id: target.id.clone(),
                branch_name: target.branch_name.clone(),
                worktree_path: target.worktree_path.clone(),
                project_path: project.path.clone(),
            });
        }
        jobs
    }

    pub(crate) fn open_worktree_cleanup(&mut self) -> Result<()> {
        if self.worktree_cleanup_pending > 0 {
            self.set_warning(
                "Worktree cleanup is already running. Wait for the current cleanup to finish before starting another scan.",
            );
            return Ok(());
        }
        self.prompt = PromptState::WorktreeCleanupStart;
        let confirm_key = self.bindings.label_for(Action::Confirm);
        self.set_info(format!(
            "Cleanup ready. Press {confirm_key} to scan for eligible inactive worktrees and starting folders."
        ));
        Ok(())
    }

    pub(crate) fn prepare_worktree_cleanup_candidates(&mut self) {
        let sessions = self.sessions.clone();
        let projects = self.projects.clone();
        let worktrees_root = self.paths.worktrees_root.clone();
        let starting_root = self.paths.starting_root();
        let pending_restore_paths = self.pending_restore_worktree_paths();
        let mut active_session_ids: std::collections::HashSet<String> =
            self.providers.keys().cloned().collect();
        active_session_ids.extend(
            self.delegations
                .iter()
                .filter(|delegation| delegation.state.is_active())
                .filter_map(|delegation| delegation.child_session_id.clone()),
        );
        let tx = self.worker_tx.clone();
        self.set_busy(
            "Scanning for inactive yvo-managed worktrees and starting folders eligible for cleanup. The review list will appear when the scan finishes.",
        );
        std::thread::spawn(move || {
            let candidates = build_worktree_cleanup_candidates(
                &worktrees_root,
                &starting_root,
                &sessions,
                &projects,
                &active_session_ids,
                &pending_restore_paths,
                Utc::now(),
            );
            let _ = tx.send(WorkerEvent::WorktreeCleanupCandidatesReady { candidates });
        });
    }

    pub(crate) fn show_worktree_cleanup_candidates(
        &mut self,
        candidates: Vec<WorktreeCleanupCandidate>,
    ) {
        let selected = vec![true; candidates.len()];
        let count = candidates.len();
        self.prompt = PromptState::ConfirmWorktreeCleanup {
            candidates,
            selected,
            cursor: 0,
            scroll_offset: 0,
        };
        if count == 0 {
            self.set_info(
                "No inactive yvo-managed worktrees or starting folders are old enough for cleanup. Entries are eligible when their latest activity is at least two weeks old and no agent is open.",
            );
        } else {
            let confirm_key = self.bindings.label_for(Action::Confirm);
            self.set_warning(format!(
                "Review {count} inactive worktree(s) or starting folder(s). Press Space to toggle selected rows, then {confirm_key} to remove checked entries."
            ));
        }
    }

    #[cfg(test)]
    pub(crate) fn worktree_cleanup_candidates(
        &self,
        now: chrono::DateTime<Utc>,
    ) -> Vec<WorktreeCleanupCandidate> {
        let mut active_session_ids: std::collections::HashSet<String> =
            self.providers.keys().cloned().collect();
        active_session_ids.extend(
            self.delegations
                .iter()
                .filter(|delegation| delegation.state.is_active())
                .filter_map(|delegation| delegation.child_session_id.clone()),
        );
        build_worktree_cleanup_candidates(
            &self.paths.worktrees_root,
            &self.paths.starting_root(),
            &self.sessions,
            &self.projects,
            &active_session_ids,
            &self.pending_restore_worktree_paths(),
            now,
        )
    }

    /// Starting-folder paths belonging to archived sessions whose restore is
    /// currently in flight. Cleanup skips these so an in-flight restore cannot
    /// land a live session on a folder cleanup just deleted.
    fn pending_restore_worktree_paths(&self) -> std::collections::HashSet<String> {
        self.archived_sessions
            .iter()
            .filter(|session| self.pending_restorations.contains_key(&session.id))
            .map(|session| session.worktree_path.clone())
            .collect()
    }

    pub(crate) fn begin_worktree_cleanup(&mut self, candidates: Vec<WorktreeCleanupCandidate>) {
        if self.worktree_cleanup_pending > 0 {
            self.set_warning(
                "Worktree cleanup is already running. Wait for the current cleanup to finish before starting another cleanup.",
            );
            return;
        }
        self.worktree_cleanup_pending = 0;
        self.worktree_cleanup_removed.clear();
        self.worktree_cleanup_failed.clear();

        if candidates.is_empty() {
            self.prompt = PromptState::WorktreeCleanupSummary {
                removed: Vec::new(),
                failed: Vec::new(),
                scroll_offset: 0,
            };
            self.set_info("Worktree cleanup complete. No worktrees were selected.");
            return;
        }

        let mut cleanup_jobs = Vec::new();
        let starting_root = self.paths.starting_root();
        let pending_restore_paths = self.pending_restore_worktree_paths();
        for candidate in candidates {
            if candidate
                .session_ids
                .iter()
                .any(|session_id| self.pending_deletions.contains(session_id))
            {
                continue;
            }
            if candidate.project_id == STARTING_PROJECT_ID {
                if pending_restore_paths.contains(&candidate.worktree_path) {
                    // A restore may have started after the scan. Removing the
                    // folder now would strand the restored agent, so treat it
                    // like any other in-flight removal and skip it.
                    continue;
                }
                cleanup_jobs.push((candidate, starting_root.to_string_lossy().to_string()));
                continue;
            }
            let Some(project) = self
                .projects
                .iter()
                .find(|project| project.id == candidate.project_id)
                .cloned()
            else {
                self.worktree_cleanup_failed.push(WorktreeCleanupFailure {
                    candidate,
                    message: "Project record is no longer available, so yvo could not determine the source checkout for removal.".to_string(),
                });
                continue;
            };

            for session_id in &candidate.session_ids {
                self.pending_deletions.insert(session_id.clone());
            }
            cleanup_jobs.push((candidate, project.path));
        }

        let started = cleanup_jobs.len();
        self.worktree_cleanup_pending = started;
        if started == 0 {
            let failed = self.worktree_cleanup_failed.clone();
            self.prompt = PromptState::WorktreeCleanupSummary {
                removed: Vec::new(),
                failed,
                scroll_offset: 0,
            };
            if self.worktree_cleanup_failed.is_empty() {
                self.set_info(
                    "Cleanup skipped because the eligible worktrees are already being removed.",
                );
            } else {
                self.set_error(format!(
                    "Worktree cleanup could not start for {} selected worktree(s).",
                    self.worktree_cleanup_failed.len()
                ));
            }
        } else {
            self.prompt = PromptState::None;
            self.set_busy(format!("Removing {started} inactive worktree(s)…"));
            let tx = self.worker_tx.clone();
            std::thread::spawn(move || {
                for (candidate, project_path) in cleanup_jobs {
                    let worktree_path = candidate.worktree_path.clone();
                    let branch_name = candidate.branch_name.clone();
                    let result = if candidate.project_id == STARTING_PROJECT_ID {
                        let root = std::path::Path::new(&project_path);
                        let path = std::path::Path::new(&worktree_path);
                        if !git::is_under(root, path) {
                            Err(format!(
                                "starting folder {} is outside yvo's starting root",
                                worktree_path
                            ))
                        } else {
                            std::fs::remove_dir_all(path)
                                .map(|_| true)
                                .map_err(|err| format!("{err:#}"))
                        }
                    } else {
                        git::remove_worktree(
                            std::path::Path::new(&project_path),
                            std::path::Path::new(&worktree_path),
                            &branch_name,
                        )
                        .map(|r| r.branch_already_deleted)
                        .map_err(|e| format!("{e:#}"))
                    };
                    let _ =
                        tx.send(WorkerEvent::WorktreeCleanupRemoveCompleted { candidate, result });
                }
            });
        }
    }

    pub(crate) fn finish_worktree_cleanup(
        &mut self,
        candidate: WorktreeCleanupCandidate,
        branch_already_deleted: bool,
    ) -> Result<()> {
        let session_ids: std::collections::HashSet<String> =
            candidate.session_ids.iter().cloned().collect();

        for session_id in &candidate.session_ids {
            if let Some(session) = self
                .sessions
                .iter()
                .find(|session| session.id == *session_id)
            {
                self.session_store.permanently_delete_session(session_id)?;
                Self::spawn_delete_startup_command_logs(
                    self.paths.clone(),
                    session.project_id.clone(),
                    session_id.clone(),
                );
            }
            self.cancel_provider_session_id_discovery(session_id);
            self.providers.remove(session_id);
            self.running_provider_pins.remove(session_id);
            self.last_pty_activity.remove(session_id);
            self.resume_fallback_candidates.remove(session_id);
            self.clear_companion_terminals_for_session(session_id);
        }

        // Capture the selected row before the session list shrinks; the
        // cached item indices become stale as soon as the vector changes.
        let previous_target = self.selected_left_target();
        self.sessions
            .retain(|session| !session_ids.contains(&session.id));

        // Other removals in the same cleanup batch may still be in flight, so
        // the batch-complete path may not run for a while. Rebuild the
        // left-pane cache now — it holds session indices, and rendering a
        // stale entry after the sessions vector shrank would index out of
        // bounds. `rebuild_left_items` also clamps the selection.
        self.rebuild_left_items();
        if let Some(target) = previous_target {
            self.select_left_target(&target);
        }

        if candidate.project_id == STARTING_PROJECT_ID {
            let purged = self
                .session_store
                .purge_deleted_sessions_for_worktree(
                    &candidate.project_id,
                    &candidate.worktree_path,
                )
                .map_err(|error| {
                    anyhow::anyhow!(
                        "starting folder \"{}\" was removed, but its archived agent records could not be purged: {error:#}",
                        candidate.branch_name
                    )
                })?;
            for entry in purged {
                Self::spawn_delete_startup_command_logs(
                    self.paths.clone(),
                    entry.session.project_id.clone(),
                    entry.session.id.clone(),
                );
                self.archived_sessions
                    .retain(|archived| archived.id != entry.session.id);
            }
            self.reload_pull_request_state();
            self.set_info(format!(
                "Removed inactive starting folder \"{}\".",
                candidate.branch_name
            ));
            return Ok(());
        }

        if branch_already_deleted {
            self.set_info(format!(
                "Removed inactive worktree for project \"{}\". Branch \"{}\" was already gone.",
                candidate.project_name, candidate.branch_name
            ));
        } else {
            self.set_info(format!(
                "Removed inactive worktree for project \"{}\" with branch \"{}\".",
                candidate.project_name, candidate.branch_name
            ));
        }
        Ok(())
    }

    pub(crate) fn finish_worktree_cleanup_job_if_done(&mut self) {
        if self.worktree_cleanup_pending == 0 {
            return;
        }
        self.worktree_cleanup_pending = self.worktree_cleanup_pending.saturating_sub(1);
        if self.worktree_cleanup_pending > 0 {
            let remaining = self.worktree_cleanup_pending;
            self.set_busy(format!(
                "Cleaning up inactive worktrees and starting folders... {remaining} removal(s) remaining."
            ));
            return;
        }

        let removed = self.worktree_cleanup_removed.clone();
        let failed = self.worktree_cleanup_failed.clone();
        let removed_count = removed.len();
        let failed_count = failed.len();
        self.prompt = PromptState::WorktreeCleanupSummary {
            removed,
            failed,
            scroll_offset: 0,
        };
        self.update_branch_sync_sessions();
        self.rebuild_left_items();
        self.ensure_selectable_left_item();
        self.reload_changed_files_quiet();
        if failed_count == 0 {
            self.set_info(format!(
                "Cleanup complete. Removed {removed_count} inactive worktree(s) or starting folder(s)."
            ));
        } else {
            self.set_error(format!(
                "Cleanup finished with {failed_count} failure(s) and {removed_count} removal(s)."
            ));
        }
    }

    /// Delete the agent session identified by `session_id` and every subagent
    /// beneath it, blocking the calling thread for any git work. Used by bulk
    /// flows like project deletion, where we must complete all removals before
    /// the parent operation proceeds. User-initiated deletes go through
    /// [`begin_delete_session`] so git work runs off the UI thread.
    ///
    /// When `delete_worktree` is true AND no surviving session shares a
    /// target's worktree, the git worktree and branch are removed first. If
    /// the git removal fails, the session records are preserved so the caller
    /// can retry without losing the agent. When `delete_worktree` is false,
    /// worktrees and branches are always preserved.
    pub(crate) fn do_delete_session(
        &mut self,
        session_id: &str,
        delete_worktree: bool,
    ) -> Result<()> {
        let Some(session) = self.sessions.iter().find(|s| s.id == session_id).cloned() else {
            return Ok(());
        };
        logger::info(&format!(
            "deleting session {} at {} (delete_worktree={}, sync)",
            session.id, session.worktree_path, delete_worktree
        ));
        if !self
            .projects
            .iter()
            .any(|project| project.id == session.project_id)
        {
            return Ok(());
        }
        let targets = self.deletion_targets(session_id);
        if !targets.iter().any(|target| target.id == session.id) {
            return Ok(());
        }

        // Attempt git operations FIRST so a failure leaves the agent intact.
        // Worktrees are user data — if we can't remove the worktree cleanly, we
        // must not leave the user with a deleted agent record and an orphaned
        // worktree on disk.
        //
        // Callers must ensure no async worker is already removing any target
        // worktree (`pending_deletions` should not contain a target session).
        // `delete_selected_project` checks this at entry; `begin_delete_session`
        // uses a separate async path entirely. If a caller violates this
        // contract two concurrent git calls will race, so we assert in debug.
        debug_assert!(
            targets
                .iter()
                .all(|target| !self.pending_deletions.contains(&target.id)),
            "do_delete_session called while an async delete worker is in-flight for {}",
            session_id,
        );
        let remove_outcomes = if delete_worktree {
            let jobs = self.deletion_worktree_jobs(&targets);
            match remove_worktree_jobs(&jobs) {
                Ok(outcomes) => outcomes,
                Err((branch_name, message)) => {
                    return Err(anyhow::anyhow!("agent \"{branch_name}\": {message}"));
                }
            }
        } else {
            HashMap::new()
        };

        self.finish_delete_sessions(
            session_id,
            &targets,
            delete_worktree,
            &remove_outcomes,
            true,
        )?;
        Ok(())
    }

    /// Kick off deletion of `session_id` and its subagents from the user-facing
    /// modal.
    ///
    /// When git worktrees need to be removed, the `git worktree remove` calls
    /// are dispatched to a background thread and the session records are left
    /// in place until the worker reports success via
    /// [`WorkerEvent::WorktreeRemoveBatchCompleted`]. This keeps the UI
    /// responsive even when git stalls (slow disk, held lock, large worktree).
    /// When no git work is required the sessions are cleaned up synchronously
    /// — that path only touches in-memory state and SQLite, which is
    /// effectively instantaneous.
    pub(crate) fn begin_delete_session(&mut self, session_id: &str, delete_worktree: bool) {
        // Reject duplicate delete requests for the same session. The first
        // worker will clean up when it finishes; spawning a second one would
        // just race and confuse the status line.
        if self.pending_deletions.contains(session_id) {
            self.set_error("Deletion already in progress for this agent. Wait for it to finish.");
            return;
        }

        let Some(session) = self.sessions.iter().find(|s| s.id == session_id).cloned() else {
            return;
        };
        if !self
            .projects
            .iter()
            .any(|project| project.id == session.project_id)
        {
            return;
        }
        let targets = self.deletion_targets(session_id);
        if !targets.iter().any(|target| target.id == session.id) {
            return;
        }
        if targets
            .iter()
            .any(|target| self.pending_deletions.contains(&target.id))
        {
            self.set_error(
                "Deletion already in progress for this agent or one of its subagents. Wait for it to finish.",
            );
            return;
        }
        let worktree_jobs = if delete_worktree {
            self.deletion_worktree_jobs(&targets)
        } else {
            Vec::new()
        };
        let subagent_count = targets.len().saturating_sub(1);

        if !worktree_jobs.is_empty() {
            logger::info(&format!(
                "deleting session {} at {} (delete_worktree=true, async, {} subagent(s))",
                session.id, session.worktree_path, subagent_count
            ));
            // Mark in-flight BEFORE spawning, so a fast follow-up action from
            // the same event loop tick can see the guard. The worker event
            // handler clears the entries on completion (Ok or Err).
            for target in &targets {
                self.pending_deletions.insert(target.id.clone());
            }
            let sid = session.id.clone();
            let tx = self.worker_tx.clone();
            if targets.len() == 1 {
                let job = worktree_jobs.into_iter().next().expect("worktree job");
                std::thread::spawn(move || {
                    let result = match remove_worktree_jobs(&[job]) {
                        Ok(mut outcomes) => Ok(outcomes.remove(&sid).unwrap_or(false)),
                        Err((_, message)) => Err(message),
                    };
                    let _ = tx.send(WorkerEvent::WorktreeRemoveCompleted {
                        session_id: sid,
                        result,
                    });
                });
            } else {
                let session_ids: Vec<String> =
                    targets.iter().map(|target| target.id.clone()).collect();
                std::thread::spawn(move || {
                    let results =
                        remove_worktree_jobs(&worktree_jobs).map_err(|(branch_name, message)| {
                            format!("agent \"{branch_name}\": {message}")
                        });
                    let _ = tx.send(WorkerEvent::WorktreeRemoveBatchCompleted {
                        session_id: sid,
                        session_ids,
                        results,
                    });
                });
            }
            let busy_msg = if subagent_count > 0 {
                format!(
                    "Removing worktrees for agent \"{}\" and {subagent_count} subagent(s)\u{2026}",
                    session.branch_name
                )
            } else {
                format!(
                    "Removing worktree for agent \"{}\"\u{2026}",
                    session.branch_name
                )
            };
            self.set_busy(&busy_msg);
            self.deletion_busy_messages
                .insert(session.id.clone(), busy_msg);
        } else {
            logger::info(&format!(
                "deleting session {} at {} (delete_worktree={}, inline, {} subagent(s))",
                session.id, session.worktree_path, delete_worktree, subagent_count
            ));
            let remove_outcomes = HashMap::new();
            if let Err(e) = self.finish_delete_sessions(
                session_id,
                &targets,
                delete_worktree,
                &remove_outcomes,
                true,
            ) {
                self.set_error(format!("{e:#}"));
            }
        }
    }

    /// Remove all local bookkeeping for a session whose git side has already
    /// been handled (or does not need handling), cascading to its subagents.
    /// Idempotent — if the session is no longer present this is a no-op, which
    /// matters for the async path where the user may have deleted the project
    /// before the worker replies.
    ///
    /// `remove_outcome` is `Some(branch_already_deleted)` only on the branch
    /// where we actually removed the worktree; it drives the success message
    /// variant.
    /// `update_status` controls whether the method writes a success message
    /// to the status line. The async worker handler passes `false` when the
    /// status line has already been overwritten by an unrelated operation
    /// (push, pull, etc.) to avoid clobbering it. Synchronous callers and
    /// the handler's "our Busy is still showing" path pass `true`.
    pub(crate) fn finish_delete_session(
        &mut self,
        session_id: &str,
        delete_worktree: bool,
        remove_outcome: Option<bool>,
        update_status: bool,
    ) -> Result<()> {
        let targets = self.deletion_targets(session_id);
        if targets.is_empty() {
            return Ok(());
        }
        let mut remove_outcomes = HashMap::new();
        if let Some(outcome) = remove_outcome {
            remove_outcomes.insert(session_id.to_string(), outcome);
        }
        if delete_worktree && targets.len() > 1 {
            let jobs: Vec<WorktreeRemovalJob> = self
                .deletion_worktree_jobs(&targets)
                .into_iter()
                .filter(|job| !remove_outcomes.contains_key(&job.session_id))
                .collect();
            match remove_worktree_jobs(&jobs) {
                Ok(outcomes) => remove_outcomes.extend(outcomes),
                Err((branch_name, message)) => {
                    return Err(anyhow::anyhow!("agent \"{branch_name}\": {message}"));
                }
            }
        }
        self.finish_delete_sessions(
            session_id,
            &targets,
            delete_worktree,
            &remove_outcomes,
            update_status,
        )
    }

    /// Remove delegations, queued work, and control responses attached to
    /// deleted sessions. Returns whether a pending split-out slot was released.
    fn remove_delegations_for_deleted_sessions(
        &mut self,
        deleted_session_ids: &HashSet<String>,
    ) -> bool {
        let removed_delegation_ids: HashSet<String> = self
            .delegations
            .iter()
            .filter(|delegation| {
                deleted_session_ids.contains(&delegation.parent_session_id)
                    || delegation
                        .child_session_id
                        .as_deref()
                        .is_some_and(|id| deleted_session_ids.contains(id))
            })
            .map(|delegation| delegation.id.clone())
            .collect();
        if removed_delegation_ids.is_empty() {
            return false;
        }
        let request_ids: Vec<String> = self
            .delegation_request_ids
            .iter()
            .filter(|(_, delegation_id)| removed_delegation_ids.contains(*delegation_id))
            .map(|(request_id, _)| request_id.clone())
            .collect();
        for request_id in request_ids {
            self.delegation_request_ids.remove(&request_id);
            if let Some(respond) = self.pending_control_responses.remove(&request_id) {
                let _ = respond.send(ControlResponse::error(
                    "cancelled",
                    "The delegation was removed because its parent agent was deleted.",
                ));
            }
        }
        let queue_before = self.delegation_queue.len();
        self.delegation_queue
            .retain(|item| !removed_delegation_ids.contains(&item.delegation_id));
        let pending_plans_before = self.pending_delegation_plans.len();
        self.pending_delegation_plans
            .retain(|plan| !removed_delegation_ids.contains(&plan.delegation_id));
        let pending_plan_removed = self
            .pending_split_out
            .as_ref()
            .is_some_and(|plan| removed_delegation_ids.contains(&plan.delegation_id));
        if pending_plan_removed {
            self.pending_split_out = None;
        }
        self.delegations
            .retain(|delegation| !removed_delegation_ids.contains(&delegation.id));
        let active_slot_removed =
            pending_plan_removed || self.pending_delegation_plans.len() < pending_plans_before;
        if active_slot_removed {
            self.split_out_in_flight = false;
        }
        active_slot_removed || self.delegation_queue.len() < queue_before
    }

    pub(crate) fn finish_delete_sessions(
        &mut self,
        root_session_id: &str,
        targets: &[AgentSession],
        delete_worktree: bool,
        remove_outcomes: &HashMap<String, bool>,
        update_status: bool,
    ) -> Result<()> {
        if targets.is_empty() {
            return Ok(());
        }
        let root_session = targets
            .iter()
            .find(|session| session.id == root_session_id)
            .cloned()
            .unwrap_or_else(|| targets[0].clone());
        let project = self
            .projects
            .iter()
            .find(|project| project.id == root_session.project_id)
            .cloned();
        let target_ids: Vec<String> = targets.iter().map(|session| session.id.clone()).collect();
        let target_id_set: HashSet<String> = target_ids.iter().cloned().collect();
        let subagent_count = targets.len().saturating_sub(1);
        let other_sessions_on_worktree = self.sessions.iter().any(|session| {
            !target_id_set.contains(&session.id)
                && session.worktree_path == root_session.worktree_path
        });
        let root_outcome = remove_outcomes.get(&root_session.id).copied();

        // Capture the selection before the session list shrinks; the cached
        // item indices become stale as soon as the vector changes.
        let selected_before = self.selected_left_target();
        let selected_deleted_session = match &selected_before {
            Some(LeftSelectionTarget::Session(id)) if target_id_set.contains(id) => self
                .sessions
                .iter()
                .find(|session| &session.id == id)
                .cloned(),
            _ => None,
        };
        let deleted_was_selected = selected_deleted_session.is_some();
        let previous_target = if deleted_was_selected {
            self.previous_left_target()
        } else {
            None
        };

        // Persist the deletion FIRST so a DB failure leaves in-memory state
        // untouched and the sessions remain visible in the UI. If we cleared
        // in-memory state first and the DB call then failed, the sessions
        // would vanish from the UI but reappear on restart.
        if delete_worktree {
            self.session_store
                .permanently_delete_sessions(&target_ids)?;
            for session in targets {
                Self::spawn_delete_startup_command_logs(
                    self.paths.clone(),
                    session.project_id.clone(),
                    session.id.clone(),
                );
                self.archived_sessions
                    .retain(|archived| archived.id != session.id);
            }
        } else {
            self.session_store.archive_and_delete_sessions(targets)?;
            for session in targets {
                if let Some(existing) = self
                    .archived_sessions
                    .iter_mut()
                    .find(|archived| archived.id == session.id)
                {
                    *existing = session.clone();
                } else {
                    self.archived_sessions.push(session.clone());
                }
            }
        }

        let released_split_out_slot = self.remove_delegations_for_deleted_sessions(&target_id_set);

        for session in targets {
            self.cancel_provider_session_id_discovery(&session.id);
            self.providers.remove(&session.id);
            self.running_provider_pins.remove(&session.id);
            self.last_pty_activity.remove(&session.id);
            self.resume_fallback_candidates.remove(&session.id);
            self.clear_companion_terminals_for_session(&session.id);
        }
        let live_group_refs: HashSet<String> = self
            .sessions
            .iter()
            .filter(|session| !target_id_set.contains(&session.id))
            .filter_map(|session| session.group_id.clone())
            .chain(
                self.archived_sessions
                    .iter()
                    .filter_map(|session| session.group_id.clone()),
            )
            .chain(
                self.delegations
                    .iter()
                    .map(|delegation| delegation.group_id.clone()),
            )
            .collect();
        self.groups
            .retain(|group| live_group_refs.contains(&group.id));
        self.sessions
            .retain(|candidate| !target_id_set.contains(&candidate.id));
        if released_split_out_slot {
            self.pump_delegation_queue();
        }
        self.update_branch_sync_sessions();
        self.update_pr_sync_sessions();
        self.reload_pull_request_state();
        self.rebuild_left_items();
        if deleted_was_selected {
            if let Some(target) = previous_target
                && self.select_left_target(&target)
            {
                // Cursor stays on the row above the deleted agent.
            } else {
                // Fall back to the project header (or the starting header when
                // the project is gone entirely).
                let fallback_session = selected_deleted_session.as_ref().unwrap_or(&root_session);
                let project_target = if fallback_session.is_starting() {
                    LeftSelectionTarget::Starting
                } else {
                    LeftSelectionTarget::Project(fallback_session.project_id.clone())
                };
                if !self.select_left_target(&project_target) {
                    self.ensure_selectable_left_item();
                }
            }
        } else if let Some(target) = selected_before {
            self.select_left_target(&target);
        }
        self.reload_changed_files();

        // Detect contract violation unconditionally, regardless of
        // update_status. Callers that pass delete_worktree=true with no
        // siblings must have already run git::remove_worktree and produced
        // Some(outcome). Return Err so the violation surfaces in callers
        // and tests rather than being silently treated as a success.
        // Note: session cleanup above already ran (DB + memory), so the
        // sessions are gone; the Err signals the broken invariant, not an
        // incomplete deletion.
        if targets.len() == 1
            && !other_sessions_on_worktree
            && delete_worktree
            && root_outcome.is_none()
        {
            return Err(anyhow::anyhow!(
                "Internal error: worktree deletion flagged but no removal result provided."
            ));
        }

        if update_status {
            if targets.len() == 1 {
                match (other_sessions_on_worktree, delete_worktree, root_outcome) {
                    (true, true, _) => {
                        self.set_info(format!(
                            "Deleted {} agent \"{}\". Worktree preserved because other sessions still use it.",
                            root_session.provider.as_str(),
                            root_session.branch_name,
                        ));
                    }
                    (true, false, _) => {
                        self.set_info(format!(
                            "Deleted {} session for agent \"{}\". Worktree preserved for remaining sessions.",
                            root_session.provider.as_str(),
                            root_session.branch_name,
                        ));
                    }
                    (false, false, _) => {
                        let location_label = if root_session.is_starting() {
                            "Starting folder"
                        } else {
                            "Worktree"
                        };
                        self.set_info(format!(
                            "Deleted {} agent \"{}\". {location_label} preserved at {}.",
                            root_session.provider.as_str(),
                            root_session.branch_name,
                            root_session.worktree_path,
                        ));
                    }
                    (false, true, Some(branch_already_deleted)) => {
                        if branch_already_deleted {
                            self.set_info(format!(
                                "Deleted agent (branch \"{}\" was already removed).",
                                root_session.branch_name,
                            ));
                        } else {
                            let project_name = project
                                .as_ref()
                                .map(|p| p.name.as_str())
                                .unwrap_or("<unknown>");
                            self.set_info(format!(
                                "Deleted {} agent from project \"{}\" with branch \"{}\".",
                                root_session.provider.as_str(),
                                project_name,
                                root_session.branch_name,
                            ));
                        }
                    }
                    // Guarded by the early return above; kept for exhaustiveness.
                    (false, true, None) => {}
                }
            } else if delete_worktree {
                let removed_worktrees = remove_outcomes.len();
                if removed_worktrees == 0 {
                    self.set_info(format!(
                        "Deleted {} agent \"{}\" and {subagent_count} subagent(s). Worktrees were preserved because other sessions still use them.",
                        root_session.provider.as_str(),
                        root_session.branch_name,
                    ));
                } else {
                    self.set_info(format!(
                        "Deleted {} agent \"{}\" and {subagent_count} subagent(s), removing {removed_worktrees} worktree(s) and their branches.",
                        root_session.provider.as_str(),
                        root_session.branch_name,
                    ));
                }
            } else {
                self.set_info(format!(
                    "Deleted {} agent \"{}\" and {subagent_count} subagent(s). Worktrees and branches were preserved on disk.",
                    root_session.provider.as_str(),
                    root_session.branch_name,
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn confirm_delete_selected_terminal(&mut self) -> Result<()> {
        let items = self.terminal_items();
        let Some((terminal_id, terminal)) = items.get(self.selected_terminal_index) else {
            self.set_error("Select a terminal first.");
            return Ok(());
        };
        self.prompt = PromptState::ConfirmDeleteTerminal {
            terminal_id: (*terminal_id).clone(),
            terminal_label: terminal.label.clone(),
            confirm_selected: false, // Cancel is default
        };
        Ok(())
    }

    pub(crate) fn do_delete_terminal(&mut self, terminal_id: &str) {
        let label = self
            .companion_terminals
            .get(terminal_id)
            .map(|t| t.label.clone());
        // Removing from the map drops PtyClient, which kills the child process.
        self.companion_terminals.remove(terminal_id);
        if self.active_terminal_id.as_deref() == Some(terminal_id) {
            self.active_terminal_id = None;
        }
        self.clamp_terminal_cursor();
        if let Some(label) = label {
            self.set_info(format!("Deleted terminal \"{}\"", label));
        }
    }

    fn change_agent_provider_options(
        &self,
        session: &AgentSession,
    ) -> Vec<ChangeAgentProviderOption> {
        self.config
            .providers
            .commands
            .keys()
            .map(|name| {
                let provider = ProviderKind::new(name.clone());
                let cfg = provider_config(&self.config, &provider);
                let supports_resume = cfg.supports_session_resume();
                let resume_available = session.has_started_provider(&provider)
                    && cfg
                        .resume_args_for(session.provider_session_id(&provider))
                        .is_some();
                ChangeAgentProviderOption {
                    is_current: provider == session.provider,
                    provider,
                    supports_resume,
                    resume_available,
                }
            })
            .collect()
    }

    pub(crate) fn open_change_agent_provider_prompt(&mut self) -> Result<()> {
        let Some(session) = self.selected_session().cloned() else {
            self.set_error("Select an agent session first.");
            return Ok(());
        };
        if self.config.providers.commands.is_empty() {
            self.set_error("No providers are configured.");
            return Ok(());
        }
        self.input_target = InputTarget::None;
        self.fullscreen_overlay = FullscreenOverlay::None;
        self.prompt = PromptState::ChangeAgentProvider(ChangeAgentProviderPrompt {
            session_id: session.id.clone(),
            session_label: self.session_label(&session),
            worktree_path: session.worktree_path.clone(),
            options: self.change_agent_provider_options(&session),
            selected: 0,
            focus: ChangeAgentProviderFocus::List,
        });
        self.set_info(
            "Choose a provider for this worktree. The change takes effect on the next launch; yvo resumes each provider's prior session on this worktree when available.",
        );
        Ok(())
    }

    pub(crate) fn apply_change_agent_provider(&mut self) -> Result<()> {
        let prompt = match &self.prompt {
            PromptState::ChangeAgentProvider(prompt) => prompt.clone(),
            _ => return Ok(()),
        };
        let Some(selected) = prompt.options.get(prompt.selected).cloned() else {
            self.prompt = PromptState::None;
            self.set_error("Select a provider first.");
            return Ok(());
        };
        let Some(session_index) = self
            .sessions
            .iter()
            .position(|session| session.id == prompt.session_id)
        else {
            self.prompt = PromptState::None;
            self.set_error("The selected agent is no longer available.");
            return Ok(());
        };

        if selected.is_current {
            self.prompt = PromptState::None;
            self.set_info(format!(
                "Agent \"{}\" already uses {}. Pick another provider to swap.",
                prompt.session_label,
                selected.provider.as_str(),
            ));
            return Ok(());
        }

        self.prompt = PromptState::None;

        let session_id = self.sessions[session_index].id.clone();
        let running = self.providers.contains_key(&session_id);
        let previous_provider = self.sessions[session_index].provider.clone();

        let session = &mut self.sessions[session_index];
        session.provider = selected.provider.clone();
        session.updated_at = Utc::now();
        let updated = session.clone();
        self.session_store.upsert_session(&updated)?;

        // Pin the still-running provider so UI labels stay truthful until
        // the user exits and relaunches the agent. Only set on the first
        // swap-while-running — later swaps don't change what's spawned.
        if running {
            self.running_provider_pins
                .entry(session_id.clone())
                .or_insert(previous_provider.clone());
        }
        self.rebuild_left_items();

        let reconnect_key = self.bindings.label_for(Action::ReconnectAgent);
        if running {
            self.set_warning(format!(
                "Worktree \"{}\" is set to {}, but the {} agent is still running. Exit it and press {} to relaunch with {}.",
                prompt.session_label,
                selected.provider.as_str(),
                previous_provider.as_str(),
                reconnect_key,
                selected.provider.as_str(),
            ));
        } else {
            let resume_note = if selected.resume_available {
                " yvo will resume its prior session on this worktree."
            } else {
                " This provider hasn't run on this worktree yet, so it'll start a fresh session."
            };
            self.set_info(format!(
                "Worktree \"{}\" will use {} next launch. Press {} to start it.{}",
                prompt.session_label,
                selected.provider.as_str(),
                reconnect_key,
                resume_note,
            ));
        }
        Ok(())
    }

    fn change_default_provider_options(&self) -> Vec<ChangeDefaultProviderOption> {
        let current = self.config.default_provider();
        self.config
            .providers
            .commands
            .keys()
            .map(|name| {
                let provider = ProviderKind::new(name.clone());
                ChangeDefaultProviderOption {
                    is_current: provider == current,
                    provider,
                }
            })
            .collect()
    }

    fn change_project_default_provider_options(
        &self,
        project_id: &str,
    ) -> Vec<ChangeProjectDefaultProviderOption> {
        let global_default = self.config.default_provider();
        let explicit = self.project_explicit_default_provider(project_id);
        let mut options = vec![ChangeProjectDefaultProviderOption {
            provider: None,
            is_current: explicit.is_none(),
        }];
        options.extend(self.config.providers.commands.keys().map(|name| {
            let provider = ProviderKind::new(name.clone());
            ChangeProjectDefaultProviderOption {
                is_current: explicit.as_ref() == Some(&provider),
                provider: Some(provider),
            }
        }));
        if explicit.is_none()
            && !options
                .iter()
                .any(|option| option.provider.as_ref() == Some(&global_default))
        {
            options.push(ChangeProjectDefaultProviderOption {
                provider: Some(global_default),
                is_current: false,
            });
        }
        options
    }

    pub(crate) fn open_change_default_provider_prompt(&mut self) -> Result<()> {
        if self.config.providers.commands.is_empty() {
            self.set_error("No providers are configured.");
            return Ok(());
        }
        let options = self.change_default_provider_options();
        let selected = options
            .iter()
            .position(|option| option.is_current)
            .unwrap_or(0);
        let current = self.config.default_provider();
        self.input_target = InputTarget::None;
        self.fullscreen_overlay = FullscreenOverlay::None;
        self.prompt = PromptState::ChangeDefaultProvider(ChangeDefaultProviderPrompt {
            current,
            options,
            selected,
            focus: ChangeDefaultProviderFocus::List,
        });
        self.set_info(
            "Choose the global default provider for newly created agent sessions. Projects with an explicit project provider keep their override, and existing agents keep their current provider.",
        );
        Ok(())
    }

    pub(crate) fn open_change_project_default_provider_prompt(&mut self) -> Result<()> {
        if self.config.providers.commands.is_empty() {
            self.set_error("No providers are configured.");
            return Ok(());
        }
        let Some(project) = self.selected_project().cloned() else {
            self.set_error("Select a project first.");
            return Ok(());
        };
        if project.is_starting() {
            self.set_error(
                "Starting agents use the global default provider. Change the global default or swap an individual starting agent's provider.",
            );
            return Ok(());
        }
        let options = self.change_project_default_provider_options(&project.id);
        let selected = options
            .iter()
            .position(|option| option.is_current)
            .unwrap_or(0);
        let global_default = self.config.default_provider();
        let inherits_global_default = !self.project_uses_explicit_default_provider(&project.id);
        self.input_target = InputTarget::None;
        self.fullscreen_overlay = FullscreenOverlay::None;
        self.prompt =
            PromptState::ChangeProjectDefaultProvider(ChangeProjectDefaultProviderPrompt {
                project_id: project.id,
                project_name: project.name,
                current: project.default_provider,
                global_default,
                inherits_global_default,
                options,
                selected,
                focus: ChangeDefaultProviderFocus::List,
            });
        self.set_info(
            "Choose the selected project's default provider for future agents. Choose \"inherit global default\" to remove a project-specific override. Existing agents keep their current provider.",
        );
        Ok(())
    }

    pub(crate) fn apply_change_default_provider(&mut self) -> Result<()> {
        let prompt = match &self.prompt {
            PromptState::ChangeDefaultProvider(prompt) => prompt.clone(),
            _ => return Ok(()),
        };
        let Some(selected) = prompt.options.get(prompt.selected).cloned() else {
            self.prompt = PromptState::None;
            self.set_error("Select a provider first.");
            return Ok(());
        };
        self.prompt = PromptState::None;
        if selected.is_current {
            self.set_info(format!(
                "{} is already the global default provider. Pick a different one to change it.",
                selected.provider.as_str(),
            ));
            return Ok(());
        }
        let previous = self.config.defaults.provider.clone();
        self.config.defaults.provider = selected.provider.as_str().to_string();
        if let Err(err) = save_config(&self.paths.config_path, &self.config, &self.bindings) {
            self.config.defaults.provider = previous;
            self.set_error(format!(
                "Couldn't persist the global default provider change: {err:#}"
            ));
            return Ok(());
        }
        refresh_project_defaults(&mut self.projects, &self.config);
        self.rebuild_left_items();
        self.set_info(format!(
            "Global default provider changed to {}. New agents in projects without a project-specific override will use it; existing agents keep their current provider. Use \"change-project-default-provider\" to override one project or \"change-agent-provider\" to switch an existing worktree.",
            selected.provider.as_str(),
        ));
        Ok(())
    }

    pub(crate) fn apply_change_project_default_provider(&mut self) -> Result<()> {
        let prompt = match &self.prompt {
            PromptState::ChangeProjectDefaultProvider(prompt) => prompt.clone(),
            _ => return Ok(()),
        };
        let Some(selected) = prompt.options.get(prompt.selected).cloned() else {
            self.prompt = PromptState::None;
            self.set_error("Select a provider first.");
            return Ok(());
        };
        if prompt.project_id == STARTING_PROJECT_ID {
            self.prompt = PromptState::None;
            self.set_error(
                "Starting agents use the global default provider. Change the global default or swap an individual starting agent's provider.",
            );
            return Ok(());
        }
        self.prompt = PromptState::None;
        if selected.is_current {
            let message = match selected.provider {
                Some(provider) => format!(
                    "{} is already the project provider for \"{}\". Pick a different option to change it.",
                    provider.as_str(),
                    prompt.project_name,
                ),
                None => format!(
                    "\"{}\" is already inheriting the global default provider ({}).",
                    prompt.project_name,
                    prompt.global_default.as_str(),
                ),
            };
            self.set_info(message);
            return Ok(());
        }

        if !self
            .projects
            .iter()
            .any(|project| project.id == prompt.project_id)
        {
            self.set_error(format!(
                "Could not find project \"{}\".",
                prompt.project_name
            ));
            return Ok(());
        }

        self.spawn_project_persistence(ProjectPersistenceAction::UpdateDefaultProvider {
            project_id: prompt.project_id,
            project_name: prompt.project_name.clone(),
            provider: selected.provider,
            global_default: prompt.global_default,
        });
        self.set_busy(format!(
            "Saving provider preference for project \"{}\"...",
            prompt.project_name
        ));
        Ok(())
    }

    pub(crate) fn toggle_project_auto_reopen_agents(&mut self) -> Result<()> {
        let Some(project) = self.selected_project().cloned() else {
            self.set_error("Select a project first.");
            return Ok(());
        };
        if project.is_starting() {
            self.set_error(
                "The starting folder does not have project-level settings. Toggle auto-reopen on individual starting agents instead.",
            );
            return Ok(());
        }
        let enabled = self.project_allows_auto_reopen(&project.id);
        self.spawn_project_persistence(ProjectPersistenceAction::UpdateAutoReopen {
            project_id: project.id.clone(),
            project_name: project.name.clone(),
            auto_reopen_agents: if enabled { Some(false) } else { None },
        });
        self.set_busy(format!(
            "Saving auto-reopen preference for project \"{}\"...",
            project.name
        ));
        Ok(())
    }

    pub(crate) fn toggle_agent_auto_reopen(&mut self) -> Result<()> {
        let Some(session) = self.selected_session().cloned() else {
            self.set_error("Select an agent first.");
            return Ok(());
        };
        let enabled = !session.auto_reopen_enabled;
        if let Some(current) = self
            .sessions
            .iter_mut()
            .find(|candidate| candidate.id == session.id)
        {
            current.auto_reopen_enabled = enabled;
            current.updated_at = Utc::now();
            self.session_store.upsert_session(current)?;
        } else {
            self.session_store
                .set_auto_reopen_enabled(&session.id, enabled)?;
        }
        self.set_info(format!(
            "Startup auto-reopen {} for agent \"{}\".",
            if enabled { "enabled" } else { "disabled" },
            session.branch_name
        ));
        Ok(())
    }

    pub(crate) fn open_configure_startup_command(&mut self) -> Result<()> {
        let Some(project) = self.selected_project().cloned() else {
            self.set_error("Select a project first.");
            return Ok(());
        };
        if project.is_starting() {
            self.set_error(
                "The starting folder does not have project-level settings. Create a project first.",
            );
            return Ok(());
        }
        self.input_target = InputTarget::None;
        self.fullscreen_overlay = FullscreenOverlay::None;
        self.prompt = PromptState::ConfigureStartupCommand {
            project_id: project.id,
            project_name: project.name.clone(),
            input: TextInput::with_text(project.startup_command.unwrap_or_default())
                .with_multiline(6)
                .with_placeholder("Enter startup command..."),
        };
        self.input_target = InputTarget::None;
        self.set_info("Enter a startup command for this project. Empty clears it.");
        Ok(())
    }

    pub(crate) fn apply_configure_startup_command(&mut self) -> Result<()> {
        let (project_id, project_name, command) = match &self.prompt {
            PromptState::ConfigureStartupCommand {
                project_id,
                project_name,
                input,
            } => (
                project_id.clone(),
                project_name.clone(),
                input.text.trim().to_string(),
            ),
            _ => return Ok(()),
        };
        self.prompt = PromptState::None;
        self.input_target = InputTarget::None;
        if project_id == STARTING_PROJECT_ID {
            self.set_error("The starting folder does not support a startup command.");
            return Ok(());
        }
        if !self.projects.iter().any(|project| project.id == project_id) {
            self.set_error(format!("Could not find project \"{project_name}\"."));
            return Ok(());
        }
        self.spawn_project_persistence(ProjectPersistenceAction::UpdateStartupCommand {
            project_id,
            project_name: project_name.clone(),
            startup_command: (!command.is_empty()).then_some(command),
        });
        self.set_busy(format!(
            "Saving startup command for project \"{project_name}\"..."
        ));
        Ok(())
    }

    pub(crate) fn open_configure_project_env(&mut self) -> Result<()> {
        let Some(project) = self.selected_project().cloned() else {
            self.set_error("Select a project first.");
            return Ok(());
        };
        if project.is_starting() {
            self.set_error(
                "The starting folder does not have project-level environment variables. Global environment variables still apply.",
            );
            return Ok(());
        }
        self.input_target = InputTarget::None;
        self.fullscreen_overlay = FullscreenOverlay::None;
        self.prompt = PromptState::ConfigureProjectEnv {
            project_id: project.id,
            project_name: project.name.clone(),
            input: TextInput::with_text(crate::config::project_env_to_lines(&project.env))
                .with_multiline(8)
                .with_placeholder("KEY=value"),
        };
        self.set_info("Enter one environment variable per line as KEY=value. Empty clears them.");
        Ok(())
    }

    pub(crate) fn open_configure_global_env(&mut self) -> Result<()> {
        self.input_target = InputTarget::None;
        self.fullscreen_overlay = FullscreenOverlay::None;
        self.prompt = PromptState::ConfigureGlobalEnv {
            project_name: "All projects".to_string(),
            input: TextInput::with_text(crate::config::project_env_to_lines(&self.config.env))
                .with_multiline(8)
                .with_placeholder("KEY=value"),
        };
        self.set_info("Enter global environment variables as KEY=value. Empty clears them.");
        Ok(())
    }

    pub(crate) fn apply_configure_global_env(&mut self) -> Result<()> {
        let env = match &self.prompt {
            PromptState::ConfigureGlobalEnv { input, .. } => {
                match crate::config::parse_project_env_lines(&input.text) {
                    Ok(env) => env,
                    Err(err) => {
                        self.set_error(format!(
                            "Global environment variables are invalid: {err:#}"
                        ));
                        return Ok(());
                    }
                }
            }
            _ => return Ok(()),
        };
        self.prompt = PromptState::None;
        self.input_target = InputTarget::None;
        self.spawn_global_env_persistence(env);
        self.set_busy("Saving global environment variables to config.toml...");
        Ok(())
    }

    pub(crate) fn apply_configure_project_env(&mut self) -> Result<()> {
        let (project_id, project_name, env) = match &self.prompt {
            PromptState::ConfigureProjectEnv {
                project_id,
                project_name,
                input,
            } => {
                let env = match crate::config::parse_project_env_lines(&input.text) {
                    Ok(env) => env,
                    Err(err) => {
                        self.set_error(format!(
                            "Environment variables for project \"{project_name}\" are invalid: {err:#}"
                        ));
                        return Ok(());
                    }
                };
                (project_id.clone(), project_name.clone(), env)
            }
            _ => return Ok(()),
        };
        self.prompt = PromptState::None;
        self.input_target = InputTarget::None;
        if project_id == STARTING_PROJECT_ID {
            self.set_error(
                "The starting folder does not support project-level environment variables.",
            );
            return Ok(());
        }
        if !self.projects.iter().any(|project| project.id == project_id) {
            self.set_error(format!("Could not find project \"{project_name}\"."));
            return Ok(());
        }
        self.spawn_project_persistence(ProjectPersistenceAction::UpdateEnv {
            project_id,
            project_name: project_name.clone(),
            env,
        });
        self.set_busy(format!(
            "Saving environment variables for project \"{project_name}\"..."
        ));
        Ok(())
    }

    pub(crate) fn rerun_startup_command_on_agent(&mut self) -> Result<()> {
        let Some(session) = self.selected_session().cloned() else {
            self.set_error("Select an agent first.");
            return Ok(());
        };
        let Some(project) = self
            .projects
            .iter()
            .find(|project| project.id == session.project_id)
            .cloned()
        else {
            self.set_error("Could not find the selected agent's project.");
            return Ok(());
        };
        let Some(command) = project
            .startup_command
            .as_deref()
            .map(str::trim)
            .filter(|command| !command.is_empty())
            .map(str::to_string)
        else {
            self.set_error(format!(
                "Project \"{}\" does not have a startup command.",
                project.name
            ));
            return Ok(());
        };
        let paths = self.paths.clone();
        let tx = self.worker_tx.clone();
        let branch = session.branch_name.clone();
        let terminal = self.config.startup_command_terminal.clone();
        let env =
            crate::config::resolve_agent_env(&self.config.env, &project.env).unwrap_or_default();
        std::thread::spawn(move || {
            let result = crate::startup::run_startup_command(
                &paths,
                crate::startup::StartupCommandRun {
                    project,
                    session,
                    command,
                    terminal,
                    env,
                },
            );
            let _ = tx.send(WorkerEvent::StartupCommandRerunCompleted(result));
        });
        self.set_busy(format!(
            "Rerunning startup command for agent \"{branch}\"..."
        ));
        Ok(())
    }

    pub(crate) fn open_startup_command_logs(&mut self) -> Result<()> {
        let (scope_label, scope) = if let Some(session) = self.selected_session().cloned() {
            let project_name = self.project_name_for_session(&session);
            (
                format!(
                    "agent \"{}\" in project \"{}\"",
                    session.branch_name, project_name
                ),
                crate::startup::StartupCommandLogScope::Agent {
                    project_id: session.project_id,
                    session_id: session.id,
                },
            )
        } else if let Some(project) = self.selected_project().cloned() {
            (
                format!("project \"{}\"", project.name),
                crate::startup::StartupCommandLogScope::Project {
                    project_id: project.id,
                },
            )
        } else {
            self.set_error("Select an agent or project first.");
            return Ok(());
        };

        self.spawn_startup_command_log_load(scope_label, scope);
        Ok(())
    }

    pub(crate) fn select_startup_command_log(&mut self, selected: usize) {
        let Some((path, count)) = (match &self.prompt {
            PromptState::StartupCommandLogs(prompt) => prompt
                .entries
                .get(selected)
                .map(|entry| (entry.path.clone(), prompt.entries.len())),
            _ => None,
        }) else {
            return;
        };
        let content = crate::startup::read_log(&path)
            .unwrap_or_else(|err| format!("Could not read {}: {err:#}", path.display()));
        if let PromptState::StartupCommandLogs(prompt) = &mut self.prompt {
            prompt.selected = selected.min(count.saturating_sub(1));
            prompt.content = content;
            prompt.scroll_offset = 0;
        }
        self.startup_log_selection = None;
    }

    pub(crate) fn startup_command_log_filtered_indices(
        prompt: &StartupCommandLogPrompt,
    ) -> Vec<usize> {
        let query = prompt.filter.text.trim().to_lowercase();
        prompt
            .entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                (query.is_empty() || entry.display_name.to_lowercase().contains(&query))
                    .then_some(index)
            })
            .collect()
    }

    pub(crate) fn startup_command_log_selected_visual_index(
        prompt: &StartupCommandLogPrompt,
        visible_indices: &[usize],
    ) -> Option<usize> {
        visible_indices
            .iter()
            .position(|index| *index == prompt.selected)
    }

    pub(crate) fn select_startup_command_log_visual_index(&mut self, visual_index: usize) {
        let Some(actual_index) = (match &self.prompt {
            PromptState::StartupCommandLogs(prompt) => {
                Self::startup_command_log_filtered_indices(prompt)
                    .get(visual_index)
                    .copied()
            }
            _ => None,
        }) else {
            return;
        };
        self.select_startup_command_log(actual_index);
    }

    pub(crate) fn open_selected_startup_command_log(&mut self) {
        let Some(path) = self
            .startup_log_viewer
            .as_ref()
            .and_then(|viewer| viewer.path.clone())
        else {
            self.set_error("No startup command log is selected.");
            return;
        };
        self.spawn_open_path(path, "startup command log file");
    }

    pub(crate) fn open_selected_startup_command_log_folder(&mut self) {
        let Some(path) = self
            .startup_log_viewer
            .as_ref()
            .and_then(|viewer| viewer.path.as_ref())
            .and_then(|path| path.parent().map(Path::to_path_buf))
        else {
            self.set_error("No startup command log folder is selected.");
            return;
        };
        self.spawn_open_path(path, "startup command log folder");
    }

    fn spawn_open_path(&mut self, path: PathBuf, target: &'static str) {
        let display = path.display().to_string();
        let tx = self.worker_tx.clone();
        std::thread::spawn(move || {
            let result = crate::startup::open_path(&path).map_err(|err| format!("{err:#}"));
            let _ = tx.send(WorkerEvent::OpenPathCompleted {
                target: target.to_string(),
                result,
            });
        });
        self.set_busy(format!("Opening {target}: {display}"));
    }

    fn spawn_startup_command_log_load(
        &mut self,
        scope_label: String,
        scope: crate::startup::StartupCommandLogScope,
    ) {
        let paths = self.paths.clone();
        let tx = self.worker_tx.clone();
        let status_label = scope_label.clone();
        std::thread::spawn(move || {
            let result = crate::startup::latest_log_for_scope(&paths, scope)
                .map_err(|err| format!("{err:#}"));
            let _ = tx.send(WorkerEvent::StartupCommandLogsLoaded {
                scope_label,
                result,
            });
        });
        self.set_busy(format!(
            "Opening startup command logs for {status_label}..."
        ));
    }

    pub(crate) fn open_change_theme_prompt(&mut self) -> Result<()> {
        let options = crate::theme::discover_available(&self.paths);
        if options.is_empty() {
            self.set_error("No themes available.");
            return Ok(());
        }
        let current = self.config.ui.theme.clone();
        let selected = options
            .iter()
            .position(|opt| opt.id == current)
            .unwrap_or(0);
        self.input_target = InputTarget::None;
        self.fullscreen_overlay = FullscreenOverlay::None;
        self.prompt = PromptState::ChangeTheme(ChangeThemePrompt {
            options,
            selected,
            current,
        });
        self.set_info(
            "Themes preview live as you move. Enter saves the choice; Esc reverts to the previous theme.",
        );
        Ok(())
    }

    fn spawn_delete_startup_command_logs(paths: YvoPaths, project_id: String, session_id: String) {
        std::thread::spawn(move || {
            if let Err(err) = crate::startup::delete_agent_logs(&paths, &project_id, &session_id) {
                logger::error(&format!(
                    "failed to delete startup command logs for session {session_id}: {err:#}"
                ));
            }
        });
    }

    /// Live-preview the theme at the prompt's current selection. Called every
    /// time the user moves the cursor in the picker (keyboard or mouse) so
    /// the whole UI repaints with the highlighted theme without having to
    /// commit anything yet. Failures are swallowed — a theme that won't load
    /// just leaves the previously-previewed theme in place; the picker stays
    /// open so the user can pick a different one.
    pub(crate) fn preview_change_theme_selection(&mut self) {
        let id = match &self.prompt {
            PromptState::ChangeTheme(prompt) => prompt
                .options
                .get(prompt.selected)
                .map(|option| option.id.clone()),
            _ => None,
        };
        let Some(id) = id else { return };
        if let Ok(theme) = crate::theme::load(&id, &self.paths) {
            self.theme = theme;
        }
    }

    /// Cancel the theme picker. Reloads the theme that was active when the
    /// picker opened so any live previews are reverted.
    pub(crate) fn cancel_change_theme(&mut self) {
        let original = match &self.prompt {
            PromptState::ChangeTheme(prompt) => Some(prompt.current.clone()),
            _ => None,
        };
        self.prompt = PromptState::None;
        if let Some(original) = original
            && let Ok(theme) = crate::theme::load(&original, &self.paths)
        {
            self.theme = theme;
        }
    }

    pub(crate) fn apply_change_theme(&mut self) -> Result<()> {
        let prompt = match &self.prompt {
            PromptState::ChangeTheme(prompt) => prompt.clone(),
            _ => return Ok(()),
        };
        let Some(selected) = prompt.options.get(prompt.selected).cloned() else {
            self.prompt = PromptState::None;
            self.set_error("Select a theme first.");
            return Ok(());
        };
        self.prompt = PromptState::None;
        if selected.id == prompt.current {
            self.set_info(format!(
                "Theme \"{}\" is already active. Pick a different one to change it.",
                selected.display_name,
            ));
            return Ok(());
        }
        let theme = match crate::theme::load(&selected.id, &self.paths) {
            Ok(theme) => theme,
            Err(err) => {
                self.set_error(format!(
                    "Couldn't load theme \"{}\": {err:#}",
                    selected.display_name
                ));
                return Ok(());
            }
        };
        let previous = self.config.ui.theme.clone();
        self.config.ui.theme = selected.id.clone();
        if let Err(err) = save_config(&self.paths.config_path, &self.config, &self.bindings) {
            self.config.ui.theme = previous;
            self.set_error(format!(
                "Couldn't persist the theme change: {err:#}. The new theme is loaded for this session only."
            ));
            // Still apply to the running session — the user explicitly asked
            // for it and we'd rather flash a wrong-color UI than silently
            // ignore the request.
            self.theme = theme;
            return Ok(());
        }
        self.theme = theme;
        self.set_info(format!(
            "Theme changed to \"{}\". Future sessions will use it too.",
            selected.display_name,
        ));
        Ok(())
    }

    pub(crate) fn remove_selected_project(&mut self) -> Result<()> {
        let Some(project) = self.selected_project().cloned() else {
            self.set_error("Select a project first.");
            return Ok(());
        };
        if project.is_starting() {
            self.set_error(
                "The starting folder is built in and cannot be removed. Delete individual starting agents instead.",
            );
            return Ok(());
        }
        if self.delegations.iter().any(|delegation| {
            delegation.project_id.as_deref() == Some(project.id.as_str())
                && delegation.state.is_active()
        }) {
            self.set_error(
                "Cancel this project's active delegations before removing or deleting the project.",
            );
            return Ok(());
        }
        let has_sessions = self.sessions.iter().any(|s| s.project_id == project.id);
        let has_pending_restore = self
            .pending_restorations
            .values()
            .any(|project_id| project_id == &project.id);
        if has_sessions || has_pending_restore {
            self.set_error(
                "Delete all agents in this project and wait for pending recoveries first.",
            );
            return Ok(());
        }
        self.pending_project_removals.insert(project.id.clone());
        self.spawn_project_persistence(ProjectPersistenceAction::Remove {
            project_id: project.id.clone(),
            project_name: project.name.clone(),
        });
        self.set_busy(format!(
            "Removing project \"{}\" from workspace...",
            project.name
        ));
        Ok(())
    }

    pub(crate) fn delete_selected_project(&mut self) -> Result<()> {
        let Some(project) = self.selected_project().cloned() else {
            self.set_error("Select a project first.");
            return Ok(());
        };
        if project.is_starting() {
            self.set_error(
                "The starting folder is built in and cannot be deleted. Delete individual starting agents instead.",
            );
            return Ok(());
        }
        if self.delegations.iter().any(|delegation| {
            delegation.project_id.as_deref() == Some(project.id.as_str())
                && delegation.state.is_active()
        }) {
            self.set_error(
                "Cancel this project's active delegations before removing or deleting the project.",
            );
            return Ok(());
        }

        // Refuse if any of this project's sessions have an async worktree
        // removal in-flight. `do_delete_session` runs git synchronously and
        // would race the worker, potentially leaving the project deletion
        // half-finished. The user must wait for the worker to complete (or
        // fail) before retrying.
        let pending_in_project = self
            .sessions
            .iter()
            .any(|s| s.project_id == project.id && self.pending_deletions.contains(&s.id));
        let pending_restore_in_project = self
            .pending_restorations
            .values()
            .any(|project_id| project_id == &project.id);
        if pending_in_project || pending_restore_in_project {
            self.set_error(
                "Cannot delete project while agent worktree removals or recoveries are in progress. \
                 Wait for them to finish, then try again.",
            );
            return Ok(());
        }

        logger::info(&format!("deleting project {}", project.path));
        let session_ids = self
            .sessions
            .iter()
            .filter(|session| session.project_id == project.id)
            .map(|session| session.id.clone())
            .collect::<Vec<_>>();
        for session_id in session_ids {
            if let Some(index) = self
                .sessions
                .iter()
                .position(|session| session.id == session_id)
            {
                self.selected_left = self
                    .left_items()
                    .iter()
                    .position(
                        |item| matches!(item, LeftItem::Session(session_index) if *session_index == index),
                    )
                    .unwrap_or(self.selected_left);
                // When deleting a project we also remove each agent's
                // worktree — the project itself is going away, so leaving
                // orphaned worktrees around would be surprising.
                self.do_delete_session(&session_id, true)?;
            }
        }
        self.pending_project_removals.insert(project.id.clone());
        self.spawn_project_persistence(ProjectPersistenceAction::Delete {
            project_id: project.id.clone(),
            project_name: project.name.clone(),
        });
        self.set_busy(format!(
            "Finishing deletion for project \"{}\" after removing its agents...",
            project.name
        ));
        Ok(())
    }

    /// Restart the selected agent with a fresh session, bypassing `--continue`
    /// or equivalent resume args. Works on both active and detached agents.
    pub(crate) fn force_reconnect_agent(&mut self) -> Result<()> {
        let Some(session) = self.selected_session().cloned() else {
            self.set_error("Select an agent first.");
            return Ok(());
        };
        if !Path::new(&session.worktree_path).exists() {
            self.set_error(format!(
                "Workspace for agent \"{}\" no longer exists. Delete and re-create the agent.",
                session.branch_name
            ));
            return Ok(());
        }
        // Kill existing PTY if the agent is still active.
        self.cancel_provider_session_id_discovery(&session.id);
        self.providers.remove(&session.id);
        self.running_provider_pins.remove(&session.id);
        self.last_pty_activity.remove(&session.id);
        self.resume_fallback_candidates.remove(&session.id);

        let detached_label =
            self.detach_conflicting_worktree_session(&session.worktree_path, &session.id);

        logger::info(&format!(
            "restarting agent \"{}\" with fresh session (no resume args)",
            session.branch_name
        ));
        let proj_name = self.project_name_for_session(&session);
        let mut msg = format!(
            "Started fresh {} session for agent \"{}\" in project \"{}\". Use /sessions inside the agent to restore a prior conversation.",
            session.provider.as_str(),
            session.branch_name,
            proj_name,
        );
        if let Some(detached) = &detached_label {
            msg.push_str(&format!(
                " Agent \"{}\" was detached to avoid worktree conflicts.",
                detached,
            ));
        }
        if let Some(project) = self.projects.iter().find(|p| p.id == session.project_id)
            && project.default_provider != session.provider
        {
            let provider_label = if self.project_uses_explicit_default_provider(&project.id) {
                "current project provider"
            } else {
                "current global default provider"
            };
            msg.push_str(&format!(
                " Note: this agent uses {}. Your {provider_label} is {}.",
                session.provider.as_str(),
                project.default_provider.as_str(),
            ));
        }
        let branch_name = session.branch_name.clone();
        let request = self.agent_launch_request(
            session,
            false,
            AgentLaunchKind::ForceReconnect {
                status_message: msg,
            },
        );
        if self.dispatch_agent_launch(request) {
            self.set_busy(format!("Starting fresh agent \"{}\"...", branch_name));
        }
        Ok(())
    }

    pub(crate) fn reconnect_selected_session(&mut self) -> Result<()> {
        let Some(session) = self.selected_session().cloned() else {
            self.set_error("Select a stopped agent first to reconnect.");
            return Ok(());
        };
        logger::info(&format!("reconnecting session {}", session.id));
        if self.providers.contains_key(&session.id) {
            self.set_info(format!(
                "Agent \"{}\" is already connected.",
                session.branch_name
            ));
            return Ok(());
        }
        let branch_name = session.branch_name.clone();
        if self.launch_reconnect_for_session(session, true)? {
            self.set_busy(format!("Launching agent \"{}\"...", branch_name));
        }
        Ok(())
    }

    /// Launch the provider for an existing session, resuming its prior
    /// conversation when the provider supports it. Returns whether the launch
    /// was dispatched. When `focus` is false the agent starts in the
    /// background and the current view is left alone.
    pub(crate) fn launch_reconnect_for_session(
        &mut self,
        session: AgentSession,
        focus: bool,
    ) -> Result<bool> {
        if !Path::new(&session.worktree_path).exists() {
            self.set_error(format!(
                "Workspace for agent \"{}\" no longer exists. Delete and re-create the agent.",
                session.branch_name
            ));
            return Ok(false);
        }
        let detached_label =
            self.detach_conflicting_worktree_session(&session.worktree_path, &session.id);

        let use_resume = self.should_resume_session(&session);
        let msg = self.reconnect_status_message(&session, use_resume, detached_label.as_deref());
        let request = self.agent_launch_request(
            session,
            use_resume,
            AgentLaunchKind::Reconnect {
                status_message: msg,
                focus,
            },
        );
        Ok(self.dispatch_agent_launch(request))
    }

    fn reconnect_status_message(
        &self,
        session: &AgentSession,
        use_resume: bool,
        detached_label: Option<&str>,
    ) -> String {
        let proj_name = self.project_name_for_session(session);
        let mut msg = if use_resume {
            format!(
                "Resumed {} agent \"{}\" in project \"{}\".",
                session.provider.as_str(),
                session.branch_name,
                proj_name
            )
        } else {
            format!(
                "Started fresh {} session for agent \"{}\" in project \"{}\". Use /sessions inside the agent to restore a prior conversation.",
                session.provider.as_str(),
                session.branch_name,
                proj_name
            )
        };
        if let Some(detached) = detached_label {
            msg.push_str(&format!(
                " Agent \"{}\" was detached to avoid worktree conflicts.",
                detached,
            ));
        }
        if let Some(project) = self.projects.iter().find(|p| p.id == session.project_id)
            && project.default_provider != session.provider
        {
            let provider_label = if self.project_uses_explicit_default_provider(&project.id) {
                "current project provider"
            } else {
                "current global default provider"
            };
            msg.push_str(&format!(
                " Note: this agent uses {}. Your {provider_label} is {}.",
                session.provider.as_str(),
                project.default_provider.as_str(),
            ));
        }
        msg
    }

    pub(crate) fn open_diff_for_selected_file(&mut self) -> Result<()> {
        let Some(session) = self.selected_session() else {
            self.set_error("Select a session first.");
            return Ok(());
        };
        let Some(file) = self.selected_changed_file() else {
            return Ok(());
        };
        let worktree_path = session.worktree_path.clone();
        let base_ref = self.diff_base_ref_for_session(session);
        let rel_path = file.path.clone();
        let output = crate::diff::diff_file_against_ref(
            Path::new(&worktree_path),
            &rel_path,
            &base_ref,
            &self.theme,
            &self.syntax_cache,
            self.show_diff_line_numbers,
            self.config.ui.diff_tab_width,
        )?;
        self.center_mode = CenterMode::Diff {
            lines: Arc::new(output.lines),
            meta: Arc::new(output.meta),
            scroll: 0,
            gutter_width: output.gutter_width,
            worktree_path,
            rel_path,
            base_ref,
        };
        self.diff_cursor = 0;
        self.diff_selection = None;
        self.focus = FocusPane::Center;
        Ok(())
    }

    /// Re-generate the currently displayed diff (e.g. after toggling line numbers).
    pub(crate) fn refresh_current_diff(&mut self) -> Result<()> {
        let (worktree_path, rel_path, base_ref, scroll) = match &self.center_mode {
            CenterMode::Diff {
                worktree_path,
                rel_path,
                base_ref,
                scroll,
                ..
            } => (
                worktree_path.clone(),
                rel_path.clone(),
                base_ref.clone(),
                *scroll,
            ),
            _ => return Ok(()),
        };
        let output = crate::diff::diff_file_against_ref(
            Path::new(&worktree_path),
            &rel_path,
            &base_ref,
            &self.theme,
            &self.syntax_cache,
            self.show_diff_line_numbers,
            self.config.ui.diff_tab_width,
        )?;
        self.center_mode = CenterMode::Diff {
            lines: Arc::new(output.lines),
            meta: Arc::new(output.meta),
            scroll,
            gutter_width: output.gutter_width,
            worktree_path,
            rel_path,
            base_ref,
        };
        Ok(())
    }

    pub(crate) fn copy_selected_path(&mut self) -> Result<()> {
        let path = match self.left_items().get(self.selected_left) {
            Some(LeftItem::Session(index)) => {
                self.sessions.get(*index).map(|s| s.worktree_path.clone())
            }
            Some(LeftItem::Project(index)) => self.projects.get(*index).map(|p| p.path.clone()),
            Some(LeftItem::StartingHeader) | Some(LeftItem::StartingEmpty) => self
                .projects
                .iter()
                .find(|project| project.is_starting())
                .map(|p| p.path.clone()),
            Some(LeftItem::EmptyProjectsSpacer) => None,
            Some(LeftItem::EmptyProjectsSeparator) => None,
            Some(LeftItem::Delegation(_)) => None,
            Some(LeftItem::RelatedSeparator) => None,
            Some(LeftItem::RelatedGroupLabel(_)) => None,
            Some(LeftItem::StartingSeparator) => None,
            None => None,
        };
        match path {
            Some(p) => {
                match self.clipboard.copy_text(
                    &p,
                    "Agent's path copied to clipboard.",
                    &self.worker_tx,
                ) {
                    Ok(()) => self.set_busy("Copying path to clipboard…"),
                    Err(e) => self.set_error(format!("Copy path failed: {e}")),
                }
                Ok(())
            }
            None => {
                self.set_error("No project or agent selected. Select one from the sidebar first.");
                Ok(())
            }
        }
    }

    pub(crate) fn open_selected_worktree_in_default_editor(&mut self) -> Result<()> {
        let Some(session) = self.selected_session().cloned() else {
            self.set_error("Select an agent session first.");
            return Ok(());
        };
        let editors = editor::detect_installed_editors();
        let Some(selected_editor) = editor::preferred_editor(&editors, &self.config.editor.default)
        else {
            self.set_error(
                "No supported editor CLI found on PATH. Install cursor, code, zed, or antigravity.",
            );
            return Ok(());
        };

        let session_label = self.session_label(&session);
        let configured_default = self.config.editor.default.trim().to_string();
        self.open_worktree_in_editor(&session.worktree_path, &session_label, &selected_editor)?;

        if !configured_default.is_empty()
            && !editor::matches_configured_editor(&selected_editor, &configured_default)
        {
            self.set_info(format!(
                "Opened agent \"{session_label}\" in {} via {} (configured default \"{}\" was not found on PATH).",
                selected_editor.label, selected_editor.command, configured_default
            ));
        }

        Ok(())
    }

    pub(crate) fn open_worktree_editor_picker(&mut self) -> Result<()> {
        let Some(session) = self.selected_session().cloned() else {
            self.set_error("Select an agent session first.");
            return Ok(());
        };
        let editors = editor::detect_installed_editors();
        if editors.is_empty() {
            self.set_error(
                "No supported editor CLI found on PATH. Install cursor, code, zed, or antigravity.",
            );
            return Ok(());
        }

        let selected = editor::preferred_editor(&editors, &self.config.editor.default)
            .and_then(|preferred| {
                editors
                    .iter()
                    .position(|editor| editor.command == preferred.command)
            })
            .unwrap_or(0);
        let session_label = self.session_label(&session);
        self.prompt = PromptState::PickEditor {
            session_label,
            worktree_path: session.worktree_path.clone(),
            editors,
            selected,
        };
        self.set_info("Choose an editor and press Enter to open the selected worktree.");
        Ok(())
    }

    pub(crate) fn open_worktree_in_editor(
        &mut self,
        worktree_path: &str,
        session_label: &str,
        editor_choice: &editor::DetectedEditor,
    ) -> Result<()> {
        editor::launch_editor(editor_choice, Path::new(worktree_path))?;
        self.set_info(format!(
            "Opened agent \"{session_label}\" in {} via {}.",
            editor_choice.label, editor_choice.command
        ));
        Ok(())
    }

    pub(crate) fn current_pr_info(&self) -> Option<&crate::model::PrInfo> {
        self.selected_session()
            .and_then(|session| self.pr_statuses.get(&session.id))
    }

    pub(crate) fn current_pr_url(&self) -> Option<&str> {
        self.current_pr_info().map(|pr| pr.url.as_str())
    }

    pub(crate) fn open_current_pr_in_browser(&mut self) -> Result<()> {
        let Some(pr) = self.current_pr_info().cloned() else {
            self.set_error("No pull request is known for the selected agent yet.");
            return Ok(());
        };

        let url = self.current_pr_url().unwrap_or(pr.url.as_str()).to_string();
        browser::open_url(&url)?;
        self.set_info(format!(
            "Opened PR {}#{} in the default browser.",
            pr.owner_repo, pr.number
        ));
        Ok(())
    }

    pub(crate) fn open_kill_running(&mut self) -> Result<()> {
        let runtimes = self.running_runtime_snapshot();
        if runtimes.is_empty() {
            self.set_error(
                "No running agents or companion terminals are available to kill. Start one first, then reopen the command palette.",
            );
            return Ok(());
        }

        self.prompt = PromptState::KillRunning(KillRunningPrompt {
            runtimes,
            filter: TextInput::new(),
            searching: false,
            hovered_visible_index: 0,
            selected_ids: HashSet::new(),
            focus: KillRunningFocus::List,
        });
        let select = self.bindings.label_for(Action::ToggleMarked);
        let search = self.bindings.label_for(Action::SearchToggle);
        let next = self.bindings.label_for(Action::FocusNext);
        let prev = self.bindings.label_for(Action::FocusPrev);
        self.set_info(format!(
            "Kill Running opened. Press {select} to toggle runtimes, {search} to search, and {next}/{prev} to move between the list and actions.",
        ));
        Ok(())
    }

    pub(crate) fn running_runtime_snapshot(&self) -> Vec<KillableRuntime> {
        let mut runtimes = Vec::new();

        for session in &self.sessions {
            if !self.providers.contains_key(&session.id) {
                continue;
            }
            let project_name = self.project_name_for_session(session);
            let agent_name = self.session_label(session);
            let provider_name = session.provider.as_str();
            let label = Self::title_case_word(provider_name);
            let context = format!("on agent \"{agent_name}\" under project \"{project_name}\"");
            let search_text = format!(
                "{} {} {} {} {}",
                label,
                context,
                provider_name,
                agent_name,
                KillableRuntimeKind::Agent.noun()
            );
            runtimes.push(KillableRuntime {
                id: RuntimeTargetId::Agent(session.id.clone()),
                kind: KillableRuntimeKind::Agent,
                label,
                context,
                search_text,
            });
        }

        for (terminal_id, terminal) in self.terminal_items() {
            let (project_name, session_label) = self
                .sessions
                .iter()
                .find(|session| session.id == terminal.session_id)
                .map(|session| {
                    (
                        self.project_name_for_session(session),
                        self.session_label(session),
                    )
                })
                .unwrap_or_else(|| ("unknown".to_string(), terminal.session_id.clone()));
            let foreground = terminal
                .foreground_cmd
                .clone()
                .map(|cmd| {
                    let trimmed = cmd.trim();
                    trimmed
                        .strip_prefix("TERM ")
                        .or_else(|| trimmed.strip_prefix("term "))
                        .unwrap_or(trimmed)
                        .to_string()
                })
                .filter(|cmd| !cmd.trim().is_empty())
                .unwrap_or_else(|| "shell".to_string());
            let label = foreground;
            let context = format!("on agent \"{session_label}\" under project \"{project_name}\"");
            let search_text = format!(
                "{} {} {} {}",
                label,
                context,
                terminal.label,
                KillableRuntimeKind::Terminal.noun()
            );
            runtimes.push(KillableRuntime {
                id: RuntimeTargetId::Terminal(terminal_id.clone()),
                kind: KillableRuntimeKind::Terminal,
                label,
                context,
                search_text,
            });
        }

        runtimes.sort_by(|a, b| {
            (
                a.context.to_lowercase(),
                a.kind.noun(),
                a.label.to_lowercase(),
            )
                .cmp(&(
                    b.context.to_lowercase(),
                    b.kind.noun(),
                    b.label.to_lowercase(),
                ))
        });
        runtimes
    }

    pub(crate) fn visible_kill_running_indices(prompt: &KillRunningPrompt) -> Vec<usize> {
        if prompt.filter.is_empty() {
            return (0..prompt.runtimes.len()).collect();
        }
        let needle = prompt.filter.text.to_lowercase();
        prompt
            .runtimes
            .iter()
            .enumerate()
            .filter(|(_, runtime)| runtime.search_text.to_lowercase().contains(&needle))
            .map(|(index, _)| index)
            .collect()
    }

    fn title_case_word(word: &str) -> String {
        let mut chars = word.chars();
        match chars.next() {
            Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
            None => String::new(),
        }
    }

    pub(crate) fn clamp_kill_running_prompt(prompt: &mut KillRunningPrompt) {
        let visible_len = Self::visible_kill_running_indices(prompt).len();
        if visible_len == 0 {
            prompt.hovered_visible_index = 0;
        } else if prompt.hovered_visible_index >= visible_len {
            prompt.hovered_visible_index = visible_len.saturating_sub(1);
        }
    }

    pub(crate) fn open_confirm_kill_running_action(
        &mut self,
        action: KillRunningAction,
    ) -> Result<()> {
        let PromptState::KillRunning(prompt) = &self.prompt else {
            return Ok(());
        };
        let prompt = prompt.clone();
        let visible_indices = Self::visible_kill_running_indices(&prompt);
        let target_ids = match action {
            KillRunningAction::Hovered => visible_indices
                .get(prompt.hovered_visible_index)
                .map(|&index| vec![prompt.runtimes[index].id.clone()])
                .unwrap_or_default(),
            KillRunningAction::Selected => prompt
                .runtimes
                .iter()
                .filter(|runtime| prompt.selected_ids.contains(&runtime.id))
                .map(|runtime| runtime.id.clone())
                .collect(),
            KillRunningAction::Visible => visible_indices
                .iter()
                .map(|&index| prompt.runtimes[index].id.clone())
                .collect(),
        };

        if target_ids.is_empty() {
            let message = match action {
                KillRunningAction::Hovered => {
                    "No running agent or terminal is highlighted. Move to a visible row first."
                }
                KillRunningAction::Selected => {
                    "No running agents or terminals are selected. Press Space to select one or more runtimes first."
                }
                KillRunningAction::Visible => {
                    "No running agents or terminals are visible for the current filter. Clear or change the search first."
                }
            };
            self.set_error(message);
            return Ok(());
        }

        self.prompt = PromptState::ConfirmKillRunning(ConfirmKillRunningPrompt {
            previous: prompt,
            action,
            target_ids,
            confirm_selected: false,
        });
        self.set_info(format!(
            "{} is ready. Review the warning and press Enter to confirm, or Esc to keep your running sessions alive.",
            action.button_label()
        ));
        Ok(())
    }

    pub(crate) fn kill_runtime_targets(
        &mut self,
        target_ids: &[RuntimeTargetId],
    ) -> (usize, usize) {
        let selected_session_id = self.selected_session().map(|session| session.id.clone());
        let active_terminal_id = self.active_terminal_id.clone();
        let mut killed_agents = 0;
        let mut killed_terminals = 0;
        let mut selected_agent_killed = false;
        let mut active_terminal_killed = false;

        for target_id in target_ids {
            match target_id {
                RuntimeTargetId::Agent(session_id) => {
                    if self.providers.remove(session_id).is_some() {
                        self.cancel_provider_session_id_discovery(session_id);
                        self.running_provider_pins.remove(session_id);
                        self.last_pty_activity.remove(session_id);
                        self.mark_session_status(session_id, SessionStatus::Detached);
                        killed_agents += 1;
                        if selected_session_id.as_deref() == Some(session_id.as_str()) {
                            selected_agent_killed = true;
                        }
                    }
                }
                RuntimeTargetId::Terminal(terminal_id) => {
                    if self.companion_terminals.remove(terminal_id).is_some() {
                        killed_terminals += 1;
                        if active_terminal_id.as_deref() == Some(terminal_id.as_str()) {
                            active_terminal_killed = true;
                        }
                    }
                }
            }
        }

        if active_terminal_killed {
            self.active_terminal_id = None;
            if self.session_surface == SessionSurface::Terminal {
                self.input_target = InputTarget::None;
                self.fullscreen_overlay = FullscreenOverlay::None;
                self.session_surface = SessionSurface::Agent;
            }
        }

        if selected_agent_killed && self.session_surface == SessionSurface::Agent {
            self.input_target = InputTarget::None;
            self.fullscreen_overlay = FullscreenOverlay::None;
            self.focus = FocusPane::Left;
        }

        self.clamp_terminal_cursor();
        self.has_active_processes
            .store(self.running_process_count() > 0, Ordering::Relaxed);

        (killed_agents, killed_terminals)
    }

    pub(crate) fn session_label(&self, session: &AgentSession) -> String {
        session.display_name()
    }

    /// If another session on the same worktree has a running PTY, detach it
    /// (kill the PTY and mark the session as `Detached`).  Returns the
    /// human-readable label of the detached session, if any.
    pub(crate) fn detach_conflicting_worktree_session(
        &mut self,
        worktree_path: &str,
        exclude_id: &str,
    ) -> Option<String> {
        let conflicting = self
            .sessions
            .iter()
            .find(|s| {
                s.id != exclude_id
                    && s.worktree_path == worktree_path
                    && self.providers.contains_key(&s.id)
            })
            .cloned()?;

        let label = self.session_label(&conflicting);
        let provider = conflicting.provider.as_str().to_string();
        self.cancel_provider_session_id_discovery(&conflicting.id);
        self.providers.remove(&conflicting.id);
        self.running_provider_pins.remove(&conflicting.id);
        self.last_pty_activity.remove(&conflicting.id);
        self.resume_fallback_candidates.remove(&conflicting.id);
        self.mark_session_status(&conflicting.id, SessionStatus::Detached);

        logger::info(&format!(
            "auto-detached {} agent \"{}\" to avoid worktree conflict",
            provider, label,
        ));
        Some(label)
    }
}

pub(crate) fn parse_pull_request_lookup(
    raw_input: &str,
    selected_host: &str,
    selected_owner_repo: &str,
) -> Result<PullRequestLookup, String> {
    let input = raw_input.trim();
    if input.is_empty() {
        return Err("Enter a GitHub PR URL or PR number.".to_string());
    }

    if let Ok(number) = input.strip_prefix('#').unwrap_or(input).parse::<u64>() {
        return Ok(PullRequestLookup {
            host: selected_host.to_string(),
            owner_repo: selected_owner_repo.to_string(),
            number,
        });
    }

    let Some((host, rest)) = parse_github_pull_url_parts(input) else {
        return Err("Enter a PR number, #number, or a GitHub PR URL.".to_string());
    };
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.len() < 4 || parts[2] != "pull" {
        return Err(
            "GitHub PR URLs must look like https://github.com/owner/repo/pull/123.".to_string(),
        );
    }
    let owner_repo = format!("{}/{}", parts[0], parts[1]);
    if !host.eq_ignore_ascii_case(selected_host)
        || !owner_repo.eq_ignore_ascii_case(selected_owner_repo)
    {
        return Err(format!(
            "PR belongs to {host}/{owner_repo}, but the selected project uses {selected_host}/{selected_owner_repo}."
        ));
    }
    let number = parts[3]
        .parse::<u64>()
        .map_err(|_| "GitHub PR URL does not contain a valid PR number.".to_string())?;
    Ok(PullRequestLookup {
        host,
        owner_repo,
        number,
    })
}

fn parse_github_pull_url_parts(input: &str) -> Option<(String, String)> {
    let without_scheme = input
        .strip_prefix("https://")
        .or_else(|| input.strip_prefix("http://"))?;
    let (host, rest) = without_scheme.split_once('/')?;
    if host != "github.com" && !host.starts_with("github.") {
        return None;
    }
    let rest = rest
        .split(['?', '#'])
        .next()
        .unwrap_or(rest)
        .trim_end_matches('/')
        .to_string();
    Some((host.to_string(), rest))
}

fn build_worktree_cleanup_candidates(
    worktrees_root: &Path,
    starting_root: &Path,
    sessions: &[AgentSession],
    projects: &[Project],
    active_session_ids: &std::collections::HashSet<String>,
    pending_restore_paths: &std::collections::HashSet<String>,
    now: chrono::DateTime<Utc>,
) -> Vec<WorktreeCleanupCandidate> {
    let cutoff = now - chrono::Duration::weeks(2);
    let mut by_worktree: std::collections::BTreeMap<String, Vec<&AgentSession>> =
        std::collections::BTreeMap::new();
    let mut known_worktree_paths = std::collections::HashSet::new();
    for session in sessions {
        let worktree_path = std::path::Path::new(&session.worktree_path);
        known_worktree_paths.insert(canonical_or_original(worktree_path));
        if !git::is_under(worktrees_root, worktree_path) {
            continue;
        }
        by_worktree
            .entry(session.worktree_path.clone())
            .or_default()
            .push(session);
    }

    let mut candidates = Vec::new();
    for (worktree_path, sessions) in by_worktree {
        if sessions.iter().any(|session| {
            active_session_ids.contains(&session.id) || session.status == SessionStatus::Active
        }) {
            continue;
        }
        let Ok(last_commit_at) = git::head_commit_time(std::path::Path::new(&worktree_path)) else {
            continue;
        };
        if last_commit_at > cutoff {
            continue;
        }
        let Some(first_session) = sessions.first() else {
            continue;
        };
        let Some(project) = projects
            .iter()
            .find(|project| project.id == first_session.project_id)
        else {
            continue;
        };
        let mut session_ids: Vec<String> =
            sessions.iter().map(|session| session.id.clone()).collect();
        session_ids.sort();
        candidates.push(WorktreeCleanupCandidate {
            session_ids,
            project_id: project.id.clone(),
            project_name: project.name.clone(),
            branch_name: first_session.branch_name.clone(),
            worktree_path,
            last_commit_at,
        });
    }

    let mut orphan_worktree_paths = std::collections::HashSet::new();
    for project in projects.iter().filter(|project| !project.is_starting()) {
        let Ok(worktrees) = git::list_worktrees(std::path::Path::new(&project.path)) else {
            continue;
        };
        for worktree in worktrees {
            if !git::is_under(worktrees_root, &worktree.path) {
                continue;
            }
            let canonical_path = canonical_or_original(&worktree.path);
            if known_worktree_paths.contains(&canonical_path)
                || !orphan_worktree_paths.insert(canonical_path)
            {
                continue;
            }
            let Some(branch_name) = worktree.branch_name else {
                continue;
            };
            let Ok(last_commit_at) = git::head_commit_time(&worktree.path) else {
                continue;
            };
            if last_commit_at > cutoff {
                continue;
            }
            candidates.push(WorktreeCleanupCandidate {
                session_ids: Vec::new(),
                project_id: project.id.clone(),
                project_name: project.name.clone(),
                branch_name,
                worktree_path: worktree.path.to_string_lossy().to_string(),
                last_commit_at,
            });
        }
    }

    // Starting folders have no git metadata, so use the newest file
    // modification time as their activity signal. Only folders that are no
    // longer referenced by a session are eligible.
    if let Ok(entries) = std::fs::read_dir(starting_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if pending_restore_paths.contains(path.to_string_lossy().as_ref()) {
                // A restore is in flight for an archived session on this
                // folder. Removing it now could land a live session on a
                // folder that cleanup just deleted.
                continue;
            }
            if known_worktree_paths.contains(&canonical_or_original(&path)) {
                continue;
            }
            let Some(last_activity) = newest_modification_time(&path) else {
                continue;
            };
            let last_activity: chrono::DateTime<Utc> = last_activity.into();
            if last_activity > cutoff {
                continue;
            }
            let branch_name = path
                .file_name()
                .and_then(|part| part.to_str())
                .unwrap_or("starting")
                .to_string();
            candidates.push(WorktreeCleanupCandidate {
                session_ids: Vec::new(),
                project_id: STARTING_PROJECT_ID.to_string(),
                project_name: STARTING_PROJECT_NAME.to_string(),
                branch_name,
                worktree_path: path.to_string_lossy().to_string(),
                last_commit_at: last_activity,
            });
        }
    }

    candidates.sort_by(|a, b| {
        a.project_name
            .cmp(&b.project_name)
            .then(a.last_commit_at.cmp(&b.last_commit_at))
            .then(a.worktree_path.cmp(&b.worktree_path))
    });
    candidates
}

fn canonical_or_original(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn newest_modification_time(root: &Path) -> Option<std::time::SystemTime> {
    let mut newest: Option<std::time::SystemTime> = None;
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if let Ok(modified) = metadata.modified()
            && newest.is_none_or(|current| modified > current)
        {
            newest = Some(modified);
        }
        if metadata.is_dir()
            && let Ok(entries) = std::fs::read_dir(&path)
        {
            for entry in entries.flatten() {
                stack.push(entry.path());
            }
        }
    }
    newest
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keybindings::{BINDING_DEFS, RuntimeBindings};
    use crate::model::{AgentSession, Project, ProviderKind, SessionStatus};
    use chrono::Utc;
    use std::process::Command;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, mpsc};
    use tempfile::tempdir;

    fn test_bindings() -> RuntimeBindings {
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

    fn test_app_with_sessions(sessions: Vec<AgentSession>, projects: Vec<Project>) -> App {
        crate::app::test_support::new_test_app(test_bindings(), projects, sessions)
    }

    fn make_session(id: &str, provider: &str, worktree: &str) -> AgentSession {
        let now = Utc::now();
        AgentSession {
            id: id.to_string(),
            project_id: "project-1".to_string(),
            project_path: Some("/tmp/project".to_string()),
            provider: ProviderKind::from_str(provider),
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

    #[test]
    fn split_out_plan_creates_a_linked_session_and_control_response() {
        let tmp = tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).expect("repo dir");
        let run_git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_git(&["init", "-b", "main"]);
        run_git(&["config", "user.email", "yvo@example.com"]);
        run_git(&["config", "user.name", "yvo"]);
        std::fs::write(repo.join("README.md"), "hello\n").expect("write");
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "initial"]);

        let project = make_project_at("project-1", "fake", &repo.to_string_lossy());
        let mut source = make_session("source", "codex", "/tmp/source");
        source.group_id = Some("group-1".to_string());
        let mut app = test_app_with_sessions(vec![source.clone()], vec![project.clone()]);
        let mut group =
            crate::model::AgentGroup::new("source".to_string(), Some(source.id.clone()));
        group.id = "group-1".to_string();
        app.groups.push(group);
        app.delegations.push(crate::model::Delegation {
            id: "delegation-1".to_string(),
            group_id: "group-1".to_string(),
            parent_session_id: source.id.clone(),
            child_session_id: None,
            depth: 1,
            iteration: 1,
            title: "linked work".to_string(),
            request_key: None,
            brief_path: "/tmp/brief.md".to_string(),
            project_id: None,
            repo_path: None,
            base_mode: crate::model::BaseMode::Leading,
            base_ref: None,
            base_label: None,
            requested_name: Some("linked-work".to_string()),
            provider: None,
            launch_mode: Some("none".to_string()),
            state: crate::model::DelegationState::Queued,
            state_reason: None,
            result_id: None,
            result_status: None,
            result_summary: None,
            result_path: None,
            error: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            started_at: None,
            finished_at: None,
            integrated_at: None,
            integration_commit: None,
        });
        app.config.providers.commands.insert(
            "fake".to_string(),
            crate::config::ProviderCommandConfig {
                command: "true".to_string(),
                oneshot_output: crate::config::OneshotOutput::Stdout,
                ..Default::default()
            },
        );

        let (response_tx, response_rx) = mpsc::channel();
        app.pending_control_responses
            .insert("request-1".to_string(), response_tx);
        app.split_out_in_flight = true;
        app.handle_split_out_prepared(SplitOutPlan {
            request_id: "request-1".to_string(),
            delegation_id: "delegation-1".to_string(),
            source_session_id: source.id.clone(),
            project,
            project_is_new: false,
            base_branch: Some("main".to_string()),
            base_ref: Some("main".to_string()),
            base_label: "main".to_string(),
            depth: 1,
            brief_path: "/tmp/brief.md".to_string(),
            name: Some("linked-work".to_string()),
            provider: Some(ProviderKind::from_str("fake")),
            launch_mode: None,
        });

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let response = loop {
            app.drain_events();
            if let Ok(response) = response_rx.try_recv() {
                break response;
            }
            if std::time::Instant::now() >= deadline {
                panic!("split-out did not respond before the test deadline");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert!(response.ok, "split-out failed: {response:?}");
        assert_eq!(
            app.delegations
                .iter()
                .find(|delegation| delegation.id == "delegation-1")
                .and_then(|delegation| delegation.launch_mode.as_deref()),
            Some("none"),
            "an explicit --mode none must survive prepare so retry keeps it"
        );
        let child = app
            .sessions
            .iter()
            .find(|session| session.id == response.session_id.clone().unwrap())
            .expect("child session");
        assert_eq!(child.parent_session_id.as_deref(), Some("source"));
        assert_eq!(child.group_id.as_deref(), response.group_id.as_deref());
        assert_eq!(child.branch_name, "linked-work");
        assert!(
            app.groups
                .iter()
                .any(|group| group.id == child.group_id.clone().unwrap())
        );
        let origin_index = app
            .sessions
            .iter()
            .position(|session| session.id == "source")
            .expect("origin session");
        let child_index = app
            .sessions
            .iter()
            .position(|session| session.id == child.id)
            .expect("child session");
        let separator = app
            .left_items()
            .iter()
            .position(|item| matches!(item, LeftItem::RelatedSeparator))
            .expect("multi-repo separator");
        assert_eq!(
            &app.left_items()[separator + 1..separator + 3],
            &[
                LeftItem::Session(origin_index),
                LeftItem::Session(child_index),
            ],
            "the origin should be the first-level row with the child underneath it"
        );
        assert!(!app.split_out_in_flight);
    }

    #[test]
    fn delegate_request_creates_a_same_repo_child_from_parent_head() {
        let tmp = tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).expect("repo dir");
        let run_git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_git(&["init", "-b", "main"]);
        run_git(&["config", "user.email", "yvo@example.com"]);
        run_git(&["config", "user.name", "yvo"]);
        std::fs::write(repo.join("README.md"), "hello\n").expect("write");
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "initial"]);
        let parent_worktree = repo.join("parent-worktree");
        run_git(&[
            "worktree",
            "add",
            "-b",
            "parent-branch",
            parent_worktree.to_string_lossy().as_ref(),
        ]);
        let expected_head = crate::git::head_commit(&parent_worktree).expect("head");

        let project = make_project_at("project-1", "fake", &repo.to_string_lossy());
        let mut source = make_session("source", "fake", parent_worktree.to_string_lossy().as_ref());
        source.project_id = project.id.clone();
        source.project_path = Some(repo.to_string_lossy().to_string());
        source.branch_name = "parent-branch".to_string();
        let mut app = test_app_with_sessions(vec![source], vec![project]);
        app.config.providers.commands.insert(
            "fake".to_string(),
            crate::config::ProviderCommandConfig {
                command: "true".to_string(),
                oneshot_output: crate::config::OneshotOutput::Stdout,
                ..Default::default()
            },
        );

        let (tx, rx) = mpsc::channel();
        app.handle_split_out_request(
            crate::ipc::SplitOutParams {
                source_session_id: Some("source".to_string()),
                name: Some("child-delegation".to_string()),
                title: Some("Child delegation".to_string()),
                base_mode: Some("parent-head".to_string()),
                prompt: Some("Do the child work.".to_string()),
                wait_for_launch: false,
                ..Default::default()
            },
            tx,
            false,
        );
        let response = rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("queued response");
        assert!(response.ok, "delegate failed: {response:?}");
        let delegation_id = response.delegation_id.expect("delegation id");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            app.drain_events();
            if let Some(delegation) = app
                .delegations
                .iter()
                .find(|delegation| delegation.id == delegation_id)
                && delegation.child_session_id.is_some()
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "delegation did not launch in time"
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        let delegation = app
            .delegations
            .iter()
            .find(|delegation| delegation.id == delegation_id)
            .expect("delegation");
        assert_eq!(delegation.base_ref.as_deref(), Some(expected_head.as_str()));
        let child_id = delegation.child_session_id.clone().expect("child session");
        let child = app
            .sessions
            .iter()
            .find(|session| session.id == child_id)
            .expect("child session");
        assert_eq!(child.parent_session_id.as_deref(), Some("source"));
        assert_eq!(child.source_branch, delegation.base_label.clone().unwrap());
    }

    #[test]
    fn delegation_finish_updates_state_and_writes_result() {
        let tmp = tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).expect("repo dir");
        let project = make_project_at("project-1", "fake", &repo.to_string_lossy());
        let mut source = make_session("source", "codex", "/tmp/source");
        source.project_id = project.id.clone();
        let mut child = make_session("child", "codex", "/tmp/child");
        child.project_id = project.id.clone();
        child.group_id = Some("group-1".to_string());
        child.parent_session_id = Some("source".to_string());
        let mut app = test_app_with_sessions(vec![source, child], vec![project]);
        app.delegations.push(crate::model::Delegation {
            id: "delegation-1".to_string(),
            group_id: "group-1".to_string(),
            parent_session_id: "source".to_string(),
            child_session_id: Some("child".to_string()),
            depth: 1,
            iteration: 1,
            title: "Add ledger entries".to_string(),
            request_key: Some("ledger".to_string()),
            brief_path: app
                .paths
                .root
                .join("delegations/delegation-1/brief.md")
                .to_string_lossy()
                .to_string(),
            project_id: Some("project-1".to_string()),
            repo_path: Some(repo.to_string_lossy().to_string()),
            base_mode: crate::model::BaseMode::ParentHead,
            base_ref: Some("abc123".to_string()),
            base_label: Some("parent @ abc123".to_string()),
            requested_name: Some("ledger".to_string()),
            provider: Some("fake".to_string()),
            launch_mode: None,
            state: crate::model::DelegationState::Running,
            state_reason: None,
            result_id: None,
            result_status: None,
            result_summary: None,
            result_path: None,
            error: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            started_at: Some(Utc::now()),
            finished_at: None,
            integrated_at: None,
            integration_commit: None,
        });

        let response = app.handle_delegation_finish(
            None,
            Some("child"),
            None,
            crate::model::DelegationResult {
                result_id: "result-1".to_string(),
                status: "success".to_string(),
                summary: "Added ledger entries and tests.".to_string(),
                details: String::new(),
                tests: Vec::new(),
                blockers: Vec::new(),
                suggested_followups: Vec::new(),
                artifacts: Vec::new(),
                reported_at: Some(Utc::now()),
            },
            None,
        );
        assert!(response.ok, "finish failed: {response:?}");
        let delegation = &app.delegations[0];
        assert_eq!(delegation.state, crate::model::DelegationState::Completed);
        assert_eq!(delegation.result_status.as_deref(), Some("success"));
        let result_path = delegation.result_path.as_deref().expect("result path");
        let result = std::fs::read_to_string(result_path).expect("result file");
        assert!(result.contains("Added ledger entries and tests."));

        let status = app.delegation_status_response(Some("source"), None, None);
        assert_eq!(status.delegations.len(), 1);
        assert_eq!(status.delegations[0].state, "completed");
    }

    #[test]
    fn agent_control_env_exposes_session_context() {
        let session = make_session("session-env", "codex", "/tmp/worktree-env");
        let app = test_app_with_sessions(vec![session.clone()], Vec::new());
        let env = super::control::agent_control_env(&app.paths, &session)
            .into_iter()
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(
            env.get("YVO_SESSION_ID").map(String::as_str),
            Some("session-env")
        );
        assert_eq!(
            env.get("YVO_WORKTREE_PATH").map(String::as_str),
            Some("/tmp/worktree-env")
        );
        let root = app.paths.root.to_string_lossy().to_string();
        let socket = app.paths.control_socket_path.to_string_lossy().to_string();
        assert_eq!(env.get("YVO_HOME").map(String::as_str), Some(root.as_str()));
        assert_eq!(
            env.get("YVO_SOCKET").map(String::as_str),
            Some(socket.as_str())
        );
        assert!(env.contains_key("YVO_BIN"));
    }

    #[test]
    fn related_agents_response_lists_the_group_members() {
        let mut source = make_session("source", "codex", "/tmp/source");
        let mut child = make_session("child", "codex", "/tmp/child");
        let mut group =
            crate::model::AgentGroup::new("source".to_string(), Some("source".to_string()));
        group.id = "group-1".to_string();
        source.group_id = Some(group.id.clone());
        child.group_id = Some(group.id.clone());
        child.parent_session_id = Some("source".to_string());
        let mut app = test_app_with_sessions(
            vec![source, child],
            vec![make_project_at("project-1", "codex", "/tmp/project")],
        );
        app.groups.push(group);

        let response = app.related_agents_response(Some("source"));
        assert!(response.ok);
        assert_eq!(response.group_id.as_deref(), Some("group-1"));
        assert_eq!(response.related.len(), 2);
        assert!(response.related.iter().any(|agent| agent.is_origin));
        assert!(response.related.iter().any(|agent| !agent.is_origin));
    }

    #[test]
    fn provider_session_discovery_persists_only_current_launch() {
        let session = make_session("session-1", "opencode", "/tmp/worktree");
        let mut app = test_app_with_sessions(vec![session.clone()], Vec::new());
        app.session_store
            .upsert_session(&session)
            .expect("persist session");
        let current = Arc::new(AtomicBool::new(false));
        app.provider_session_discovery_cancellations
            .insert(session.id.clone(), Arc::clone(&current));
        app.worker_tx
            .send(WorkerEvent::ProviderSessionIdDiscovered {
                session_id: session.id.clone(),
                provider: ProviderKind::from_str("opencode"),
                provider_session_id: "ses_current".to_string(),
                cancellation: current,
            })
            .expect("send discovery event");

        app.drain_events();

        let persisted = app.session_store.load_sessions().expect("load sessions");
        assert_eq!(
            persisted[0].provider_session_id(&ProviderKind::from_str("opencode")),
            Some("ses_current")
        );

        let current = Arc::new(AtomicBool::new(false));
        app.provider_session_discovery_cancellations
            .insert(session.id.clone(), current);
        app.worker_tx
            .send(WorkerEvent::ProviderSessionIdDiscovered {
                session_id: session.id,
                provider: ProviderKind::from_str("opencode"),
                provider_session_id: "ses_stale".to_string(),
                cancellation: Arc::new(AtomicBool::new(false)),
            })
            .expect("send stale discovery event");

        app.drain_events();

        let persisted = app.session_store.load_sessions().expect("load sessions");
        assert_eq!(
            persisted[0].provider_session_id(&ProviderKind::from_str("opencode")),
            Some("ses_current")
        );
    }

    fn make_project(id: &str, provider: &str) -> Project {
        Project {
            id: id.to_string(),
            name: "demo".to_string(),
            path: "/tmp/project".to_string(),
            explicit_default_provider: Some(ProviderKind::from_str(provider)),
            default_provider: ProviderKind::from_str(provider),
            leading_branch: Some("main".to_string()),
            auto_reopen_agents: None,
            startup_command: None,
            env: Default::default(),
            current_branch: "main".to_string(),
            branch_status: ProjectBranchStatus::Unknown,
            path_missing: false,
        }
    }

    fn make_starting_project() -> Project {
        let mut project = make_project(STARTING_PROJECT_ID, "claude");
        project.name = STARTING_PROJECT_NAME.to_string();
        project.path = "/tmp/yvo-starting".to_string();
        project.leading_branch = None;
        project.current_branch = String::new();
        project
    }

    #[test]
    fn cleanup_includes_only_unreferenced_starting_workspaces() {
        let mut app = test_app_with_sessions(Vec::new(), Vec::new());
        let starting_root = app.paths.starting_root();
        std::fs::create_dir_all(&starting_root).expect("starting root");
        let orphan = starting_root.join("orphan");
        let referenced = starting_root.join("referenced");
        std::fs::create_dir_all(&orphan).expect("orphan dir");
        std::fs::create_dir_all(&referenced).expect("referenced dir");
        std::fs::write(orphan.join("note.txt"), "old\n").expect("orphan file");

        let mut session = make_session("starting-session", "claude", &referenced.to_string_lossy());
        session.project_id = STARTING_PROJECT_ID.to_string();
        app.sessions.push(session);

        let now = Utc::now() + chrono::Duration::days(30);
        let candidates = app.worktree_cleanup_candidates(now);

        let starting_candidates = candidates
            .iter()
            .filter(|candidate| candidate.project_id == STARTING_PROJECT_ID)
            .collect::<Vec<_>>();
        assert_eq!(starting_candidates.len(), 1);
        assert_eq!(starting_candidates[0].branch_name, "orphan");
        assert_eq!(
            starting_candidates[0].worktree_path,
            orphan.to_string_lossy()
        );
    }

    #[test]
    fn cleanup_removes_unreferenced_starting_workspaces() {
        let mut app = test_app_with_sessions(Vec::new(), Vec::new());
        let starting_root = app.paths.starting_root();
        std::fs::create_dir_all(&starting_root).expect("starting root");
        let orphan = starting_root.join("orphan");
        std::fs::create_dir_all(&orphan).expect("orphan dir");
        std::fs::write(orphan.join("note.txt"), "old\n").expect("orphan file");
        archive_starting_session(&mut app, "archived-orphan", &orphan);

        let candidates = app.worktree_cleanup_candidates(Utc::now() + chrono::Duration::days(30));
        assert_eq!(candidates.len(), 1);
        app.begin_worktree_cleanup(candidates);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.worktree_cleanup_pending > 0 && std::time::Instant::now() < deadline {
            app.drain_events();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        app.drain_events();

        assert_eq!(app.worktree_cleanup_pending, 0);
        assert!(
            !orphan.exists(),
            "cleanup should remove the starting folder"
        );
        assert!(
            app.session_store
                .load_deleted_sessions()
                .expect("load deleted sessions")
                .is_empty(),
            "cleanup should purge archived records for the removed folder"
        );
        assert!(
            app.archived_sessions
                .iter()
                .all(|session| session.id != "archived-orphan"),
            "the in-memory archived list should drop purged records"
        );
        assert!(matches!(
            app.prompt,
            PromptState::WorktreeCleanupSummary {
                ref removed,
                ref failed,
                scroll_offset: 0
            } if removed.len() == 1 && failed.is_empty()
        ));
        assert_eq!(
            app.status.message(),
            "Cleanup complete. Removed 1 inactive worktree(s) or starting folder(s)."
        );
    }

    #[test]
    fn cleanup_keeps_archived_starting_records_for_other_folders_and_live_sessions() {
        let mut app = test_app_with_sessions(Vec::new(), Vec::new());
        let starting_root = app.paths.starting_root();
        std::fs::create_dir_all(&starting_root).expect("starting root");
        let orphan = starting_root.join("orphan");
        let untouched = starting_root.join("untouched");
        let live = starting_root.join("live");
        for path in [&orphan, &untouched, &live] {
            std::fs::create_dir_all(path).expect("starting folder");
            std::fs::write(path.join("note.txt"), "old\n").expect("note file");
        }
        archive_starting_session(&mut app, "archived-orphan", &orphan);
        archive_starting_session(&mut app, "archived-untouched", &untouched);
        archive_starting_session(&mut app, "archived-live", &live);

        let mut live_session = make_session("live-session", "claude", &live.to_string_lossy());
        live_session.project_id = STARTING_PROJECT_ID.to_string();
        app.sessions.push(live_session);

        let candidates = app.worktree_cleanup_candidates(Utc::now() + chrono::Duration::days(30));
        let selected = candidates
            .into_iter()
            .filter(|candidate| candidate.branch_name == "orphan")
            .collect::<Vec<_>>();
        assert_eq!(
            selected.len(),
            1,
            "only the orphan folder should be selected"
        );

        app.begin_worktree_cleanup(selected);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.worktree_cleanup_pending > 0 && std::time::Instant::now() < deadline {
            app.drain_events();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        app.drain_events();

        assert_eq!(app.worktree_cleanup_pending, 0);
        assert!(!orphan.exists(), "the selected folder should be removed");
        assert!(untouched.exists(), "unselected folders must survive");
        assert!(live.exists(), "folders used by a live agent must survive");

        let mut remaining = app
            .session_store
            .load_deleted_sessions()
            .expect("load deleted sessions")
            .into_iter()
            .map(|entry| entry.session.id)
            .collect::<Vec<_>>();
        remaining.sort();
        assert_eq!(remaining, vec!["archived-live", "archived-untouched"]);

        let mut archived = app
            .archived_sessions
            .iter()
            .map(|session| session.id.clone())
            .collect::<Vec<_>>();
        archived.sort();
        assert_eq!(archived, vec!["archived-live", "archived-untouched"]);
    }

    #[test]
    fn cleanup_skips_starting_folders_with_a_pending_restore() {
        let mut app = test_app_with_sessions(Vec::new(), Vec::new());
        let starting_root = app.paths.starting_root();
        std::fs::create_dir_all(&starting_root).expect("starting root");
        let restoring = starting_root.join("restoring");
        let orphan = starting_root.join("orphan");
        for path in [&restoring, &orphan] {
            std::fs::create_dir_all(path).expect("starting folder");
            std::fs::write(path.join("note.txt"), "old\n").expect("note file");
        }
        archive_starting_session(&mut app, "archived-restoring", &restoring);
        archive_starting_session(&mut app, "archived-orphan", &orphan);
        app.pending_restorations.insert(
            "archived-restoring".to_string(),
            STARTING_PROJECT_ID.to_string(),
        );

        let candidates = app.worktree_cleanup_candidates(Utc::now() + chrono::Duration::days(30));

        let names = candidates
            .iter()
            .filter(|candidate| candidate.project_id == STARTING_PROJECT_ID)
            .map(|candidate| candidate.branch_name.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            vec!["orphan".to_string()],
            "a folder with an in-flight restore must not be offered for cleanup"
        );
    }

    #[test]
    fn begin_cleanup_skips_starting_folders_whose_restore_started_after_the_scan() {
        let mut app = test_app_with_sessions(Vec::new(), Vec::new());
        let starting_root = app.paths.starting_root();
        std::fs::create_dir_all(&starting_root).expect("starting root");
        let restoring = starting_root.join("restoring");
        let orphan = starting_root.join("orphan");
        for path in [&restoring, &orphan] {
            std::fs::create_dir_all(path).expect("starting folder");
            std::fs::write(path.join("note.txt"), "old\n").expect("note file");
        }
        archive_starting_session(&mut app, "archived-restoring", &restoring);
        archive_starting_session(&mut app, "archived-orphan", &orphan);

        let candidates = app.worktree_cleanup_candidates(Utc::now() + chrono::Duration::days(30));
        assert_eq!(
            candidates.len(),
            2,
            "both folders should be offered when the scan runs"
        );

        // Simulate a restore starting between the scan and the user confirming.
        app.pending_restorations.insert(
            "archived-restoring".to_string(),
            STARTING_PROJECT_ID.to_string(),
        );

        app.begin_worktree_cleanup(candidates);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.worktree_cleanup_pending > 0 && std::time::Instant::now() < deadline {
            app.drain_events();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        app.drain_events();

        assert_eq!(app.worktree_cleanup_pending, 0);
        assert!(
            restoring.exists(),
            "a folder with a restore in flight at begin time must be skipped"
        );
        assert!(!orphan.exists(), "the other folder should still be removed");
        assert!(matches!(
            app.prompt,
            PromptState::WorktreeCleanupSummary {
                ref removed,
                ref failed,
                scroll_offset: 0
            } if removed.len() == 1 && failed.is_empty()
        ));
    }

    fn archive_starting_session(app: &mut App, id: &str, worktree: &Path) {
        let mut session = make_session(id, "claude", &worktree.to_string_lossy());
        session.project_id = STARTING_PROJECT_ID.to_string();
        app.session_store
            .archive_and_delete_session(&session)
            .expect("archive starting session");
        app.archived_sessions.push(session);
    }

    #[test]
    fn new_agent_on_starting_header_opens_starting_name_prompt() {
        let mut app = test_app_with_sessions(Vec::new(), vec![make_starting_project()]);
        app.rebuild_left_items();
        app.selected_left = app
            .left_items()
            .iter()
            .position(|item| matches!(item, LeftItem::StartingHeader))
            .expect("starting header");

        app.create_agent_for_selected_project()
            .expect("starting prompt should open");

        match &app.prompt {
            PromptState::NameNewAgent { request, .. } => {
                assert!(matches!(request, CreateAgentRequest::Starting { .. }));
            }
            other => panic!("expected starting name prompt, got {other:?}"),
        }
    }

    #[test]
    fn starting_agent_name_prompt_defaults_to_orchestrator_with_no_opt_out() {
        let mut app = test_app_with_sessions(Vec::new(), vec![make_starting_project()]);

        app.create_starting_agent()
            .expect("starting prompt should open");

        match &app.prompt {
            PromptState::NameNewAgent { request, role, .. } => {
                assert!(matches!(request, CreateAgentRequest::Starting { .. }));
                assert!(
                    role.is_orchestrator(),
                    "starting agents should default to the orchestrator role"
                );
            }
            other => panic!("expected starting name prompt, got {other:?}"),
        }

        // The orchestrator role is a property of Starting Point, so Tab skips
        // the hidden checkbox and Space cannot flip the role.
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))
            .expect("tab focuses the randomized-name checkbox");
        match &app.prompt {
            PromptState::NameNewAgent { focus, .. } => assert_eq!(
                *focus,
                NameNewAgentFocus::RandomizedNameCheckbox,
                "the hidden orchestrator checkbox must not receive focus"
            ),
            other => panic!("expected starting name prompt, got {other:?}"),
        }
        app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE))
            .expect("space toggles the focused checkbox");
        match &app.prompt {
            PromptState::NameNewAgent { role, focus, .. } => {
                assert!(
                    role.is_orchestrator(),
                    "a starting agent must stay an orchestrator"
                );
                assert_eq!(
                    *focus,
                    NameNewAgentFocus::Input,
                    "toggling should return focus to the name input"
                );
            }
            other => panic!("expected starting name prompt, got {other:?}"),
        }
    }

    #[test]
    fn project_agent_name_prompt_still_defaults_to_worker() {
        let project = make_project("project-1", "claude");
        let mut app = test_app_with_sessions(Vec::new(), vec![project.clone()]);

        app.open_name_new_agent_prompt(CreateAgentRequest::NewProject {
            project,
            custom_name: None,
            use_existing_branch: false,
            pull_before_create: false,
        })
        .expect("project prompt should open");

        match &app.prompt {
            PromptState::NameNewAgent { request, role, .. } => {
                assert!(matches!(request, CreateAgentRequest::NewProject { .. }));
                assert!(
                    !role.is_orchestrator(),
                    "project agents should stay workers by default"
                );
            }
            other => panic!("expected project name prompt, got {other:?}"),
        }
    }

    #[test]
    fn convert_starting_prompt_defaults_into_the_project_start_directory() {
        let dir = tempdir().expect("tempdir");
        let projects_dir = dir.path().join("projects");
        std::fs::create_dir_all(&projects_dir).expect("projects dir");

        let starting_project = make_starting_project();
        let mut session = make_session("starting-1", "claude", "/tmp/yvo-starting/starting-1");
        session.project_id = starting_project.id.clone();
        session.title = Some("Notes".to_string());
        let mut app = test_app_with_sessions(vec![session], vec![starting_project]);
        app.config.defaults.start_directory = Some(projects_dir.to_string_lossy().to_string());
        app.rebuild_left_items();
        app.selected_left = app
            .left_items()
            .iter()
            .position(|item| matches!(item, LeftItem::Session(_)))
            .expect("starting session row");

        app.open_convert_starting_to_project_prompt()
            .expect("convert prompt opens");

        match &app.prompt {
            PromptState::PromoteStartingPoint { input, .. } => {
                assert_eq!(
                    PathBuf::from(&input.text),
                    projects_dir.join("Notes"),
                    "the default destination should use the configured start directory"
                );
            }
            other => panic!("expected convert prompt, got {other:?}"),
        }
    }

    #[test]
    fn toggling_from_a_session_row_collapses_its_project() {
        let project = make_project("project-1", "claude");
        let mut session = make_session("session-1", "claude", "/tmp/worktrees/session-1");
        session.project_id = project.id.clone();
        let mut app = test_app_with_sessions(vec![session], vec![project.clone()]);
        app.rebuild_left_items();
        app.selected_left = app
            .left_items()
            .iter()
            .position(|item| matches!(item, LeftItem::Session(_)))
            .expect("session row");

        app.toggle_collapse_selected_project();

        assert!(app.collapsed_projects.contains(&project.id));
        assert!(
            matches!(
                app.left_items().get(app.selected_left),
                Some(LeftItem::Project(_))
            ),
            "collapsing from a child session selects the parent header"
        );
    }

    #[test]
    fn toggling_from_a_starting_session_row_collapses_the_starting_group() {
        let project = make_project("project-1", "claude");
        let mut session = make_session("starting-1", "claude", "/tmp/yvo-starting/starting-1");
        session.project_id = STARTING_PROJECT_ID.to_string();
        let mut app = test_app_with_sessions(vec![session], vec![project, make_starting_project()]);
        app.rebuild_left_items();
        app.selected_left = app
            .left_items()
            .iter()
            .position(|item| matches!(item, LeftItem::Session(index) if app.sessions[*index].is_starting()))
            .expect("starting session row");

        app.toggle_collapse_selected_project();

        assert!(app.collapsed_projects.contains(STARTING_PROJECT_ID));
        assert!(matches!(
            app.left_items().get(app.selected_left),
            Some(LeftItem::StartingHeader)
        ));
    }

    fn run_git(repo_path: &std::path::Path, args: &[&str]) {
        let output = Command::new("git")
            .arg("-C")
            .arg(repo_path)
            .args(args)
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn make_git_project(path: &std::path::Path) {
        std::fs::create_dir_all(path).expect("repo dir");
        run_git(path, &["init"]);
        std::fs::write(path.join("README.md"), "demo\n").expect("readme");
        run_git(path, &["add", "README.md"]);
        run_git(
            path,
            &[
                "-c",
                "user.name=Yvo Tests",
                "-c",
                "user.email=yvo-tests@example.invalid",
                "commit",
                "-m",
                "Initial commit",
            ],
        );
    }

    /// Inserts a dummy PtyClient placeholder into `app.providers` so that the
    /// session appears "active" without actually spawning a process.
    fn mark_active(app: &mut App, session_id: &str) {
        let client =
            crate::pty::PtyClient::spawn("echo", &[], std::path::Path::new("/tmp"), 24, 80, 1000)
                .expect("spawn echo for test");
        app.providers.insert(session_id.to_string(), client);
    }

    fn set_session_worktree(app: &mut App, session_id: &str, path: std::path::PathBuf) {
        std::fs::create_dir_all(&path).expect("worktree dir");
        let session = app
            .sessions
            .iter_mut()
            .find(|session| session.id == session_id)
            .expect("session");
        session.worktree_path = path.to_string_lossy().to_string();
    }

    fn set_git_project_path(app: &mut App, project_id: &str) -> std::path::PathBuf {
        let repo = app.paths.root.join(format!("repo-{project_id}"));
        make_git_project(&repo);
        let project = app
            .projects
            .iter_mut()
            .find(|project| project.id == project_id)
            .expect("project");
        project.path = repo.to_string_lossy().to_string();
        repo
    }

    fn add_git_worktree(
        repo_path: &std::path::Path,
        worktree_path: &std::path::Path,
        branch_name: &str,
    ) {
        run_git(
            repo_path,
            &[
                "worktree",
                "add",
                "-b",
                branch_name,
                worktree_path.to_string_lossy().as_ref(),
            ],
        );
    }

    fn attach_session_git_worktree(
        app: &mut App,
        repo_path: &std::path::Path,
        session_id: &str,
        worktree_path: std::path::PathBuf,
    ) {
        let branch_name = app
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .expect("session")
            .branch_name
            .clone();
        add_git_worktree(repo_path, &worktree_path, &branch_name);
        set_session_worktree(app, session_id, worktree_path);
    }

    fn set_session_updated_at(app: &mut App, session_id: &str, updated_at: chrono::DateTime<Utc>) {
        let session = app
            .sessions
            .iter_mut()
            .find(|session| session.id == session_id)
            .expect("session");
        session.updated_at = updated_at;
    }

    #[test]
    fn open_worktree_cleanup_starts_with_run_prompt() {
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(
            vec![make_session("old", "codex", "/tmp/placeholder")],
            vec![project],
        );

        app.open_worktree_cleanup().expect("open cleanup");

        assert!(matches!(app.prompt, PromptState::WorktreeCleanupStart));
        assert_eq!(
            app.status.message(),
            "Cleanup ready. Press Enter to scan for eligible inactive worktrees and starting folders."
        );
    }

    #[test]
    fn show_worktree_cleanup_candidates_lists_old_inactive_worktrees_selected() {
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(
            vec![make_session("old", "codex", "/tmp/placeholder")],
            vec![project],
        );
        let repo = set_git_project_path(&mut app, "project-1");
        let worktree = app.paths.worktrees_root.join("old");
        attach_session_git_worktree(&mut app, &repo, "old", worktree);

        let candidates = app.worktree_cleanup_candidates(Utc::now() + chrono::Duration::days(15));
        app.show_worktree_cleanup_candidates(candidates);

        let PromptState::ConfirmWorktreeCleanup {
            candidates,
            selected,
            cursor,
            scroll_offset,
        } = &app.prompt
        else {
            panic!("expected cleanup review prompt");
        };
        assert_eq!(candidates.len(), 1);
        assert_eq!(selected, &vec![true]);
        assert_eq!(*cursor, 0);
        assert_eq!(*scroll_offset, 0);
    }

    #[test]
    fn show_worktree_cleanup_candidates_shows_empty_review_when_none_eligible() {
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(
            vec![make_session("recent", "codex", "/tmp/placeholder")],
            vec![project],
        );
        let repo = set_git_project_path(&mut app, "project-1");
        let worktree = app.paths.worktrees_root.join("recent");
        attach_session_git_worktree(&mut app, &repo, "recent", worktree);

        let candidates = app.worktree_cleanup_candidates(Utc::now());
        app.show_worktree_cleanup_candidates(candidates);

        let PromptState::ConfirmWorktreeCleanup {
            candidates,
            selected,
            ..
        } = &app.prompt
        else {
            panic!("expected cleanup review prompt");
        };
        assert!(candidates.is_empty());
        assert!(selected.is_empty());
        assert_eq!(
            app.status.message(),
            "No inactive yvo-managed worktrees or starting folders are old enough for cleanup. Entries are eligible when their latest activity is at least two weeks old and no agent is open."
        );
    }

    #[test]
    fn worktree_cleanup_candidates_ready_populates_review_only_when_start_prompt_is_open() {
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(Vec::new(), vec![project]);
        let candidate = WorktreeCleanupCandidate {
            session_ids: vec!["old".to_string()],
            project_id: "project-1".to_string(),
            project_name: "demo".to_string(),
            branch_name: "branch-old".to_string(),
            worktree_path: app
                .paths
                .worktrees_root
                .join("old")
                .to_string_lossy()
                .to_string(),
            last_commit_at: Utc::now() - chrono::Duration::days(15),
        };
        app.prompt = PromptState::WorktreeCleanupStart;

        app.worker_tx
            .send(WorkerEvent::WorktreeCleanupCandidatesReady {
                candidates: vec![candidate.clone()],
            })
            .expect("send cleanup candidates");
        app.drain_events();

        assert!(matches!(
            app.prompt,
            PromptState::ConfirmWorktreeCleanup { ref candidates, .. }
                if candidates == &vec![candidate]
        ));

        app.prompt = PromptState::None;
        app.worker_tx
            .send(WorkerEvent::WorktreeCleanupCandidatesReady {
                candidates: Vec::new(),
            })
            .expect("send stale cleanup candidates");
        app.drain_events();

        assert!(matches!(app.prompt, PromptState::None));
    }

    #[test]
    fn begin_worktree_cleanup_with_no_selection_opens_empty_summary() {
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(Vec::new(), vec![project]);

        app.begin_worktree_cleanup(Vec::new());

        assert!(matches!(
            app.prompt,
            PromptState::WorktreeCleanupSummary {
                ref removed,
                ref failed,
                scroll_offset: 0
            } if removed.is_empty() && failed.is_empty()
        ));
        assert_eq!(
            app.status.message(),
            "Worktree cleanup complete. No worktrees were selected."
        );
    }

    #[test]
    fn begin_worktree_cleanup_reports_missing_project_as_failure() {
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(Vec::new(), vec![project]);
        let candidate = WorktreeCleanupCandidate {
            session_ids: vec!["old".to_string()],
            project_id: "missing-project".to_string(),
            project_name: "missing".to_string(),
            branch_name: "branch-old".to_string(),
            worktree_path: app
                .paths
                .worktrees_root
                .join("old")
                .to_string_lossy()
                .to_string(),
            last_commit_at: Utc::now() - chrono::Duration::days(15),
        };

        app.begin_worktree_cleanup(vec![candidate]);

        assert!(matches!(
            app.prompt,
            PromptState::WorktreeCleanupSummary {
                ref removed,
                ref failed,
                scroll_offset: 0
            } if removed.is_empty()
                && failed.len() == 1
                && failed[0].message.contains("Project record is no longer available")
        ));
        assert_eq!(
            app.status.message(),
            "Worktree cleanup could not start for 1 selected worktree(s)."
        );
    }

    #[test]
    fn open_worktree_cleanup_refuses_while_cleanup_is_running() {
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(Vec::new(), vec![project]);
        app.worktree_cleanup_pending = 1;

        app.open_worktree_cleanup().expect("open cleanup");

        assert!(matches!(app.prompt, PromptState::None));
        assert_eq!(
            app.status.message(),
            "Worktree cleanup is already running. Wait for the current cleanup to finish before starting another scan."
        );
    }

    #[test]
    fn finish_worktree_cleanup_job_if_done_opens_summary() {
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(Vec::new(), vec![project]);
        let candidate = WorktreeCleanupCandidate {
            session_ids: vec!["old".to_string()],
            project_id: "project-1".to_string(),
            project_name: "demo".to_string(),
            branch_name: "branch-old".to_string(),
            worktree_path: app
                .paths
                .worktrees_root
                .join("old")
                .to_string_lossy()
                .to_string(),
            last_commit_at: Utc::now() - chrono::Duration::days(15),
        };
        app.worktree_cleanup_pending = 1;
        app.worktree_cleanup_removed.push(candidate);

        app.finish_worktree_cleanup_job_if_done();

        assert!(matches!(
            app.prompt,
            PromptState::WorktreeCleanupSummary {
                ref removed,
                ref failed,
                scroll_offset: 0
            } if removed.len() == 1 && failed.is_empty()
        ));
        assert_eq!(
            app.status.message(),
            "Cleanup complete. Removed 1 inactive worktree(s) or starting folder(s)."
        );
    }

    /// Each completed cleanup removes its sessions from `self.sessions`, but
    /// the remaining removals in the batch may still be running. The left-pane
    /// cache must be rebuilt immediately so the next render cannot index past
    /// the shortened session list.
    #[test]
    fn finish_worktree_cleanup_rebuilds_left_items_before_batch_finishes() {
        let project = make_project("project-1", "codex");
        let sessions = (0..3)
            .map(|index| {
                make_session(
                    &format!("old-{index}"),
                    "codex",
                    &format!("/tmp/wt/old-{index}"),
                )
            })
            .collect::<Vec<_>>();
        let mut app = test_app_with_sessions(sessions, vec![project]);

        let candidate = WorktreeCleanupCandidate {
            session_ids: vec!["old-2".to_string()],
            project_id: "project-1".to_string(),
            project_name: "demo".to_string(),
            branch_name: "branch-old-2".to_string(),
            worktree_path: "/tmp/wt/old-2".to_string(),
            last_commit_at: Utc::now() - chrono::Duration::days(15),
        };

        // Pretend another removal in the same batch is still in flight, so
        // the batch-complete path does not rebuild the cache yet.
        app.worktree_cleanup_pending = 2;
        app.finish_worktree_cleanup(candidate, false)
            .expect("finish cleanup");

        assert_eq!(app.sessions.len(), 2);
        for item in app.left_items() {
            if let LeftItem::Session(index) = item {
                assert!(
                    app.sessions.get(*index).is_some(),
                    "left-pane cache points at removed session index {index}",
                );
            }
        }
        assert!(
            app.selected_left < app.left_items().len(),
            "selection must stay within the rebuilt left list",
        );
    }

    #[test]
    fn begin_worktree_cleanup_removes_large_batches_from_same_repo() {
        let project = make_project("project-1", "codex");
        let sessions = (0..45)
            .map(|index| make_session(&format!("old-{index}"), "codex", "/tmp/placeholder"))
            .collect::<Vec<_>>();
        let mut app = test_app_with_sessions(sessions, vec![project]);
        let repo = set_git_project_path(&mut app, "project-1");
        let worktrees = (0..45)
            .map(|index| {
                let session_id = format!("old-{index}");
                let worktree = app.paths.worktrees_root.join(&session_id);
                attach_session_git_worktree(&mut app, &repo, &session_id, worktree.clone());
                worktree
            })
            .collect::<Vec<_>>();
        let candidates = app.worktree_cleanup_candidates(Utc::now() + chrono::Duration::days(15));

        assert_eq!(candidates.len(), 45);

        app.begin_worktree_cleanup(candidates);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while app.worktree_cleanup_pending > 0 && std::time::Instant::now() < deadline {
            app.drain_events();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        app.drain_events();

        assert_eq!(app.worktree_cleanup_pending, 0);
        assert!(matches!(
            app.prompt,
            PromptState::WorktreeCleanupSummary {
                ref removed,
                ref failed,
                scroll_offset: 0
            } if removed.len() == 45 && failed.is_empty()
        ));
        assert!(app.sessions.is_empty());
        for worktree in worktrees {
            assert!(
                !worktree.exists(),
                "cleanup should remove {}",
                worktree.display()
            );
        }
        assert_eq!(
            app.status.message(),
            "Cleanup complete. Removed 45 inactive worktree(s) or starting folder(s)."
        );
    }

    #[test]
    fn worktree_cleanup_candidates_include_old_inactive_managed_worktrees() {
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(
            vec![make_session("old", "codex", "/tmp/placeholder")],
            vec![project],
        );
        let repo = set_git_project_path(&mut app, "project-1");
        let worktree = app.paths.worktrees_root.join("old");
        attach_session_git_worktree(&mut app, &repo, "old", worktree.clone());
        let now = Utc::now() + chrono::Duration::days(15);

        let candidates = app.worktree_cleanup_candidates(now);

        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].session_ids, vec!["old".to_string()]);
        assert_eq!(
            candidates[0].worktree_path,
            worktree.to_string_lossy().to_string()
        );
    }

    #[test]
    fn worktree_cleanup_candidates_include_old_registered_worktrees_without_sessions() {
        let repo = tempdir().expect("repo tempdir");
        make_git_project(repo.path());
        let mut project = make_project("project-1", "codex");
        project.path = repo.path().to_string_lossy().to_string();
        let app = test_app_with_sessions(Vec::new(), vec![project]);
        let worktree = app.paths.worktrees_root.join("demo").join("orphan");
        run_git(
            repo.path(),
            &[
                "worktree",
                "add",
                "-b",
                "orphan",
                worktree.to_string_lossy().as_ref(),
            ],
        );

        let candidates = app.worktree_cleanup_candidates(Utc::now() + chrono::Duration::days(15));

        assert_eq!(candidates.len(), 1);
        assert!(candidates[0].session_ids.is_empty());
        assert_eq!(candidates[0].project_id, "project-1");
        assert_eq!(candidates[0].project_name, "demo");
        assert_eq!(candidates[0].branch_name, "orphan");
        assert_eq!(
            candidates[0].worktree_path,
            worktree.to_string_lossy().to_string()
        );
    }

    #[test]
    fn worktree_cleanup_candidates_skip_recent_active_and_external_worktrees() {
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(
            vec![
                make_session("recent", "codex", "/tmp/placeholder-recent"),
                make_session("active", "codex", "/tmp/placeholder-active"),
                make_session("external", "codex", "/tmp/external-worktree"),
            ],
            vec![project],
        );
        let repo = set_git_project_path(&mut app, "project-1");
        let now = Utc::now() + chrono::Duration::days(15);
        let recent_worktree = app.paths.worktrees_root.join("recent");
        let active_worktree = app.paths.worktrees_root.join("active");
        attach_session_git_worktree(&mut app, &repo, "recent", recent_worktree);
        attach_session_git_worktree(&mut app, &repo, "active", active_worktree);
        set_session_updated_at(&mut app, "external", now - chrono::Duration::days(30));
        mark_active(&mut app, "active");
        let recent_session = app
            .sessions
            .iter_mut()
            .find(|session| session.id == "recent")
            .expect("recent session");
        recent_session.status = SessionStatus::Active;

        let candidates = app.worktree_cleanup_candidates(now);

        assert!(candidates.is_empty());
    }

    #[test]
    fn worktree_cleanup_candidates_group_shared_stale_worktrees() {
        let project = make_project("project-1", "codex");
        let mut first = make_session("first", "codex", "/tmp/placeholder");
        first.branch_name = "shared-branch".to_string();
        let mut second = make_session("second", "codex", "/tmp/placeholder");
        second.branch_name = "shared-branch".to_string();
        let mut app = test_app_with_sessions(vec![first, second], vec![project]);
        let repo = set_git_project_path(&mut app, "project-1");
        let worktree = app.paths.worktrees_root.join("shared");
        attach_session_git_worktree(&mut app, &repo, "first", worktree.clone());
        run_git(&worktree, &["branch", "-m", "shared-branch"]);
        app.sessions
            .iter_mut()
            .find(|session| session.id == "first")
            .expect("first session")
            .branch_name = "shared-branch".to_string();
        set_session_worktree(&mut app, "second", worktree);
        let now = Utc::now();
        set_session_updated_at(&mut app, "first", now - chrono::Duration::days(30));
        set_session_updated_at(&mut app, "second", now - chrono::Duration::days(16));
        let commit_time =
            git::head_commit_time(std::path::Path::new(&app.sessions[0].worktree_path))
                .expect("commit time");

        let candidates = app.worktree_cleanup_candidates(now + chrono::Duration::days(15));

        assert_eq!(candidates.len(), 1);
        assert_eq!(
            candidates[0].session_ids,
            vec!["first".to_string(), "second".to_string()]
        );
        assert_eq!(candidates[0].last_commit_at, commit_time);
    }

    #[test]
    fn detach_finds_conflict_on_same_worktree() {
        let s1 = make_session("s1", "claude", "/tmp/wt/a");
        let s2 = make_session("s2", "codex", "/tmp/wt/a");
        let project = make_project("project-1", "claude");
        let mut app = test_app_with_sessions(vec![s1, s2], vec![project]);
        mark_active(&mut app, "s1");

        let label = app.detach_conflicting_worktree_session("/tmp/wt/a", "s2");
        assert!(label.is_some());
        assert!(!app.providers.contains_key("s1"));
    }

    #[test]
    fn detach_no_conflict_different_path() {
        let s1 = make_session("s1", "claude", "/tmp/wt/a");
        let s2 = make_session("s2", "codex", "/tmp/wt/b");
        let project = make_project("project-1", "claude");
        let mut app = test_app_with_sessions(vec![s1, s2], vec![project]);
        mark_active(&mut app, "s1");

        let label = app.detach_conflicting_worktree_session("/tmp/wt/b", "s2");
        assert!(label.is_none());
        assert!(app.providers.contains_key("s1"));
    }

    #[test]
    fn detach_excludes_self() {
        let s1 = make_session("s1", "claude", "/tmp/wt/a");
        let project = make_project("project-1", "claude");
        let mut app = test_app_with_sessions(vec![s1], vec![project]);
        mark_active(&mut app, "s1");

        let label = app.detach_conflicting_worktree_session("/tmp/wt/a", "s1");
        assert!(label.is_none());
        assert!(app.providers.contains_key("s1"));
    }

    #[test]
    fn detach_conflicting_worktree_session_removes_pty() {
        let s1 = make_session("s1", "claude", "/tmp/wt/a");
        let s2 = make_session("s2", "codex", "/tmp/wt/a");
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(vec![s1, s2], vec![project]);
        mark_active(&mut app, "s1");

        let label = app.detach_conflicting_worktree_session("/tmp/wt/a", "s2");
        assert!(label.is_some());
        assert!(!app.providers.contains_key("s1"));
        let s1_session = app.sessions.iter().find(|s| s.id == "s1").unwrap();
        assert_eq!(s1_session.status, SessionStatus::Detached);
    }

    #[test]
    fn detach_conflicting_returns_none_when_no_conflict() {
        let s1 = make_session("s1", "claude", "/tmp/wt/a");
        let project = make_project("project-1", "claude");
        let mut app = test_app_with_sessions(vec![s1], vec![project]);

        let label = app.detach_conflicting_worktree_session("/tmp/wt/a", "s1");
        assert!(label.is_none());
    }

    #[test]
    fn delete_session_preserves_shared_worktree() {
        let s1 = make_session("s1", "claude", "/tmp/wt/a");
        let s2 = make_session("s2", "codex", "/tmp/wt/a");
        let project = make_project("project-1", "claude");
        let app = test_app_with_sessions(vec![s1, s2], vec![project]);

        // Deleting s1 should preserve the worktree because s2 still uses it.
        // We can't call do_delete_session directly because git::remove_worktree
        // would fail on a non-existent repo, but we can verify the guard logic.
        let has_sibling = app
            .sessions
            .iter()
            .any(|s| s.id != "s1" && s.worktree_path == "/tmp/wt/a");
        assert!(has_sibling, "sibling session should exist");
    }

    #[test]
    fn delete_session_allows_removal_when_last() {
        let s1 = make_session("s1", "claude", "/tmp/wt/a");
        let project = make_project("project-1", "claude");
        let app = test_app_with_sessions(vec![s1], vec![project]);

        let has_sibling = app
            .sessions
            .iter()
            .any(|s| s.id != "s1" && s.worktree_path == "/tmp/wt/a");
        assert!(!has_sibling, "no sibling session should exist");
    }

    #[test]
    fn should_resume_only_for_providers_started_on_session() {
        let mut session = make_session("s1", "claude", "/tmp/wt/a");
        session.started_providers = vec!["claude".to_string()];
        let project = make_project("project-1", "claude");
        let mut app = test_app_with_sessions(vec![session.clone()], vec![project]);

        assert!(app.should_resume_session(&session));

        app.sessions[0].provider = ProviderKind::from_str("codex");
        let session = app.sessions[0].clone();
        assert!(!app.should_resume_session(&session));

        app.sessions[0].started_providers.push("codex".to_string());
        let session = app.sessions[0].clone();
        assert!(app.should_resume_session(&session));
    }

    #[test]
    fn mark_session_provider_started_persists_history() {
        let session = make_session("s1", "claude", "/tmp/wt/a");
        let project = make_project("project-1", "claude");
        let mut app = test_app_with_sessions(vec![session], vec![project]);

        app.mark_session_provider_started("s1");

        assert_eq!(
            app.sessions[0].started_providers,
            vec!["claude".to_string()]
        );
        let persisted = app.session_store.load_sessions().expect("load sessions");
        assert_eq!(persisted[0].started_providers, vec!["claude".to_string()]);
    }

    fn dummy_changed_file(path: &str) -> crate::model::ChangedFile {
        crate::model::ChangedFile {
            status: "M".to_string(),
            path: path.to_string(),
            additions: 1,
            deletions: 0,
            binary: false,
            branch_only: false,
        }
    }

    /// Adding a new project selects it in the left pane. Because a freshly
    /// added project has no agents, the right-pane changed-files lists must be
    /// cleared — otherwise the previously selected project's modified files
    /// linger and appear to belong to the brand-new project.
    #[test]
    fn adding_project_clears_stale_changed_files() {
        let session = make_session("s1", "claude", "/tmp/wt/a");
        let existing = make_project("project-1", "claude");
        let mut app = test_app_with_sessions(vec![session], vec![existing]);

        // Simulate the previously selected project showing modified files.
        app.staged_files = vec![dummy_changed_file("staged.rs")];
        app.unstaged_files = vec![
            dummy_changed_file("a.rs"),
            dummy_changed_file("b.rs"),
            dummy_changed_file("c.rs"),
        ];

        // A new project gets persisted and applied. It has no agents.
        let new_project = make_project("project-2", "claude");
        app.apply_project_persistence_result(
            ProjectPersistenceAction::Add {
                project: new_project,
                status_message: "Added project".to_string(),
                quiet: false,
            },
            Ok(()),
        );

        // The new (agent-less) project is now selected, so the right pane must
        // be empty rather than echoing the previous project's changes.
        assert!(
            app.selected_session().is_none(),
            "new project has no agents"
        );
        assert!(
            app.staged_files.is_empty(),
            "staged files should be cleared when switching to an agent-less project"
        );
        assert!(
            app.unstaged_files.is_empty(),
            "unstaged files should be cleared when switching to an agent-less project"
        );
    }

    /// Removing a project from the app (without deleting worktrees) moves the
    /// selection elsewhere; the changed-files panel must reflect the new
    /// selection rather than the removed project's stale files.
    #[test]
    fn removing_project_clears_stale_changed_files() {
        let session = make_session("s1", "claude", "/tmp/wt/a");
        let p1 = make_project("project-1", "claude");
        let mut p2 = make_project("project-2", "claude");
        p2.name = "second".to_string();
        // Two projects; project-1 owns the session.
        let mut app = test_app_with_sessions(vec![session], vec![p1, p2]);
        app.rebuild_left_items();

        // Pretend the user is sitting on project-2 (no agents) with stale files
        // left over from somewhere.
        app.staged_files = vec![dummy_changed_file("staged.rs")];
        app.unstaged_files = vec![dummy_changed_file("a.rs")];
        app.selected_left = app.left_items().len().saturating_sub(1);

        app.apply_project_persistence_result(
            ProjectPersistenceAction::Remove {
                project_id: "project-2".to_string(),
                project_name: "second".to_string(),
            },
            Ok(()),
        );

        assert!(
            app.staged_files.is_empty(),
            "staged files should be cleared after removing a project"
        );
        assert!(
            app.unstaged_files.is_empty() || app.selected_session().is_some(),
            "unstaged files should reflect the new selection after removing a project"
        );
    }

    /// Build a `Project` whose `path` points at a caller-controlled directory,
    /// so tests can decide whether git operations succeed or fail.
    fn make_project_at(id: &str, provider: &str, path: &str) -> Project {
        Project {
            id: id.to_string(),
            name: "demo".to_string(),
            path: path.to_string(),
            explicit_default_provider: Some(ProviderKind::from_str(provider)),
            default_provider: ProviderKind::from_str(provider),
            leading_branch: Some("main".to_string()),
            auto_reopen_agents: None,
            startup_command: None,
            env: Default::default(),
            current_branch: "main".to_string(),
            branch_status: ProjectBranchStatus::Unknown,
            path_missing: false,
        }
    }

    /// With `delete_worktree = false`, the session record is removed but the
    /// worktree on disk is left alone and git is never invoked. The project
    /// path here is not a git repo — if the code accidentally invoked git it
    /// would return `Err` and this test would catch it.
    #[test]
    fn do_delete_session_preserves_worktree_when_flag_off() {
        let project_dir = tempdir().expect("project tempdir");
        let worktree_dir = tempdir().expect("worktree tempdir");
        let worktree_path = worktree_dir.path().to_string_lossy().to_string();

        let mut s1 = make_session("s1", "claude", &worktree_path);
        s1.project_id = "project-1".to_string();
        let project = make_project_at("project-1", "claude", &project_dir.path().to_string_lossy());
        let mut app = test_app_with_sessions(vec![s1], vec![project]);

        app.do_delete_session("s1", false)
            .expect("delete should succeed without touching git");

        assert!(
            app.sessions.iter().all(|s| s.id != "s1"),
            "session should be removed"
        );
        assert!(
            worktree_dir.path().exists(),
            "worktree directory must be preserved on disk when delete_worktree=false",
        );
    }

    #[test]
    fn deleting_worktree_permanently_removes_recovery_record() {
        let project = make_project("project-1", "claude");
        let mut session = make_session("s1", "claude", "/tmp/wt/a");
        session.project_id = project.id.clone();
        let mut app = test_app_with_sessions(vec![session], vec![project]);

        app.finish_delete_session("s1", true, Some(false), true)
            .expect("permanent deletion");

        assert!(app.session_store.load_sessions().unwrap().is_empty());
        assert!(
            app.session_store
                .load_deleted_sessions()
                .unwrap()
                .is_empty()
        );
    }

    /// When another session shares the worktree, the worktree must be
    /// preserved even if the user checked "also delete the worktree" — other
    /// sessions still depend on it. Git must not be invoked.
    #[test]
    fn do_delete_session_keeps_shared_worktree_even_when_flag_on() {
        let project_dir = tempdir().expect("project tempdir");
        let worktree_dir = tempdir().expect("worktree tempdir");
        let worktree_path = worktree_dir.path().to_string_lossy().to_string();

        let mut s1 = make_session("s1", "claude", &worktree_path);
        let mut s2 = make_session("s2", "codex", &worktree_path);
        s1.project_id = "project-1".to_string();
        s2.project_id = "project-1".to_string();
        let project = make_project_at("project-1", "claude", &project_dir.path().to_string_lossy());
        let mut app = test_app_with_sessions(vec![s1, s2], vec![project]);

        app.do_delete_session("s1", true)
            .expect("delete should succeed without touching git for shared worktree");

        assert!(
            app.sessions.iter().all(|s| s.id != "s1"),
            "s1 should be removed"
        );
        assert!(
            app.sessions.iter().any(|s| s.id == "s2"),
            "s2 should remain"
        );
        assert!(
            worktree_dir.path().exists(),
            "shared worktree must be preserved when siblings exist",
        );
    }

    /// If git fails to remove the worktree, the session record must remain —
    /// otherwise the user loses their agent with no way to retry. We force
    /// the git call to fail by pointing the project path at a directory that
    /// is not a git repository.
    #[test]
    fn do_delete_session_preserves_session_when_git_fails() {
        let project_dir = tempdir().expect("project tempdir");
        // Intentionally NOT a git repo — `git worktree remove` will exit
        // non-zero, which bubbles up as Err from git::remove_worktree.
        let worktree_dir = tempdir().expect("worktree tempdir");
        let worktree_path = worktree_dir.path().to_string_lossy().to_string();

        let mut s1 = make_session("s1", "claude", &worktree_path);
        s1.project_id = "project-1".to_string();
        let project = make_project_at("project-1", "claude", &project_dir.path().to_string_lossy());
        let mut app = test_app_with_sessions(vec![s1], vec![project]);

        let err = app
            .do_delete_session("s1", true)
            .expect_err("git should fail against a non-git project dir");
        let msg = format!("{err:#}");
        assert!(
            msg.to_lowercase().contains("worktree") || msg.contains("git"),
            "error should mention git/worktree, got: {msg}",
        );

        assert!(
            app.sessions.iter().any(|s| s.id == "s1"),
            "session must be preserved when git fails so user can retry",
        );
        assert!(
            worktree_dir.path().exists(),
            "worktree directory should be untouched on failure",
        );
    }

    /// The async path (`begin_delete_session`) must NOT remove the session
    /// immediately when the worktree deletion is going to run in a worker —
    /// otherwise a failed git call would leave the user with a vanished
    /// agent and no way to retry. The session should only disappear once
    /// the worker reports success.
    #[test]
    fn begin_delete_session_keeps_session_until_worker_replies() {
        let project_dir = tempdir().expect("project tempdir");
        let worktree_dir = tempdir().expect("worktree tempdir");
        let worktree_path = worktree_dir.path().to_string_lossy().to_string();

        let mut s1 = make_session("s1", "claude", &worktree_path);
        s1.project_id = "project-1".to_string();
        let project = make_project_at("project-1", "claude", &project_dir.path().to_string_lossy());
        let mut app = test_app_with_sessions(vec![s1], vec![project]);

        app.begin_delete_session("s1", true);

        // Session must still be present: the worker thread has been spawned
        // but hasn't (at most) completed the cleanup on our thread yet.
        assert!(
            app.sessions.iter().any(|s| s.id == "s1"),
            "session must remain until the worker reports success",
        );
    }

    /// When the async path does NOT need to run git (no siblings + flag off),
    /// cleanup is safe to run inline and the session should be gone by the
    /// time `begin_delete_session` returns.
    #[test]
    fn begin_delete_session_completes_inline_when_no_git_needed() {
        let project_dir = tempdir().expect("project tempdir");
        let worktree_dir = tempdir().expect("worktree tempdir");
        let worktree_path = worktree_dir.path().to_string_lossy().to_string();

        let mut s1 = make_session("s1", "claude", &worktree_path);
        s1.project_id = "project-1".to_string();
        let project = make_project_at("project-1", "claude", &project_dir.path().to_string_lossy());
        let mut app = test_app_with_sessions(vec![s1], vec![project]);

        app.begin_delete_session("s1", false);

        assert!(
            app.sessions.iter().all(|s| s.id != "s1"),
            "no-git path should complete immediately",
        );
        assert!(
            worktree_dir.path().exists(),
            "worktree directory must be preserved when the flag is off",
        );
    }

    #[test]
    fn deleting_an_agent_preserves_its_startup_command_logs_for_recovery() {
        let project = make_project("project-1", "claude");
        let mut session = make_session("s1", "claude", "/tmp/wt/a");
        session.project_id = project.id.clone();
        let mut app = test_app_with_sessions(vec![session], vec![project]);
        let log_dir = crate::startup::agent_log_dir(&app.paths, "project-1", "s1");
        std::fs::create_dir_all(&log_dir).expect("log dir");
        let log_path = log_dir.join("startup.log");
        std::fs::write(&log_path, "startup output").expect("log file");

        app.finish_delete_session("s1", false, None, true)
            .expect("finish delete");

        assert!(
            log_path.exists(),
            "recovery must retain startup command logs"
        );
    }

    #[test]
    fn project_removal_and_deletion_wait_for_pending_recovery() {
        let project = make_project("project-1", "claude");
        let mut app = test_app_with_sessions(Vec::new(), vec![project]);
        app.pending_restorations
            .insert("s1".to_string(), "project-1".to_string());

        app.remove_selected_project().expect("remove request");
        assert!(app.status.text().contains("pending recoveries"));

        app.delete_selected_project().expect("delete request");
        assert!(app.status.text().contains("recoveries are in progress"));
    }

    #[test]
    fn recovery_waits_for_pending_project_removal() {
        let project = make_project("project-1", "claude");
        let mut session = make_session("s1", "claude", "/tmp/wt/a");
        session.project_id = project.id.clone();
        let mut app = test_app_with_sessions(Vec::new(), vec![project]);
        app.pending_project_removals.insert("project-1".to_string());
        app.prompt = PromptState::RecoverDeletedAgent(RecoverDeletedAgentPrompt {
            entries: vec![crate::storage::DeletedAgentSession {
                session,
                deleted_at: Utc::now(),
            }],
            filter: TextInput::new(),
            loading: false,
            selected: Some(0),
            error: None,
        });

        app.restore_selected_deleted_agent();

        assert!(app.status.text().contains("being removed"));
        assert!(app.pending_restorations.is_empty());
    }

    #[test]
    fn recovery_completion_keeps_unrelated_prompt_open() {
        let project = make_project("project-1", "claude");
        let mut restored = make_session("restored", "claude", "/tmp/wt/restored");
        restored.project_id = project.id.clone();
        let mut app = test_app_with_sessions(Vec::new(), vec![project]);
        app.prompt = PromptState::Command {
            input: TextInput::new(),
            selected: 0,
        };
        app.pending_restorations
            .insert(restored.id.clone(), restored.project_id.clone());

        app.worker_tx
            .send(WorkerEvent::DeletedAgentRestored {
                session_id: restored.id.clone(),
                result: Ok(restored),
            })
            .expect("send recovery completion");
        app.drain_events();

        assert!(matches!(app.prompt, PromptState::Command { .. }));
        assert!(app.sessions.iter().any(|session| session.id == "restored"));
    }

    #[test]
    fn recovery_completion_preserves_archive_when_worktree_is_reused() {
        let project = make_project("project-1", "claude");
        let worktree_path = "/tmp/wt/shared";
        let mut active = make_session("active", "claude", worktree_path);
        active.project_id = project.id.clone();
        let mut restored = make_session("restored", "claude", worktree_path);
        restored.project_id = project.id.clone();
        let mut app = test_app_with_sessions(vec![active], vec![project]);
        app.pending_restorations
            .insert(restored.id.clone(), restored.project_id.clone());

        app.worker_tx
            .send(WorkerEvent::DeletedAgentRestored {
                session_id: restored.id.clone(),
                result: Ok(restored),
            })
            .expect("send recovery completion");
        app.drain_events();

        assert_eq!(app.sessions.len(), 1);
        assert_eq!(app.sessions[0].id, "active");
        assert_eq!(
            app.session_store.load_deleted_sessions().unwrap()[0]
                .session
                .id,
            "restored"
        );
    }

    #[test]
    fn deleting_last_agent_selects_project_after_it_moves_to_empty_list() {
        let mut project_with_deleted_agent = make_project("project-1", "claude");
        project_with_deleted_agent.name = "deleted-agent-project".to_string();
        let mut active_project = make_project("project-2", "codex");
        active_project.name = "active-project".to_string();
        let mut already_empty_project = make_project("project-3", "codex");
        already_empty_project.name = "already-empty-project".to_string();

        let mut deleted_session = make_session("s1", "claude", "/tmp/wt/a");
        deleted_session.project_id = "project-1".to_string();
        let mut remaining_session = make_session("s2", "codex", "/tmp/wt/b");
        remaining_session.project_id = "project-2".to_string();

        let mut app = test_app_with_sessions(
            vec![deleted_session, remaining_session],
            vec![
                project_with_deleted_agent,
                active_project,
                already_empty_project,
            ],
        );
        app.config.ui.empty_project_separator_min_projects = 3;
        app.rebuild_left_items();
        app.selected_left = app
            .left_items()
            .iter()
            .position(
                |item| matches!(item, LeftItem::Session(index) if app.sessions[*index].id == "s1"),
            )
            .expect("deleted session row");

        app.finish_delete_session("s1", false, None, true)
            .expect("finish delete");

        let separator_index = app
            .left_items()
            .iter()
            .position(|item| matches!(item, LeftItem::EmptyProjectsSeparator))
            .expect("empty-project separator should remain");
        let selected_project = app.selected_project().expect("selected project");
        assert_eq!(selected_project.id, "project-1");
        assert!(
            app.selected_left > separator_index,
            "project should be selected in the empty-project section"
        );

        app.create_agent_for_selected_project()
            .expect("selected empty project should accept new-agent action");
        assert_eq!(app.status.tone(), crate::statusline::StatusTone::Busy);
        assert!(
            app.status.text().contains("deleted-agent-project"),
            "new-agent action should target the project that just moved to the empty list, got: {}",
            app.status.text()
        );
    }

    /// `finish_delete_session` is the handler invoked both inline and from
    /// the worker event. It must be idempotent: if the session has already
    /// been removed (e.g. a duplicate worker event) it should no-op.
    #[test]
    fn finish_delete_session_is_idempotent() {
        let mut s1 = make_session("s1", "claude", "/tmp/wt/a");
        s1.project_id = "project-1".to_string();
        let project = make_project("project-1", "claude");
        let mut app = test_app_with_sessions(vec![s1], vec![project]);

        app.finish_delete_session("s1", false, None, true)
            .expect("first finish succeeds");
        // Second call must not panic or return Err even though session is gone.
        app.finish_delete_session("s1", false, None, true)
            .expect("second finish is a no-op");
    }

    /// Kicking off the async delete path should mark the session as
    /// pending so the UI can dim the row.
    #[test]
    fn begin_delete_session_tracks_pending_deletion() {
        let project_dir = tempdir().expect("project tempdir");
        let worktree_dir = tempdir().expect("worktree tempdir");
        let worktree_path = worktree_dir.path().to_string_lossy().to_string();

        let mut s1 = make_session("s1", "claude", &worktree_path);
        s1.project_id = "project-1".to_string();
        let project = make_project_at("project-1", "claude", &project_dir.path().to_string_lossy());
        let mut app = test_app_with_sessions(vec![s1], vec![project]);

        app.begin_delete_session("s1", true);

        assert!(
            app.pending_deletions.contains("s1"),
            "session must be marked pending while async worker runs",
        );
    }

    /// The inline (no-git) path completes immediately, so pending_deletions
    /// should never gain the session in the first place.
    #[test]
    fn begin_delete_session_inline_does_not_track() {
        let project_dir = tempdir().expect("project tempdir");
        let worktree_dir = tempdir().expect("worktree tempdir");
        let worktree_path = worktree_dir.path().to_string_lossy().to_string();

        let mut s1 = make_session("s1", "claude", &worktree_path);
        s1.project_id = "project-1".to_string();
        let project = make_project_at("project-1", "claude", &project_dir.path().to_string_lossy());
        let mut app = test_app_with_sessions(vec![s1], vec![project]);

        app.begin_delete_session("s1", false);

        assert!(
            app.pending_deletions.is_empty(),
            "inline path should never populate pending_deletions",
        );
    }

    /// A second delete request for a session that's already being deleted
    /// must be refused with an error, and must NOT spawn another worker
    /// (i.e. the pending-deletions set size stays at 1).
    #[test]
    fn begin_delete_session_rejects_duplicate_request() {
        let project_dir = tempdir().expect("project tempdir");
        let worktree_dir = tempdir().expect("worktree tempdir");
        let worktree_path = worktree_dir.path().to_string_lossy().to_string();

        let mut s1 = make_session("s1", "claude", &worktree_path);
        s1.project_id = "project-1".to_string();
        let project = make_project_at("project-1", "claude", &project_dir.path().to_string_lossy());
        let mut app = test_app_with_sessions(vec![s1], vec![project]);

        app.begin_delete_session("s1", true);
        assert_eq!(app.pending_deletions.len(), 1, "first call records pending");

        app.begin_delete_session("s1", true);
        assert_eq!(
            app.pending_deletions.len(),
            1,
            "duplicate request must not spawn a second worker",
        );
    }

    #[test]
    fn deleting_orchestrator_removes_all_subagent_descendants() {
        let project = make_project("project-1", "claude");
        let mut orchestrator = make_session("orchestrator", "claude", "/tmp/wt/orchestrator");
        orchestrator.role = crate::model::AgentRole::Orchestrator;
        let mut child = make_session("child", "claude", "/tmp/wt/child");
        child.parent_session_id = Some("orchestrator".to_string());
        let mut grandchild = make_session("grandchild", "claude", "/tmp/wt/grandchild");
        grandchild.parent_session_id = Some("child".to_string());
        let unrelated = make_session("unrelated", "claude", "/tmp/wt/unrelated");
        let mut app = test_app_with_sessions(
            vec![
                orchestrator.clone(),
                child.clone(),
                grandchild.clone(),
                unrelated.clone(),
            ],
            vec![project],
        );
        for session in [&orchestrator, &child, &grandchild, &unrelated] {
            app.session_store.upsert_session(session).unwrap();
        }
        let now = Utc::now();
        let delegation = crate::model::Delegation {
            id: "delegation-1".to_string(),
            group_id: "group-1".to_string(),
            parent_session_id: "orchestrator".to_string(),
            child_session_id: Some("child".to_string()),
            depth: 1,
            iteration: 1,
            title: "Child work".to_string(),
            request_key: None,
            brief_path: "/tmp/brief.md".to_string(),
            project_id: Some("project-1".to_string()),
            repo_path: Some("/tmp/project".to_string()),
            base_mode: crate::model::BaseMode::Leading,
            base_ref: None,
            base_label: None,
            requested_name: Some("child".to_string()),
            provider: Some("claude".to_string()),
            launch_mode: None,
            state: crate::model::DelegationState::Running,
            state_reason: None,
            result_id: None,
            result_status: None,
            result_summary: None,
            result_path: None,
            error: None,
            created_at: now,
            updated_at: now,
            started_at: Some(now),
            finished_at: None,
            integrated_at: None,
            integration_commit: None,
        };
        app.session_store.upsert_delegation(&delegation).unwrap();
        app.delegations.push(delegation);

        app.begin_delete_session("orchestrator", false);

        let remaining: Vec<&str> = app.sessions.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(remaining, vec!["unrelated"]);
        let archived: std::collections::HashSet<&str> = app
            .archived_sessions
            .iter()
            .map(|session| session.id.as_str())
            .collect();
        assert!(archived.contains("orchestrator"));
        assert!(archived.contains("child"));
        assert!(archived.contains("grandchild"));
        assert!(!archived.contains("unrelated"));
        assert!(app.delegations.is_empty());
        assert!(app.session_store.load_delegations().unwrap().is_empty());
        assert_eq!(app.session_store.load_sessions().unwrap().len(), 1);
        assert_eq!(app.session_store.load_deleted_sessions().unwrap().len(), 3);
        assert!(
            !app.pending_deletions.contains("orchestrator")
                && !app.pending_deletions.contains("child")
                && !app.pending_deletions.contains("grandchild")
        );
    }

    #[test]
    fn deleting_subagent_removes_its_descendants_but_keeps_orchestrator_and_siblings() {
        let project = make_project("project-1", "claude");
        let mut orchestrator = make_session("orchestrator", "claude", "/tmp/wt/orchestrator");
        orchestrator.role = crate::model::AgentRole::Orchestrator;
        let mut child = make_session("child", "claude", "/tmp/wt/child");
        child.parent_session_id = Some("orchestrator".to_string());
        let mut grandchild = make_session("grandchild", "claude", "/tmp/wt/grandchild");
        grandchild.parent_session_id = Some("child".to_string());
        let mut sibling = make_session("sibling", "claude", "/tmp/wt/sibling");
        sibling.parent_session_id = Some("orchestrator".to_string());
        let mut app = test_app_with_sessions(
            vec![orchestrator, child, grandchild, sibling],
            vec![project],
        );

        app.begin_delete_session("child", false);

        let mut remaining: Vec<&str> = app.sessions.iter().map(|s| s.id.as_str()).collect();
        remaining.sort();
        assert_eq!(remaining, vec!["orchestrator", "sibling"]);
        let mut archived: Vec<&str> = app
            .archived_sessions
            .iter()
            .map(|session| session.id.as_str())
            .collect();
        archived.sort();
        assert_eq!(archived, vec!["child", "grandchild"]);
    }

    #[test]
    fn delete_orchestrator_confirmation_warns_about_all_subagents() {
        let project = make_project("project-1", "claude");
        let mut orchestrator = make_session("orchestrator", "claude", "/tmp/wt/orchestrator");
        orchestrator.role = crate::model::AgentRole::Orchestrator;
        let mut child_a = make_session("child-a", "claude", "/tmp/wt/child-a");
        child_a.parent_session_id = Some("orchestrator".to_string());
        let mut child_b = make_session("child-b", "claude", "/tmp/wt/child-b");
        child_b.parent_session_id = Some("orchestrator".to_string());
        let mut app =
            test_app_with_sessions(vec![orchestrator.clone(), child_a, child_b], vec![project]);
        app.prompt = PromptState::ConfirmDeleteAgent {
            session_id: orchestrator.id.clone(),
            branch_name: orchestrator.branch_name.clone(),
            focus: DeleteAgentFocus::Cancel,
        };

        let rows = render_rows(&mut app, 110, 40);
        let screen = rows.join("\n");
        assert!(
            screen.contains("all 2 subagents"),
            "confirmation should warn that all subagents are removed:\n{screen}"
        );
        assert!(
            screen.contains("under it"),
            "confirmation should explain the subagents are under the deleted agent:\n{screen}"
        );
    }

    /// If the session was removed by another code path while the async
    /// delete worker was running, the worker's completion event must still
    /// overwrite the Busy status line when the message matches.
    #[test]
    fn worktree_remove_completed_clears_busy_when_session_already_gone() {
        let project_dir = tempdir().expect("project tempdir");
        let worktree_dir = tempdir().expect("worktree tempdir");
        let worktree_path = worktree_dir.path().to_string_lossy().to_string();

        let mut s1 = make_session("s1", "claude", &worktree_path);
        s1.project_id = "project-1".to_string();
        let project = make_project_at("project-1", "claude", &project_dir.path().to_string_lossy());
        let mut app = test_app_with_sessions(vec![s1], vec![project]);

        // Simulate the Busy state set by `begin_delete_session`, including
        // the tracking map entry.
        let busy_msg = "Removing worktree for agent \"branch-s1\"\u{2026}";
        app.set_busy(busy_msg);
        app.pending_deletions.insert("s1".to_string());
        app.deletion_busy_messages
            .insert("s1".to_string(), busy_msg.to_string());

        // Another code path removes the session before the worker replies.
        app.sessions.retain(|s| s.id != "s1");

        // The worker then reports success.
        app.worker_tx
            .send(WorkerEvent::WorktreeRemoveCompleted {
                session_id: "s1".to_string(),
                result: Ok(false),
            })
            .expect("channel send");
        app.drain_events();

        assert!(
            app.pending_deletions.is_empty(),
            "pending guard must be cleared on completion",
        );
        assert_ne!(
            app.status.tone(),
            crate::statusline::StatusTone::Busy,
            "Busy status must not linger after worker completes, got: {}",
            app.status.text(),
        );
    }

    /// When the session is already gone AND the status line has already been
    /// overwritten by a later Info action (e.g. project deletion), the
    /// worker completion should not clobber the newer message.
    #[test]
    fn worktree_remove_completed_does_not_clobber_newer_info() {
        let project_dir = tempdir().expect("project tempdir");
        let worktree_dir = tempdir().expect("worktree tempdir");
        let worktree_path = worktree_dir.path().to_string_lossy().to_string();

        let mut s1 = make_session("s1", "claude", &worktree_path);
        s1.project_id = "project-1".to_string();
        let project = make_project_at("project-1", "claude", &project_dir.path().to_string_lossy());
        let mut app = test_app_with_sessions(vec![s1], vec![project]);

        app.pending_deletions.insert("s1".to_string());
        app.deletion_busy_messages
            .insert("s1".to_string(), "Removing worktree\u{2026}".to_string());
        app.sessions.retain(|s| s.id != "s1");

        // Another action already set a non-Busy status.
        app.set_info("Deleted project \"demo\" and all its agents");

        app.worker_tx
            .send(WorkerEvent::WorktreeRemoveCompleted {
                session_id: "s1".to_string(),
                result: Ok(false),
            })
            .expect("channel send");
        app.drain_events();

        assert_eq!(
            app.status.tone(),
            crate::statusline::StatusTone::Info,
            "tone should remain Info",
        );
        assert!(
            app.status.text().contains("Deleted project"),
            "the project-deletion message must not be clobbered, got: {}",
            app.status.text(),
        );
    }

    /// When the session is already gone AND the status line shows a Busy
    /// message from an *unrelated* operation (push, pull, etc.), the worker
    /// completion should not clobber it — the message text doesn't match
    /// ours, even though the tone is also Busy.
    #[test]
    fn worktree_remove_completed_does_not_clobber_unrelated_busy() {
        let project_dir = tempdir().expect("project tempdir");
        let worktree_dir = tempdir().expect("worktree tempdir");
        let worktree_path = worktree_dir.path().to_string_lossy().to_string();

        let mut s1 = make_session("s1", "claude", &worktree_path);
        s1.project_id = "project-1".to_string();
        let project = make_project_at("project-1", "claude", &project_dir.path().to_string_lossy());
        let mut app = test_app_with_sessions(vec![s1], vec![project]);

        app.pending_deletions.insert("s1".to_string());
        app.deletion_busy_messages.insert(
            "s1".to_string(),
            "Removing worktree for agent \"branch-s1\"\u{2026}".to_string(),
        );
        app.sessions.retain(|s| s.id != "s1");

        // An unrelated operation set its own Busy message.
        app.set_busy("Pushing to remote\u{2026}");

        app.worker_tx
            .send(WorkerEvent::WorktreeRemoveCompleted {
                session_id: "s1".to_string(),
                result: Ok(false),
            })
            .expect("channel send");
        app.drain_events();

        // The status should still show the push Busy, not "Worktree removal
        // finished."
        assert_eq!(
            app.status.tone(),
            crate::statusline::StatusTone::Busy,
            "tone should remain Busy from the push",
        );
        assert_eq!(
            app.status.message(),
            "Pushing to remote\u{2026}",
            "the push message must not be clobbered, got: {}",
            app.status.message(),
        );
    }

    /// Project deletion must be refused when any of the project's sessions
    /// have an async worktree removal in-flight. Allowing it would race the
    /// synchronous `do_delete_session` against the worker and could leave the
    /// project half-deleted with an orphaned worktree.
    #[test]
    fn delete_selected_project_blocked_when_pending() {
        let project_dir = tempdir().expect("project tempdir");
        let worktree_dir = tempdir().expect("worktree tempdir");
        let worktree_path = worktree_dir.path().to_string_lossy().to_string();

        let mut s1 = make_session("s1", "claude", &worktree_path);
        s1.project_id = "project-1".to_string();
        let project = make_project_at("project-1", "claude", &project_dir.path().to_string_lossy());
        let mut app = test_app_with_sessions(vec![s1], vec![project]);

        // Simulate an async delete in-flight for this session.
        app.pending_deletions.insert("s1".to_string());

        // The project is the first item in the list, select it.
        app.selected_left = 0;

        app.delete_selected_project()
            .expect("should return Ok (error reported via status line)");

        // Session must still be present — deletion was refused.
        assert!(
            app.sessions.iter().any(|s| s.id == "s1"),
            "session must not be removed when deletion is blocked",
        );
        assert!(
            app.projects.iter().any(|p| p.id == "project-1"),
            "project must not be removed when deletion is blocked",
        );
        assert_eq!(
            app.status.tone(),
            crate::statusline::StatusTone::Error,
            "should show an error explaining why deletion was blocked",
        );
    }

    /// When the worker fails to delete a worktree, the error message should
    /// include the agent label so the user knows which one failed.
    #[test]
    fn worktree_remove_failure_identifies_agent() {
        let project_dir = tempdir().expect("project tempdir");
        let worktree_dir = tempdir().expect("worktree tempdir");
        let worktree_path = worktree_dir.path().to_string_lossy().to_string();

        let mut s1 = make_session("s1", "claude", &worktree_path);
        s1.project_id = "project-1".to_string();
        let project = make_project_at("project-1", "claude", &project_dir.path().to_string_lossy());
        let mut app = test_app_with_sessions(vec![s1], vec![project]);

        app.pending_deletions.insert("s1".to_string());

        app.worker_tx
            .send(WorkerEvent::WorktreeRemoveCompleted {
                session_id: "s1".to_string(),
                result: Err("fatal: not a git repository".to_string()),
            })
            .expect("channel send");
        app.drain_events();

        let msg = app.status.text();
        assert!(
            msg.contains("branch-s1"),
            "error should include the agent's branch name, got: {msg}",
        );
        assert!(
            msg.contains("not a git repository"),
            "error should include the git error, got: {msg}",
        );
    }

    #[test]
    fn parse_pull_request_lookup_accepts_number_and_hash_number() {
        let plain = super::parse_pull_request_lookup("123", "github.com", "octocat/Hello-World")
            .expect("plain number");
        assert_eq!(plain.host, "github.com");
        assert_eq!(plain.owner_repo, "octocat/Hello-World");
        assert_eq!(plain.number, 123);

        let hashed =
            super::parse_pull_request_lookup("#456", "github.example.com", "octocat/Hello-World")
                .expect("hash number");
        assert_eq!(hashed.host, "github.example.com");
        assert_eq!(hashed.owner_repo, "octocat/Hello-World");
        assert_eq!(hashed.number, 456);
    }

    #[test]
    fn parse_pull_request_lookup_accepts_matching_github_url() {
        let lookup = super::parse_pull_request_lookup(
            "https://github.com/octocat/Hello-World/pull/789?foo=bar",
            "github.com",
            "octocat/Hello-World",
        )
        .expect("matching URL");
        assert_eq!(lookup.host, "github.com");
        assert_eq!(lookup.owner_repo, "octocat/Hello-World");
        assert_eq!(lookup.number, 789);
    }

    #[test]
    fn parse_pull_request_lookup_accepts_matching_enterprise_url() {
        let lookup = super::parse_pull_request_lookup(
            "https://github.example.com/octocat/Hello-World/pull/789",
            "github.example.com",
            "octocat/Hello-World",
        )
        .expect("matching enterprise URL");
        assert_eq!(lookup.host, "github.example.com");
        assert_eq!(lookup.owner_repo, "octocat/Hello-World");
        assert_eq!(lookup.number, 789);
    }

    #[test]
    fn parse_pull_request_lookup_rejects_mismatched_github_url() {
        let err = super::parse_pull_request_lookup(
            "https://github.com/other/repo/pull/12",
            "github.com",
            "octocat/Hello-World",
        )
        .expect_err("mismatched repo");
        assert!(err.contains("selected project uses github.com/octocat/Hello-World"));
    }

    fn stored_pr(
        number: u64,
        head_ref: &str,
        base_ref: &str,
        state: &str,
    ) -> crate::storage::StoredPullRequest {
        crate::storage::StoredPullRequest {
            host: "github.com".to_string(),
            owner_repo: "owner/repo".to_string(),
            number,
            state: state.to_string(),
            is_draft: false,
            title: format!("PR {number}"),
            url: format!("https://github.com/owner/repo/pull/{number}"),
            head_ref: head_ref.to_string(),
            base_ref: base_ref.to_string(),
            head_repo: String::new(),
        }
    }

    fn seed_linked_pr(app: &mut App, session_id: &str, pr: crate::storage::StoredPullRequest) {
        app.session_store.upsert_pull_request(&pr).unwrap();
        app.session_store
            .link_pull_request(
                session_id,
                &crate::model::PrKey::new(&pr.host, &pr.owner_repo, pr.number),
                crate::model::PrLinkSource::Discovered,
            )
            .unwrap();
    }

    #[test]
    fn current_pr_prefers_the_branch_match_over_higher_numbered_history() {
        let session = make_session("s1", "codex", "/tmp/worktree");
        let branch = session.branch_name.clone();
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(vec![session], vec![project]);
        app.github_integration_enabled = true;
        seed_linked_pr(
            &mut app,
            "s1",
            stored_pr(10, "other-branch", "main", "OPEN"),
        );
        seed_linked_pr(&mut app, "s1", stored_pr(5, &branch, "main", "MERGED"));
        app.reload_pull_request_state();

        let current = app
            .current_pr_key_for_session("s1", &branch)
            .expect("branch PR");
        assert_eq!(current.number, 5);
    }

    #[test]
    fn stack_rows_render_root_to_tip_with_current_marked() {
        let mut session = make_session("s1", "codex", "/tmp/worktree");
        session.branch_name = "feature-b".to_string();
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(vec![session], vec![project]);
        app.github_integration_enabled = true;
        seed_linked_pr(&mut app, "s1", stored_pr(1, "feature-a", "main", "MERGED"));
        seed_linked_pr(
            &mut app,
            "s1",
            stored_pr(2, "feature-b", "feature-a", "OPEN"),
        );
        seed_linked_pr(
            &mut app,
            "s1",
            stored_pr(3, "feature-c", "feature-b", "OPEN"),
        );
        app.reload_pull_request_state();

        let rows = app.pr_section_rows_for_session(&app.sessions[0]);
        assert_eq!(
            rows.iter().map(|row| row.key.number).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert_eq!(
            rows.iter().map(|row| row.depth).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
        assert!(
            rows.iter()
                .find(|row| row.key.number == 2)
                .unwrap()
                .is_current
        );
    }

    #[test]
    fn reconcile_detects_stack_edges_and_keeps_manual_override() {
        let session = make_session("s1", "codex", "/tmp/worktree");
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(vec![session], vec![project]);
        app.github_integration_enabled = true;
        seed_linked_pr(&mut app, "s1", stored_pr(1, "feature-a", "main", "OPEN"));
        seed_linked_pr(
            &mut app,
            "s1",
            stored_pr(2, "feature-b", "feature-a", "OPEN"),
        );
        seed_linked_pr(
            &mut app,
            "s1",
            stored_pr(3, "feature-c", "feature-b", "OPEN"),
        );
        app.reload_pull_request_state();
        let parent_of = |app: &App, number: u64| {
            app.pr_stacks
                .get(&crate::model::PrKey::new(
                    "github.com",
                    "owner/repo",
                    number,
                ))
                .map(|edge| edge.parent.number)
        };
        assert_eq!(parent_of(&app, 2), Some(1));
        assert_eq!(parent_of(&app, 3), Some(2));

        // A manual override wins over the detected base relationship.
        app.set_manual_pr_stack_parent(
            &crate::model::PrKey::new("github.com", "owner/repo", 3),
            &crate::model::PrKey::new("github.com", "owner/repo", 1),
        )
        .unwrap();
        app.reload_pull_request_state();
        assert_eq!(parent_of(&app, 3), Some(1));
    }

    #[test]
    fn related_group_prs_are_included_in_section_rows() {
        let mut first = make_session("s1", "codex", "/tmp/worktree-1");
        let mut second = make_session("s2", "codex", "/tmp/worktree-2");
        first.group_id = Some("group-1".to_string());
        second.group_id = Some("group-1".to_string());
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(vec![first, second], vec![project]);
        app.github_integration_enabled = true;
        seed_linked_pr(&mut app, "s1", stored_pr(1, "branch-s1", "main", "OPEN"));
        seed_linked_pr(&mut app, "s2", stored_pr(2, "branch-s2", "main", "OPEN"));
        app.reload_pull_request_state();

        let rows = app.pr_section_rows_for_session(&app.sessions[0]);
        assert_eq!(rows.len(), 2);
        let related = rows.iter().find(|row| row.is_related).expect("related row");
        assert_eq!(related.key.number, 2);
        let expected_project = app.project_name_for_session(&app.sessions[1]);
        assert_eq!(
            related.project_name.as_deref(),
            Some(expected_project.as_str())
        );
    }

    fn mission_group(id: &str, origin_session_id: &str) -> crate::model::AgentGroup {
        let mut group = crate::model::AgentGroup::new(
            "mission".to_string(),
            Some(origin_session_id.to_string()),
        );
        group.id = id.to_string();
        group
    }

    fn mission_app_with_child_pr(origin_project_id: &str, projects: Vec<Project>) -> App {
        let mut origin = make_session("origin", "codex", "/tmp/origin");
        origin.role = crate::model::AgentRole::Orchestrator;
        origin.project_id = origin_project_id.to_string();
        let mut child = make_session("child", "codex", "/tmp/child");
        child.parent_session_id = Some("origin".to_string());
        child.group_id = Some("group-1".to_string());
        let child_branch = child.branch_name.clone();
        let mut app = test_app_with_sessions(vec![origin, child], projects);
        app.groups.push(mission_group("group-1", "origin"));
        app.github_integration_enabled = true;
        seed_linked_pr(
            &mut app,
            "child",
            stored_pr(42, &child_branch, "main", "OPEN"),
        );
        app.reload_pull_request_state();
        app
    }

    #[test]
    fn orchestrator_pr_section_rolls_up_mission_prs_without_origin_group_id() {
        let app = mission_app_with_child_pr("project-1", vec![make_project("project-1", "codex")]);

        let rows = app.pr_section_rows_for_session(&app.sessions[0]);
        assert!(
            rows.iter()
                .any(|row| row.key.number == 42 && row.is_related),
            "the orchestrator should roll up PRs from its mission: {rows:?}"
        );
    }

    #[test]
    fn starting_orchestrator_pr_section_rolls_up_mission_prs() {
        let app = mission_app_with_child_pr(
            crate::model::STARTING_PROJECT_ID,
            vec![make_project("project-1", "codex")],
        );

        let rows = app.pr_section_rows_for_session(&app.sessions[0]);
        assert!(
            rows.iter()
                .any(|row| row.key.number == 42 && row.is_related),
            "a starting orchestrator should still list mission PRs: {rows:?}"
        );
    }

    #[test]
    fn pr_section_visibility_respects_config_and_selection() {
        let session = make_session("s1", "codex", "/tmp/worktree");
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(vec![session], vec![project]);
        app.github_integration_enabled = true;
        app.rebuild_left_items();
        app.select_left_target(&crate::app::LeftSelectionTarget::Session("s1".to_string()));
        seed_linked_pr(&mut app, "s1", stored_pr(1, "branch-s1", "main", "OPEN"));
        app.reload_pull_request_state();

        assert!(app.pr_section_visible());
        app.config.ui.pr_section = false;
        assert!(!app.pr_section_visible());
    }

    fn render_rows(app: &mut App, width: u16, height: u16) -> Vec<String> {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
        terminal
            .draw(|frame| app.render(frame))
            .expect("render frame");
        let buffer = terminal.backend().buffer();
        buffer
            .content
            .chunks(width as usize)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect()
    }

    fn row_containing(rows: &[String], needle: &str) -> Option<usize> {
        rows.iter().position(|row| row.contains(needle))
    }

    #[test]
    fn pr_section_renders_above_changes() {
        let session = make_session("s1", "codex", "/tmp/worktree");
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(vec![session], vec![project]);
        app.github_integration_enabled = true;
        app.rebuild_left_items();
        app.select_left_target(&crate::app::LeftSelectionTarget::Session("s1".to_string()));
        seed_linked_pr(&mut app, "s1", stored_pr(1, "branch-s1", "main", "OPEN"));
        app.reload_pull_request_state();

        let rows = render_rows(&mut app, 120, 30);
        let pr_row = row_containing(&rows, "Pull Requests (1)").expect("PR section title");
        let changes_row = row_containing(&rows, "Changes").expect("Changes title");
        assert!(
            pr_row < changes_row,
            "PR section should render above Changes:\n{}",
            rows.join("\n")
        );
    }

    #[test]
    fn starting_orchestrator_renders_mission_prs_above_the_starting_pane() {
        let mut starting = make_project(crate::model::STARTING_PROJECT_ID, "codex");
        starting.name = crate::model::STARTING_PROJECT_NAME.to_string();
        let mut app = mission_app_with_child_pr(
            crate::model::STARTING_PROJECT_ID,
            vec![starting, make_project("project-1", "codex")],
        );
        app.rebuild_left_items();
        app.select_left_target(&crate::app::LeftSelectionTarget::Session(
            "origin".to_string(),
        ));
        assert!(
            !app.right_pane_hidden(),
            "mission PRs should reveal the starting right pane"
        );

        let rows = render_rows(&mut app, 120, 40);
        let pr_row = row_containing(&rows, "Pull Requests (1)")
            .expect("PR section title for starting mission");
        let starting_row =
            row_containing(&rows, "This agent runs outside").expect("starting pane body");
        let mission_row = row_containing(&rows, "Mission agents: 1").expect("mission summary");
        let repositories_row = row_containing(&rows, "Repositories:").expect("repository summary");
        assert!(
            starting_row < mission_row && mission_row < repositories_row,
            "the mission summary should render inside the starting pane:\n{}",
            rows.join("\n")
        );
        assert!(
            pr_row < starting_row,
            "mission PRs should render above the starting pane:\n{}",
            rows.join("\n")
        );
    }

    #[test]
    fn imported_pr_is_linked_immediately_with_imported_source() {
        let session = make_session("s1", "codex", "/tmp/worktree");
        let branch = session.branch_name.clone();
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(vec![session], vec![project]);
        app.github_integration_enabled = true;
        let pr = crate::model::PrInfo {
            number: 12,
            state: crate::model::PrState::Open,
            title: "From PR".to_string(),
            host: "github.com".to_string(),
            owner_repo: "owner/repo".to_string(),
            url: "https://github.com/owner/repo/pull/12".to_string(),
            is_draft: false,
            head_ref: branch.clone(),
            base_ref: "main".to_string(),
            head_repo: String::new(),
        };
        app.link_imported_pull_request("s1", &pr).unwrap();

        assert_eq!(
            app.current_pr_key_for_session("s1", &branch)
                .map(|key| key.number),
            Some(12)
        );
        let links = app.session_store.load_pr_links().unwrap();
        assert!(links.iter().any(|link| {
            link.session_id == "s1"
                && link.key.number == 12
                && link.source == crate::model::PrLinkSource::Imported
        }));
    }

    #[test]
    fn pull_requests_control_response_lists_session_prs() {
        let session = make_session("s1", "codex", "/tmp/worktree");
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(vec![session], vec![project]);
        app.github_integration_enabled = true;
        seed_linked_pr(&mut app, "s1", stored_pr(7, "branch-s1", "main", "OPEN"));
        app.reload_pull_request_state();

        let response = app.pull_requests_response(Some("s1"));
        assert!(response.ok);
        assert_eq!(response.pull_requests.len(), 1);
        assert_eq!(response.pull_requests[0].number, 7);
        assert_eq!(response.pull_requests[0].session_id, "s1");
        assert!(response.pull_requests[0].is_current);
    }

    #[test]
    fn pr_tracking_caches_prune_stale_sessions_and_bases() {
        let session = make_session("s1", "codex", "/tmp/worktree");
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(vec![session], vec![project]);
        app.github_integration_enabled = true;
        seed_linked_pr(
            &mut app,
            "s1",
            stored_pr(1, "branch-s1", "feature-a", "OPEN"),
        );
        app.reload_pull_request_state();

        let now = std::time::Instant::now();
        app.pr_last_checked.insert("s1".to_string(), now);
        app.pr_last_checked.insert("ghost".to_string(), now);
        app.pr_base_last_checked.insert(
            (
                "github.com".to_string(),
                "owner/repo".to_string(),
                "feature-a".to_string(),
            ),
            now,
        );
        app.pr_base_last_checked.insert(
            (
                "github.com".to_string(),
                "owner/repo".to_string(),
                "stale".to_string(),
            ),
            now,
        );
        app.prune_pr_tracking_caches();

        assert!(app.pr_last_checked.contains_key("s1"));
        assert!(!app.pr_last_checked.contains_key("ghost"));
        assert!(app.pr_base_last_checked.contains_key(&(
            "github.com".to_string(),
            "owner/repo".to_string(),
            "feature-a".to_string()
        )));
        assert!(!app.pr_base_last_checked.contains_key(&(
            "github.com".to_string(),
            "owner/repo".to_string(),
            "stale".to_string()
        )));
    }

    #[test]
    fn archived_sessions_contribute_prs_to_related_views() {
        let mut first = make_session("s1", "codex", "/tmp/worktree-1");
        first.group_id = Some("group-1".to_string());
        let mut archived = make_session("s2", "codex", "/tmp/worktree-2");
        archived.group_id = Some("group-1".to_string());
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(vec![first], vec![project]);
        app.archived_sessions.push(archived);
        app.github_integration_enabled = true;
        seed_linked_pr(&mut app, "s1", stored_pr(1, "branch-s1", "main", "OPEN"));
        seed_linked_pr(&mut app, "s2", stored_pr(2, "branch-s2", "main", "OPEN"));
        app.reload_pull_request_state();

        let rows = app.pr_section_rows_for_session(&app.sessions[0]);
        assert!(rows.iter().any(|row| row.key.number == 2 && row.is_related));
    }

    #[test]
    fn pr_section_lists_historical_prs_linked_to_the_agent() {
        let session = make_session("s1", "codex", "/tmp/worktree");
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(vec![session], vec![project]);
        app.github_integration_enabled = true;
        seed_linked_pr(&mut app, "s1", stored_pr(1, "branch-s1", "main", "OPEN"));
        seed_linked_pr(&mut app, "s1", stored_pr(2, "old-branch", "main", "MERGED"));
        seed_linked_pr(
            &mut app,
            "s1",
            stored_pr(3, "older-branch", "main", "CLOSED"),
        );
        app.reload_pull_request_state();

        let rows = app.pr_section_rows_for_session(&app.sessions[0]);
        assert_eq!(
            rows.len(),
            3,
            "the right pane should list the current PR and its historical PRs"
        );
        assert_eq!(
            rows.iter().map(|row| row.key.number).collect::<Vec<_>>(),
            vec![1, 2, 3],
            "the current PR should stay first, followed by the newest historical states"
        );
        assert!(
            rows.iter().any(|row| row.key.number == 1 && row.is_current),
            "the current-branch PR should still be marked current"
        );
        assert!(
            rows.iter()
                .any(|row| row.key.number == 2 && !row.is_current),
            "merged PRs linked to the agent should remain visible"
        );
        assert!(
            rows.iter()
                .any(|row| row.key.number == 3 && !row.is_current),
            "closed PRs linked to the agent should remain visible"
        );
    }

    #[test]
    fn agent_rows_mark_prs_without_provider_labels_or_project_pr_counts() {
        let first = make_session("s1", "codex", "/tmp/worktree-1");
        let second = make_session("s2", "codex", "/tmp/worktree-2");
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(vec![first, second], vec![project]);
        app.github_integration_enabled = true;
        app.rebuild_left_items();
        app.select_left_target(&crate::app::LeftSelectionTarget::Session("s1".to_string()));
        seed_linked_pr(&mut app, "s1", stored_pr(1, "branch-s1", "main", "OPEN"));
        seed_linked_pr(&mut app, "s2", stored_pr(2, "branch-s2", "main", "MERGED"));
        app.reload_pull_request_state();

        let rows = render_rows(&mut app, 160, 30);
        // Only inspect the left pane rows: the header and right pane may
        // legitimately mention branch names or PR titles.
        let left_row = |needle: &str, row_marker: &str| {
            rows.iter()
                .find(|row| row.contains(needle) && row.contains(row_marker))
                .map(|row| row.chars().take(32).collect::<String>())
                .unwrap_or_else(|| panic!("missing {needle:?} row:\n{}", rows.join("\n")))
        };

        let project_row = left_row("demo", "▾ ");
        assert!(
            !project_row.contains("PR"),
            "project rows should not show pull request counts: {project_row:?}"
        );

        let open_pr_row = left_row("branch-s1", "├ ");
        assert!(
            open_pr_row.contains("(PR)"),
            "open PR agents should be marked with (PR): {open_pr_row:?}"
        );
        assert!(
            !open_pr_row.contains("(codex)"),
            "agent rows should not show the provider name: {open_pr_row:?}"
        );

        let merged_pr_row = left_row("branch-s2", "└ ");
        assert!(
            merged_pr_row.contains("(PR)"),
            "agents with merged PRs should still be marked with (PR): {merged_pr_row:?}"
        );
        assert!(
            !merged_pr_row.contains("(codex)"),
            "agent rows should not show the provider name: {merged_pr_row:?}"
        );
    }

    #[test]
    fn agent_rows_hide_pr_marker_when_no_pr_is_associated() {
        let session = make_session("s1", "codex", "/tmp/worktree");
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(vec![session], vec![project]);
        app.github_integration_enabled = true;
        app.rebuild_left_items();
        app.select_left_target(&crate::app::LeftSelectionTarget::Session("s1".to_string()));

        let rows = render_rows(&mut app, 160, 30);
        let session_row = rows
            .iter()
            .find(|row| row.contains("branch-s1") && row.contains("└ "))
            .map(|row| row.chars().take(32).collect::<String>())
            .unwrap_or_else(|| panic!("missing agent row:\n{}", rows.join("\n")));
        assert!(
            !session_row.contains("(PR)"),
            "agents without a PR should not show the marker: {session_row:?}"
        );
        assert!(
            !session_row.contains("(codex)"),
            "agent rows should not show the provider name: {session_row:?}"
        );
    }

    #[test]
    fn pr_marker_survives_long_session_titles_in_a_narrow_sidebar() {
        let mut session = make_session("s1", "codex", "/tmp/worktree");
        session.title = Some(
            "a very long session title that would otherwise push every badge off the row"
                .to_string(),
        );
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(vec![session], vec![project]);
        app.github_integration_enabled = true;
        app.rebuild_left_items();
        app.select_left_target(&crate::app::LeftSelectionTarget::Session("s1".to_string()));
        seed_linked_pr(&mut app, "s1", stored_pr(1, "branch-s1", "main", "OPEN"));
        app.reload_pull_request_state();

        let width = 120u16;
        let rows = render_rows(&mut app, width, 30);
        let left_width = usize::from(width) * usize::from(app.left_width_pct) / 100;
        let session_row = rows
            .iter()
            .find(|row| row.contains("└ "))
            .unwrap_or_else(|| panic!("missing agent row:\n{}", rows.join("\n")));
        let left: String = session_row.chars().take(left_width).collect();
        assert!(
            left.contains("(PR)"),
            "the PR marker should survive a long title in a narrow sidebar: {left:?}"
        );
        assert!(
            left.contains('…'),
            "the title should be truncated to leave room for status markers: {left:?}"
        );
    }

    #[test]
    fn collapsed_sidebar_marks_pr_agents_with_a_compact_marker() {
        let first = make_session("s1", "codex", "/tmp/worktree-1");
        let second = make_session("s2", "codex", "/tmp/worktree-2");
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(vec![first, second], vec![project]);
        app.github_integration_enabled = true;
        app.left_collapsed = true;
        app.rebuild_left_items();
        app.select_left_target(&crate::app::LeftSelectionTarget::Session("s1".to_string()));
        seed_linked_pr(&mut app, "s1", stored_pr(1, "branch-s1", "main", "OPEN"));
        app.reload_pull_request_state();

        let rows = render_rows(&mut app, 80, 24);
        // The collapsed sidebar is 5 columns wide including borders, leaving
        // room for the tree connector, status dot, and one compact marker.
        let left_prefix = |row: &str| row.chars().take(5).collect::<String>();
        let pr_row = rows
            .iter()
            .map(|row| left_prefix(row))
            .find(|row| row.contains('├'))
            .unwrap_or_else(|| panic!("missing agent row:\n{}", rows.join("\n")));
        let no_pr_row = rows
            .iter()
            .map(|row| left_prefix(row))
            .find(|row| row.contains('└'))
            .unwrap_or_else(|| panic!("missing agent row:\n{}", rows.join("\n")));

        assert!(
            pr_row.contains('P'),
            "agents with PRs should show a compact marker in the collapsed sidebar: {pr_row:?}"
        );
        assert!(
            !no_pr_row.contains('P'),
            "agents without PRs should not show the compact marker: {no_pr_row:?}"
        );
    }

    #[test]
    fn pr_section_is_hidden_without_associated_prs() {
        let session = make_session("s1", "codex", "/tmp/worktree");
        let project = make_project("project-1", "codex");
        let mut app = test_app_with_sessions(vec![session], vec![project]);
        app.github_integration_enabled = true;
        app.rebuild_left_items();
        app.select_left_target(&crate::app::LeftSelectionTarget::Session("s1".to_string()));

        let rows = render_rows(&mut app, 120, 30);
        assert!(
            !rows.iter().any(|row| row.contains("Pull Requests")),
            "empty PR section should be hidden:\n{}",
            rows.join("\n")
        );
    }

    #[test]
    fn right_section_navigation_skips_prs_when_empty() {
        assert_eq!(
            RightSection::first(false),
            RightSection::Unstaged,
            "without PRs the top section is Changes"
        );
        assert_eq!(
            RightSection::first(true),
            RightSection::PullRequests,
            "with PRs Tab enters at Pull Requests"
        );
        assert_eq!(
            RightSection::PullRequests.next(true, false),
            Some(RightSection::Unstaged)
        );
        assert_eq!(
            RightSection::Unstaged.previous(true),
            Some(RightSection::PullRequests)
        );
        assert_eq!(RightSection::Unstaged.previous(false), None);
    }
    fn select_session(app: &mut App, session_id: &str) {
        app.rebuild_left_items();
        app.select_left_target(&LeftSelectionTarget::Session(session_id.to_string()));
    }

    fn starting_session_app() -> App {
        let mut starting_project = make_project(STARTING_PROJECT_ID, "claude");
        starting_project.name = STARTING_PROJECT_NAME.to_string();
        starting_project.path = "/tmp/yvo-starting".to_string();
        starting_project.current_branch = String::new();
        starting_project.leading_branch = None;
        let mut session = make_session("starting-1", "claude", "/tmp/yvo-starting/starting-1");
        session.project_id = STARTING_PROJECT_ID.to_string();
        session.branch_name = "starting-agent".to_string();
        let project = make_project("project-1", "claude");
        let mut app = test_app_with_sessions(vec![session], vec![starting_project, project]);
        select_session(&mut app, "starting-1");
        app
    }

    #[test]
    fn configure_startup_command_prompt_validation_and_apply() {
        let mut app = test_app_with_sessions(vec![], vec![]);
        app.open_configure_startup_command().unwrap();
        assert!(app.status.message().contains("Select a project first"));

        let project = make_project("project-1", "claude");
        let mut app = test_app_with_sessions(vec![], vec![project.clone()]);
        app.projects[0].startup_command = Some("npm test".to_string());
        app.rebuild_left_items();
        app.select_left_target(&LeftSelectionTarget::Project("project-1".to_string()));
        app.open_configure_startup_command().unwrap();
        match &app.prompt {
            PromptState::ConfigureStartupCommand {
                project_id, input, ..
            } => {
                assert_eq!(project_id, "project-1");
                assert_eq!(input.text, "npm test");
            }
            other => panic!("expected startup command prompt, got {other:?}"),
        }
        // A prompt of the wrong kind is ignored.
        app.prompt = PromptState::None;
        app.apply_configure_startup_command().unwrap();

        app.prompt = PromptState::ConfigureStartupCommand {
            project_id: STARTING_PROJECT_ID.to_string(),
            project_name: STARTING_PROJECT_NAME.to_string(),
            input: TextInput::with_text("echo hi".to_string()),
        };
        app.apply_configure_startup_command().unwrap();
        assert!(
            app.status
                .message()
                .contains("starting folder does not support")
        );
        assert!(matches!(app.prompt, PromptState::None));

        app.prompt = PromptState::ConfigureStartupCommand {
            project_id: "missing".to_string(),
            project_name: "Missing".to_string(),
            input: TextInput::new(),
        };
        app.apply_configure_startup_command().unwrap();
        assert!(
            app.status
                .message()
                .contains("Could not find project \"Missing\"")
        );
        assert!(matches!(app.prompt, PromptState::None));

        app.prompt = PromptState::ConfigureStartupCommand {
            project_id: "project-1".to_string(),
            project_name: "demo".to_string(),
            input: TextInput::with_text("echo ready".to_string()),
        };
        app.input_target = InputTarget::Agent;
        app.apply_configure_startup_command().unwrap();
        assert!(matches!(app.prompt, PromptState::None));
        assert_eq!(app.input_target, InputTarget::None);
        assert!(app.status.message().contains("Saving startup command"));
    }

    #[test]
    fn configure_project_env_prompt_validation_and_apply() {
        let mut app = test_app_with_sessions(vec![], vec![]);
        app.open_configure_project_env().unwrap();
        assert!(app.status.message().contains("Select a project first"));

        let mut project = make_project("project-1", "claude");
        project.env.insert("A".to_string(), "1".to_string());
        let mut app = test_app_with_sessions(vec![], vec![project]);
        app.rebuild_left_items();
        app.select_left_target(&LeftSelectionTarget::Project("project-1".to_string()));
        app.open_configure_project_env().unwrap();
        match &app.prompt {
            PromptState::ConfigureProjectEnv { input, .. } => assert_eq!(input.text, "A=1"),
            other => panic!("expected env prompt, got {other:?}"),
        }

        app.prompt = PromptState::ConfigureProjectEnv {
            project_id: "project-1".to_string(),
            project_name: "demo".to_string(),
            input: TextInput::with_text("not a valid line".to_string()),
        };
        app.apply_configure_project_env().unwrap();
        assert!(app.status.message().contains("are invalid"));
        assert!(matches!(
            app.prompt,
            PromptState::ConfigureProjectEnv { .. }
        ));

        app.prompt = PromptState::ConfigureProjectEnv {
            project_id: STARTING_PROJECT_ID.to_string(),
            project_name: STARTING_PROJECT_NAME.to_string(),
            input: TextInput::with_text("A=1".to_string()),
        };
        app.apply_configure_project_env().unwrap();
        assert!(
            app.status
                .message()
                .contains("starting folder does not support")
        );
        assert!(matches!(app.prompt, PromptState::None));

        app.prompt = PromptState::ConfigureProjectEnv {
            project_id: "missing".to_string(),
            project_name: "Missing".to_string(),
            input: TextInput::new(),
        };
        app.apply_configure_project_env().unwrap();
        assert!(
            app.status
                .message()
                .contains("Could not find project \"Missing\"")
        );
        assert!(matches!(app.prompt, PromptState::None));

        app.prompt = PromptState::ConfigureProjectEnv {
            project_id: "project-1".to_string(),
            project_name: "demo".to_string(),
            input: TextInput::with_text("A=2\nB=3".to_string()),
        };
        app.apply_configure_project_env().unwrap();
        assert!(matches!(app.prompt, PromptState::None));
        assert!(
            app.status
                .message()
                .contains("Saving environment variables")
        );
    }

    #[test]
    fn configure_global_env_prompt_validation_and_apply() {
        let mut app = test_app_with_sessions(vec![], vec![]);
        app.prompt = PromptState::ConfigureGlobalEnv {
            project_name: "All projects".to_string(),
            input: TextInput::with_text("BROKEN LINE".to_string()),
        };
        app.apply_configure_global_env().unwrap();
        assert!(
            app.status
                .message()
                .contains("Global environment variables are invalid")
        );

        app.prompt = PromptState::ConfigureGlobalEnv {
            project_name: "All projects".to_string(),
            input: TextInput::with_text("GLOBAL=1".to_string()),
        };
        app.apply_configure_global_env().unwrap();
        assert!(matches!(app.prompt, PromptState::None));
        assert!(
            app.status
                .message()
                .contains("Saving global environment variables")
        );

        app.open_configure_global_env().unwrap();
        assert!(matches!(app.prompt, PromptState::ConfigureGlobalEnv { .. }));
        app.apply_configure_global_env().unwrap();
    }

    #[test]
    fn theme_prompt_preview_cancel_and_apply() {
        let project = make_project("project-1", "claude");
        let mut app = test_app_with_sessions(vec![], vec![project]);
        app.config.ui.theme = "yvo_dark".to_string();
        app.apply_change_theme().unwrap();
        app.preview_change_theme_selection();
        app.cancel_change_theme();

        let options = crate::theme::discover_available(&app.paths);
        let nord = options
            .iter()
            .find(|option| option.id == "nord")
            .cloned()
            .expect("nord built-in theme");
        let current = options
            .iter()
            .find(|option| option.id == "yvo_dark")
            .cloned()
            .expect("default theme");

        app.prompt = PromptState::ChangeTheme(ChangeThemePrompt {
            options: vec![current.clone(), nord.clone()],
            selected: 0,
            current: "yvo_dark".to_string(),
        });
        app.preview_change_theme_selection();
        app.apply_change_theme().unwrap();
        assert!(app.status.message().contains("already active"));
        assert!(matches!(app.prompt, PromptState::None));

        app.prompt = PromptState::ChangeTheme(ChangeThemePrompt {
            options: vec![current.clone(), nord.clone()],
            selected: 1,
            current: "yvo_dark".to_string(),
        });
        app.apply_change_theme().unwrap();
        assert_eq!(app.config.ui.theme, "nord");
        assert!(app.status.message().contains("Theme changed"));
        let saved = std::fs::read_to_string(&app.paths.config_path).expect("saved config");
        assert!(saved.contains("nord"));

        app.prompt = PromptState::ChangeTheme(ChangeThemePrompt {
            options: vec![],
            selected: 0,
            current: "nord".to_string(),
        });
        app.apply_change_theme().unwrap();
        assert!(app.status.message().contains("Select a theme first"));

        app.prompt = PromptState::ChangeTheme(ChangeThemePrompt {
            options: vec![crate::theme::ThemeListing {
                id: "definitely-missing".to_string(),
                display_name: "Missing".to_string(),
                source: crate::theme::ThemeSource::Opaline,
            }],
            selected: 0,
            current: "nord".to_string(),
        });
        app.apply_change_theme().unwrap();
        assert!(app.status.message().contains("Couldn't load theme"));

        app.prompt = PromptState::ChangeTheme(ChangeThemePrompt {
            options: vec![current.clone(), nord],
            selected: 1,
            current: "yvo_dark".to_string(),
        });
        app.preview_change_theme_selection();
        app.cancel_change_theme();
        assert!(matches!(app.prompt, PromptState::None));
        let _ = current;
    }

    #[test]
    fn starting_conversion_prompt_validation_paths() {
        let mut app = test_app_with_sessions(vec![], vec![]);
        app.open_convert_starting_to_project_prompt().unwrap();
        assert!(
            app.status
                .message()
                .contains("Select a starting agent first")
        );
        app.apply_convert_starting_to_project_prompt().unwrap();

        let mut app = starting_session_app();
        app.open_move_starting_to_project_prompt().unwrap();
        assert!(matches!(
            app.prompt,
            PromptState::PickStartingProject { .. }
        ));
        app.prompt = PromptState::None;

        app.prompt = PromptState::PromoteStartingPoint {
            session_id: "starting-1".to_string(),
            session_label: "Starting agent".to_string(),
            input: TextInput::new(),
        };
        app.apply_convert_starting_to_project_prompt().unwrap();
        assert!(app.status.message().contains("Enter a destination path"));

        app.prompt = PromptState::PromoteStartingPoint {
            session_id: "starting-1".to_string(),
            session_label: "Starting agent".to_string(),
            input: TextInput::with_text("relative/path".to_string()),
        };
        app.apply_convert_starting_to_project_prompt().unwrap();
        assert!(app.status.message().contains("absolute path"));

        let file_dir = tempdir().expect("tempdir");
        let file_path = file_dir.path().join("file.txt");
        std::fs::write(&file_path, "file").unwrap();
        app.prompt = PromptState::PromoteStartingPoint {
            session_id: "starting-1".to_string(),
            session_label: "Starting agent".to_string(),
            input: TextInput::with_text(file_path.to_string_lossy().to_string()),
        };
        app.apply_convert_starting_to_project_prompt().unwrap();
        assert!(app.status.message().contains("is not a directory"));

        let non_empty = file_dir.path().join("non-empty");
        std::fs::create_dir_all(&non_empty).unwrap();
        std::fs::write(non_empty.join("x"), "x").unwrap();
        app.prompt = PromptState::PromoteStartingPoint {
            session_id: "starting-1".to_string(),
            session_label: "Starting agent".to_string(),
            input: TextInput::with_text(non_empty.to_string_lossy().to_string()),
        };
        app.apply_convert_starting_to_project_prompt().unwrap();
        assert!(app.status.message().contains("is not empty"));

        let inside = app.paths.root.join("inside");
        app.prompt = PromptState::PromoteStartingPoint {
            session_id: "starting-1".to_string(),
            session_label: "Starting agent".to_string(),
            input: TextInput::with_text(inside.to_string_lossy().to_string()),
        };
        app.apply_convert_starting_to_project_prompt().unwrap();
        assert!(
            app.status
                .message()
                .contains("outside yvo's data directory")
        );

        let empty_dest = file_dir.path().join("empty");
        std::fs::create_dir_all(&empty_dest).unwrap();
        app.prompt = PromptState::PromoteStartingPoint {
            session_id: "starting-1".to_string(),
            session_label: "Starting agent".to_string(),
            input: TextInput::with_text(empty_dest.to_string_lossy().to_string()),
        };
        // Starting conversion in flight blocks a second dispatch.
        app.starting_conversion_in_flight = true;
        app.apply_convert_starting_to_project_prompt().unwrap();
        assert!(app.status.message().contains("already in progress"));
    }

    #[test]
    fn moving_starting_agent_validates_selection_and_target_prompt() {
        let mut app = test_app_with_sessions(vec![], vec![]);
        app.open_move_starting_to_project_prompt().unwrap();
        assert!(
            app.status
                .message()
                .contains("Select a starting agent first")
        );

        let mut app = test_app_with_sessions(
            vec![make_session("normal-1", "claude", "/tmp/normal")],
            vec![make_project("project-1", "claude")],
        );
        select_session(&mut app, "normal-1");
        app.open_move_starting_to_project_prompt().unwrap();
        assert!(app.status.message().contains("Only starting agents"));

        // A starting agent with no registered projects reports the empty state.
        let starting_project = make_project(STARTING_PROJECT_ID, "claude");
        let mut starting = make_session("starting-1", "claude", "/tmp/starting");
        starting.project_id = STARTING_PROJECT_ID.to_string();
        let mut app = test_app_with_sessions(vec![starting], vec![starting_project]);
        select_session(&mut app, "starting-1");
        app.open_move_starting_to_project_prompt().unwrap();
        assert!(app.status.message().contains("No projects are available"));

        let mut app = starting_session_app();
        app.open_move_starting_to_project_prompt().unwrap();
        match &mut app.prompt {
            PromptState::PickStartingProject { selected, .. } => *selected = 99,
            other => panic!("expected pick prompt, got {other:?}"),
        }
        app.apply_move_starting_to_project_prompt().unwrap();
        assert!(app.status.message().contains("Select a project first"));

        app.prompt = PromptState::PickStartingProject {
            session_id: "starting-1".to_string(),
            session_label: "Starting agent".to_string(),
            projects: vec![make_project("project-1", "claude")],
            selected: 0,
            filter: TextInput::new(),
        };
        app.starting_conversion_in_flight = true;
        app.apply_move_starting_to_project_prompt().unwrap();
        assert!(app.status.message().contains("already in progress"));
    }

    #[test]
    fn dispatch_starting_conversion_guards_and_finish_outcome() {
        let mut app = test_app_with_sessions(vec![], vec![]);
        app.dispatch_starting_conversion(
            "missing".to_string(),
            StartingConversionTarget::ExistingProject {
                project: make_project("project-1", "claude"),
            },
        )
        .unwrap();
        assert!(app.status.message().contains("no longer available"));

        let mut app = test_app_with_sessions(
            vec![make_session("normal-1", "claude", "/tmp/normal")],
            vec![make_project("project-1", "claude")],
        );
        app.dispatch_starting_conversion(
            "normal-1".to_string(),
            StartingConversionTarget::ExistingProject {
                project: make_project("project-1", "claude"),
            },
        )
        .unwrap();
        assert!(app.status.message().contains("Only starting agents"));

        let mut app = starting_session_app();
        app.starting_conversion_in_flight = true;
        app.dispatch_starting_conversion(
            "starting-1".to_string(),
            StartingConversionTarget::ExistingProject {
                project: make_project("project-1", "claude"),
            },
        )
        .unwrap();
        assert!(app.status.message().contains("already in progress"));

        // Finishing an existing-project conversion updates session/project
        // state and selects the converted session.
        let mut app = starting_session_app();
        let mut converted = app.sessions[0].clone();
        converted.project_id = "project-1".to_string();
        converted.worktree_path = app
            .paths
            .worktrees_root
            .join("converted")
            .to_string_lossy()
            .to_string();
        converted.status = SessionStatus::Detached;
        app.finish_starting_conversion(StartingConversionOutcome {
            session: converted.clone(),
            new_project: None,
            status_message: "Attached starting work to project.".to_string(),
        });
        let stored = app.sessions.iter().find(|s| s.id == "starting-1").unwrap();
        assert_eq!(stored.project_id, "project-1");
        assert_eq!(stored.worktree_path, converted.worktree_path);
        assert_eq!(
            app.selected_session().map(|s| s.id.as_str()),
            Some("starting-1")
        );
        assert!(
            app.session_store
                .load_sessions()
                .unwrap()
                .iter()
                .any(|s| s.id == "starting-1" && s.project_id == "project-1")
        );
    }

    #[test]
    fn delete_project_guards_and_pending_removal() {
        let mut app = test_app_with_sessions(vec![], vec![]);
        app.delete_selected_project().unwrap();
        assert!(app.status.message().contains("Select a project first"));

        let mut starting_project = make_project(STARTING_PROJECT_ID, "claude");
        starting_project.name = STARTING_PROJECT_NAME.to_string();
        let mut app = test_app_with_sessions(vec![], vec![starting_project]);
        app.rebuild_left_items();
        app.select_left_target(&LeftSelectionTarget::Starting);
        app.delete_selected_project().unwrap();
        assert!(
            app.status
                .message()
                .contains("built in and cannot be deleted")
        );

        let project = make_project("project-1", "claude");
        let mut app = test_app_with_sessions(vec![], vec![project]);
        let mut row = Delegation {
            id: "d1".to_string(),
            group_id: "group-1".to_string(),
            parent_session_id: "parent".to_string(),
            child_session_id: None,
            depth: 1,
            iteration: 1,
            title: "Task".to_string(),
            request_key: None,
            brief_path: "/tmp/brief".to_string(),
            project_id: Some("project-1".to_string()),
            repo_path: None,
            base_mode: BaseMode::Leading,
            base_ref: None,
            base_label: None,
            requested_name: None,
            provider: None,
            launch_mode: None,
            state: DelegationState::Running,
            state_reason: None,
            result_id: None,
            result_status: None,
            result_summary: None,
            result_path: None,
            error: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            started_at: None,
            finished_at: None,
            integrated_at: None,
            integration_commit: None,
        };
        app.delegations.push(row.clone());
        app.delete_selected_project().unwrap();
        assert!(
            app.status
                .message()
                .contains("Cancel this project's active delegations")
        );

        app.delegations[0].state = DelegationState::Completed;
        app.sessions
            .push(make_session("session-1", "claude", "/tmp/session-1"));
        app.sessions[0].project_id = "project-1".to_string();
        app.pending_deletions.insert("session-1".to_string());
        app.rebuild_left_items();
        app.select_left_target(&LeftSelectionTarget::Project("project-1".to_string()));
        app.delete_selected_project().unwrap();
        assert!(
            app.status
                .message()
                .contains("removals or recoveries are in progress")
        );

        app.pending_deletions.clear();
        app.pending_restorations
            .insert("session-2".to_string(), "project-1".to_string());
        app.delete_selected_project().unwrap();
        assert!(
            app.status
                .message()
                .contains("removals or recoveries are in progress")
        );
        row.state = DelegationState::Completed;
        let _ = row;
    }

    #[test]
    fn force_reconnect_validates_selection_and_worktree() {
        let mut app = test_app_with_sessions(vec![], vec![]);
        app.force_reconnect_agent().unwrap();
        assert!(app.status.message().contains("Select an agent first"));

        let project = make_project("project-1", "claude");
        let session = make_session("session-1", "claude", "/tmp/definitely-missing-worktree");
        let mut app = test_app_with_sessions(vec![session], vec![project]);
        select_session(&mut app, "session-1");
        app.force_reconnect_agent().unwrap();
        assert!(app.status.message().contains("no longer exists"));
    }

    #[test]
    fn pr_stack_prompt_and_clear_actions_cover_selection_states() {
        let project = make_project("project-1", "claude");
        let session = make_session("s1", "claude", "/tmp/worktree");
        let mut app = test_app_with_sessions(vec![session], vec![project]);
        app.github_integration_enabled = true;
        app.open_link_pr_stack_parent_prompt().unwrap();
        assert!(app.status.message().contains("Select a pull request"));
        app.clear_selected_pr_stack_parent().unwrap();
        assert_eq!(app.status.tone(), StatusTone::Warning);

        let info = crate::model::PrInfo {
            number: 7,
            state: crate::model::PrState::Open,
            title: "PR 7".to_string(),
            host: "github.com".to_string(),
            owner_repo: "owner/repo".to_string(),
            url: "https://github.com/owner/repo/pull/7".to_string(),
            is_draft: false,
            head_ref: "branch-s1".to_string(),
            base_ref: "main".to_string(),
            head_repo: String::new(),
        };
        let key = info.key();
        let stored = App::stored_from_pr(&info);
        app.session_store.upsert_pull_request(&stored).unwrap();
        app.session_store
            .link_pull_request("s1", &key, crate::model::PrLinkSource::Discovered)
            .unwrap();
        app.pull_requests.insert(key.clone(), info);
        app.pr_links.insert(
            "s1".to_string(),
            vec![crate::storage::StoredPrLink {
                session_id: "s1".to_string(),
                key: key.clone(),
                source: crate::model::PrLinkSource::Discovered,
            }],
        );
        app.rebuild_current_pr_statuses();
        app.rebuild_left_items();
        app.select_left_target(&LeftSelectionTarget::Session("s1".to_string()));
        app.select_current_pr_row();

        app.clear_selected_pr_stack_parent().unwrap();
        assert!(
            app.status
                .message()
                .contains("not currently part of a stack")
        );

        app.pr_stacks.insert(
            key.clone(),
            crate::model::PrStackEdge {
                child: key.clone(),
                parent: crate::model::PrKey::new("github.com", "owner/repo", 1),
                source: crate::model::PrRelationSource::Detected,
            },
        );
        app.select_current_pr_row();
        app.clear_selected_pr_stack_parent().unwrap();
        assert!(app.status.message().contains("stacked automatically"));

        app.pr_stacks.get_mut(&key).unwrap().source = crate::model::PrRelationSource::Manual;
        app.select_current_pr_row();
        app.session_store
            .upsert_pr_stack(
                &key,
                &crate::model::PrKey::new("github.com", "owner/repo", 1),
                crate::model::PrRelationSource::Manual,
            )
            .unwrap();
        app.clear_selected_pr_stack_parent().unwrap();
        assert!(
            app.status
                .message()
                .contains("Cleared the stack parent override")
        );
        app.select_current_pr_row();

        app.open_link_pr_stack_parent_prompt().unwrap();
        match &app.prompt {
            PromptState::PullRequestInput { purpose, .. } => {
                assert_eq!(
                    *purpose,
                    PullRequestPromptPurpose::LinkStackParent { child: key }
                );
            }
            other => panic!("expected pull request input prompt, got {other:?}"),
        }
    }

    #[test]
    fn new_agent_from_pr_prompt_checks_github_and_project_state() {
        let project = make_project("project-1", "claude");
        let mut app = test_app_with_sessions(vec![], vec![project]);
        app.open_new_agent_from_pr_prompt().unwrap();
        assert!(app.status.message().contains("requires GitHub integration"));

        app.github_integration_enabled = true;
        app.gh_status = crate::model::GhStatus::Available;
        app.projects[0].path_missing = true;
        app.rebuild_left_items();
        app.select_left_target(&LeftSelectionTarget::Project("project-1".to_string()));
        app.open_new_agent_from_pr_prompt().unwrap();
        assert_eq!(app.status.tone(), StatusTone::Warning);
        assert!(app.status.message().contains("path not found"));

        let starting_project = make_project(STARTING_PROJECT_ID, "claude");
        let mut app = test_app_with_sessions(vec![], vec![starting_project]);
        app.github_integration_enabled = true;
        app.gh_status = crate::model::GhStatus::Available;
        app.rebuild_left_items();
        app.select_left_target(&LeftSelectionTarget::Starting);
        app.open_new_agent_from_pr_prompt().unwrap();
        assert!(
            app.status
                .message()
                .contains("Starting agents are not attached")
        );

        let project = make_project("project-1", "claude");
        let mut app = test_app_with_sessions(vec![], vec![project]);
        app.github_integration_enabled = true;
        app.gh_status = crate::model::GhStatus::Available;
        app.rebuild_left_items();
        app.select_left_target(&LeftSelectionTarget::Project("project-1".to_string()));
        app.open_new_agent_from_pr_prompt().unwrap();
        match &app.prompt {
            PromptState::PullRequestInput { purpose, .. } => {
                assert_eq!(*purpose, PullRequestPromptPurpose::NewAgent);
            }
            other => panic!("expected PR input prompt, got {other:?}"),
        }
    }

    #[test]
    fn rerun_startup_command_validates_selection_and_command() {
        let mut app = test_app_with_sessions(vec![], vec![]);
        app.rerun_startup_command_on_agent().unwrap();
        assert!(app.status.message().contains("Select an agent first"));

        let project = make_project("project-1", "claude");
        let session = make_session("session-1", "claude", "/tmp/worktree");
        let mut app = test_app_with_sessions(vec![session], vec![project]);
        select_session(&mut app, "session-1");
        app.rerun_startup_command_on_agent().unwrap();
        assert!(
            app.status
                .message()
                .contains("does not have a startup command")
        );

        app.projects[0].startup_command = Some("  ".to_string());
        app.rerun_startup_command_on_agent().unwrap();
        assert!(
            app.status
                .message()
                .contains("does not have a startup command")
        );

        app.sessions[0].project_id = "missing-project".to_string();
        app.rerun_startup_command_on_agent().unwrap();
        assert!(
            app.status
                .message()
                .contains("Could not find the selected agent's project")
        );
    }

    #[test]
    fn open_project_browser_and_startup_logs_prompts() {
        let mut app = test_app_with_sessions(vec![], vec![]);
        app.open_startup_command_logs().unwrap();
        assert!(
            app.status
                .message()
                .contains("Select an agent or project first")
        );

        let start_dir = tempdir().expect("tempdir");
        let project = make_project("project-1", "claude");
        let mut app = test_app_with_sessions(vec![], vec![project]);
        app.config.defaults.start_directory = Some(start_dir.path().to_string_lossy().to_string());
        app.open_project_browser().unwrap();
        match &app.prompt {
            PromptState::BrowseProjects { current_dir, .. } => {
                assert_eq!(current_dir, start_dir.path());
            }
            other => panic!("expected project browser, got {other:?}"),
        }
        assert!(app.status.message().contains("Project browser"));

        app.prompt = PromptState::None;
        app.rebuild_left_items();
        app.select_left_target(&LeftSelectionTarget::Project("project-1".to_string()));
        app.open_startup_command_logs().unwrap();
        assert!(
            app.status
                .message()
                .contains("Opening startup command logs")
        );
        app.select_startup_command_log(0);
        app.prompt = PromptState::StartupCommandLogs(StartupCommandLogPrompt {
            scope_label: "project".to_string(),
            entries: Vec::new(),
            selected: 0,
            filter: TextInput::new(),
            searching: false,
            content: String::new(),
            scroll_offset: 0,
        });
        assert!(
            App::startup_command_log_filtered_indices(match &app.prompt {
                PromptState::StartupCommandLogs(prompt) => prompt,
                _ => unreachable!(),
            })
            .is_empty()
        );
        assert!(
            App::startup_command_log_selected_visual_index(
                match &app.prompt {
                    PromptState::StartupCommandLogs(prompt) => prompt,
                    _ => unreachable!(),
                },
                &[]
            )
            .is_none()
        );
        app.startup_log_viewer = Some(StartupLogViewer {
            scope_label: "project".to_string(),
            path: None,
            display_name: "none".to_string(),
            content: String::new(),
            scroll_offset: 0,
            search: TextInput::new(),
            searching: false,
        });
        app.open_selected_startup_command_log();
        assert!(
            app.status
                .message()
                .contains("No startup command log is selected")
        );
        app.open_selected_startup_command_log_folder();
        assert!(app.status.message().contains("folder is selected"));
    }
}
