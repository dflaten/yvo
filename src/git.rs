use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow};
use content_inspector::{ContentType, inspect};

use crate::logger;
use crate::model::ChangedFile;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitWorktree {
    pub path: PathBuf,
    pub head: Option<String>,
    pub branch_name: Option<String>,
    pub detached: bool,
}

impl GitWorktree {
    pub fn label(&self) -> String {
        if let Some(branch_name) = &self.branch_name {
            return branch_name.clone();
        }
        if let Some(head) = &self.head {
            let short = head.chars().take(7).collect::<String>();
            return format!("detached {short}");
        }
        "detached HEAD".to_string()
    }
}

/// Where a branch was found when checking for its existence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BranchLocation {
    /// The branch exists as a local `refs/heads/` ref.
    Local,
    /// The branch exists only as a remote tracking ref (`refs/remotes/origin/`).
    Remote,
}

enum DiffStat {
    Text(usize, usize),
    Binary,
}

struct StatusEntry {
    index_status: char,
    worktree_status: char,
    path: String,
}

const NULL_DEVICE: &str = "/dev/null";
pub fn current_branch(repo_path: &Path) -> Result<String> {
    let output = Command::new("git")
        .args([
            "-C",
            repo_path.to_string_lossy().as_ref(),
            "symbolic-ref",
            "--quiet",
            "--short",
            "HEAD",
        ])
        .output()
        .with_context(|| format!("failed to inspect {}", repo_path.display()))?;
    if !output.status.success() {
        return Err(anyhow!(
            "git symbolic-ref failed for {}: {}",
            repo_path.display(),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Returns the default branch name for the `origin` remote by reading
/// `refs/remotes/origin/HEAD`.  This ref is set automatically by `git clone`;
/// repos created with `git init` + manual remote typically lack it.
///
/// Returns `None` when the ref doesn't exist or the command fails — callers
/// should fall back to a heuristic (e.g. checking if the current branch is
/// `main` or `master`).
pub fn remote_default_branch(repo_path: &Path) -> Option<String> {
    let output = Command::new("git")
        .args([
            "-C",
            repo_path.to_string_lossy().as_ref(),
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let full_ref = String::from_utf8_lossy(&output.stdout).trim().to_string();
    // e.g. "refs/remotes/origin/main" → "main"
    full_ref
        .strip_prefix("refs/remotes/origin/")
        .map(|s| s.to_string())
}

pub fn is_git_repo(path: &Path) -> bool {
    Command::new("git")
        .args([
            "-C",
            path.to_string_lossy().as_ref(),
            "rev-parse",
            "--git-dir",
        ])
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

/// Resolve any path inside a repository or linked worktree to the main
/// checkout that owns it.
pub fn main_worktree_root(path: &Path) -> Result<PathBuf> {
    let output = Command::new("git")
        .args([
            "-C",
            path.to_string_lossy().as_ref(),
            "rev-parse",
            "--show-toplevel",
        ])
        .output()
        .with_context(|| format!("failed to resolve git root for {}", path.display()))?;
    if !output.status.success() {
        return Err(anyhow!(
            "{} is not inside a git checkout: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let toplevel = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if toplevel.is_empty() {
        return Err(anyhow!("{} has no git checkout root", path.display()));
    }
    let toplevel = PathBuf::from(toplevel);
    let worktrees = list_worktrees(&toplevel)?;
    let root = worktrees
        .first()
        .map(|worktree| worktree.path.clone())
        .unwrap_or(toplevel);
    Ok(root.canonicalize().unwrap_or(root))
}

pub fn list_worktrees(repo_path: &Path) -> Result<Vec<GitWorktree>> {
    let output = Command::new("git")
        .args([
            "-C",
            repo_path.to_string_lossy().as_ref(),
            "worktree",
            "list",
            "--porcelain",
            "-z",
        ])
        .output()
        .with_context(|| format!("failed to list worktrees for {}", repo_path.display()))?;
    if !output.status.success() {
        return Err(anyhow!(
            "git worktree list failed for {}: {}",
            repo_path.display(),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    parse_worktree_list_porcelain_z(&output.stdout)
}

pub fn parse_worktree_list_porcelain_z(bytes: &[u8]) -> Result<Vec<GitWorktree>> {
    let mut worktrees = Vec::new();
    let mut current: Option<GitWorktree> = None;

    for raw in bytes.split(|byte| *byte == 0) {
        if raw.is_empty() {
            if let Some(entry) = current.take() {
                worktrees.push(entry);
            }
            continue;
        }
        let token = String::from_utf8_lossy(raw);
        if let Some(path) = token.strip_prefix("worktree ") {
            if let Some(entry) = current.take() {
                worktrees.push(entry);
            }
            current = Some(GitWorktree {
                path: PathBuf::from(path),
                head: None,
                branch_name: None,
                detached: false,
            });
        } else if let Some(head) = token.strip_prefix("HEAD ") {
            if let Some(entry) = &mut current {
                entry.head = Some(head.to_string());
            }
        } else if let Some(branch) = token.strip_prefix("branch ") {
            if let Some(entry) = &mut current {
                entry.branch_name = Some(
                    branch
                        .strip_prefix("refs/heads/")
                        .unwrap_or(branch)
                        .to_string(),
                );
            }
        } else if token == "detached"
            && let Some(entry) = &mut current
        {
            entry.detached = true;
        }
    }

    if let Some(entry) = current {
        worktrees.push(entry);
    }

    Ok(worktrees)
}

pub fn pull_current_branch(repo_path: &Path) -> Result<()> {
    let branch = current_branch(repo_path)?;
    pull_origin_branch(repo_path, &branch)
}

pub fn pull_branch(repo_path: &Path, branch: &str) -> Result<()> {
    switch_branch_if_needed(repo_path, branch)?;
    pull_origin_branch(repo_path, branch)
}

pub fn fetch_origin_branch(repo_path: &Path, branch: &str) -> Result<()> {
    let output = Command::new("git")
        .args([
            "-C",
            repo_path.to_string_lossy().as_ref(),
            "fetch",
            "--quiet",
            "origin",
            branch,
        ])
        .output()?;
    if !output.status.success() {
        return Err(anyhow!(
            "git fetch origin {branch} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

pub fn remote_tracking_ref_for_branch(repo_path: &Path, branch: &str) -> Option<String> {
    let remote_ref = format!("origin/{branch}");
    let verify_ref = format!("{remote_ref}^{{commit}}");
    let output = Command::new("git")
        .args([
            "-C",
            repo_path.to_string_lossy().as_ref(),
            "rev-parse",
            "--verify",
            "--quiet",
            &verify_ref,
        ])
        .output()
        .ok()?;
    output.status.success().then_some(remote_ref)
}

pub fn preferred_rebase_base_ref(repo_path: &Path, base_ref: &str) -> String {
    remote_tracking_ref_for_branch(repo_path, base_ref).unwrap_or_else(|| base_ref.to_string())
}

pub fn rebase_onto(repo_path: &Path, base_ref: &str) -> Result<()> {
    let output = Command::new("git")
        .args([
            "-C",
            repo_path.to_string_lossy().as_ref(),
            "rebase",
            base_ref,
        ])
        .output()?;
    if !output.status.success() {
        return Err(anyhow!(
            "git rebase {base_ref} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

pub fn rebase_onto_stashing_tracked_changes(repo_path: &Path, base_ref: &str) -> Result<()> {
    let had_tracked_changes = has_tracked_changes(repo_path)?;
    if had_tracked_changes {
        let output = Command::new("git")
            .args([
                "-C",
                repo_path.to_string_lossy().as_ref(),
                "stash",
                "push",
                "-m",
                "yvo automatic stash before rebase",
            ])
            .output()?;
        if !output.status.success() {
            return Err(anyhow!(
                "git stash push before rebase failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
    }

    if let Err(err) = rebase_onto(repo_path, base_ref) {
        if had_tracked_changes {
            return Err(err.context(
                "tracked changes were stashed before rebasing; run `git stash list` in the agent worktree to recover them",
            ));
        }
        return Err(err);
    }

    if had_tracked_changes {
        let output = Command::new("git")
            .args(["-C", repo_path.to_string_lossy().as_ref(), "stash", "pop"])
            .output()?;
        if !output.status.success() {
            return Err(anyhow!(
                "git stash pop after rebase failed: {}; tracked changes remain in the stash",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
    }

    Ok(())
}

/// A commit that exists on the remote branch but was never part of the local
/// branch's history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteOnlyCommit {
    pub sha: String,
    pub author: String,
    pub subject: String,
}

/// A remote branch that has commits the local branch never contained.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteDivergence {
    pub remote_ref: String,
    pub remote_sha: String,
    pub commits: Vec<RemoteOnlyCommit>,
    pub total: usize,
}

/// How `origin/<branch>` relates to the local branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteBranchState {
    /// No remote-tracking ref exists; the branch has never been pushed.
    Missing,
    /// The remote tip is an ancestor of the local branch, so a normal push
    /// fast-forwards safely.
    FastForward,
    /// The remote tip was once part of this branch's history (for example,
    /// before a local rebase) but is no longer an ancestor. A normal push is
    /// rejected; a lease-bound force-push only replaces our own old commits.
    Rewritten,
    /// The remote has commits that were never part of this branch's history.
    /// Force-pushing would discard someone else's work.
    Diverged(RemoteDivergence),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteBranchCheck {
    pub remote_ref: String,
    pub remote_sha: String,
    pub state: RemoteBranchState,
}

/// Resolve `ref_name` to a commit SHA, or `None` when the ref does not exist.
pub fn rev_parse_commit(repo_path: &Path, ref_name: &str) -> Result<Option<String>> {
    let output = Command::new("git")
        .args([
            "-C",
            repo_path.to_string_lossy().as_ref(),
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{ref_name}^{{commit}}"),
        ])
        .output()?;
    if !output.status.success() {
        return Ok(None);
    }
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok((!sha.is_empty()).then_some(sha))
}

/// Return true when `ancestor` is reachable from `descendant`.
pub fn is_ancestor(repo_path: &Path, ancestor: &str, descendant: &str) -> Result<bool> {
    let output = Command::new("git")
        .args([
            "-C",
            repo_path.to_string_lossy().as_ref(),
            "merge-base",
            "--is-ancestor",
            ancestor,
            descendant,
        ])
        .output()?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(anyhow!(
            "git merge-base --is-ancestor {ancestor} {descendant} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )),
    }
}

/// Cap the reflog scan so a very long-lived branch cannot overflow the
/// command line. Dropping older entries only makes the divergence check more
/// conservative.
const REMOTE_DIVERGENCE_REFLOG_LIMIT: usize = 500;

/// Return the commit SHAs recorded in the branch's reflog. These let us
/// recognize our own pre-rebase tips after they have been rewritten away.
fn branch_reflog_tips(repo_path: &Path, branch: &str) -> Result<Vec<String>> {
    let branch_ref = format!("refs/heads/{branch}");
    let max_count = format!("--max-count={REMOTE_DIVERGENCE_REFLOG_LIMIT}");
    let output = Command::new("git")
        .args([
            "-C",
            repo_path.to_string_lossy().as_ref(),
            "rev-list",
            "-g",
            max_count.as_str(),
            branch_ref.as_str(),
        ])
        .output()?;
    if !output.status.success() {
        // No reflog (or an unborn branch); HEAD still covers reachability.
        return Ok(Vec::new());
    }
    let mut tips: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| {
            !line.is_empty()
                && line.chars().all(|c| c.is_ascii_hexdigit())
                && !line.chars().all(|c| c == '0')
        })
        .map(ToOwned::to_owned)
        .collect();
    tips.sort();
    tips.dedup();
    Ok(tips)
}

/// Tips that represent history this branch has contained: its current tip plus
/// every commit the branch pointed at in its reflog.
fn local_history_tips(repo_path: &Path, branch: &str) -> Result<Vec<String>> {
    let branch_ref = format!("refs/heads/{branch}");
    if rev_parse_commit(repo_path, &branch_ref)?.is_none() {
        return Err(anyhow!("local branch \"{branch}\" does not exist"));
    }
    let mut tips = vec![branch_ref];
    tips.extend(branch_reflog_tips(repo_path, branch)?);
    Ok(tips)
}

fn remote_only_count(repo_path: &Path, remote_sha: &str, tips: &[String]) -> Result<usize> {
    let mut args = vec![
        "-C".to_string(),
        repo_path.to_string_lossy().to_string(),
        "rev-list".to_string(),
        "--count".to_string(),
        remote_sha.to_string(),
        "--not".to_string(),
    ];
    args.extend(tips.iter().cloned());
    let output = Command::new("git").args(&args).output()?;
    if !output.status.success() {
        return Err(anyhow!(
            "git rev-list --count {remote_sha} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<usize>()
        .unwrap_or(0))
}

const REMOTE_DIVERGENCE_LIST_LIMIT: usize = 20;

fn remote_only_commits(
    repo_path: &Path,
    remote_sha: &str,
    tips: &[String],
) -> Result<Vec<RemoteOnlyCommit>> {
    let mut args = vec![
        "-C".to_string(),
        repo_path.to_string_lossy().to_string(),
        "log".to_string(),
        format!("--max-count={REMOTE_DIVERGENCE_LIST_LIMIT}"),
        "--format=%H%x00%an%x00%s".to_string(),
        remote_sha.to_string(),
        "--not".to_string(),
    ];
    args.extend(tips.iter().cloned());
    let output = Command::new("git").args(&args).output()?;
    if !output.status.success() {
        return Err(anyhow!(
            "git log {remote_sha} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let mut commits = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let mut fields = line.splitn(3, '\0');
        let (Some(sha), Some(author), Some(subject)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if sha.is_empty() {
            continue;
        }
        commits.push(RemoteOnlyCommit {
            sha: sha.to_string(),
            author: author.to_string(),
            subject: subject.to_string(),
        });
    }
    Ok(commits)
}

/// Classify `origin/<branch>` against the local branch without fetching.
///
/// Callers that need fresh remote state should fetch the branch first.
pub fn remote_branch_state(repo_path: &Path, branch: &str) -> Result<RemoteBranchCheck> {
    let remote_ref = format!("origin/{branch}");
    let Some(remote_sha) = rev_parse_commit(repo_path, &remote_ref)? else {
        return Ok(RemoteBranchCheck {
            remote_ref,
            remote_sha: String::new(),
            state: RemoteBranchState::Missing,
        });
    };

    let tips = local_history_tips(repo_path, branch)?;
    let Some(branch_tip) = tips.first() else {
        return Err(anyhow!("local branch \"{branch}\" has no tip"));
    };

    if is_ancestor(repo_path, &remote_sha, branch_tip)? {
        return Ok(RemoteBranchCheck {
            remote_ref,
            remote_sha,
            state: RemoteBranchState::FastForward,
        });
    }

    let total = remote_only_count(repo_path, &remote_sha, &tips)?;
    if total == 0 {
        return Ok(RemoteBranchCheck {
            remote_ref,
            remote_sha,
            state: RemoteBranchState::Rewritten,
        });
    }

    let commits = remote_only_commits(repo_path, &remote_sha, &tips)?;
    let divergence = RemoteDivergence {
        remote_ref: remote_ref.clone(),
        remote_sha: remote_sha.clone(),
        commits,
        total,
    };
    Ok(RemoteBranchCheck {
        remote_ref,
        remote_sha,
        state: RemoteBranchState::Diverged(divergence),
    })
}

/// Force-push `branch` only if the remote is still at `expected_sha`.
///
/// This replaces an already-published branch tip (for example after a local
/// rebase) without clobbering a commit someone else pushed in the meantime.
pub fn force_push_with_lease(
    worktree_path: &Path,
    branch: &str,
    expected_sha: &str,
) -> Result<String> {
    let wt = worktree_path.to_string_lossy();
    let lease = format!("--force-with-lease={branch}:{expected_sha}");
    let output = Command::new("git")
        .args([
            "-C",
            wt.as_ref(),
            "push",
            lease.as_str(),
            "-u",
            "origin",
            branch,
        ])
        .output()?;
    if !output.status.success() {
        return Err(anyhow!(
            "git push --force-with-lease failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

pub fn merge_base(repo_path: &Path, left_ref: &str, right_ref: &str) -> Result<Option<String>> {
    let output = Command::new("git")
        .args([
            "-C",
            repo_path.to_string_lossy().as_ref(),
            "merge-base",
            left_ref,
            right_ref,
        ])
        .output()?;
    if output.status.success() {
        let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
        return Ok((!sha.is_empty()).then_some(sha));
    }
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    Err(anyhow!(
        "git merge-base {left_ref} {right_ref} failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

pub fn ahead_behind(repo_path: &Path, left_ref: &str, right_ref: &str) -> Result<(usize, usize)> {
    let range = format!("{left_ref}...{right_ref}");
    let output = Command::new("git")
        .args([
            "-C",
            repo_path.to_string_lossy().as_ref(),
            "rev-list",
            "--left-right",
            "--count",
            &range,
        ])
        .output()?;
    if !output.status.success() {
        return Err(anyhow!(
            "git rev-list {range} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut parts = stdout.split_whitespace();
    let ahead = parts
        .next()
        .ok_or_else(|| anyhow!("git rev-list {range} did not report an ahead count"))?
        .parse::<usize>()?;
    let behind = parts
        .next()
        .ok_or_else(|| anyhow!("git rev-list {range} did not report a behind count"))?
        .parse::<usize>()?;
    Ok((ahead, behind))
}

pub fn switch_branch_if_needed(repo_path: &Path, branch: &str) -> Result<()> {
    let current = current_branch(repo_path)?;
    if current != branch {
        switch_branch(repo_path, branch)?;
    }
    Ok(())
}

pub fn has_tracked_changes(repo_path: &Path) -> Result<bool> {
    let output = Command::new("git")
        .args([
            "-C",
            repo_path.to_string_lossy().as_ref(),
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=no",
        ])
        .output()?;
    if !output.status.success() {
        return Err(anyhow!(
            "git status failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(!output.stdout.is_empty())
}

fn pull_origin_branch(repo_path: &Path, branch: &str) -> Result<()> {
    let output = Command::new("git")
        .args([
            "-C",
            repo_path.to_string_lossy().as_ref(),
            "pull",
            "--ff-only",
            "origin",
            branch,
        ])
        .output()?;
    if !output.status.success() {
        return Err(anyhow!(
            "git pull failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(())
}

/// Switches `repo_path` to `branch_name`. Uses `git switch` rather than
/// `git checkout` because `switch` is single-purpose (branch switching only)
/// and rejects the detached-HEAD and file-restore surprises that `checkout`
/// silently allows. Returns the raw git stderr on failure so callers can
/// surface the concrete reason (e.g. conflicting unstaged changes) to the
/// user. Requires git >= 2.23 (August 2019).
pub fn switch_branch(repo_path: &Path, branch_name: &str) -> Result<()> {
    let output = Command::new("git")
        .args([
            "-C",
            repo_path.to_string_lossy().as_ref(),
            "switch",
            branch_name,
        ])
        .output()?;
    if !output.status.success() {
        return Err(anyhow!(
            "git switch {branch_name} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

/// Checks whether a branch exists locally or on the `origin` remote.
///
/// Uses the plumbing command `git rev-parse --verify --quiet` and inspects
/// only the exit code — no stdout is parsed.
pub fn branch_exists(repo_path: &Path, name: &str) -> Option<BranchLocation> {
    let repo = repo_path.to_string_lossy();
    let local_ref = format!("refs/heads/{name}");
    if ref_exists(repo_path, &local_ref) {
        return Some(BranchLocation::Local);
    }
    let remote_ref = format!("refs/remotes/origin/{name}");
    let remote = Command::new("git")
        .args([
            "-C",
            repo.as_ref(),
            "rev-parse",
            "--verify",
            "--quiet",
            &remote_ref,
        ])
        .output()
        .ok()
        .is_some_and(|o| o.status.success());
    if remote {
        return Some(BranchLocation::Remote);
    }
    None
}

pub fn local_branch_exists(repo_path: &Path, name: &str) -> bool {
    ref_exists(repo_path, &format!("refs/heads/{name}"))
}

fn ref_exists(repo_path: &Path, ref_name: &str) -> bool {
    let repo = repo_path.to_string_lossy();
    Command::new("git")
        .args([
            "-C",
            repo.as_ref(),
            "rev-parse",
            "--verify",
            "--quiet",
            ref_name,
        ])
        .output()
        .ok()
        .is_some_and(|o| o.status.success())
}

/// Creates a worktree that checks out an **existing** branch (no `-b`).
///
/// When the branch exists only as a remote tracking ref, git automatically
/// creates a local branch that tracks the remote.
pub fn create_worktree_existing_branch(
    repo_path: &Path,
    worktrees_root: &Path,
    project_name: &str,
    branch_name: &str,
) -> Result<(String, PathBuf)> {
    let project_root = worktrees_root.join(project_name);
    fs::create_dir_all(&project_root)?;
    let worktree_path = project_root.join(branch_name);
    if let Some(parent) = worktree_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let repo = repo_path.to_string_lossy();
    let worktree = worktree_path.to_string_lossy();
    let output = Command::new("git")
        .args([
            "-C",
            repo.as_ref(),
            "worktree",
            "add",
            worktree.as_ref(),
            branch_name,
        ])
        .output()?;
    if !output.status.success() {
        return Err(anyhow!(
            "git worktree add failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let canonical = worktree_path.canonicalize().unwrap_or(worktree_path);
    Ok((branch_name.to_string(), canonical))
}

pub fn fetch_pull_request_head(repo_path: &Path, pr_number: u64, branch_name: &str) -> Result<()> {
    let repo = repo_path.to_string_lossy();
    let refspec = format!("pull/{pr_number}/head:refs/heads/{branch_name}");
    let output = Command::new("git")
        .args(["-C", repo.as_ref(), "fetch", "origin", &refspec])
        .output()?;
    if !output.status.success() {
        return Err(anyhow!(
            "git fetch failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

pub fn create_worktree_from_start_point(
    repo_path: &Path,
    worktrees_root: &Path,
    project_name: &str,
    start_point: Option<&str>,
    custom_name: Option<&str>,
) -> Result<(String, PathBuf)> {
    let branch_name = custom_name
        .map(|s| s.to_string())
        .unwrap_or_else(docker_style_name);
    let project_root = worktrees_root.join(project_name);
    fs::create_dir_all(&project_root)?;
    let worktree_path = project_root.join(&branch_name);
    if let Some(parent) = worktree_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let repo = repo_path.to_string_lossy();
    let worktree = worktree_path.to_string_lossy();
    let mut command = Command::new("git");
    command.args([
        "-C",
        repo.as_ref(),
        "worktree",
        "add",
        "-b",
        &branch_name,
        worktree.as_ref(),
    ]);
    if let Some(start_point) = start_point {
        command.arg(start_point);
    }
    let output = command.output()?;
    if !output.status.success() {
        return Err(anyhow!(
            "git worktree add failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let canonical = worktree_path.canonicalize().unwrap_or(worktree_path);
    Ok((branch_name, canonical))
}

/// Initialize a fresh repository at `path`, set its initial branch to `main`,
/// and commit the current working tree (including an empty tree).
///
/// The user's configured git identity is used when available. When git has no
/// identity configured, a neutral `yvo <yvo@localhost>` identity is applied to
/// the initial commit only (via `-c`, never persisted into the repository), so
/// converting a starting agent into a project never fails just because git
/// identity is missing. The user can amend or re-author the commit later.
pub fn init_repository_with_initial_commit(path: &Path) -> Result<()> {
    init_repository_with_initial_commit_and_identity(path, None)
}

/// Identity flags for the initial commit. `None` means "use the user's
/// configured git identity"; a neutral fallback is used only when git reports
/// no identity is configured.
fn initial_commit_identity_args(identity: Option<(&str, &str)>, configured: bool) -> Vec<String> {
    match identity {
        Some((name, email)) => vec![
            "-c".to_string(),
            format!("user.name={name}"),
            "-c".to_string(),
            format!("user.email={email}"),
        ],
        None if !configured => vec![
            "-c".to_string(),
            "user.name=yvo".to_string(),
            "-c".to_string(),
            "user.email=yvo@localhost".to_string(),
        ],
        None => Vec::new(),
    }
}

fn git_identity_configured(path: &Path) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(path)
        .args(["var", "GIT_COMMITTER_IDENT"])
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

/// `identity` is applied to the initial commit only (via `-c`); it is never
/// written into the repository. When `None`, the configured identity is used,
/// falling back to the neutral yvo identity if none is configured.
fn init_repository_with_initial_commit_and_identity(
    path: &Path,
    identity: Option<(&str, &str)>,
) -> Result<()> {
    let path_arg = path.to_string_lossy();
    let run = |args: &[&str]| -> Result<std::process::Output> {
        Command::new("git")
            .arg("-C")
            .arg(path_arg.as_ref())
            .args(args)
            .output()
            .with_context(|| {
                format!(
                    "failed to run git {} for {}",
                    args.join(" "),
                    path.display()
                )
            })
    };

    let output = run(&["init"])?;
    if !output.status.success() {
        return Err(anyhow!(
            "git init failed for {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    let output = run(&["symbolic-ref", "HEAD", "refs/heads/main"])?;
    if !output.status.success() {
        return Err(anyhow!(
            "failed to set initial branch to main for {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    let identity_configured = git_identity_configured(path);
    if identity.is_none() && !identity_configured {
        logger::info(&format!(
            "git identity is not configured; using yvo fallback identity for the initial commit in {}",
            path.display()
        ));
    }

    let output = run(&["add", "-A"])?;
    if !output.status.success() {
        return Err(anyhow!(
            "git add failed for {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    let mut commit_args: Vec<String> = vec!["-c".to_string(), "color.ui=false".to_string()];
    commit_args.extend(initial_commit_identity_args(identity, identity_configured));
    commit_args.extend(
        ["commit", "--allow-empty", "-m", "Initial commit"]
            .into_iter()
            .map(str::to_string),
    );
    let output = Command::new("git")
        .arg("-C")
        .arg(path_arg.as_ref())
        .args(&commit_args)
        .output()
        .with_context(|| {
            format!(
                "failed to run git {} for {}",
                commit_args.join(" "),
                path.display()
            )
        })?;
    if !output.status.success() {
        return Err(anyhow!(
            "initial commit failed for {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

pub fn head_commit(repo_path: &Path) -> Result<String> {
    let output = Command::new("git")
        .args([
            "-C",
            repo_path.to_string_lossy().as_ref(),
            "rev-parse",
            "HEAD",
        ])
        .output()
        .with_context(|| format!("failed to inspect HEAD for {}", repo_path.display()))?;
    if !output.status.success() {
        return Err(anyhow!(
            "git rev-parse HEAD failed for {}: {}",
            repo_path.display(),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Build a synthetic commit from a worktree's tracked and untracked,
/// non-ignored files without touching its index, HEAD, or working files.
///
/// The commit becomes the starting point for `parent-snapshot` delegations.
/// Returning a real commit keeps the child's diff base stable and makes the
/// baseline reachable from the child branch.
pub fn snapshot_worktree_commit(worktree: &Path) -> Result<String> {
    let head = head_commit(worktree)?;
    let index_path = std::env::temp_dir().join(format!(
        "yvo-snapshot-index-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default()
    ));
    let run = |args: &[&str]| -> Result<std::process::Output> {
        let output = Command::new("git")
            .env("GIT_INDEX_FILE", &index_path)
            .args(["-C", worktree.to_string_lossy().as_ref()])
            .args(args)
            .output()?;
        if !output.status.success() {
            return Err(anyhow!(
                "git {} failed while snapshotting {}: {}",
                args.join(" "),
                worktree.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(output)
    };
    let result = (|| -> Result<String> {
        run(&["read-tree", &head])?;
        run(&["add", "-A"])?;
        let tree = String::from_utf8_lossy(&run(&["write-tree"])?.stdout)
            .trim()
            .to_string();
        let head_tree = String::from_utf8_lossy(
            &Command::new("git")
                .args([
                    "-C",
                    worktree.to_string_lossy().as_ref(),
                    "rev-parse",
                    &format!("{head}^{{tree}}"),
                ])
                .output()?
                .stdout,
        )
        .trim()
        .to_string();
        if tree == head_tree {
            return Ok(head);
        }
        let output = Command::new("git")
            .env("GIT_INDEX_FILE", &index_path)
            .args([
                "-c",
                "user.name=yvo",
                "-c",
                "user.email=yvo@localhost",
                "-C",
                worktree.to_string_lossy().as_ref(),
                "commit-tree",
                &tree,
                "-p",
                &head,
                "-m",
                "yvo parent snapshot",
            ])
            .output()?;
        if !output.status.success() {
            return Err(anyhow!(
                "git commit-tree failed while snapshotting {}: {}",
                worktree.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    })();
    let _ = fs::remove_file(&index_path);
    result
}

pub fn head_commit_time(repo_path: &Path) -> Result<chrono::DateTime<chrono::Utc>> {
    let output = Command::new("git")
        .args([
            "-c",
            "log.showSignature=false",
            "-C",
            repo_path.to_string_lossy().as_ref(),
            "show",
            "-s",
            "--format=%cI",
            "HEAD",
        ])
        .output()
        .with_context(|| {
            format!(
                "failed to inspect HEAD commit time for {}",
                repo_path.display()
            )
        })?;
    if !output.status.success() {
        return Err(anyhow!(
            "git show HEAD failed for {}: {}",
            repo_path.display(),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let raw = String::from_utf8_lossy(&output.stdout);
    let parsed = chrono::DateTime::parse_from_rfc3339(raw.trim()).with_context(|| {
        format!(
            "failed to parse HEAD commit time for {}: {}",
            repo_path.display(),
            raw.trim()
        )
    })?;
    Ok(parsed.with_timezone(&chrono::Utc))
}

/// Make `destination` look exactly like `source`: entries that only exist in
/// `destination` are removed. Git administration files are preserved so a
/// worktree's `.git` link is never replaced.
pub fn mirror_worktree_contents(source: &Path, destination: &Path) -> Result<()> {
    sync_worktree_contents(source, destination, true, &[])
}

/// Copy visible entries from `source` into `destination`, overwriting files
/// that already exist, while leaving entries that only exist in `destination`
/// untouched. Git administration files are skipped. This is the "merge this
/// work into an existing checkout" counterpart to [`mirror_worktree_contents`].
/// Root-level `source` entries named in `excluded_root_entries` are skipped, so
/// destination files under those names are preserved; nested entries with the
/// same name are copied normally.
pub fn copy_worktree_contents_into_excluding(
    source: &Path,
    destination: &Path,
    excluded_root_entries: &[&str],
) -> Result<()> {
    sync_worktree_contents(source, destination, false, excluded_root_entries)
}

fn sync_worktree_contents(
    source: &Path,
    destination: &Path,
    prune: bool,
    excluded_root_entries: &[&str],
) -> Result<()> {
    let source = source
        .canonicalize()
        .with_context(|| format!("failed to resolve {}", source.display()))?;
    let destination = destination
        .canonicalize()
        .with_context(|| format!("failed to resolve {}", destination.display()))?;
    if source == destination {
        return Err(anyhow!(
            "source and destination worktrees must be different"
        ));
    }
    sync_directory_contents(&source, &destination, prune, excluded_root_entries)
}

pub struct RemoveResult {
    pub branch_already_deleted: bool,
}

pub fn remove_worktree(
    repo_path: &Path,
    worktree_path: &Path,
    branch_name: &str,
) -> Result<RemoveResult> {
    let output = Command::new("git")
        .args([
            "-C",
            repo_path.to_string_lossy().as_ref(),
            "worktree",
            "remove",
            "--force",
            worktree_path.to_string_lossy().as_ref(),
        ])
        .output()?;
    if !output.status.success() {
        if worktree_path.exists() {
            return Err(anyhow!(
                "git worktree remove failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        // Worktree already gone from disk — prune stale git refs.
        let _ = Command::new("git")
            .args([
                "-C",
                repo_path.to_string_lossy().as_ref(),
                "worktree",
                "prune",
            ])
            .output();
    }
    // Best-effort branch deletion.
    let branch_output = Command::new("git")
        .args([
            "-C",
            repo_path.to_string_lossy().as_ref(),
            "branch",
            "-D",
            branch_name,
        ])
        .output()?;
    Ok(RemoveResult {
        branch_already_deleted: !branch_output.status.success(),
    })
}

pub fn changed_files_against_base(
    worktree_path: &Path,
    base_ref: &str,
) -> Result<(Vec<ChangedFile>, Vec<ChangedFile>)> {
    changed_files_with_base(worktree_path, Some(base_ref))
}

#[cfg(test)]
fn changed_files(worktree_path: &Path) -> Result<(Vec<ChangedFile>, Vec<ChangedFile>)> {
    changed_files_with_base(worktree_path, None)
}

fn changed_files_with_base(
    worktree_path: &Path,
    base_ref: Option<&str>,
) -> Result<(Vec<ChangedFile>, Vec<ChangedFile>)> {
    let wt = worktree_path.to_string_lossy();

    let output = Command::new("git")
        .args([
            "-C",
            wt.as_ref(),
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
        ])
        .output()?;
    if !output.status.success() {
        return Err(anyhow!(
            "git status failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    let mut staged = Vec::new();
    let mut unstaged = Vec::new();

    for entry in parse_status_porcelain_z(&output.stdout) {
        let index_status = entry.index_status;
        let worktree_status = entry.worktree_status;
        let path = entry.path;

        if index_status == '?' && worktree_status == '?' {
            unstaged.push(ChangedFile {
                status: "?".to_string(),
                path,
                additions: 0,
                deletions: 0,
                binary: false,
                branch_only: false,
            });
            continue;
        }

        if index_status != ' ' {
            staged.push(ChangedFile {
                status: index_status.to_string(),
                path: path.clone(),
                additions: 0,
                deletions: 0,
                binary: false,
                branch_only: false,
            });
        }

        if worktree_status != ' ' {
            unstaged.push(ChangedFile {
                status: worktree_status.to_string(),
                path: path.clone(),
                additions: 0,
                deletions: 0,
                binary: false,
                branch_only: false,
            });
        }
    }

    let unstaged_numstat_args = match base_ref {
        Some(base_ref) => vec!["-C", wt.as_ref(), "diff", "--numstat", "-z", base_ref],
        None => vec!["-C", wt.as_ref(), "diff", "--numstat", "-z"],
    };
    match Command::new("git").args(unstaged_numstat_args).output() {
        Ok(ns) if !ns.status.success() => {
            if base_ref.is_some() {
                return Err(anyhow!(
                    "git diff against base failed: {}",
                    String::from_utf8_lossy(&ns.stderr).trim()
                ));
            }
        }
        Ok(ns) => {
            let stats = parse_numstat(&ns.stdout);
            for file in &mut staged {
                if let Some(stat) = stats.get(&file.path) {
                    apply_diff_stat(file, stat);
                }
            }
            for file in &mut unstaged {
                if let Some(stat) = stats.get(&file.path) {
                    apply_diff_stat(file, stat);
                } else if file.status == "?" {
                    match untracked_file_diff_stat(worktree_path, &file.path) {
                        Some(stat) => apply_diff_stat(file, &stat),
                        None => {
                            let (additions, binary) =
                                classify_untracked_file_fallback(&worktree_path.join(&file.path));
                            file.additions = additions;
                            file.binary = binary;
                        }
                    }
                }
            }
            if base_ref.is_some() {
                for (path, stat) in stats {
                    if staged.iter().any(|file| file.path == path)
                        || unstaged.iter().any(|file| file.path == path)
                    {
                        continue;
                    }
                    let mut file = ChangedFile {
                        status: "B".to_string(),
                        path,
                        additions: 0,
                        deletions: 0,
                        binary: false,
                        branch_only: true,
                    };
                    apply_diff_stat(&mut file, &stat);
                    unstaged.push(file);
                }
            }
        }
        Err(err) => {
            if let Some(base_ref) = base_ref {
                return Err(anyhow!("failed to diff against base {base_ref}: {err}"));
            }
        }
    }

    if base_ref.is_none()
        && let Ok(ns) = Command::new("git")
            .args(["-C", wt.as_ref(), "diff", "--cached", "--numstat", "-z"])
            .output()
        && ns.status.success()
    {
        let stats = parse_numstat(&ns.stdout);
        for file in &mut staged {
            if let Some(stat) = stats.get(&file.path) {
                apply_diff_stat(file, stat);
            }
        }
    }

    sort_changed_files(&mut staged);
    sort_changed_files(&mut unstaged);
    Ok((staged, unstaged))
}

fn apply_diff_stat(file: &mut ChangedFile, stat: &DiffStat) {
    match stat {
        DiffStat::Text(additions, deletions) => {
            file.additions = *additions;
            file.deletions = *deletions;
        }
        DiffStat::Binary => {
            file.binary = true;
        }
    }
}

fn sort_changed_files(files: &mut [ChangedFile]) {
    files.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.status.cmp(&b.status)));
}

fn untracked_file_diff_stat(worktree_path: &Path, rel_path: &str) -> Option<DiffStat> {
    let output = Command::new("git")
        .args([
            "-C",
            worktree_path.to_string_lossy().as_ref(),
            "diff",
            "--no-index",
            "--numstat",
            "-z",
            "--",
            NULL_DEVICE,
            rel_path,
        ])
        .output()
        .ok()?;

    if !output.status.success() && output.status.code() != Some(1) {
        return None;
    }

    parse_numstat(&output.stdout).into_values().next()
}

fn classify_untracked_file_fallback(path: &Path) -> (usize, bool) {
    let Ok(bytes) = fs::read(path) else {
        return (0, false);
    };
    match inspect(&bytes) {
        ContentType::UTF_8 => match std::str::from_utf8(&bytes) {
            Ok(text) => (text.lines().count(), false),
            Err(_) => (0, true),
        },
        _ => (0, true),
    }
}

fn parse_numstat(raw: &[u8]) -> HashMap<String, DiffStat> {
    let mut stats = HashMap::new();
    let mut records = raw.split(|byte| *byte == 0).peekable();

    while let Some(record) = records.next() {
        if record.is_empty() {
            continue;
        }
        let Some((path, stat)) = parse_numstat_record(record, &mut records) else {
            continue;
        };
        stats.insert(path, stat);
    }

    stats
}

fn parse_numstat_line(line: &str) -> Option<DiffStat> {
    let mut parts = line.split('\t');
    let add = parts.next()?;
    let del = parts.next()?;
    if add == "-" || del == "-" {
        Some(DiffStat::Binary)
    } else {
        Some(DiffStat::Text(add.parse().ok()?, del.parse().ok()?))
    }
}

fn parse_status_porcelain_z(raw: &[u8]) -> Vec<StatusEntry> {
    let mut entries = Vec::new();
    let mut records = raw.split(|byte| *byte == 0).peekable();

    while let Some(record) = records.next() {
        if record.len() < 4 {
            continue;
        }

        let index_status = record[0] as char;
        let worktree_status = record[1] as char;
        // Renames consume an extra NUL-delimited "old path" record. Advance
        // past it unconditionally so the next record is not misparsed as a
        // top-level status, even when we end up dropping this entry below.
        let is_rename = matches!(index_status, 'R' | 'C') || matches!(worktree_status, 'R' | 'C');
        if is_rename {
            records.next();
        }

        // Strict UTF-8: lossy conversion silently substitutes U+FFFD for any
        // non-UTF-8 bytes in a path. The resulting "string" is then used as
        // an identifier for staging/discarding, which would no longer match
        // the real on-disk path. Skip the entry instead so the user sees one
        // less file rather than a mislabeled one that fails to act on.
        let path = match std::str::from_utf8(&record[3..]) {
            Ok(s) if !s.is_empty() => s.to_string(),
            Ok(_) => continue,
            Err(_) => {
                logger::debug("git status: skipping entry with non-UTF-8 path");
                continue;
            }
        };

        entries.push(StatusEntry {
            index_status,
            worktree_status,
            path,
        });
    }

    entries
}

fn parse_numstat_record<'a, I>(
    record: &[u8],
    records: &mut std::iter::Peekable<I>,
) -> Option<(String, DiffStat)>
where
    I: Iterator<Item = &'a [u8]>,
{
    let first_tab = record.iter().position(|byte| *byte == b'\t')?;
    let second_tab = record[first_tab + 1..]
        .iter()
        .position(|byte| *byte == b'\t')?
        + first_tab
        + 1;
    let stat = parse_numstat_line(std::str::from_utf8(record).ok()?)?;
    let path_bytes = &record[second_tab + 1..];

    // Strict UTF-8 for the same reason as parse_status_porcelain_z: the path
    // string is the lookup key into the status map, so a U+FFFD-substituted
    // string would silently fail to associate stats with the right entry.
    if !path_bytes.is_empty() {
        let path = std::str::from_utf8(path_bytes).ok()?.to_string();
        return Some((path, stat));
    }

    // Rename record: two trailing NUL-delimited paths follow. Consume both
    // even on UTF-8 failure so the iterator stays aligned for the next record.
    let _old_path = records.next()?;
    let new_path = records.next()?;
    let path = std::str::from_utf8(new_path).ok()?.to_string();
    Some((path, stat))
}

pub fn stage_file(worktree_path: &Path, file_path: &str) -> Result<()> {
    let wt = worktree_path.to_string_lossy();
    let output = Command::new("git")
        .args(["-C", wt.as_ref(), "add", "--", file_path])
        .output()?;
    if !output.status.success() {
        return Err(anyhow!(
            "git add failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(())
}

pub fn unstage_file(worktree_path: &Path, file_path: &str) -> Result<()> {
    let wt = worktree_path.to_string_lossy();
    let output = Command::new("git")
        .args(["-C", wt.as_ref(), "reset", "HEAD", "--", file_path])
        .output()?;
    if !output.status.success() {
        return Err(anyhow!(
            "git reset failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(())
}

pub fn discard_file(worktree_path: &Path, file_path: &str, is_untracked: bool) -> Result<()> {
    if is_untracked {
        let full = worktree_path.join(file_path);
        if full.is_dir() {
            fs::remove_dir_all(&full)?;
        } else {
            fs::remove_file(&full)?;
        }
        return Ok(());
    }
    let wt = worktree_path.to_string_lossy();
    let output = Command::new("git")
        .args(["-C", wt.as_ref(), "checkout", "--", file_path])
        .output()?;
    if !output.status.success() {
        return Err(anyhow!(
            "git checkout failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(())
}

/// Return the text of `git diff --cached` for the given worktree.
/// Uses `-c color.diff=false` to strip ANSI escapes regardless of user config.
pub fn staged_diff_text(worktree_path: &Path) -> Result<String> {
    let wt = worktree_path.to_string_lossy();
    let output = Command::new("git")
        .args([
            "-C",
            wt.as_ref(),
            "-c",
            "color.diff=false",
            "diff",
            "--cached",
        ])
        .output()?;
    if !output.status.success() {
        return Err(anyhow!(
            "git diff --cached failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

pub fn commit(worktree_path: &Path, message: &str) -> Result<String> {
    let wt = worktree_path.to_string_lossy();
    let output = Command::new("git")
        .args(["-C", wt.as_ref(), "commit", "-m", message])
        .output()?;
    if !output.status.success() {
        return Err(anyhow!(
            "git commit failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

pub fn push(worktree_path: &Path) -> Result<String> {
    let wt = worktree_path.to_string_lossy();
    let branch = current_branch(worktree_path)?;
    let output = Command::new("git")
        .args(["-C", wt.as_ref(), "push", "-u", "origin", &branch])
        .output()?;
    if !output.status.success() {
        return Err(anyhow!(
            "git push failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

/// Return the contents of a file as raw bytes as it exists at `ref_name`, or
/// `None` when that ref exists but the path does not. Uses plumbing commands
/// that are immune to user configuration.
pub fn file_bytes_at_ref(
    worktree_path: &Path,
    ref_name: &str,
    path: &str,
) -> Result<Option<Vec<u8>>> {
    verify_commit_ref(worktree_path, ref_name)?;
    let output = Command::new("git")
        .args([
            "-C",
            worktree_path.to_string_lossy().as_ref(),
            "cat-file",
            "-p",
            &format!("{ref_name}:{path}"),
        ])
        .output()?;
    if !output.status.success() {
        // File doesn't exist at the base ref (new/untracked file).
        return Ok(None);
    }
    Ok(Some(output.stdout))
}

fn verify_commit_ref(worktree_path: &Path, ref_name: &str) -> Result<()> {
    let output = Command::new("git")
        .args([
            "-C",
            worktree_path.to_string_lossy().as_ref(),
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{ref_name}^{{commit}}"),
        ])
        .output()?;
    if !output.status.success() {
        return Err(anyhow!(
            "base ref \"{ref_name}\" could not be resolved for {}",
            worktree_path.display()
        ));
    }
    Ok(())
}

pub fn is_under(base: &Path, candidate: &Path) -> bool {
    match (base.canonicalize(), candidate.canonicalize()) {
        (Ok(b), Ok(c)) => c.starts_with(b),
        _ => false,
    }
}

pub fn ellipsize_middle(input: &str, max_width: usize) -> String {
    if input.chars().count() <= max_width {
        return input.to_string();
    }
    if max_width <= 3 {
        return ".".repeat(max_width);
    }
    let left = (max_width - 3) / 2;
    let right = max_width - 3 - left;
    let start: String = input.chars().take(left).collect();
    let end: String = input
        .chars()
        .rev()
        .take(right)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    format!("{start}...{end}")
}

/// Rename a git branch inside a worktree. Runs `git branch -m <old> <new>`
/// from within the worktree directory.
pub fn rename_branch(worktree_path: &Path, old_name: &str, new_name: &str) -> Result<()> {
    let output = Command::new("git")
        .args([
            "-C",
            worktree_path.to_string_lossy().as_ref(),
            "branch",
            "-m",
            old_name,
            new_name,
        ])
        .output()?;
    if !output.status.success() {
        return Err(anyhow!(
            "git branch rename failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

pub fn docker_style_name() -> String {
    petname::petname(2, "-").expect("petname generation should not fail")
}

/// Returns `true` if `name` contains only characters safe for git branch names:
/// ASCII alphanumeric, dash (`-`), underscore (`_`), and slash (`/`).
/// Also rejects names that start or end with `/`, contain consecutive slashes,
/// or start with `-`, since git forbids these patterns in ref names.
pub fn is_valid_agent_name(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    if name.starts_with('-') || name.starts_with('/') || name.ends_with('/') {
        return false;
    }
    if name.contains("//") {
        return false;
    }
    name.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '/')
}

/// Input mapper for agent name text fields. Maps characters for insertion,
/// rejecting those that would make the name invalid per [`is_valid_agent_name`]
/// rules. Spaces are transparently converted to dashes. Designed for use with
/// [`TextInput::with_char_map`].
pub fn agent_name_char_map(text: &str, cursor: usize, ch: char) -> Option<char> {
    // Transparently convert spaces to dashes.
    let ch = if ch == ' ' { '-' } else { ch };
    // Only allow ASCII alphanumeric, '-', '_', '/'
    if !(ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '/') {
        return None;
    }
    // First position must be alphanumeric (reject '-', '_', '/')
    if cursor == 0 && !ch.is_ascii_alphanumeric() {
        return None;
    }
    // Prevent '//' by checking the character before and after the cursor
    if ch == '/' {
        if cursor > 0 && text.as_bytes().get(cursor - 1) == Some(&b'/') {
            return None;
        }
        if text.as_bytes().get(cursor) == Some(&b'/') {
            return None;
        }
    }
    Some(ch)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitHubRemote {
    pub host: String,
    pub owner_repo: String,
}

/// Returns the GitHub host and `"owner/repo"` parsed from the `origin` remote
/// URL, or `None` if the remote doesn't point to GitHub or the command fails.
pub fn remote_github_repo(worktree_path: &Path) -> Option<GitHubRemote> {
    let output = Command::new("git")
        .args([
            "-C",
            worktree_path.to_string_lossy().as_ref(),
            "remote",
            "get-url",
            "origin",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let url = String::from_utf8_lossy(&output.stdout).trim().to_string();
    parse_github_remote(&url)
}

/// Extracts `"owner/repo"` from a GitHub remote URL.
///
/// Supports scp-like SSH (`git@github.com:owner/repo.git`), scheme-qualified
/// SSH (`ssh://`, `git+ssh://`, `ssh+git://`), HTTPS
/// (`https://github.com/owner/repo.git`), and bare
/// (`github.com/owner/repo`) forms.
#[cfg(test)]
fn parse_github_owner_repo(url: &str) -> Option<String> {
    parse_github_remote(url).map(|remote| remote.owner_repo)
}

fn parse_github_remote(url: &str) -> Option<GitHubRemote> {
    // scp-like SSH: git@github.com:owner/repo.git or
    // git@github.example.com:owner/repo.git
    if let Some(rest) = url.strip_prefix("git@") {
        let (host, path) = rest.split_once(':')?;
        let host = github_host(&host.to_ascii_lowercase(), true)?;
        return split_owner_repo(path).map(|owner_repo| GitHubRemote { host, owner_repo });
    }

    // Scheme-qualified SSH: ssh://[user@]github.com[:port]/owner/repo.git.
    // This is what git reports whenever a `url.*.insteadOf` rewrite maps onto an
    // ssh base, and it is the only ssh spelling that can carry a port.
    let ssh_rest = url
        .strip_prefix("ssh://")
        .or_else(|| url.strip_prefix("git+ssh://"))
        .or_else(|| url.strip_prefix("ssh+git://"));
    if let Some(rest) = ssh_rest {
        let (authority, path) = rest.split_once('/')?;
        let written_host = strip_remote_port(strip_remote_userinfo(authority)).to_ascii_lowercase();
        let host = github_host(&written_host, true)?;
        return split_owner_repo(path).map(|owner_repo| GitHubRemote { host, owner_repo });
    }

    // HTTPS / plain: https://github.com/owner/repo.git or github.com/owner/repo
    let without_scheme = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let parts: Vec<&str> = without_scheme.splitn(2, '/').collect();
    if parts.len() == 2 {
        let written_host = strip_remote_userinfo(parts[0]).to_ascii_lowercase();
        if let Some(host) = github_host(&written_host, false)
            && let Some(owner_repo) = split_owner_repo(parts[1])
        {
            return Some(GitHubRemote { host, owner_repo });
        }
    }
    None
}

/// Drops any `user[:password]@` prefix from a remote's authority. Credentials
/// embedded in a remote URL must never reach the parsed host, which is logged
/// and handed to `gh` as a command argument.
fn strip_remote_userinfo(authority: &str) -> &str {
    match authority.rsplit_once('@') {
        Some((_, host)) => host,
        None => authority,
    }
}

/// Drops a trailing `:port` from an ssh authority. That port belongs to the ssh
/// service and is not the host's API port, so it must not be carried into the
/// host handed to `gh`.
fn strip_remote_port(host: &str) -> &str {
    match host.rsplit_once(':') {
        Some((bare, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => bare,
        _ => host,
    }
}

/// Takes the leading `owner/repo` of a remote's path, tolerating trailing
/// slashes, a `.git` suffix, and extra trailing segments.
fn split_owner_repo(path: &str) -> Option<String> {
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let parts: Vec<&str> = path.splitn(3, '/').collect();
    if parts.len() >= 2 && !parts[0].is_empty() && !parts[1].is_empty() {
        return Some(format!("{}/{}", parts[0], parts[1]));
    }
    None
}

/// GitHub's documented second SSH endpoint, offered for networks that block
/// port 22 and normally written with an explicit `:443`.
const GITHUB_SSH_ALT_HOST: &str = "ssh.github.com";

/// The GitHub host to hand to `gh`, or `None` when the remote is not GitHub's.
///
/// `ssh_transport` allows GitHub's alternate SSH endpoint and normalizes it to
/// `github.com`, because `gh` knows `github.com` as an API host but has no idea
/// what `ssh.github.com` is. The match is exact so `sshgithub.com`,
/// `x.ssh.github.com`, and suffix attacks stay rejected. HTTPS remotes never
/// get this widening because GitHub does not publish an HTTPS endpoint there.
fn github_host(host: &str, ssh_transport: bool) -> Option<String> {
    if ssh_transport && host == GITHUB_SSH_ALT_HOST {
        return Some("github.com".to_string());
    }
    if host == "github.com" || host.starts_with("github.") {
        return Some(host.to_string());
    }
    None
}

fn sync_directory_contents(
    source: &Path,
    destination: &Path,
    prune: bool,
    excluded_root_entries: &[&str],
) -> Result<()> {
    let mut source_entries = Vec::new();
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let name = entry.file_name();
        if is_git_admin_entry(&name)
            || excluded_root_entries
                .iter()
                .any(|excluded| name == std::ffi::OsStr::new(excluded))
        {
            continue;
        }
        source_entries.push(name);
        sync_entry(&entry.path(), &destination.join(entry.file_name()), prune)?;
    }

    if prune {
        for entry in fs::read_dir(destination)? {
            let entry = entry?;
            let name = entry.file_name();
            if is_git_admin_entry(&name)
                || excluded_root_entries
                    .iter()
                    .any(|excluded| name == std::ffi::OsStr::new(excluded))
            {
                continue;
            }
            if !source_entries.iter().any(|candidate| candidate == &name) {
                remove_path(&entry.path())?;
            }
        }
    }

    Ok(())
}

fn sync_entry(source: &Path, destination: &Path, prune: bool) -> Result<()> {
    let metadata = fs::symlink_metadata(source)?;
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        sync_symlink(source, destination)?;
        return Ok(());
    }

    let source_mode = metadata.permissions().mode();

    if file_type.is_dir() {
        // If something already lives at the destination but isn't a directory
        // (or is a symlink — which `Path::exists()` follows and would lie
        // about), tear it down first so we don't sync into the wrong target.
        if let Ok(destination_meta) = fs::symlink_metadata(destination) {
            let dest_type = destination_meta.file_type();
            if !dest_type.is_dir() || dest_type.is_symlink() {
                remove_path(destination)?;
            }
        }

        // Create with the source's mode in a single syscall instead of
        // creating with the umask default and fixing it up afterwards. The
        // post-creation `set_permissions` race is exactly the "delayed
        // permission" pitfall: between `mkdir` and `chmod`, the directory
        // briefly exists with whatever the user's umask permitted.
        match fs::DirBuilder::new().mode(source_mode).create(destination) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                // Pre-existing directory — align mode with source explicitly.
                fs::set_permissions(destination, metadata.permissions())?;
            }
            Err(err) => return Err(err.into()),
        }
        sync_directory_contents(source, destination, prune, &[])?;
        return Ok(());
    }

    // Regular file: copy contents through an explicitly-moded handle so the
    // destination never exists with default umask permissions, and so a
    // symlink swapped in between checks can't redirect the write.
    if let Ok(destination_meta) = fs::symlink_metadata(destination) {
        let dest_type = destination_meta.file_type();
        if dest_type.is_dir() || dest_type.is_symlink() {
            remove_path(destination)?;
        }
    }

    let mut input = fs::File::open(source)?;
    let mut output = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(source_mode)
        .open(destination)
    {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            // Destination is a regular file that survived the cleanup pass
            // above. Truncate it in place and realign permissions.
            let file = OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(destination)?;
            fs::set_permissions(destination, metadata.permissions())?;
            file
        }
        Err(err) => return Err(err.into()),
    };
    io::copy(&mut input, &mut output)?;
    Ok(())
}

fn sync_symlink(source: &Path, destination: &Path) -> Result<()> {
    let target = fs::read_link(source)?;
    if let Ok(existing_target) = fs::read_link(destination)
        && existing_target == target
    {
        return Ok(());
    }
    if destination.exists() || fs::symlink_metadata(destination).is_ok() {
        remove_path(destination)?;
    }
    symlink(&target, destination)?;
    Ok(())
}

fn remove_path(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_dir() && !metadata.file_type().is_symlink() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn is_git_admin_entry(name: &std::ffi::OsStr) -> bool {
    name == ".git"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ellipsizes_in_the_middle() {
        assert_eq!(
            ellipsize_middle("src/components/app.rs", 12),
            "src/...pp.rs"
        );
    }

    #[test]
    fn is_under_checks_real_paths() {
        let tmp = std::env::temp_dir();
        let child = tmp.join("is_under_test_child");
        std::fs::create_dir_all(&child).unwrap();
        assert!(is_under(&tmp, &child));
        std::fs::remove_dir(&child).unwrap();
    }

    #[test]
    fn is_under_rejects_nonexistent_candidate() {
        let tmp = std::env::temp_dir();
        assert!(!is_under(&tmp, Path::new("/nonexistent/path/xyz")));
    }

    #[test]
    fn docker_name_uses_dash() {
        assert!(docker_style_name().contains('-'));
    }

    // ── Helpers for git-backed tests ─────────────────────────────

    /// Create a temporary bare-ish git repo with an initial commit so
    /// worktrees and branches can be created from it.
    fn init_test_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let run = |args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(p)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init", "-b", "main"]);
        run(&["config", "user.name", "test"]);
        run(&["config", "user.email", "t@t"]);
        run(&["commit", "--allow-empty", "-m", "init"]);
        dir
    }

    /// Create a worktree + branch from the test repo. Returns the worktree path.
    fn add_worktree(repo: &Path, branch: &str) -> PathBuf {
        let wt = repo.join(format!("wt-{branch}"));
        let out = Command::new("git")
            .args([
                "-C",
                repo.to_string_lossy().as_ref(),
                "worktree",
                "add",
                "-b",
                branch,
                wt.to_string_lossy().as_ref(),
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "worktree add failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        wt
    }

    #[test]
    fn snapshot_worktree_commit_captures_tracked_and_untracked_files() {
        let repo = init_test_repo();
        let worktree = add_worktree(repo.path(), "snapshot");
        std::fs::write(worktree.join("tracked.txt"), "original\n").unwrap();
        let add = Command::new("git")
            .args([
                "-C",
                worktree.to_string_lossy().as_ref(),
                "add",
                "tracked.txt",
            ])
            .output()
            .unwrap();
        assert!(add.status.success());
        let commit = Command::new("git")
            .args([
                "-C",
                worktree.to_string_lossy().as_ref(),
                "commit",
                "-m",
                "tracked",
            ])
            .output()
            .unwrap();
        assert!(commit.status.success());
        std::fs::write(worktree.join("tracked.txt"), "changed\n").unwrap();
        std::fs::write(worktree.join("new.txt"), "untracked\n").unwrap();

        let head = head_commit(&worktree).unwrap();
        let snapshot = snapshot_worktree_commit(&worktree).unwrap();
        assert_ne!(snapshot, head);

        let tracked = Command::new("git")
            .args([
                "-C",
                worktree.to_string_lossy().as_ref(),
                "show",
                &format!("{snapshot}:tracked.txt"),
            ])
            .output()
            .unwrap();
        assert!(tracked.status.success());
        assert_eq!(String::from_utf8_lossy(&tracked.stdout), "changed\n");

        let untracked = Command::new("git")
            .args([
                "-C",
                worktree.to_string_lossy().as_ref(),
                "show",
                &format!("{snapshot}:new.txt"),
            ])
            .output()
            .unwrap();
        assert!(untracked.status.success());
        assert_eq!(String::from_utf8_lossy(&untracked.stdout), "untracked\n");

        // The worktree remains dirty; snapshotting must not mutate it.
        let status = Command::new("git")
            .args([
                "-C",
                worktree.to_string_lossy().as_ref(),
                "status",
                "--porcelain=v1",
            ])
            .output()
            .unwrap();
        assert!(!status.stdout.is_empty());
    }

    #[test]
    fn snapshot_worktree_commit_returns_head_when_clean() {
        let repo = init_test_repo();
        let worktree = add_worktree(repo.path(), "clean-snapshot");
        let head = head_commit(&worktree).unwrap();
        assert_eq!(snapshot_worktree_commit(&worktree).unwrap(), head);
    }

    #[test]
    fn parse_worktree_list_porcelain_z_handles_branches_detached_and_spaces() {
        let input = b"worktree /repo/main checkout\0HEAD 1111111111111111111111111111111111111111\0branch refs/heads/main\0\0worktree /repo/feature\0HEAD 2222222222222222222222222222222222222222\0branch refs/heads/feature/x\0\0worktree /repo/detached\0HEAD abcdef1234567890\0detached\0\0";

        let entries = parse_worktree_list_porcelain_z(input).unwrap();

        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].path, PathBuf::from("/repo/main checkout"));
        assert_eq!(entries[0].branch_name.as_deref(), Some("main"));
        assert_eq!(entries[0].label(), "main");
        assert_eq!(entries[1].branch_name.as_deref(), Some("feature/x"));
        assert_eq!(entries[2].branch_name, None);
        assert!(entries[2].detached);
        assert_eq!(entries[2].label(), "detached abcdef1");
    }

    fn run_git(cwd: &Path, args: &[&str]) {
        let out = Command::new("git")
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

    fn commit_all(cwd: &Path, message: &str) {
        run_git(cwd, &["add", "-A"]);
        run_git(cwd, &["commit", "-m", message]);
    }

    /// Create a bare origin plus a clone that already has `main` and `feature`
    /// pushed. Both temp dirs must stay alive for the duration of the test.
    fn init_remote_with_feature() -> (tempfile::TempDir, tempfile::TempDir) {
        let bare = tempfile::tempdir().unwrap();
        run_git(bare.path(), &["init", "--bare", "-b", "main"]);

        let clone = tempfile::tempdir().unwrap();
        run_git(clone.path(), &["clone", bare.path().to_str().unwrap(), "."]);
        run_git(clone.path(), &["config", "user.name", "test"]);
        run_git(clone.path(), &["config", "user.email", "t@t"]);
        fs::write(clone.path().join("main.txt"), "main\n").unwrap();
        commit_all(clone.path(), "initial");
        run_git(clone.path(), &["push", "-u", "origin", "main"]);
        run_git(clone.path(), &["checkout", "-b", "feature"]);
        fs::write(clone.path().join("feature.txt"), "feature\n").unwrap();
        commit_all(clone.path(), "feature commit");
        run_git(clone.path(), &["push", "-u", "origin", "feature"]);
        (bare, clone)
    }

    fn clone_remote(bare: &Path) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        run_git(dir.path(), &["clone", bare.to_str().unwrap(), "."]);
        run_git(dir.path(), &["config", "user.name", "test"]);
        run_git(dir.path(), &["config", "user.email", "t@t"]);
        dir
    }

    #[test]
    fn ahead_behind_counts_base_commits_missing_from_branch() {
        let repo = init_test_repo();
        let wt = add_worktree(repo.path(), "feature-behind");

        fs::write(repo.path().join("main.txt"), "main\n").unwrap();
        commit_all(repo.path(), "main change");
        fs::write(wt.join("feature.txt"), "feature\n").unwrap();
        commit_all(&wt, "feature change");

        let (ahead, behind) = ahead_behind(&wt, "HEAD", "main").unwrap();

        assert_eq!(ahead, 1);
        assert_eq!(behind, 1);
    }

    #[test]
    fn rebase_onto_stashing_tracked_changes_restores_dirty_worktree() {
        let repo = init_test_repo();
        let wt = add_worktree(repo.path(), "feature-dirty");

        fs::write(wt.join("feature.txt"), "clean\n").unwrap();
        commit_all(&wt, "add feature file");
        fs::write(repo.path().join("main.txt"), "main\n").unwrap();
        commit_all(repo.path(), "main change");
        fs::write(wt.join("feature.txt"), "dirty\n").unwrap();

        rebase_onto_stashing_tracked_changes(&wt, "main").unwrap();

        assert_eq!(
            fs::read_to_string(wt.join("feature.txt")).unwrap(),
            "dirty\n"
        );
        assert!(has_tracked_changes(&wt).unwrap());
        let (_ahead, behind) = ahead_behind(&wt, "HEAD", "main").unwrap();
        assert_eq!(behind, 0);
    }

    #[test]
    fn remote_branch_state_reports_missing_without_tracking_ref() {
        let repo = init_test_repo();
        let check = remote_branch_state(repo.path(), "main").unwrap();

        assert_eq!(check.state, RemoteBranchState::Missing);
        assert!(check.remote_sha.is_empty());
    }

    #[test]
    fn remote_branch_state_reports_fast_forward_when_local_is_ahead() {
        let (_bare, clone) = init_remote_with_feature();
        fs::write(clone.path().join("local.txt"), "local\n").unwrap();
        commit_all(clone.path(), "local commit");

        let check = remote_branch_state(clone.path(), "feature").unwrap();

        assert_eq!(check.state, RemoteBranchState::FastForward);
    }

    #[test]
    fn remote_branch_state_reports_rewritten_after_amend() {
        let (_bare, clone) = init_remote_with_feature();
        run_git(clone.path(), &["commit", "--amend", "-m", "amended"]);

        let check = remote_branch_state(clone.path(), "feature").unwrap();

        assert_eq!(check.state, RemoteBranchState::Rewritten);
        let expected = check.remote_sha.clone();
        force_push_with_lease(clone.path(), "feature", &expected).unwrap();
        fetch_origin_branch(clone.path(), "feature").unwrap();
        assert_eq!(
            rev_parse_commit(clone.path(), "origin/feature").unwrap(),
            rev_parse_commit(clone.path(), "HEAD").unwrap()
        );
    }

    #[test]
    fn remote_branch_state_reports_diverged_after_colleague_push() {
        let (bare, clone) = init_remote_with_feature();
        let colleague = clone_remote(bare.path());
        run_git(colleague.path(), &["checkout", "feature"]);
        fs::write(colleague.path().join("colleague.txt"), "colleague\n").unwrap();
        commit_all(colleague.path(), "colleague commit");
        run_git(colleague.path(), &["push", "origin", "feature"]);
        fetch_origin_branch(clone.path(), "feature").unwrap();

        let check = remote_branch_state(clone.path(), "feature").unwrap();

        match check.state {
            RemoteBranchState::Diverged(divergence) => {
                assert_eq!(divergence.total, 1);
                assert_eq!(divergence.commits.len(), 1);
                assert!(divergence.commits[0].subject.contains("colleague"));
            }
            other => panic!("expected diverged state, got {other:?}"),
        }
    }

    #[test]
    fn force_push_with_lease_rejects_stale_expected_tip() {
        let (bare, clone) = init_remote_with_feature();
        let colleague = clone_remote(bare.path());
        run_git(colleague.path(), &["checkout", "feature"]);
        fs::write(colleague.path().join("colleague.txt"), "colleague\n").unwrap();
        commit_all(colleague.path(), "colleague commit");
        run_git(colleague.path(), &["push", "origin", "feature"]);

        // The local tracking ref still points at the original feature commit.
        let stale = rev_parse_commit(clone.path(), "origin/feature")
            .unwrap()
            .expect("tracking ref");

        assert!(force_push_with_lease(clone.path(), "feature", &stale).is_err());

        fetch_origin_branch(clone.path(), "feature").unwrap();
        assert_eq!(
            rev_parse_commit(clone.path(), "origin/feature").unwrap(),
            rev_parse_commit(colleague.path(), "HEAD").unwrap()
        );
    }

    #[test]
    fn create_worktree_from_start_point_uses_explicit_head_commit() {
        let repo = init_test_repo();
        let source = add_worktree(repo.path(), "source-head");
        fs::write(source.join("fork.txt"), "from source branch\n").unwrap();
        commit_all(&source, "source commit");
        let source_head = head_commit(&source).unwrap();

        let worktrees_root = repo.path().join("forks");
        let (_branch_name, forked) = create_worktree_from_start_point(
            repo.path(),
            &worktrees_root,
            "demo",
            Some(&source_head),
            None,
        )
        .unwrap();

        assert_eq!(head_commit(&forked).unwrap(), source_head);
        assert_eq!(
            fs::read_to_string(forked.join("fork.txt")).unwrap(),
            "from source branch\n"
        );
    }

    #[test]
    fn mirror_worktree_contents_copies_visible_tree_and_preserves_git_admin_state() {
        let repo = init_test_repo();
        fs::write(repo.path().join("tracked.txt"), "original tracked\n").unwrap();
        fs::write(repo.path().join("delete-me.txt"), "delete me\n").unwrap();
        commit_all(repo.path(), "tracked files");

        let source = add_worktree(repo.path(), "mirror-source");
        let destination = add_worktree(repo.path(), "mirror-destination");

        fs::write(source.join("tracked.txt"), "modified tracked\n").unwrap();
        fs::remove_file(source.join("delete-me.txt")).unwrap();
        fs::write(source.join(".env"), "TOKEN=abc\n").unwrap();
        fs::create_dir_all(source.join("scratch").join("nested")).unwrap();
        fs::write(
            source.join("scratch").join("nested").join("note.txt"),
            "untracked\n",
        )
        .unwrap();

        let destination_git_before = fs::read_to_string(destination.join(".git")).unwrap();
        mirror_worktree_contents(&source, &destination).unwrap();

        assert_eq!(
            fs::read_to_string(destination.join("tracked.txt")).unwrap(),
            "modified tracked\n"
        );
        assert!(!destination.join("delete-me.txt").exists());
        assert_eq!(
            fs::read_to_string(destination.join(".env")).unwrap(),
            "TOKEN=abc\n"
        );
        assert_eq!(
            fs::read_to_string(destination.join("scratch").join("nested").join("note.txt"))
                .unwrap(),
            "untracked\n"
        );
        assert_eq!(
            fs::read_to_string(destination.join(".git")).unwrap(),
            destination_git_before
        );
    }

    #[test]
    fn copy_worktree_contents_into_overlays_without_pruning_destination() {
        let repo = init_test_repo();
        let source = add_worktree(repo.path(), "copy-source");
        let destination = add_worktree(repo.path(), "copy-destination");

        fs::write(source.join("shared.txt"), "from source\n").unwrap();
        fs::create_dir_all(source.join("nested")).unwrap();
        fs::write(source.join("nested").join("note.txt"), "scratch note\n").unwrap();

        fs::write(destination.join("shared.txt"), "from destination\n").unwrap();
        fs::write(destination.join("project-only.txt"), "keep me\n").unwrap();
        fs::create_dir_all(destination.join("nested")).unwrap();
        fs::write(
            destination.join("nested").join("project-only.txt"),
            "keep nested me\n",
        )
        .unwrap();

        let destination_git_before = fs::read_to_string(destination.join(".git")).unwrap();
        copy_worktree_contents_into_excluding(&source, &destination, &[]).unwrap();

        assert_eq!(
            fs::read_to_string(destination.join("shared.txt")).unwrap(),
            "from source\n",
            "source files overwrite same-named destination files"
        );
        assert_eq!(
            fs::read_to_string(destination.join("project-only.txt")).unwrap(),
            "keep me\n",
            "destination-only files survive the copy"
        );
        assert_eq!(
            fs::read_to_string(destination.join("nested").join("note.txt")).unwrap(),
            "scratch note\n"
        );
        assert_eq!(
            fs::read_to_string(destination.join("nested").join("project-only.txt")).unwrap(),
            "keep nested me\n",
            "nested destination-only files survive the copy"
        );
        assert_eq!(
            fs::read_to_string(destination.join(".git")).unwrap(),
            destination_git_before,
            "the destination worktree's git admin state is preserved"
        );
    }

    #[test]
    fn copy_worktree_contents_into_excluding_skips_only_root_entries() {
        let repo = init_test_repo();
        let source = add_worktree(repo.path(), "exclude-source");
        let destination = add_worktree(repo.path(), "exclude-destination");

        fs::write(source.join("AGENTS.md"), "starting instructions\n").unwrap();
        fs::create_dir_all(source.join("nested")).unwrap();
        fs::write(
            source.join("nested").join("AGENTS.md"),
            "nested instructions\n",
        )
        .unwrap();
        fs::write(source.join("note.txt"), "from source\n").unwrap();
        fs::write(destination.join("AGENTS.md"), "project instructions\n").unwrap();

        copy_worktree_contents_into_excluding(&source, &destination, &["AGENTS.md"]).unwrap();

        assert_eq!(
            fs::read_to_string(destination.join("AGENTS.md")).unwrap(),
            "project instructions\n",
            "the root excluded entry must not overwrite the destination"
        );
        assert_eq!(
            fs::read_to_string(destination.join("nested").join("AGENTS.md")).unwrap(),
            "nested instructions\n",
            "nested entries with the same name are still copied"
        );
        assert_eq!(
            fs::read_to_string(destination.join("note.txt")).unwrap(),
            "from source\n"
        );
    }

    #[test]
    fn mirror_worktree_contents_propagates_source_file_modes() {
        // Assert that file/dir modes match the source after mirroring. The
        // previous implementation created with umask defaults and fixed up
        // permissions afterwards, leaving a brief window where the entry was
        // visible with the wrong mode. The current implementation creates
        // with the mode in a single syscall (DirBuilderExt / OpenOptionsExt).
        let repo = init_test_repo();

        let source = add_worktree(repo.path(), "mode-source");
        let destination = add_worktree(repo.path(), "mode-destination");

        let secret = source.join("secret.txt");
        fs::write(&secret, "shh\n").unwrap();
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o600)).unwrap();

        let private_dir = source.join("private");
        fs::create_dir(&private_dir).unwrap();
        fs::set_permissions(&private_dir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(private_dir.join("inner.txt"), "inside\n").unwrap();

        mirror_worktree_contents(&source, &destination).unwrap();

        let dest_secret = fs::metadata(destination.join("secret.txt")).unwrap();
        assert_eq!(
            dest_secret.permissions().mode() & 0o777,
            0o600,
            "file mode should match source after sync_entry"
        );

        let dest_dir = fs::metadata(destination.join("private")).unwrap();
        assert_eq!(
            dest_dir.permissions().mode() & 0o777,
            0o700,
            "directory mode should match source after sync_entry"
        );
    }

    #[test]
    fn init_repository_with_initial_commit_creates_main_and_tracks_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        fs::write(path.join("README.md"), "hello\n").unwrap();

        init_repository_with_initial_commit_and_identity(path, Some(("test", "t@t"))).unwrap();

        assert!(path.join(".git").is_dir());
        assert_eq!(current_branch(path).unwrap(), "main");
        assert!(!head_commit(path).unwrap().is_empty());
        let output = Command::new("git")
            .args(["-C", path.to_string_lossy().as_ref(), "ls-files"])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "README.md");

        // The commit identity must not be written into the new repository:
        // doing so would shadow the user's global identity for every future
        // agent commit.
        let output = Command::new("git")
            .args([
                "-C",
                path.to_string_lossy().as_ref(),
                "config",
                "--local",
                "user.name",
            ])
            .output()
            .unwrap();
        assert!(
            !output.status.success(),
            "initial commit identity must not be persisted in the repository"
        );
    }

    #[test]
    fn initial_commit_identity_args_uses_explicit_identity_or_fallback() {
        assert_eq!(
            initial_commit_identity_args(Some(("Test", "t@t")), true),
            vec![
                "-c".to_string(),
                "user.name=Test".to_string(),
                "-c".to_string(),
                "user.email=t@t".to_string(),
            ]
        );
        assert!(initial_commit_identity_args(None, true).is_empty());
        assert_eq!(
            initial_commit_identity_args(None, false),
            vec![
                "-c".to_string(),
                "user.name=yvo".to_string(),
                "-c".to_string(),
                "user.email=yvo@localhost".to_string(),
            ]
        );
    }

    // ── rename_branch tests ──────────────────────────────────────
    #[test]
    fn rename_branch_succeeds() {
        let repo = init_test_repo();
        let wt = add_worktree(repo.path(), "old-name");

        rename_branch(&wt, "old-name", "new-name").unwrap();

        let branch = current_branch(&wt).unwrap();
        assert_eq!(branch, "new-name");
    }

    #[test]
    fn rename_branch_fails_on_conflict() {
        let repo = init_test_repo();
        // Create two worktrees with different branches.
        let wt1 = add_worktree(repo.path(), "branch-a");
        let _wt2 = add_worktree(repo.path(), "branch-b");

        // Trying to rename branch-a to branch-b should fail because
        // branch-b already exists.
        let result = rename_branch(&wt1, "branch-a", "branch-b");
        assert!(result.is_err());
        assert!(
            result.unwrap_err().to_string().contains("rename failed"),
            "error should mention rename failure"
        );

        // The original branch should be unchanged.
        let branch = current_branch(&wt1).unwrap();
        assert_eq!(branch, "branch-a");
    }

    #[test]
    fn rename_branch_fails_on_invalid_name() {
        let repo = init_test_repo();
        let wt = add_worktree(repo.path(), "valid-name");

        // Git rejects branch names with spaces and other invalid characters.
        let result = rename_branch(&wt, "valid-name", "has spaces");
        assert!(result.is_err());

        // Original branch should still be intact.
        let branch = current_branch(&wt).unwrap();
        assert_eq!(branch, "valid-name");
    }

    #[test]
    fn rename_branch_fails_when_old_name_wrong() {
        let repo = init_test_repo();
        let wt = add_worktree(repo.path(), "real-branch");

        // Renaming a nonexistent branch should fail.
        let result = rename_branch(&wt, "nonexistent", "new-name");
        assert!(result.is_err());

        // The real branch should be unaffected.
        let branch = current_branch(&wt).unwrap();
        assert_eq!(branch, "real-branch");
    }

    #[test]
    fn rename_branch_noop_same_name() {
        let repo = init_test_repo();
        let wt = add_worktree(repo.path(), "same-name");

        // Renaming to the same name should succeed (git allows this).
        rename_branch(&wt, "same-name", "same-name").unwrap();

        let branch = current_branch(&wt).unwrap();
        assert_eq!(branch, "same-name");
    }

    // ── branch_exists tests ────────────────────────────────────

    #[test]
    fn branch_exists_returns_none_for_nonexistent() {
        let repo = init_test_repo();
        assert_eq!(branch_exists(repo.path(), "no-such-branch"), None);
    }

    #[test]
    fn branch_exists_returns_local_for_existing_branch() {
        let repo = init_test_repo();
        let _wt = add_worktree(repo.path(), "feature-x");
        // "feature-x" now exists as a local branch.
        assert_eq!(
            branch_exists(repo.path(), "feature-x"),
            Some(BranchLocation::Local)
        );
    }

    // ── create_worktree_existing_branch tests ────────────────

    #[test]
    fn create_worktree_existing_branch_succeeds_for_local_branch() {
        let repo = init_test_repo();
        // Create a branch without a worktree that points to it.
        run_git(repo.path(), &["branch", "reuse-me"]);
        let worktrees_root = repo.path().join("wt-root");
        let (name, path) =
            create_worktree_existing_branch(repo.path(), &worktrees_root, "proj", "reuse-me")
                .unwrap();
        assert_eq!(name, "reuse-me");
        assert!(path.exists());
        assert_eq!(current_branch(&path).unwrap(), "reuse-me");
    }

    #[test]
    fn create_worktree_existing_branch_fails_when_already_checked_out() {
        let repo = init_test_repo();
        let _wt = add_worktree(repo.path(), "occupied");
        // "occupied" is checked out in _wt — git forbids a second worktree.
        let worktrees_root = repo.path().join("wt-root");
        let result =
            create_worktree_existing_branch(repo.path(), &worktrees_root, "proj", "occupied");
        assert!(result.is_err());
    }

    #[test]
    fn changed_files_expands_untracked_directories_into_files() {
        let repo = init_test_repo();
        let wt = add_worktree(repo.path(), "changes-pane-folder");

        let nested = wt.join("new-folder").join("nested");
        fs::create_dir_all(&nested).unwrap();
        fs::write(
            wt.join("new-folder").join("one.txt"),
            "first line\nsecond line\n",
        )
        .unwrap();
        fs::write(nested.join("two.txt"), "nested line\n").unwrap();

        let (_staged, unstaged) = changed_files(&wt).unwrap();
        let mut actual: Vec<_> = unstaged
            .into_iter()
            .map(|file| {
                (
                    file.path,
                    file.status,
                    file.additions,
                    file.deletions,
                    file.binary,
                )
            })
            .collect();
        actual.sort();

        assert_eq!(
            actual,
            vec![
                (
                    "new-folder/nested/two.txt".to_string(),
                    "?".to_string(),
                    1,
                    0,
                    false,
                ),
                (
                    "new-folder/one.txt".to_string(),
                    "?".to_string(),
                    2,
                    0,
                    false
                ),
            ]
        );
    }

    #[test]
    fn changed_files_against_base_includes_committed_branch_changes() {
        let repo = init_test_repo();
        fs::write(repo.path().join("tracked.txt"), "base\n").unwrap();
        run_git(repo.path(), &["add", "tracked.txt"]);
        run_git(repo.path(), &["commit", "-m", "add tracked"]);
        let wt = add_worktree(repo.path(), "branch-diff");

        fs::write(wt.join("tracked.txt"), "branch\n").unwrap();
        run_git(&wt, &["commit", "-am", "change tracked"]);

        let (staged, unstaged) = changed_files_against_base(&wt, "main").unwrap();

        assert!(staged.is_empty());
        assert_eq!(unstaged.len(), 1);
        assert_eq!(unstaged[0].path, "tracked.txt");
        assert_eq!(unstaged[0].status, "B");
        assert!(unstaged[0].is_branch_only());
        assert_eq!(unstaged[0].additions, 1);
        assert_eq!(unstaged[0].deletions, 1);
    }

    #[test]
    fn changed_files_against_fork_point_excludes_upstream_only_changes() {
        let repo = init_test_repo();
        fs::write(repo.path().join("tracked.txt"), "base\n").unwrap();
        commit_all(repo.path(), "add tracked");
        let wt = add_worktree(repo.path(), "fork-point-diff");

        fs::write(repo.path().join("upstream.txt"), "upstream\n").unwrap();
        commit_all(repo.path(), "upstream change");
        fs::write(wt.join("branch.txt"), "branch\n").unwrap();
        commit_all(&wt, "branch change");

        let fork = merge_base(&wt, "HEAD", "main")
            .unwrap()
            .expect("fork point");
        let (_staged, unstaged) = changed_files_against_base(&wt, &fork).unwrap();
        let paths = unstaged
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>();
        assert_eq!(paths, vec!["branch.txt"]);

        let (_staged, against_upstream_tip) = changed_files_against_base(&wt, "main").unwrap();
        assert!(
            against_upstream_tip
                .iter()
                .any(|file| file.path == "upstream.txt"),
            "diffing against the upstream tip must pull upstream-only files into the list"
        );

        rebase_onto(&wt, "main").unwrap();
        let rebased_fork = merge_base(&wt, "HEAD", "main")
            .unwrap()
            .expect("rebased fork point");
        let (_staged, after_rebase) = changed_files_against_base(&wt, &rebased_fork).unwrap();
        let paths = after_rebase
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>();
        assert_eq!(paths, vec!["branch.txt"]);
        let (ahead, behind) = ahead_behind(&wt, "HEAD", "main").unwrap();
        assert_eq!((ahead, behind), (1, 0));
    }

    #[test]
    fn changed_files_against_base_stats_include_committed_and_uncommitted_changes() {
        let repo = init_test_repo();
        fs::write(repo.path().join("tracked.txt"), "base\n").unwrap();
        run_git(repo.path(), &["add", "tracked.txt"]);
        run_git(repo.path(), &["commit", "-m", "add tracked"]);
        let wt = add_worktree(repo.path(), "mixed-diff");

        fs::write(wt.join("tracked.txt"), "committed\n").unwrap();
        run_git(&wt, &["commit", "-am", "change tracked"]);
        fs::write(wt.join("tracked.txt"), "committed\nuncommitted\n").unwrap();

        let (staged, unstaged) = changed_files_against_base(&wt, "main").unwrap();

        assert!(staged.is_empty());
        assert_eq!(unstaged.len(), 1);
        assert_eq!(unstaged[0].path, "tracked.txt");
        assert_eq!(unstaged[0].status, "M");
        assert_eq!(unstaged[0].additions, 2);
        assert_eq!(unstaged[0].deletions, 1);
    }

    #[test]
    fn changed_files_against_base_uses_worktree_stats_for_staged_rows() {
        let repo = init_test_repo();
        fs::write(repo.path().join("tracked.txt"), "base\n").unwrap();
        run_git(repo.path(), &["add", "tracked.txt"]);
        run_git(repo.path(), &["commit", "-m", "add tracked"]);
        let wt = add_worktree(repo.path(), "staged-base-diff");

        fs::write(wt.join("tracked.txt"), "committed\n").unwrap();
        run_git(&wt, &["commit", "-am", "change tracked"]);
        fs::write(wt.join("tracked.txt"), "committed\nstaged\n").unwrap();
        run_git(&wt, &["add", "tracked.txt"]);

        let (staged, unstaged) = changed_files_against_base(&wt, "main").unwrap();

        assert_eq!(staged.len(), 1);
        assert!(unstaged.is_empty());
        assert_eq!(staged[0].path, "tracked.txt");
        assert_eq!(staged[0].status, "M");
        assert_eq!(staged[0].additions, 2);
        assert_eq!(staged[0].deletions, 1);
    }

    #[test]
    fn changed_files_against_base_sorts_files_by_path() {
        let repo = init_test_repo();
        let wt = add_worktree(repo.path(), "sorted-base-diff");

        for path in ["zeta.txt", "alpha.txt", "middle.txt"] {
            fs::write(wt.join(path), format!("{path}\n")).unwrap();
            run_git(&wt, &["add", path]);
        }
        run_git(&wt, &["commit", "-m", "add files"]);

        let (_staged, unstaged) = changed_files_against_base(&wt, "main").unwrap();
        let paths = unstaged
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>();

        assert_eq!(paths, vec!["alpha.txt", "middle.txt", "zeta.txt"]);
    }

    #[test]
    fn changed_files_against_base_errors_when_base_ref_is_missing() {
        let repo = init_test_repo();
        let wt = add_worktree(repo.path(), "missing-base-diff");

        let err = changed_files_against_base(&wt, "missing-main").unwrap_err();

        assert!(
            err.to_string().contains("git diff against base failed"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn file_bytes_at_ref_errors_when_base_ref_is_missing() {
        let repo = init_test_repo();
        let wt = add_worktree(repo.path(), "missing-base-file");

        let err = file_bytes_at_ref(&wt, "missing-main", "tracked.txt").unwrap_err();

        assert!(
            err.to_string()
                .contains("base ref \"missing-main\" could not be resolved"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn staged_diff_text_returns_diff_for_staged_changes() {
        let repo = init_test_repo();
        let wt = add_worktree(repo.path(), "staged-diff");
        fs::write(wt.join("hello.txt"), "hello world\n").unwrap();
        let run = |args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(&wt)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["add", "hello.txt"]);
        let diff = staged_diff_text(&wt).unwrap();
        assert!(diff.contains("hello.txt"), "diff should mention the file");
        assert!(
            diff.contains("+hello world"),
            "diff should contain the added line"
        );
    }

    #[test]
    fn staged_diff_text_empty_when_nothing_staged() {
        let repo = init_test_repo();
        let wt = add_worktree(repo.path(), "no-staged");
        let diff = staged_diff_text(&wt).unwrap();
        assert!(
            diff.is_empty(),
            "diff should be empty when nothing is staged"
        );
    }

    #[test]
    fn changed_files_marks_untracked_binary_files() {
        let repo = init_test_repo();
        let wt = add_worktree(repo.path(), "changes-pane-binary");

        fs::write(wt.join("image.bin"), [0_u8, 159, 146, 150]).unwrap();

        let (_staged, unstaged) = changed_files(&wt).unwrap();
        assert_eq!(unstaged.len(), 1);
        let file = &unstaged[0];
        assert_eq!(file.path, "image.bin");
        assert_eq!(file.status, "?");
        assert_eq!(file.additions, 0);
        assert_eq!(file.deletions, 0);
        assert!(file.binary);
    }

    #[test]
    fn parse_status_porcelain_z_handles_untracked_and_spaces() {
        let raw = b"?? spaced name.txt\0";
        let entries = parse_status_porcelain_z(raw);

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].index_status, '?');
        assert_eq!(entries[0].worktree_status, '?');
        assert_eq!(entries[0].path, "spaced name.txt");
    }

    #[test]
    fn parse_status_porcelain_z_uses_destination_path_for_renames() {
        let raw = b"R  new name.txt\0old name.txt\0";
        let entries = parse_status_porcelain_z(raw);

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].index_status, 'R');
        assert_eq!(entries[0].worktree_status, ' ');
        assert_eq!(entries[0].path, "new name.txt");
    }

    #[test]
    fn parse_status_porcelain_z_skips_empty_records() {
        let raw = b"\0M  file.txt\0\0";
        let entries = parse_status_porcelain_z(raw);

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, "file.txt");
    }

    #[test]
    fn parse_numstat_handles_regular_path_with_spaces() {
        let stats = parse_numstat(b"1\t2\tsp ace.txt\0");
        let stat = stats.get("sp ace.txt").expect("stat present");
        match stat {
            DiffStat::Text(additions, deletions) => {
                assert_eq!((*additions, *deletions), (1, 2));
            }
            DiffStat::Binary => panic!("expected text stat"),
        }
    }

    #[test]
    fn parse_numstat_handles_rename_records() {
        let stats = parse_numstat(b"0\t0\t\0old name.txt\0new name.txt\0");
        let stat = stats.get("new name.txt").expect("stat present");
        match stat {
            DiffStat::Text(additions, deletions) => {
                assert_eq!((*additions, *deletions), (0, 0));
            }
            DiffStat::Binary => panic!("expected text stat"),
        }
    }

    #[test]
    fn parse_numstat_handles_binary_records() {
        let stats = parse_numstat(b"-\t-\tbinary.bin\0");
        assert!(matches!(stats.get("binary.bin"), Some(DiffStat::Binary)));
    }

    #[test]
    fn parse_status_porcelain_z_skips_non_utf8_paths() {
        // 0xFF is invalid as a UTF-8 start byte. Lossy conversion would
        // produce a U+FFFD-substituted string that no longer matches the
        // real on-disk file when used as a stage/discard identifier.
        let raw: &[u8] = b"M  good.txt\0?? \xFFbad.txt\0M  also-good.txt\0";
        let entries = parse_status_porcelain_z(raw);

        let paths: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, vec!["good.txt", "also-good.txt"]);
    }

    #[test]
    fn parse_status_porcelain_z_keeps_iterator_aligned_after_invalid_rename() {
        // A rename whose destination path is not UTF-8 must still consume
        // its trailing source-path record so the next status entry parses
        // at the correct position.
        let raw: &[u8] = b"R  \xFFnew.txt\0old.txt\0M  next.txt\0";
        let entries = parse_status_porcelain_z(raw);

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, "next.txt");
        assert_eq!(entries[0].index_status, 'M');
    }

    #[test]
    fn parse_numstat_skips_non_utf8_paths() {
        // Path bytes after the second tab include 0xFF which is invalid UTF-8.
        // Without strict parsing, the lookup key would be a corrupted string
        // that would never match downstream `file.path` comparisons.
        let stats = parse_numstat(b"1\t2\t\xFFbad.txt\0");
        assert!(stats.is_empty());
    }

    #[test]
    fn changed_files_uses_destination_path_for_staged_rename() {
        let repo = init_test_repo();
        let wt = add_worktree(repo.path(), "rename-status");

        fs::write(wt.join("old name.txt"), "hello\n").unwrap();
        run_git(&wt, &["add", "old name.txt"]);
        run_git(&wt, &["commit", "-m", "add file"]);
        run_git(&wt, &["mv", "old name.txt", "new name.txt"]);

        let (staged, unstaged) = changed_files(&wt).unwrap();

        assert!(unstaged.is_empty());
        assert_eq!(staged.len(), 1);
        assert_eq!(staged[0].path, "new name.txt");
        assert_eq!(staged[0].status, "R");
    }

    #[test]
    fn valid_agent_names() {
        assert!(is_valid_agent_name("foo"));
        assert!(is_valid_agent_name("foo-bar"));
        assert!(is_valid_agent_name("foo_bar"));
        assert!(is_valid_agent_name("foo/bar"));
        assert!(is_valid_agent_name("ABC123"));
        assert!(is_valid_agent_name("feature/my-branch_v2"));
    }

    #[test]
    fn invalid_agent_names() {
        assert!(!is_valid_agent_name(""));
        assert!(!is_valid_agent_name("foo bar"));
        assert!(!is_valid_agent_name("foo@bar"));
        assert!(!is_valid_agent_name("-foo"));
        assert!(!is_valid_agent_name("foo/"));
        assert!(!is_valid_agent_name("/foo"));
        assert!(!is_valid_agent_name("foo//bar"));
        assert!(!is_valid_agent_name("foo.bar"));
        assert!(!is_valid_agent_name("foo..bar"));
        assert!(!is_valid_agent_name("hello world!"));
    }

    #[test]
    fn create_worktree_uses_custom_name() {
        let repo = init_test_repo();
        let worktrees_root = repo.path().join("agents");
        let (branch, path) = create_worktree_from_start_point(
            repo.path(),
            &worktrees_root,
            "proj",
            None,
            Some("my-agent"),
        )
        .unwrap();
        assert_eq!(branch, "my-agent");
        assert!(path.ends_with("proj/my-agent"));
        assert!(path.exists());
    }

    #[test]
    fn create_worktree_generates_name_when_none() {
        let repo = init_test_repo();
        let worktrees_root = repo.path().join("agents");
        let (branch, path) =
            create_worktree_from_start_point(repo.path(), &worktrees_root, "proj", None, None)
                .unwrap();
        // Auto-generated names contain a dash (docker-style petname).
        assert!(branch.contains('-'), "expected dash in '{branch}'");
        assert!(path.exists());
    }

    #[test]
    fn create_worktree_from_start_point_uses_custom_name() {
        let repo = init_test_repo();
        let source = add_worktree(repo.path(), "src-branch");
        fs::write(source.join("marker.txt"), "data\n").unwrap();
        commit_all(&source, "add marker");
        let source_head = head_commit(&source).unwrap();

        let worktrees_root = repo.path().join("forks");
        let (branch, forked) = create_worktree_from_start_point(
            repo.path(),
            &worktrees_root,
            "proj",
            Some(&source_head),
            Some("my-fork"),
        )
        .unwrap();

        assert_eq!(branch, "my-fork");
        assert!(forked.ends_with("proj/my-fork"));
        assert_eq!(head_commit(&forked).unwrap(), source_head);
    }

    #[test]
    fn create_worktree_from_start_point_uses_named_base_branch() {
        let repo = init_test_repo();
        let feature = add_worktree(repo.path(), "feature");
        fs::write(feature.join("feature.txt"), "feature\n").unwrap();
        commit_all(&feature, "add feature marker");

        let main_head = head_commit(repo.path()).unwrap();
        let worktrees_root = repo.path().join("agents");
        let (_branch, agent) = create_worktree_from_start_point(
            repo.path(),
            &worktrees_root,
            "proj",
            Some("main"),
            Some("agent-from-main"),
        )
        .unwrap();

        assert_eq!(head_commit(&agent).unwrap(), main_head);
        assert!(!agent.join("feature.txt").exists());
    }

    // ── agent_name_char_map tests ───────────────────────────────

    #[test]
    fn agent_map_allows_valid_chars() {
        assert_eq!(agent_name_char_map("a", 1, 'b'), Some('b'));
        assert_eq!(agent_name_char_map("a", 1, '0'), Some('0'));
        assert_eq!(agent_name_char_map("a", 1, '-'), Some('-'));
        assert_eq!(agent_name_char_map("a", 1, '_'), Some('_'));
        assert_eq!(agent_name_char_map("a", 1, '/'), Some('/'));
    }

    #[test]
    fn agent_map_rejects_invalid_chars() {
        assert_eq!(agent_name_char_map("a", 1, '@'), None);
        assert_eq!(agent_name_char_map("a", 1, '.'), None);
        assert_eq!(agent_name_char_map("a", 1, '!'), None);
        assert_eq!(agent_name_char_map("a", 1, '#'), None);
    }

    #[test]
    fn agent_map_converts_space_to_dash() {
        assert_eq!(agent_name_char_map("a", 1, ' '), Some('-'));
    }

    #[test]
    fn agent_map_rejects_space_at_position_zero() {
        // Space maps to dash, but dash is rejected at position 0.
        assert_eq!(agent_name_char_map("", 0, ' '), None);
    }

    #[test]
    fn agent_map_first_char_must_be_alphanumeric() {
        // Rejected at position 0
        assert_eq!(agent_name_char_map("", 0, '-'), None);
        assert_eq!(agent_name_char_map("", 0, '_'), None);
        assert_eq!(agent_name_char_map("", 0, '/'), None);
        // Accepted at position 0
        assert_eq!(agent_name_char_map("", 0, 'a'), Some('a'));
        assert_eq!(agent_name_char_map("", 0, '1'), Some('1'));
        // Also rejected when inserting at position 0 in non-empty text
        assert_eq!(agent_name_char_map("abc", 0, '-'), None);
    }

    #[test]
    fn agent_map_prevents_double_slash() {
        // Inserting '/' right after an existing '/'
        assert_eq!(agent_name_char_map("a/", 2, '/'), None);
        // Inserting '/' right before an existing '/'
        assert_eq!(agent_name_char_map("a/b", 1, '/'), None);
        // Inserting '/' where no adjacent slash exists
        assert_eq!(agent_name_char_map("ab", 1, '/'), Some('/'));
    }

    #[test]
    fn parse_github_ssh_url() {
        assert_eq!(
            parse_github_owner_repo("git@github.com:octocat/Hello-World.git"),
            Some("octocat/Hello-World".to_string()),
        );
    }

    #[test]
    fn parse_github_ssh_url_no_git_suffix() {
        assert_eq!(
            parse_github_owner_repo("git@github.com:octocat/Hello-World"),
            Some("octocat/Hello-World".to_string()),
        );
    }

    #[test]
    fn parse_github_https_url() {
        assert_eq!(
            parse_github_owner_repo("https://github.com/octocat/Hello-World.git"),
            Some("octocat/Hello-World".to_string()),
        );
    }

    #[test]
    fn parse_github_https_url_no_git_suffix() {
        assert_eq!(
            parse_github_owner_repo("https://github.com/octocat/Hello-World"),
            Some("octocat/Hello-World".to_string()),
        );
    }

    #[test]
    fn parse_github_url_non_github() {
        assert_eq!(
            parse_github_owner_repo("git@gitlab.com:owner/repo.git"),
            None,
        );
    }

    #[test]
    fn parse_github_url_strips_extra_path() {
        // URLs with extra path segments after owner/repo
        assert_eq!(
            parse_github_owner_repo("https://github.com/octocat/Hello-World/tree/main"),
            Some("octocat/Hello-World".to_string()),
        );
    }

    #[test]
    fn parse_github_enterprise_https_url_preserves_host() {
        assert_eq!(
            parse_github_remote("https://github.example.com/octocat/Hello-World.git"),
            Some(GitHubRemote {
                host: "github.example.com".to_string(),
                owner_repo: "octocat/Hello-World".to_string(),
            }),
        );
    }

    #[test]
    fn parse_github_enterprise_ssh_url_preserves_host() {
        assert_eq!(
            parse_github_remote("git@github.example.com:octocat/Hello-World.git"),
            Some(GitHubRemote {
                host: "github.example.com".to_string(),
                owner_repo: "octocat/Hello-World".to_string(),
            }),
        );
    }

    #[test]
    fn parse_github_ssh_scheme_url_with_user_and_git_suffix() {
        assert_eq!(
            parse_github_remote("ssh://git@github.com/octocat/Hello-World.git"),
            Some(GitHubRemote {
                host: "github.com".to_string(),
                owner_repo: "octocat/Hello-World".to_string(),
            }),
        );
    }

    #[test]
    fn parse_github_ssh_scheme_url_without_git_suffix() {
        assert_eq!(
            parse_github_remote("ssh://git@github.com/octocat/Hello-World"),
            Some(GitHubRemote {
                host: "github.com".to_string(),
                owner_repo: "octocat/Hello-World".to_string(),
            }),
        );
    }

    #[test]
    fn parse_github_ssh_scheme_url_without_user() {
        assert_eq!(
            parse_github_remote("ssh://github.com/octocat/Hello-World.git"),
            Some(GitHubRemote {
                host: "github.com".to_string(),
                owner_repo: "octocat/Hello-World".to_string(),
            }),
        );
    }

    #[test]
    fn parse_github_ssh_scheme_url_drops_the_ssh_port() {
        // The port belongs to the ssh service, not to the host's API, and the
        // parsed host is handed to `gh`, so it must come back bare.
        assert_eq!(
            parse_github_remote("ssh://git@github.com:2222/octocat/Hello-World.git"),
            Some(GitHubRemote {
                host: "github.com".to_string(),
                owner_repo: "octocat/Hello-World".to_string(),
            }),
        );
    }

    #[test]
    fn parse_github_ssh_scheme_enterprise_host_is_preserved() {
        assert_eq!(
            parse_github_remote("ssh://git@github.example.com/octocat/Hello-World.git"),
            Some(GitHubRemote {
                host: "github.example.com".to_string(),
                owner_repo: "octocat/Hello-World".to_string(),
            }),
        );
    }

    #[test]
    fn parse_github_ssh_scheme_rejects_non_github_host() {
        // The parsed host is queried with `gh`, so a non-GitHub host must not
        // be accepted through the ssh:// spelling either.
        assert_eq!(
            parse_github_remote("ssh://git@gitlab.com/owner/repo.git"),
            None,
        );
        assert_eq!(
            parse_github_remote("ssh://git@gitlab.com:2222/owner/repo.git"),
            None,
        );
    }

    #[test]
    fn parse_github_documented_ssh_alt_host_normalizes_to_github_com() {
        // GitHub documents ssh.github.com on port 443 for networks that block
        // port 22. Both ssh spellings must resolve, and the host handed to
        // `gh` must be github.com because gh does not know the SSH alias.
        let expected = Some(GitHubRemote {
            host: "github.com".to_string(),
            owner_repo: "octocat/Hello-World".to_string(),
        });
        for url in [
            "ssh://git@ssh.github.com:443/octocat/Hello-World.git",
            "ssh://git@ssh.github.com/octocat/Hello-World.git",
            "git@ssh.github.com:octocat/Hello-World.git",
            "git+ssh://git@ssh.github.com/octocat/Hello-World.git",
            "ssh+git://git@ssh.github.com/octocat/Hello-World.git",
        ] {
            assert_eq!(parse_github_remote(url), expected, "url: {url}");
        }
    }

    #[test]
    fn parse_github_ssh_alt_host_is_only_accepted_over_ssh() {
        // GitHub publishes no HTTPS endpoint at ssh.github.com, and the alias
        // must be matched exactly rather than by prefix or suffix.
        for url in [
            "https://ssh.github.com/octocat/Hello-World.git",
            "https://git@ssh.github.com/octocat/Hello-World.git",
            "ssh://git@sshgithub.com/octocat/Hello-World.git",
            "ssh://git@x.ssh.github.com/octocat/Hello-World.git",
            "ssh://git@ssh.github.com.attacker.example/octocat/Hello-World.git",
        ] {
            assert_eq!(parse_github_remote(url), None, "url: {url}");
        }
    }

    #[test]
    fn parse_github_ssh_scheme_accepts_git_plus_ssh_spellings() {
        let expected = Some(GitHubRemote {
            host: "github.com".to_string(),
            owner_repo: "octocat/Hello-World".to_string(),
        });
        assert_eq!(
            parse_github_remote("git+ssh://git@github.com/octocat/Hello-World.git"),
            expected,
        );
        assert_eq!(
            parse_github_remote("ssh+git://git@github.com/octocat/Hello-World.git"),
            expected,
        );
    }

    #[test]
    fn parse_github_host_is_matched_case_insensitively_and_lowercased() {
        assert_eq!(
            parse_github_remote("git@GitHub.com:octocat/Hello-World.git"),
            Some(GitHubRemote {
                host: "github.com".to_string(),
                owner_repo: "octocat/Hello-World".to_string(),
            }),
        );
        assert_eq!(
            parse_github_remote("HTTPS://GitHub.Example.com/octocat/Hello-World.git"),
            None,
            "git treats schemes case-sensitively, so this is not an HTTPS remote",
        );
        assert_eq!(
            parse_github_remote("https://GitHub.Example.com/octocat/Hello-World.git"),
            Some(GitHubRemote {
                host: "github.example.com".to_string(),
                owner_repo: "octocat/Hello-World".to_string(),
            }),
        );
    }

    #[test]
    fn parse_github_ssh_scheme_url_tolerates_trailing_slash() {
        assert_eq!(
            parse_github_remote("ssh://git@github.com/octocat/Hello-World.git/"),
            Some(GitHubRemote {
                host: "github.com".to_string(),
                owner_repo: "octocat/Hello-World".to_string(),
            }),
        );
    }

    #[test]
    fn parse_github_https_url_does_not_leak_embedded_credentials() {
        assert_eq!(
            parse_github_remote("https://user:token@github.com/octocat/Hello-World.git"),
            Some(GitHubRemote {
                host: "github.com".to_string(),
                owner_repo: "octocat/Hello-World".to_string(),
            }),
        );
    }

    #[test]
    fn parse_github_ssh_scheme_url_does_not_leak_embedded_credentials() {
        assert_eq!(
            parse_github_remote("ssh://user:token@github.com/octocat/Hello-World.git"),
            Some(GitHubRemote {
                host: "github.com".to_string(),
                owner_repo: "octocat/Hello-World".to_string(),
            }),
        );
    }

    #[test]
    fn parse_github_url_rejects_file_and_local_paths() {
        assert_eq!(parse_github_remote("file:///some/path/repo.git"), None);
        assert_eq!(parse_github_remote("/some/path/repo.git"), None);
        assert_eq!(parse_github_remote("../sibling/repo"), None);
    }

    #[test]
    fn remote_github_repo_resolves_explicit_ssh_scheme_origin() {
        // `git remote get-url` reports this spelling when an
        // `url.*.insteadOf` rewrite maps onto an ssh base. Failing to parse it
        // makes both PR polling and manual PR linking report that the repo has
        // no GitHub origin, so no PR link ever appears.
        let repo = init_test_repo();
        run_git(
            repo.path(),
            &[
                "remote",
                "add",
                "origin",
                "ssh://git@github.com:2222/octocat/Hello-World.git",
            ],
        );

        assert_eq!(
            remote_github_repo(repo.path()),
            Some(GitHubRemote {
                host: "github.com".to_string(),
                owner_repo: "octocat/Hello-World".to_string(),
            }),
        );
    }

    // ── remote_default_branch tests ──────────────────────────────

    #[test]
    fn remote_default_branch_returns_none_for_local_only_repo() {
        let repo = init_test_repo();
        // A repo created with `git init` has no remotes, so origin/HEAD
        // doesn't exist and the function should return None.
        assert_eq!(remote_default_branch(repo.path()), None);
    }

    #[test]
    fn remote_default_branch_returns_branch_from_cloned_repo() {
        // Set up a "remote" bare repo and clone it, which auto-sets origin/HEAD.
        let bare_dir = tempfile::tempdir().unwrap();
        let bare = bare_dir.path();
        let run = |cwd: &Path, args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(cwd)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(bare, &["init", "--bare", "-b", "main"]);

        // Create a temporary non-bare repo, add a commit, push to the bare.
        let staging_dir = tempfile::tempdir().unwrap();
        let staging = staging_dir.path();
        run(staging, &["clone", bare.to_str().unwrap(), "."]);
        run(staging, &["config", "user.name", "test"]);
        run(staging, &["config", "user.email", "t@t"]);
        run(staging, &["commit", "--allow-empty", "-m", "init"]);
        run(staging, &["push", "origin", "main"]);

        // Now clone the bare repo — this sets origin/HEAD automatically.
        let clone_dir = tempfile::tempdir().unwrap();
        let clone = clone_dir.path();
        run(clone, &["clone", bare.to_str().unwrap(), "."]);

        assert_eq!(remote_default_branch(clone), Some("main".to_string()),);
    }

    #[test]
    fn fetch_origin_branch_updates_remote_tracking_base_ref() {
        let bare_dir = tempfile::tempdir().unwrap();
        let bare = bare_dir.path();
        run_git(bare, &["init", "--bare", "-b", "main"]);

        let staging_dir = tempfile::tempdir().unwrap();
        let staging = staging_dir.path();
        run_git(staging, &["clone", bare.to_str().unwrap(), "."]);
        run_git(staging, &["config", "user.name", "test"]);
        run_git(staging, &["config", "user.email", "t@t"]);
        fs::write(staging.join("file.txt"), "one\n").unwrap();
        commit_all(staging, "initial");
        run_git(staging, &["push", "origin", "main"]);

        let clone_dir = tempfile::tempdir().unwrap();
        let clone = clone_dir.path();
        run_git(clone, &["clone", bare.to_str().unwrap(), "."]);

        fs::write(staging.join("file.txt"), "two\n").unwrap();
        commit_all(staging, "remote update");
        run_git(staging, &["push", "origin", "main"]);

        fetch_origin_branch(clone, "main").unwrap();

        assert_eq!(
            remote_tracking_ref_for_branch(clone, "main").as_deref(),
            Some("origin/main")
        );
        assert_eq!(preferred_rebase_base_ref(clone, "main"), "origin/main");
        let (_ahead, behind) = ahead_behind(clone, "HEAD", "origin/main").unwrap();
        assert_eq!(behind, 1);
    }

    // ── switch_branch tests ──────────────────────────────────────

    #[test]
    fn switch_branch_switches_on_clean_tree() {
        let repo = init_test_repo();
        run_git(repo.path(), &["branch", "feat"]);
        assert_eq!(current_branch(repo.path()).unwrap(), "main");

        switch_branch(repo.path(), "feat").unwrap();

        assert_eq!(current_branch(repo.path()).unwrap(), "feat");
    }

    #[test]
    fn switch_branch_errors_when_target_missing() {
        let repo = init_test_repo();
        let err = switch_branch(repo.path(), "does-not-exist").unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("git switch does-not-exist failed"),
            "expected failure message, got: {msg}"
        );
    }

    #[test]
    fn switch_branch_preserves_unrelated_untracked_files() {
        let repo = init_test_repo();
        run_git(repo.path(), &["branch", "feat"]);
        fs::write(repo.path().join("scratch.txt"), "unrelated\n").unwrap();

        switch_branch(repo.path(), "feat").unwrap();

        assert_eq!(current_branch(repo.path()).unwrap(), "feat");
        assert_eq!(
            fs::read_to_string(repo.path().join("scratch.txt")).unwrap(),
            "unrelated\n"
        );
    }

    #[test]
    fn switch_branch_errors_when_unstaged_changes_would_be_overwritten() {
        let repo = init_test_repo();
        // Create a tracked file on main.
        fs::write(repo.path().join("a.txt"), "main-v1\n").unwrap();
        commit_all(repo.path(), "add a.txt on main");

        // Fork feat branch with a different version of a.txt. Uses `switch
        // -c` to both create and switch to the branch; switch_branch is not
        // exercised here — that's the subject under test below.
        run_git(repo.path(), &["switch", "-c", "feat"]);
        fs::write(repo.path().join("a.txt"), "feat-v1\n").unwrap();
        commit_all(repo.path(), "modify a.txt on feat");

        // Back on main, introduce unstaged changes to a.txt.
        run_git(repo.path(), &["switch", "main"]);
        fs::write(repo.path().join("a.txt"), "dirty\n").unwrap();

        // Switching to feat should refuse because it would overwrite.
        let err = switch_branch(repo.path(), "feat").unwrap_err();
        let msg = format!("{err:#}").to_lowercase();
        assert!(
            msg.contains("overwritten") || msg.contains("would be"),
            "expected conflict error, got: {msg}"
        );
    }

    #[test]
    fn pull_branch_switches_to_requested_branch_before_pull() {
        let bare_dir = tempfile::tempdir().unwrap();
        let bare = bare_dir.path();
        run_git(bare, &["init", "--bare", "-b", "main"]);

        let staging_dir = tempfile::tempdir().unwrap();
        let staging = staging_dir.path();
        run_git(staging, &["clone", bare.to_str().unwrap(), "."]);
        run_git(staging, &["config", "user.name", "test"]);
        run_git(staging, &["config", "user.email", "t@t"]);
        run_git(staging, &["commit", "--allow-empty", "-m", "init"]);
        run_git(staging, &["push", "origin", "main"]);
        run_git(staging, &["switch", "-c", "feature"]);
        run_git(staging, &["commit", "--allow-empty", "-m", "feature"]);
        run_git(staging, &["push", "origin", "feature"]);

        let clone_dir = tempfile::tempdir().unwrap();
        let clone = clone_dir.path();
        run_git(clone, &["clone", bare.to_str().unwrap(), "."]);
        run_git(clone, &["switch", "feature"]);
        assert_eq!(current_branch(clone).unwrap(), "feature");

        pull_branch(clone, "main").unwrap();

        assert_eq!(current_branch(clone).unwrap(), "main");
    }

    #[test]
    fn has_tracked_changes_ignores_untracked_files() {
        let repo = init_test_repo();

        fs::write(repo.path().join("scratch.txt"), "untracked\n").unwrap();
        assert!(!has_tracked_changes(repo.path()).unwrap());

        fs::write(repo.path().join("tracked.txt"), "clean\n").unwrap();
        commit_all(repo.path(), "add tracked file");
        assert!(!has_tracked_changes(repo.path()).unwrap());

        fs::write(repo.path().join("tracked.txt"), "dirty\n").unwrap();
        assert!(has_tracked_changes(repo.path()).unwrap());
    }
}
