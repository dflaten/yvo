use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use super::*;
use crate::model::{PrInfo, PrKey, PrRelationSource, PrStackEdge, PrState};
use crate::storage::{StoredPrLink, StoredPullRequest};

/// A row in the right-pane Pull Requests section.
#[derive(Clone, Debug)]
pub(crate) struct PrSectionRow {
    pub(crate) key: PrKey,
    /// Indentation depth for stacked PRs.
    pub(crate) depth: usize,
    /// PR belonging to the selected agent's current branch.
    pub(crate) is_current: bool,
    /// PR from another agent in the same multi-repo work group.
    pub(crate) is_related: bool,
    /// Project label for related PRs.
    pub(crate) project_name: Option<String>,
    /// Session that owns this PR, used for "jump to agent".
    pub(crate) session_id: Option<String>,
}

impl App {
    pub(crate) fn pr_info_from_stored(stored: &StoredPullRequest) -> Option<PrInfo> {
        let state = PrState::from_db_str(&stored.state)?;
        Some(PrInfo {
            number: stored.number,
            state,
            title: stored.title.clone(),
            host: stored.host.clone(),
            owner_repo: stored.owner_repo.clone(),
            url: if stored.url.trim().is_empty() {
                crate::storage::fallback_pr_url(&stored.host, &stored.owner_repo, stored.number)
            } else {
                stored.url.clone()
            },
            is_draft: stored.is_draft,
            head_ref: stored.head_ref.clone(),
            base_ref: stored.base_ref.clone(),
            head_repo: stored.head_repo.clone(),
        })
    }

    pub(crate) fn stored_from_pr(pr: &PrInfo) -> StoredPullRequest {
        StoredPullRequest {
            host: pr.host.trim().to_ascii_lowercase(),
            owner_repo: pr.owner_repo.trim().to_ascii_lowercase(),
            number: pr.number,
            state: pr.state.as_db_str().to_string(),
            is_draft: pr.is_draft,
            title: pr.title.clone(),
            url: pr.url.clone(),
            head_ref: pr.head_ref.clone(),
            base_ref: pr.base_ref.clone(),
            head_repo: pr.head_repo.clone(),
        }
    }

    /// Reload canonical PRs, links, and stack edges, then rebuild the derived
    /// per-session current-PR map.
    pub(crate) fn reload_pull_request_state(&mut self) {
        if !self.github_integration_enabled {
            self.pull_requests.clear();
            self.pr_links.clear();
            self.pr_stacks.clear();
            self.pr_statuses.clear();
            self.pr_index = 0;
            self.pr_section_session = None;
            self.prune_pr_tracking_caches();
            return;
        }

        let stored = self.session_store.load_pull_requests().unwrap_or_default();
        self.pull_requests = stored
            .iter()
            .filter_map(|item| {
                let info = Self::pr_info_from_stored(item)?;
                Some((info.key(), info))
            })
            .collect();

        let links = self.session_store.load_pr_links().unwrap_or_default();
        let mut by_session: HashMap<String, Vec<StoredPrLink>> = HashMap::new();
        for link in links {
            by_session
                .entry(link.session_id.clone())
                .or_default()
                .push(link);
        }
        self.pr_links = by_session;

        self.pr_stacks = self
            .session_store
            .load_pr_stacks()
            .unwrap_or_default()
            .into_iter()
            .map(|edge| {
                (
                    edge.child.clone(),
                    PrStackEdge {
                        child: edge.child,
                        parent: edge.parent,
                        source: edge.source,
                    },
                )
            })
            .collect();

        self.reconcile_pr_stacks();
        self.rebuild_current_pr_statuses();
        self.prune_pr_tracking_caches();
        self.clamp_pr_index();
    }

    /// Drop per-session and per-base lookup caches that no longer refer to
    /// live work. Without this the maps grow for every session and branch a
    /// long-running yvo process ever sees.
    pub(crate) fn prune_pr_tracking_caches(&mut self) {
        let active_sessions = self
            .sessions
            .iter()
            .map(|session| session.id.as_str())
            .collect::<HashSet<_>>();
        self.pr_last_checked
            .retain(|session_id, _| active_sessions.contains(session_id.as_str()));

        let known_bases = self
            .pull_requests
            .values()
            .filter(|pr| !pr.base_ref.trim().is_empty())
            .map(|pr| {
                (
                    pr.host.trim().to_ascii_lowercase(),
                    pr.owner_repo.trim().to_ascii_lowercase(),
                    pr.base_ref.clone(),
                )
            })
            .collect::<HashSet<_>>();
        let in_flight = &self.pr_base_lookups;
        self.pr_base_last_checked
            .retain(|slot, _| known_bases.contains(slot) || in_flight.contains(slot));
    }

