use super::*;
use anyhow::{Context, bail};

const MACRO_AGENT_READY_TIMEOUT: Duration = Duration::from_secs(10);
const MACRO_AGENT_LAUNCH_TIMEOUT: Duration = Duration::from_secs(30);
const MACRO_AGENT_OUTPUT_SETTLE: Duration = Duration::from_millis(300);
const MACRO_DELIVERY_BADGE_TTL: Duration = Duration::from_secs(3);

enum PendingMacroOutcome {
    Keep,
    Send,
    Fail(String),
}

impl App {
    fn is_current_watched_worktree(&self, watched: &WatchedWorktree) -> bool {
        self.watched_worktree
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
            .is_some_and(|current| {
                current.session_id == watched.session_id
                    && current.path == watched.path
                    && current.base_ref == watched.base_ref
                    && current.fetch_branch == watched.fetch_branch
            })
    }

    /// Status hint pointing at the force-push palette action without
    /// hardcoding a keybinding label the user may have reconfigured.
    fn force_push_hint(&self) -> String {
        let palette_key = self.bindings.label_for(Action::OpenPalette);
        if palette_key.is_empty() {
            "Run the \"force-push-to-remote\" command from the command palette to update it with --force-with-lease.".to_string()
        } else {
            format!(
                "Open the command palette with {palette_key} and run \"force-push-to-remote\" to update it with --force-with-lease."
            )
        }
    }

    /// Report a blocked git operation and let the running agent inspect and
    /// integrate the remote commits that caused the block.
    fn handle_blocked_git_operation(
        &mut self,
        session_id: &str,
        operation_label: &str,
        operation_word: &str,
        branch_name: &str,
        divergence: &git::RemoteDivergence,
    ) {
        let prompt =
            super::input::build_remote_divergence_prompt(operation_word, branch_name, divergence);
        let summary = format!(
            "{operation_label} paused: {} has {} commit(s) that are not in \"{branch_name}\".",
            divergence.remote_ref, divergence.total
        );
        match self.send_prompt_to_agent(session_id, &prompt, true) {
            Ok(()) => self.set_warning(format!(
                "{summary} Sent the details to the agent to integrate them."
            )),
            Err(send_err) => self.set_error(format!(
                "{summary} Agent was not available ({send_err}); fetch and integrate {} before retrying.",
                divergence.remote_ref
            )),
        }
    }

    pub(crate) fn drain_events(&mut self) {
        while let Ok(event) = self.worker_rx.try_recv() {
            match event {
                WorkerEvent::CreateAgentProgress(message) => self.set_busy(message),
                WorkerEvent::CreateAgentFailed(message) => {
                    self.create_agent_in_flight = false;
                    if let Some(pending) = self.pending_starting_macro.take() {
                        self.set_error(format!(
                            "Could not run macro \"{}\": failed to create Starting Point agent: {message}",
                            pending.macro_name
                        ));
                    } else {
                        self.set_error(message);
                    }
                    self.pump_delegation_queue();
                }
                WorkerEvent::SplitOutPrepared { plan } => {
                    self.handle_split_out_prepared(*plan);
                }
                WorkerEvent::SplitOutFailed {
                    request_id,
                    code,
                    message,
                } => {
                    self.fail_split_out(&request_id, code, message);
                }
                WorkerEvent::DelegationIntegrated {
                    request_id,
                    delegation_id,
                    result,
                } => {
                    self.finish_delegation_integration(request_id, delegation_id, result);
                }
                WorkerEvent::StartingConversionCompleted { result } => {
                    self.starting_conversion_in_flight = false;
                    match *result {
                        Ok(outcome) => self.finish_starting_conversion(outcome),
                        Err(message) => self.set_error(message),
                    }
                }
                WorkerEvent::AgentLaunchReady(boxed) => {
                    self.handle_agent_launch_ready(*boxed);
                }
                WorkerEvent::AgentLaunchFailed(boxed) => {
                    self.handle_agent_launch_failed(*boxed);
                }
                WorkerEvent::ProviderSessionIdDiscovered {
                    session_id,
                    provider,
                    provider_session_id,
                    cancellation,
                } => {
                    self.record_provider_session_id(
                        &session_id,
                        &provider,
                        provider_session_id,
                        cancellation,
                    );
                }
                WorkerEvent::ChangedFilesReady {
                    watched,
                    quiet,
                    staged,
                    unstaged,
                    change_base,
                } => {
                    if self.is_current_watched_worktree(&watched) {
                        self.staged_files = staged;
                        self.unstaged_files = unstaged;
                        let label = change_base.base_label.clone();
                        self.change_bases.insert(watched.session_id.clone(), change_base);
                        self.clamp_files_cursor();
                        if !quiet {
                            self.set_info(format!("Changes refreshed against {label}."));
                        }
                    }
                }
                WorkerEvent::ChangedFilesFailed {
                    watched,
                    quiet,
                    message,
                } => {
                    if self.is_current_watched_worktree(&watched) {
                        self.change_bases.remove(&watched.session_id);
                        if !quiet {
                            self.set_error(message);
                        }
                    }
                }
                WorkerEvent::CommitMessageGenerated(msg) => {
                    self.commit_input.clear_overlay();
                    self.commit_input.set_text(msg);
                    self.input_target = InputTarget::CommitMessage;
                    {
                        let exit_key = self.bindings.label_for(Action::ExitCommitInput);
                        let commit_key = self.bindings.label_for(Action::CommitChanges);
                        self.set_info(format!(
                            "AI commit message generated. Press {exit_key} to exit, then {commit_key} to commit.",
                        ));
                    }
                }
                WorkerEvent::CommitMessageFailed(err) => {
                    self.commit_input.clear_overlay();
                    {
                        let gen_key = self.bindings.label_for(Action::GenerateCommitMessage);
                        self.set_error(format!(
                            "Failed to generate AI commit message: {err}. \
                             You can write one manually or retry with {gen_key}.",
                        ));
                    }
                }
                WorkerEvent::PushCompleted {
                    session_id,
                    branch_name,
                    force,
                    outcome,
                } => {
                    if force {
                        self.force_pushes_in_flight.remove(&session_id);
                    }
                    match outcome {
                        PushOutcome::Pushed => {
                            if force {
                                self.set_info(format!(
                                    "Force-pushed \"{branch_name}\" with --force-with-lease. The remote branch now points at the rebased commits."
                                ));
                            } else {
                                self.set_info(
                                    "Pushed to remote successfully. Your changes are now available to collaborators.",
                                );
                            }
                        }
                        PushOutcome::NeedsForcePush { remote_ref } => {
                            let hint = self.force_push_hint();
                            self.set_warning(format!(
                                "Push blocked: {remote_ref} still contains the pre-rebase commits for \"{branch_name}\". {hint}"
                            ));
                        }
                        PushOutcome::Blocked { divergence } => {
                            let label = if force { "Force-push" } else { "Push" };
                            let word = if force { "force-push" } else { "push" };
                            self.handle_blocked_git_operation(
                                &session_id,
                                label,
                                word,
                                &branch_name,
                                &divergence,
                            );
                        }
                        PushOutcome::Failed(err) => {
                            self.set_error(format!(
                                "{} failed: {err}",
                                if force { "Force-push" } else { "Push to remote" }
                            ));
                        }
                    }
                }
                WorkerEvent::PullCompleted {
                    repo_path,
                    target,
                    result,
                } => {
                    self.pulls_in_flight.remove(&repo_path);
                    match target {
                        PullTarget::Project {
                            project_id,
                            project_name,
                            ..
                        } => match result {
                            Ok(branch_name) => {
                                if let Some(existing) = self
                                    .projects
                                    .iter_mut()
                                    .find(|candidate| candidate.id == project_id)
                                    && let Some(branch_name) = branch_name
                                {
                                    existing.current_branch = branch_name;
                                    existing.branch_status =
                                        if existing.leading_branch.as_deref()
                                            == Some(&existing.current_branch)
                                        {
                                            ProjectBranchStatus::Leading
                                        } else if existing.leading_branch.is_some() {
                                            ProjectBranchStatus::NotLeading
                                        } else {
                                            let warning = branch_warning_kind(
                                                Path::new(&existing.path),
                                                &existing.current_branch,
                                            );
                                            branch_status_from_warning(warning.as_ref())
                                        };
                                }
                                self.set_info(format!(
                                    "Refreshed project \"{}\". Local branch is up to date with remote.",
                                    project_name,
                                ));
                            }
                            Err(e) => self
                                .set_error(format!("Project refresh failed for \"{}\": {e}", project_name)),
                        },
                        PullTarget::Session => match result {
                            Ok(_) => {
                                self.set_info(
                                    "Pulled latest changes from remote successfully. Local branch is up to date.",
                                );
                                self.reload_changed_files();
                            }
                            Err(e) => self.set_error(format!("Pull from remote failed: {e}")),
                        },
                    }
                }
                WorkerEvent::RebaseCompleted {
                    session_id,
                    branch_name,
                    base_ref,
                    needs_force_push,
                    result,
                } => {
                    self.rebases_in_flight.remove(&session_id);
                    match result {
                        Ok(()) => {
                            self.change_bases.remove(&session_id);
                            let message = if needs_force_push {
                                let hint = self.force_push_hint();
                                format!(
                                    "Rebased \"{branch_name}\" onto {base_ref}. The remote branch still has the old commits. {hint}"
                                )
                            } else {
                                format!(
                                    "Rebased \"{branch_name}\" onto {base_ref}. Changes will refresh against the updated base."
                                )
                            };
                            self.set_info(message);
                            self.reload_changed_files();
                        }
                        Err(e) => {
                            let status = format!(
                                "Rebase failed for \"{branch_name}\" onto {base_ref}: {e}"
                            );
                            let prompt =
                                super::input::build_rebase_failed_prompt(&branch_name, &base_ref, &e);
                            match self.send_prompt_to_agent(&session_id, &prompt, true) {
                                Ok(()) => self.set_error(format!(
                                    "{status}. Sent the error details to the agent to resolve."
                                )),
                                Err(send_err) => self.set_error(format!(
                                    "{status}. Agent was not available for automatic resolution: {send_err}."
                                )),
                            }
                        }
                    }
                }
                WorkerEvent::RebaseBlockedByRemote {
                    session_id,
                    branch_name,
                    divergence,
                } => {
                    self.rebases_in_flight.remove(&session_id);
                    self.handle_blocked_git_operation(
                        &session_id, "Rebase", "rebase", &branch_name, &divergence,
                    );
                }
                WorkerEvent::ClipboardCopyCompleted { label, result } => match result {
                    Ok(()) => self.set_info(label),
                    Err(e) => self.set_error(format!("Clipboard copy failed: {e}")),
                },
                WorkerEvent::BranchRenameCompleted {
                    session_id,
                    new_branch,
                    previous_title,
                    result,
                } => match result {
                    Ok(()) => {
                        if let Some(session) =
                            self.sessions.iter_mut().find(|s| s.id == session_id)
                        {
                            session.branch_name = new_branch.clone();
                            session.updated_at = Utc::now();
                            let _ = self.session_store.upsert_session(session);
                        }
                        self.update_branch_sync_sessions();
                        self.update_pr_sync_sessions();
                        self.rebuild_left_items();
                        self.set_info(format!(
                            "Renamed agent and branch to \"{new_branch}\"."
                        ));
                    }
                    Err(e) => {
                        // Revert the title so the session doesn't stay in a
                        // mixed state where the display name changed but the
                        // branch didn't.
                        if let Some(session) =
                            self.sessions.iter_mut().find(|s| s.id == session_id)
                        {
                            session.title = previous_title;
                            session.updated_at = Utc::now();
                            let _ = self.session_store.upsert_session(session);
                        }
                        self.rebuild_left_items();
                        self.set_error(format!(
                            "Branch rename failed, reverted agent name: {e}"
                        ));
                    }
                },
                WorkerEvent::BranchBaseStatusesReady(updates) => {
                    for (session_id, change_base) in updates {
                        match change_base {
                            Some(change_base) => {
                                self.change_bases.insert(session_id, change_base);
                            }
                            None => {
                                self.change_bases.remove(&session_id);
                            }
                        }
                    }
                }
                WorkerEvent::BranchSyncReady(updates) => {
                    let mut changed = false;
                    for (session_id, actual_branch) in updates {
                        if let Some(session) =
                            self.sessions.iter_mut().find(|s| s.id == session_id)
                            && session.branch_name != actual_branch {
                                logger::info(&format!(
                                    "branch sync: session {} branch changed {} -> {}",
                                    session_id, session.branch_name, actual_branch,
                                ));
                                session.branch_name = actual_branch;
                                session.updated_at = Utc::now();
                                let _ = self.session_store.upsert_session(session);
                                changed = true;
                            }
                    }
                    if changed {
                        self.update_branch_sync_sessions();
                        self.update_pr_sync_sessions();
                        self.rebuild_left_items();
                    }
                }
                WorkerEvent::GhStatusChecked(status) => {
                    self.gh_status = status;
                    if matches!(status, crate::model::GhStatus::Available)
                        && self.github_integration_enabled
                    {
                        logger::info("[gh-integration] gh CLI is available and authenticated");
                        self.reload_pull_request_state();
                        self.activate_github_integration();
                    } else {
                        logger::info(&format!(
                            "[gh-integration] gh status: {:?}, integration enabled: {}",
                            status, self.github_integration_enabled,
                        ));
                    }
                }
                WorkerEvent::PrStatusReady(results) => {
                    let now = Instant::now();
                    let mut changed = false;
                    for (session_id, outcome) in results {
                        self.pr_last_checked.insert(session_id.clone(), now);
                        match outcome {
                            PrLookup::Found(pr) => {
                                // Persist the canonical PR plus its worktree
                                // association so both survive restarts and
                                // squash-merge branch deletions.
                                let stored = App::stored_from_pr(&pr);
                                if let Err(err) = self.session_store.upsert_pull_request(&stored) {
                                    logger::warn(&format!(
                                        "[gh-integration] failed to persist PR #{}: {err:#}",
                                        pr.number,
                                    ));
                                }
                                if let Err(err) = self.session_store.link_pull_request(
                                    &session_id,
                                    &pr.key(),
                                    crate::model::PrLinkSource::Discovered,
                                ) {
                                    logger::warn(&format!(
                                        "[gh-integration] failed to link session {session_id} to PR #{}: {err:#}",
                                        pr.number,
                                    ));
                                }
                                changed = true;
                            }
                            PrLookup::NotFound {
                                host,
                                owner_repo,
                                branch,
                            } => {
                                if !branch.is_empty()
                                    && let Err(err) = self.session_store.unlink_discovered_pr_for_branch(
                                        &session_id,
                                        &host,
                                        &owner_repo,
                                        &branch,
                                    )
                                {
                                    logger::warn(&format!(
                                        "[gh-integration] failed to unlink stale PR association: {err:#}",
                                    ));
                                }
                                changed = true;
                            }
                            PrLookup::Unavailable(message) => {
                                logger::debug(&format!(
                                    "[gh-integration] PR lookup unavailable for {session_id}: {message}",
                                ));
                            }
                        }
                    }
                    if changed {
                        self.reload_pull_request_state();
                        // Refresh the sync entries so the worker has updated known_pr data.
                        self.update_pr_sync_sessions();
                        self.rebuild_left_items();
                        self.spawn_missing_base_pr_lookups();
                    }
                }
                WorkerEvent::PrBaseLookupFinished { lookup, result } => {
                    self.pr_base_lookups.remove(&lookup);
                    if let Some(pr) = result {
                        let stored = App::stored_from_pr(&pr);
                        if let Err(err) = self.session_store.upsert_pull_request(&stored) {
                            logger::warn(&format!(
                                "[gh-integration] failed to persist base PR #{}: {err:#}",
                                pr.number,
                            ));
                        }
                        self.reload_pull_request_state();
                        self.rebuild_left_items();
                    }
                    // A discovered parent may itself be stacked on a branch
                    // that has no session. Continue walking up the chain
                    // rather than waiting for the next poll interval.
                    self.spawn_missing_base_pr_lookups();
                    // If the base has no PR, leave the lookup timestamp in
                    // place so we do not hammer the API for stack roots.
                }
                WorkerEvent::PrStackParentResolved { child, result } => match result {
                    Ok(parent) => {
                        if let Err(err) =
                            self.session_store.upsert_pull_request(&App::stored_from_pr(&parent))
                        {
                            self.set_error(format!(
                                "Could not persist parent PR #{}: {err:#}",
                                parent.number
                            ));
                        } else if let Err(err) =
                            self.set_manual_pr_stack_parent(&child, &parent.key())
                        {
                            self.set_error(format!(
                                "Could not link PR #{} to parent #{}: {err:#}",
                                child.number, parent.number
                            ));
                        } else {
                            self.reload_pull_request_state();
                            self.rebuild_left_items();
                            self.select_current_pr_row();
                            self.set_info(format!(
                                "Linked PR #{} under parent PR #{} in the stack. This override is kept across automatic detection.",
                                child.number, parent.number
                            ));
                        }
                    }
                    Err(message) => {
                        self.set_error(message);
                    }
                },
                WorkerEvent::PrLinkResolved {
                    request_id,
                    session_id,
                    result,
                } => {
                    let respond = self.pending_control_responses.remove(&request_id);
                    match result {
                        Ok(pr) => {
                            if let Err(err) = self
                                .session_store
                                .upsert_pull_request(&App::stored_from_pr(&pr))
                            {
                                let message =
                                    format!("Could not persist PR #{}: {err:#}", pr.number);
                                if let Some(respond) = respond {
                                    let _ = respond.send(ControlResponse::error(
                                        "persistence_failed",
                                        message.clone(),
                                    ));
                                }
                                self.set_error(message);
                            } else if let Err(err) = self.session_store.link_pull_request(
                                &session_id,
                                &pr.key(),
                                crate::model::PrLinkSource::Manual,
                            ) {
                                let message = format!(
                                    "Could not link PR #{} to the agent: {err:#}",
                                    pr.number
                                );
                                if let Some(respond) = respond {
                                    let _ = respond.send(ControlResponse::error(
                                        "persistence_failed",
                                        message.clone(),
                                    ));
                                }
                                self.set_error(message);
                            } else {
                                self.reload_pull_request_state();
                                self.update_pr_sync_sessions();
                                self.rebuild_left_items();
                                self.select_current_pr_row();
                                let mut response =
                                    self.pull_requests_response(Some(&session_id));
                                response.message = Some(format!(
                                    "Linked PR {}#{} to agent \"{}\".",
                                    pr.owner_repo,
                                    pr.number,
                                    self.sessions
                                        .iter()
                                        .find(|session| session.id == session_id)
                                        .map(|session| session.branch_name.as_str())
                                        .unwrap_or(session_id.as_str()),
                                ));
                                if let Some(respond) = respond {
                                    let _ = respond.send(response);
                                }
                                self.set_info(format!(
                                    "Linked PR {}#{} to the agent.",
                                    pr.owner_repo, pr.number
                                ));
                            }
                        }
                        Err(message) => {
                            if let Some(respond) = respond {
                                let _ = respond
                                    .send(ControlResponse::error("pr_not_found", message.clone()));
                            }
                            self.set_error(message);
                        }
                    }
                }
                WorkerEvent::PullRequestResolved { result } => match result {
                    Ok(pr) => {
                        let request = CreateAgentRequest::PullRequest {
                            project: pr.project.clone(),
                            host: pr.host.clone(),
                            owner_repo: pr.owner_repo.clone(),
                            number: pr.number,
                            title: pr.title.clone(),
                            state: pr.state.clone(),
                            head_branch: pr.head_ref_name.clone(),
                            base_branch: pr.base_ref_name.clone(),
                            custom_name: Some(pr.head_ref_name.clone()),
                            use_existing_branch: false,
                        };
                        if let Err(err) = self.open_name_new_agent_prompt(request) {
                            self.set_error(format!("{err:#}"));
                        } else {
                            self.set_info(format!(
                                "Resolved PR #{}: {}. Confirm or edit the branch name.",
                                pr.number, pr.title
                            ));
                        }
                    }
                    Err(message) => {
                        self.set_error(message);
                    }
                },
                WorkerEvent::RefsChanged(session_id) => {
                    logger::debug(&format!(
                        "[gh-integration] refs watcher: triggering PR check for session {}",
                        session_id,
                    ));
                    self.spawn_pr_check_for_session(&session_id);
                }
                WorkerEvent::BrowserEntriesReady { dir, entries } => {
                    if let PromptState::BrowseProjects {
                        current_dir,
                        entries: current_entries,
                        loading,
                        selected,
                        ..
                    } = &mut self.prompt
                        && *current_dir == dir
                    {
                        *current_entries = entries;
                        *loading = false;
                        *selected = 0;
                    }
                }
                WorkerEvent::ProjectWorktreesReady { project_id, result } => {
                    let mut status_after_update: Option<Result<&'static str, String>> = None;
                    if let PromptState::PickProjectWorktree(prompt) = &mut self.prompt
                        && prompt.project.id == project_id
                    {
                        prompt.loading = false;
                        match result {
                            Ok(entries) => {
                                prompt.selected = selectable_project_worktree_indices_for_filter(
                                    &entries,
                                    &prompt.filter.text,
                                )
                                .into_iter()
                                .next();
                                prompt.entries = entries;
                                prompt.error = None;
                                status_after_update = Some(Ok(
                                    "Choose an available worktree to launch a new agent.",
                                ));
                            }
                            Err(error) => {
                                let project_name = prompt.project.name.clone();
                                prompt.entries.clear();
                                prompt.selected = None;
                                prompt.error = Some(error.clone());
                                status_after_update = Some(Err(format!(
                                    "Failed to load worktrees for project \"{}\": {error}",
                                    project_name
                                )));
                            }
                        }
                    }
                    if let Some(status) = status_after_update {
                        match status {
                            Ok(message) => self.set_info(message),
                            Err(message) => self.set_error(message),
                        }
                    }
                }
                WorkerEvent::DeletedAgentsReady(result) => {
                    let mut status = None;
                    if let PromptState::RecoverDeletedAgent(prompt) = &mut self.prompt {
                        prompt.loading = false;
                        match result {
                            Ok(entries) => {
                                prompt.selected = deleted_agent_indices_for_filter(
                                    &entries,
                                    &prompt.filter.text,
                                )
                                .into_iter()
                                .next();
                                self.archived_sessions = entries
                                    .iter()
                                    .map(|entry| entry.session.clone())
                                    .collect();
                                prompt.entries = entries;
                                prompt.error = None;
                                status = Some(Ok("Choose a deleted agent to restore."));
                            }
                            Err(error) => {
                                prompt.entries.clear();
                                prompt.selected = None;
                                prompt.error = Some(error.clone());
                                status = Some(Err(format!("Could not load deleted agents: {error}")));
                            }
                        }
                    }
                    if let Some(status) = status {
                        match status {
                            Ok(message) => self.set_info(message),
                            Err(message) => self.set_error(message),
                        }
                    }
                }
                WorkerEvent::DeletedAgentRestored { session_id, result } => {
                    self.pending_restorations.remove(&session_id);
                    match result {
                    Ok(session) => {
                        let restored_session_id = session.id.clone();
                        let branch_name = session.branch_name.clone();
                        if self
                            .sessions
                            .iter()
                            .any(|candidate| candidate.worktree_path == session.worktree_path)
                        {
                            match self.session_store.archive_and_delete_session(&session) {
                                Ok(()) => self.set_error(format!(
                                    "Could not restore agent \"{branch_name}\": another agent already uses its worktree."
                                )),
                                Err(error) => self.set_error(format!(
                                    "Could not restore agent \"{branch_name}\" and could not return it to recovery: {error:#}"
                                )),
                            }
                            continue;
                        }
                        let recovery_prompt_is_open = matches!(
                            self.prompt,
                            PromptState::RecoverDeletedAgent(_)
                        );
                        self.sessions.push(session);
                        self.archived_sessions
                            .retain(|archived| archived.id != restored_session_id);
                        self.update_branch_sync_sessions();
                        self.update_pr_sync_sessions();
                        self.reload_pull_request_state();
                        // When the recovery prompt is open the restored agent
                        // is selected and reconnected right after this, so it
                        // must not stay hidden by a filter. Restores that
                        // deliberately leave the view alone keep the filter.
                        if recovery_prompt_is_open {
                            self.reset_left_search_state();
                        }
                        self.rebuild_left_items();
                        if recovery_prompt_is_open {
                            if let Some(index) = self.left_items().iter().position(|item| {
                                matches!(item, LeftItem::Session(index) if self.sessions[*index].id == restored_session_id)
                            }) {
                                self.selected_left = index;
                            }
                            self.prompt = PromptState::None;
                        }
                        self.reload_changed_files();
                        if recovery_prompt_is_open {
                            self.set_info(format!("Restored agent \"{branch_name}\". Reconnecting it now."));
                            if let Err(error) = self.reconnect_selected_session() {
                                self.set_error(format!("Restored agent but could not reconnect it: {error:#}"));
                            }
                        } else {
                            let reconnect_key = self.bindings.label_for(Action::ReconnectAgent);
                            self.set_info(format!(
                                "Restored agent \"{branch_name}\" without interrupting your current view. Select it and press {reconnect_key} to reconnect."
                            ));
                        }
                    }
                    Err(error) => self.set_error(format!("Could not restore deleted agent: {error}")),
                    }
                }
                WorkerEvent::WorktreeRemoveCompleted { session_id, result } => {
                    // Always clear the in-flight guard so the session is
                    // interactive again — whether we're about to remove it
                    // (Ok path) or leave it in place for retry (Err path).
                    self.pending_deletions.remove(&session_id);

                    // Retrieve (and remove) the exact Busy message we set
                    // when the worker was spawned. We compare this against
                    // the current status-line content rather than checking
                    // tone alone, because another operation (push, pull,
                    // refresh, concurrent delete) may have since set its own
                    // Busy message that we must not clobber.
                    let our_busy_msg = self.deletion_busy_messages.remove(&session_id);

                    match result {
                        Ok(branch_already_deleted) => {
                            // Only update the status line if the current
                            // content is still the Busy message we set when
                            // spawning this worker. If another operation
                            // (push, pull, concurrent delete) has since
                            // overwritten it, we should not clobber their
                            // message — the session will visually disappear
                            // from the list, which is sufficient feedback.
                            let our_busy_still_showing =
                                our_busy_msg.as_ref().is_some_and(|msg| {
                                    self.status.tone()
                                        == crate::statusline::StatusTone::Busy
                                        && self.status.message() == msg.as_str()
                                });

                            if self.sessions.iter().any(|s| s.id == session_id) {
                                if let Err(e) = self.finish_delete_session(
                                    &session_id,
                                    true,
                                    Some(branch_already_deleted),
                                    our_busy_still_showing,
                                ) {
                                    self.set_error(format!(
                                        "Worktree removed but session cleanup failed: {e:#}"
                                    ));
                                }
                            } else if our_busy_still_showing {
                                // Session removed by another path; just clear
                                // the lingering Busy so it doesn't stick.
                                self.set_info("Worktree removal finished.");
                            }
                        }
                        Err(msg) => {
                            // Session record is normally still present
                            // because we deferred cleanup until git
                            // succeeded. Look up the session label so the
                            // user knows which agent failed — multiple async
                            // deletes can be in flight concurrently, and a
                            // bare error would be ambiguous.
                            if let Some(session) =
                                self.sessions.iter().find(|s| s.id == session_id)
                            {
                                let name = session
                                    .title
                                    .as_deref()
                                    .unwrap_or(&session.branch_name);
                                self.set_error(format!(
                                    "Worktree delete failed for {} agent \"{name}\": {msg}",
                                    session.provider.as_str(),
                                ));
                            } else {
                                self.set_error(format!(
                                    "Worktree delete failed: {msg}"
                                ));
                            }
                        }
                    }
                }
                WorkerEvent::WorktreeRemoveBatchCompleted {
                    session_id,
                    session_ids,
                    results,
                } => {
                    for id in &session_ids {
                        self.pending_deletions.remove(id);
                    }
                    let our_busy_msg = self.deletion_busy_messages.remove(&session_id);
                    for id in &session_ids {
                        if id != &session_id {
                            self.deletion_busy_messages.remove(id);
                        }
                    }
                    let our_busy_still_showing = our_busy_msg.as_ref().is_some_and(|msg| {
                        self.status.tone() == crate::statusline::StatusTone::Busy
                            && self.status.message() == msg.as_str()
                    });
                    match results {
                        Ok(remove_outcomes) => {
                            if self.sessions.iter().any(|s| s.id == session_id) {
                                let targets = self.deletion_targets(&session_id);
                                if let Err(e) = self.finish_delete_sessions(
                                    &session_id,
                                    &targets,
                                    true,
                                    &remove_outcomes,
                                    our_busy_still_showing,
                                ) {
                                    self.set_error(format!(
                                        "Worktree removed but session cleanup failed: {e:#}"
                                    ));
                                }
                            } else if our_busy_still_showing {
                                self.set_info("Worktree removal finished.");
                            }
                        }
                        Err(msg) => {
                            if let Some(session) =
                                self.sessions.iter().find(|s| s.id == session_id)
                            {
                                let name = session
                                    .title
                                    .as_deref()
                                    .unwrap_or(&session.branch_name);
                                self.set_error(format!(
                                    "Worktree delete failed for {} agent \"{name}\": {msg}",
                                    session.provider.as_str(),
                                ));
                            } else {
                                self.set_error(format!("Worktree delete failed: {msg}"));
                            }
                        }
                    }
                }
                WorkerEvent::WorktreeCleanupRemoveCompleted { candidate, result } => {
                    for session_id in &candidate.session_ids {
                        self.pending_deletions.remove(session_id);
                    }
                    match result {
                        Ok(branch_already_deleted) => {
                            let summary_candidate = candidate.clone();
                            if let Err(e) =
                                self.finish_worktree_cleanup(candidate, branch_already_deleted)
                            {
                                self.worktree_cleanup_failed.push(WorktreeCleanupFailure {
                                    candidate: summary_candidate,
                                    message: format!(
                                        "Worktree removed but cleanup bookkeeping failed: {e:#}"
                                    ),
                                });
                            } else {
                                self.worktree_cleanup_removed.push(summary_candidate);
                            }
                        }
                        Err(msg) => {
                            self.worktree_cleanup_failed
                                .push(WorktreeCleanupFailure {
                                    candidate,
                                    message: msg,
                                });
                        }
                    }
                    self.finish_worktree_cleanup_job_if_done();
                }
                WorkerEvent::WorktreeCleanupCandidatesReady { candidates } => {
                    if matches!(self.prompt, PromptState::WorktreeCleanupStart) {
                        self.show_worktree_cleanup_candidates(candidates);
                    }
                }
                WorkerEvent::ResourceStatsReady(stats) => {
                    self.resource_stats_in_flight = false;
                    if let PromptState::ResourceMonitor {
                        rows,
                        selected_row,
                        expanded,
                        last_refresh,
                        first_sample,
                        ..
                    } = &mut self.prompt
                    {
                        *rows = stats;
                        *last_refresh = Instant::now();
                        *first_sample = false;
                        // Clamp cursor to the (possibly changed) visual row count.
                        let visual = build_visual_rows(rows, expanded);
                        let max_row = visual.len().saturating_sub(1);
                        if *selected_row > max_row {
                            *selected_row = max_row;
                        }
                    }
                }
                WorkerEvent::NonDefaultBranchCheckoutCompleted {
                    action,
                    target_branch,
                    result,
                } => match result {
                    Ok(()) => match action {
                        NonDefaultBranchAction::AddProject {
                            path,
                            name,
                            leading_branch,
                        } => {
                            let display_name = if name.trim().is_empty() {
                                std::path::Path::new(&path)
                                    .file_name()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("project")
                                    .to_string()
                            } else {
                                name.trim().to_string()
                            };
                            let status_message = format!(
                                "Checked out \"{target_branch}\" and added project \"{display_name}\" to workspace."
                            );
                            if let Err(e) = self.finish_add_project_with_status(
                                path,
                                name,
                                target_branch.clone(),
                                leading_branch,
                                status_message,
                            ) {
                                self.set_error(format!("{e:#}"));
                            }
                        }
                        NonDefaultBranchAction::CheckoutProjectDefault { project } => {
                            if let Some(existing) =
                                self.projects.iter_mut().find(|p| p.id == project.id)
                            {
                                existing.current_branch = target_branch.clone();
                                existing.branch_status = ProjectBranchStatus::Leading;
                            }
                            self.set_info(format!(
                                "Checked out \"{target_branch}\" for project \"{}\".",
                                project.name
                            ));
                        }
                    },
                    Err(err) => {
                        // Preserve the full git stderr in the log so
                        // debugging stays possible after the status line
                        // summary is overwritten by the next message.
                        let path = action.repo_path().to_string();
                        logger::error(&format!(
                            "non-default branch checkout failed for {path}: {err}"
                        ));
                        self.set_error(format!(
                            "Couldn't check out \"{target_branch}\" in {path} — resolve in your terminal and retry."
                        ));
                    }
                },
                WorkerEvent::CreateAgentBranchInspected { project, result } => match result {
                    Ok(inspection) => {
                        let project_name = project.name.clone();
                        if let Some(existing) =
                            self.projects.iter_mut().find(|p| p.id == project.id)
                        {
                            existing.current_branch = inspection.current_branch.clone();
                            existing.leading_branch = Some(inspection.leading_branch.clone());
                            existing.branch_status =
                                if existing.current_branch == inspection.leading_branch {
                                    ProjectBranchStatus::Leading
                                } else {
                                    ProjectBranchStatus::NotLeading
                                };
                        }
                        if let Err(err) = self.persist_projects_to_config_and_store() {
                            self.set_error(format!(
                                "Project branch was detected, but config.toml could not be updated: {err:#}"
                            ));
                        }
                        if let Err(err) =
                            self.continue_create_agent_after_branch_inspection(project, inspection)
                        {
                            self.set_error(format!("{err:#}"));
                        } else {
                            self.set_info(format!(
                                "Branch check complete for \"{project_name}\". Confirm or edit the agent name to continue."
                            ));
                        }
                    }
                    Err(err) => {
                        self.set_error(err);
                    }
                },
                WorkerEvent::ProjectBranchStatusReady { project_id, result } => match result {
                    Ok((current_branch, branch_status)) => {
                        if let Some(project) =
                            self.projects.iter_mut().find(|p| p.id == project_id)
                        {
                            project.current_branch = current_branch;
                            project.branch_status = branch_status;
                        }
                    }
                    Err(err) => {
                        logger::debug(&format!(
                            "project branch status inspection failed for {project_id}: {err}"
                        ));
                    }
                },
                WorkerEvent::CheckoutProjectDefaultBranchInspected { project, result } => {
                    match result {
                        Ok((current_branch, warning_kind)) => match warning_kind {
                            Some(BranchWarningKind::Known { default_branch }) => {
                                let mut project = project;
                                project.current_branch = current_branch;
                                self.dispatch_non_default_branch_checkout(
                                    NonDefaultBranchAction::CheckoutProjectDefault { project },
                                    default_branch,
                                    "for the selected project".to_string(),
                                );
                            }
                            Some(BranchWarningKind::Heuristic) => {
                                self.set_error(format!(
                                    "Can't determine the default branch for project \"{}\" while it is on \"{}\". Resolve the default branch in your terminal and retry.",
                                    project.name, current_branch
                                ));
                            }
                            None => {
                                if let Some(existing) =
                                    self.projects.iter_mut().find(|p| p.id == project.id)
                                {
                                    existing.current_branch = current_branch.clone();
                                    existing.branch_status = ProjectBranchStatus::Leading;
                                }
                                self.set_info(format!(
                                    "Project \"{}\" is already on the leading branch \"{}\".",
                                    project.name, current_branch
                                ));
                            }
                        },
                        Err(err) => self.set_error(format!(
                            "Couldn't inspect the default branch for project \"{}\": {err}",
                            project.name
                        )),
                    }
                },
                WorkerEvent::ConfigReloadReady(result) => match *result {
                    Ok(config) => {
                        if let Err(err) = self.apply_reloaded_config(config) {
                            self.set_error(format!(
                                "Config validation passed, but applying it failed: {err:#}"
                            ));
                        } else {
                            self.set_info(
                                "Configuration reloaded. New settings are active now.",
                            );
                        }
                    }
                    Err(message) => {
                        self.open_config_reload_failed_modal(message);
                        self.set_error(
                            "Config reload failed. Review the modal before retrying.",
                        );
                    }
                },
                WorkerEvent::ConfigRecoverCompleted(result) => match result {
                    Ok(()) => {
                        self.set_info(
                            "Restored the last working configuration to config.toml.",
                        );
                    }
                    Err(message) => {
                        self.set_error(format!(
                            "Couldn't restore the last working configuration: {message}"
                        ));
                    }
                },
                WorkerEvent::ProjectPersistenceCompleted { action, result } => {
                    match &action {
                        ProjectPersistenceAction::Remove { project_id, .. }
                        | ProjectPersistenceAction::Delete { project_id, .. } => {
                            self.pending_project_removals.remove(project_id);
                        }
                        _ => {}
                    }
                    let pending_action = action.clone();
                    let pending_result = result.clone();
                    self.apply_project_persistence_result(action, result);
                    if matches!(pending_action, ProjectPersistenceAction::Add { .. }) {
                        self.finish_pending_split_out_registration(
                            &pending_action,
                            &pending_result,
                        );
                    }
                }
                WorkerEvent::GlobalEnvPersistenceCompleted { env, result } => match result {
                    Ok(()) => {
                        self.config.env = env;
                        if self.config.env.is_empty() {
                            self.set_info("Global environment variables cleared.");
                        } else {
                            self.set_info(format!(
                                "Saved {} global environment variable(s). New agents and terminals will receive them unless a project overrides the same key.",
                                self.config.env.len()
                            ));
                        }
                    }
                    Err(err) => {
                        self.set_error(format!(
                            "Could not save global environment variables to config.toml: {err}"
                        ));
                    }
                },
                WorkerEvent::StartupCommandRerunCompleted(result) => match result.status {
                    Ok(()) => {
                        let palette_key = self.bindings.label_for(Action::OpenPalette);
                        self.set_info(format!(
                            "Startup command completed for project \"{}\". Press {palette_key} and run read-startup-command-logs to view the latest log.",
                            result.project_name
                        ));
                    }
                    Err(err) => self.set_error(format!(
                        "Startup command failed for project \"{}\": {err}. Run read-startup-command-logs for details.",
                        result.project_name
                    )),
                },
                WorkerEvent::StartupCommandLogsLoaded {
                    scope_label,
                    result,
                } => match result {
                    Ok(log) => {
                        self.input_target = InputTarget::None;
                        self.terminal_selection = None;
                        self.prompt = PromptState::None;
                        self.fullscreen_overlay = FullscreenOverlay::StartupLog;
                        self.startup_log_viewer = Some(StartupLogViewer {
                            scope_label,
                            path: log.path,
                            display_name: log.display_name,
                            content: log.content,
                            scroll_offset: 0,
                            search: TextInput::new(),
                            searching: false,
                        });
                    }
                    Err(err) => self.set_error(format!(
                        "Could not read startup command logs for {scope_label}: {err}"
                    )),
                },
                WorkerEvent::OpenPathCompleted { target, result } => match result {
                    Ok(()) => self.set_info(format!("Opened {target}.")),
                    Err(err) => self.set_error(format!("Could not open {target}: {err}")),
                },
            }
        }
        self.retry_hung_resume_sessions();
        // Detect PTY exits.
        let mut exited = Vec::new();
        for (session_id, provider) in &mut self.providers {
            let exit_success = provider.try_wait().map(|status| status.success());
            if exit_success.is_some() || provider.is_exited() {
                let is_minimal = provider.has_minimal_output(5);
                let output = if is_minimal {
                    provider.visible_text_excerpt(usize::MAX)
                } else {
                    String::new()
                };
                exited.push((session_id.clone(), exit_success, is_minimal, output));
            }
        }

        // For sessions that were spawned with resume_args and exited before
        // producing any output, retry with regular args (fresh session).
        // This handles `claude --continue || claude` style fallback.
        let mut retried = HashSet::new();
        for (session_id, _, is_minimal, _) in &exited {
            if self.resume_fallback_candidates.remove(session_id).is_none() {
                continue;
            }
            // Check whether the exited process produced only minimal output
            // (no scrollback and ≤5 visible lines). A failed `--continue`
            // typically prints 1-2 lines of error; a real session produces
            // far more output and scrollback history.
            if !is_minimal {
                continue;
            }
            let Some(session) = self.sessions.iter().find(|s| s.id == *session_id).cloned() else {
                continue;
            };
            self.cancel_provider_session_id_discovery(session_id);
            self.providers.remove(session_id);
            self.running_provider_pins.remove(session_id);
            self.last_pty_activity.remove(session_id);
            logger::info(&format!(
                "resume args exited without output for agent \"{}\", retrying with regular args",
                session.branch_name
            ));
            let proj_name = self.project_name_for_session(&session);
            let status_message = format!(
                "No prior session to resume for agent \"{}\". Started a fresh {} session in project \"{}\".",
                session.branch_name,
                session.provider.as_str(),
                proj_name,
            );
            let request = self.agent_launch_request(
                session,
                false,
                AgentLaunchKind::ResumeFallback { status_message },
            );
            if self.dispatch_agent_launch(request) {
                retried.insert(session_id.clone());
            } else {
                self.mark_session_status(session_id, SessionStatus::Detached);
            }
        }

        for (session_id, exit_success, _, _) in &exited {
            if retried.contains(session_id) {
                continue;
            }
            self.cancel_provider_session_id_discovery(session_id);
            self.providers.remove(session_id);
            self.running_provider_pins.remove(session_id);
            self.last_pty_activity.remove(session_id);
            if *exit_success == Some(true) {
                self.mark_session_desired_running(session_id, false);
            }
            self.mark_session_status(session_id, SessionStatus::Detached);
            if let Some(delegation) = self.delegations.iter_mut().find(|delegation| {
                delegation.child_session_id.as_deref() == Some(session_id.as_str())
            }) && delegation.state.is_active()
            {
                delegation.state = DelegationState::Exited;
                delegation.state_reason = Some(match exit_success {
                    Some(true) => "child PTY exited without a finish report".to_string(),
                    Some(false) => "child PTY exited with a non-zero status".to_string(),
                    None => "child PTY exited without a finish report".to_string(),
                });
                delegation.finished_at = Some(Utc::now());
                delegation.updated_at = Utc::now();
                let _ = self.session_store.upsert_delegation(delegation);
            }
        }
        if !exited.is_empty() {
            // If the currently-viewed session just exited (and was not retried),
            // leave interactive mode.
            if let Some(current) = self.selected_session()
                && let Some((_, exit_success, is_minimal, excerpt)) =
                    exited.iter().find(|(id, _, _, _)| id == &current.id)
                && !retried.contains(&current.id)
            {
                let key = self.bindings.label_for(Action::ReconnectAgent);
                if self.session_surface == SessionSurface::Agent {
                    if *is_minimal && !excerpt.trim().is_empty() {
                        let provider = self.running_provider_for(current).as_str().to_string();
                        logger::error(&format!(
                            "Agent CLI process for agent \"{}\" ({provider}) exited. Full captured output:\n{}",
                            current.branch_name, excerpt
                        ));
                    }
                    let status =
                        agent_exit_status_message(*exit_success, *is_minimal, excerpt, &key);
                    self.input_target = InputTarget::None;
                    self.fullscreen_overlay = FullscreenOverlay::None;
                    self.focus = FocusPane::Left;
                    if *exit_success == Some(false) {
                        self.set_error(status);
                    } else {
                        self.set_info(status);
                    }
                } else {
                    self.set_info(format!(
                        "Agent CLI process exited. Companion terminal is still available; press \"{key}\" to relaunch the agent."
                    ));
                }
            }
            // Trigger PR status check for exited agents.
            for sid in &exited {
                let session_id = &sid.0;
                if !retried.contains(session_id) {
                    self.spawn_pr_check_for_session(session_id);
                }
            }
            // Delegation glyphs live in the sidebar, so refresh them after a
            // child PTY exit changes the delegation state.
            self.rebuild_left_items_preserving_selection();
        }

        let mut exited_terminal_ids = Vec::new();
        for (terminal_id, terminal) in &mut self.companion_terminals {
            if terminal.client.is_exited() || terminal.client.try_wait().is_some() {
                exited_terminal_ids.push(terminal_id.clone());
            }
        }
        for terminal_id in &exited_terminal_ids {
            self.companion_terminals.remove(terminal_id);
        }
        if !exited_terminal_ids.is_empty() {
            // If the active terminal just exited, close the overlay.
            if let Some(ref active_id) = self.active_terminal_id
                && exited_terminal_ids.contains(active_id)
            {
                self.active_terminal_id = None;
                if self.input_target == InputTarget::Terminal {
                    self.input_target = InputTarget::None;
                }
                self.fullscreen_overlay = FullscreenOverlay::None;
                self.session_surface = SessionSurface::Agent;
                self.set_info("Terminal exited. Press the terminal key to launch a new one.");
            }
            self.clamp_terminal_cursor();
        }

        // Poll foreground process names every ~2 seconds (every 20 ticks).
        if self.tick_count.is_multiple_of(20) {
            for terminal in self.companion_terminals.values_mut() {
                terminal.foreground_cmd = terminal.client.foreground_process_name();
            }
        }

        // Spawn a background worker to refresh resource monitor stats when
        // the overlay is open and enough wall-clock time has elapsed (~2s).
        if let PromptState::ResourceMonitor {
            ref last_refresh, ..
        } = self.prompt
            && last_refresh.elapsed() >= Duration::from_secs(2)
        {
            self.spawn_resource_stats_worker();
        }

        // Keep the poller's interval flag in sync with whether any runtime PTY is alive.
        self.has_active_processes
            .store(self.running_process_count() > 0, Ordering::Relaxed);
    }

