# The Starting Point section

Status: accepted
Branch: `Update-Scratch-Section`

## Decisions

- Label: **Starting Point**.
- Placement: top of the left pane.
- Role: always an orchestrator, with no opt-out for new starting agents.
- Right pane: show the Mission view when it has content, hide it when empty.
- Storage: no migration. Existing scratch projects are disposable, so the storage
  directory and internal identifiers can be renamed outright instead of carrying a
  compatibility path.

## Summary

Replace the always-visible **Scratch** group with a first-class **Starting Point**
section at the top of the sidebar. A starting agent is always an **orchestrator**
created before the work has a project. It is the entry point for:

- cross-repository work that needs orchestration,
- system troubleshooting that spans repositories or yvo itself,
- exploring an idea that does not belong to any project yet.

The section keeps the existing storage and lifecycle machinery, but the user-facing
model changes from "an ad-hoc worker with no repo" to "a mission that has not found
its home yet."

## Do I agree that it should always be an orchestrator?

Yes, for this section. The reasons line up with the three use cases:

1. A starting workspace has no git repository. A worker would have no code to own
   and no branch to produce, so "worker" is the wrong default and the wrong mental
   model.
2. Cross-repo work and system troubleshooting are coordination problems. The agent
   should inspect read-only and delegate every code change into the right
   repository.
3. Exploration is research plus a written plan, not a worktree full of edits.

There is one boundary we should state explicitly: **Starting Point is not a code
sandbox.** If the user wants a throwaway script or a prototype, they should create
or pick a project. That keeps the role invariant honest and avoids turning the
section into a second, worse kind of worktree.

This also means we should remove the **Orchestrator (coordinate only)** checkbox
from the starting-agent creation flow. The role is a property of the section, not a
decision the user makes at name time. Project agents keep their checkbox.

## Naming

Recommended label: **Starting Point**.

Why not just "Starting": "Starting" reads as a verb or a status. "Starting Point"
reads as a place, and the section is a place where a mission begins. It also pairs
naturally with "this agent has no project yet."

Alternatives considered:

| Label | Notes |
| --- | --- |
| Starting Point | Recommended. Clear noun, matches "start here". |
| Starting | Short, but grammatically awkward as a group label. |
| New Work | Clear, but sounds like a ticket queue. |
| Workbench | Evocative, but does not communicate "no project yet". |
| Open Work | Good for unassigned work, less good for exploration. |

Make the label a display constant first. If we later want it configurable, add
`ui.starting_section_label = "Starting Point"` rather than hardcoding a second
concept.

## Where it lives in the sidebar

Move the section to the **top** of the left pane, above the project groups. It is
the entry point, so it should be the first thing the eye lands on.

Two display states:

- **Empty:** `▾ Starting Point (orchestrator)` followed by a single compact row,
  `＋ Start something new`.
- **Populated:** `▾ Starting Point (orchestrator)` followed by the starting agent
  rows, then a plain rule before the projects.

The header stays selectable and collapsible. Enter on the header, or on the empty
action row, opens the create prompt.

Why not keep it at the bottom: at the bottom it reads as an afterthought or a
cleanup area. The user's framing is "this is where I begin," so top placement is
the stronger match. The cost is that projects shift down by one row when the
section is empty; the compact empty state keeps that cost small.

## Creating a starting agent

Prompt title: **Start a Mission**.

Fields:

- `Name this starting point:` — used for the row title and the folder name, same
  sanitization as today.
- No role checkbox. The context line states that the agent is a coordinate-only
  orchestrator, so the role is visible without offering a decision.
- The existing randomized pet-name checkbox, if we keep it.

Context copy:

> Starts a coordinate-only orchestrator in its own starting folder. It has no
> repository. Use it for cross-repo work, system troubleshooting, or exploring an
> idea; delegate code changes into any project or repository.

The prompt should not mention "scratch" anywhere. The folder is a **starting
folder** or **notebook**, not a scratch workspace.

## What the agent is told

Starting agents get a tailored orchestrator contract instead of the generic
project-orchestrator contract. yvo writes it to an `AGENTS.md` file in the
starting folder when the agent is created, so providers that load `AGENTS.md`
receive the role as context at launch instead of spending a startup prompt
turn. It says, in addition to the existing coordinate-only rules:

- You have no repository. Do not treat the starting folder as a code worktree;
  notes and plans are fine.
- The only file in the starting folder at launch is yvo's generated
  `AGENTS.md`; do not inspect the folder for context.
- When a task needs repository context, inspect registered projects and
  arbitrary checkouts read-only.
- Delegate code changes with `yvo agent delegate --project <id>` or
  `--repo <path>`.
- Keep the mission plan in the starting folder so the work survives a resume.
- When the work finds a home, tell the user which project should own it.

The generated file is yvo-managed and is excluded when the mission is promoted
or attached to a project, so Starting Point rules never leak into a project or
overwrite a project's own `AGENTS.md`. Fresh starting-agent launches do not get
a startup handoff prompt; project orchestrators keep the generic
`orchestrator_contract_prompt()` in `src/app/control.rs`.