    /// Recompute detected stack edges from PR base/head refs. Manual edges are
    /// never removed automatically.
    pub(crate) fn reconcile_pr_stacks(&mut self) {
        let mut best_by_head: HashMap<(String, String, String), PrKey> = HashMap::new();
        for pr in self.pull_requests.values() {
            if pr.head_ref.trim().is_empty() {
                continue;
            }
            let key = pr.key();
            let slot = (
                pr.host.trim().to_ascii_lowercase(),
                pr.owner_repo.trim().to_ascii_lowercase(),
                pr.head_ref.clone(),
            );
            match best_by_head.get(&slot) {
                Some(existing) => {
                    let replace = match (
                        self.pull_requests.get(existing),
                        self.pull_requests.get(&key),
                    ) {
                        (Some(a), Some(b)) => {
                            (b.state_rank(), b.number) > (a.state_rank(), a.number)
                        }
                        (None, Some(_)) => true,
                        _ => false,
                    };
                    if replace {
                        best_by_head.insert(slot, key);
                    }
                }
                None => {
                    best_by_head.insert(slot, key);
                }
            }
        }

        let mut changed = false;
        let children = self
            .pull_requests
            .values()
            .map(|pr| pr.key())
            .collect::<Vec<_>>();
        for child in children {
            let Some(child_info) = self.pull_requests.get(&child).cloned() else {
                continue;
            };
            let existing = self.pr_stacks.get(&child).cloned();
            if existing
                .as_ref()
                .is_some_and(|edge| edge.source == PrRelationSource::Manual)
            {
                continue;
            }
            if child_info.base_ref.trim().is_empty() {
                continue;
            }

            let slot = (
                child.host.trim().to_ascii_lowercase(),
                child.owner_repo.trim().to_ascii_lowercase(),
                child_info.base_ref.clone(),
            );
            let parent = best_by_head.get(&slot).cloned().filter(|key| *key != child);

            match parent {
                Some(parent) => {
                    let mut cursor = Some(parent.clone());
                    let mut seen = HashSet::new();
                    let mut cycle = false;
                    while let Some(key) = cursor {
                        if key == child {
                            cycle = true;
                            break;
                        }
                        if !seen.insert(key.clone()) {
                            break;
                        }
                        cursor = self.pr_stacks.get(&key).map(|edge| edge.parent.clone());
                    }
                    if cycle {
                        logger::debug(&format!(
                            "[gh-integration] skipping cyclic stack edge for PR #{}",
                            child.number,
                        ));
                        continue;
                    }
                    if existing.as_ref().map(|edge| edge.parent.clone()) != Some(parent.clone()) {
                        if let Err(err) = self.session_store.upsert_pr_stack(
                            &child,
                            &parent,
                            PrRelationSource::Detected,
                        ) {
                            logger::warn(&format!(
                                "[gh-integration] failed to persist stack edge {} -> {}: {err:#}",
                                child.number, parent.number,
                            ));
                        }
                        self.pr_stacks.insert(
                            child.clone(),
                            PrStackEdge {
                                child,
                                parent,
                                source: PrRelationSource::Detected,
                            },
                        );
                        changed = true;
                    }
                }
                None => {
                    if let Some(edge) = existing {
                        // Keep an edge visible when a merged parent's branch was
                        // deleted and GitHub retargeted the child to the
                        // parent's base branch. This preserves stack history.
                        let keep_historical =
                            self.pull_requests
                                .get(&edge.parent)
                                .is_some_and(|parent_info| {
                                    parent_info.state == PrState::Merged
                                        && parent_info.base_ref == child_info.base_ref
                                });
                        if !keep_historical && edge.source == PrRelationSource::Detected {
                            let _ = self.session_store.delete_detected_pr_stack(&child);
                            self.pr_stacks.remove(&child);
                            changed = true;
                        }
                    }
                }
            }
        }
        if changed {
            logger::info("[gh-integration] reconciled pull request stack edges");
        }
    }

    pub(crate) fn rebuild_current_pr_statuses(&mut self) {
        self.pr_statuses.clear();
        let sessions = self
            .sessions
            .iter()
            .map(|session| (session.id.clone(), session.branch_name.clone()))
            .collect::<Vec<_>>();
        for (session_id, branch) in sessions {
            if let Some(info) = self.current_pr_for_session(&session_id, &branch) {
                self.pr_statuses.insert(session_id, info);
            }
        }
    }

    fn pr_view_sessions(&self) -> impl Iterator<Item = &AgentSession> {
        self.sessions.iter().chain(self.archived_sessions.iter())
    }

    fn linked_prs_for_session(&self, session_id: &str) -> Vec<&PrInfo> {
        self.pr_links
            .get(session_id)
            .into_iter()
            .flatten()
            .filter_map(|link| self.pull_requests.get(&link.key))
            .collect()
    }

    pub(crate) fn current_pr_key_for_session(
        &self,
        session_id: &str,
        branch_name: &str,
    ) -> Option<PrKey> {
        let linked = self.linked_prs_for_session(session_id);
        let branch_match = linked
            .iter()
            .filter(|pr| pr.head_ref == branch_name)
            .max_by_key(|pr| (pr.state_rank(), pr.number))
            .map(|pr| pr.key());
        branch_match.or_else(|| {
            linked
                .iter()
                .max_by_key(|pr| (pr.state_rank(), pr.number))
                .map(|pr| pr.key())
        })
    }

    pub(crate) fn current_pr_for_session(
        &self,
        session_id: &str,
        branch_name: &str,
    ) -> Option<PrInfo> {
        let key = self.current_pr_key_for_session(session_id, branch_name)?;
        self.pull_requests.get(&key).cloned()
    }

