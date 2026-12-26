# yvo User Guide

[Back to README](../README.md)

## Table Of Contents

- [Why yvo?](#why-yvo)
- [How It Works](#how-it-works)
- [Bring Any CLI](#bring-any-cli)
- [Startup Commands](#startup-commands)
- [Macros](#macros)
- [Git Integration](#git-integration)
- [Companion Terminals](#companion-terminals)
- [Forking Sessions](#forking-sessions)
- [Delegated Worktrees](#delegated-worktrees)
- [Command Palette](#command-palette)
- [Logging](#logging)

## Why yvo?

Most AI coding tools give you one agent in one directory. yvo gives you **unlimited agents across unlimited worktrees**, all visible at once. Spawn five agents on five branches and let them work in parallel. Fork a session to try a different approach without losing the original. Open companion terminals next to your agents for builds, tests, or just poking around.

Every agent runs through a PTY, the same pseudo-terminal your shell uses. That means the CLI tool (Claude, Codex, OpenCode, or others) runs like it would in your regular terminal. Your MCP servers, hooks, skills, slash commands, and permission dialogs all work.

## How It Works

yvo organizes work around **projects** (git repos) and **agents** (worktree sessions). When you create an agent, yvo branches off a new git worktree so the agent has its own isolated copy of the code. No conflicts with your main checkout, no stepping on other agents' changes.

Not every session starts as a project. The left pane always shows a **Starting Point** section at the top. A starting agent is a coordinate-only orchestrator that runs in its own folder under yvo's data directory and is not attached to a git repository. Use it for cross-repository work that needs orchestration, troubleshooting the system across repositories, or exploring an idea that does not belong to any project yet. Starting agents support the same provider launch, resume, terminal, macro, rename, and delete workflows as project agents, but the right pane shows a mission view instead of files and diffs.

Starting agents are always **orchestrators**: they inspect read-only and delegate every code change to a worker. Each new starting folder gets a yvo-managed `AGENTS.md` with the orchestrator contract, so agents that load `AGENTS.md` start with their role already in context and you can send the mission immediately instead of waiting for a startup prompt turn. There is no role checkbox in the Starting Point prompt, because the role is part of what the section means. Starting Point is not a code sandbox; if you want a throwaway script or prototype, create or pick a project.

When starting work grows into something real, use `promote-starting-point` to turn it into a new project: yvo copies the files to a destination you choose, initializes git with an initial commit, registers the project, creates a managed worktree, and repoints the existing session. Use `attach-starting-point` to instead copy the work into a fresh worktree of an existing project; files that only exist in that project are kept. Both actions skip the generated Starting Point `AGENTS.md` so it does not leak into the project or overwrite the project's own instructions, and both keep the original starting folder as a backup; inactive unreferenced starting folders are removed by the same `cleanup-worktrees` review flow as old worktrees.

Already have a Git worktree you want yvo to use? The `new-agent-from-worktree` command in the palette lets you pick from existing worktrees for the selected project. If the worktree is already managed by yvo, yvo reuses it and reconnects like a continuable session; if it's outside yvo's managed worktree directory, yvo copies it into a fresh managed worktree first so the original checkout is left alone.

The interface has three panes:

- **Left:** your projects and agent sessions
- **Center:** the agent's live terminal output (or a file diff)
- **Right:** changed files, staging, and diffs

Tab between panes. Resize them with keyboard or mouse. Collapse the sidebar or git pane when you want more room. Go fullscreen with interactive mode.

The left pane can be searched. Press the search key in the projects pane (or run `search-projects` from the command palette) and type to narrow the list down to the projects and agents that match. Matching is fuzzy and case-insensitive, so `auth` finds `fix-auth` and `auth-rewrite` alike, and every word of the query has to match something. Enter applies the filter, Esc clears it again, and the arrow keys move through the results while you type. Besides project and agent names, the search also looks at branch names, providers, agent status, and filesystem paths, so `claude` lists every Claude agent. Paths only match literal fragments (for example `worktrees/yvo`), never fuzzy subsequences, so a short query cannot accidentally match every worktree through its path. A project whose name matches keeps all of its agents in the result, while a project that only has matching agents shows just those.

## Bring Any CLI

Any terminal command can be a provider. The built-in defaults include Claude, Codex, and OpenCode, but adding your own is a config-only change:

```toml
[providers.my-agent]
command = "my-cool-agent"
args = ["--some-flag"]
resume_args = ["--continue"]
initial_prompt_args = ["--prompt", "{prompt}"]
```

Set `resume_args` and yvo can reconnect to detached or crashed sessions. Omit it if your CLI doesn't support resuming; yvo will just relaunch it. Use `{provider_session_id}` for CLIs that need their own persisted session id; OpenCode uses this by default so yvo can pass `--session <id>` instead of the unsafe global `--continue`.

Set `initial_prompt_args` when your CLI can start an interactive session with an initial prompt, such as Codex's positional prompt, Claude's positional prompt, or Copilot's `-i`. At least one argument must contain `{prompt}`. Yvo expands the placeholder and passes the contract or handoff prompt on the command line, so the agent starts working immediately instead of waiting for an Enter keypress. Set it to `[]` to switch back to typing the prompt into the PTY after the agent starts. Custom providers that omit it also fall back to typing; stock provider blocks restore their default when the key is removed, so use `[]` there to opt out.

OpenCode ships with `initial_prompt_args = []`. OpenCode 2 can create a session from its `--prompt` flag on the built-in `build` agent before configured agents finish loading, which bypasses `default_agent` and any custom agents for that session. Launching OpenCode bare and typing the handoff prompt after its TUI starts keeps the same agent configuration a normal `opencode` session would use.

Providers that keep session ids in a local store can tell yvo where to find them with `[providers.<name>.session_discovery]`. The `sqlite` strategy reads one or more database files and tables, while the `json` strategy searches directories recursively. OpenCode ships with a SQLite default that checks the current `session_v2` table and the legacy `session` table. Yvo uses the discovered id for `{provider_session_id}` and auto-reopen. Set `strategy = "none"` to disable discovery for a provider.

When a provider supports resume args, yvo can auto-reopen agents that were still running when the app exited. A normal agent exit with status code 0 is treated as intentional and will not be reopened. The feature is off by default; enable it globally with `[ui].auto_reopen_agents = true`, opt out a project with `auto_reopen_agents = false` in its `[[projects]]` entry, or use the `toggle-project-auto-reopen-agents` and `toggle-agent-auto-reopen` palette commands for project and per-agent opt-outs.

Switch providers from the command palette. yvo sticks to one agent per worktree, so provider changes happen in place:

- **`change-agent-provider`** swaps the *selected* worktree's provider on next launch. If the agent is still running, yvo records your choice and warns you — the running agent keeps going until you exit and relaunch it, at which point it spawns with the new provider. If you've used that provider on this worktree before, yvo passes its `resume_args` so you pick up the previous conversation instead of starting fresh.
- **`change-default-provider`** picks the global fallback provider for *new* agent sessions in projects without a project-specific override. Existing agents keep their current provider; to move a running one, use `change-agent-provider` after stopping it.
- **`change-project-default-provider`** picks the provider future agents should use for the selected project only, or lets that project inherit the global fallback again.

The header shows `default provider: …` when the selected project inherits the global fallback. If a project has its own override, the header shows `project provider: …` plus `global default: …`. It also adds `current provider: …` when the selected agent is using a different one, so you always know which CLI you're talking to.

Project-specific provider defaults are managed from inside yvo with `change-project-default-provider`; `config.toml` only stores the global fallback.

## Startup Commands

Some projects need a little ceremony before an agent is useful. JavaScript projects want `npm install`, Rust projects may want a cache warmup, and some repos come with a setup script because apparently suffering builds character. Configure a project startup command and yvo runs it in the new agent worktree before launching the provider.

```toml
[[projects]]
id = "00000000-0000-0000-0000-000000000000"
path = "$HOME/projects/web-app"
name = "web-app"
env = { EDITOR = "true", API_KEY = "${FOOBAR_API_KEY}" }
startup_command = """
npm install
npm run build:types
ln -sfn "$YVO_WORKTREE_PATH/.env.local" .env
"""

[startup_command_terminal]
command = "$SHELL"
args = ["-l", "-c"]
```

You can edit the command from the palette with `configure-startup-command`, or keep it in `config.toml` with the rest of your project intent. The multiline editor is not pretending to be fancy: yvo passes the whole block as one script string to your configured shell, and shells already know that newlines separate commands. Put `npm install`, symlink setup, cache priming, or whatever tiny ritual your repo demands in there.

Global env goes in the top-level `[env]` table and applies to every project:

```toml
[env]
EDITOR = "true"
API_KEY = "${FOOBAR_API_KEY}"
```

Project `env` values override global keys, because sometimes one repo deserves special treatment and the rest of your machine should not have to hear about it. Edit the global set from the palette with `configure-global-env`, and edit the selected project with `configure-project-env`.

Project paths support `$HOME`, `${HOME}`, and `~` so the file can travel between machines without hardcoding your username like a tiny portability crime. Env values are passed to new agent PTYs, companion terminals, and startup commands. Values support the same `$VAR` and `${VAR}` expansion, so `API_KEY = "${FOOBAR_API_KEY}"` copies a secret from the parent environment while `EDITOR = "true"` can keep agents out of interactive editors. A terminal or agent may still start a shell that evaluates your profile files again; if those files reconfigure the same variables, yvo cannot prevent that. Write shell defaults so they keep incoming values when present:

```bash
export VISUAL="${VISUAL:-nvim}"
export EDITOR="${EDITOR:-$VISUAL}"
```

The startup command itself runs through your configured shell, so shell environment expansion works inside the command (`$HOME`, `${VAR}`, `$PATH`, `$EDITOR`, and friends). It runs with the agent worktree as the current directory, so relative paths point at the new checkout and normal shells report that through `$PWD`. yvo also sets `YVO_PROJECT_PATH`, `YVO_WORKTREE_PATH`, `YVO_AGENT_ID`, `YVO_AGENT_BRANCH`, `YVO_PROVIDER`, and `YVO_STARTUP_COMMAND_LOG` for scripts that want to know where they are and who invited them.

If the command fails, yvo still creates the agent. The failure shows in the status line, because setup scripts are allowed to be dramatic but not allowed to block the show. Use `read-startup-command-logs` to open the latest log, and `rerun-startup-command-on-agent` when the fix is obvious and you want the machine to try again.

## Macros

Tired of typing the same prompt over and over? Turn it into a macro. Macros are reusable text snippets you trigger from a quick-select bar. The macro bar opens from any pane, even before a session is selected; each macro's target decides where it runs. Run a terminal macro from the agent pane, or an agent macro from the terminal pane. If the target isn't running, yvo launches it first, then runs the macro in the background and shows a session badge plus a status hint with the key to view the result.

Macros that need context you don't currently have are shown dimmed with the reason in the macro bar. Agent, terminal, and active-pane macros need a selected agent session; Starting Point macros can always run because they create their own agent. Macros that can run in the current context are listed first, so Starting Point macros appear at the top before a session is selected.

```toml
[macros]
"Review" = { text = "review this code for bugs and security issues", description = "Hunt for bugs in the current diff", surface = "agent", submit = true }
"Build" = { text = "cargo build --release 2>&1", description = "Compile the release binary", surface = "terminal" }
"Ship it" = { text = "run all tests, fix failures, then commit", description = "Test, fix, and commit", surface = "both", submit = true }
"Plan mission" = { text = "run the planning skill", description = "Start a Starting Point agent with the planning skill", surface = "starting", submit = true, focus_on_launch = false, ask_name = true }
```

`description` is an optional one-line summary shown beside the macro name in the macro bar and editor. It makes a long list scannable; macros without one fall back to a preview of their text.

`surface = "agent"` always sends to the agent, `surface = "terminal"` always sends to a companion terminal, `surface = "both"` sends to whichever pane is active when the macro runs, and `surface = "starting"` creates a new Starting Point agent named after the macro and sends the macro text to it. Set `submit = true` to press Enter after sending so the prompt or command runs immediately; leave it out to inspect or edit the text before submitting. When a Starting Point macro has `submit = true`, yvo passes the text through the provider's configured `initial_prompt_args` when supported, so the new agent starts with the prompt without racing its terminal startup. Providers without initial-prompt support (including stock OpenCode) wait for the agent's output to settle and then type the text and press Enter.

For `surface = "starting"`, set `ask_name = true` to open the Starting Point name prompt when the macro runs instead of naming the new agent after the macro. The macro only starts after you confirm the name.

Set `focus_on_launch = true` or `false` on an individual macro to override the global `[ui] macro_focus_on_launch` setting. For example, a Starting Point macro can stay in the background even when your global macro setting jumps to the target. In the macro editor, use Ctrl-F to toggle focus and Ctrl-A to toggle the name prompt.

## Git Integration

The right pane lists changed files, opens syntax-highlighted diffs, and keeps queued agent comments for selected diff lines until you send them to the agent. Git actions like staging, pushing, and pulling are still available from the files pane and command palette.

**AI commit messages:** Stage your changes, hit a key, and yvo sends the diff to your provider in oneshot mode. It drafts a commit message using Conventional Commits, you tweak it (or don't), and commit. The prompt is customizable once in `config.toml` for the whole app.

**PR tracking:** With the `gh` CLI installed, yvo tracks pull requests for your agent branches and shows status pills right in the interface. The right pane gets a focusable **Pull Requests** section above Changes that lists the selected worktree's PRs, its detected stack, and PRs from related agents in other repos. Select a mission's orchestrator and the section rolls up the PRs from every agent in that mission, including a starting orchestrator whose children work in repositories. Stack parents are detected automatically from each PR's base branch; the command palette can link a parent manually when a stack was created outside yvo. yvo tracks PRs created by your agents, so agent skills and prompts remain in control of the PR title, body, and base branch. Agents can also run `yvo pr list` to inspect related PRs and `yvo pr link <url|#num>` to associate a PR with their worktree explicitly.

## Companion Terminals

Each agent gets its own companion terminal: a separate shell session in the same worktree. Use it for builds, tests, git operations, or anything else you'd normally do in a terminal. You can spawn multiple companion terminals per agent.

When an agent prints a command or script you want to run, select the text in the agent output and run `paste-selection-to-terminal` from the command palette. yvo opens or reuses that agent's companion terminal and pastes the selection without submitting it, so you can inspect or edit before pressing Enter. The reverse works too: select terminal output and run `paste-selection-to-agent` to paste it back into the owning agent without submitting it.

## Forking Sessions

See an agent going down the wrong path? Fork it. yvo creates a new worktree with the current files copied over so you can try a different approach without losing the original session. It's branching, but for your AI conversations.

## Delegated Worktrees

An agent can delegate part of a task to a child agent in the same repository or
another project. The parent and its descendants appear together in the
**Orchestrated work** section of the sidebar, nested by depth. The origin agent is
removed from its project tree and becomes the selectable mission heading. Its
project header stays in the sidebar, and moves under the **Projects with no
agents** separator when the project has no other agents and that grouping is
enabled.

Use `yvo agent delegate --help` for the command. The legacy `split-out` alias
still works. Same-repo delegations default to the parent's HEAD; use
`--base-mode leading` or `--base-mode parent-snapshot` when the child should
start somewhere else. Cross-repo delegations default to the target project's
leading branch.

Delegated workers launch in the provider's `build` launch profile by default
when that profile is configured (`[orchestration] delegated_agent_mode = "build"`),
which keeps a child from inheriting a provider default of plan or read-only mode.
Custom providers without a build profile fall back to plain provider args. Pass
`--mode build` to select the profile explicitly, or `--mode none` to launch with
the provider's plain args. Providers define named profiles in
`[providers.<name>.launch_modes]`.

Starting agents are always orchestrators because they are the cross-repository
control surface for delegated work. There is no role checkbox in the Starting
Point prompt.

Agents created with the **Orchestrator** checkbox coordinate instead of editing:
they are expected to inspect read-only, delegate every code change to a worker,
review results, and ask the user to integrate when agent integration is disabled.
A mission can span repositories, so its **Orchestrated work** heading and mission
row use the origin agent's branch name rather than the source project name. Child
rows still show their own project so multi-repo work stays clear. Starting
missions have no repository branch and keep their display title.

Each child gets a durable brief and reports back with `yvo agent finish`. The
parent can inspect `yvo agent status`, wait with `yvo agent wait`, read results
with `yvo agent result`, and request another iteration with
`yvo agent followup`. A blocked child returns exit code 4 from `wait`; a timeout
returns 2 and means "poll again". Cancellation keeps the worktree, and
`yvo agent integrate` merges a completed same-repo child into its parent.

Delegated children are still independent sessions. Selecting an agent in
**Orchestrated work**, or using the `next-related-agent` command, switches between
members of the same tree. Delegations that have not received a child session
yet appear as dimmed, non-selectable rows in the same tree. When a delegated
worker is selected, the agent pane shows a one-line banner with its parent,
state, and result summary. Install the bundled
`skills/yvo-orchestrate/SKILL.md` skill so supported agents know when and how to
delegate work.

## Command Palette

Press the palette key and you get fuzzy-searchable access to every action in yvo, including features that don't have dedicated keybindings. Sort agents, toggle UI elements, open the resource monitor, rename sessions, edit macros, and more. If you forget a keybinding, just open the palette.

## Logging

Logs go to `yvo.log` in the config directory. Control the level in your config:

```toml
[logging]
level = "info"   # "error", "info", or "debug"
path = "yvo.log" # relative to config dir, or use an absolute path
```