    pub(crate) fn apply_project_persistence_result(
        &mut self,
        action: ProjectPersistenceAction,
        result: Result<(), String>,
    ) {
        if let Err(err) = result {
            match action {
                ProjectPersistenceAction::Add { project, .. } => {
                    self.set_error(format!(
                        "Could not save project \"{}\" to the database: {err}",
                        project.name
                    ));
                }
                ProjectPersistenceAction::Remove { project_name, .. } => {
                    self.set_error(format!(
                        "Could not remove project \"{project_name}\" from the database: {err}"
                    ));
                }
                ProjectPersistenceAction::Delete { project_name, .. } => {
                    self.set_error(format!(
                        "Could not finish deleting project \"{project_name}\" from the database: {err}"
                    ));
                }
                ProjectPersistenceAction::UpdateDefaultProvider { project_name, .. } => {
                    self.set_error(format!(
                        "Could not save the provider change for project \"{project_name}\": {err}"
                    ));
                }
                ProjectPersistenceAction::UpdateAutoReopen { project_name, .. } => {
                    self.set_error(format!(
                        "Could not save the auto-reopen change for project \"{project_name}\": {err}"
                    ));
                }
                ProjectPersistenceAction::UpdateStartupCommand { project_name, .. } => {
                    self.set_error(format!(
                        "Could not save the startup command for project \"{project_name}\": {err}"
                    ));
                }
                ProjectPersistenceAction::UpdateEnv { project_name, .. } => {
                    self.set_error(format!(
                        "Could not save environment variables for project \"{project_name}\": {err}"
                    ));
                }
            }
            return;
        }

        match action {
            ProjectPersistenceAction::Add {
                project,
                status_message,
                quiet,
            } => {
                let project_id = project.id.clone();
                let selected_before = self.selected_left_target();
                if let Some(existing) = self
                    .projects
                    .iter_mut()
                    .find(|candidate| candidate.id == project.id)
                {
                    *existing = project;
                } else {
                    self.projects.push(project);
                }
                self.rebuild_left_items();
                if quiet {
                    if let Some(target) = selected_before {
                        self.select_left_target(&target);
                    }
                } else {
                    let selected_converted_session = self
                        .left_items()
                        .get(self.selected_left)
                        .is_some_and(|item| match item {
                            LeftItem::Session(index) => {
                                self.sessions[*index].project_id == project_id
                            }
                            _ => false,
                        });
                    if !selected_converted_session
                        && let Some(index) = self.left_items().iter().position(|item| {
                            matches!(item, LeftItem::Project(project_index) if self.projects[*project_index].id == project_id)
                        })
                    {
                        self.selected_left = index;
                    }
                    // The freshly added project is now selected and has no agents,
                    // so refresh the right-pane file lists. Without this, the
                    // previously selected project's changed files linger and look
                    // like they belong to the brand-new project.
                    self.reload_changed_files();
                }
                if let Err(err) = self.persist_config_projects_from_runtime() {
                    self.set_error(format!(
                        "Project was saved to the database, but config.toml could not be updated: {err:#}"
                    ));
                    return;
                }
                if !quiet {
                    self.set_info(status_message);
                }
            }
            ProjectPersistenceAction::Remove {
                project_id,
                project_name,
            } => {
                // Capture the selection before the project list shrinks; the
                // cached item indices become stale once the vector changes.
                let selected_before = self.selected_left_target();
                let removed_was_selected = self.selection_belongs_to_project(&project_id);
                let previous_target = if self.left_search_is_filtering() && removed_was_selected {
                    self.previous_left_target()
                } else {
                    None
                };
                self.projects.retain(|project| project.id != project_id);
                self.rebuild_left_items();
                self.restore_selection_after_removal(
                    selected_before,
                    removed_was_selected,
                    previous_target,
                );
                // Selection moved to a different item; refresh the right-pane
                // file lists so they match the new selection instead of the
                // removed project's stale changes.
                self.reload_changed_files();
                if let Err(err) = self.persist_config_projects_from_runtime() {
                    self.set_error(format!(
                        "Project was removed from the database, but config.toml could not be updated: {err:#}"
                    ));
                    return;
                }
                self.set_info(format!("Removed project \"{project_name}\" from app"));
            }
            ProjectPersistenceAction::Delete {
                project_id,
                project_name,
            } => {
                let selected_before = self.selected_left_target();
                let removed_was_selected = self.selection_belongs_to_project(&project_id);
                let previous_target = if self.left_search_is_filtering() && removed_was_selected {
                    self.previous_left_target()
                } else {
                    None
                };
                self.projects.retain(|project| project.id != project_id);
                self.rebuild_left_items();
                self.restore_selection_after_removal(
                    selected_before,
                    removed_was_selected,
                    previous_target,
                );
                self.reload_changed_files();
                if let Err(err) = self.persist_config_projects_from_runtime() {
                    self.set_error(format!(
                        "Project was deleted from the database, but config.toml could not be updated: {err:#}"
                    ));
                    return;
                }
                self.set_info(format!(
                    "Deleted project \"{project_name}\" and all its agents"
                ));
            }
            ProjectPersistenceAction::UpdateDefaultProvider {
                project_id,
                project_name,
                provider,
                global_default,
            } => {
                if let Some(project) = self
                    .projects
                    .iter_mut()
                    .find(|project| project.id == project_id)
                {
                    project.explicit_default_provider = provider.clone();
                }
                refresh_project_defaults(&mut self.projects, &self.config);
                self.rebuild_left_items();
                if let Err(err) = self.persist_config_projects_from_runtime() {
                    self.set_error(format!(
                        "Provider preference saved to the database for \"{project_name}\", but config.toml could not be updated: {err:#}"
                    ));
                    return;
                }
                let message = match provider {
                    Some(provider) => format!(
                        "Project provider for \"{}\" changed to {}. Future agents in this project will use it; existing agents keep their current provider.",
                        project_name,
                        provider.as_str(),
                    ),
                    None => format!(
                        "\"{}\" now inherits the global default provider ({}). Future agents in this project will use it; existing agents keep their current provider.",
                        project_name,
                        global_default.as_str(),
                    ),
                };
                self.set_info(message);
            }
            ProjectPersistenceAction::UpdateAutoReopen {
                project_id,
                project_name,
                auto_reopen_agents,
            } => {
                if let Some(project) = self
                    .projects
                    .iter_mut()
                    .find(|project| project.id == project_id)
                {
                    project.auto_reopen_agents = auto_reopen_agents;
                }
                if let Err(err) = self.persist_config_projects_from_runtime() {
                    self.set_error(format!(
                        "Auto-reopen preference saved to the database for \"{project_name}\", but config.toml could not be updated: {err:#}"
                    ));
                    return;
                }
                let enabled = auto_reopen_agents.unwrap_or(true);
                self.set_info(format!(
                    "Startup auto-reopen {} for project \"{}\".",
                    if enabled { "enabled" } else { "disabled" },
                    project_name
                ));
            }
            ProjectPersistenceAction::UpdateStartupCommand {
                project_id,
                project_name,
                startup_command,
            } => {
                if let Some(project) = self
                    .projects
                    .iter_mut()
                    .find(|project| project.id == project_id)
                {
                    project.startup_command = startup_command.clone();
                }
                if let Err(err) = self.persist_config_projects_from_runtime() {
                    self.set_error(format!(
                        "Startup command saved to the database for \"{project_name}\", but config.toml could not be updated: {err:#}"
                    ));
                    return;
                }
                match startup_command {
                    Some(command) => self.set_info(format!(
                        "Startup command for project \"{project_name}\" set to: {command}"
                    )),
                    None => self.set_info(format!(
                        "Startup command cleared for project \"{project_name}\"."
                    )),
                }
            }
            ProjectPersistenceAction::UpdateEnv {
                project_id,
                project_name,
                env,
            } => {
                if let Some(project) = self
                    .projects
                    .iter_mut()
                    .find(|project| project.id == project_id)
                {
                    project.env = env.clone();
                }
                if let Err(err) = self.persist_config_projects_from_runtime() {
                    self.set_error(format!(
                        "Environment variables saved to the database for \"{project_name}\", but config.toml could not be updated: {err:#}"
                    ));
                    return;
                }
                if env.is_empty() {
                    self.set_info(format!(
                        "Environment variables cleared for project \"{project_name}\"."
                    ));
                } else {
                    self.set_info(format!(
                        "Saved {} environment variable(s) for project \"{project_name}\". New agents and terminals will receive them.",
                        env.len()
                    ));
                }
            }
        }
    }

    pub(crate) fn spawn_project_persistence(&self, action: ProjectPersistenceAction) {
        let db_path = self.paths.sessions_db_path.clone();
        let tx = self.worker_tx.clone();
        thread::spawn(move || {
            let result = (|| -> Result<()> {
                let store = SessionStore::open(&db_path)?;
                match &action {
                    ProjectPersistenceAction::Add { project, .. } => {
                        store.upsert_project(&crate::config::ProjectConfig {
                            id: project.id.clone(),
                            path: project.path.clone(),
                            name: Some(project.name.clone()),
                            default_provider: project
                                .explicit_default_provider
                                .as_ref()
                                .map(|provider| provider.as_str().to_string()),
                            leading_branch: project.leading_branch.clone(),
                            auto_reopen_agents: project.auto_reopen_agents,
                            startup_command: project.startup_command.clone(),
                            env: project.env.clone(),
                        })?;
                    }
                    ProjectPersistenceAction::Remove { project_id, .. }
                    | ProjectPersistenceAction::Delete { project_id, .. } => {
                        store.delete_project(project_id)?;
                    }
                    ProjectPersistenceAction::UpdateDefaultProvider {
                        project_id,
                        provider,
                        ..
                    } => {
                        store.update_project_default_provider(
                            project_id,
                            provider.as_ref().map(|provider| provider.as_str()),
                        )?;
                    }
                    ProjectPersistenceAction::UpdateAutoReopen {
                        project_id,
                        auto_reopen_agents,
                        ..
                    } => {
                        store.update_project_auto_reopen(project_id, *auto_reopen_agents)?;
                    }
                    ProjectPersistenceAction::UpdateStartupCommand {
                        project_id,
                        startup_command,
                        ..
                    } => {
                        store.update_project_startup_command(
                            project_id,
                            startup_command.as_deref(),
                        )?;
                    }
                    ProjectPersistenceAction::UpdateEnv {
                        project_id, env, ..
                    } => {
                        store.update_project_env(project_id, env)?;
                    }
                }
                Ok(())
            })()
            .map_err(|err| format!("{err:#}"));
            let _ = tx.send(WorkerEvent::ProjectPersistenceCompleted { action, result });
        });
    }

    pub(crate) fn spawn_global_env_persistence(
        &self,
        env: std::collections::BTreeMap<String, String>,
    ) {
        let mut config = self.config.clone();
        config.env = env.clone();
        let config_path = self.paths.config_path.clone();
        let tx = self.worker_tx.clone();
        thread::spawn(move || {
            let bindings = crate::keybindings::RuntimeBindings::from_keys_config(&config.keys);
            let result = crate::config::save_config(&config_path, &config, &bindings)
                .map_err(|err| format!("{err:#}"));
            let _ = tx.send(WorkerEvent::GlobalEnvPersistenceCompleted { env, result });
        });
    }

    fn handle_agent_launch_ready(&mut self, data: AgentLaunchReadyData) {
        let AgentLaunchReadyData {
            request,
            client,
            previous_provider_session_ids,
        } = data;
        let session = request.session.clone();
        let session_id = session.id.clone();
        self.agent_launches_in_flight.remove(&session_id);
        self.last_pty_size = request.pty_size;

        if let AgentLaunchKind::Create {
            status_message,
            repo_path,
            owns_worktree,
            startup_result,
            request_id,
            focus_on_ready,
            handoff_prompt,
            project_added,
            delegation_id,
        } = request.kind.clone()
        {
            self.create_agent_in_flight = false;
            if let Some(delegation_id) = delegation_id.as_deref()
                && !self.delegations.iter().any(|delegation| {
                    delegation.id == delegation_id && delegation.state != DelegationState::Cancelled
                })
            {
                // The parent agent was deleted (or the delegation cancelled)
                // while the worktree and PTY launch were in flight. Drop the
                // new session instead of resurrecting work under a deleted
                // parent, and clean up the worktree off the UI thread.
                if owns_worktree {
                    let repo_path = repo_path.clone();
                    let worktree_path = session.worktree_path.clone();
                    let branch_name = session.branch_name.clone();
                    thread::spawn(move || {
                        if let Err(err) = git::remove_worktree(
                            Path::new(&repo_path),
                            Path::new(&worktree_path),
                            &branch_name,
                        ) {
                            logger::warn(&format!(
                                "failed to remove worktree for cancelled delegation \"{branch_name}\": {err:#}"
                            ));
                        }
                    });
                }
                if let Some(request_id) = request_id {
                    self.abandon_split_out(&request_id);
                } else {
                    self.split_out_in_flight = false;
                    self.split_out_create_started = false;
                    self.pending_split_out = None;
                    self.pump_delegation_queue();
                }
                return;
            }
            if let Err(err) = self.session_store.upsert_session(&session) {
                logger::error(&format!(
                    "session store upsert failed for {}: {err}",
                    session.id
                ));
                if owns_worktree {
                    let _ = git::remove_worktree(
                        Path::new(&repo_path),
                        Path::new(&session.worktree_path),
                        &session.branch_name,
                    );
                }
                if let Some(request_id) = request_id {
                    self.fail_split_out(
                        &request_id,
                        "persistence_failed",
                        format!(
                            "Related agent \"{}\" was created but could not be saved: {err}",
                            session.branch_name
                        ),
                    );
                } else if let Some(pending) = self.pending_starting_macro.take() {
                    self.set_error(format!(
                        "Could not run macro \"{}\": Starting Point agent \"{}\" was created but could not be saved: {err}",
                        pending.macro_name, session.branch_name
                    ));
                } else {
                    self.set_error(format!("Failed to persist session: {err}"));
                }
                return;
            }
            let selection_before = self.selected_left_target();
            self.detach_conflicting_worktree_session(&session.worktree_path, &session.id);
            self.providers.insert(session.id.clone(), client);
            self.sessions.insert(0, session.clone());
            if let Some(delegation_id) = delegation_id.as_deref()
                && let Some(delegation) = self
                    .delegations
                    .iter_mut()
                    .find(|delegation| delegation.id == delegation_id)
            {
                delegation.child_session_id = Some(session.id.clone());
                if matches!(
                    delegation.state,
                    DelegationState::Queued
                        | DelegationState::Preparing
                        | DelegationState::Starting
                        | DelegationState::Interrupted
                        | DelegationState::Resuming
                ) {
                    delegation.state = DelegationState::Running;
                    delegation.state_reason = None;
                }
                delegation.started_at = Some(Utc::now());
                delegation.updated_at = Utc::now();
                let _ = self.session_store.upsert_delegation(delegation);
            }
            if let Some(pr) = request.source_pr.as_ref()
                && let Err(err) = self.link_imported_pull_request(&session.id, pr)
            {
                logger::warn(&format!(
                    "[gh-integration] failed to link imported PR #{}: {err:#}",
                    pr.number
                ));
            }
            self.mark_session_provider_started(&session.id);
            if request.resume {
                self.resume_fallback_candidates
                    .insert(session.id.clone(), Instant::now());
            } else {
                self.spawn_provider_session_id_discovery(
                    &session,
                    previous_provider_session_ids.clone(),
                );
            }
            self.update_branch_sync_sessions();
            self.update_pr_sync_sessions();
            if self.github_integration_enabled
                && matches!(self.gh_status, crate::model::GhStatus::Available)
            {
                // Newly created worktrees need to be added to the refs watcher
                // so a push triggers an immediate PR check.
                self.spawn_refs_watcher();
            }
            if focus_on_ready {
                // A newly created agent must be visible and selected, so drop
                // any sidebar filter that would hide it.
                self.reset_left_search_state();
                self.rebuild_left_items();
                self.selected_left = self
                    .left_items()
                    .iter()
                    .position(|item| matches!(item, LeftItem::Session(index) if self.sessions.get(*index).map(|candidate| candidate.id.as_str()) == Some(session.id.as_str())))
                    .unwrap_or(0);
                self.reload_changed_files();
                self.show_agent_surface();
                self.input_target = InputTarget::Agent;
                self.fullscreen_overlay = FullscreenOverlay::Agent;
            } else {
                // Agent-initiated split-out must not yank the user away from
                // the source agent.
                self.rebuild_left_items();
                if let Some(target) = selection_before {
                    self.select_left_target(&target);
                }
                self.reload_changed_files_quiet();
            }

            let initial_prompt_args = initial_prompt_args_for_request(&request);
            if initial_prompt_args.is_none()
                && let Some(prompt) = handoff_prompt.as_deref()
                && let Some(provider) = self.providers.get(&session.id)
            {
                // A raw newline would submit the prompt early in most agent
                // TUIs, so flatten it into a single instruction line.
                let mut payload = one_line_prompt(prompt).into_bytes();
                if !payload.ends_with(b"\r") {
                    payload.push(b'\r');
                }
                provider.write_bytes_after_first_output(
                    payload,
                    Duration::from_secs(10),
                    Duration::from_millis(150),
                );
            }

            let startup_error = startup_result
                .as_ref()
                .and_then(|result| match &result.status {
                    Err(err) => Some(err.clone()),
                    Ok(()) => None,
                });

            if let Some(request_id) = request_id {
                let project = self
                    .projects
                    .iter()
                    .find(|project| project.id == session.project_id)
                    .cloned()
                    .unwrap_or_else(|| scrub_project_for_response(&session));
                let mut response =
                    self.control_response_for_session(&session, &project, project_added);
                if let Some(err) = startup_error.as_deref() {
                    response.status = Some("launched_with_startup_warning".to_string());
                    response.message = Some(format!(
                        "Created related agent \"{}\" in project \"{}\", but its startup command failed: {err}. Open the agent and run read-startup-command-logs for details.",
                        session.branch_name, project.name
                    ));
                }
                self.complete_split_out(&request_id, response);
            } else if let Some(err) = startup_error.as_deref() {
                self.set_error(format!(
                    "Startup command failed for agent \"{}\": {err}. Run read-startup-command-logs for details.",
                    session.branch_name
                ));
            } else {
                self.set_info(status_message);
                self.pump_delegation_queue();
            }
            if session.is_starting() {
                let delivered_via_initial_prompt =
                    handoff_prompt.is_some() && initial_prompt_args.is_some();
                if delivered_via_initial_prompt {
                    if let Some(pending) = self.pending_starting_macro.take() {
                        self.record_macro_delivery(
                            &session.id,
                            None,
                            SessionSurface::Agent,
                            MacroDeliveryState::Sent,
                        );
                        if startup_error.is_none() {
                            let mut message = format!(
                                "Sent macro \"{}\" to agent \"{}\" as its initial prompt.",
                                pending.macro_name, session.branch_name
                            );
                            message.push_str(&self.macro_view_hint(SessionSurface::Agent));
                            self.set_info(message);
                        }
                    }
                } else {
                    self.queue_starting_macro_for_session(&session);
                }
            }
            return;
        }

        if !self.sessions.iter().any(|s| s.id == session.id) {
            logger::info(&format!(
                "dropping launched PTY for missing session {}",
                session.id
            ));
            return;
        }

        self.detach_conflicting_worktree_session(&session.worktree_path, &session.id);
        self.providers.insert(session.id.clone(), client);
        if request.resume {
            self.resume_fallback_candidates
                .insert(session.id.clone(), Instant::now());
        } else {
            self.spawn_provider_session_id_discovery(&session, previous_provider_session_ids);
        }
        self.mark_session_desired_running(&session.id, true);
        self.mark_session_status(&session.id, SessionStatus::Active);
        self.mark_session_provider_started(&session.id);
        if let Some(delegation) = self
            .delegations
            .iter_mut()
            .find(|delegation| delegation.child_session_id.as_deref() == Some(session.id.as_str()))
            && delegation.state == DelegationState::Interrupted
        {
            delegation.state = DelegationState::Running;
            delegation.state_reason = None;
            delegation.updated_at = Utc::now();
            let _ = self.session_store.upsert_delegation(delegation);
            self.rebuild_left_items_preserving_selection();
        }

        match request.kind {
            AgentLaunchKind::Reconnect {
                status_message,
                focus,
            } => {
                if focus {
                    self.show_agent_surface();
                    self.input_target = InputTarget::Agent;
                    self.fullscreen_overlay = FullscreenOverlay::Agent;
                }
                self.set_info(status_message);
            }
            AgentLaunchKind::ForceReconnect { status_message } => {
                self.show_agent_surface();
                self.input_target = InputTarget::Agent;
                self.fullscreen_overlay = FullscreenOverlay::Agent;
                self.set_info(status_message);
            }
            AgentLaunchKind::ResumeFallback { status_message } => {
                if self.selected_session().map(|selected| selected.id.as_str())
                    == Some(session.id.as_str())
                {
                    self.show_agent_surface();
                    self.input_target = InputTarget::Agent;
                    self.fullscreen_overlay = FullscreenOverlay::Agent;
                }
                self.set_info(status_message);
            }
            AgentLaunchKind::StartupAutoReopen => {}
            AgentLaunchKind::Create { .. } => unreachable!("create launch handled above"),
        }
        // Any launch kind can complete while a macro is queued for the session.
        self.mark_pending_macros_ready(&session.id);
    }