    /// The mission that owns this session. Normally the session carries the
    /// group id, but a mission root can still be found through the group's
    /// origin pointer if its own id was never persisted.
    fn mission_group_id_for_session(&self, session: &AgentSession) -> Option<String> {
        self.mission_group_ids_for(session).into_iter().next()
    }

    pub(crate) fn pr_section_rows_for_session(&self, session: &AgentSession) -> Vec<PrSectionRow> {
        self.pr_section_rows_for_session_with_related(
            session,
            self.config.ui.pr_section_show_related,
        )
    }

    fn pr_section_rows_for_session_with_related(
        &self,
        session: &AgentSession,
        include_related: bool,
    ) -> Vec<PrSectionRow> {
        let Some(current) = self.current_pr_key_for_session(&session.id, &session.branch_name)
        else {
            return self.related_pr_rows(session, include_related);
        };

        let component = self.stack_component(current.clone());
        let mut rows = Vec::new();
        let roots = self.stack_roots(&component);
        let mut visited = HashSet::new();
        for root in roots {
            self.push_stack_rows(&root, 0, &component, &current, &mut visited, &mut rows);
        }
        // Any component members left over (cycles or manual oddities) still
        // deserve a row so the section never silently drops a linked PR.
        for key in &component {
            if visited.insert(key.clone()) {
                rows.push(self.pr_row_for_key(key.clone(), 0, &current));
            }
        }

        let mut seen = rows
            .iter()
            .map(|row| row.key.clone())
            .collect::<HashSet<_>>();
        // The stack component only covers the PR on the current branch and the
        // PRs stacked around it. Older merged or closed PRs linked to the same
        // agent still belong to it, so list them here instead of silently
        // hiding their history.
        let mut linked = self.linked_prs_for_session(&session.id);
        linked.sort_by_key(|pr| {
            (
                std::cmp::Reverse(pr.state_rank()),
                std::cmp::Reverse(pr.number),
            )
        });
        for pr in linked {
            let key = pr.key();
            if seen.insert(key.clone()) {
                rows.push(self.pr_row_for_key(key, 0, &current));
            }
        }
        for row in self.related_pr_rows(session, include_related) {
            if seen.insert(row.key.clone()) {
                rows.push(row);
            }
        }
        rows
    }

    fn pr_row_for_key(&self, key: PrKey, depth: usize, current: &PrKey) -> PrSectionRow {
        let session_id = self
            .pr_links
            .iter()
            .find(|(_, links)| links.iter().any(|link| link.key == key))
            .map(|(session_id, _)| session_id.clone());
        PrSectionRow {
            is_current: &key == current,
            key,
            depth,
            is_related: false,
            project_name: None,
            session_id,
        }
    }

    fn push_stack_rows(
        &self,
        key: &PrKey,
        depth: usize,
        component: &HashSet<PrKey>,
        current: &PrKey,
        visited: &mut HashSet<PrKey>,
        rows: &mut Vec<PrSectionRow>,
    ) {
        if !visited.insert(key.clone()) {
            return;
        }
        rows.push(self.pr_row_for_key(key.clone(), depth, current));
        let mut children = self
            .pr_stacks
            .values()
            .filter(|edge| &edge.parent == key && component.contains(&edge.child))
            .map(|edge| edge.child.clone())
            .collect::<Vec<_>>();
        children.sort_by_key(|child| {
            self.pull_requests
                .get(child)
                .map(|pr| (pr.state_rank(), pr.number))
                .unwrap_or_default()
        });
        for child in children {
            self.push_stack_rows(&child, depth + 1, component, current, visited, rows);
        }
    }

    fn stack_roots(&self, component: &HashSet<PrKey>) -> Vec<PrKey> {
        let mut roots = component
            .iter()
            .filter(|key| {
                !self
                    .pr_stacks
                    .get(*key)
                    .is_some_and(|edge| component.contains(&edge.parent))
            })
            .cloned()
            .collect::<Vec<_>>();
        roots.sort_by_key(|key| {
            self.pull_requests
                .get(key)
                .map(|pr| (pr.state_rank(), pr.number))
                .unwrap_or_default()
        });
        roots
    }

    fn stack_component(&self, start: PrKey) -> HashSet<PrKey> {
        let mut component = HashSet::new();
        let mut queue = VecDeque::from([start]);
        while let Some(key) = queue.pop_front() {
            if !component.insert(key.clone()) {
                continue;
            }
            if let Some(parent) = self.pr_stacks.get(&key)
                && !component.contains(&parent.parent)
            {
                queue.push_back(parent.parent.clone());
            }
            for edge in self.pr_stacks.values() {
                if edge.parent == key && !component.contains(&edge.child) {
                    queue.push_back(edge.child.clone());
                }
            }
        }
        component
    }