## The right pane

Today the right pane is hidden for starting agents unless the mission has content.
The section becomes much more useful if the right pane shows a **Mission** view
for a selected starting agent:

- mission title and starting-folder path,
- the delegation tree across repositories,
- the repositories touched by the mission,
- the existing pull-request rollup,
- a short empty state when no work has been delegated yet.

Show the pane when it has content (children, repositories, or PRs). Hide it when
the mission is empty, unless the user has opted into always showing it. Rename
`ui.hide_scratch_right_pane` to `ui.hide_starting_right_pane`, keeping the old key
as a deprecated alias.

This gives the section a real identity in the UI instead of a blank center with a
hidden right pane.

## Lifecycle: when the work finds a home

The existing conversion paths stay, but their language changes:

| Old command | New command | Meaning |
| --- | --- | --- |
| Convert Scratch to Project | Promote Starting Point to Project | Create a project from the starting folder and re-home the mission. |
| Move Scratch to Project | Attach Starting Point to Project | Copy the work into a fresh worktree of an existing project. |

Because the agent is coordinate-only, promotion is about **giving the mission a
home**, not about rescuing a pile of code. If the starting folder only contains
notes and briefs, promotion can still initialize a project; if it contains code
from an exploration, the existing copy-and-commit behavior handles it.

Keep both actions in the command palette. Do not make them prominent in the main
section; promotion is a lifecycle event, not the everyday action.

## Commands, keys, and config

User-facing labels change. Internal identifiers should be handled carefully so
existing configs do not break.

- `new-scratch-agent` → `new-starting-agent` (keep the old name as an alias).
- `convert-scratch-to-project` → `promote-starting-point` (alias the old name).
- `move-scratch-to-project` → `attach-starting-point` (alias the old name).
- `ui.hide_scratch_right_pane` → `ui.hide_starting_right_pane` (accept the old key,
  write the new one, document the rename in the config comments).
- Update the help overlay and command palette text; the `?` overlay remains the
  authoritative key reference.

## Internal naming and data model

There is no migration burden: existing scratch projects are disposable. That lets
us rename the internal concepts and the storage location in one change instead of
carrying a compatibility path.

- Rename the constant and helpers: `SCRATCH_PROJECT_ID` → `STARTING_PROJECT_ID`,
  `SCRATCH_PROJECT_NAME` → `STARTING_PROJECT_NAME`, `is_scratch()` →
  `is_starting()`, `scratch_project()` → `starting_project()`, `scratch_root()` →
  `starting_root()`, and the `Scratch` left-item / request / conversion types.
- Use a new reserved id, `__yvo_starting__`, so old `__yvo_scratch__` rows are
  clearly legacy. They are ignored at load time rather than migrated.
- Store new starting folders under `starting/` instead of `scratch/`. The old
  `scratch/` directory is left on disk for the user to delete.
- New starting agents are always `AgentRole::Orchestrator`; the create path
  enforces it.
- Starting agents cannot be forked, and split-out targets a project, so neither
  path can downgrade the role.

Legacy scratch sessions and delegations are filtered out of the runtime at load
so they cannot auto-reopen or surface stale pending work. Their SQLite rows and
the old `scratch/` folder are left for the user to delete.

## What changes in the code

Touch points:

- `src/model.rs`: `STARTING_PROJECT_ID`, `STARTING_PROJECT_NAME`,
  `LEGACY_STARTING_PROJECT_ID`, `is_starting()`.
- `src/app/mod.rs`: `LeftItem::Starting*` variants, top placement, selection
  targets, `starting_project()`, mission-content detection, legacy-row filtering.
- `src/app/render.rs`: header label, empty state, name prompt, mission summary,
  promotion dialogs.
- `src/app/sessions.rs`: create prompt, promotion prompt copy, palette actions.
- `src/app/input.rs`: header activation, empty-row activation, hidden role control.
- `src/app/workers.rs`: create-job role enforcement and status messages.
- `src/app/control.rs`: tailored starting-orchestrator contract and
  `AGENTS.md` writer.
- `src/config.rs`: renamed right-pane key with alias, config comments.
- `src/keybindings.rs`: command labels, palette names, and legacy aliases.
- `README.md`, `docs/user-guide.md`: replace the Scratch story.
- `docs/design/orchestrator-agents.md`: the target-rejection rule now names
  Starting Point.

Tests added or updated:

- Left-item ordering: the empty section sits at the top; a populated section
  precedes projects; collapse still works.
- Creating a starting agent always yields `AgentRole::Orchestrator`, even if a
  caller passes `Worker`, and the prompt cannot toggle the role.
- The mission summary and PR rollup render inside the starting pane.
- Config alias: the old key still parses, the new key is written.
- Keybinding aliases: old action names remain recognized.
- Prompt and status copy use Starting Point language.

## Resolved questions

1. **Legacy cleanup:** old `scratch/` data is left on disk and old
   `__yvo_scratch__` rows are ignored rather than migrated. The user can delete
   the old directory.
2. **Mission pane:** both delegated children and PRs count as content, so the pane
   opens as soon as the mission has work to show.