    /// Attach the macro that created this Starting Point agent to the new
    /// session so `flush_pending_macro_sends` can deliver it once the provider
    /// is ready for input.
    pub(crate) fn queue_starting_macro_for_session(&mut self, session: &AgentSession) {
        let Some(pending) = self.pending_starting_macro.take() else {
            return;
        };
        let now = Instant::now();
        self.pending_macro_sends.push(PendingMacroSend {
            session_id: session.id.clone(),
            macro_name: pending.macro_name,
            payload: pending.payload,
            submit: pending.submit,
            focus_on_ready: pending.focus_on_ready,
            queued_at: now,
            ready_at: Some(now),
        });
        self.record_macro_delivery(
            &session.id,
            None,
            SessionSurface::Agent,
            MacroDeliveryState::Queued,
        );
    }

    fn mark_pending_macros_ready(&mut self, session_id: &str) {
        let now = Instant::now();
        for pending in &mut self.pending_macro_sends {
            if pending.session_id == session_id && pending.ready_at.is_none() {
                pending.ready_at = Some(now);
            }
        }
    }

    fn pending_macro_outcome(&self, pending: &PendingMacroSend) -> PendingMacroOutcome {
        let Some(provider) = self.providers.get(&pending.session_id) else {
            if pending.ready_at.is_some() {
                return PendingMacroOutcome::Fail(
                    "the agent exited before the macro could be sent".to_string(),
                );
            }
            if pending.queued_at.elapsed() >= MACRO_AGENT_LAUNCH_TIMEOUT {
                return PendingMacroOutcome::Fail("the agent did not start".to_string());
            }
            return PendingMacroOutcome::Keep;
        };
        let Some(ready_at) = pending.ready_at else {
            if pending.queued_at.elapsed() >= MACRO_AGENT_LAUNCH_TIMEOUT {
                return PendingMacroOutcome::Fail("the agent did not start".to_string());
            }
            return PendingMacroOutcome::Keep;
        };
        if provider.is_exited() {
            return PendingMacroOutcome::Fail(
                "the agent exited before the macro could be sent".to_string(),
            );
        }
        if provider.has_settled_output(MACRO_AGENT_OUTPUT_SETTLE) {
            PendingMacroOutcome::Send
        } else if ready_at.elapsed() >= MACRO_AGENT_READY_TIMEOUT {
            PendingMacroOutcome::Fail(
                "the agent did not become ready before the macro timeout".to_string(),
            )
        } else {
            PendingMacroOutcome::Keep
        }
    }

    /// Send macros whose agent launch has finished and whose PTY is ready.
    pub(crate) fn flush_pending_macro_sends(&mut self) {
        let pending = std::mem::take(&mut self.pending_macro_sends);
        let mut keep = Vec::new();
        for item in pending {
            match self.pending_macro_outcome(&item) {
                PendingMacroOutcome::Keep => keep.push(item),
                PendingMacroOutcome::Fail(reason) => {
                    self.fail_pending_macro(&item.session_id, &item.macro_name, &reason);
                }
                PendingMacroOutcome::Send => {
                    let result = match self.providers.get(&item.session_id) {
                        Some(provider) => provider
                            .write_bytes(&item.payload)
                            .map_err(|err| err.to_string()),
                        None => Err("the agent is no longer running".to_string()),
                    };
                    match result {
                        Ok(()) => self.finish_pending_macro_success(item),
                        Err(err) => {
                            self.fail_pending_macro(
                                &item.session_id,
                                &item.macro_name,
                                &format!("could not write to the agent: {err}"),
                            );
                        }
                    }
                }
            }
        }
        self.pending_macro_sends = keep;
    }

    fn finish_pending_macro_success(&mut self, pending: PendingMacroSend) {
        let branch_name = self
            .sessions
            .iter()
            .find(|session| session.id == pending.session_id)
            .map(|session| session.branch_name.clone())
            .unwrap_or_else(|| pending.session_id.clone());
        self.record_macro_delivery(
            &pending.session_id,
            None,
            SessionSurface::Agent,
            MacroDeliveryState::Sent,
        );
        if pending.focus_on_ready {
            self.focus_agent_surface_for_macro();
        }
        let mut message = if pending.submit {
            format!(
                "Sent macro \"{}\" to agent \"{branch_name}\" and pressed Enter.",
                pending.macro_name
            )
        } else {
            format!(
                "Sent macro \"{}\" to agent \"{branch_name}\".",
                pending.macro_name
            )
        };
        message.push_str(&self.macro_view_hint(SessionSurface::Agent));
        self.set_info(message);
    }

    fn fail_pending_macro(&mut self, session_id: &str, macro_name: &str, reason: &str) {
        let branch_name = self
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .map(|session| session.branch_name.clone())
            .unwrap_or_else(|| session_id.to_string());
        self.macro_deliveries.remove(session_id);
        self.set_error(format!(
            "Could not run macro \"{macro_name}\" in agent \"{branch_name}\": {reason}."
        ));
    }

    fn take_pending_macros_for_session(&mut self, session_id: &str) -> Vec<PendingMacroSend> {
        let mut taken = Vec::new();
        self.pending_macro_sends.retain(|pending| {
            if pending.session_id == session_id {
                taken.push(pending.clone());
                false
            } else {
                true
            }
        });
        taken
    }

    pub(crate) fn expire_macro_deliveries(&mut self) {
        self.macro_deliveries.retain(|_, delivery| {
            delivery.state == MacroDeliveryState::Queued
                || delivery.updated_at.elapsed() < MACRO_DELIVERY_BADGE_TTL
        });
    }

    fn spawn_provider_session_id_discovery(
        &mut self,
        session: &AgentSession,
        previous_provider_session_ids: HashSet<String>,
    ) {
        let Some(discovery) = self
            .config
            .providers
            .get(session.provider.as_str())
            .and_then(|provider| provider.session_discovery.clone())
        else {
            return;
        };
        let session_id = session.id.clone();
        let provider = session.provider.clone();
        let worktree_path = session.worktree_path.clone();
        let tx = self.worker_tx.clone();
        let app_lifetime = Arc::downgrade(&self.provider_session_discovery_lifetime);
        self.cancel_provider_session_id_discovery(&session_id);
        let cancellation = Arc::new(AtomicBool::new(false));
        self.provider_session_discovery_cancellations
            .insert(session_id.clone(), Arc::clone(&cancellation));
        thread::spawn(move || {
            let provider_session_id = wait_for_provider_session_id(
                || {
                    crate::session_discovery::latest_session_id_for_worktree(
                        &discovery,
                        Path::new(&worktree_path),
                        &previous_provider_session_ids,
                    )
                },
                &cancellation,
                &app_lifetime,
                Duration::from_millis(500),
            );
            if let Some(provider_session_id) = provider_session_id {
                let _ = tx.send(WorkerEvent::ProviderSessionIdDiscovered {
                    session_id,
                    provider,
                    provider_session_id,
                    cancellation,
                });
            }
        });
    }

    pub(crate) fn cancel_provider_session_id_discovery(&mut self, session_id: &str) {
        if let Some(cancellation) = self
            .provider_session_discovery_cancellations
            .remove(session_id)
        {
            cancellation.store(true, Ordering::Relaxed);
        }
    }

    fn record_provider_session_id(
        &mut self,
        session_id: &str,
        provider: &ProviderKind,
        provider_session_id: String,
        cancellation: Arc<AtomicBool>,
    ) {
        let is_current_discovery = self
            .provider_session_discovery_cancellations
            .get(session_id)
            .is_some_and(|current| {
                Arc::ptr_eq(current, &cancellation) && !cancellation.load(Ordering::Relaxed)
            });
        if !is_current_discovery {
            return;
        }
        self.provider_session_discovery_cancellations
            .remove(session_id);
        let Some(session) = self
            .sessions
            .iter_mut()
            .find(|candidate| candidate.id == session_id)
        else {
            return;
        };
        if !session.set_provider_session_id(provider, provider_session_id.clone()) {
            return;
        }
        session.updated_at = Utc::now();
        let _ = self.session_store.upsert_session(session);
        logger::info(&format!(
            "recorded {} session id for yvo session {}: {}",
            provider.as_str(),
            session_id,
            provider_session_id
        ));
    }

    fn handle_agent_launch_failed(&mut self, data: AgentLaunchFailedData) {
        let AgentLaunchFailedData { request, message } = data;
        let session = request.session;
        self.agent_launches_in_flight.remove(&session.id);

        let pending = self.take_pending_macros_for_session(&session.id);
        let pending_starting_macro =
            if session.is_starting() && matches!(request.kind, AgentLaunchKind::Create { .. }) {
                self.pending_starting_macro.take()
            } else {
                None
            };
        if let Some(first) = pending.first() {
            self.macro_deliveries.remove(&session.id);
            let extra = if pending.len() > 1 {
                format!(" ({} queued macros were dropped.)", pending.len())
            } else {
                String::new()
            };
            self.set_error(format!(
                "Could not run macro \"{}\" in agent \"{}\": agent launch failed: {message}.{extra}",
                first.macro_name, session.branch_name
            ));
            if matches!(request.kind, AgentLaunchKind::Create { .. }) {
                self.create_agent_in_flight = false;
            }
            if let AgentLaunchKind::Create {
                request_id: Some(request_id),
                ..
            } = &request.kind
            {
                let request_id = request_id.clone();
                self.fail_split_out(
                    &request_id,
                    "launch_failed",
                    format!(
                        "Could not launch the related agent \"{}\": {message}",
                        session.branch_name
                    ),
                );
            }
            if matches!(request.kind, AgentLaunchKind::ResumeFallback { .. }) {
                logger::error(&format!(
                    "fallback PTY spawn failed for {}: {}",
                    session.id, message
                ));
                self.mark_session_status(&session.id, SessionStatus::Detached);
            }
            self.pump_delegation_queue();
            return;
        }

        match request.kind {
            AgentLaunchKind::Create { request_id, .. } => {
                self.create_agent_in_flight = false;
                if let Some(request_id) = request_id {
                    self.fail_split_out(
                        &request_id,
                        "launch_failed",
                        format!(
                            "Could not launch the related agent \"{}\": {message}",
                            session.branch_name
                        ),
                    );
                } else if let Some(pending) = pending_starting_macro {
                    self.set_error(format!(
                        "Could not run macro \"{}\": failed to launch Starting Point agent \"{}\": {message}",
                        pending.macro_name, session.branch_name
                    ));
                    self.pump_delegation_queue();
                } else {
                    self.set_error(message);
                    self.pump_delegation_queue();
                }
            }
            AgentLaunchKind::Reconnect { .. } => {
                self.set_error(format!(
                    "Reconnect failed for agent \"{}\": {}",
                    session.branch_name, message
                ));
            }
            AgentLaunchKind::ForceReconnect { .. } => {
                self.set_error(format!(
                    "Fresh restart failed for agent \"{}\": {}",
                    session.branch_name, message
                ));
            }
            AgentLaunchKind::ResumeFallback { .. } => {
                logger::error(&format!(
                    "fallback PTY spawn failed for {}: {}",
                    session.id, message
                ));
                self.mark_session_status(&session.id, SessionStatus::Detached);
            }
            AgentLaunchKind::StartupAutoReopen => {
                logger::error(&format!(
                    "startup auto-reopen failed for agent \"{}\": {}",
                    session.branch_name, message
                ));
                self.set_warning(format!(
                    "Couldn't auto-reopen agent \"{}\": {}",
                    session.branch_name, message
                ));
            }
        }
    }

    pub(crate) fn spawn_browser_entries(&self, dir: &Path) {
        let tx = self.worker_tx.clone();
        let dir = dir.to_path_buf();
        thread::spawn(move || {
            let entries = browser_entries(&dir);
            logger::debug(&format!(
                "browser loaded {} with {} entries",
                dir.display(),
                entries.len()
            ));
            let _ = tx.send(WorkerEvent::BrowserEntriesReady {
                dir: dir.clone(),
                entries,
            });
        });
    }

    pub(crate) fn spawn_project_worktrees_worker(&self, project: Project) {
        let tx = self.worker_tx.clone();
        let paths = self.paths.clone();
        let sessions = self.sessions.clone();
        thread::spawn(move || {
            let result = git::list_worktrees(Path::new(&project.path))
                .map(|worktrees| classify_project_worktrees(&project, &paths, &sessions, worktrees))
                .map_err(|err| format!("{err:#}"));
            let _ = tx.send(WorkerEvent::ProjectWorktreesReady {
                project_id: project.id,
                result,
            });
        });
    }

    pub(crate) fn spawn_load_deleted_agents(&self, retention_days: u16) {
        let tx = self.worker_tx.clone();
        let db_path = self.paths.sessions_db_path.clone();
        let paths = self.paths.clone();
        thread::spawn(move || {
            let result = (|| {
                let mut store = SessionStore::open(&db_path)?;
                let cutoff = Utc::now() - chrono::Duration::days(i64::from(retention_days));
                for entry in store.purge_deleted_sessions_older_than(cutoff)? {
                    crate::startup::delete_agent_logs(
                        &paths,
                        &entry.session.project_id,
                        &entry.session.id,
                    )?;
                }
                store.load_deleted_sessions()
            })()
            .map_err(|error: anyhow::Error| format!("{error:#}"));
            let _ = tx.send(WorkerEvent::DeletedAgentsReady(result));
        });
    }

    pub(crate) fn spawn_restore_deleted_agent(&self, session_id: String) {
        let tx = self.worker_tx.clone();
        let db_path = self.paths.sessions_db_path.clone();
        let project_ids = self
            .projects
            .iter()
            .map(|project| project.id.clone())
            .collect::<HashSet<_>>();
        let worktree_paths = self
            .sessions
            .iter()
            .map(|session| session.worktree_path.clone())
            .collect::<HashSet<_>>();
        thread::spawn(move || {
            let result = (|| -> Result<AgentSession, String> {
                let mut store =
                    SessionStore::open(&db_path).map_err(|error| format!("{error:#}"))?;
                let entry = store
                    .load_deleted_sessions()
                    .map_err(|error| format!("{error:#}"))?
                    .into_iter()
                    .find(|entry| entry.session.id == session_id)
                    .ok_or_else(|| "The deleted agent is no longer available.".to_string())?;
                if !project_ids.contains(&entry.session.project_id) {
                    return Err("Its project is no longer registered.".to_string());
                }
                if !Path::new(&entry.session.worktree_path).is_dir() {
                    return Err(if entry.session.is_starting() {
                        "Its starting folder no longer exists (the cleanup workflow may have removed it).".to_string()
                    } else {
                        "Its worktree no longer exists.".to_string()
                    });
                }
                if worktree_paths.contains(&entry.session.worktree_path) {
                    return Err("Another agent already uses its worktree.".to_string());
                }
                store
                    .restore_deleted_session(&session_id)
                    .map_err(|error| format!("{error:#}"))?
                    .ok_or_else(|| "The deleted agent is no longer available.".to_string())
            })();
            let _ = tx.send(WorkerEvent::DeletedAgentRestored { session_id, result });
        });
    }

    pub(crate) fn spawn_branch_sync_worker(&self) {
        let interval_secs = self.config.ui.branch_sync_interval;
        if interval_secs == 0 {
            return; // disabled by config
        }
        let tx = self.worker_tx.clone();
        let sessions = Arc::clone(&self.branch_sync_sessions);
        thread::spawn(move || {
            let interval = Duration::from_secs(u64::from(interval_secs));
            loop {
                thread::sleep(interval);
                let snapshot = match sessions.lock() {
                    Ok(guard) => guard.clone(),
                    Err(_) => continue,
                };
                let mut updates = Vec::new();
                let mut base_statuses = Vec::with_capacity(snapshot.len());
                for entry in &snapshot {
                    let worktree = Path::new(&entry.worktree_path);
                    if let Ok(actual) = git::current_branch(worktree)
                        && actual != entry.branch_name
                    {
                        updates.push((entry.session_id.clone(), actual));
                    }
                    let change_base = resolve_change_base_for_watched(
                        worktree,
                        &entry.base_ref,
                        &entry.fetch_branch,
                    )
                    .ok();
                    base_statuses.push((entry.session_id.clone(), change_base));
                }
                if !updates.is_empty() && tx.send(WorkerEvent::BranchSyncReady(updates)).is_err() {
                    break; // receiver dropped, app is shutting down
                }
                if tx
                    .send(WorkerEvent::BranchBaseStatusesReady(base_statuses))
                    .is_err()
                {
                    break;
                }
            }
        });
    }

    pub(crate) fn spawn_project_branch_status_checks(&self) {
        for project in self
            .projects
            .iter()
            .filter(|project| !project.path_missing && !project.is_starting())
        {
            let project = project.clone();
            let worker_tx = self.worker_tx.clone();
            thread::spawn(move || {
                run_project_branch_status_job(project, worker_tx);
            });
        }
    }

    // -- Git refs watcher for push detection --

    pub(crate) fn spawn_refs_watcher(&mut self) {
        use notify::{Config as NotifyConfig, RecommendedWatcher, RecursiveMode, Watcher};

        let tx = self.worker_tx.clone();
        // Build a reverse map of watched paths for event routing. Linked
        // worktrees share the main checkout's refs directory, so one path can
        // route to multiple sessions.
        let path_to_sessions: Arc<Mutex<HashMap<PathBuf, Vec<String>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let path_map = Arc::clone(&path_to_sessions);
        let debounce_map: Arc<Mutex<HashMap<String, Instant>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let debounce = Arc::clone(&debounce_map);

        let watcher_result = RecommendedWatcher::new(
            move |res: Result<notify::Event, notify::Error>| {
                let Ok(event) = res else { return };
                // We only care about data modifications (ref file updates).
                if !event.kind.is_modify() && !event.kind.is_create() {
                    return;
                }
                let map = match path_map.lock() {
                    Ok(g) => g,
                    Err(_) => return,
                };
                let mut debounce_guard = match debounce.lock() {
                    Ok(g) => g,
                    Err(_) => return,
                };
                for event_path in &event.paths {
                    // Walk up from the event path to find a watched parent dir.
                    for (watched, session_ids) in map.iter() {
                        if !event_path.starts_with(watched) {
                            continue;
                        }
                        let now = Instant::now();
                        for session_id in session_ids {
                            // Debounce: skip if we already sent an event for
                            // this session within the last 5s.
                            if let Some(last) = debounce_guard.get(session_id)
                                && now.duration_since(*last) < Duration::from_secs(5)
                            {
                                continue;
                            }
                            debounce_guard.insert(session_id.clone(), now);
                            logger::debug(&format!(
                                "[gh-integration] refs watcher: detected change at {}, checking session {}",
                                event_path.display(),
                                session_id,
                            ));
                            let _ = tx.send(WorkerEvent::RefsChanged(session_id.clone()));
                        }
                    }
                }
            },
            NotifyConfig::default(),
        );

        match watcher_result {
            Ok(watcher) => {
                self.refs_watcher = Some(Arc::new(Mutex::new(watcher)));
                self.refs_watch_paths.clear();

                // Linked worktrees store refs in the main checkout's git dir,
                // so prefer the project's `.git/refs/heads` and fall back to
                // the worktree path for standalone/test checkouts.
                let mut paths: HashMap<PathBuf, Vec<String>> = HashMap::new();
                for session in &self.sessions {
                    let from_project = self
                        .projects
                        .iter()
                        .find(|project| project.id == session.project_id)
                        .map(|project| {
                            PathBuf::from(&project.path)
                                .join(".git")
                                .join("refs")
                                .join("heads")
                        })
                        .filter(|path| path.is_dir());
                    let from_worktree = || {
                        let path = PathBuf::from(&session.worktree_path)
                            .join(".git")
                            .join("refs")
                            .join("heads");
                        path.is_dir().then_some(path)
                    };
                    let Some(refs_dir) = from_project.or_else(from_worktree) else {
                        continue;
                    };
                    paths.entry(refs_dir).or_default().push(session.id.clone());
                }

                if let Some(watcher_arc) = self.refs_watcher.clone()
                    && let Ok(mut watcher) = watcher_arc.lock()
                {
                    for (refs_dir, session_ids) in &paths {
                        match watcher.watch(refs_dir, RecursiveMode::Recursive) {
                            Ok(()) => {
                                logger::debug(&format!(
                                    "[gh-integration] refs watcher: watching {} for {} session(s)",
                                    refs_dir.display(),
                                    session_ids.len(),
                                ));
                            }
                            Err(e) => {
                                logger::debug(&format!(
                                    "[gh-integration] refs watcher: failed to watch {}: {}",
                                    refs_dir.display(),
                                    e,
                                ));
                            }
                        }
                    }
                }
                let watched_sessions = paths.values().map(Vec::len).sum::<usize>();
                self.refs_watch_paths = paths.clone();
                // Populate the closure's path map so events can route to sessions.
                if let Ok(mut map) = path_to_sessions.lock() {
                    *map = paths;
                }
                logger::info(&format!(
                    "[gh-integration] refs watcher: initialized, watching {} session(s) across {} refs dir(s)",
                    watched_sessions,
                    self.refs_watch_paths.len(),
                ));
            }
            Err(e) => {
                logger::warn(&format!(
                    "[gh-integration] refs watcher: failed to create watcher (falling back to poll-only): {}",
                    e,
                ));
            }
        }
    }

    // -- GitHub PR integration workers --