    fn related_pr_rows(&self, session: &AgentSession, include_related: bool) -> Vec<PrSectionRow> {
        if !include_related {
            return Vec::new();
        }
        let Some(group_id) = self.mission_group_id_for_session(session) else {
            return Vec::new();
        };
        let mut rows = Vec::new();
        let mut seen = HashSet::new();
        let mut members = self
            .pr_view_sessions()
            .filter(|member| {
                member.id != session.id && member.group_id.as_deref() == Some(group_id.as_str())
            })
            .collect::<Vec<_>>();
        members.sort_by_key(|member| self.project_name_for_session(member));
        for member in members {
            let Some(current) = self.current_pr_key_for_session(&member.id, &member.branch_name)
            else {
                continue;
            };
            let project_name = self.project_name_for_session(member);
            let component = self.stack_component(current.clone());
            let mut member_rows = Vec::new();
            let mut visited = HashSet::new();
            for root in self.stack_roots(&component) {
                self.push_stack_rows(
                    &root,
                    0,
                    &component,
                    &current,
                    &mut visited,
                    &mut member_rows,
                );
            }
            for key in &component {
                if visited.insert(key.clone()) {
                    member_rows.push(self.pr_row_for_key(key.clone(), 0, &current));
                }
            }
            for mut row in member_rows {
                if !seen.insert(row.key.clone()) {
                    continue;
                }
                row.is_related = true;
                row.is_current = false;
                row.project_name = Some(project_name.clone());
                if row.session_id.is_none() {
                    row.session_id = Some(member.id.clone());
                }
                rows.push(row);
            }
        }
        rows
    }

    pub(crate) fn selected_pr_section_rows(&self) -> Vec<PrSectionRow> {
        if !self.config.ui.pr_section || !self.github_integration_enabled {
            return Vec::new();
        }
        self.selected_session()
            .map(|session| self.pr_section_rows_for_session(session))
            .unwrap_or_default()
    }

    pub(crate) fn pr_section_visible(&self) -> bool {
        !self.selected_pr_section_rows().is_empty()
    }

    pub(crate) fn selected_pr_section_row(&self) -> Option<PrSectionRow> {
        self.selected_pr_section_rows().get(self.pr_index).cloned()
    }

    pub(crate) fn pull_requests_response(
        &self,
        source_session_id: Option<&str>,
    ) -> crate::ipc::ControlResponse {
        let Some(source_session_id) = source_session_id else {
            return crate::ipc::ControlResponse::error(
                "invalid_source",
                "No source session was supplied. Set YVO_SESSION_ID or pass --session.",
            );
        };
        let Some(session) = self
            .pr_view_sessions()
            .find(|session| session.id == source_session_id)
        else {
            return crate::ipc::ControlResponse::error(
                "invalid_source",
                format!("Agent session \"{source_session_id}\" no longer exists."),
            );
        };
        let rows = self.pr_section_rows_for_session_with_related(session, true);
        let mut response = crate::ipc::ControlResponse::success();
        response.session_id = Some(session.id.clone());
        response.message = Some(if rows.is_empty() {
            format!(
                "No pull requests are associated with agent \"{}\" yet.",
                session.branch_name
            )
        } else {
            format!(
                "Agent \"{}\" has {} associated pull request(s).",
                session.branch_name,
                rows.len()
            )
        });
        for row in rows {
            let Some(pr) = self.pull_requests.get(&row.key) else {
                continue;
            };
            let owner_session = row
                .session_id
                .as_deref()
                .and_then(|session_id| {
                    self.pr_view_sessions()
                        .find(|session| session.id == session_id)
                })
                .unwrap_or(session);
            response.pull_requests.push(crate::ipc::PullRequestInfo {
                host: pr.host.clone(),
                owner_repo: pr.owner_repo.clone(),
                number: pr.number,
                state: pr.state.as_db_str().to_string(),
                is_draft: pr.is_draft,
                title: pr.title.clone(),
                url: pr.url.clone(),
                head_ref: pr.head_ref.clone(),
                base_ref: pr.base_ref.clone(),
                project_id: owner_session.project_id.clone(),
                project_name: self.project_name_for_session(owner_session),
                session_id: owner_session.id.clone(),
                session_label: owner_session
                    .title
                    .clone()
                    .unwrap_or_else(|| owner_session.branch_name.clone()),
                depth: row.depth,
                is_current: row.is_current,
                is_related: row.is_related,
            });
        }
        response
    }

    pub(crate) fn open_selected_pr_in_browser(&mut self) -> anyhow::Result<()> {
        let Some(row) = self.selected_pr_section_row() else {
            self.set_warning("Select a pull request first.");
            return Ok(());
        };
        let Some(pr) = self.pull_requests.get(&row.key).cloned() else {
            self.set_error("The selected pull request is no longer known.");
            return Ok(());
        };
        crate::browser::open_url(&pr.url)?;
        self.set_info(format!(
            "Opened PR {}#{} in the default browser.",
            pr.owner_repo, pr.number
        ));
        Ok(())
    }

    pub(crate) fn copy_selected_pr_url(&mut self) -> anyhow::Result<()> {
        let Some(row) = self.selected_pr_section_row() else {
            self.set_warning("Select a pull request first.");
            return Ok(());
        };
        let Some(pr) = self.pull_requests.get(&row.key) else {
            self.set_error("The selected pull request is no longer known.");
            return Ok(());
        };
        self.clipboard.copy_text(
            &pr.url,
            &format!("Copied PR {}#{}.", pr.owner_repo, pr.number),
            &self.worker_tx,
        )?;
        Ok(())
    }

