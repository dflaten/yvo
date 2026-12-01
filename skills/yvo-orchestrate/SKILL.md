---
name: yvo-orchestrate
description: Delegate parts of a coding task to child agents in yvo, then wait for their results and integrate or follow up. Use when a task spans multiple worktrees, repositories, or independent chunks of work.
---

# Yvo Orchestrate

Use this skill when the current task is large enough that independent child
agents should work in parallel or in separate repositories. Yvo owns the
worktrees, branches, and sessions; do not run `git worktree add` yourself.

## Your role

Check `YVO_AGENT_ROLE` before deciding what you are allowed to do.

- **`orchestrator`**: coordinate only. Do not edit files, run formatters, stage,
  commit, merge, or push in your own worktree. Every code change belongs to a
  worker child. Your worktree is a control surface, not an implementation
  surface.
- **`worker`** (or unset): you own your worktree and may edit, test, commit, and
  push there. You may still delegate independent sub-tasks of your own.

Using `yvo agent delegate` does not turn a worker into a read-only orchestrator.
Only the role does. If your launch prompt says you are the orchestrator, or
`YVO_AGENT_ROLE=orchestrator`, follow the coordinate-only rules below.

## Workflow

1. Inspect read-only first. Use `git status --porcelain`, `git log`, `git diff`,
   `rg`, and file reads to understand the task. Do not modify anything while
   inspecting.
2. Identify independent chunks. Each chunk should have a clear deliverable and
   a small set of files or a single repository.
3. Decide the base for each child:
   - `--same-repo --base-mode parent-head` to continue from your committed work.
   - `--same-repo --base-mode leading` to start from the project leading branch.
   - `--same-repo --base-mode parent-snapshot` to include your uncommitted work.
   - `--project <name>` for another yvo project.
   - `--repo <path>` for an unregistered checkout.
4. Write a self-contained brief. The child does not inherit your conversation.
   Include context, target files, acceptance criteria, boundaries, and the
   source branch/worktree for reference.
5. Spawn the children. `delegate` returns after queueing by default. Workers
   launch in the configured build mode by default. Pass `--mode build` only
   when your provider defines that profile and you want to override a plan
   default explicitly; otherwise omit the flag:

```bash
"${YVO_BIN:-yvo}" agent delegate \
  --same-repo \
  --title "Add ledger entries" \
  --name ledger-entries \
  --base-mode parent-head \
  --mode build \
  --brief-file - \
  --json <<'BRIEF'
Implement the ledger entries and tests. Do not touch the checkout UI.
BRIEF
```

6. Wait for results. Keep each wait below your provider's tool timeout. Exit
   code 2 means the wait timed out and you should call it again, not that the
   children failed:

```bash
"${YVO_BIN:-yvo}" agent wait --all --timeout 100 --json
```

7. Read the results and inspect the delegated diffs in yvo:

```bash
"${YVO_BIN:-yvo}" agent result --delegation <id> --json
```

8. If a child is `blocked`, answer it and wait again:

```bash
"${YVO_BIN:-yvo}" agent followup --delegation <id> --text-file -
```

9. Integrate completed same-repo children only after review:

```bash
"${YVO_BIN:-yvo}" agent integrate --session <child-session-id> --json
```

If integration returns `integration_requires_user`, ask the user to integrate
from the UI or CLI. Do not edit the parent worktree yourself.

Cross-repository children land through their own commits and pull requests.
Yvo does not merge across repositories.

## Rules

- **Coordinate only when `YVO_AGENT_ROLE=orchestrator`.** Never fix a child's
  code yourself, even a one-line fix. Send a follow-up or delegate a new child.
- Work only in your own worktree when you are a worker. Do not edit a child's
  worktree.
- Give each child a non-overlapping scope when possible. Parallel children in
  one repository can conflict when integrated.
- Use `--name` for deterministic retries. If a request times out, retry with
  the same name/request key instead of creating duplicate work.
- Do not use `git worktree add`, `git branch -D`, or manual worktree cleanup.
- Report the child ids, results, and any integration outcome to the user.
- If `YVO_BIN` or `YVO_SESSION_ID` is missing, you are not running inside yvo;
  ask the user to start the agent from yvo.

## Command Reference

```text
yvo agent delegate [options]
  --same-repo | --project <id|name> | --repo <path>
  --title <text> --name <branch> --brief-file <path|->
  --base-mode leading|ref|parent-head|parent-snapshot|sibling-head
  --base <ref> --base-session <id>
  --provider <name> --mode <name> --request-key <key>
  --wait-for-launch --no-wait --timeout <seconds> --json

yvo agent status [--session <id>|--delegation <id>] [--json]
yvo agent tree   [--session <id>|--delegation <id>]
yvo agent wait   [--all|--any|--until started] [--timeout <seconds>]
yvo agent result --delegation <id> [--full] [--json]
yvo agent finish --status success|failed|blocked --summary-file <path|->
yvo agent followup --delegation <id> --text-file <path|->
yvo agent cancel --delegation <id> [--subtree]
yvo agent integrate --session <child-session-id>
```