    pub(crate) fn spawn_gh_status_check(&self) {
        if !self.github_integration_enabled {
            return;
        }
        let tx = self.worker_tx.clone();
        thread::spawn(move || {
            use crate::model::GhStatus;
            // Step 1: Is `gh` on PATH?
            let on_path = std::process::Command::new("which")
                .arg("gh")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !on_path {
                logger::info("[gh-integration] gh CLI not found on PATH");
                let _ = tx.send(WorkerEvent::GhStatusChecked(GhStatus::NotInstalled));
                return;
            }
            // Step 2: Is `gh` authenticated?
            let authed = std::process::Command::new("gh")
                .args(["auth", "status"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !authed {
                logger::info("[gh-integration] gh CLI found but not authenticated");
                let _ = tx.send(WorkerEvent::GhStatusChecked(GhStatus::NotAuthenticated));
                return;
            }
            logger::info("[gh-integration] gh CLI available and authenticated");
            let _ = tx.send(WorkerEvent::GhStatusChecked(GhStatus::Available));
        });
    }

    pub(crate) fn update_pr_sync_sessions(&self) {
        let entries = self
            .sessions
            .iter()
            .filter(|session| !session.is_starting())
            .map(|s| PrSyncEntry {
                session_id: s.id.clone(),
                branch_name: s.branch_name.clone(),
                worktree_path: s.worktree_path.clone(),
                known_pr: self.current_pr_for_session(&s.id, &s.branch_name),
                agent_exited: !self.providers.contains_key(&s.id),
            })
            .collect::<Vec<_>>();

        if let Ok(mut guard) = self.pr_sync_sessions.lock() {
            *guard = entries;
        }
    }

    /// Start the long-lived poller if it is not already running. Safe to call
    /// repeatedly from startup, the runtime toggle, and config reload.
    pub(crate) fn ensure_pr_polling(&self) {
        self.pr_poll_interval_secs.store(
            u64::from(self.config.ui.github_poll_interval_seconds.max(15)),
            Ordering::Relaxed,
        );
        if self
            .pr_poller_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            self.pr_sync_enabled.store(true, Ordering::Relaxed);
            return;
        }
        let tx = self.worker_tx.clone();
        let sessions = Arc::clone(&self.pr_sync_sessions);
        let enabled = Arc::clone(&self.pr_sync_enabled);
        let running = Arc::clone(&self.pr_poller_running);
        let interval = Arc::clone(&self.pr_poll_interval_secs);
        enabled.store(true, Ordering::Relaxed);
        thread::spawn(move || {
            loop {
                let secs = interval.load(Ordering::Relaxed).max(15);
                thread::sleep(Duration::from_secs(secs));
                if !enabled.load(Ordering::Relaxed) {
                    break;
                }
                let results = run_pr_sync(&sessions);
                if !results.is_empty() && tx.send(WorkerEvent::PrStatusReady(results)).is_err() {
                    break;
                }
            }
            running.store(false, Ordering::SeqCst);
        });
    }

    pub(crate) fn spawn_initial_pr_refresh(&self) {
        let tx = self.worker_tx.clone();
        let sessions = Arc::clone(&self.pr_sync_sessions);
        thread::spawn(move || {
            let results = run_pr_sync(&sessions);
            if !results.is_empty() {
                let _ = tx.send(WorkerEvent::PrStatusReady(results));
            }
        });
    }

    /// Trigger a one-shot PR check for a single session, unless it was checked
    /// recently (within 10 seconds).
    pub(crate) fn spawn_pr_check_for_session(&mut self, session_id: &str) {
        if !self.github_integration_enabled
            || !matches!(self.gh_status, crate::model::GhStatus::Available)
        {
            return;
        }
        // Rate-limit: skip if checked within the last 10 seconds.
        if let Some(last) = self.pr_last_checked.get(session_id)
            && last.elapsed() < Duration::from_secs(10)
        {
            return;
        }
        let Some(session) = self.sessions.iter().find(|s| s.id == session_id) else {
            return;
        };
        let entry = PrSyncEntry {
            session_id: session.id.clone(),
            branch_name: session.branch_name.clone(),
            worktree_path: session.worktree_path.clone(),
            known_pr: self.current_pr_for_session(&session.id, &session.branch_name),
            agent_exited: !self.providers.contains_key(session_id),
        };
        let tx = self.worker_tx.clone();
        thread::spawn(move || {
            let result = check_pr_for_entry(&entry);
            let _ = tx.send(WorkerEvent::PrStatusReady(vec![(entry.session_id, result)]));
        });
    }

    pub(crate) fn spawn_changed_files_poller(&self) {
        let tx = self.worker_tx.clone();
        let watched = Arc::clone(&self.watched_worktree);
        let has_agent = Arc::clone(&self.has_active_processes);
        thread::spawn(move || {
            loop {
                let interval = if has_agent.load(Ordering::Relaxed) {
                    Duration::from_secs(2)
                } else {
                    Duration::from_secs(10)
                };
                thread::sleep(interval);
                let watched_worktree = watched.lock().ok().and_then(|guard| guard.clone());
                if let Some(watched_worktree) = watched_worktree {
                    match branch_changes_for_watched(
                        &watched_worktree.path,
                        &watched_worktree.base_ref,
                        &watched_worktree.fetch_branch,
                    ) {
                        Ok((change_base, staged, unstaged)) => {
                            if tx
                                .send(WorkerEvent::ChangedFilesReady {
                                    watched: watched_worktree,
                                    quiet: true,
                                    staged,
                                    unstaged,
                                    change_base,
                                })
                                .is_err()
                            {
                                break; // receiver dropped, app is shutting down
                            }
                        }
                        Err(err) => {
                            if tx
                                .send(WorkerEvent::ChangedFilesFailed {
                                    watched: watched_worktree,
                                    quiet: true,
                                    message: format!(
                                        "Failed to refresh changes against base: {err}"
                                    ),
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                }
            }
        });
    }

    pub(crate) fn spawn_base_branch_fetch_poller(&self) {
        let interval_secs = self.config.ui.base_branch_fetch_interval;
        if interval_secs == 0 {
            return;
        }
        let tx = self.worker_tx.clone();
        let watched = Arc::clone(&self.watched_worktree);
        thread::spawn(move || {
            let interval = Duration::from_secs(u64::from(interval_secs));
            loop {
                thread::sleep(interval);
                let watched_worktree = watched.lock().ok().and_then(|guard| guard.clone());
                let Some(watched_worktree) = watched_worktree else {
                    continue;
                };
                if watched_worktree.fetch_branch.trim().is_empty() {
                    continue;
                }
                if let Err(err) =
                    git::fetch_origin_branch(&watched_worktree.path, &watched_worktree.fetch_branch)
                {
                    logger::warn(&format!(
                        "base branch fetch failed for {} from origin/{}: {err:#}",
                        watched_worktree.path.display(),
                        watched_worktree.fetch_branch
                    ));
                    continue;
                }
                match branch_changes_for_watched(
                    &watched_worktree.path,
                    &watched_worktree.base_ref,
                    &watched_worktree.fetch_branch,
                ) {
                    Ok((change_base, staged, unstaged)) => {
                        if tx
                            .send(WorkerEvent::ChangedFilesReady {
                                watched: watched_worktree,
                                quiet: true,
                                staged,
                                unstaged,
                                change_base,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(err) => {
                        if tx
                            .send(WorkerEvent::ChangedFilesFailed {
                                watched: watched_worktree,
                                quiet: true,
                                message: format!(
                                    "Failed to refresh changes after fetching base branch: {err}"
                                ),
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            }
        });
    }

    pub(crate) fn spawn_config_reload_worker(&self) {
        let tx = self.worker_tx.clone();
        let paths = self.paths.clone();
        thread::spawn(move || {
            let result = crate::config::ensure_config(&paths)
                .map_err(|err| format!("{err:#}"))
                .and_then(|mut config| {
                    crate::config::log_initial_prompt_args_warnings(&config);
                    match crate::config::validate_keys(&config.keys) {
                        Ok(()) => {
                            let bindings = RuntimeBindings::from_keys_config(&config.keys);
                            let store = SessionStore::open(&paths.sessions_db_path)
                                .map_err(|err| format!("{err:#}"))?;
                            sync_config_projects_with_store(&mut config, &paths, &bindings, &store)
                                .map_err(|err| format!("{err:#}"))?;
                            let projects = load_projects(
                                &store.load_projects().map_err(|err| format!("{err:#}"))?,
                                &config,
                            );
                            persist_runtime_projects_to_config_and_store(
                                &projects,
                                &mut config,
                                &paths,
                                &bindings,
                                &store,
                            )
                            .map_err(|err| format!("{err:#}"))?;
                            Ok(config)
                        }
                        Err(message) => Err(message),
                    }
                });
            let _ = tx.send(WorkerEvent::ConfigReloadReady(Box::new(result)));
        });
    }

    pub(crate) fn spawn_config_recover_worker(&self) {
        let tx = self.worker_tx.clone();
        let config_path = self.paths.config_path.clone();
        let config = self.config.clone();
        thread::spawn(move || {
            let bindings = RuntimeBindings::from_keys_config(&config.keys);
            let rendered = crate::config::render_config_with(&config, &bindings);
            let result = std::fs::write(&config_path, rendered)
                .map_err(|err| format!("failed to write {}: {err}", config_path.display()));
            let _ = tx.send(WorkerEvent::ConfigRecoverCompleted(result));
        });
    }

    fn retry_hung_resume_sessions(&mut self) {
        let mut hung = Vec::new();

        for (session_id, started_at) in &self.resume_fallback_candidates {
            let Some(session) = self.sessions.iter().find(|s| s.id == *session_id) else {
                continue;
            };
            let cfg = provider_config(&self.config, &session.provider);
            let Some(timeout_ms) = cfg.resume_wait_timeout_ms.filter(|timeout| *timeout > 0) else {
                continue;
            };
            if started_at.elapsed() < Duration::from_millis(timeout_ms) {
                continue;
            }
            let Some(provider) = self.providers.get(session_id) else {
                continue;
            };
            if provider.has_output() {
                continue;
            }
            hung.push(session_id.clone());
        }

        for session_id in hung {
            self.resume_fallback_candidates.remove(&session_id);
            let Some(session) = self.sessions.iter().find(|s| s.id == session_id).cloned() else {
                continue;
            };
            self.cancel_provider_session_id_discovery(&session_id);
            self.providers.remove(&session_id);
            self.running_provider_pins.remove(&session_id);
            self.last_pty_activity.remove(&session_id);
            logger::info(&format!(
                "resume args produced no visible output for agent \"{}\" within timeout, retrying with regular args",
                session.branch_name
            ));
            let proj_name = self.project_name_for_session(&session);
            let status_message = format!(
                "Resume timed out for agent \"{}\" with no visible output. Started a fresh {} session in project \"{}\".",
                session.branch_name,
                session.provider.as_str(),
                proj_name,
            );
            let request = self.agent_launch_request(
                session,
                false,
                AgentLaunchKind::ResumeFallback { status_message },
            );
            if !self.dispatch_agent_launch(request) {
                self.mark_session_status(&session_id, SessionStatus::Detached);
            }
        }
    }
}

fn agent_exit_status_message(
    exit_success: Option<bool>,
    is_minimal: bool,
    excerpt: &str,
    reconnect_key: &str,
) -> String {
    const MAX_EXIT_OUTPUT_CHARS: usize = 120;

    let outcome = match exit_success {
        Some(false) => "exited with an error",
        Some(true) => "exited",
        None => "exited",
    };
    let output = excerpt
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if output.is_empty() {
        return format!("Agent CLI process has exited. Press \"{reconnect_key}\" to relaunch.");
    }
    if is_minimal {
        let output = truncate_status_output(&output, MAX_EXIT_OUTPUT_CHARS);
        let more = if output.truncated {
            " Full output was written to the logs."
        } else {
            ""
        };
        return format!(
            "Agent CLI process {outcome}. Output: {}.{more} Press \"{reconnect_key}\" to relaunch.",
            output.text
        );
    }

    format!("Agent CLI process has exited. Press \"{reconnect_key}\" to relaunch.")
}

struct TruncatedStatusOutput {
    text: String,
    truncated: bool,
}

fn truncate_status_output(text: &str, max_chars: usize) -> TruncatedStatusOutput {
    let mut chars = text.chars();
    let mut truncated = false;
    let mut output = String::new();
    for _ in 0..max_chars {
        let Some(ch) = chars.next() else {
            return TruncatedStatusOutput {
                text: output,
                truncated,
            };
        };
        output.push(ch);
    }
    if chars.next().is_some() {
        truncated = true;
        output.push('…');
    }
    TruncatedStatusOutput {
        text: output,
        truncated,
    }
}

/// Background job for "Add Project" when the user opted to have yvo switch to
/// the default branch first. Runs `git switch <target_branch>` in the source
/// repo and reports the outcome via
/// `WorkerEvent::NonDefaultBranchCheckoutCompleted` so the main loop can
/// continue the selected action or surface the error.
pub(crate) fn run_add_project_checkout_job(
    action: NonDefaultBranchAction,
    target_branch: String,
    worker_tx: Sender<WorkerEvent>,
) {
    let path = action.repo_path().to_string();
    let result = git::switch_branch(Path::new(&path), &target_branch).map_err(|e| format!("{e:#}"));
    let _ = worker_tx.send(WorkerEvent::NonDefaultBranchCheckoutCompleted {
        action,
        target_branch,
        result,
    });
}

pub(crate) fn run_create_agent_branch_inspection_job(
    project: Project,
    worker_tx: Sender<WorkerEvent>,
) {
    let repo_path = PathBuf::from(&project.path);
    let result = git::current_branch(&repo_path)
        .map_err(|err| {
            format!(
                "Couldn't inspect the current branch for project \"{}\": {err:#}",
                project.name
            )
        })
        .and_then(|current_branch| {
            let leading_branch = project
                .leading_branch
                .clone()
                .unwrap_or_else(|| leading_branch_for_project(&repo_path, &current_branch));
            if !git::local_branch_exists(&repo_path, &leading_branch) {
                return Err(format!(
                    "Cannot create agent for \"{}\": leading branch \"{}\" no longer exists locally. Restore that branch or re-add the project.",
                    project.name, leading_branch
                ));
            }
            Ok(CreateAgentBranchInspection {
                current_branch,
                leading_branch,
            })
        });
    let _ = worker_tx.send(WorkerEvent::CreateAgentBranchInspected { project, result });
}

pub(crate) fn run_project_branch_status_job(project: Project, worker_tx: Sender<WorkerEvent>) {
    let repo_path = PathBuf::from(&project.path);
    let result = git::current_branch(&repo_path)
        .map(|branch| {
            let branch_status = if let Some(leading_branch) = project.leading_branch.as_deref() {
                if branch == leading_branch {
                    ProjectBranchStatus::Leading
                } else {
                    ProjectBranchStatus::NotLeading
                }
            } else {
                let warning_kind = branch_warning_kind(&repo_path, &branch);
                branch_status_from_warning(warning_kind.as_ref())
            };
            (branch, branch_status)
        })
        .map_err(|err| format!("{err:#}"));
    let _ = worker_tx.send(WorkerEvent::ProjectBranchStatusReady {
        project_id: project.id,
        result,
    });
}

pub(crate) fn run_checkout_project_default_branch_inspection_job(
    project: Project,
    worker_tx: Sender<WorkerEvent>,
) {
    let repo_path = PathBuf::from(&project.path);
    let result = git::current_branch(&repo_path)
        .map(|branch| {
            let warning_kind = if let Some(leading_branch) = project.leading_branch.as_deref() {
                if branch == leading_branch {
                    None
                } else {
                    Some(BranchWarningKind::Known {
                        default_branch: leading_branch.to_string(),
                    })
                }
            } else {
                branch_warning_kind(&repo_path, &branch)
            };
            (branch, warning_kind)
        })
        .map_err(|err| format!("{err:#}"));
    let _ = worker_tx.send(WorkerEvent::CheckoutProjectDefaultBranchInspected { project, result });
}

pub(crate) fn run_pull_request_lookup_job(
    project: Project,
    raw_input: String,
    worker_tx: Sender<WorkerEvent>,
) {
    let lookup = match git::remote_github_repo(Path::new(&project.path)) {
        Some(remote) => {
            super::sessions::parse_pull_request_lookup(&raw_input, &remote.host, &remote.owner_repo)
        }
        None => Err(format!(
            "Project \"{}\" does not have a GitHub origin remote.",
            project.name
        )),
    };
    let lookup = match lookup {
        Ok(lookup) => lookup,
        Err(message) => {
            let _ = worker_tx.send(WorkerEvent::PullRequestResolved {
                result: Err(message),
            });
            return;
        }
    };

    let repo = gh_repo_arg(&lookup.host, &lookup.owner_repo);
    let output = std::process::Command::new("gh")
        .args([
            "pr",
            "view",
            &lookup.number.to_string(),
            "--repo",
            &repo,
            "--json",
            "number,title,state,headRefName,baseRefName",
        ])
        .output();
    let result = match output {
        Ok(output) if output.status.success() => parse_resolved_pull_request_json(
            &String::from_utf8_lossy(&output.stdout),
            project,
            &lookup.host,
            &lookup.owner_repo,
        ),
        Ok(output) => Err(format!(
            "Failed to resolve PR #{} from {}: {}",
            lookup.number,
            lookup.owner_repo,
            String::from_utf8_lossy(&output.stderr).trim()
        )),
        Err(err) => Err(format!("Failed to run gh pr view: {err}")),
    };
    let _ = worker_tx.send(WorkerEvent::PullRequestResolved { result });
}

fn resolve_pr_for_project(
    project: &Project,
    raw_input: &str,
) -> Result<crate::model::PrInfo, String> {
    let remote = git::remote_github_repo(Path::new(&project.path)).ok_or_else(|| {
        format!(
            "Project \"{}\" does not have a GitHub origin remote.",
            project.name
        )
    })?;
    let lookup =
        super::sessions::parse_pull_request_lookup(raw_input, &remote.host, &remote.owner_repo)?;
    let repo = gh_repo_arg(&lookup.host, &lookup.owner_repo);
    let output = std::process::Command::new("gh")
        .args([
            "pr",
            "view",
            &lookup.number.to_string(),
            "--repo",
            &repo,
            "--json",
            PR_JSON_FIELDS,
        ])
        .output()
        .map_err(|err| format!("Failed to run gh pr view: {err}"))?;
    if !output.status.success() {
        return Err(format!(
            "Failed to resolve PR #{} from {}: {}",
            lookup.number,
            lookup.owner_repo,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    parse_pr_json_object(text.trim(), &lookup.host, &lookup.owner_repo)
        .ok_or_else(|| "gh returned an unparsable pull request.".to_string())
}

pub(crate) fn run_pr_stack_parent_lookup_job(
    project: Project,
    child: crate::model::PrKey,
    raw_input: String,
    worker_tx: Sender<WorkerEvent>,
) {
    let result = resolve_pr_for_project(&project, &raw_input);
    let _ = worker_tx.send(WorkerEvent::PrStackParentResolved { child, result });
}

pub(crate) fn run_pr_link_job(
    request_id: String,
    session_id: String,
    project: Project,
    raw_input: String,
    worker_tx: Sender<WorkerEvent>,
) {
    let result = resolve_pr_for_project(&project, &raw_input);
    let _ = worker_tx.send(WorkerEvent::PrLinkResolved {
        request_id,
        session_id,
        result,
    });
}

type CreateAgentWorktreeResult = (String, String, String, PathBuf, bool, Option<String>, bool);

/// Create a unique starting folder directory for `requested`. Existing
/// folders are preserved and skipped, so converting or deleting an agent never
/// makes a future agent silently reuse old files.
fn create_starting_workspace(paths: &YvoPaths, requested: &str) -> Result<(String, PathBuf)> {
    let root = paths.starting_root();
    fs::create_dir_all(&root)
        .map_err(|err| anyhow::anyhow!("failed to create {}: {err}", root.display()))?;
    let base = starting_workspace_dir_name(requested);
    for attempt in 1..=999u16 {
        let name = if attempt == 1 {
            base.clone()
        } else {
            format!("{base}-{attempt}")
        };
        let path = root.join(&name);
        match fs::create_dir(&path) {
            Ok(()) => return Ok((name, path)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(anyhow::anyhow!(
                    "failed to create starting folder {}: {err}",
                    path.display()
                ));
            }
        }
    }
    Err(anyhow::anyhow!(
        "could not find an available starting folder name for \"{requested}\""
    ))
}

fn existing_worktree_request_for_branch(
    project: &Project,
    paths: &YvoPaths,
    sessions: &[AgentSession],
    branch_name: &str,
) -> Option<CreateAgentRequest> {
    let worktrees = git::list_worktrees(Path::new(&project.path)).ok()?;
    let entry = classify_project_worktrees(project, paths, sessions, worktrees)
        .into_iter()
        .find(|entry| entry.branch_name == branch_name && entry.is_selectable)?;
    if entry.is_external {
        Some(CreateAgentRequest::ForkExternalWorktree {
            project: project.clone(),
            source_worktree_path: entry.path.clone(),
            source_label: entry.display_name(),
            source_branch: entry.branch_name.clone(),
            custom_name: Some(branch_name.to_string()),
        })
    } else {
        let managed_root = paths.worktrees_root.join(&project.name);
        let default_name = entry
            .path
            .strip_prefix(&managed_root)
            .ok()
            .map(|relative| relative.to_string_lossy().to_string())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| entry.display_name());
        Some(CreateAgentRequest::ExistingManagedWorktree {
            project: project.clone(),
            worktree_path: entry.path.clone(),
            branch_name: entry.branch_name,
            custom_name: Some(default_name),
        })
    }
}

fn create_agent_worktree_from_existing_request(
    request: CreateAgentRequest,
    paths: &YvoPaths,
    worker_tx: &Sender<WorkerEvent>,
) -> Option<CreateAgentWorktreeResult> {
    match request {
        CreateAgentRequest::ExistingManagedWorktree {
            project,
            worktree_path,
            branch_name,
            custom_name,
        } => {
            let agent_name = custom_name.clone().unwrap_or_else(|| branch_name.clone());
            let _ = worker_tx.send(WorkerEvent::CreateAgentProgress(format!(
                "Launching {} in existing worktree \"{}\"...",
                project.default_provider.as_str(),
                worktree_path.display(),
            )));
            let status_message = format!(
                "Imported {} agent \"{}\" from existing managed worktree for project \"{}\".",
                project.default_provider.as_str(),
                agent_name,
                project.name
            );
            Some((
                branch_name.clone(),
                status_message,
                branch_name,
                worktree_path,
                false,
                custom_name,
                true,
            ))
        }
        CreateAgentRequest::ForkExternalWorktree {
            project,
            source_worktree_path,
            source_label,
            source_branch,
            custom_name,
        } => {
            let _ = worker_tx.send(WorkerEvent::CreateAgentProgress(format!(
                "Creating a managed worktree from external worktree \"{source_label}\"...",
            )));
            let source_head = match git::head_commit(&source_worktree_path) {
                Ok(head) => head,
                Err(err) => {
                    logger::error(&format!(
                        "failed to resolve HEAD for {}: {err}",
                        source_worktree_path.display()
                    ));
                    let _ = worker_tx.send(WorkerEvent::CreateAgentFailed(format!(
                        "Failed to inspect external worktree \"{source_label}\": {err}",
                    )));
                    return None;
                }
            };
            let repo_path = PathBuf::from(&project.path);
            let (branch_name, worktree_path) = match git::create_worktree_from_start_point(
                &repo_path,
                &paths.worktrees_root,
                &project.name,
                Some(&source_head),
                custom_name.as_deref(),
            ) {
                Ok(result) => result,
                Err(err) => {
                    logger::error(&format!(
                        "external worktree fork creation failed for {}: {err}",
                        project.path
                    ));
                    let _ = worker_tx.send(WorkerEvent::CreateAgentFailed(format!(
                        "Failed to create a managed worktree from external worktree \"{source_label}\": {err}",
                    )));
                    return None;
                }
            };
            let _ = worker_tx.send(WorkerEvent::CreateAgentProgress(format!(
                "Copying dirty and untracked files from external worktree \"{source_label}\"...",
            )));
            if let Err(err) = git::mirror_worktree_contents(&source_worktree_path, &worktree_path) {
                logger::error(&format!(
                    "failed to mirror external worktree {} into {}: {err}",
                    source_worktree_path.display(),
                    worktree_path.display()
                ));
                let _ = git::remove_worktree(&repo_path, &worktree_path, &branch_name);
                let _ = worker_tx.send(WorkerEvent::CreateAgentFailed(format!(
                    "Failed to copy external worktree contents from \"{source_label}\": {err}",
                )));
                return None;
            }
            let status_message = format!(
                "Created {} agent \"{}\" from external worktree \"{}\" in project \"{}\". Dirty and untracked files were copied into the managed worktree.",
                project.default_provider.as_str(),
                branch_name,
                source_label,
                project.name
            );
            Some((
                source_branch,
                status_message,
                branch_name,
                worktree_path,
                true,
                None,
                false,
            ))
        }
        CreateAgentRequest::NewProject { .. }
        | CreateAgentRequest::Starting { .. }
        | CreateAgentRequest::PullRequest { .. }
        | CreateAgentRequest::ForkSession { .. }
        | CreateAgentRequest::SplitOut { .. } => None,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_create_agent_job(
    request: CreateAgentRequest,
    paths: YvoPaths,
    config: Config,
    sessions: Vec<AgentSession>,
    worker_tx: Sender<WorkerEvent>,
    term_size: (u16, u16),
    role: crate::model::AgentRole,
) {
    // Starting Point is the coordinate-only entry point. Enforce the role here
    // too so no caller can create a starting worker by mistake.
    let role = if matches!(&request, CreateAgentRequest::Starting { .. }) {
        crate::model::AgentRole::Orchestrator
    } else {
        role
    };
    let focus_on_ready = match &request {
        CreateAgentRequest::Starting { focus_on_ready, .. } => *focus_on_ready,
        _ => true,
    };
    let starting_initial_prompt = match &request {
        CreateAgentRequest::Starting { initial_prompt, .. } => initial_prompt.clone(),
        _ => None,
    };
    let source_pr = match &request {
        CreateAgentRequest::PullRequest {
            host,
            owner_repo,
            number,
            title,
            state,
            head_branch,
            base_branch,
            ..
        } => Some(crate::model::PrInfo {
            number: *number,
            state: crate::model::PrState::from_db_str(state).unwrap_or(crate::model::PrState::Open),
            title: title.clone(),
            host: host.clone(),
            owner_repo: owner_repo.clone(),
            url: pull_request_url(host, owner_repo, *number),
            is_draft: false,
            head_ref: head_branch.clone(),
            base_ref: base_branch.clone(),
            head_repo: String::new(),
        }),
        _ => None,
    };
    // A forked worker keeps the source session's launch profile. Orchestrator
    // forks use the configured orchestrator profile instead.
    let fork_source_launch_mode = match &request {
        CreateAgentRequest::ForkSession { source_session, .. }
            if !source_session.role.is_orchestrator() =>
        {
            source_session.launch_mode.clone()
        }
        _ => None,
    };
    let (
        project,
        provider,
        source_branch,
        status_message,
        branch_name,
        worktree_path,
        owns_worktree,
        title,
        launch_with_resume,
        fork_provider_session_id,
    ) = match request {
        CreateAgentRequest::SplitOut { request_id, .. } => {
            send_split_out_failure(
                &worker_tx,
                &request_id,
                "internal_error",
                "Split-out requests must be dispatched through the dedicated split-out worker.",
            );
            return;
        }
        CreateAgentRequest::NewProject {
            project,
            custom_name,
            use_existing_branch,
            pull_before_create,
        } => {
            let repo_path = PathBuf::from(&project.path);

            if pull_before_create {
                let _ = worker_tx.send(WorkerEvent::CreateAgentProgress(format!(
                    "Pulling latest changes for project \"{}\" before creating the agent...",
                    project.name
                )));
                let leading_branch = project
                    .leading_branch
                    .clone()
                    .unwrap_or_else(|| project.current_branch.clone());
                if let Err(err) = git::switch_branch_if_needed(&repo_path, &leading_branch)
                    .and_then(|_| {
                        if git::has_tracked_changes(&repo_path)? {
                            return Err(anyhow::anyhow!("source checkout has uncommitted changes"));
                        }
                        git::pull_branch(&repo_path, &leading_branch)
                    })
                {
                    logger::error(&format!(
                        "pre-create pull failed for {}: {err}",
                        project.path
                    ));
                    let _ = worker_tx.send(WorkerEvent::CreateAgentFailed(format!(
                        "Failed to pull latest changes for project \"{}\" before creating the agent: {err}",
                        project.name
                    )));
                    return;
                }
            }

            // Resolve the branch name early so we can check for an
            // existing branch before calling git worktree add.  When no
            // custom name was provided, a random pet name is generated.
            let resolved_name = custom_name.unwrap_or_else(git::docker_style_name);

            // If the caller already confirmed via the UI dialog,
            // `use_existing_branch` is true.  Otherwise, do a last-mile
            // check — this covers auto-generated pet names that
            // coincidentally match an existing branch.
            let attach_existing =
                use_existing_branch || git::branch_exists(&repo_path, &resolved_name).is_some();
            let leading_branch = project
                .leading_branch
                .clone()
                .unwrap_or_else(|| project.current_branch.clone());
            if !attach_existing && !git::local_branch_exists(&repo_path, &leading_branch) {
                let _ = worker_tx.send(WorkerEvent::CreateAgentFailed(format!(
                    "Cannot create agent for \"{}\": leading branch \"{}\" no longer exists locally. Restore that branch or re-add the project.",
                    project.name, leading_branch
                )));
                return;
            }

            let progress = if attach_existing {
                format!(
                    "Attaching to existing branch \"{}\" for project \"{}\"...",
                    resolved_name, project.name
                )
            } else {
                format!(
                    "Creating a new worktree for project \"{}\"...",
                    project.name
                )
            };
            let _ = worker_tx.send(WorkerEvent::CreateAgentProgress(progress));

            let existing_worktree = attach_existing.then(|| {
                existing_worktree_request_for_branch(&project, &paths, &sessions, &resolved_name)
            });

            let (
                source_branch,
                status_message,
                branch_name,
                worktree_path,
                owns_worktree,
                title,
                launch_with_resume,
            ) = if let Some(Some(existing_request)) = existing_worktree {
                match create_agent_worktree_from_existing_request(
                    existing_request,
                    &paths,
                    &worker_tx,
                ) {
                    Some(result) => result,
                    None => return,
                }
            } else if attach_existing {
                match git::create_worktree_existing_branch(
                    &repo_path,
                    &paths.worktrees_root,
                    &project.name,
                    &resolved_name,
                ) {
                    Ok((branch_name, worktree_path)) => {
                        let status_message = format!(
                            "Attached to existing branch \"{}\" in project \"{}\". The worktree is ready in a fresh session.",
                            branch_name, project.name
                        );
                        (
                            project.current_branch.clone(),
                            status_message,
                            branch_name,
                            worktree_path,
                            true,
                            None,
                            false,
                        )
                    }
                    Err(err) => {
                        logger::error(&format!(
                            "worktree creation (existing branch) failed for {}: {err}",
                            project.path
                        ));
                        let _ = worker_tx.send(WorkerEvent::CreateAgentFailed(format!(
                            "Failed to attach to existing branch for project \"{}\": {err}",
                            project.name
                        )));
                        return;
                    }
                }
            } else {
                match git::create_worktree_from_start_point(
                    &repo_path,
                    &paths.worktrees_root,
                    &project.name,
                    Some(&leading_branch),
                    Some(&resolved_name),
                ) {
                    Ok((branch_name, worktree_path)) => {
                        let status_message = format!(
                            "Created {} agent \"{}\" in project \"{}\". The new worktree is ready in a fresh session.",
                            project.default_provider.as_str(),
                            branch_name,
                            project.name
                        );
                        (
                            leading_branch,
                            status_message,
                            branch_name,
                            worktree_path,
                            true,
                            None,
                            false,
                        )
                    }
                    Err(err) => {
                        logger::error(&format!(
                            "worktree creation failed for {}: {err}",
                            project.path
                        ));
                        let _ = worker_tx.send(WorkerEvent::CreateAgentFailed(format!(
                            "Failed to create a new worktree for project \"{}\": {err}",
                            project.name
                        )));
                        return;
                    }
                }
            };
            (
                project.clone(),
                project.default_provider.clone(),
                source_branch,
                status_message,
                branch_name,
                worktree_path,
                owns_worktree,
                title,
                launch_with_resume,
                None,
            )
        }
        CreateAgentRequest::Starting {
            project,
            custom_name,
            ..
        } => {
            let Some(custom_name) = custom_name else {
                let _ = worker_tx.send(WorkerEvent::CreateAgentFailed(
                    "Creating a starting agent requires choosing a name first.".to_string(),
                ));
                return;
            };
            let provider = project.default_provider.clone();
            let _ = worker_tx.send(WorkerEvent::CreateAgentProgress(format!(
                "Creating starting folder \"{custom_name}\"..."
            )));
            let (workspace_name, worktree_path) =
                match create_starting_workspace(&paths, &custom_name) {
                    Ok(result) => result,
                    Err(err) => {
                        logger::error(&format!(
                            "starting folder creation failed for {custom_name}: {err:#}"
                        ));
                        let _ = worker_tx.send(WorkerEvent::CreateAgentFailed(format!(
                            "Failed to create starting folder \"{custom_name}\": {err:#}"
                        )));
                        return;
                    }
                };
            let status_message = format!(
                "Created {} starting agent \"{}\" at {}. It is not attached to a git repository; promote it to a project when the work finds a home.",
                provider.as_str(),
                custom_name,
                worktree_path.display(),
            );
            (
                project.clone(),
                provider,
                String::new(),
                status_message,
                workspace_name,
                worktree_path,
                false,
                Some(custom_name),
                false,
                None,
            )
        }
        CreateAgentRequest::PullRequest {
            project,
            host,
            owner_repo,
            number,
            title,
            state,
            head_branch,
            base_branch: _,
            custom_name,
            use_existing_branch,
        } => {
            let repo_path = PathBuf::from(&project.path);
            let resolved_name = custom_name.unwrap_or_else(|| head_branch.clone());
            let attach_existing =
                use_existing_branch || git::branch_exists(&repo_path, &resolved_name).is_some();

            if attach_existing {
                let _ = worker_tx.send(WorkerEvent::CreateAgentProgress(format!(
                    "Attaching to existing branch \"{}\" for PR #{} in project \"{}\"...",
                    resolved_name, number, project.name
                )));
            } else {
                let _ = worker_tx.send(WorkerEvent::CreateAgentProgress(format!(
                    "Fetching PR #{} from {} into branch \"{}\"...",
                    number, owner_repo, resolved_name
                )));
                if let Err(err) = git::fetch_pull_request_head(&repo_path, number, &resolved_name) {
                    logger::error(&format!(
                        "PR worktree fetch failed for {} #{}: {err}",
                        owner_repo, number
                    ));
                    let _ = worker_tx.send(WorkerEvent::CreateAgentFailed(format!(
                        "Failed to fetch PR #{} from {}: {err}",
                        number, owner_repo
                    )));
                    return;
                }
            }

            let (branch_name, worktree_path) = match git::create_worktree_existing_branch(
                &repo_path,
                &paths.worktrees_root,
                &project.name,
                &resolved_name,
            ) {
                Ok(result) => result,
                Err(err) => {
                    logger::error(&format!(
                        "PR worktree creation failed for {} #{}: {err}",
                        owner_repo, number
                    ));
                    let _ = worker_tx.send(WorkerEvent::CreateAgentFailed(format!(
                        "Failed to create a worktree for PR #{} in project \"{}\": {err}",
                        number, project.name
                    )));
                    return;
                }
            };
            let status_message = format!(
                "Created {} agent \"{}\" from PR #{} ({}) in project \"{}\".",
                project.default_provider.as_str(),
                branch_name,
                number,
                title,
                project.name
            );
            logger::info(&format!(
                "created PR worktree from {} #{} ({state}) {}",
                owner_repo,
                number,
                pull_request_url(&host, &owner_repo, number)
            ));
            (
                project.clone(),
                project.default_provider.clone(),
                project.current_branch.clone(),
                status_message,
                branch_name,
                worktree_path,
                true,
                None,
                false,
                None,
            )
        }
        CreateAgentRequest::ForkSession {
            project,
            source_session,
            source_label,
            custom_name,
        } => {
            let Some(custom_name) = custom_name else {
                let _ = worker_tx.send(WorkerEvent::CreateAgentFailed(
                    "Forking an agent requires choosing a name first.".to_string(),
                ));
                return;
            };
            let source_worktree = PathBuf::from(&source_session.worktree_path);
            let _ = worker_tx.send(WorkerEvent::CreateAgentProgress(format!(
                "Creating a forked worktree from agent \"{source_label}\"...",
            )));
            let source_head = match git::head_commit(&source_worktree) {
                Ok(head) => head,
                Err(err) => {
                    logger::error(&format!(
                        "failed to resolve HEAD for {}: {err}",
                        source_session.worktree_path
                    ));
                    let _ = worker_tx.send(WorkerEvent::CreateAgentFailed(format!(
                        "Failed to inspect the source worktree for agent \"{source_label}\": {err}",
                    )));
                    return;
                }
            };
            let repo_path = PathBuf::from(&project.path);
            let (branch_name, worktree_path) = match git::create_worktree_from_start_point(
                &repo_path,
                &paths.worktrees_root,
                &project.name,
                Some(&source_head),
                Some(&custom_name),
            ) {
                Ok(result) => result,
                Err(err) => {
                    logger::error(&format!(
                        "fork worktree creation failed for {}: {err}",
                        project.path
                    ));
                    let _ = worker_tx.send(WorkerEvent::CreateAgentFailed(format!(
                        "Failed to create a forked worktree from agent \"{source_label}\": {err}",
                    )));
                    return;
                }
            };
            let _ = worker_tx.send(WorkerEvent::CreateAgentProgress(format!(
                "Copying the current filesystem contents from agent \"{source_label}\" into the new fork...",
            )));
            if let Err(err) = git::mirror_worktree_contents(&source_worktree, &worktree_path) {
                logger::error(&format!(
                    "failed to mirror worktree {} into {}: {err}",
                    source_worktree.display(),
                    worktree_path.display()
                ));
                let _ = git::remove_worktree(&repo_path, &worktree_path, &branch_name);
                let _ = worker_tx.send(WorkerEvent::CreateAgentFailed(format!(
                    "Failed to copy the source worktree contents for agent \"{source_label}\": {err}",
                )));
                return;
            }
            let fork_provider_session_id = source_session
                .provider_session_id(&source_session.provider)
                .map(str::to_string);
            let status_message = format!(
                "Forked {} agent \"{}\" from \"{}\" in project \"{}\". The new worktree starts with copied files.",
                source_session.provider.as_str(),
                branch_name,
                source_label,
                project.name
            );
            (
                project,
                source_session.provider,
                source_session.branch_name,
                status_message,
                branch_name,
                worktree_path,
                true,
                None,
                false,
                fork_provider_session_id,
            )
        }
        CreateAgentRequest::ExistingManagedWorktree {
            project,
            worktree_path,
            branch_name,
            custom_name,
        } => {
            let agent_name = custom_name.clone().unwrap_or_else(|| branch_name.clone());
            let _ = worker_tx.send(WorkerEvent::CreateAgentProgress(format!(
                "Launching {} in existing worktree \"{}\"...",
                project.default_provider.as_str(),
                worktree_path.display(),
            )));
            let status_message = format!(
                "Imported {} agent \"{}\" from existing managed worktree for project \"{}\".",
                project.default_provider.as_str(),
                agent_name,
                project.name
            );
            (
                project.clone(),
                project.default_provider.clone(),
                branch_name.clone(),
                status_message,
                branch_name,
                worktree_path,
                false,
                custom_name,
                true,
                None,
            )
        }
        CreateAgentRequest::ForkExternalWorktree {
            project,
            source_worktree_path,
            source_label,
            source_branch,
            custom_name,
        } => {
            let _ = worker_tx.send(WorkerEvent::CreateAgentProgress(format!(
                "Creating a managed worktree from external worktree \"{source_label}\"...",
            )));
            let source_head = match git::head_commit(&source_worktree_path) {
                Ok(head) => head,
                Err(err) => {
                    logger::error(&format!(
                        "failed to resolve HEAD for {}: {err}",
                        source_worktree_path.display()
                    ));
                    let _ = worker_tx.send(WorkerEvent::CreateAgentFailed(format!(
                        "Failed to inspect external worktree \"{source_label}\": {err}",
                    )));
                    return;
                }
            };
            let repo_path = PathBuf::from(&project.path);
            let (branch_name, worktree_path) = match git::create_worktree_from_start_point(
                &repo_path,
                &paths.worktrees_root,
                &project.name,
                Some(&source_head),
                custom_name.as_deref(),
            ) {
                Ok(result) => result,
                Err(err) => {
                    logger::error(&format!(
                        "external worktree fork creation failed for {}: {err}",
                        project.path
                    ));
                    let _ = worker_tx.send(WorkerEvent::CreateAgentFailed(format!(
                        "Failed to create a managed worktree from external worktree \"{source_label}\": {err}",
                    )));
                    return;
                }
            };
            let _ = worker_tx.send(WorkerEvent::CreateAgentProgress(format!(
                "Copying dirty and untracked files from external worktree \"{source_label}\"...",
            )));
            if let Err(err) = git::mirror_worktree_contents(&source_worktree_path, &worktree_path) {
                logger::error(&format!(
                    "failed to mirror external worktree {} into {}: {err}",
                    source_worktree_path.display(),
                    worktree_path.display()
                ));
                let _ = git::remove_worktree(&repo_path, &worktree_path, &branch_name);
                let _ = worker_tx.send(WorkerEvent::CreateAgentFailed(format!(
                    "Failed to copy external worktree contents from \"{source_label}\": {err}",
                )));
                return;
            }
            let status_message = format!(
                "Created {} agent \"{}\" from external worktree \"{}\" in project \"{}\". Dirty and untracked files were copied into the managed worktree.",
                project.default_provider.as_str(),
                branch_name,
                source_label,
                project.name
            );
            (
                project.clone(),
                project.default_provider.clone(),
                source_branch,
                status_message,
                branch_name,
                worktree_path,
                true,
                None,
                false,
                None,
            )
        }
    };
    let repo_path = PathBuf::from(&project.path);
    if owns_worktree {
        logger::info(&format!(
            "created worktree {} on branch {}",
            worktree_path.display(),
            branch_name
        ));
    } else {
        logger::info(&format!(
            "reusing worktree {} on branch {} for new provider session",
            worktree_path.display(),
            branch_name
        ));
    }
    let provider_cfg = provider_config(&config, &provider);
    let launch_mode = if role.is_orchestrator() {
        resolve_delegation_launch_mode(
            provider.as_str(),
            &provider_cfg,
            None,
            &config.orchestration.orchestrator_mode,
        )
        .ok()
        .flatten()
    } else {
        fork_source_launch_mode.clone()
    };
    let effective_launch_with_resume =
        launch_with_resume && provider_cfg.resume_args_for(None).is_some();
    let fork_provider_session = fork_provider_session_id
        .as_deref()
        .is_some_and(|session_id| provider_cfg.fork_args_for(Some(session_id)).is_some());
    let status_message = if fork_provider_session {
        format!("{status_message} The provider context was forked into an independent session.")
    } else if fork_provider_session_id.is_some() {
        format!(
            "{status_message} The provider does not support context forking, so a fresh session was started."
        )
    } else {
        status_message
    };
    let started_providers = if effective_launch_with_resume {
        vec![provider.as_str().to_string()]
    } else {
        Vec::new()
    };
    let session = AgentSession {
        id: Uuid::new_v4().to_string(),
        project_id: project.id.clone(),
        project_path: Some(project.path.clone()),
        provider,
        source_branch,
        branch_name,
        worktree_path: worktree_path.to_string_lossy().to_string(),
        title,
        role,
        launch_mode: launch_mode.clone(),
        started_providers,
        provider_session_ids: Default::default(),
        desired_running: true,
        auto_reopen_enabled: true,
        status: SessionStatus::Active,
        group_id: None,
        parent_session_id: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
    };
    // A provider must be configured to launch. A worktree pinned to one that
    // isn't (e.g. a retired default like Gemini after its stock block is pruned)
    // is refused rather than spawned as a bare command from PATH.
    if config.providers.get(session.provider.as_str()).is_none() {
        let name = session.provider.as_str();
        let message = format!(
            "Can't create agent \"{}\": provider \"{name}\" isn't configured. Add a \
             [providers.{name}] block to config.toml, or change the project's provider.",
            session.branch_name
        );
        logger::error(&format!(
            "provider not configured for {}: {message}",
            session.id
        ));
        if owns_worktree {
            let _ = git::remove_worktree(
                &repo_path,
                Path::new(&session.worktree_path),
                &session.branch_name,
            );
        } else if project.is_starting() {
            let _ = fs::remove_dir(Path::new(&session.worktree_path));
        }
        let _ = worker_tx.send(WorkerEvent::CreateAgentFailed(message));
        return;
    }
    if let Err(hint) = check_provider_available(&provider_cfg) {
        logger::error(&format!("provider not found for {}: {hint}", session.id));
        if owns_worktree {
            let _ = git::remove_worktree(
                &repo_path,
                Path::new(&session.worktree_path),
                &session.branch_name,
            );
        } else if project.is_starting() {
            let _ = fs::remove_dir(Path::new(&session.worktree_path));
        }
        let _ = worker_tx.send(WorkerEvent::CreateAgentFailed(hint));
        return;
    }
    let env = match crate::config::resolve_agent_env(&config.env, &project.env) {
        Ok(mut env) => {
            env.extend(super::control::agent_control_env(&paths, &session));
            env
        }
        Err(err) => {
            if project.is_starting() {
                let _ = fs::remove_dir(Path::new(&session.worktree_path));
            }
            let _ = worker_tx.send(WorkerEvent::CreateAgentFailed(format!(
                "Invalid environment variables for project \"{}\": {err:#}",
                project.name
            )));
            return;
        }
    };
    let startup_result = project
        .startup_command
        .as_deref()
        .map(str::trim)
        .filter(|command| !command.is_empty())
        .map(|command| {
            let _ = worker_tx.send(WorkerEvent::CreateAgentProgress(format!(
                "Running startup command for agent \"{}\"...",
                session.branch_name
            )));
            crate::startup::run_startup_command(
                &paths,
                crate::startup::StartupCommandRun {
                    project: project.clone(),
                    session: session.clone(),
                    command: command.to_string(),
                    terminal: config.startup_command_terminal.clone(),
                    env: env.clone(),
                },
            )
        });
    if let Some(result) = &startup_result {
        match &result.status {
            Ok(()) => logger::info(&format!(
                "startup command succeeded for {} (log: {})",
                result.session_id,
                result.log_path.display()
            )),
            Err(err) => logger::error(&format!(
                "startup command failed for {}: {err} (log: {})",
                result.session_id,
                result.log_path.display()
            )),
        }
    }
    let launch_message = if fork_provider_session {
        format!(
            "Forking {} context into the new worktree...",
            session.provider.as_str()
        )
    } else if effective_launch_with_resume {
        format!(
            "Continuing {} in the existing worktree...",
            session.provider.as_str()
        )
    } else {
        format!(
            "Launching {} in a fresh session...",
            session.provider.as_str()
        )
    };
    let _ = worker_tx.send(WorkerEvent::CreateAgentProgress(launch_message));
    // crossterm::terminal::size() returns (cols, rows).
    let (cols, rows) = term_size;
    if project.is_starting()
        && let Err(err) =
            super::control::write_starting_orchestrator_instructions(Path::new(&worktree_path))
    {
        let instructions_path =
            Path::new(&worktree_path).join(super::control::STARTING_INSTRUCTIONS_FILE);
        logger::error(&format!(
            "failed to write starting instructions for {}: {err:#}",
            session.id
        ));
        let _ = fs::remove_file(&instructions_path);
        let _ = fs::remove_dir(Path::new(&worktree_path));
        let _ = worker_tx.send(WorkerEvent::CreateAgentFailed(format!(
            "Failed to write starting agent instructions to {}: {err:#}",
            instructions_path.display()
        )));
        return;
    }
    let handoff_prompt = if role.is_orchestrator() && !project.is_starting() {
        Some(super::control::orchestrator_contract_prompt())
    } else if project.is_starting() {
        // A Starting Point macro that asked to submit can be delivered through
        // the provider's native initial-prompt flag. Leave handoff_prompt
        // unset when the provider does not support that path so the pending
        // macro falls back to readiness-gated PTY typing instead of the
        // generic handoff-prompt typer.
        starting_initial_prompt
            .filter(|prompt| provider_cfg.initial_prompt_args_for(prompt).is_some())
    } else {
        None
    };
    let request = AgentLaunchRequest {
        session,
        provider_config: provider_cfg,
        provider_session_id: fork_provider_session_id,
        env,
        resume: effective_launch_with_resume,
        fork_provider_session,
        pty_size: (rows, cols),
        scrollback_lines: config.ui.agent_scrollback_lines,
        source_pr,
        kind: AgentLaunchKind::Create {
            status_message,
            repo_path: repo_path.to_string_lossy().to_string(),
            owns_worktree,
            startup_result,
            request_id: None,
            focus_on_ready,
            handoff_prompt,
            project_added: false,
            delegation_id: None,
        },
    };
    run_agent_launch_job(request, worker_tx);
}

fn unique_starting_branch(
    repo_path: &Path,
    worktrees_root: &Path,
    project_name: &str,
    base: &str,
) -> String {
    let mut name = base.to_string();
    let mut suffix = 2u16;
    loop {
        let worktree_path = worktrees_root.join(project_name).join(&name);
        if !git::local_branch_exists(repo_path, &name) && !worktree_path.exists() {
            return name;
        }
        name = format!("{base}-{suffix}");
        suffix = suffix.saturating_add(1);
    }
}

/// Copy user work out of a starting folder, skipping yvo's generated
/// orchestrator instructions so Starting Point rules never leak into a project
/// or overwrite an existing project's `AGENTS.md`.
fn copy_starting_workspace_contents(source: &Path, destination: &Path) -> Result<()> {
    git::copy_worktree_contents_into_excluding(
        source,
        destination,
        &[super::control::STARTING_INSTRUCTIONS_FILE],
    )
}

fn converted_starting_session(
    mut session: AgentSession,
    project: &Project,
    worktree_path: PathBuf,
    branch_name: String,
    source_branch: String,
) -> AgentSession {
    session.project_id = project.id.clone();
    session.project_path = Some(project.path.clone());
    session.worktree_path = worktree_path.to_string_lossy().to_string();
    session.branch_name = branch_name;
    session.source_branch = source_branch;
    session.status = SessionStatus::Detached;
    session.updated_at = Utc::now();
    session
}

pub(crate) fn run_starting_conversion_job(
    request: StartingConversionRequest,
    paths: YvoPaths,
    config: Config,
    worker_tx: Sender<WorkerEvent>,
) {
    let StartingConversionRequest { session, target } = request;
    if !session.is_starting() {
        let _ = worker_tx.send(WorkerEvent::StartingConversionCompleted {
            result: Box::new(Err(
                "Only starting agents can be promoted or attached.".to_string()
            )),
        });
        return;
    }
    let starting_path = PathBuf::from(&session.worktree_path);
    let starting_label = session
        .title
        .clone()
        .unwrap_or_else(|| session.branch_name.clone());
    let result = match target {
        StartingConversionTarget::NewProject { destination } => {
            let _ = worker_tx.send(WorkerEvent::CreateAgentProgress(format!(
                "Preparing new project at {}...",
                destination.display()
            )));
            let destination_existed = destination.exists();
            let outcome = prepare_new_project_from_starting(
                &paths,
                &starting_path,
                &destination,
                &config,
            )
            .and_then(|project| {
                    let base_name = starting_label.clone();
                    let branch_base = starting_workspace_dir_name(&base_name);
                    let branch_name = unique_starting_branch(
                        &destination,
                        &paths.worktrees_root,
                        &project.name,
                        &branch_base,
                    );
                    let start_point = project
                        .leading_branch
                        .clone()
                        .unwrap_or_else(|| "main".to_string());
                    let (branch_name, worktree_path) = git::create_worktree_from_start_point(
                        &destination,
                        &paths.worktrees_root,
                        &project.name,
                        Some(&start_point),
                        Some(&branch_name),
                    )?;
                    let _ = worker_tx.send(WorkerEvent::CreateAgentProgress(format!(
                        "Copying starting files into worktree \"{}\"...",
                        worktree_path.display()
                    )));
                    if let Err(err) =
                        copy_starting_workspace_contents(&starting_path, &worktree_path)
                    {
                        let _ = git::remove_worktree(&destination, &worktree_path, &branch_name);
                        return Err(err.context(
                            "failed to copy starting files into the new project worktree",
                        ));
                    }
                    let converted = converted_starting_session(
                        session,
                        &project,
                        worktree_path,
                        branch_name.clone(),
                        start_point,
                    );
                    let status_message = format!(
                        "Promoted starting agent \"{}\" into new project \"{}\". Reconnect the agent to continue in its managed worktree. The original starting folder was kept as a backup and can be removed by the regular cleanup workflow.",
                        starting_label, project.name
                    );
                    Ok(StartingConversionOutcome {
                        session: converted,
                        new_project: Some(project),
                        status_message,
                    })
                });
            if outcome.is_err() && !destination_existed {
                let _ = fs::remove_dir_all(&destination);
            }
            outcome
                .map_err(|err| format!("Failed to promote starting agent into a project: {err:#}"))
        }
        StartingConversionTarget::ExistingProject { project } => {
            let _ = worker_tx.send(WorkerEvent::CreateAgentProgress(format!(
                "Copying starting work into project \"{}\"...",
                project.name
            )));
            (|| -> Result<StartingConversionOutcome> {
                let repo_path = PathBuf::from(&project.path);
                if !repo_path.is_dir() {
                    return Err(anyhow::anyhow!(
                        "project path {} no longer exists",
                        project.path
                    ));
                }
                let start_point = project
                    .leading_branch
                    .clone()
                    .filter(|branch| git::local_branch_exists(&repo_path, branch))
                    .unwrap_or_else(|| project.current_branch.clone());
                if start_point.is_empty() {
                    return Err(anyhow::anyhow!(
                        "project \"{}\" does not have a checked-out branch to start from",
                        project.name
                    ));
                }
                let base_name = starting_label.clone();
                let branch_base = starting_workspace_dir_name(&base_name);
                let branch_name = unique_starting_branch(
                    &repo_path,
                    &paths.worktrees_root,
                    &project.name,
                    &branch_base,
                );
                let (branch_name, worktree_path) = git::create_worktree_from_start_point(
                    &repo_path,
                    &paths.worktrees_root,
                    &project.name,
                    Some(&start_point),
                    Some(&branch_name),
                )?;
                let _ = worker_tx.send(WorkerEvent::CreateAgentProgress(format!(
                    "Copying starting files into worktree \"{}\"...",
                    worktree_path.display()
                )));
                if let Err(err) = copy_starting_workspace_contents(&starting_path, &worktree_path) {
                    let _ = git::remove_worktree(&repo_path, &worktree_path, &branch_name);
                    return Err(err.context("failed to copy starting files into the new worktree"));
                }
                let converted = converted_starting_session(
                    session,
                    &project,
                    worktree_path,
                    branch_name.clone(),
                    start_point,
                );
                let status_message = format!(
                    "Attached starting agent \"{}\" to project \"{}\" on branch \"{}\". Reconnect the agent to continue. The original starting folder was kept as a backup and can be removed by the regular cleanup workflow.",
                    starting_label, project.name, branch_name
                );
                Ok(StartingConversionOutcome {
                    session: converted,
                    new_project: None,
                    status_message,
                })
            })()
            .map_err(|err| {
                format!(
                    "Failed to attach starting agent to project \"{}\": {err:#}",
                    project.name
                )
            })
        }
    };
    let _ = worker_tx.send(WorkerEvent::StartingConversionCompleted {
        result: Box::new(result),
    });
}

fn prepare_new_project_from_starting(
    paths: &YvoPaths,
    starting_path: &Path,
    destination: &Path,
    config: &Config,
) -> Result<Project> {
    if !starting_path.is_dir() {
        return Err(anyhow::anyhow!(
            "starting folder {} no longer exists",
            starting_path.display()
        ));
    }
    if starting_path.join(".git").exists() {
        return Err(anyhow::anyhow!(
            "starting folder already contains a git repository. Add it as a project instead of promoting it."
        ));
    }

    let created_destination = !destination.exists();
    if destination.exists() {
        if !destination.is_dir() {
            return Err(anyhow::anyhow!(
                "destination {} is not a directory",
                destination.display()
            ));
        }
        let mut entries = fs::read_dir(destination)
            .with_context(|| format!("failed to inspect {}", destination.display()))?;
        if entries.next().is_some() {
            return Err(anyhow::anyhow!(
                "destination {} is not empty. Choose a new or empty directory.",
                destination.display()
            ));
        }
    } else {
        fs::create_dir_all(destination)
            .with_context(|| format!("failed to create {}", destination.display()))?;
    }

    let result = (|| -> Result<Project> {
        if git::is_under(&paths.root, destination) {
            return Err(anyhow::anyhow!(
                "destination must be outside yvo's data directory ({})",
                paths.root.display()
            ));
        }
        if git::is_git_repo(destination) {
            return Err(anyhow::anyhow!(
                "destination is inside an existing git repository. Choose a path outside it."
            ));
        }
        copy_starting_workspace_contents(starting_path, destination)
            .context("failed to copy starting files into the new project")?;
        git::init_repository_with_initial_commit(destination)?;

        let name = destination
            .file_name()
            .and_then(|part| part.to_str())
            .filter(|name| !name.trim().is_empty())
            .unwrap_or("project")
            .to_string();
        Ok(Project {
            id: Uuid::new_v4().to_string(),
            name,
            path: destination.to_string_lossy().to_string(),
            explicit_default_provider: None,
            default_provider: config.default_provider(),
            leading_branch: Some("main".to_string()),
            auto_reopen_agents: None,
            startup_command: None,
            env: Default::default(),
            current_branch: "main".to_string(),
            branch_status: ProjectBranchStatus::Unknown,
            path_missing: false,
        })
    })();

    if result.is_err() && created_destination {
        let _ = fs::remove_dir_all(destination);
    }
    result
}

pub(crate) fn run_agent_launch_job(request: AgentLaunchRequest, worker_tx: Sender<WorkerEvent>) {
    let previous_provider_session_ids = if !request.resume {
        request
            .provider_config
            .session_discovery
            .as_ref()
            .map(|discovery| {
                crate::session_discovery::session_ids_for_worktree(
                    discovery,
                    Path::new(&request.session.worktree_path),
                )
            })
            .unwrap_or_default()
    } else {
        HashSet::new()
    };
    let launch_args = launch_args_for_request(&request);
    let (rows, cols) = request.pty_size;
    logger::debug(&format!(
        "spawning PTY {:?} {:?} in {} ({}x{}, resume_supported={})",
        request.provider_config.command,
        launch_args,
        request.session.worktree_path,
        cols,
        rows,
        request.provider_config.supports_session_resume()
    ));

    if let Err(message) = check_provider_available(&request.provider_config) {
        logger::error(&format!(
            "provider availability check failed for {}: {message}",
            request.session.id
        ));
        if let AgentLaunchKind::Create {
            repo_path,
            owns_worktree,
            ..
        } = &request.kind
            && *owns_worktree
        {
            let _ = git::remove_worktree(
                Path::new(repo_path),
                Path::new(&request.session.worktree_path),
                &request.session.branch_name,
            );
        }
        let _ = worker_tx.send(WorkerEvent::AgentLaunchFailed(Box::new(
            AgentLaunchFailedData { request, message },
        )));
        return;
    }

    let client = match PtyClient::spawn_with_env(
        &request.provider_config.command,
        &launch_args,
        Path::new(&request.session.worktree_path),
        rows,
        cols,
        request.scrollback_lines,
        &request.env,
    ) {
        Ok(client) => client,
        Err(err) => {
            logger::error(&format!(
                "PTY spawn failed for {}: {err}",
                request.session.id
            ));
            if let AgentLaunchKind::Create {
                repo_path,
                owns_worktree,
                ..
            } = &request.kind
                && *owns_worktree
            {
                let _ = git::remove_worktree(
                    Path::new(repo_path),
                    Path::new(&request.session.worktree_path),
                    &request.session.branch_name,
                );
            }
            let message = if matches!(request.kind, AgentLaunchKind::Create { .. }) {
                format!("Failed to start {}: {err}", request.provider_config.command)
            } else {
                err.to_string()
            };
            let _ = worker_tx.send(WorkerEvent::AgentLaunchFailed(Box::new(
                AgentLaunchFailedData { request, message },
            )));
            return;
        }
    };
    logger::info(&format!("PTY session started for {}", request.session.id));
    let _ = worker_tx.send(WorkerEvent::AgentLaunchReady(Box::new(
        AgentLaunchReadyData {
            request,
            client,
            previous_provider_session_ids,
        },
    )));
}

fn one_line_prompt(prompt: &str) -> String {
    prompt.replace(['\r', '\n'], " ").replace('\0', "")
}

/// Initial-prompt flags for a fresh create. Resume and fork launches keep the
/// existing conversation and use the typed-delivery path instead, so provider
/// resume/fork subcommands stay intact.
fn initial_prompt_args_for_request(request: &AgentLaunchRequest) -> Option<Vec<String>> {
    if request.resume || request.fork_provider_session {
        return None;
    }
    let AgentLaunchKind::Create {
        handoff_prompt: Some(prompt),
        ..
    } = &request.kind
    else {
        return None;
    };
    // Launch args are not typed into a terminal, so preserve newlines in the
    // prompt instead of flattening it to one line.
    request.provider_config.initial_prompt_args_for(prompt)
}

fn launch_args_for_request(request: &AgentLaunchRequest) -> Vec<String> {
    let mode = request.session.launch_mode.as_deref();
    let mut args = if request.fork_provider_session {
        let mut args = request.provider_config.args.clone();
        if let Some(mode_args) = request.provider_config.launch_mode_args(mode) {
            args.extend(mode_args.iter().cloned());
        }
        args.extend(
            request
                .provider_config
                .fork_args_for(request.provider_session_id.as_deref())
                .expect("fork launch requires configured fork arguments and a provider session ID"),
        );
        args
    } else {
        request.provider_config.interactive_args_with_mode(
            request.resume,
            request.provider_session_id.as_deref(),
            mode,
        )
    };
    if let Some(initial_args) = initial_prompt_args_for_request(request) {
        args.extend(initial_args);
    }
    args
}

pub(crate) fn browser_entries(dir: &Path) -> Vec<BrowserEntry> {
    let mut entries = fs::read_dir(dir)
        .ok()
        .into_iter()
        .flat_map(|entries| entries.filter_map(Result::ok))
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_dir() {
                return None;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                return None;
            }
            let is_git_repo = path.join(".git").exists();
            let label = if is_git_repo {
                name
            } else {
                format!("{name}/")
            };
            Some(BrowserEntry {
                is_git_repo,
                path,
                label,
            })
        })
        .collect::<Vec<_>>();
    entries.sort_by(|a, b| {
        b.is_git_repo
            .cmp(&a.is_git_repo)
            .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
    });
    if let Some(parent) = dir.parent() {
        entries.insert(
            0,
            BrowserEntry {
                path: parent.to_path_buf(),
                label: "../".to_string(),
                is_git_repo: false,
            },
        );
    }
    entries
}

// -- GitHub PR sync helpers (run on background threads) --

fn run_pr_sync(sessions: &Arc<Mutex<Vec<PrSyncEntry>>>) -> Vec<(String, super::PrLookup)> {
    let snapshot = match sessions.lock() {
        Ok(guard) => guard.clone(),
        Err(_) => return Vec::new(),
    };
    snapshot
        .iter()
        .map(|entry| {
            let result = check_pr_for_entry(entry);
            (entry.session_id.clone(), result)
        })
        .collect()
}

/// Look up the PR for an untracked base branch so stacks whose parent has no
/// yvo agent still resolve automatically.
pub(crate) fn run_pr_base_lookup_job(
    host: String,
    owner_repo: String,
    base_ref: String,
    worker_tx: Sender<WorkerEvent>,
) {
    let result = match lookup_pr_by_branch(
        &base_ref,
        &host,
        &owner_repo,
        "base-lookup",
        Path::new("gh"),
    ) {
        super::PrLookup::Found(pr) => Some(pr),
        _ => None,
    };
    let _ = worker_tx.send(WorkerEvent::PrBaseLookupFinished {
        lookup: (host, owner_repo, base_ref),
        result,
    });
}

/// Determine the current PR state for a session. The check strategy depends on
/// what we already know and whether the agent is still running:
///
/// | Known PR state | Agent running? | Action                                |
/// |----------------|---------------|---------------------------------------|
/// | None           | any           | `gh pr list --head` to discover       |
/// | OPEN           | any           | `gh pr view` + discover newer         |
/// | MERGED/CLOSED  | yes           | discover newer (agent may push again) |
/// | MERGED/CLOSED  | no            | **zero calls** — nothing will change  |
///
/// The last row is the key optimization: once a PR is in a terminal state and
/// the agent has exited, nobody is pushing to that branch anymore, so there is
/// no reason to check for newer PRs. This reduces API calls from O(sessions)
/// to O(active_sessions) for repos with many completed agents.
fn check_pr_for_entry(entry: &PrSyncEntry) -> super::PrLookup {
    check_pr_for_entry_with_gh(entry, Path::new("gh"))
}

/// Testable PR decision path with an injectable `gh` binary.
fn check_pr_for_entry_with_gh(entry: &PrSyncEntry, gh_bin: &Path) -> super::PrLookup {
    let remote = git::remote_github_repo(Path::new(&entry.worktree_path));
    let (host, owner_repo) = if let Some(remote) = remote {
        (remote.host, remote.owner_repo)
    } else if let Some(known) = &entry.known_pr {
        (known.host.clone(), known.owner_repo.clone())
    } else {
        return super::PrLookup::Unavailable(format!(
            "Worktree {} does not have a GitHub origin remote.",
            entry.worktree_path
        ));
    };

    if let Some(known) = &entry.known_pr {
        let is_terminal = matches!(
            known.state,
            crate::model::PrState::Merged | crate::model::PrState::Closed
        );

        if is_terminal {
            if entry.agent_exited {
                // Terminal PR + exited agent = zero network calls.
                return super::PrLookup::Found(known.clone());
            }

            // Terminal PR but agent is still running — it might push new
            // commits and open a follow-up PR.
            match lookup_pr_by_branch(
                &entry.branch_name,
                &host,
                &owner_repo,
                &entry.session_id,
                gh_bin,
            ) {
                super::PrLookup::Found(newer) if newer.number > known.number => {
                    return super::PrLookup::Found(newer);
                }
                super::PrLookup::Unavailable(message) => {
                    logger::debug(&format!(
                        "[gh-integration] discovery failed for {}; keeping terminal PR: {message}",
                        entry.session_id,
                    ));
                }
                _ => {}
            }
            return super::PrLookup::Found(known.clone());
        }

        // Open PR: refresh its current state via `gh pr view`.
        match view_pr_by_number(
            known.number,
            &known.host,
            &known.owner_repo,
            &entry.session_id,
            gh_bin,
        ) {
            super::PrLookup::Found(pr) => {
                // Also check if a newer PR was opened on the branch.
                match lookup_pr_by_branch(
                    &entry.branch_name,
                    &host,
                    &owner_repo,
                    &entry.session_id,
                    gh_bin,
                ) {
                    super::PrLookup::Found(newer) if newer.number > pr.number => {
                        return super::PrLookup::Found(newer);
                    }
                    super::PrLookup::Unavailable(message) => {
                        logger::debug(&format!(
                            "[gh-integration] discovery failed for {}; keeping known PR: {message}",
                            entry.session_id,
                        ));
                    }
                    _ => {}
                }
                return super::PrLookup::Found(pr);
            }
            super::PrLookup::Unavailable(message) => {
                // Do not discard a known association just because gh failed.
                logger::debug(&format!(
                    "[gh-integration] refresh failed for {}; keeping known PR: {message}",
                    entry.session_id,
                ));
                return super::PrLookup::Found(known.clone());
            }
            super::PrLookup::NotFound { .. } => {
                // The known PR vanished from gh's view. Fall through to branch
                // discovery so a renamed/recreated branch can relink.
            }
        }
    }

    // No known PR — discover by branch name.
    lookup_pr_by_branch(
        &entry.branch_name,
        &host,
        &owner_repo,
        &entry.session_id,
        gh_bin,
    )
}

/// Check a known PR by number using `gh pr view`.
fn view_pr_by_number(
    number: u64,
    host: &str,
    owner_repo: &str,
    session_id: &str,
    gh_bin: &Path,
) -> super::PrLookup {
    let repo = gh_repo_arg(host, owner_repo);
    let output = std::process::Command::new(gh_bin)
        .args([
            "pr",
            "view",
            &number.to_string(),
            "--repo",
            &repo,
            "--json",
            PR_JSON_FIELDS,
        ])
        .output();

    match output {
        Ok(output) if output.status.success() => {
            let text = String::from_utf8_lossy(&output.stdout);
            match parse_pr_json_object(text.trim(), host, owner_repo) {
                Some(pr) => super::PrLookup::Found(pr),
                None => super::PrLookup::Unavailable(format!(
                    "gh pr view #{number} returned unparsable JSON for {session_id}."
                )),
            }
        }
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            logger::debug(&format!(
                "[gh-integration] gh pr view #{number} failed for {session_id}: {stderr}",
            ));
            if looks_like_missing_pr(&stderr) {
                super::PrLookup::NotFound {
                    host: normalize_github_host(host).to_string(),
                    owner_repo: owner_repo.to_string(),
                    branch: String::new(),
                }
            } else {
                super::PrLookup::Unavailable(format!(
                    "gh pr view #{number} failed for {session_id}: {stderr}"
                ))
            }
        }
        Err(err) => super::PrLookup::Unavailable(format!(
            "failed to run gh pr view for {session_id}: {err}"
        )),
    }
}

/// Discover a PR by branch name using `gh pr list --state all`.
fn lookup_pr_by_branch(
    branch: &str,
    host: &str,
    owner_repo: &str,
    session_id: &str,
    gh_bin: &Path,
) -> super::PrLookup {
    let repo = gh_repo_arg(host, owner_repo);
    let output = std::process::Command::new(gh_bin)
        .args([
            "pr",
            "list",
            "--head",
            branch,
            "--repo",
            &repo,
            "--state",
            "all",
            "--json",
            PR_JSON_FIELDS,
            "--limit",
            "1",
        ])
        .output();

    match output {
        Ok(output) if output.status.success() => {
            let text = String::from_utf8_lossy(&output.stdout);
            let arr: Vec<serde_json::Value> = match serde_json::from_str(text.trim()) {
                Ok(arr) => arr,
                Err(err) => {
                    return super::PrLookup::Unavailable(format!(
                        "gh pr list returned invalid JSON for {session_id}: {err}"
                    ));
                }
            };
            match arr
                .first()
                .and_then(|obj| parse_pr_json_value(obj, host, owner_repo))
            {
                Some(pr) => super::PrLookup::Found(pr),
                None => super::PrLookup::NotFound {
                    host: normalize_github_host(host).to_string(),
                    owner_repo: owner_repo.to_string(),
                    branch: branch.to_string(),
                },
            }
        }
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            logger::debug(&format!(
                "[gh-integration] gh pr list failed for {session_id}: {stderr}",
            ));
            super::PrLookup::Unavailable(format!("gh pr list failed for {session_id}: {stderr}"))
        }
        Err(err) => super::PrLookup::Unavailable(format!(
            "failed to run gh pr list for {session_id}: {err}"
        )),
    }
}

fn looks_like_missing_pr(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("could not resolve to a pullrequest")
        || lower.contains("not found")
        || lower.contains("no pull requests found")
}

const PR_JSON_FIELDS: &str = "number,state,title,url,isDraft,headRefName,baseRefName";

/// Parse a single PR JSON object (from `gh pr view` output).
fn parse_pr_json_object(json: &str, host: &str, owner_repo: &str) -> Option<crate::model::PrInfo> {
    let obj: serde_json::Value = serde_json::from_str(json).ok()?;
    parse_pr_json_value(&obj, host, owner_repo)
}

/// Extract PrInfo from a serde_json::Value.
fn parse_pr_json_value(
    obj: &serde_json::Value,
    host: &str,
    owner_repo: &str,
) -> Option<crate::model::PrInfo> {
    use crate::model::{PrInfo, PrState};

    let number = obj.get("number")?.as_u64()?;
    let state_str = obj.get("state")?.as_str()?;
    let title = obj
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let url = obj
        .get("url")
        .and_then(|v| v.as_str())
        .filter(|v| !v.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| pull_request_url(host, owner_repo, number));
    let state = match state_str {
        "OPEN" => PrState::Open,
        "MERGED" => PrState::Merged,
        "CLOSED" => PrState::Closed,
        _ => return None,
    };
    let is_draft = obj
        .get("isDraft")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let head_ref = obj
        .get("headRefName")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let base_ref = obj
        .get("baseRefName")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    Some(PrInfo {
        number,
        state,
        title,
        host: normalize_github_host(host).to_string(),
        owner_repo: owner_repo.to_string(),
        url,
        is_draft,
        head_ref,
        base_ref,
        head_repo: String::new(),
    })
}
fn wait_for_provider_session_id(
    mut discover: impl FnMut() -> Option<String>,
    cancellation: &AtomicBool,
    app_lifetime: &std::sync::Weak<()>,
    retry_interval: Duration,
) -> Option<String> {
    while app_lifetime.upgrade().is_some() && !cancellation.load(Ordering::Relaxed) {
        if let Some(session_id) = discover() {
            return Some(session_id);
        }
        thread::sleep(retry_interval);
    }
    None
}

fn parse_resolved_pull_request_json(
    json: &str,
    project: Project,
    host: &str,
    owner_repo: &str,
) -> Result<ResolvedPullRequest, String> {
    let obj: serde_json::Value = serde_json::from_str(json.trim())
        .map_err(|err| format!("gh returned invalid PR JSON: {err}"))?;
    let number = obj
        .get("number")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| "gh PR response did not include a PR number.".to_string())?;
    let title = obj
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let state = obj
        .get("state")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let head_ref_name = obj
        .get("headRefName")
        .and_then(|v| v.as_str())
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| "gh PR response did not include a head branch.".to_string())?
        .to_string();
    let base_ref_name = obj
        .get("baseRefName")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    Ok(ResolvedPullRequest {
        project,
        host: host.to_string(),
        owner_repo: owner_repo.to_string(),
        number,
        title,
        state,
        head_ref_name,
        base_ref_name,
    })
}

fn pull_request_url(host: &str, owner_repo: &str, number: u64) -> String {
    let host = normalize_github_host(host);
    format!("https://{host}/{owner_repo}/pull/{number}")
}

fn gh_repo_arg(host: &str, owner_repo: &str) -> String {
    let host = normalize_github_host(host);
    if host == "github.com" {
        owner_repo.to_string()
    } else {
        format!("{host}/{owner_repo}")
    }
}

fn normalize_github_host(host: &str) -> &str {
    if host.trim().is_empty() {
        "github.com"
    } else {
        host
    }
}

fn scrub_project_for_response(session: &AgentSession) -> Project {
    Project {
        id: session.project_id.clone(),
        name: session.project_id.clone(),
        path: session.project_path.clone().unwrap_or_default(),
        explicit_default_provider: None,
        default_provider: session.provider.clone(),
        leading_branch: None,
        auto_reopen_agents: None,
        startup_command: None,
        env: Default::default(),
        current_branch: String::new(),
        branch_status: ProjectBranchStatus::Unknown,
        path_missing: true,
    }
}

// ---------------------------------------------------------------------------
// Agent-initiated split-out
// ---------------------------------------------------------------------------

fn send_split_out_failure(
    worker_tx: &Sender<WorkerEvent>,
    request_id: &str,
    code: &str,
    message: impl Into<String>,
) {
    let _ = worker_tx.send(WorkerEvent::SplitOutFailed {
        request_id: request_id.to_string(),
        code: code.to_string(),
        message: message.into(),
    });
}

pub(crate) fn run_split_out_prepare_job(
    request: SplitOutPrepareRequest,
    worker_tx: Sender<WorkerEvent>,
) {
    let SplitOutPrepareRequest {
        request_id,
        delegation_id,
        depth,
        brief_path,
        params,
        source_session,
        projects,
        sessions,
        config,
        paths,
    } = request;
    let Some(source_session) = source_session else {
        send_split_out_failure(
            &worker_tx,
            &request_id,
            "invalid_source",
            "delegation requires a source agent session.",
        );
        return;
    };
    let source_session_id = source_session.id.clone();

    let (project, project_is_new) = if let Some(query) = params.project.as_deref() {
        let found = projects
            .iter()
            .find(|project| project.id == query || project.name.eq_ignore_ascii_case(query));
        match found {
            Some(project) => (project.clone(), false),
            None => {
                send_split_out_failure(
                    &worker_tx,
                    &request_id,
                    "project_not_found",
                    format!(
                        "No yvo project matches \"{query}\". Pass --repo <path> to target a git checkout directly."
                    ),
                );
                return;
            }
        }
    } else if let Some(raw_repo) = params.repo.as_deref() {
        let repo_path = match resolve_split_out_repo(raw_repo) {
            Ok(path) => path,
            Err(err) => {
                send_split_out_failure(
                    &worker_tx,
                    &request_id,
                    "invalid_repo",
                    format!("Could not resolve target repository: {err:#}"),
                );
                return;
            }
        };
        if git::is_under(&paths.root, &repo_path) {
            send_split_out_failure(
                &worker_tx,
                &request_id,
                "invalid_repo",
                format!(
                    "Target repository {} is inside yvo's data directory. Pass the source checkout path instead.",
                    repo_path.display()
                ),
            );
            return;
        }
        if let Some(project) = projects.iter().find(|project| {
            let project_path = PathBuf::from(&project.path);
            let canonical = project_path
                .canonicalize()
                .unwrap_or_else(|_| project_path.clone());
            canonical == repo_path
        }) {
            (project.clone(), false)
        } else if !config.agent_control.allow_unregistered_repos {
            send_split_out_failure(
                &worker_tx,
                &request_id,
                "unregistered_repo",
                format!(
                    "Repository {} is not a yvo project, and agent-initiated project registration is disabled. Add it in yvo first or enable [agent_control] allow_unregistered_repos.",
                    repo_path.display()
                ),
            );
            return;
        } else {
            match build_project_for_repo(&repo_path, &config) {
                Ok(project) => (project, true),
                Err(err) => {
                    send_split_out_failure(
                        &worker_tx,
                        &request_id,
                        "invalid_repo",
                        format!("Could not register target repository: {err:#}"),
                    );
                    return;
                }
            }
        }
    } else if let Some(project) = projects
        .iter()
        .find(|project| project.id == source_session.project_id)
    {
        (project.clone(), false)
    } else {
        send_split_out_failure(
            &worker_tx,
            &request_id,
            "invalid_request",
            "delegation requires --repo <path>, --project <id|name>, or a source project.",
        );
        return;
    };

    if project.is_starting() {
        send_split_out_failure(
            &worker_tx,
            &request_id,
            "invalid_project",
            "Starting folders do not use git worktrees. Choose a project.",
        );
        return;
    }
    let repo_path = PathBuf::from(&project.path);
    if !repo_path.is_dir() {
        send_split_out_failure(
            &worker_tx,
            &request_id,
            "project_missing",
            format!(
                "Project \"{}\" points to {}, which does not exist.",
                project.name, project.path
            ),
        );
        return;
    }
    if !git::is_git_repo(&repo_path) {
        send_split_out_failure(
            &worker_tx,
            &request_id,
            "invalid_project",
            format!(
                "Project \"{}\" is not a git repository: {}",
                project.name, project.path
            ),
        );
        return;
    }

    let source_repo_path = source_session
        .project_path
        .as_deref()
        .map(PathBuf::from)
        .or_else(|| {
            projects
                .iter()
                .find(|project| project.id == source_session.project_id)
                .map(|project| PathBuf::from(&project.path))
        });
    let same_repo = source_repo_path.as_deref().is_some_and(|source_path| {
        let canonical_source = source_path
            .canonicalize()
            .unwrap_or_else(|_| source_path.to_path_buf());
        canonical_source == repo_path
    });
    if same_repo && !config.orchestration.allow_same_repo {
        send_split_out_failure(
            &worker_tx,
            &request_id,
            "policy_rejected",
            "Same-repo delegation is disabled by [orchestration] allow_same_repo.",
        );
        return;
    }
    let (base_ref, base_label) = match resolve_delegation_base(
        &repo_path,
        &project,
        &source_session,
        &sessions,
        same_repo,
        &params,
        &config,
    ) {
        Ok(base) => base,
        Err(err) => {
            send_split_out_failure(&worker_tx, &request_id, "invalid_base", err.to_string());
            return;
        }
    };
    let base_branch = base_label.clone();

    let name = match resolve_split_out_name(
        &repo_path,
        &paths.worktrees_root,
        &project.name,
        params.name.as_deref(),
    ) {
        Ok(name) => name,
        Err(err) => {
            send_split_out_failure(&worker_tx, &request_id, "invalid_name", err.to_string());
            return;
        }
    };

    let provider = match params.provider.as_deref() {
        Some(name) => {
            if config.providers.get(name).is_none() {
                send_split_out_failure(
                    &worker_tx,
                    &request_id,
                    "provider_not_configured",
                    format!("Provider \"{name}\" is not configured in config.toml."),
                );
                return;
            }
            ProviderKind::from_str(name)
        }
        None => project.default_provider.clone(),
    };
    if config.providers.get(provider.as_str()).is_none() {
        send_split_out_failure(
            &worker_tx,
            &request_id,
            "provider_not_configured",
            format!(
                "Provider \"{}\" for project \"{}\" is not configured in config.toml.",
                provider.as_str(),
                project.name
            ),
        );
        return;
    }
    let provider_cfg = provider_config(&config, &provider);
    let launch_mode = match resolve_delegation_launch_mode(
        provider.as_str(),
        &provider_cfg,
        params.mode.as_deref(),
        &config.orchestration.delegated_agent_mode,
    ) {
        Ok(mode) => mode,
        Err(message) => {
            send_split_out_failure(&worker_tx, &request_id, "unknown_launch_mode", message);
            return;
        }
    };

    let prompt = params
        .prompt
        .map(|prompt| prompt.trim_end().to_string())
        .filter(|prompt| !prompt.trim().is_empty());
    if let Some(prompt) = prompt.as_deref()
        && prompt.len() > config.orchestration.brief_max_bytes
    {
        send_split_out_failure(
            &worker_tx,
            &request_id,
            "prompt_too_large",
            format!(
                "Handoff prompt is too large ({} bytes, limit {}).",
                prompt.len(),
                config.orchestration.brief_max_bytes
            ),
        );
        return;
    }

    let _ = source_session;
    let _ = worker_tx.send(WorkerEvent::SplitOutPrepared {
        plan: Box::new(SplitOutPlan {
            request_id,
            delegation_id,
            source_session_id,
            project,
            project_is_new,
            base_branch: Some(base_branch),
            base_ref: Some(base_ref),
            base_label,
            depth,
            brief_path,
            name: Some(name),
            provider: Some(provider),
            launch_mode,
        }),
    });
}

/// Resolve a delegated worker's launch mode.
///
/// An explicit `--mode` must name a configured profile. The configured default
/// is best-effort: providers without that profile launch with plain args so
/// custom providers keep working. `none` and empty strings disable mode args.
fn resolve_delegation_launch_mode(
    provider_name: &str,
    provider_cfg: &ProviderCommandConfig,
    requested: Option<&str>,
    default_mode: &str,
) -> std::result::Result<Option<String>, String> {
    let requested = requested.map(str::trim).filter(|mode| !mode.is_empty());
    if let Some(mode) = requested {
        if mode.eq_ignore_ascii_case("none") {
            return Ok(None);
        }
        if !provider_cfg.has_launch_mode(mode) {
            let available = provider_cfg.launch_mode_names();
            let available = if available.is_empty() {
                "none configured".to_string()
            } else {
                available.join(", ")
            };
            return Err(format!(
                "Launch mode \"{mode}\" is not configured for provider \"{provider_name}\". Available modes: {available}. Set [providers.{provider_name}.launch_modes] or use --mode none."
            ));
        }
        return Ok(Some(mode.to_ascii_lowercase()));
    }
    let default_mode = default_mode.trim();
    if default_mode.is_empty() || default_mode.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    if provider_cfg.has_launch_mode(default_mode) {
        Ok(Some(default_mode.to_ascii_lowercase()))
    } else {
        logger::warn(&format!(
            "provider \"{provider_name}\" has no launch mode \"{default_mode}\"; launching with plain args"
        ));
        Ok(None)
    }
}

fn resolve_delegation_base(
    repo_path: &Path,
    project: &Project,
    source: &AgentSession,
    sessions: &[AgentSession],
    same_repo: bool,
    params: &SplitOutParams,
    config: &Config,
) -> Result<(String, String)> {
    let default_mode = if same_repo {
        config.orchestration.same_repo_default_base.as_str()
    } else {
        config.orchestration.cross_repo_default_base.as_str()
    };
    let mode = if let Some(raw) = params.base_mode.as_deref() {
        BaseMode::from_str(raw).ok_or_else(|| {
            anyhow::anyhow!(
                "unknown --base-mode \"{raw}\". Use leading, ref, parent-head, parent-snapshot, or sibling-head."
            )
        })?
    } else {
        BaseMode::from_str(default_mode).unwrap_or(BaseMode::Leading)
    };
    if mode.requires_same_repo() && !same_repo {
        bail!(
            "base mode {} requires the target to be the parent's own repository.",
            mode.as_str()
        );
    }
    match mode {
        BaseMode::Leading => {
            let branch = match params.base.as_deref() {
                Some(base) => base.to_string(),
                None => resolve_split_out_base(repo_path, project, None)?,
            };
            let sha = resolve_ref_sha(repo_path, &branch)?;
            Ok((sha, branch))
        }
        BaseMode::Ref => {
            let base = params
                .base
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("--base-mode ref requires --base <ref>."))?;
            let sha = resolve_ref_sha(repo_path, base)?;
            Ok((sha, base.to_string()))
        }
        BaseMode::ParentHead => {
            let sha = git::head_commit(Path::new(&source.worktree_path))?;
            Ok((
                sha.clone(),
                format!("parent: {} @ {}", source.branch_name, short_sha(&sha)),
            ))
        }
        BaseMode::ParentSnapshot => {
            if !config.orchestration.allow_parent_snapshot {
                bail!("parent-snapshot is disabled by [orchestration] allow_parent_snapshot.");
            }
            let sha = git::snapshot_worktree_commit(Path::new(&source.worktree_path))?;
            Ok((
                sha.clone(),
                format!("parent snapshot @ {}", short_sha(&sha)),
            ))
        }
        BaseMode::SiblingHead => {
            let sibling_id = params.base_session.as_deref().ok_or_else(|| {
                anyhow::anyhow!("--base-mode sibling-head requires --base-session <id>.")
            })?;
            let sibling = sessions
                .iter()
                .find(|session| session.id == sibling_id)
                .ok_or_else(|| {
                    anyhow::anyhow!("sibling session \"{sibling_id}\" was not found.")
                })?;
            if sibling.project_id != source.project_id {
                bail!("sibling-head requires a sibling in the same repository.");
            }
            let sha = git::head_commit(Path::new(&sibling.worktree_path))?;
            Ok((
                sha.clone(),
                format!("sibling: {} @ {}", sibling.branch_name, short_sha(&sha)),
            ))
        }
    }
}

fn resolve_ref_sha(repo_path: &Path, reference: &str) -> Result<String> {
    let output = std::process::Command::new("git")
        .args([
            "-C",
            repo_path.to_string_lossy().as_ref(),
            "rev-parse",
            "--verify",
            &format!("{reference}^{{commit}}"),
        ])
        .output()?;
    if !output.status.success() {
        bail!(
            "base ref \"{reference}\" does not resolve to a commit in {}",
            repo_path.display()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn short_sha(sha: &str) -> String {
    sha.chars().take(7).collect()
}

pub(crate) fn run_delegation_integrate_job(
    request_id: String,
    delegation: Delegation,
    child: AgentSession,
    parent: AgentSession,
    project: Project,
    worker_tx: Sender<WorkerEvent>,
) {
    let result = (|| -> Result<DelegationIntegrationOutcome> {
        let parent_path = PathBuf::from(&parent.worktree_path);
        let child_path = PathBuf::from(&child.worktree_path);
        if !worktree_is_clean(&parent_path)? {
            bail!(
                "Parent worktree {} has uncommitted changes. Commit or stash them before integrating.",
                parent_path.display()
            );
        }
        if !worktree_is_clean(&child_path)? {
            bail!(
                "Delegated worktree {} has uncommitted changes. Commit them before integrating.",
                child_path.display()
            );
        }
        if delegation.base_mode == BaseMode::ParentSnapshot {
            let base = delegation
                .base_ref
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("snapshot delegation has no base ref"))?;
            let diff = std::process::Command::new("git")
                .args([
                    "-C",
                    child_path.to_string_lossy().as_ref(),
                    "diff",
                    "--binary",
                    base,
                    &child.branch_name,
                ])
                .output()?;
            if !diff.status.success() {
                bail!(
                    "Could not compute the delegated patch: {}",
                    String::from_utf8_lossy(&diff.stderr).trim()
                );
            }
            let mut apply = std::process::Command::new("git")
                .args([
                    "-C",
                    parent_path.to_string_lossy().as_ref(),
                    "apply",
                    "--binary",
                    "--3way",
                    "-",
                ])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()?;
            if let Some(stdin) = apply.stdin.as_mut() {
                use std::io::Write;
                stdin.write_all(&diff.stdout)?;
            }
            let output = apply.wait_with_output()?;
            if !output.status.success() {
                let _ = std::process::Command::new("git")
                    .args([
                        "-C",
                        parent_path.to_string_lossy().as_ref(),
                        "apply",
                        "--abort",
                    ])
                    .output();
                bail!(
                    "Patch integration failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
            return Ok(DelegationIntegrationOutcome {
                commit: None,
                strategy: "patch".to_string(),
                message: format!(
                    "Applied delegated patch from \"{}\" into \"{}\". Review and commit the changes.",
                    child.branch_name, parent.branch_name
                ),
            });
        }
        let output = std::process::Command::new("git")
            .args([
                "-C",
                parent_path.to_string_lossy().as_ref(),
                "merge",
                "--no-ff",
                &child.branch_name,
            ])
            .output()?;
        if !output.status.success() {
            let _ = std::process::Command::new("git")
                .args([
                    "-C",
                    parent_path.to_string_lossy().as_ref(),
                    "merge",
                    "--abort",
                ])
                .output();
            bail!(
                "Merge failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        let commit = git::head_commit(&parent_path).ok();
        Ok(DelegationIntegrationOutcome {
            commit: commit.clone(),
            strategy: "merge".to_string(),
            message: format!(
                "Merged delegated branch \"{}\" into \"{}\"{}.",
                child.branch_name,
                parent.branch_name,
                commit
                    .as_deref()
                    .map(|sha| format!(" ({})", short_sha(sha)))
                    .unwrap_or_default()
            ),
        })
    })();
    let _ = worker_tx.send(WorkerEvent::DelegationIntegrated {
        request_id,
        delegation_id: delegation.id,
        result: result.map_err(|err| format!("{err:#}")),
    });
    let _ = project;
}

fn worktree_is_clean(path: &Path) -> Result<bool> {
    let output = std::process::Command::new("git")
        .args([
            "-C",
            path.to_string_lossy().as_ref(),
            "status",
            "--porcelain=v1",
            "-z",
        ])
        .output()?;
    if !output.status.success() {
        bail!(
            "git status failed for {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout.is_empty())
}

fn resolve_split_out_repo(raw: &str) -> Result<PathBuf> {
    let expanded = crate::config::expand_path(raw)
        .or_else(|| {
            let path = PathBuf::from(raw);
            if path.is_absolute() {
                Some(path.to_string_lossy().to_string())
            } else {
                std::env::current_dir()
                    .ok()
                    .map(|cwd| cwd.join(path).to_string_lossy().to_string())
            }
        })
        .ok_or_else(|| anyhow::anyhow!("path is not absolute and could not be resolved"))?;
    let path = PathBuf::from(expanded);
    let canonical = path
        .canonicalize()
        .with_context(|| format!("path does not exist: {}", path.display()))?;
    if !git::is_git_repo(&canonical) {
        return Err(anyhow::anyhow!(
            "{} is not a git repository",
            canonical.display()
        ));
    }
    git::main_worktree_root(&canonical)
}

fn build_project_for_repo(repo_path: &Path, config: &Config) -> Result<Project> {
    let name = repo_path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or("project")
        .to_string();
    let current_branch = git::current_branch(repo_path)?;
    let leading_branch = leading_branch_for_project(repo_path, &current_branch);
    Ok(Project {
        id: Uuid::new_v4().to_string(),
        name,
        path: repo_path.to_string_lossy().to_string(),
        explicit_default_provider: None,
        default_provider: config.default_provider(),
        leading_branch: Some(leading_branch),
        auto_reopen_agents: None,
        startup_command: None,
        env: Default::default(),
        current_branch,
        branch_status: ProjectBranchStatus::Unknown,
        path_missing: false,
    })
}

fn resolve_split_out_base(
    repo_path: &Path,
    project: &Project,
    explicit_base: Option<&str>,
) -> Result<String> {
    if let Some(base) = explicit_base {
        if !git::local_branch_exists(repo_path, base) {
            return Err(anyhow::anyhow!(
                "base branch \"{base}\" does not exist locally in {}",
                repo_path.display()
            ));
        }
        return Ok(base.to_string());
    }
    let candidates = [
        project.leading_branch.clone(),
        Some(project.current_branch.clone()),
        Some("main".to_string()),
    ];
    for candidate in candidates.into_iter().flatten() {
        if candidate.trim().is_empty() {
            continue;
        }
        if git::local_branch_exists(repo_path, &candidate) {
            return Ok(candidate);
        }
        if let Some(remote) = git::remote_tracking_ref_for_branch(repo_path, &candidate) {
            return Ok(remote);
        }
    }
    Err(anyhow::anyhow!(
        "could not find a local or origin base branch in {}. Pass --base <branch>.",
        repo_path.display()
    ))
}

fn resolve_split_out_name(
    repo_path: &Path,
    worktrees_root: &Path,
    project_name: &str,
    explicit_name: Option<&str>,
) -> Result<String> {
    if let Some(name) = explicit_name {
        if !git::is_valid_agent_name(name) {
            return Err(anyhow::anyhow!(
                "invalid agent name \"{name}\". Use letters, numbers, dashes, underscores, and slashes."
            ));
        }
        if git::branch_exists(repo_path, name).is_some() {
            return Err(anyhow::anyhow!(
                "branch \"{name}\" already exists in {}. Choose another --name.",
                repo_path.display()
            ));
        }
        let worktree_path = worktrees_root.join(project_name).join(name);
        if worktree_path.exists() {
            return Err(anyhow::anyhow!(
                "worktree path already exists: {}",
                worktree_path.display()
            ));
        }
        return Ok(name.to_string());
    }

    for _ in 0..100 {
        let name = git::docker_style_name();
        if git::branch_exists(repo_path, &name).is_none()
            && !worktrees_root.join(project_name).join(&name).exists()
        {
            return Ok(name);
        }
    }
    Err(anyhow::anyhow!(
        "could not generate a unique worktree name; pass --name explicitly"
    ))
}

pub(crate) fn run_split_out_create_job(
    request: SplitOutCreateRequest,
    paths: YvoPaths,
    config: Config,
    worker_tx: Sender<WorkerEvent>,
    term_size: (u16, u16),
) {
    let delegation_env = super::control::delegation_control_env(&paths, &request);
    let SplitOutCreateRequest {
        request_id,
        delegation_id,
        source_session_id,
        group_id,
        parent_session_id,
        project,
        name,
        base_branch,
        base_ref,
        base_label,
        provider,
        launch_mode,
        handoff_prompt,
        project_added,
        ..
    } = request;
    let _ = source_session_id;
    let repo_path = PathBuf::from(&project.path);
    let start_point = base_ref.clone().unwrap_or(base_branch.clone());
    let progress = format!(
        "Creating delegated worktree \"{name}\" in project \"{}\" from \"{base_label}\"...",
        project.name
    );
    let _ = worker_tx.send(WorkerEvent::CreateAgentProgress(progress));

    if git::branch_exists(&repo_path, &name).is_some() {
        send_split_out_failure(
            &worker_tx,
            &request_id,
            "branch_exists",
            format!(
                "Branch \"{name}\" already exists in project \"{}\".",
                project.name
            ),
        );
        return;
    }

    let (branch_name, worktree_path) = match git::create_worktree_from_start_point(
        &repo_path,
        &paths.worktrees_root,
        &project.name,
        Some(&start_point),
        Some(&name),
    ) {
        Ok(result) => result,
        Err(err) => {
            send_split_out_failure(
                &worker_tx,
                &request_id,
                "worktree_failed",
                format!(
                    "Failed to create related worktree for project \"{}\": {err:#}",
                    project.name
                ),
            );
            return;
        }
    };

    let provider_cfg = provider_config(&config, &provider);
    if config.providers.get(provider.as_str()).is_none() {
        let _ = git::remove_worktree(&repo_path, &worktree_path, &branch_name);
        send_split_out_failure(
            &worker_tx,
            &request_id,
            "provider_not_configured",
            format!(
                "Provider \"{}\" is not configured. Add a [providers.{}] block to config.toml.",
                provider.as_str(),
                provider.as_str()
            ),
        );
        return;
    }
    if let Err(hint) = check_provider_available(&provider_cfg) {
        let _ = git::remove_worktree(&repo_path, &worktree_path, &branch_name);
        send_split_out_failure(&worker_tx, &request_id, "provider_not_available", hint);
        return;
    }

    let mut env = match crate::config::resolve_agent_env(&config.env, &project.env) {
        Ok(env) => env,
        Err(err) => {
            let _ = git::remove_worktree(&repo_path, &worktree_path, &branch_name);
            send_split_out_failure(
                &worker_tx,
                &request_id,
                "env_failed",
                format!(
                    "Invalid environment variables for project \"{}\": {err:#}",
                    project.name
                ),
            );
            return;
        }
    };
    let session = AgentSession {
        id: Uuid::new_v4().to_string(),
        project_id: project.id.clone(),
        project_path: Some(project.path.clone()),
        provider: provider.clone(),
        source_branch: base_label.clone(),
        branch_name: branch_name.clone(),
        worktree_path: worktree_path.to_string_lossy().to_string(),
        title: None,
        role: crate::model::AgentRole::Worker,
        launch_mode,
        started_providers: Vec::new(),
        provider_session_ids: Default::default(),
        desired_running: true,
        auto_reopen_enabled: true,
        status: SessionStatus::Active,
        group_id: Some(group_id.clone()),
        parent_session_id: Some(parent_session_id.clone()),
        created_at: Utc::now(),
        updated_at: Utc::now(),
    };
    env.extend(super::control::agent_control_env(&paths, &session));
    env.extend(delegation_env);

    let startup_result = project
        .startup_command
        .as_deref()
        .map(str::trim)
        .filter(|command| !command.is_empty())
        .map(|command| {
            let _ = worker_tx.send(WorkerEvent::CreateAgentProgress(format!(
                "Running startup command for related agent \"{}\"...",
                session.branch_name
            )));
            crate::startup::run_startup_command(
                &paths,
                crate::startup::StartupCommandRun {
                    project: project.clone(),
                    session: session.clone(),
                    command: command.to_string(),
                    terminal: config.startup_command_terminal.clone(),
                    env: env.clone(),
                },
            )
        });
    if let Some(result) = &startup_result {
        match &result.status {
            Ok(()) => logger::info(&format!(
                "split-out startup command succeeded for {} (log: {})",
                result.session_id,
                result.log_path.display()
            )),
            Err(err) => logger::error(&format!(
                "split-out startup command failed for {}: {err} (log: {})",
                result.session_id,
                result.log_path.display()
            )),
        }
    }

    let _ = worker_tx.send(WorkerEvent::CreateAgentProgress(format!(
        "Launching {} in the related worktree...",
        provider.as_str()
    )));
    let (cols, rows) = term_size;
    let status_message = format!(
        "Created related agent \"{}\" in project \"{}\". Find it under Orchestrated work.",
        branch_name, project.name
    );
    let request = AgentLaunchRequest {
        session,
        provider_config: provider_cfg,
        provider_session_id: None,
        env,
        resume: false,
        fork_provider_session: false,
        pty_size: (rows, cols),
        scrollback_lines: config.ui.agent_scrollback_lines,
        source_pr: None,
        kind: AgentLaunchKind::Create {
            status_message,
            repo_path: repo_path.to_string_lossy().to_string(),
            owns_worktree: true,
            startup_result,
            request_id: Some(request_id),
            focus_on_ready: false,
            handoff_prompt,
            project_added,
            delegation_id: Some(delegation_id),
        },
    };
    run_agent_launch_job(request, worker_tx);
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use chrono::Utc;
    use tempfile::tempdir;

    use super::*;
    use crate::model::PrState;

    #[test]
    fn provider_session_discovery_waits_past_previous_timeout() {
        let mut attempts = 0;
        let cancellation = AtomicBool::new(false);
        let app_lifetime = Arc::new(());

        let session_id = wait_for_provider_session_id(
            || {
                attempts += 1;
                (attempts > 60).then(|| "ses_lazily_created".to_string())
            },
            &cancellation,
            &Arc::downgrade(&app_lifetime),
            Duration::ZERO,
        );

        assert_eq!(attempts, 61);
        assert_eq!(session_id.as_deref(), Some("ses_lazily_created"));
    }

    #[test]
    fn provider_session_discovery_stops_when_cancelled() {
        let cancellation = AtomicBool::new(true);
        let mut attempts = 0;
        let app_lifetime = Arc::new(());

        let session_id = wait_for_provider_session_id(
            || {
                attempts += 1;
                Some("ses_lazily_created".to_string())
            },
            &cancellation,
            &Arc::downgrade(&app_lifetime),
            Duration::ZERO,
        );

        assert_eq!(attempts, 0);
        assert_eq!(session_id, None);
    }

    #[test]
    fn provider_session_discovery_stops_when_app_is_dropped() {
        let cancellation = AtomicBool::new(false);
        let app_lifetime = Arc::new(());
        let weak_lifetime = Arc::downgrade(&app_lifetime);
        drop(app_lifetime);
        let mut attempts = 0;

        let session_id = wait_for_provider_session_id(
            || {
                attempts += 1;
                Some("ses_lazily_created".to_string())
            },
            &cancellation,
            &weak_lifetime,
            Duration::ZERO,
        );

        assert_eq!(attempts, 0);
        assert_eq!(session_id, None);
    }

    fn run_git(cwd: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(cwd)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed in {}: {}",
            args,
            cwd.display(),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn test_session(worktree: &Path) -> AgentSession {
        AgentSession {
            id: "session-1".to_string(),
            project_id: "project-1".to_string(),
            project_path: Some(worktree.to_string_lossy().to_string()),
            provider: ProviderKind::from_str("custom"),
            source_branch: "main".to_string(),
            branch_name: "agent-branch".to_string(),
            worktree_path: worktree.to_string_lossy().to_string(),
            title: None,
            role: crate::model::AgentRole::Worker,
            launch_mode: None,
            started_providers: Vec::new(),
            provider_session_ids: Default::default(),
            desired_running: true,
            auto_reopen_enabled: true,
            status: SessionStatus::Active,
            group_id: None,
            parent_session_id: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn test_project(repo: &Path) -> Project {
        Project {
            id: "project-1".to_string(),
            name: "demo".to_string(),
            path: repo.to_string_lossy().to_string(),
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

    fn test_paths(root: &Path) -> YvoPaths {
        YvoPaths {
            config_path: root.join("config.toml"),
            sessions_db_path: root.join("sessions.sqlite3"),
            worktrees_root: root.join("worktrees"),
            control_socket_path: root.to_path_buf().join("yvo.sock"),
            lock_path: root.join("yvo.lock"),
            root: root.to_path_buf(),
        }
    }

    fn receive_launch_ready(rx: &mpsc::Receiver<WorkerEvent>) -> AgentLaunchReadyData {
        loop {
            match rx.recv().expect("worker event") {
                WorkerEvent::AgentLaunchReady(data) => return *data,
                WorkerEvent::CreateAgentProgress(_) => {}
                _ => panic!("expected agent launch ready event"),
            }
        }
    }

    #[test]
    fn split_out_prepare_registers_an_unregistered_repo() {
        let tmp = tempdir().expect("tempdir");
        let repo = tmp.path().join("other-repo");
        std::fs::create_dir_all(&repo).expect("repo dir");
        run_git(&repo, &["init", "-b", "main"]);
        run_git(&repo, &["config", "user.email", "yvo@example.com"]);
        run_git(&repo, &["config", "user.name", "yvo"]);
        std::fs::write(repo.join("README.md"), "hello\n").expect("write");
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-m", "initial"]);

        let paths = test_paths(&tmp.path().join("yvo-home"));
        let source = test_session(&tmp.path().join("source"));
        let (tx, rx) = mpsc::channel();
        run_split_out_prepare_job(
            SplitOutPrepareRequest {
                request_id: "request-1".to_string(),
                delegation_id: "delegation-1".to_string(),
                depth: 1,
                brief_path: String::new(),
                params: SplitOutParams {
                    source_session_id: Some(source.id.clone()),
                    repo: Some(repo.to_string_lossy().to_string()),
                    name: Some("cross-repo-work".to_string()),
                    ..Default::default()
                },
                source_session: Some(source),
                projects: Vec::new(),
                sessions: Vec::new(),
                config: Config::default(),
                paths,
            },
            tx,
        );

        let event = rx.recv_timeout(Duration::from_secs(2)).expect("event");
        let WorkerEvent::SplitOutPrepared { plan } = event else {
            panic!("expected SplitOutPrepared, got a different event");
        };
        assert!(plan.project_is_new);
        assert_eq!(plan.project.name, "other-repo");
        assert_eq!(plan.base_branch.as_deref(), Some("main"));
        assert_eq!(plan.name.as_deref(), Some("cross-repo-work"));
        assert_eq!(plan.source_session_id, "session-1");
    }

    #[test]
    fn delegation_integration_merges_a_clean_child_into_the_parent() {
        let tmp = tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).expect("repo dir");
        run_git(&repo, &["init", "-b", "main"]);
        run_git(&repo, &["config", "user.email", "yvo@example.com"]);
        run_git(&repo, &["config", "user.name", "yvo"]);
        std::fs::write(repo.join("README.md"), "hello\n").expect("write");
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-m", "initial"]);

        let parent_worktree = repo.join("parent-worktree");
        run_git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "parent-branch",
                parent_worktree.to_string_lossy().as_ref(),
            ],
        );
        let child_worktree = repo.join("child-worktree");
        run_git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "child-branch",
                child_worktree.to_string_lossy().as_ref(),
                "parent-branch",
            ],
        );
        std::fs::write(child_worktree.join("child.txt"), "child work\n").expect("write");
        run_git(&child_worktree, &["add", "."]);
        run_git(&child_worktree, &["commit", "-m", "child work"]);

        let project = test_project(&repo);
        let mut parent = test_session(&parent_worktree);
        parent.project_id = project.id.clone();
        parent.worktree_path = parent_worktree.to_string_lossy().to_string();
        parent.branch_name = "parent-branch".to_string();
        let mut child = test_session(&child_worktree);
        child.project_id = project.id.clone();
        child.worktree_path = child_worktree.to_string_lossy().to_string();
        child.branch_name = "child-branch".to_string();
        child.parent_session_id = Some(parent.id.clone());
        let delegation = Delegation {
            id: "delegation-integrate".to_string(),
            group_id: "group-1".to_string(),
            parent_session_id: parent.id.clone(),
            child_session_id: Some(child.id.clone()),
            depth: 1,
            iteration: 1,
            title: "Integrate child".to_string(),
            request_key: None,
            brief_path: String::new(),
            project_id: Some(project.id.clone()),
            repo_path: Some(repo.to_string_lossy().to_string()),
            base_mode: BaseMode::ParentHead,
            base_ref: Some(git::head_commit(&parent_worktree).unwrap()),
            base_label: Some("parent".to_string()),
            requested_name: Some("child-branch".to_string()),
            provider: None,
            launch_mode: None,
            state: DelegationState::Completed,
            state_reason: None,
            result_id: None,
            result_status: None,
            result_summary: None,
            result_path: None,
            error: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            started_at: None,
            finished_at: Some(Utc::now()),
            integrated_at: None,
            integration_commit: None,
        };

        let (tx, rx) = mpsc::channel();
        run_delegation_integrate_job(
            "request-integrate".to_string(),
            delegation,
            child,
            parent,
            project,
            tx,
        );
        let event = rx.recv_timeout(Duration::from_secs(5)).expect("event");
        let WorkerEvent::DelegationIntegrated { result, .. } = event else {
            panic!("expected DelegationIntegrated, got a different event");
        };
        let outcome = result.expect("integration should succeed");
        assert_eq!(outcome.strategy, "merge");
        assert!(parent_worktree.join("child.txt").exists());
    }

    #[test]
    fn split_out_prepare_uses_parent_head_for_same_repo_delegation() {
        let tmp = tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).expect("repo dir");
        run_git(&repo, &["init", "-b", "main"]);
        run_git(&repo, &["config", "user.email", "yvo@example.com"]);
        run_git(&repo, &["config", "user.name", "yvo"]);
        std::fs::write(repo.join("README.md"), "hello\n").expect("write");
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-m", "initial"]);

        let parent_worktree = repo.join("parent-worktree");
        run_git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "parent-branch",
                parent_worktree.to_string_lossy().as_ref(),
            ],
        );
        let expected_head = git::head_commit(&parent_worktree).expect("parent head");

        let paths = test_paths(&tmp.path().join("yvo-home"));
        let project = test_project(&repo);
        let mut source = test_session(&parent_worktree);
        source.project_id = project.id.clone();
        source.project_path = Some(repo.to_string_lossy().to_string());
        source.worktree_path = parent_worktree.to_string_lossy().to_string();
        source.branch_name = "parent-branch".to_string();

        let (tx, rx) = mpsc::channel();
        run_split_out_prepare_job(
            SplitOutPrepareRequest {
                request_id: "request-same-repo".to_string(),
                delegation_id: "delegation-same-repo".to_string(),
                depth: 1,
                brief_path: String::new(),
                params: SplitOutParams {
                    source_session_id: Some(source.id.clone()),
                    name: Some("child-work".to_string()),
                    base_mode: Some("parent-head".to_string()),
                    ..Default::default()
                },
                source_session: Some(source.clone()),
                projects: vec![project],
                sessions: vec![source],
                config: Config::default(),
                paths,
            },
            tx,
        );

        let event = rx.recv_timeout(Duration::from_secs(2)).expect("event");
        let WorkerEvent::SplitOutPrepared { plan } = event else {
            panic!("expected SplitOutPrepared, got a different event");
        };
        assert_eq!(plan.base_ref.as_deref(), Some(expected_head.as_str()));
        assert!(plan.base_label.starts_with("parent: parent-branch @"));
        assert_eq!(plan.depth, 1);
    }

    #[test]
    fn split_out_prepare_rejects_an_existing_branch_name() {
        let tmp = tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).expect("repo dir");
        run_git(&repo, &["init", "-b", "main"]);
        run_git(&repo, &["config", "user.email", "yvo@example.com"]);
        run_git(&repo, &["config", "user.name", "yvo"]);
        std::fs::write(repo.join("README.md"), "hello\n").expect("write");
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-m", "initial"]);
        run_git(&repo, &["branch", "taken"]);

        let paths = test_paths(tmp.path());
        let source = test_session(&tmp.path().join("source"));
        let project = test_project(&repo);
        let (tx, rx) = mpsc::channel();
        run_split_out_prepare_job(
            SplitOutPrepareRequest {
                request_id: "request-2".to_string(),
                delegation_id: "delegation-2".to_string(),
                depth: 1,
                brief_path: String::new(),
                params: SplitOutParams {
                    source_session_id: Some(source.id.clone()),
                    project: Some(project.id.clone()),
                    name: Some("taken".to_string()),
                    ..Default::default()
                },
                source_session: Some(source),
                projects: vec![project],
                sessions: Vec::new(),
                config: Config::default(),
                paths,
            },
            tx,
        );

        let event = rx.recv_timeout(Duration::from_secs(2)).expect("event");
        let WorkerEvent::SplitOutFailed {
            code,
            message,
            request_id,
        } = event
        else {
            panic!("expected SplitOutFailed, got a different event");
        };
        assert_eq!(request_id, "request-2");
        assert_eq!(code, "invalid_name");
        assert!(message.contains("already exists"));
    }

    #[test]
    fn split_out_create_job_creates_a_linked_session_in_a_new_worktree() {
        let tmp = tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).expect("repo dir");
        run_git(&repo, &["init", "-b", "main"]);
        run_git(&repo, &["config", "user.email", "yvo@example.com"]);
        run_git(&repo, &["config", "user.name", "yvo"]);
        std::fs::write(repo.join("README.md"), "hello\n").expect("write");
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-m", "initial"]);

        let mut config = Config::default();
        config.providers.commands.insert(
            "fake".to_string(),
            crate::config::ProviderCommandConfig {
                command: "true".to_string(),
                oneshot_output: crate::config::OneshotOutput::Stdout,
                ..Default::default()
            },
        );
        let paths = test_paths(&tmp.path().join("yvo-home"));
        let mut project = test_project(&repo);
        project.default_provider = ProviderKind::from_str("fake");
        let mut source = test_session(&tmp.path().join("source"));
        source.project_id = project.id.clone();

        let (tx, rx) = mpsc::channel();
        run_split_out_create_job(
            SplitOutCreateRequest {
                request_id: "request-1".to_string(),
                delegation_id: "delegation-1".to_string(),
                source_session_id: source.id.clone(),
                source_session: source.clone(),
                group_id: "group-1".to_string(),
                parent_session_id: source.id.clone(),
                root_session_id: source.id.clone(),
                depth: 1,
                brief_path: tmp.path().join("brief.md").to_string_lossy().to_string(),
                project,
                name: "linked-work".to_string(),
                base_branch: "main".to_string(),
                base_ref: Some("main".to_string()),
                base_label: "main".to_string(),
                provider: ProviderKind::from_str("fake"),
                launch_mode: None,
                handoff_prompt: Some("do the work".to_string()),
                project_added: true,
            },
            paths,
            config,
            tx,
            (80, 24),
        );

        let mut launched = None;
        while let Ok(event) = rx.recv_timeout(Duration::from_secs(5)) {
            match event {
                WorkerEvent::AgentLaunchReady(data) => {
                    launched = Some(data);
                    break;
                }
                WorkerEvent::SplitOutFailed {
                    request_id,
                    code,
                    message,
                } => panic!("split-out failed ({request_id}/{code}): {message}"),
                _ => {}
            }
        }
        let launched = launched.expect("agent launch event");
        let session = &launched.request.session;
        assert_eq!(session.group_id.as_deref(), Some("group-1"));
        assert_eq!(session.parent_session_id.as_deref(), Some("session-1"));
        assert_eq!(session.branch_name, "linked-work");
        assert!(Path::new(&session.worktree_path).exists());
        let AgentLaunchKind::Create {
            request_id,
            focus_on_ready,
            handoff_prompt,
            project_added,
            owns_worktree,
            ..
        } = &launched.request.kind
        else {
            panic!("expected a create launch");
        };
        assert_eq!(request_id.as_deref(), Some("request-1"));
        assert!(!focus_on_ready);
        assert_eq!(handoff_prompt.as_deref(), Some("do the work"));
        assert!(*project_added);
        assert!(*owns_worktree);
    }

    #[test]
    fn starting_workspaces_are_sanitized_unique_and_never_reused() {
        let tmp = tempdir().expect("tempdir");
        let paths = test_paths(tmp.path());

        let (first_name, first_path) =
            create_starting_workspace(&paths, "My Agent/One").expect("first workspace");
        assert_eq!(first_name, "My-Agent-One");
        std::fs::write(first_path.join("note.txt"), "keep me\n").expect("write note");

        let (second_name, second_path) =
            create_starting_workspace(&paths, "My Agent/One").expect("second workspace");
        assert_eq!(second_name, "My-Agent-One-2");
        assert_ne!(first_path, second_path);
        assert_eq!(
            std::fs::read_to_string(first_path.join("note.txt")).expect("read note"),
            "keep me\n"
        );
        assert!(!second_path.join("note.txt").exists());
    }

    #[test]
    fn starting_conversion_rejects_non_empty_destination() {
        let tmp = tempdir().expect("tempdir");
        let paths = test_paths(tmp.path());
        let starting = tmp.path().join("starting").join("ad-hoc");
        std::fs::create_dir_all(&starting).expect("starting dir");
        std::fs::write(starting.join("note.txt"), "keep\n").expect("starting file");
        let destination = tmp.path().join("existing");
        std::fs::create_dir_all(&destination).expect("destination");
        std::fs::write(destination.join("other.txt"), "other\n").expect("other file");

        let err =
            prepare_new_project_from_starting(&paths, &starting, &destination, &Config::default())
                .expect_err("non-empty destination should fail");

        assert!(err.to_string().contains("not empty"));
        assert!(starting.join("note.txt").exists());
        assert!(destination.join("other.txt").exists());
    }

    #[test]
    fn starting_conversion_rejects_destination_inside_existing_repo() {
        let tmp = tempdir().expect("tempdir");
        let repo_tmp = tempdir().expect("repo tempdir");
        let repo = repo_tmp.path().join("repo");
        std::fs::create_dir(&repo).expect("repo dir");
        init_repo_with_branch(&repo, "backup");
        let paths = test_paths(tmp.path());
        let starting = tmp.path().join("starting").join("ad-hoc");
        std::fs::create_dir_all(&starting).expect("starting dir");
        std::fs::write(starting.join("note.txt"), "keep\n").expect("starting file");
        let destination = repo.join("nested-project");

        let err =
            prepare_new_project_from_starting(&paths, &starting, &destination, &Config::default())
                .expect_err("destination inside a repo should fail");

        assert!(err.to_string().contains("existing git repository"));
        assert!(starting.join("note.txt").exists());
        assert!(!destination.exists());
    }

    #[test]
    fn starting_conversion_into_existing_project_copies_files_and_keeps_backup() {
        let tmp = tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).expect("repo dir");
        init_repo_with_branch(&repo, "backup");
        // The converted worktree starts from the project's leading branch and
        // must keep its tracked files; the starting copy only adds to it.
        std::fs::write(repo.join("project.txt"), "from project\n").expect("project file");
        run_git(&repo, &["add", "project.txt"]);
        run_git(&repo, &["commit", "-m", "project file"]);
        let paths = test_paths(tmp.path());
        let starting = tmp.path().join("starting").join("ad-hoc");
        std::fs::create_dir_all(&starting).expect("starting dir");
        std::fs::write(starting.join("note.txt"), "from starting\n").expect("starting file");
        std::fs::write(
            starting.join(super::super::control::STARTING_INSTRUCTIONS_FILE),
            "starting orchestrator contract\n",
        )
        .expect("starting instructions");
        std::fs::write(repo.join("AGENTS.md"), "project instructions\n")
            .expect("project instructions");
        run_git(&repo, &["add", "AGENTS.md"]);
        run_git(&repo, &["commit", "-m", "project instructions"]);

        let project = test_project(&repo);
        let mut session = test_session(&starting);
        session.project_id = STARTING_PROJECT_ID.to_string();
        session.project_path = None;
        session.branch_name = "ad-hoc".to_string();
        let (tx, rx) = mpsc::channel();
        run_starting_conversion_job(
            StartingConversionRequest {
                session,
                target: StartingConversionTarget::ExistingProject {
                    project: project.clone(),
                },
            },
            paths,
            Config::default(),
            tx,
        );

        let outcome = loop {
            match rx.recv().expect("worker event") {
                WorkerEvent::StartingConversionCompleted { result } => {
                    break (*result).expect("conversion succeeds");
                }
                WorkerEvent::CreateAgentProgress(_) => continue,
                _ => panic!("unexpected event"),
            }
        };

        assert_eq!(outcome.session.project_id, project.id);
        assert_eq!(outcome.session.source_branch, "main");
        assert_eq!(outcome.session.branch_name, "ad-hoc");
        assert!(outcome.new_project.is_none());
        assert_eq!(
            std::fs::read_to_string(Path::new(&outcome.session.worktree_path).join("note.txt"))
                .expect("converted file"),
            "from starting\n"
        );
        assert_eq!(
            std::fs::read_to_string(Path::new(&outcome.session.worktree_path).join("project.txt"))
                .expect("project file preserved"),
            "from project\n",
            "converting into an existing project must not delete its tracked files"
        );
        assert_eq!(
            std::fs::read_to_string(Path::new(&outcome.session.worktree_path).join("AGENTS.md"))
                .expect("project instructions preserved"),
            "project instructions\n",
            "starting instructions must not overwrite an existing project's AGENTS.md"
        );
        assert_eq!(
            std::fs::read_to_string(starting.join("note.txt")).expect("backup file"),
            "from starting\n"
        );
        assert!(outcome.status_message.contains("Attached starting agent"));
    }

    #[test]
    fn starting_create_job_builds_a_workspace_backed_session() {
        let tmp = tempdir().expect("tempdir");
        let paths = test_paths(tmp.path());
        let mut project = test_project(tmp.path());
        project.id = STARTING_PROJECT_ID.to_string();
        project.name = STARTING_PROJECT_NAME.to_string();
        project.path = paths.starting_root().to_string_lossy().to_string();
        project.default_provider = ProviderKind::from_str("opencode");
        let mut config = Config::default();
        config
            .providers
            .commands
            .get_mut("opencode")
            .expect("opencode provider")
            .command = "true".to_string();
        let (worker_tx, worker_rx) = mpsc::channel();

        run_create_agent_job(
            CreateAgentRequest::Starting {
                project,
                custom_name: Some("Notes".to_string()),
                focus_on_ready: true,
                initial_prompt: None,
            },
            paths.clone(),
            config,
            Vec::new(),
            worker_tx,
            (80, 24),
            crate::model::AgentRole::Worker,
        );

        loop {
            match worker_rx.recv().expect("worker event") {
                WorkerEvent::AgentLaunchReady(data) => {
                    let session = &data.request.session;
                    assert!(session.is_starting());
                    assert_eq!(session.project_id, STARTING_PROJECT_ID);
                    assert_eq!(session.title.as_deref(), Some("Notes"));
                    assert_eq!(session.branch_name, "Notes");
                    let workspace = Path::new(&session.worktree_path);
                    assert!(workspace.starts_with(paths.starting_root()));
                    assert!(workspace.is_dir());
                    match &data.request.kind {
                        AgentLaunchKind::Create { status_message, .. } => {
                            assert!(
                                status_message
                                    .contains("Created opencode starting agent \"Notes\"")
                            );
                        }
                        _ => panic!("expected create launch"),
                    }
                    break;
                }
                WorkerEvent::CreateAgentProgress(_) => {}
                _ => panic!("expected agent launch ready event"),
            }
        }
    }

    #[test]
    fn starting_create_failure_before_launch_keeps_the_folder_empty_or_removed() {
        let tmp = tempdir().expect("tempdir");
        let paths = test_paths(tmp.path());
        let mut project = test_project(tmp.path());
        project.id = STARTING_PROJECT_ID.to_string();
        project.name = STARTING_PROJECT_NAME.to_string();
        project.path = paths.starting_root().to_string_lossy().to_string();
        project.default_provider = ProviderKind::from_str("opencode");
        let mut config = Config::default();
        config
            .providers
            .commands
            .get_mut("opencode")
            .expect("opencode provider")
            .command = "definitely-missing-provider-command".to_string();
        let (worker_tx, worker_rx) = mpsc::channel();

        run_create_agent_job(
            CreateAgentRequest::Starting {
                project,
                custom_name: Some("missing-provider".to_string()),
                focus_on_ready: true,
                initial_prompt: None,
            },
            paths.clone(),
            config,
            Vec::new(),
            worker_tx,
            (80, 24),
            crate::model::AgentRole::Worker,
        );

        loop {
            match worker_rx.recv().expect("worker event") {
                WorkerEvent::CreateAgentFailed(_) => break,
                WorkerEvent::CreateAgentProgress(_) => {}
                _ => panic!("expected create failure"),
            }
        }
        let starting_root = paths.starting_root();
        let leftovers = std::fs::read_dir(&starting_root)
            .map(|entries| entries.filter_map(Result::ok).collect::<Vec<_>>())
            .unwrap_or_default();
        assert!(
            leftovers.is_empty(),
            "failed creates before launch must not leave a non-empty starting folder behind"
        );
    }

    #[test]
    fn starting_orchestrator_create_job_writes_contract_to_agents_md() {
        let tmp = tempdir().expect("tempdir");
        let paths = test_paths(tmp.path());
        let mut project = test_project(tmp.path());
        project.id = STARTING_PROJECT_ID.to_string();
        project.name = STARTING_PROJECT_NAME.to_string();
        project.path = paths.starting_root().to_string_lossy().to_string();
        project.default_provider = ProviderKind::from_str("opencode");
        let mut config = Config::default();
        config.orchestration.orchestrator_mode = "build".to_string();
        config
            .providers
            .commands
            .get_mut("opencode")
            .expect("opencode provider")
            .command = "true".to_string();
        let (worker_tx, worker_rx) = mpsc::channel();

        run_create_agent_job(
            CreateAgentRequest::Starting {
                project,
                custom_name: Some("add-address-field".to_string()),
                focus_on_ready: true,
                initial_prompt: None,
            },
            paths,
            config,
            Vec::new(),
            worker_tx,
            (80, 24),
            crate::model::AgentRole::Worker,
        );

        loop {
            match worker_rx.recv().expect("worker event") {
                WorkerEvent::AgentLaunchReady(data) => {
                    let session = &data.request.session;
                    assert!(
                        session.role.is_orchestrator(),
                        "the create job must force the orchestrator role for Starting Point"
                    );
                    assert_eq!(session.launch_mode.as_deref(), Some("build"));
                    assert!(
                        data.request
                            .env
                            .contains(&("YVO_AGENT_ROLE".to_string(), "orchestrator".to_string()))
                    );
                    let workspace = Path::new(&session.worktree_path);
                    let instructions_path =
                        workspace.join(super::super::control::STARTING_INSTRUCTIONS_FILE);
                    assert!(instructions_path.is_file());
                    assert!(
                        !workspace.join("CLAUDE.md").exists(),
                        "Claude now loads AGENTS.md, so no CLAUDE.md should be written"
                    );
                    let instructions =
                        std::fs::read_to_string(&instructions_path).expect("instructions file");
                    assert!(instructions.contains("You are the orchestrator"));
                    assert!(instructions.contains("no git repository"));
                    assert!(instructions.contains("--repo"));
                    assert!(
                        instructions
                            .contains("do not treat this starting folder as a code worktree")
                    );
                    assert!(instructions.contains("You may write mission notes"));
                    assert!(
                        instructions.contains("only file here at launch"),
                        "instructions should describe the generated AGENTS.md instead of an empty folder"
                    );
                    assert!(
                        instructions.contains("do not spend time inspecting"),
                        "the contract should explicitly skip scanning the new starting folder"
                    );
                    match &data.request.kind {
                        AgentLaunchKind::Create { handoff_prompt, .. } => {
                            assert!(
                                handoff_prompt.is_none(),
                                "starting agents receive the contract from AGENTS.md, not a startup prompt turn"
                            );
                            let args = launch_args_for_request(&data.request);
                            assert!(
                                args.is_empty(),
                                "stock OpenCode must launch bare without a startup prompt"
                            );
                            assert!(
                                initial_prompt_args_for_request(&data.request).is_none(),
                                "stock OpenCode must not pass --prompt before its configured agents load"
                            );
                        }
                        _ => panic!("expected create launch"),
                    }
                    break;
                }
                WorkerEvent::CreateAgentProgress(_) => {}
                _ => panic!("expected agent launch ready event"),
            }
        }
    }

    #[test]
    fn starting_create_job_macro_prompt_delivery_follows_provider_initial_prompt_support() {
        for (provider_name, initial_prompt, expected_launch_prompt) in [
            (
                "codex",
                Some("line one\nline two"),
                Some("line one\nline two"),
            ),
            ("opencode", Some("run the planning skill"), None),
            ("codex", None, None),
        ] {
            let tmp = tempdir().expect("tempdir");
            let paths = test_paths(tmp.path());
            let mut project = test_project(tmp.path());
            project.id = STARTING_PROJECT_ID.to_string();
            project.name = STARTING_PROJECT_NAME.to_string();
            project.path = paths.starting_root().to_string_lossy().to_string();
            project.default_provider = ProviderKind::from_str(provider_name);
            let mut config = Config::default();
            config
                .providers
                .commands
                .get_mut(provider_name)
                .expect("provider")
                .command = "true".to_string();
            let (worker_tx, worker_rx) = mpsc::channel();

            run_create_agent_job(
                CreateAgentRequest::Starting {
                    project,
                    custom_name: Some("Plan".to_string()),
                    focus_on_ready: true,
                    initial_prompt: initial_prompt.map(str::to_string),
                },
                paths,
                config,
                Vec::new(),
                worker_tx,
                (80, 24),
                crate::model::AgentRole::Orchestrator,
            );

            let data = receive_launch_ready(&worker_rx);
            let AgentLaunchKind::Create { handoff_prompt, .. } = &data.request.kind else {
                panic!("expected create launch");
            };
            assert_eq!(
                handoff_prompt.as_deref(),
                expected_launch_prompt,
                "provider {provider_name} initial_prompt={initial_prompt:?}"
            );
            match expected_launch_prompt {
                Some(prompt) => {
                    assert_eq!(
                        launch_args_for_request(&data.request),
                        [prompt],
                        "provider initial_prompt_args should carry the macro prompt"
                    );
                    assert!(initial_prompt_args_for_request(&data.request).is_some());
                }
                None => {
                    assert!(
                        launch_args_for_request(&data.request).is_empty(),
                        "provider {provider_name} must not receive an initial prompt"
                    );
                    assert!(initial_prompt_args_for_request(&data.request).is_none());
                }
            }
        }
    }

    #[test]
    fn project_orchestrator_create_job_still_uses_contract_prompt() {
        let tmp = tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).expect("repo dir");
        init_repo_with_branch(&repo, "backup");
        let paths = test_paths(tmp.path());
        let project = test_project(&repo);
        let mut config = Config::default();
        config
            .providers
            .commands
            .get_mut("codex")
            .expect("codex provider")
            .command = "true".to_string();
        let (worker_tx, worker_rx) = mpsc::channel();

        run_create_agent_job(
            CreateAgentRequest::NewProject {
                project,
                custom_name: Some("project-orch".to_string()),
                use_existing_branch: false,
                pull_before_create: false,
            },
            paths,
            config,
            Vec::new(),
            worker_tx,
            (80, 24),
            crate::model::AgentRole::Orchestrator,
        );

        loop {
            match worker_rx.recv().expect("worker event") {
                WorkerEvent::AgentLaunchReady(data) => {
                    assert!(data.request.session.role.is_orchestrator());
                    let workspace = Path::new(&data.request.session.worktree_path);
                    assert!(
                        !workspace
                            .join(super::super::control::STARTING_INSTRUCTIONS_FILE)
                            .exists(),
                        "project worktrees must not receive Starting Point instructions"
                    );
                    match &data.request.kind {
                        AgentLaunchKind::Create { handoff_prompt, .. } => {
                            let prompt = handoff_prompt.as_deref().expect("contract prompt");
                            assert!(prompt.contains("You are the orchestrator"));
                            assert!(!prompt.contains("Starting Point mission"));
                        }
                        _ => panic!("expected create launch"),
                    }
                    break;
                }
                WorkerEvent::CreateAgentProgress(_) => {}
                _ => panic!("expected agent launch ready event"),
            }
        }
    }

    #[test]
    fn starting_conversion_into_new_project_initializes_repo_and_repoints_session() {
        let tmp = tempdir().expect("tempdir");
        let destination_tmp = tempdir().expect("destination tempdir");
        let paths = test_paths(tmp.path());
        let starting = tmp.path().join("starting").join("ad-hoc");
        std::fs::create_dir_all(&starting).expect("starting dir");
        std::fs::write(starting.join("note.txt"), "from starting\n").expect("starting file");
        std::fs::write(
            starting.join(super::super::control::STARTING_INSTRUCTIONS_FILE),
            "starting orchestrator contract\n",
        )
        .expect("starting instructions");
        let destination = destination_tmp.path().join("new-project");

        let mut session = test_session(&starting);
        session.project_id = STARTING_PROJECT_ID.to_string();
        session.project_path = None;
        session.branch_name = "ad-hoc".to_string();
        let (tx, rx) = mpsc::channel();
        run_starting_conversion_job(
            StartingConversionRequest {
                session,
                target: StartingConversionTarget::NewProject {
                    destination: destination.clone(),
                },
            },
            paths.clone(),
            Config::default(),
            tx,
        );

        let outcome = loop {
            match rx.recv().expect("worker event") {
                WorkerEvent::StartingConversionCompleted { result } => {
                    break (*result).expect("conversion succeeds");
                }
                WorkerEvent::CreateAgentProgress(_) => continue,
                _ => panic!("unexpected event"),
            }
        };

        let project = outcome.new_project.expect("new project");
        assert_eq!(project.path, destination.to_string_lossy());
        assert_eq!(project.leading_branch.as_deref(), Some("main"));
        assert!(destination.join(".git").exists());
        assert_eq!(git::current_branch(&destination).unwrap(), "main");
        assert!(!git::head_commit(&destination).unwrap().is_empty());

        assert_eq!(outcome.session.project_id, project.id);
        assert_eq!(outcome.session.source_branch, "main");
        let worktree = Path::new(&outcome.session.worktree_path);
        assert!(worktree.starts_with(&paths.worktrees_root));
        assert_eq!(
            std::fs::read_to_string(worktree.join("note.txt")).expect("converted file"),
            "from starting\n"
        );
        assert!(
            !worktree
                .join(super::super::control::STARTING_INSTRUCTIONS_FILE)
                .exists(),
            "promoted project worktrees must not inherit the Starting Point AGENTS.md"
        );
        assert!(
            !destination
                .join(super::super::control::STARTING_INSTRUCTIONS_FILE)
                .exists(),
            "promoted project history must not commit the Starting Point AGENTS.md"
        );
        assert_eq!(
            std::fs::read_to_string(starting.join("note.txt")).expect("backup file"),
            "from starting\n"
        );
        assert!(
            starting
                .join(super::super::control::STARTING_INSTRUCTIONS_FILE)
                .is_file(),
            "the starting folder backup keeps its generated AGENTS.md"
        );
        assert!(outcome.status_message.contains("Promoted starting agent"));
    }

    fn init_repo_with_branch(repo: &Path, branch: &str) {
        run_git(repo, &["init", "-b", "main"]);
        run_git(repo, &["config", "user.name", "test"]);
        run_git(repo, &["config", "user.email", "t@t"]);
        run_git(repo, &["commit", "--allow-empty", "-m", "init"]);
        run_git(repo, &["branch", branch]);
    }

    #[test]
    fn existing_branch_confirm_uses_selectable_managed_worktree() {
        let tmp = tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).expect("repo dir");
        init_repo_with_branch(&repo, "reuse-me");
        let paths = test_paths(tmp.path());
        let worktree_path = paths.worktrees_root.join("demo").join("reuse-me");
        run_git(
            &repo,
            &[
                "worktree",
                "add",
                worktree_path.to_str().unwrap(),
                "reuse-me",
            ],
        );
        let project = test_project(&repo);

        let request = existing_worktree_request_for_branch(&project, &paths, &[], "reuse-me")
            .expect("existing worktree request");

        match request {
            CreateAgentRequest::ExistingManagedWorktree {
                worktree_path: selected_path,
                branch_name,
                custom_name,
                ..
            } => {
                assert_eq!(selected_path, worktree_path.canonicalize().unwrap());
                assert_eq!(branch_name, "reuse-me");
                assert_eq!(custom_name.as_deref(), Some("reuse-me"));
            }
            other => panic!("expected managed worktree request, got {other:?}"),
        }
    }

    #[test]
    fn existing_branch_confirm_preserves_branch_name_for_external_worktree() {
        let tmp = tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).expect("repo dir");
        init_repo_with_branch(&repo, "feature");
        let paths = test_paths(tmp.path());
        let worktree_path = tmp.path().join("repo-copy");
        run_git(
            &repo,
            &[
                "worktree",
                "add",
                worktree_path.to_str().unwrap(),
                "feature",
            ],
        );
        let project = test_project(&repo);

        let request = existing_worktree_request_for_branch(&project, &paths, &[], "feature")
            .expect("existing worktree request");

        match request {
            CreateAgentRequest::ForkExternalWorktree {
                source_worktree_path,
                source_label,
                source_branch,
                custom_name,
                ..
            } => {
                assert_eq!(source_worktree_path, worktree_path.canonicalize().unwrap());
                assert_eq!(source_label, "repo-copy");
                assert_eq!(source_branch, "feature");
                assert_eq!(custom_name.as_deref(), Some("feature"));
            }
            other => panic!("expected external worktree request, got {other:?}"),
        }
    }

    #[test]
    fn existing_branch_confirm_ignores_worktree_that_already_has_agent() {
        let tmp = tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).expect("repo dir");
        init_repo_with_branch(&repo, "reuse-me");
        let paths = test_paths(tmp.path());
        let worktree_path = paths.worktrees_root.join("demo").join("reuse-me");
        run_git(
            &repo,
            &[
                "worktree",
                "add",
                worktree_path.to_str().unwrap(),
                "reuse-me",
            ],
        );
        let project = test_project(&repo);
        let sessions = vec![test_session(&worktree_path)];

        assert!(
            existing_worktree_request_for_branch(&project, &paths, &sessions, "reuse-me").is_none()
        );
    }

    #[test]
    fn launch_job_fails_before_pty_when_provider_command_is_missing() {
        let tmp = tempdir().expect("tempdir");
        let (worker_tx, worker_rx) = mpsc::channel();
        let request = AgentLaunchRequest {
            session: test_session(tmp.path()),
            provider_config: ProviderCommandConfig {
                command: "definitely-missing-provider-command".to_string(),
                args: vec!["--ignored".to_string()],
                ..Default::default()
            },
            provider_session_id: None,
            resume: false,
            fork_provider_session: false,
            pty_size: (24, 80),
            scrollback_lines: 1_000,
            env: Vec::new(),
            source_pr: None,
            kind: AgentLaunchKind::Reconnect {
                status_message: "reconnect".to_string(),
                focus: true,
            },
        };

        run_agent_launch_job(request, worker_tx);

        match worker_rx.recv().expect("worker event") {
            WorkerEvent::AgentLaunchFailed(data) => {
                assert!(data.message.contains("definitely-missing-provider-command"));
                assert!(data.message.contains("not found on PATH"));
            }
            _ => panic!("expected launch failure"),
        }
        assert!(worker_rx.try_recv().is_err());
    }

    #[test]
    fn fork_launch_uses_source_provider_session_id_and_fork_args() {
        let tmp = tempdir().expect("tempdir");
        let request = AgentLaunchRequest {
            session: test_session(tmp.path()),
            provider_config: ProviderCommandConfig {
                command: "opencode".to_string(),
                args: vec!["--model".to_string(), "provider/model".to_string()],
                fork_args: Some(vec![
                    "--session".to_string(),
                    "{provider_session_id}".to_string(),
                    "--fork".to_string(),
                ]),
                ..Default::default()
            },
            provider_session_id: Some("ses_source".to_string()),
            resume: false,
            fork_provider_session: true,
            pty_size: (24, 80),
            scrollback_lines: 1_000,
            env: Vec::new(),
            source_pr: None,
            kind: AgentLaunchKind::Reconnect {
                status_message: "reconnect".to_string(),
                focus: true,
            },
        };

        assert_eq!(
            launch_args_for_request(&request),
            [
                "--model",
                "provider/model",
                "--session",
                "ses_source",
                "--fork"
            ]
        );
    }

    #[test]
    fn fork_worker_launches_with_source_provider_context() {
        let tmp = tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).expect("repo dir");
        init_repo_with_branch(&repo, "source-agent");
        let paths = test_paths(tmp.path());
        let project = test_project(&repo);
        let mut source_session = test_session(&repo);
        source_session.provider = ProviderKind::from_str("opencode");
        source_session.branch_name = "source-agent".to_string();
        source_session.title = Some("Source agent".to_string());
        source_session.launch_mode = Some("build".to_string());
        source_session
            .provider_session_ids
            .insert("opencode".to_string(), "ses_source".to_string());
        let mut config = Config::default();
        config
            .providers
            .commands
            .get_mut("opencode")
            .expect("opencode provider")
            .command = "true".to_string();
        let (worker_tx, worker_rx) = mpsc::channel();

        run_create_agent_job(
            CreateAgentRequest::ForkSession {
                project,
                source_session: Box::new(source_session.clone()),
                source_label: "Source agent".to_string(),
                custom_name: Some("forked-agent".to_string()),
            },
            paths,
            config,
            vec![source_session],
            worker_tx,
            (80, 24),
            crate::model::AgentRole::Worker,
        );

        loop {
            match worker_rx.recv().expect("worker event") {
                WorkerEvent::AgentLaunchReady(data) => {
                    assert!(data.request.fork_provider_session);
                    assert_eq!(
                        data.request.provider_session_id.as_deref(),
                        Some("ses_source")
                    );
                    assert_eq!(data.request.session.title, None);
                    assert_eq!(data.request.session.launch_mode.as_deref(), Some("build"));
                    assert_eq!(
                        launch_args_for_request(&data.request),
                        ["--session", "ses_source", "--fork"]
                    );
                    break;
                }
                WorkerEvent::CreateAgentProgress(_) => {}
                _ => panic!("expected agent launch ready event"),
            }
        }
    }

    #[test]
    fn agent_exit_status_message_caps_long_provider_output() {
        let long_output = "x".repeat(200);

        let message = agent_exit_status_message(Some(false), true, &long_output, "r");

        assert!(message.contains("Output: "));
        assert!(message.contains("…"));
        assert!(message.contains("Full output was written to the logs."));
        assert!(
            !message.contains(&long_output),
            "status should not embed the full provider output"
        );
    }

    #[test]
    fn agent_exit_status_message_concats_short_provider_output() {
        let message = agent_exit_status_message(Some(false), true, "first\nsecond", "r");

        assert!(message.contains("Output: first second."));
        assert!(!message.contains('|'));
        assert!(!message.contains("Full output was written"));
    }

    #[test]
    fn fork_worker_requires_name_from_prompt() {
        let tmp = tempdir().expect("tempdir");
        let paths = YvoPaths {
            config_path: tmp.path().join("config.toml"),
            sessions_db_path: tmp.path().join("sessions.sqlite3"),
            worktrees_root: tmp.path().join("worktrees"),
            control_socket_path: tmp.path().to_path_buf().join("yvo.sock"),
            lock_path: tmp.path().join("yvo.lock"),
            root: tmp.path().to_path_buf(),
        };
        let project = Project {
            id: "project-1".to_string(),
            name: "demo".to_string(),
            path: tmp.path().to_string_lossy().to_string(),
            explicit_default_provider: None,
            default_provider: ProviderKind::from_str("codex"),
            leading_branch: Some("main".to_string()),
            auto_reopen_agents: None,
            startup_command: None,
            env: Default::default(),
            current_branch: "main".to_string(),
            branch_status: ProjectBranchStatus::Unknown,
            path_missing: false,
        };
        let now = Utc::now();
        let source_session = AgentSession {
            id: "session-1".to_string(),
            project_id: project.id.clone(),
            project_path: Some(project.path.clone()),
            provider: ProviderKind::from_str("codex"),
            source_branch: "main".to_string(),
            branch_name: "agent-branch".to_string(),
            worktree_path: tmp.path().join("source").to_string_lossy().to_string(),
            title: None,
            role: crate::model::AgentRole::Worker,
            launch_mode: None,
            started_providers: Vec::new(),
            provider_session_ids: Default::default(),
            desired_running: false,
            auto_reopen_enabled: true,
            status: SessionStatus::Active,
            group_id: None,
            parent_session_id: None,
            created_at: now,
            updated_at: now,
        };
        let (worker_tx, worker_rx) = mpsc::channel();

        run_create_agent_job(
            CreateAgentRequest::ForkSession {
                project,
                source_session: Box::new(source_session.clone()),
                source_label: "agent-branch".to_string(),
                custom_name: None,
            },
            paths,
            Config::default(),
            vec![source_session],
            worker_tx,
            (80, 24),
            crate::model::AgentRole::Worker,
        );

        match worker_rx.recv().expect("worker event") {
            WorkerEvent::CreateAgentFailed(message) => {
                assert_eq!(message, "Forking an agent requires choosing a name first.");
            }
            _ => panic!("expected missing-name failure"),
        }
        assert!(worker_rx.try_recv().is_err());
    }

    #[test]
    fn fresh_worker_reports_pre_create_pull_failure_before_worktree_creation() {
        let tmp = tempdir().expect("tempdir");
        let paths = YvoPaths {
            config_path: tmp.path().join("config.toml"),
            sessions_db_path: tmp.path().join("sessions.sqlite3"),
            worktrees_root: tmp.path().join("worktrees"),
            control_socket_path: tmp.path().to_path_buf().join("yvo.sock"),
            lock_path: tmp.path().join("yvo.lock"),
            root: tmp.path().to_path_buf(),
        };
        let project = Project {
            id: "project-1".to_string(),
            name: "demo".to_string(),
            path: tmp.path().join("not-a-repo").to_string_lossy().to_string(),
            explicit_default_provider: None,
            default_provider: ProviderKind::from_str("codex"),
            leading_branch: Some("main".to_string()),
            auto_reopen_agents: None,
            startup_command: None,
            env: Default::default(),
            current_branch: "main".to_string(),
            branch_status: ProjectBranchStatus::Unknown,
            path_missing: false,
        };
        let (worker_tx, worker_rx) = mpsc::channel();

        run_create_agent_job(
            CreateAgentRequest::NewProject {
                project,
                custom_name: Some("agent-branch".to_string()),
                use_existing_branch: false,
                pull_before_create: true,
            },
            paths,
            Config::default(),
            Vec::new(),
            worker_tx,
            (80, 24),
            crate::model::AgentRole::Worker,
        );

        match worker_rx.recv().expect("worker event") {
            WorkerEvent::CreateAgentProgress(message) => {
                assert_eq!(
                    message,
                    "Pulling latest changes for project \"demo\" before creating the agent..."
                );
            }
            _ => panic!("expected pre-create pull progress"),
        }
        match worker_rx.recv().expect("worker event") {
            WorkerEvent::CreateAgentFailed(message) => {
                assert!(message.contains(
                    "Failed to pull latest changes for project \"demo\" before creating the agent"
                ));
            }
            _ => panic!("expected pre-create pull failure"),
        }
        assert!(worker_rx.try_recv().is_err());
    }

    #[test]
    fn create_worker_refuses_provider_not_in_config() {
        // A project pinned to a provider that isn't configured (the state a
        // project is left in after a default like Gemini is retired and its
        // stock block pruned). yvo must refuse rather than spawn a bare command
        // from PATH, and must point the user at config.
        let repo = tempdir().expect("repo tempdir");
        run_git(repo.path(), &["init", "-b", "main"]);
        run_git(repo.path(), &["config", "user.email", "test@example.com"]);
        run_git(repo.path(), &["config", "user.name", "Test"]);
        std::fs::write(repo.path().join("README.md"), "hi").expect("seed file");
        run_git(repo.path(), &["add", "."]);
        run_git(repo.path(), &["commit", "-m", "init"]);

        let work = tempdir().expect("work tempdir");
        let paths = YvoPaths {
            config_path: work.path().join("config.toml"),
            sessions_db_path: work.path().join("sessions.sqlite3"),
            worktrees_root: work.path().join("worktrees"),
            control_socket_path: work.path().to_path_buf().join("yvo.sock"),
            lock_path: work.path().join("yvo.lock"),
            root: work.path().to_path_buf(),
        };
        std::fs::create_dir_all(&paths.worktrees_root).expect("worktrees root");

        let project = Project {
            id: "project-1".to_string(),
            name: "demo".to_string(),
            path: repo.path().to_string_lossy().to_string(),
            explicit_default_provider: None,
            default_provider: ProviderKind::from_str("no-such-provider"),
            leading_branch: Some("main".to_string()),
            auto_reopen_agents: None,
            startup_command: None,
            env: Default::default(),
            current_branch: "main".to_string(),
            branch_status: ProjectBranchStatus::Unknown,
            path_missing: false,
        };

        let config = Config::default();
        assert!(
            config.providers.get("no-such-provider").is_none(),
            "precondition: the pinned provider must be unconfigured"
        );

        let (worker_tx, worker_rx) = mpsc::channel();
        run_create_agent_job(
            CreateAgentRequest::NewProject {
                project,
                custom_name: Some("agent-branch".to_string()),
                use_existing_branch: false,
                pull_before_create: false,
            },
            paths,
            config,
            Vec::new(),
            worker_tx,
            (80, 24),
            crate::model::AgentRole::Worker,
        );

        let mut failure = None;
        loop {
            match worker_rx.recv() {
                Ok(WorkerEvent::CreateAgentFailed(message)) => {
                    failure = Some(message);
                    break;
                }
                Ok(_) => continue,
                Err(_) => break,
            }
        }
        let message = failure.expect("expected a create failure for the unconfigured provider");
        assert!(
            message.contains("no-such-provider"),
            "failure should name the provider, got: {message}"
        );
        assert!(
            message.contains("config.toml"),
            "failure should point the user at config, got: {message}"
        );
    }

    #[test]
    fn checkout_project_default_branch_inspection_uses_stored_leading_branch() {
        let repo = tempdir().expect("repo tempdir");
        run_git(repo.path(), &["init", "-b", "trunk"]);
        run_git(repo.path(), &["config", "user.name", "test"]);
        run_git(repo.path(), &["config", "user.email", "t@t"]);
        run_git(repo.path(), &["commit", "--allow-empty", "-m", "init"]);
        run_git(repo.path(), &["switch", "-c", "feature"]);

        let project = Project {
            id: "project-1".to_string(),
            name: "demo".to_string(),
            path: repo.path().to_string_lossy().to_string(),
            explicit_default_provider: None,
            default_provider: ProviderKind::from_str("codex"),
            leading_branch: Some("trunk".to_string()),
            auto_reopen_agents: None,
            startup_command: None,
            env: Default::default(),
            current_branch: "feature".to_string(),
            branch_status: ProjectBranchStatus::NotLeading,
            path_missing: false,
        };
        let (worker_tx, worker_rx) = mpsc::channel();

        run_checkout_project_default_branch_inspection_job(project, worker_tx);

        match worker_rx.recv().expect("worker event") {
            WorkerEvent::CheckoutProjectDefaultBranchInspected { result, .. } => {
                let (current_branch, warning_kind) = result.expect("inspection");
                assert_eq!(current_branch, "feature");
                assert!(matches!(
                    warning_kind,
                    Some(BranchWarningKind::Known { default_branch }) if default_branch == "trunk"
                ));
            }
            _ => panic!("expected checkout inspection event"),
        }
    }

    #[test]
    fn gh_repo_arg_uses_owner_repo_for_github_dot_com() {
        assert_eq!(gh_repo_arg("github.com", "owner/repo"), "owner/repo");
        assert_eq!(gh_repo_arg("", "owner/repo"), "owner/repo");
    }

    #[test]
    fn gh_repo_arg_includes_host_for_enterprise() {
        assert_eq!(
            gh_repo_arg("github.example.com", "owner/repo"),
            "github.example.com/owner/repo"
        );
    }

    #[test]
    fn pull_request_url_defaults_empty_host_to_github_dot_com() {
        assert_eq!(
            pull_request_url("", "owner/repo", 12),
            "https://github.com/owner/repo/pull/12"
        );
    }

    fn pr_test_entry(worktree: &Path) -> PrSyncEntry {
        PrSyncEntry {
            session_id: "session-1".to_string(),
            branch_name: "feature".to_string(),
            worktree_path: worktree.to_string_lossy().to_string(),
            known_pr: None,
            agent_exited: false,
        }
    }

    fn write_fake_gh(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("gh");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("fake gh");
        let mut perms = std::fs::metadata(&path)
            .expect("fake gh metadata")
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).expect("fake gh permissions");
        path
    }

    fn init_pr_repo_with_remote(dir: &Path, remote: &str) {
        run_git(dir, &["init", "-b", "main"]);
        run_git(dir, &["remote", "add", "origin", remote]);
    }

    fn init_pr_repo(dir: &Path) {
        init_pr_repo_with_remote(dir, "git@github.com:owner/repo.git");
    }

    #[test]
    fn pr_lookup_found_parses_stack_fields() {
        let tmp = tempdir().expect("tempdir");
        init_pr_repo(tmp.path());
        let gh = write_fake_gh(
            tmp.path(),
            r#"cat <<'JSON'
[{"number":42,"state":"OPEN","title":"Demo","url":"https://github.com/owner/repo/pull/42","isDraft":true,"headRefName":"feature","baseRefName":"feature-a"}]
JSON"#,
        );
        let entry = pr_test_entry(tmp.path());

        match check_pr_for_entry_with_gh(&entry, &gh) {
            PrLookup::Found(pr) => {
                assert_eq!(pr.number, 42);
                assert!(pr.is_draft);
                assert_eq!(pr.head_ref, "feature");
                assert_eq!(pr.base_ref, "feature-a");
            }
            other => panic!("expected Found, got {other:?}"),
        }
    }

    #[test]
    fn pr_lookup_resolves_an_ssh_scheme_origin() {
        // A scheme-qualified SSH origin used to parse as no GitHub remote at
        // all, so the poller returned Unavailable and no PR banner appeared.
        let tmp = tempdir().expect("tempdir");
        init_pr_repo_with_remote(tmp.path(), "ssh://git@github.com:2222/owner/repo.git");
        let gh = write_fake_gh(
            tmp.path(),
            r#"cat <<'JSON'
[{"number":42,"state":"OPEN","title":"Demo","url":"https://github.com/owner/repo/pull/42","isDraft":false,"headRefName":"feature","baseRefName":"main"}]
JSON"#,
        );
        let entry = pr_test_entry(tmp.path());

        match check_pr_for_entry_with_gh(&entry, &gh) {
            PrLookup::Found(pr) => {
                assert_eq!(pr.number, 42);
                assert_eq!(pr.host, "github.com");
                assert_eq!(pr.owner_repo, "owner/repo");
            }
            other => panic!("expected Found, got {other:?}"),
        }
    }

    #[test]
    fn pr_lookup_not_found_is_distinct_from_failure() {
        let tmp = tempdir().expect("tempdir");
        init_pr_repo(tmp.path());
        let gh = write_fake_gh(tmp.path(), "echo '[]'");
        let entry = pr_test_entry(tmp.path());

        match check_pr_for_entry_with_gh(&entry, &gh) {
            PrLookup::NotFound { branch, .. } => assert_eq!(branch, "feature"),
            other => panic!("expected NotFound, got {other:?}"),
        }
    }

    #[test]
    fn pr_lookup_failure_keeps_known_pr() {
        let tmp = tempdir().expect("tempdir");
        init_pr_repo(tmp.path());
        let gh = write_fake_gh(tmp.path(), "echo 'HTTP 401: Bad credentials' >&2; exit 1");
        let mut entry = pr_test_entry(tmp.path());
        entry.known_pr = Some(crate::model::PrInfo {
            number: 7,
            state: PrState::Open,
            title: "Known".to_string(),
            host: "github.com".to_string(),
            owner_repo: "owner/repo".to_string(),
            url: "https://github.com/owner/repo/pull/7".to_string(),
            is_draft: false,
            head_ref: "feature".to_string(),
            base_ref: "main".to_string(),
            head_repo: String::new(),
        });

        match check_pr_for_entry_with_gh(&entry, &gh) {
            PrLookup::Found(pr) => assert_eq!(pr.number, 7),
            other => panic!("expected known PR to survive, got {other:?}"),
        }
    }

    #[test]
    fn parse_pr_json_object_uses_gh_url_when_present() {
        let pr = parse_pr_json_object(
            r#"{"number":42,"state":"OPEN","title":"Demo","url":"https://github.com/owner/repo/pull/42"}"#,
            "github.com",
            "owner/repo",
        )
        .expect("pr");

        assert_eq!(pr.number, 42);
        assert_eq!(pr.state, PrState::Open);
        assert_eq!(pr.url, "https://github.com/owner/repo/pull/42");
    }

    #[test]
    fn parse_pr_json_object_falls_back_to_host_url() {
        let pr = parse_pr_json_object(
            r#"{"number":42,"state":"MERGED","title":"Demo"}"#,
            "github.example.com",
            "owner/repo",
        )
        .expect("pr");

        assert_eq!(pr.state, PrState::Merged);
        assert_eq!(pr.url, "https://github.example.com/owner/repo/pull/42");
    }

    #[test]
    fn parse_pr_json_object_reads_stack_and_draft_fields() {
        let pr = parse_pr_json_object(
            r#"{
                "number": 42,
                "state": "OPEN",
                "title": "Demo",
                "isDraft": true,
                "headRefName": "feature-b",
                "baseRefName": "feature-a"
            }"#,
            "github.com",
            "owner/repo",
        )
        .expect("pr");

        assert!(pr.is_draft);
        assert_eq!(pr.head_ref, "feature-b");
        assert_eq!(pr.base_ref, "feature-a");
    }

    #[test]
    fn missing_pr_errors_are_classified_without_treating_auth_failures_as_missing() {
        assert!(looks_like_missing_pr(
            "GraphQL: Could not resolve to a PullRequest with the number of 42."
        ));
        assert!(looks_like_missing_pr("no pull requests found for branch"));
        assert!(!looks_like_missing_pr(
            "HTTP 401: Bad credentials (https://api.github.com/graphql)"
        ));
    }

    #[test]
    fn delegation_launch_mode_defaults_to_build_when_configured() {
        let cfg = ProviderCommandConfig {
            command: "opencode".to_string(),
            launch_modes: crate::config::ProvidersConfig::default()
                .get("opencode")
                .expect("opencode")
                .launch_modes
                .clone(),
            ..Default::default()
        };

        assert_eq!(
            resolve_delegation_launch_mode("opencode", &cfg, None, "build").unwrap(),
            Some("build".to_string())
        );
    }

    #[test]
    fn delegation_launch_mode_requires_explicit_modes_to_exist() {
        let cfg = ProviderCommandConfig {
            command: "custom".to_string(),
            launch_modes: std::collections::BTreeMap::from([(
                "build".to_string(),
                vec!["--build".to_string()],
            )]),
            ..Default::default()
        };

        let error =
            resolve_delegation_launch_mode("custom", &cfg, Some("plan"), "build").unwrap_err();
        assert!(error.contains("Launch mode \"plan\" is not configured"));
        assert!(error.contains("build"));
        assert_eq!(
            resolve_delegation_launch_mode("custom", &cfg, Some("none"), "build").unwrap(),
            None
        );
        assert_eq!(
            resolve_delegation_launch_mode("custom", &cfg, None, "missing").unwrap(),
            None,
            "a missing configured default falls back to plain args"
        );
    }

    #[test]
    fn launch_args_apply_the_session_launch_mode() {
        let tmp = tempdir().expect("tempdir");
        let mut session = test_session(tmp.path());
        session.launch_mode = Some("build".to_string());
        let request = AgentLaunchRequest {
            session,
            provider_config: ProviderCommandConfig {
                command: "opencode".to_string(),
                args: vec!["--model".to_string(), "m".to_string()],
                launch_modes: std::collections::BTreeMap::from([(
                    "build".to_string(),
                    vec!["--agent".to_string(), "build".to_string()],
                )]),
                ..Default::default()
            },
            provider_session_id: None,
            resume: false,
            fork_provider_session: false,
            pty_size: (24, 80),
            scrollback_lines: 1_000,
            env: Vec::new(),
            source_pr: None,
            kind: AgentLaunchKind::Reconnect {
                status_message: "reconnect".to_string(),
                focus: true,
            },
        };

        assert_eq!(
            launch_args_for_request(&request),
            ["--model", "m", "--agent", "build"]
        );
    }

    #[test]
    fn launch_args_deliver_the_initial_prompt_after_base_and_mode_args() {
        let tmp = tempdir().expect("tempdir");
        let mut session = test_session(tmp.path());
        session.launch_mode = Some("build".to_string());
        let request = AgentLaunchRequest {
            session,
            provider_config: ProviderCommandConfig {
                command: "opencode".to_string(),
                args: vec!["--model".to_string(), "m".to_string()],
                launch_modes: std::collections::BTreeMap::from([(
                    "build".to_string(),
                    vec!["--agent".to_string(), "build".to_string()],
                )]),
                initial_prompt_args: Some(vec!["--prompt".to_string(), "{prompt}".to_string()]),
                ..Default::default()
            },
            provider_session_id: None,
            resume: false,
            fork_provider_session: false,
            pty_size: (24, 80),
            scrollback_lines: 1_000,
            env: Vec::new(),
            source_pr: None,
            kind: AgentLaunchKind::Create {
                status_message: "created".to_string(),
                repo_path: tmp.path().to_string_lossy().to_string(),
                owns_worktree: false,
                startup_result: None,
                request_id: None,
                focus_on_ready: true,
                handoff_prompt: Some("You are the orchestrator.\nDo not edit.".to_string()),
                project_added: false,
                delegation_id: None,
            },
        };

        assert_eq!(
            launch_args_for_request(&request),
            [
                "--model",
                "m",
                "--agent",
                "build",
                "--prompt",
                "You are the orchestrator.\nDo not edit.",
            ],
            "launch args preserve prompt newlines because they are not typed into a PTY"
        );
    }

    #[test]
    fn launch_args_skip_the_initial_prompt_when_resuming() {
        let tmp = tempdir().expect("tempdir");
        let request = AgentLaunchRequest {
            session: test_session(tmp.path()),
            provider_config: ProviderCommandConfig {
                command: "opencode".to_string(),
                initial_prompt_args: Some(vec!["--prompt".to_string(), "{prompt}".to_string()]),
                ..Default::default()
            },
            provider_session_id: Some("ses_123".to_string()),
            resume: true,
            fork_provider_session: false,
            pty_size: (24, 80),
            scrollback_lines: 1_000,
            env: Vec::new(),
            source_pr: None,
            kind: AgentLaunchKind::Create {
                status_message: "resumed".to_string(),
                repo_path: tmp.path().to_string_lossy().to_string(),
                owns_worktree: false,
                startup_result: None,
                request_id: None,
                focus_on_ready: true,
                handoff_prompt: Some("contract".to_string()),
                project_added: false,
                delegation_id: None,
            },
        };

        assert!(
            launch_args_for_request(&request).is_empty(),
            "resuming must not replace the provider's resume args with a fresh prompt"
        );
    }

    #[test]
    fn launch_args_skip_the_initial_prompt_when_forking() {
        let tmp = tempdir().expect("tempdir");
        let request = AgentLaunchRequest {
            session: test_session(tmp.path()),
            provider_config: ProviderCommandConfig {
                command: "opencode".to_string(),
                fork_args: Some(vec![
                    "--session".to_string(),
                    "{provider_session_id}".to_string(),
                    "--fork".to_string(),
                ]),
                initial_prompt_args: Some(vec!["--prompt".to_string(), "{prompt}".to_string()]),
                ..Default::default()
            },
            provider_session_id: Some("ses_source".to_string()),
            resume: false,
            fork_provider_session: true,
            pty_size: (24, 80),
            scrollback_lines: 1_000,
            env: Vec::new(),
            source_pr: None,
            kind: AgentLaunchKind::Create {
                status_message: "forked".to_string(),
                repo_path: tmp.path().to_string_lossy().to_string(),
                owns_worktree: false,
                startup_result: None,
                request_id: None,
                focus_on_ready: true,
                handoff_prompt: Some("contract".to_string()),
                project_added: false,
                delegation_id: None,
            },
        };

        assert_eq!(
            launch_args_for_request(&request),
            ["--session", "ses_source", "--fork"],
            "fork launches keep the provider fork args and skip the fresh prompt"
        );
    }

    #[test]
    fn launch_args_skip_the_initial_prompt_without_provider_support() {
        let tmp = tempdir().expect("tempdir");
        let request = AgentLaunchRequest {
            session: test_session(tmp.path()),
            provider_config: ProviderCommandConfig {
                command: "custom-agent".to_string(),
                initial_prompt_args: None,
                ..Default::default()
            },
            provider_session_id: None,
            resume: false,
            fork_provider_session: false,
            pty_size: (24, 80),
            scrollback_lines: 1_000,
            env: Vec::new(),
            source_pr: None,
            kind: AgentLaunchKind::Create {
                status_message: "created".to_string(),
                repo_path: tmp.path().to_string_lossy().to_string(),
                owns_worktree: false,
                startup_result: None,
                request_id: None,
                focus_on_ready: true,
                handoff_prompt: Some("contract".to_string()),
                project_added: false,
                delegation_id: None,
            },
        };

        assert!(launch_args_for_request(&request).is_empty());
    }

    #[test]
    fn pr_state_rank_prefers_open_draft_over_terminal_history() {
        let open = crate::model::PrInfo {
            number: 1,
            state: PrState::Open,
            title: String::new(),
            host: "github.com".to_string(),
            owner_repo: "owner/repo".to_string(),
            url: String::new(),
            is_draft: false,
            head_ref: String::new(),
            base_ref: String::new(),
            head_repo: String::new(),
        };
        let draft = crate::model::PrInfo {
            is_draft: true,
            ..open.clone()
        };
        let merged = crate::model::PrInfo {
            state: PrState::Merged,
            ..open.clone()
        };
        let closed = crate::model::PrInfo {
            state: PrState::Closed,
            ..open
        };
        assert!(draft.state_rank() > merged.state_rank());
        assert!(merged.state_rank() > closed.state_rank());
    }
    fn worker_test_app() -> App {
        use crate::app::test_support::{new_test_app, test_bindings, test_project, test_session};
        let project = test_project("project-1", "demo", "/tmp/demo");
        let session = test_session("session-1", "project-1", "/tmp/worktree");
        let mut app = new_test_app(test_bindings(), vec![project], vec![session]);
        app.rebuild_left_items();
        app.select_left_target(&LeftSelectionTarget::Session("session-1".to_string()));
        app
    }

    fn send_event(app: &mut App, event: WorkerEvent) {
        app.worker_tx.send(event).expect("send worker event");
        app.drain_events();
    }

    #[test]
    fn drain_events_updates_commit_clipboard_and_terminal_progress() {
        let mut app = worker_test_app();
        app.create_agent_in_flight = true;
        send_event(
            &mut app,
            WorkerEvent::CreateAgentProgress("building".to_string()),
        );
        assert_eq!(app.status.tone(), StatusTone::Busy);
        assert!(app.status.message().contains("building"));
        send_event(&mut app, WorkerEvent::CreateAgentFailed("boom".to_string()));
        assert!(!app.create_agent_in_flight);
        assert_eq!(app.status.tone(), StatusTone::Error);
        assert!(app.status.message().contains("boom"));

        app.commit_input = TextInput::new().with_multiline(4);
        app.commit_input.set_overlay("Generating...");
        send_event(
            &mut app,
            WorkerEvent::CommitMessageGenerated("feat: generated".to_string()),
        );
        assert_eq!(app.commit_input.text, "feat: generated");
        assert!(app.commit_input.overlay().is_none());
        assert_eq!(app.input_target, InputTarget::CommitMessage);
        assert_eq!(app.status.tone(), StatusTone::Info);
        send_event(
            &mut app,
            WorkerEvent::CommitMessageFailed("provider error".to_string()),
        );
        assert!(app.status.message().contains("provider error"));
        assert_eq!(app.status.tone(), StatusTone::Error);

        send_event(
            &mut app,
            WorkerEvent::ClipboardCopyCompleted {
                label: "Copied thing.".to_string(),
                result: Ok(()),
            },
        );
        assert_eq!(app.status.tone(), StatusTone::Info);
        assert_eq!(app.status.message(), "Copied thing.");
        send_event(
            &mut app,
            WorkerEvent::ClipboardCopyCompleted {
                label: "Copied thing.".to_string(),
                result: Err("clipboard down".to_string()),
            },
        );
        assert_eq!(app.status.tone(), StatusTone::Error);
        assert!(app.status.message().contains("clipboard down"));

        app.force_pushes_in_flight.insert("session-1".to_string());
        send_event(
            &mut app,
            WorkerEvent::PushCompleted {
                session_id: "session-1".to_string(),
                branch_name: "branch-session-1".to_string(),
                force: true,
                outcome: PushOutcome::Pushed,
            },
        );
        assert!(!app.force_pushes_in_flight.contains("session-1"));
        assert_eq!(app.status.tone(), StatusTone::Info);
        send_event(
            &mut app,
            WorkerEvent::PushCompleted {
                session_id: "session-1".to_string(),
                branch_name: "branch-session-1".to_string(),
                force: false,
                outcome: PushOutcome::NeedsForcePush {
                    remote_ref: "origin/branch-session-1".to_string(),
                },
            },
        );
        assert_eq!(app.status.tone(), StatusTone::Warning);
        assert!(app.status.message().contains("Push blocked"));
        send_event(
            &mut app,
            WorkerEvent::PushCompleted {
                session_id: "session-1".to_string(),
                branch_name: "branch-session-1".to_string(),
                force: false,
                outcome: PushOutcome::Failed("rejected".to_string()),
            },
        );
        assert_eq!(app.status.tone(), StatusTone::Error);
        assert!(app.status.message().contains("rejected"));
    }

    #[test]
    fn drain_events_handles_pull_rebase_and_branch_sync_results() {
        let mut app = worker_test_app();
        app.pulls_in_flight.insert("/tmp/demo".to_string());
        send_event(
            &mut app,
            WorkerEvent::PullCompleted {
                repo_path: "/tmp/demo".to_string(),
                target: PullTarget::Project {
                    project_id: "project-1".to_string(),
                    project_name: "demo".to_string(),
                    leading_branch: Some("main".to_string()),
                },
                result: Ok(Some("feature".to_string())),
            },
        );
        assert!(!app.pulls_in_flight.contains("/tmp/demo"));
        assert_eq!(app.projects[0].current_branch, "feature");
        assert_eq!(
            app.projects[0].branch_status,
            ProjectBranchStatus::NotLeading
        );
        assert!(app.status.message().contains("Refreshed project"));

        app.pulls_in_flight.insert("/tmp/demo".to_string());
        send_event(
            &mut app,
            WorkerEvent::PullCompleted {
                repo_path: "/tmp/demo".to_string(),
                target: PullTarget::Project {
                    project_id: "missing".to_string(),
                    project_name: "missing".to_string(),
                    leading_branch: None,
                },
                result: Err("network down".to_string()),
            },
        );
        assert_eq!(app.status.tone(), StatusTone::Error);
        assert!(app.status.message().contains("network down"));

        app.rebases_in_flight.insert("session-1".to_string());
        app.change_bases.insert(
            "session-1".to_string(),
            super::super::test_support::test_change_base(2),
        );
        send_event(
            &mut app,
            WorkerEvent::RebaseCompleted {
                session_id: "session-1".to_string(),
                branch_name: "branch-session-1".to_string(),
                base_ref: "origin/main".to_string(),
                needs_force_push: true,
                result: Ok(()),
            },
        );
        assert!(!app.rebases_in_flight.contains("session-1"));
        assert!(!app.change_bases.contains_key("session-1"));

        app.rebases_in_flight.insert("session-1".to_string());
        send_event(
            &mut app,
            WorkerEvent::RebaseCompleted {
                session_id: "session-1".to_string(),
                branch_name: "branch-session-1".to_string(),
                base_ref: "origin/main".to_string(),
                needs_force_push: false,
                result: Err("conflict".to_string()),
            },
        );

        send_event(
            &mut app,
            WorkerEvent::BranchBaseStatusesReady(vec![(
                "session-1".to_string(),
                Some(super::super::test_support::test_change_base(4)),
            )]),
        );
        assert_eq!(app.change_bases["session-1"].upstream_ahead, 4);
        send_event(
            &mut app,
            WorkerEvent::BranchBaseStatusesReady(vec![("session-1".to_string(), None)]),
        );
        assert!(!app.change_bases.contains_key("session-1"));

        app.sessions[0].title = Some("Old title".to_string());
        send_event(
            &mut app,
            WorkerEvent::BranchRenameCompleted {
                session_id: "session-1".to_string(),
                new_branch: "renamed".to_string(),
                previous_title: Some("Old title".to_string()),
                result: Ok(()),
            },
        );
        assert_eq!(app.sessions[0].branch_name, "renamed");
        send_event(
            &mut app,
            WorkerEvent::BranchRenameCompleted {
                session_id: "session-1".to_string(),
                new_branch: "broken".to_string(),
                previous_title: Some("Old title".to_string()),
                result: Err("refused".to_string()),
            },
        );
        assert_eq!(app.sessions[0].title.as_deref(), Some("Old title"));
        send_event(
            &mut app,
            WorkerEvent::BranchSyncReady(vec![(
                "session-1".to_string(),
                "synced-branch".to_string(),
            )]),
        );
        assert_eq!(app.sessions[0].branch_name, "synced-branch");
    }

    #[test]
    fn drain_events_handles_changed_files_dirty_commands_and_env_persistence() {
        let mut app = worker_test_app();
        let watched = WatchedWorktree {
            session_id: "session-1".to_string(),
            path: PathBuf::from("/tmp/worktree"),
            base_ref: "origin/main".to_string(),
            fetch_branch: "main".to_string(),
        };
        *app.watched_worktree.lock().unwrap() = Some(watched.clone());
        let changed = ChangedFile {
            status: "M".to_string(),
            path: "src/lib.rs".to_string(),
            additions: 3,
            deletions: 1,
            binary: false,
            branch_only: false,
        };
        send_event(
            &mut app,
            WorkerEvent::ChangedFilesReady {
                watched: watched.clone(),
                quiet: false,
                staged: vec![changed.clone()],
                unstaged: vec![changed.clone()],
                change_base: super::super::test_support::test_change_base(2),
            },
        );
        assert_eq!(app.staged_files.len(), 1);
        assert_eq!(app.unstaged_files.len(), 1);
        assert!(app.change_bases.contains_key("session-1"));
        assert!(app.status.message().contains("Changes refreshed"));
        send_event(
            &mut app,
            WorkerEvent::ChangedFilesFailed {
                watched,
                quiet: false,
                message: "git failed".to_string(),
            },
        );
        assert!(!app.change_bases.contains_key("session-1"));
        assert_eq!(app.status.tone(), StatusTone::Error);
        assert!(app.status.message().contains("git failed"));

        send_event(
            &mut app,
            WorkerEvent::GhStatusChecked(crate::model::GhStatus::NotInstalled),
        );
        assert_eq!(app.gh_status, crate::model::GhStatus::NotInstalled);

        let mut env = std::collections::BTreeMap::new();
        env.insert("A".to_string(), "1".to_string());
        send_event(
            &mut app,
            WorkerEvent::GlobalEnvPersistenceCompleted {
                env: env.clone(),
                result: Ok(()),
            },
        );
        assert_eq!(app.config.env, env);
        assert_eq!(app.status.tone(), StatusTone::Info);
        send_event(
            &mut app,
            WorkerEvent::GlobalEnvPersistenceCompleted {
                env,
                result: Err("disk full".to_string()),
            },
        );
        assert_eq!(app.status.tone(), StatusTone::Error);
        assert!(app.status.message().contains("disk full"));

        send_event(
            &mut app,
            WorkerEvent::OpenPathCompleted {
                target: "startup command log".to_string(),
                result: Ok(()),
            },
        );
        assert_eq!(app.status.tone(), StatusTone::Info);
        send_event(
            &mut app,
            WorkerEvent::OpenPathCompleted {
                target: "startup command log".to_string(),
                result: Err("no opener".to_string()),
            },
        );
        assert_eq!(app.status.tone(), StatusTone::Error);
        assert!(app.status.message().contains("no opener"));
    }
}