    pub(crate) fn go_to_selected_pr_agent(&mut self) -> anyhow::Result<()> {
        let Some(row) = self.selected_pr_section_row() else {
            self.set_warning("Select a pull request first.");
            return Ok(());
        };
        let Some(session_id) = row.session_id else {
            self.set_info("This pull request is not owned by an active agent session.");
            return Ok(());
        };
        let Some(session) = self
            .sessions
            .iter()
            .find(|session| session.id == session_id)
        else {
            if self
                .archived_sessions
                .iter()
                .any(|session| session.id == session_id)
            {
                self.set_info(
                    "This pull request belongs to an archived agent. Restore it from the command palette to jump back to it.",
                );
            } else {
                self.set_info("The agent for this pull request is no longer available.");
            }
            return Ok(());
        };
        let label = session
            .title
            .clone()
            .unwrap_or_else(|| session.branch_name.clone());
        self.select_left_target(&super::LeftSelectionTarget::Session(session_id));
        self.focus = FocusPane::Left;
        self.left_section = crate::app::LeftSection::Projects;
        self.set_info(format!("Switched to related agent \"{label}\"."));
        Ok(())
    }

    pub(crate) fn clamp_pr_index(&mut self) {
        let len = self.selected_pr_section_rows().len();
        if len == 0 {
            self.pr_index = 0;
        } else if self.pr_index >= len {
            self.pr_index = len - 1;
        }
    }

    /// Focus the current worktree PR by default when the selection changes.
    pub(crate) fn select_current_pr_row(&mut self) {
        let rows = self.selected_pr_section_rows();
        self.pr_index = rows.iter().position(|row| row.is_current).unwrap_or(0);
        if self.pr_index >= rows.len() {
            self.pr_index = 0;
        }
    }

    pub(crate) fn link_imported_pull_request(
        &mut self,
        session_id: &str,
        pr: &PrInfo,
    ) -> anyhow::Result<()> {
        self.session_store
            .upsert_pull_request(&Self::stored_from_pr(pr))?;
        self.session_store.link_pull_request(
            session_id,
            &pr.key(),
            crate::model::PrLinkSource::Imported,
        )?;
        self.reload_pull_request_state();
        Ok(())
    }

    pub(crate) fn set_manual_pr_stack_parent(
        &mut self,
        child: &PrKey,
        parent: &PrKey,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            child != parent,
            "A pull request cannot be its own stack parent."
        );
        let mut cursor = Some(parent.clone());
        let mut seen = HashSet::new();
        while let Some(key) = cursor {
            if &key == child {
                anyhow::bail!("That parent would create a cycle in the pull request stack.");
            }
            if !seen.insert(key.clone()) {
                break;
            }
            cursor = self.pr_stacks.get(&key).map(|edge| edge.parent.clone());
        }
        self.session_store
            .upsert_pr_stack(child, parent, PrRelationSource::Manual)?;
        self.pr_stacks.insert(
            child.clone(),
            PrStackEdge {
                child: child.clone(),
                parent: parent.clone(),
                source: PrRelationSource::Manual,
            },
        );
        Ok(())
    }

    pub(crate) fn clear_manual_pr_stack_parent(&mut self, child: &PrKey) -> anyhow::Result<()> {
        self.session_store.delete_pr_stack(child)?;
        self.pr_stacks.remove(child);
        self.reconcile_pr_stacks();
        Ok(())
    }

    /// Resolve parent PRs that are not attached to any yvo session yet. This is
    /// what makes stacks created by other tools (or on branches without an
    /// agent) show up automatically.
    /// Candidate `(host, owner_repo, base_ref)` slots whose parent PR is not
    /// known locally yet. Extracted from `spawn_missing_base_pr_lookups` so the
    /// default-base, cache, and rate-limit rules are testable without threads.
    fn missing_base_pr_lookup_slots(&self, now: Instant) -> Vec<(String, String, String)> {
        let mut known_heads = HashSet::new();
        for pr in self.pull_requests.values() {
            if !pr.head_ref.trim().is_empty() {
                known_heads.insert((
                    pr.host.trim().to_ascii_lowercase(),
                    pr.owner_repo.trim().to_ascii_lowercase(),
                    pr.head_ref.clone(),
                ));
            }
        }
        let mut default_bases: HashSet<String> = HashSet::from([
            "main".to_string(),
            "master".to_string(),
            "develop".to_string(),
            "trunk".to_string(),
        ]);
        for project in &self.projects {
            if let Some(branch) = &project.leading_branch {
                default_bases.insert(branch.clone());
            }
        }

        let mut lookups = Vec::new();
        for pr in self.pull_requests.values() {
            let base = pr.base_ref.trim();
            if base.is_empty() || default_bases.contains(base) {
                continue;
            }
            let slot = (
                pr.host.trim().to_ascii_lowercase(),
                pr.owner_repo.trim().to_ascii_lowercase(),
                base.to_string(),
            );
            if known_heads.contains(&slot)
                || self.pr_base_lookups.contains(&slot)
                || self
                    .pr_base_last_checked
                    .get(&slot)
                    .is_some_and(|last| now.duration_since(*last) < Duration::from_secs(600))
            {
                continue;
            }
            lookups.push(slot);
            if lookups.len() >= 6 {
                break;
            }
        }
        lookups
    }

    pub(crate) fn spawn_missing_base_pr_lookups(&mut self) {
        if !self.github_integration_enabled
            || !matches!(self.gh_status, crate::model::GhStatus::Available)
        {
            return;
        }
        let now = Instant::now();
        let lookups = self.missing_base_pr_lookup_slots(now);

        for (host, owner_repo, base) in lookups {
            self.pr_base_lookups
                .insert((host.clone(), owner_repo.clone(), base.clone()));
            self.pr_base_last_checked
                .insert((host.clone(), owner_repo.clone(), base.clone()), now);
            let tx = self.worker_tx.clone();
            thread::spawn(move || {
                super::workers::run_pr_base_lookup_job(host, owner_repo, base, tx);
            });
        }
    }

    /// Toggle-independent activation path used at startup, when the integration
    /// is toggled on, and after a config reload.
    pub(crate) fn activate_github_integration(&mut self) {
        if !self.github_integration_enabled {
            self.pr_sync_enabled.store(false, Ordering::Relaxed);
            self.reload_pull_request_state();
            return;
        }
        if !matches!(self.gh_status, crate::model::GhStatus::Available) {
            self.spawn_gh_status_check();
            return;
        }
        self.update_pr_sync_sessions();
        self.ensure_pr_polling();
        self.spawn_initial_pr_refresh();
        if self.refs_watcher.is_none() {
            self.spawn_refs_watcher();
        }
        self.spawn_missing_base_pr_lookups();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::{new_test_app, test_bindings, test_project, test_session};
    use crate::clipboard::Clipboard;
    use crate::ipc::{CONTROL_PROTOCOL, ControlCommand, ControlRequest, IncomingControlRequest};
    use crate::model::{GhStatus, PrLinkSource};
    use crate::storage::StoredPullRequest;

    fn sample_pr(number: u64, head_ref: &str, base_ref: &str) -> PrInfo {
        PrInfo {
            number,
            state: PrState::Open,
            title: format!("PR {number}"),
            host: "github.com".to_string(),
            owner_repo: "owner/repo".to_string(),
            url: format!("https://github.com/owner/repo/pull/{number}"),
            is_draft: false,
            head_ref: head_ref.to_string(),
            base_ref: base_ref.to_string(),
            head_repo: String::new(),
        }
    }

    fn app_with_pr() -> (App, PrKey) {
        let project = test_project("project-1", "demo", "/tmp/project");
        let session = test_session("s1", "project-1", "/tmp/worktree");
        let mut app = new_test_app(test_bindings(), vec![project], vec![session]);
        app.github_integration_enabled = true;
        let info = sample_pr(7, "branch-s1", "main");
        let key = info.key();
        app.pull_requests.insert(key.clone(), info);
        app.pr_links.insert(
            "s1".to_string(),
            vec![StoredPrLink {
                session_id: "s1".to_string(),
                key: key.clone(),
                source: PrLinkSource::Discovered,
            }],
        );
        app.rebuild_current_pr_statuses();
        app.rebuild_left_items();
        app.select_left_target(&LeftSelectionTarget::Session("s1".to_string()));
        app.select_current_pr_row();
        (app, key)
    }

    fn send_control(app: &mut App, command: ControlCommand) -> ControlResponse {
        let (tx, rx) = mpsc::channel();
        app.handle_control_request(IncomingControlRequest {
            request: ControlRequest {
                protocol: CONTROL_PROTOCOL,
                command,
            },
            respond: tx,
        });
        rx.try_recv().expect("synchronous control response")
    }

    #[test]
    fn stored_and_info_conversions_preserve_identity_and_fallback_url() {
        let stored = StoredPullRequest {
            host: " GitHub.COM ".to_string(),
            owner_repo: " Owner/Repo ".to_string(),
            number: 12,
            state: "OPEN".to_string(),
            is_draft: true,
            title: "Title".to_string(),
            url: "   ".to_string(),
            head_ref: "feature".to_string(),
            base_ref: "main".to_string(),
            head_repo: "fork".to_string(),
        };
        let info = App::pr_info_from_stored(&stored).expect("stored PR parses");
        assert_eq!(info.key(), PrKey::new("github.com", "owner/repo", 12));
        assert_eq!(info.state, PrState::Open);
        assert!(info.is_draft);
        assert_eq!(info.head_repo, "fork");
        assert_eq!(info.url, "https:// GitHub.COM / Owner/Repo /pull/12");

        let normalized = App::stored_from_pr(&info);
        assert_eq!(normalized.host, "github.com");
        assert_eq!(normalized.owner_repo, "owner/repo");
        assert_eq!(normalized.state, "OPEN");
        assert_eq!(normalized.title, "Title");

        let mut invalid = stored;
        invalid.state = "UNKNOWN".to_string();
        assert!(App::pr_info_from_stored(&invalid).is_none());
    }

    #[test]
    fn reload_pr_state_when_integration_disabled_clears_cache() {
        let (mut app, key) = app_with_pr();
        assert!(app.pull_requests.contains_key(&key));
        app.github_integration_enabled = false;
        app.reload_pull_request_state();
        assert!(app.pull_requests.is_empty());
        assert!(app.pr_links.is_empty());
        assert!(app.pr_stacks.is_empty());
        assert!(app.pr_statuses.is_empty());
        assert_eq!(app.pr_index, 0);

        app.activate_github_integration();
        app.pr_sync_enabled.store(true, Ordering::Relaxed);
        app.activate_github_integration();
        assert!(!app.pr_sync_enabled.load(Ordering::Relaxed));
    }

    #[test]
    fn missing_base_pr_lookup_slots_skip_defaults_known_heads_and_cached_slots() {
        let (mut app, _key) = app_with_pr();
        app.projects[0].leading_branch = Some("release".to_string());
        let now = Instant::now();

        // The existing PR's base is a default branch (`main`); nothing to look up.
        assert!(app.missing_base_pr_lookup_slots(now).is_empty());

        app.pull_requests.insert(
            PrKey::new("github.com", "owner/repo", 8),
            sample_pr(8, "feature-b", "feature-a"),
        );
        let slots = app.missing_base_pr_lookup_slots(now);
        assert_eq!(
            slots,
            vec![(
                "github.com".to_string(),
                "owner/repo".to_string(),
                "feature-a".to_string()
            )]
        );

        // A known head branch satisfies the base; no lookup is needed.
        app.pull_requests.insert(
            PrKey::new("github.com", "owner/repo", 9),
            sample_pr(9, "feature-a", "main"),
        );
        assert!(app.missing_base_pr_lookup_slots(now).is_empty());

        // In-flight and recently checked slots are skipped.
        app.pull_requests
            .remove(&PrKey::new("github.com", "owner/repo", 9));
        let slot = (
            "github.com".to_string(),
            "owner/repo".to_string(),
            "feature-a".to_string(),
        );
        app.pr_base_lookups.insert(slot.clone());
        assert!(app.missing_base_pr_lookup_slots(now).is_empty());
        app.pr_base_lookups.clear();
        app.pr_base_last_checked.insert(slot.clone(), now);
        assert!(app.missing_base_pr_lookup_slots(now).is_empty());
        // Once the cache is stale enough, the slot is eligible again.
        assert_eq!(
            app.missing_base_pr_lookup_slots(now + Duration::from_secs(601)),
            vec![slot.clone()]
        );

        // Empty base refs and project leading branches are skipped.
        let mut empty_base = sample_pr(10, "feature-c", "  ");
        empty_base.base_ref = "  ".to_string();
        app.pull_requests
            .insert(PrKey::new("github.com", "owner/repo", 10), empty_base);
        let mut leading_base = sample_pr(11, "feature-d", "release");
        leading_base.base_ref = "release".to_string();
        app.pull_requests
            .insert(PrKey::new("github.com", "owner/repo", 11), leading_base);
        assert_eq!(
            app.missing_base_pr_lookup_slots(now + Duration::from_secs(601)),
            vec![slot]
        );

        // At most six candidate slots are returned per pass.
        app.pr_base_last_checked.clear();
        for number in 20..30 {
            app.pull_requests.insert(
                PrKey::new("github.com", "owner/repo", number),
                sample_pr(number, &format!("head-{number}"), &format!("base-{number}")),
            );
        }
        assert_eq!(app.missing_base_pr_lookup_slots(now).len(), 6);
    }

    #[test]
    fn spawn_missing_base_lookups_is_a_noop_when_disabled_or_gh_unavailable() {
        let (mut app, _key) = app_with_pr();
        app.pull_requests.insert(
            PrKey::new("github.com", "owner/repo", 8),
            sample_pr(8, "b", "feature-a"),
        );
        app.github_integration_enabled = false;
        app.gh_status = GhStatus::Available;
        app.spawn_missing_base_pr_lookups();
        assert!(app.pr_base_lookups.is_empty());

        app.github_integration_enabled = true;
        app.gh_status = GhStatus::NotInstalled;
        app.spawn_missing_base_pr_lookups();
        assert!(app.pr_base_lookups.is_empty());
    }

    #[test]
    fn pull_requests_response_handles_missing_sessions_and_archived_sessions() {
        let (mut app, _key) = app_with_pr();
        let response = app.pull_requests_response(None);
        assert_eq!(response.code.as_deref(), Some("invalid_source"));
        let response = app.pull_requests_response(Some("ghost"));
        assert_eq!(response.code.as_deref(), Some("invalid_source"));

        let mut archived = app.sessions[0].clone();
        archived.id = "archived-1".to_string();
        app.sessions[0].id = "other".to_string();
        let key = app.pull_requests.keys().next().unwrap().clone();
        app.pr_links.clear();
        app.pr_links.insert(
            "archived-1".to_string(),
            vec![StoredPrLink {
                session_id: "archived-1".to_string(),
                key,
                source: PrLinkSource::Discovered,
            }],
        );
        app.archived_sessions.push(archived);
        let response = app.pull_requests_response(Some("archived-1"));
        assert!(response.ok, "response: {response:?}");
        assert_eq!(response.pull_requests.len(), 1);
        assert_eq!(response.pull_requests[0].session_id, "archived-1");

        let response = send_control(
            &mut app,
            ControlCommand::PullRequests {
                source_session_id: Some("archived-1".to_string()),
            },
        );
        assert!(response.ok);
        assert_eq!(response.pull_requests.len(), 1);
    }

    #[test]
    fn pr_actions_report_missing_selection_and_copy_selected_url() {
        let project = test_project("project-1", "demo", "/tmp/project");
        let session = test_session("s1", "project-1", "/tmp/worktree");
        let mut app = new_test_app(test_bindings(), vec![project], vec![session]);
        app.github_integration_enabled = true;
        assert!(app.open_selected_pr_in_browser().is_ok());
        assert_eq!(app.status.tone(), StatusTone::Warning);
        assert!(app.copy_selected_pr_url().is_ok());
        assert_eq!(app.status.tone(), StatusTone::Warning);
        assert!(app.go_to_selected_pr_agent().is_ok());
        assert_eq!(app.status.tone(), StatusTone::Warning);

        let (mut app, _key) = app_with_pr();
        let (worker_tx, worker_rx) = mpsc::channel();
        app.worker_tx = worker_tx;
        app.clipboard = Clipboard::from_fn(|text| {
            assert_eq!(text, "https://github.com/owner/repo/pull/7");
            Ok(())
        });
        app.copy_selected_pr_url().expect("copy PR URL");
        let event = worker_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("clipboard event");
        match event {
            WorkerEvent::ClipboardCopyCompleted { label, result } => {
                assert_eq!(label, "Copied PR owner/repo#7.");
                assert!(result.is_ok());
            }
            _ => panic!("unexpected event"),
        }
    }

    #[test]
    fn go_to_selected_pr_agent_selects_the_owning_session() {
        let (mut app, _key) = app_with_pr();
        app.focus = FocusPane::Center;
        app.left_section = crate::app::LeftSection::Terminals;
        app.go_to_selected_pr_agent().expect("jump to agent");
        assert_eq!(app.focus, FocusPane::Left);
        assert_eq!(app.left_section, crate::app::LeftSection::Projects);
        assert_eq!(app.selected_session().map(|s| s.id.as_str()), Some("s1"));
        assert!(app.status.message().contains("Switched to related agent"));
    }

    #[test]
    fn manual_stack_parent_rejects_cycles_and_clear_removes_the_edge() {
        let (mut app, _key) = app_with_pr();
        let first = PrKey::new("github.com", "owner/repo", 1);
        let second = PrKey::new("github.com", "owner/repo", 2);
        let third = PrKey::new("github.com", "owner/repo", 3);
        assert!(
            app.set_manual_pr_stack_parent(&first, &first)
                .unwrap_err()
                .to_string()
                .contains("cannot be its own stack parent")
        );
        app.set_manual_pr_stack_parent(&second, &first).unwrap();
        app.set_manual_pr_stack_parent(&third, &second).unwrap();
        assert!(
            app.set_manual_pr_stack_parent(&first, &third)
                .unwrap_err()
                .to_string()
                .contains("cycle")
        );
        assert_eq!(app.pr_stacks.get(&second).unwrap().parent, first);
        assert_eq!(app.pr_stacks.get(&third).unwrap().parent, second);

        app.clear_manual_pr_stack_parent(&third).unwrap();
        assert!(!app.pr_stacks.contains_key(&third));
        assert!(
            app.session_store
                .load_pr_stacks()
                .unwrap()
                .iter()
                .all(|edge| edge.child != third)
        );
    }

    #[test]
    fn reconcile_keeps_historical_merged_parent_edge_and_skips_cycles() {
        let (mut app, _key) = app_with_pr();
        let parent = PrKey::new("github.com", "owner/repo", 1);
        let child = PrKey::new("github.com", "owner/repo", 2);
        let mut parent_info = sample_pr(1, "feature-a", "main");
        parent_info.state = PrState::Merged;
        parent_info.host = "github.com".to_string();
        parent_info.owner_repo = "owner/repo".to_string();
        app.pull_requests.insert(parent.clone(), parent_info);
        let mut child_info = sample_pr(2, "feature-b", "main");
        child_info.host = "github.com".to_string();
        child_info.owner_repo = "owner/repo".to_string();
        app.pull_requests.insert(child.clone(), child_info);
        app.pr_stacks.insert(
            child.clone(),
            PrStackEdge {
                child: child.clone(),
                parent: parent.clone(),
                source: PrRelationSource::Detected,
            },
        );
        app.session_store
            .upsert_pr_stack(&child, &parent, PrRelationSource::Detected)
            .unwrap();
        app.reconcile_pr_stacks();
        assert_eq!(app.pr_stacks.get(&child).unwrap().parent, parent);

        // A pair of PRs whose base/head refs point at each other must not
        // persist a cyclic detected stack edge.
        let a = PrKey::new("github.com", "owner/repo", 10);
        let b = PrKey::new("github.com", "owner/repo", 11);
        let mut info_a = sample_pr(10, "a", "b");
        info_a.host = "github.com".to_string();
        info_a.owner_repo = "owner/repo".to_string();
        let mut info_b = sample_pr(11, "b", "a");
        info_b.host = "github.com".to_string();
        info_b.owner_repo = "owner/repo".to_string();
        app.pull_requests.insert(a.clone(), info_a);
        app.pull_requests.insert(b.clone(), info_b);
        app.pr_stacks.insert(
            b.clone(),
            PrStackEdge {
                child: b.clone(),
                parent: a.clone(),
                source: PrRelationSource::Detected,
            },
        );
        app.reconcile_pr_stacks();
        // Neither cyclic edge is newly written on top of the existing one.
        assert!(app.pr_stacks.get(&a).is_none_or(|edge| edge.parent != b));
    }
}
