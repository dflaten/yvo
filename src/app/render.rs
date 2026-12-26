use super::components::{
    Button, ButtonKind, ButtonPressedTarget, Checkbox, CheckboxState, button_state_for,
    shared_button_width,
};
use super::pull_requests::PrSectionRow;
use super::*;
use std::num::NonZeroU16;
use std::path::Path;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Width of the collapsed left sidebar. The inner area needs room for the
/// tree connector, the session status dot, and a compact PR/swap marker.
const COLLAPSED_LEFT_WIDTH: u16 = 5;

/// ASCII art logo displayed in the agent pane when no content is active.
///
/// The art must spell `yvo`; it previously still spelled the pre-rename `dux`
/// even after every surrounding string was updated.
const ASCII_LOGO: &[&str] = &[
    " ░██    ░██ ░██    ░██  ░████████",
    " ░██    ░██ ░██    ░██ ░██    ░██",
    " ░██    ░██ ░██    ░██ ░██    ░██",
    " ░██    ░██  ░██  ░██  ░██    ░██",
    " ░██    ░██   ░██░██   ░██    ░██",
    "  ░████████    ░██      ░████████",
    "        ░██                      ",
    "        ░██                      ",
];
/// Display width of each line in `ASCII_LOGO` (all lines are equal width).
const ASCII_LOGO_WIDTH: u16 = 33;
/// Number of lines in `ASCII_LOGO`.
const ASCII_LOGO_HEIGHT: u16 = 8;

/// Maximum display width for a tip line (logo width + padding on each side).
const TIP_MAX_WIDTH: u16 = 47;
/// Blank lines between the bottom of the logo and the tip.
const TIP_GAP: u16 = 2;
/// Maximum number of wrapped lines a tip may occupy.
const TIP_MAX_LINES: u16 = 3;

/// Welcome-screen tips shown beneath the ASCII logo. Wrap text in backticks
/// to highlight it in an accent color (the backticks themselves are not
/// rendered). Each function receives `&RuntimeBindings` so keybinding labels
/// stay accurate after rebinding.
const WELCOME_TIPS: &[fn(&RuntimeBindings) -> String] = &[
    // --- rewritten originals ---
    |b| {
        format!(
            "Lost? `{}` opens the command palette. Every action lives there, even the ones you forgot existed.",
            b.label_for(Action::OpenPalette)
        )
    },
    |b| {
        format!(
            "Need more room? `{}` toggles interactive mode, going fullscreen. Focus mode: activated.",
            b.label_for(Action::ExitInteractive)
        )
    },
    |b| {
        format!(
            "`{}` spawns a new agent in the current worktree. The more, the merrier.",
            b.label_for(Action::NewAgent)
        )
    },
    |_b| {
        "Any CLI tool can be a provider. Just set its `command` in config.toml. No plugins, no adapters.".into()
    },
    |b| {
        format!(
            "`{}` flips between agent and companion terminal. Two views, one worktree.",
            b.label_for(Action::ShowTerminal)
        )
    },
    |b| {
        format!(
            "`{}` stages or unstages the selected file. Git add, minus the typing.",
            b.label_for(Action::StageUnstage)
        )
    },
    |b| {
        format!(
            "Tired of writing commit messages? `{}` lets AI do it for you.",
            b.label_for(Action::GenerateCommitMessage)
        )
    },
    |b| {
        format!(
            "`{}` forks the current agent's worktree and, when supported, its context. Cloning never felt so good.",
            b.label_for(Action::ForkAgent)
        )
    },
    |b| {
        format!(
            "`{}` and `{}` hop between panes. Tab your way through everything.",
            b.label_for(Action::FocusNext),
            b.label_for(Action::FocusPrev)
        )
    },
    |b| {
        format!(
            "Open the palette with `{}` and run `change-agent-provider` to swap a worktree's CLI. Been here before? yvo resumes that provider's last session automatically.",
            b.label_for(Action::OpenPalette)
        )
    },
    |_b| {
        "yvo remembers which providers you've run on each worktree. Swap away and back, and each one picks up right where you left it.".into()
    },
    |_b| {
        "Need to change which CLI new agents use? `change-default-provider` updates the global fallback. `change-project-default-provider` overrides just one project.".into()
    },
    |_b| {
        "Swapped providers while an agent was still running? A `↻` badge marks the queued swap until you exit and relaunch. yvo queues the swap, you run the show.".into()
    },
    // --- new tips ---
    |_b| {
        "The mouse works everywhere: click panes, scroll output, select files. Go ahead, click around.".into()
    },
    |_b| "Drag pane borders with the mouse to resize them. No keybindings required.".into(),
    |b| {
        format!(
            "Each agent gets its own companion terminal. Press `{}` to spawn more than one.",
            b.label_for(Action::ShowTerminal)
        )
    },
    |b| {
        format!(
            "Don't need the git pane? `{}` hides it. Want it gone for good? Check the command palette.",
            b.label_for(Action::ToggleGitPane)
        )
    },
    |b| {
        format!(
            "The `{}` key toggles the left sidebar. Maximum screen real estate, minimum distractions.",
            b.label_for(Action::ToggleSidebar)
        )
    },
    |_b| "Every keybinding is configurable. Open config.toml and make yvo truly yours.".into(),
    |_b| {
        "Worktrees are the secret sauce: each agent gets its own isolated branch. No conflicts, ever."
            .into()
    },
    |b| {
        format!(
            "`{}` opens the project browser. Add worktrees from anywhere on disk.",
            b.label_for(Action::OpenProjectBrowser)
        )
    },
    |b| {
        format!(
            "`{}` opens the help overlay, the full keybinding reference, right in the app.",
            b.label_for(Action::ToggleHelp)
        )
    },
    |b| {
        format!(
            "Macros let you save and replay prompts. Configure them in config.toml, trigger with `{}`.",
            b.label_for(Action::OpenMacroBar)
        )
    },
    |_b| {
        "Launch 5 agents on 5 worktrees and let them all work in parallel. Conflicts? Let AI sort it out."
            .into()
    },
    |_b| {
        "Tired of typing the same prompt to your AI agent over and over? Turn it into a macro!"
            .into()
    },
    |_b| "Yvo runs Claude the way Anthropic intended. No workarounds, no bans. Just vibes.".into(),
    |_b| {
        "The config file is also the documentation. Every option is configurable and the comments explain it all."
            .into()
    },
    |_b| {
        "Curious what you changed in your config? Run `yvo config diff` to see exactly what's different from the defaults."
            .into()
    },
    |b| {
        format!(
            "Agent keybinds clashing with yvo? `{}` toggles interactive mode. Most keys go straight to the agent.",
            b.label_for(Action::ExitInteractive)
        )
    },
    |_b| {
        "New agent prompt looking too empty? Tick the pet-name checkbox and let yvo name your next chaos gremlin."
            .into()
    },
    |_b| {
        "Install the `gh` CLI and your agents can create commits and pull requests. Pair it with macros or skills to match your style."
            .into()
    },
    |_b| {
        "Your MCP servers, tools, and hooks? They all just work. We don't mess with your setup. Promise."
            .into()
    },
    |b| {
        format!(
            "Terminal looking glitchy? `{}` redraws the entire screen. Good as new.",
            b.label_for(Action::ForceRedraw)
        )
    },
    |b| {
        format!(
            "The command palette (`{}`) has features that don't have keybinds. Poke around, you might be surprised.",
            b.label_for(Action::OpenPalette)
        )
    },
];

/// Capitalize the first character of a string.
fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), c.as_str()),
        None => String::new(),
    }
}

fn wrapped_line_count(lines: &[Line<'_>], width: u16, trim: bool) -> u16 {
    if width == 0 {
        return 0;
    }

    let max_width = usize::from(width);
    let mut total = 0u16;
    for line in lines {
        let mut current_width = 0usize;
        let mut line_count = 1u16;
        for span in &line.spans {
            let content = if trim {
                span.content.trim_end_matches(' ')
            } else {
                span.content.as_ref()
            };
            for segment in content.split('\n') {
                let segment_width = segment.chars().count();
                if segment_width == 0 {
                    continue;
                }

                let remaining = if current_width == 0 {
                    max_width
                } else {
                    max_width.saturating_sub(current_width)
                };
                if segment_width <= remaining {
                    current_width += segment_width;
                } else {
                    let needed = if current_width == 0 {
                        segment_width
                    } else {
                        segment_width - remaining
                    };
                    line_count = line_count.saturating_add(((needed - 1) / max_width) as u16 + 1);
                    current_width = needed % max_width;
                    if current_width == 0 {
                        current_width = max_width;
                    }
                }
            }
        }
        total = total.saturating_add(line_count);
    }
    total
}

/// Icon shown for a project row while the sidebar is in collapsed mode.
fn collapsed_project_icon(has_visible_sessions: bool, collapsed: bool) -> &'static str {
    if !has_visible_sessions || collapsed {
        "▸"
    } else {
        "▾"
    }
}

/// Whether two consecutive session rows belong to the same visual group.
///
/// Sessions in the Orchestrated work section are grouped by their group id;
/// sessions in the project tree are grouped by their project id. Rows from
/// different containers end the current connector run.
fn session_rows_share_container(
    current: &AgentSession,
    next: &AgentSession,
    related_group_ids: &HashSet<&str>,
) -> bool {
    let current_related = session_in_related_section(current, related_group_ids);
    let next_related = session_in_related_section(next, related_group_ids);
    match (current_related, next_related) {
        (true, true) => current.group_id.is_some() && current.group_id == next.group_id,
        (false, false) => current.project_id == next.project_id,
        _ => false,
    }
}

/// Whether the session row at `item_index` is the last row of its connector run.
#[cfg(test)]
fn session_row_is_last(
    items: &[LeftItem],
    item_index: usize,
    current: &AgentSession,
    sessions: &[AgentSession],
    related_group_ids: &HashSet<&str>,
) -> bool {
    session_row_is_last_with_delegations(
        items,
        item_index,
        current,
        sessions,
        &[],
        related_group_ids,
    )
}

fn session_row_is_last_with_delegations(
    items: &[LeftItem],
    item_index: usize,
    current: &AgentSession,
    sessions: &[AgentSession],
    delegations: &[Delegation],
    related_group_ids: &HashSet<&str>,
) -> bool {
    match items.get(item_index + 1) {
        Some(LeftItem::Session(next_index)) => {
            let Some(next) = sessions.get(*next_index) else {
                return true;
            };
            !session_rows_share_container(current, next, related_group_ids)
        }
        Some(LeftItem::Delegation(delegation_index)) => {
            let Some(delegation) = delegations.get(*delegation_index) else {
                return true;
            };
            if current.group_id.as_deref() != Some(delegation.group_id.as_str()) {
                return true;
            }
            current.parent_session_id.as_deref() != Some(delegation.parent_session_id.as_str())
        }
        _ => true,
    }
}

/// Whether a delegated session is the last row of its connector run.
///
/// Session siblings are ordered before pending delegation rows at the same
/// depth. A row only gets the last connector when neither another session
/// sibling nor a queued sibling follows it; a child row below it does not make
/// it a sibling terminus.
fn related_session_row_is_last(
    items: &[LeftItem],
    item_index: usize,
    current: &AgentSession,
    sessions: &[AgentSession],
    delegations: &[Delegation],
) -> bool {
    let shares_parent = |group_id: &str, parent_session_id: &str| {
        current.group_id.as_deref() == Some(group_id)
            && current.parent_session_id.as_deref() == Some(parent_session_id)
    };
    match items.get(item_index + 1) {
        Some(LeftItem::Session(next_index)) => {
            let Some(next) = sessions.get(*next_index) else {
                return true;
            };
            let Some(next_group) = next.group_id.as_deref() else {
                return true;
            };
            let Some(next_parent) = next.parent_session_id.as_deref() else {
                return true;
            };
            !shares_parent(next_group, next_parent)
        }
        Some(LeftItem::Delegation(delegation_index)) => {
            let Some(delegation) = delegations.get(*delegation_index) else {
                return true;
            };
            !shares_parent(&delegation.group_id, &delegation.parent_session_id)
        }
        _ => true,
    }
}

/// The trailing `⇄ N` badge for a plain project-tree session row.
///
/// Origins and split-out members are rendered inside the Orchestrated work
/// section, so they never carry this badge; it only belongs on a session that
/// is still shown under its project header.
fn project_tree_related_badge_count(
    session: &AgentSession,
    sessions: &[AgentSession],
    related_group_ids: &HashSet<&str>,
) -> Option<usize> {
    if session_in_related_section(session, related_group_ids) {
        return None;
    }
    let group_id = session.group_id.as_deref()?;
    let count = sessions
        .iter()
        .filter(|candidate| {
            candidate.group_id.as_deref() == Some(group_id) && candidate.parent_session_id.is_some()
        })
        .count();
    (count > 0).then_some(count)
}

fn pr_state_color(theme: &Theme, state: &crate::model::PrState) -> Color {
    match state {
        crate::model::PrState::Open => theme.pr_open_label,
        crate::model::PrState::Merged => theme.pr_merged_label,
        crate::model::PrState::Closed => theme.pr_closed_label,
    }
}

fn delegation_state_dot(theme: &Theme, state: crate::model::DelegationState) -> (String, Color) {
    match state {
        crate::model::DelegationState::Completed => ("✓".to_string(), theme.diff_add),
        crate::model::DelegationState::Failed => ("✗".to_string(), theme.status_error_fg),
        crate::model::DelegationState::Blocked => ("!".to_string(), theme.warning_fg),
        crate::model::DelegationState::Cancelled => ("⊘".to_string(), theme.session_exited),
        crate::model::DelegationState::Exited => ("○".to_string(), theme.session_exited),
        crate::model::DelegationState::Interrupted => ("◐".to_string(), theme.session_detached),
        crate::model::DelegationState::Running => ("●".to_string(), theme.session_active),
        crate::model::DelegationState::Queued
        | crate::model::DelegationState::Preparing
        | crate::model::DelegationState::Starting
        | crate::model::DelegationState::Resuming => ("◌".to_string(), theme.provider_label_fg),
    }
}

fn delegation_banner_line(
    theme: &Theme,
    delegation: &Delegation,
    parent_label: &str,
    width: usize,
) -> Line<'static> {
    let (glyph, state_color) = delegation_state_dot(theme, delegation.state);
    let state = format!("{glyph} {}", delegation.state.as_str());
    let fixed_width = display_width("⇄ ")
        + display_width("Delegated by ")
        + display_width(" · ")
        + display_width(&state);
    let parent_budget = width.saturating_sub(fixed_width + 8).max(4);
    let parent_label = truncate_to_width(parent_label, parent_budget);
    let mut spans = vec![
        Span::styled("⇄ ", Style::default().fg(theme.related_link_fg)),
        Span::styled("Delegated by ", Style::default().fg(theme.hint_dim_desc_fg)),
        Span::styled(parent_label, Style::default().fg(theme.text_fg)),
        Span::styled(format!(" · {state}"), Style::default().fg(state_color)),
    ];
    let detail = delegation
        .result_summary
        .as_deref()
        .map(|summary| summary.replace(['\n', '\r'], " "))
        .filter(|summary| !summary.trim().is_empty())
        .or_else(|| delegation.state_reason.clone())
        .or_else(|| delegation.error.clone())
        .map(|detail| detail.trim().to_string())
        .filter(|detail| !detail.is_empty());
    if let Some(detail) = detail {
        spans.push(Span::styled(
            format!(" · {detail}"),
            Style::default().fg(theme.hint_desc_fg),
        ));
    }
    Line::from(spans)
}

fn left_section_separator_line(width: u16, theme: &Theme, label: &str) -> Line<'static> {
    let padded_label = format!(" {label} ");

    if width == 0 {
        return Line::from("");
    }

    let separator_style = Style::default().fg(theme.header_separator_fg);
    let label_style = Style::default().fg(theme.provider_label_fg);
    let label_width = label.chars().count();
    let padded_label_width = padded_label.chars().count();
    let width = usize::from(width);

    if width <= label_width {
        return Line::from(Span::styled(
            label.chars().take(width).collect::<String>(),
            label_style,
        ));
    }

    if width <= padded_label_width {
        let side_padding = width.saturating_sub(label_width) / 2;
        let right_padding = width
            .saturating_sub(label_width)
            .saturating_sub(side_padding);
        return Line::from(Span::styled(
            format!(
                "{}{}{}",
                " ".repeat(side_padding),
                label,
                " ".repeat(right_padding)
            ),
            label_style,
        ));
    }

    let remaining = width - padded_label_width;
    let left_width = remaining / 2;
    let right_width = remaining - left_width;

    Line::from(vec![
        Span::styled("─".repeat(left_width), separator_style),
        Span::styled(padded_label, label_style),
        Span::styled("─".repeat(right_width), separator_style),
    ])
}

/// Display label for a session inside Orchestrated work.
///
/// Mission roots span repositories, so they use the branch (agent) name and
/// ignore both the project name and any display title. Delegated children keep
/// their title when one exists.
fn delegated_session_label(session: &AgentSession, is_mission_root: bool) -> String {
    if is_mission_root {
        session.mission_name()
    } else {
        session.display_name()
    }
}

/// The repository-name prefix on an Orchestrated work child row.
///
/// Child rows carry this prefix so the user can tell which repo each agent
/// belongs to. It uses the same body-text color as the project tree so the repo
/// names stay as legible as project headers instead of fading into the
/// de-emphasized hint color.
fn related_repo_name_span(project_name: &str, theme: &Theme) -> Span<'static> {
    Span::styled(
        format!("{project_name} · "),
        Style::default().fg(theme.text_fg),
    )
}

fn macro_edit_text_inner_area(popup: Rect) -> Rect {
    let outer_inner = Block::bordered().inner(popup);
    let [_, bordered_area, _] = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .areas(outer_inner);

    Block::bordered().inner(bordered_area)
}

fn sync_macro_text_input_layout(input: &mut TextInput, popup: Rect) {
    let text_inner = macro_edit_text_inner_area(popup);
    let wrap_w = text_inner.width.saturating_sub(1) as usize;
    input.set_display_width(if wrap_w > 0 { Some(wrap_w) } else { None });
    input.set_visible_lines(text_inner.height as usize);
    input.ensure_cursor_visible();
}

impl App {
    fn render_overlay_checkbox(
        &self,
        frame: &mut Frame,
        area: Rect,
        label: &str,
        checked: bool,
        state: CheckboxState,
        hint: Option<Line<'static>>,
    ) -> (Rect, u16) {
        let checkbox = Checkbox::new(label).checked(checked).state(state);
        let marker_style = checkbox.marker_style(match state {
            CheckboxState::Focused => Style::default().fg(self.theme.button_active_fg),
            CheckboxState::Hovered => Style::default().fg(self.theme.button_active_fg),
            CheckboxState::Disabled => Style::default().fg(self.theme.hint_desc_fg),
            CheckboxState::Normal => Style::default().fg(self.theme.hint_key_fg),
        });
        let label_style = checkbox.label_style(match state {
            CheckboxState::Focused => Style::default().fg(self.theme.button_active_fg),
            CheckboxState::Hovered => Style::default().fg(self.theme.button_active_fg),
            CheckboxState::Disabled => Style::default().fg(self.theme.hint_desc_fg),
            CheckboxState::Normal => Style::default().fg(self.theme.input_label_fg),
        });
        let layout = checkbox
            .layout(area.width, marker_style, label_style)
            .background(self.theme.overlay_bg);
        let checkbox_height = layout.height;
        let hint_height = u16::from(hint.is_some());
        let total_height = checkbox_height.saturating_add(hint_height);

        layout.render(
            Rect {
                x: area.x,
                y: area.y,
                width: area.width,
                height: checkbox_height,
            },
            frame.buffer_mut(),
        );

        if let Some(hint_line) = hint {
            Paragraph::new(hint_line).render(
                Rect {
                    x: area.x,
                    y: area.y.saturating_add(checkbox_height),
                    width: area.width,
                    height: 1,
                },
                frame.buffer_mut(),
            );
        }

        (
            Rect {
                x: area.x,
                y: area.y,
                width: area.width,
                height: total_height,
            },
            total_height,
        )
    }

    pub(crate) fn render(&mut self, frame: &mut Frame) {
        self.normalize_focus_for_hidden_right_pane();
        // Pre-fill the whole frame with the theme's app background. Cells
        // that no widget paints over (gutters, modal interiors, the strip
        // under the PR banner caps) inherit this color, so light themes
        // actually look light end-to-end. Widgets that explicitly set
        // `Color::Reset` override this and still pass through to the
        // user's terminal default — that path is preserved for PTY cells
        // that emit a "reset background" SGR, so the embedded agent
        // terminal keeps rendering the CLI's own colors unchanged.
        let frame_area = frame.area();
        frame
            .buffer_mut()
            .set_style(frame_area, Style::default().bg(self.theme.app_bg));

        let status_text = self.status.text();
        let status_lines = status_footer_lines(&status_text, frame_area.width);
        let footer_h = 1 + status_lines; // 1 for hints + status lines
        let [header, body, footer] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Min(4),
                Constraint::Length(footer_h),
            ])
            .areas(frame.area());
        self.render_header(frame, header);
        let right_constraint = if self.right_pane_hidden() {
            Constraint::Length(0)
        } else if self.right_collapsed {
            Constraint::Length(3)
        } else {
            Constraint::Percentage(self.right_width_pct)
        };

        let [left, center, right] = if self.left_collapsed {
            Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Length(COLLAPSED_LEFT_WIDTH),
                    Constraint::Min(20),
                    right_constraint,
                ])
                .areas(body)
        } else {
            let right_pct = if self.right_pane_hidden() || self.right_collapsed {
                0
            } else {
                self.right_width_pct
            };
            let center_pct = 100u16
                .saturating_sub(self.left_width_pct + right_pct)
                .max(20);
            Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Percentage(self.left_width_pct),
                    Constraint::Percentage(center_pct),
                    right_constraint,
                ])
                .areas(body)
        };
        self.mouse_layout.reset(body, left, center, right);
        self.overlay_layout.reset();
        self.render_left(frame, left);
        self.render_center(frame, center);
        self.render_files(frame, right);
        self.render_footer(frame, footer);
        self.render_overlay(frame);
    }

    fn render_header(&self, frame: &mut Frame, area: Rect) {
        let bg = self.theme.header_bg;
        let sep_fg = self.theme.header_separator_fg;
        let label_fg = self.theme.header_label_fg;
        let mut spans = vec![
            Span::styled(" yvo ", Style::default().fg(label_fg).bg(bg)),
            Span::styled(
                env!("YVO_DISPLAY_VERSION"),
                Style::default().fg(self.theme.branch_fg).bg(bg),
            ),
        ];
        if let Some(project) = self.selected_project() {
            spans.push(Span::styled(" ╱ ", Style::default().fg(sep_fg).bg(bg)));
            spans.push(Span::styled(
                "project: ",
                Style::default().fg(label_fg).bg(bg),
            ));
            spans.push(Span::styled(
                project.name.clone(),
                Style::default().fg(self.theme.branch_fg).bg(bg),
            ));
            spans.push(Span::styled(" ╱ ", Style::default().fg(sep_fg).bg(bg)));
            if project.is_starting() {
                spans.push(Span::styled(
                    "workspace: ",
                    Style::default().fg(label_fg).bg(bg),
                ));
                spans.push(Span::styled(
                    "starting folder (not a git repository)".to_string(),
                    Style::default().fg(self.theme.branch_fg).bg(bg),
                ));
            } else {
                spans.push(Span::styled(
                    "branch: ",
                    Style::default().fg(label_fg).bg(bg),
                ));
                spans.push(Span::styled(
                    project.current_branch.clone(),
                    Style::default().fg(self.theme.branch_fg).bg(bg),
                ));
            }
            if let Some(session) = self.selected_session()
                && (project.is_starting() || session.branch_name != project.current_branch)
            {
                spans.push(Span::styled(" ╱ ", Style::default().fg(sep_fg).bg(bg)));
                spans.push(Span::styled(
                    "agent: ",
                    Style::default().fg(label_fg).bg(bg),
                ));
                spans.push(Span::styled(
                    session.branch_name.clone(),
                    Style::default().fg(self.theme.branch_fg).bg(bg),
                ));
            }
            spans.push(Span::styled(" ╱ ", Style::default().fg(sep_fg).bg(bg)));
            let has_project_override = self.project_uses_explicit_default_provider(&project.id);
            let provider_label = if has_project_override {
                "project provider: "
            } else {
                "default provider: "
            };
            spans.push(Span::styled(
                provider_label,
                Style::default().fg(label_fg).bg(bg),
            ));
            spans.push(Span::styled(
                project.default_provider.as_str().to_string(),
                Style::default().fg(self.theme.branch_fg).bg(bg),
            ));
            if has_project_override {
                spans.push(Span::styled(" ╱ ", Style::default().fg(sep_fg).bg(bg)));
                spans.push(Span::styled(
                    "global default: ",
                    Style::default().fg(label_fg).bg(bg),
                ));
                spans.push(Span::styled(
                    self.config.default_provider().as_str().to_string(),
                    Style::default().fg(self.theme.branch_fg).bg(bg),
                ));
            }
            if let Some(session) = self.selected_session()
                && session.provider != project.default_provider
            {
                spans.push(Span::styled(" ╱ ", Style::default().fg(sep_fg).bg(bg)));
                spans.push(Span::styled(
                    "current provider: ",
                    Style::default().fg(label_fg).bg(bg),
                ));
                spans.push(Span::styled(
                    session.provider.as_str().to_string(),
                    Style::default().fg(self.theme.branch_fg).bg(bg),
                ));
            }
            let running_terminals = self.running_companion_terminal_count();
            if running_terminals > 0 {
                spans.push(Span::styled(" ╱ ", Style::default().fg(sep_fg).bg(bg)));
                let label = if running_terminals == 1 {
                    "● 1 terminal".to_string()
                } else {
                    format!("● {running_terminals} terminals")
                };
                spans.push(Span::styled(
                    label,
                    Style::default().fg(self.theme.session_active).bg(bg),
                ));
            }
        }
        Paragraph::new(Line::from(spans))
            .style(self.theme.header_style())
            .render(area, frame.buffer_mut());
    }

    fn render_left(&mut self, frame: &mut Frame, area: Rect) {
        let focused = self.focus == FocusPane::Left;
        let related_groups =
            related_group_indices_with_pending(&self.groups, &self.sessions, &self.delegations);
        let related_group_ids = related_section_group_ids(&self.groups, &related_groups);

        if self.left_collapsed {
            self.mouse_layout.left_list = self.themed_block("", focused).inner(area);
            let collapsed_left_items = self.left_items();
            let items = collapsed_left_items
                .iter()
                .enumerate()
                .map(|(i, item)| match item {
                    LeftItem::Project(index) => {
                        let project = &self.projects[*index];
                        if project.path_missing {
                            ListItem::new(Line::from(Span::styled(
                                "⚠",
                                Style::default().fg(self.theme.project_missing_fg),
                            )))
                        } else {
                            let has_sessions = project_has_visible_sessions(
                                &self.sessions,
                                &project.id,
                                &related_group_ids,
                            );
                            let icon = collapsed_project_icon(
                                has_sessions,
                                self.collapsed_projects.contains(&project.id),
                            );
                            ListItem::new(Line::from(Span::styled(
                                icon,
                                Style::default().fg(self.theme.project_icon),
                            )))
                        }
                    }
                    LeftItem::Session(index) => {
                        let session = &self.sessions[*index];
                        let marker = if self.running_provider_for(session) != session.provider {
                            Some(("↻", self.theme.status_busy_fg))
                        } else {
                            self.pr_statuses
                                .get(&session.id)
                                .map(|pr| ("P", pr_state_color(&self.theme, &pr.state)))
                        };
                        if self.session_is_related_origin(session) {
                            let mut spans = vec![Span::styled(
                                "⇄",
                                Style::default().fg(self.theme.related_link_fg),
                            )];
                            if let Some((marker, color)) = marker {
                                spans.push(Span::styled(marker, Style::default().fg(color)));
                            }
                            return ListItem::new(Line::from(spans));
                        }
                        let (dot, dot_color) = self.theme.session_dot(&session.status);
                        let is_last = if self.session_is_related_member(session) {
                            related_session_row_is_last(
                                collapsed_left_items,
                                i,
                                session,
                                &self.sessions,
                                &self.delegations,
                            )
                        } else {
                            session_row_is_last_with_delegations(
                                collapsed_left_items,
                                i,
                                session,
                                &self.sessions,
                                &self.delegations,
                                &related_group_ids,
                            )
                        };
                        let connector = if is_last { "└" } else { "├" };
                        let mut spans = vec![
                            Span::styled(connector, Style::default().fg(self.theme.project_icon)),
                            Span::styled(dot.to_string(), Style::default().fg(dot_color)),
                        ];
                        if let Some((marker, color)) = marker {
                            spans.push(Span::styled(marker, Style::default().fg(color)));
                        }
                        ListItem::new(Line::from(spans))
                    }
                    LeftItem::Delegation(index) => {
                        let (glyph, color) = self
                            .delegations
                            .get(*index)
                            .map(|delegation| delegation_state_dot(&self.theme, delegation.state))
                            .unwrap_or_else(|| ("·".to_string(), self.theme.hint_dim_desc_fg));
                        ListItem::new(Line::from(Span::styled(glyph, Style::default().fg(color))))
                    }
                    LeftItem::EmptyProjectsSpacer => ListItem::new(Line::from("")),
                    LeftItem::RelatedSeparator
                    | LeftItem::EmptyProjectsSeparator
                    | LeftItem::StartingSeparator => ListItem::new(Line::from(Span::styled(
                        "─",
                        Style::default().fg(self.theme.header_separator_fg),
                    ))),
                    LeftItem::RelatedGroupLabel(_) => ListItem::new(Line::from(Span::styled(
                        "·",
                        Style::default().fg(self.theme.related_link_fg),
                    ))),
                    LeftItem::StartingHeader => {
                        let icon = if self.collapsed_projects.contains(STARTING_PROJECT_ID) {
                            "▸"
                        } else {
                            "▾"
                        };
                        ListItem::new(Line::from(Span::styled(
                            icon,
                            Style::default().fg(self.theme.project_icon),
                        )))
                    }
                    LeftItem::StartingEmpty => ListItem::new(Line::from(Span::styled(
                        "＋",
                        Style::default().fg(self.theme.project_icon),
                    ))),
                })
                .collect::<Vec<_>>();
            let mut state = ListState::default().with_selected(Some(self.selected_left));
            StatefulWidget::render(
                List::new(items)
                    .block(self.themed_block("", focused))
                    .highlight_style(self.theme.selection_style()),
                area,
                frame.buffer_mut(),
                &mut state,
            );
            self.mouse_layout.left_list_offset = state.offset();
            return;
        }

        let terminal_items = self.terminal_items();
        let has_terminals = !terminal_items.is_empty();

        // Split area vertically: projects on top, terminals on bottom (if any).
        let (projects_area, terminals_area) = if has_terminals {
            let pct = self.terminal_pane_height_pct.clamp(10, 80);
            let projects_pct = 100u16.saturating_sub(pct).max(20);
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Percentage(projects_pct),
                    Constraint::Percentage(pct),
                ])
                .split(area);
            (chunks[0], Some(chunks[1]))
        } else {
            (area, None)
        };

        // Collect terminal display info for rendering.
        // Show the foreground command if one is running, otherwise the session label.
        let terminal_render_data: Vec<(String, String, Option<String>)> = terminal_items
            .iter()
            .map(|(id, t)| ((*id).clone(), t.label.clone(), t.foreground_cmd.clone()))
            .collect();

        let left_items = self.left_items();
        // Track which projects still have agent rows beneath them: those are the
        // only ones that should show an expanded arrow. While filtering, only
        // the agents that survived the filter count.
        let visible_session_projects: HashSet<String> = if self.left_search_is_filtering() {
            left_items
                .iter()
                .filter_map(|item| match item {
                    LeftItem::Session(index) => self.sessions.get(*index),
                    _ => None,
                })
                .filter(|session| {
                    !self.session_is_related_member(session)
                        && !self.session_is_related_origin(session)
                })
                .map(|session| session.project_id.clone())
                .collect()
        } else {
            self.sessions
                .iter()
                .filter(|session| !session_in_related_section(session, &related_group_ids))
                .map(|session| session.project_id.clone())
                .collect()
        };
        let projects_focused = focused && self.left_section == LeftSection::Projects;
        // Only split-out members count toward a project's related badge. Origins
        // are the heading of their Orchestrated work group, so counting them here
        // would put a `⇄ 1` badge on a project that is listed as having no
        // agents.
        let related_counts: HashMap<String, usize> = self
            .sessions
            .iter()
            .filter(|session| self.session_is_related_member(session))
            .fold(HashMap::new(), |mut counts, session| {
                *counts.entry(session.project_id.clone()).or_insert(0) += 1;
                counts
            });
        // The search row needs two rows of its own. In a pane that is too
        // short for it, the query moves into the block title instead.
        let show_search = self.left_search_active || self.has_left_search();
        let search_fits = self
            .themed_block("", projects_focused)
            .inner(projects_area)
            .height
            >= 4;
        let mut title = "Projects".to_string();
        if show_search && !search_fits {
            let query = self.left_search.text.trim();
            if !query.is_empty() {
                title = format!("{title} · {query}");
            }
        }
        let projects_block = self.themed_block(&title, projects_focused);
        let projects_inner = projects_block.inner(projects_area);
        let projects_inner_width = projects_inner.width;
        let mut after_empty_projects_separator = false;
        let items = left_items
            .iter()
            .enumerate()
            .map(|(i, item)| match item {
                LeftItem::Project(index) => {
                    let is_below_empty_projects_separator = after_empty_projects_separator;
                    let project = &self.projects[*index];
                    if project.path_missing {
                        let spans = vec![
                            Span::styled("⚠ ", Style::default().fg(self.theme.project_missing_fg)),
                            Span::styled(
                                project.name.clone(),
                                Style::default().fg(self.theme.project_missing_fg),
                            ),
                        ];
                        ListItem::new(Line::from(spans))
                    } else {
                        let icon = if is_below_empty_projects_separator {
                            "⧉ "
                        } else if !visible_session_projects.contains(&project.id)
                            || self.collapsed_projects.contains(&project.id)
                        {
                            "▸ "
                        } else {
                            "▾ "
                        };
                        let icon_color = if is_below_empty_projects_separator {
                            self.theme.provider_label_fg
                        } else {
                            self.theme.project_icon
                        };
                        let mut spans = vec![
                            Span::styled(icon, Style::default().fg(icon_color)),
                            Span::styled(project.name.clone(), {
                                let style = Style::default().fg(self.theme.text_fg);
                                if is_below_empty_projects_separator {
                                    style
                                } else {
                                    style.add_modifier(Modifier::BOLD)
                                }
                            }),
                        ];
                        if let Some(related) = related_counts.get(&project.id)
                            && *related > 0
                        {
                            spans.push(Span::styled(
                                format!(" ⇄ {related}"),
                                Style::default().fg(self.theme.related_link_fg),
                            ));
                        }
                        ListItem::new(Line::from(spans))
                    }
                }
                LeftItem::EmptyProjectsSpacer => ListItem::new(Line::from("")),
                LeftItem::Session(index) => {
                    let session = &self.sessions[*index];
                    let is_related = self.session_is_related_member(session);
                    let is_related_origin = self.session_is_related_origin(session);
                    let is_last = if is_related {
                        related_session_row_is_last(
                            left_items,
                            i,
                            session,
                            &self.sessions,
                            &self.delegations,
                        )
                    } else {
                        session_row_is_last_with_delegations(
                            left_items,
                            i,
                            session,
                            &self.sessions,
                            &self.delegations,
                            &related_group_ids,
                        )
                    };
                    let connector = if is_last { "└ " } else { "├ " };
                    let label = delegated_session_label(session, is_related_origin);
                    let (dot, dot_color) =
                        if let Some(delegation) = self.delegation_for_session(&session.id) {
                            delegation_state_dot(&self.theme, delegation.state)
                        } else if matches!(session.status, crate::model::SessionStatus::Active)
                            && self.is_agent_streaming(&session.id)
                        {
                            let idx = self.spinner_frame_index();
                            (
                                crate::theme::SPINNER_FRAMES[idx].to_string(),
                                self.theme.session_active,
                            )
                        } else {
                            let (d, c) = self.theme.session_dot(&session.status);
                            (d.to_string(), c)
                        };
                    // While a background delete is in flight for this session,
                    // dim the row text and italicize it so the user sees the
                    // transient state. This covers the dot, label, PR marker,
                    // and queued-provider marker; the companion-terminal badge
                    // chain is excluded because it renders through a separate
                    // helper and the in-flight window is too brief to justify
                    // threading a deletion flag through it.
                    let deleting = self.pending_deletions.contains(&session.id);
                    let label_color = if deleting {
                        self.theme.session_deleting
                    } else {
                        match self.pr_statuses.get(&session.id) {
                            Some(pr) => pr_state_color(&self.theme, &pr.state),
                            None => dot_color,
                        }
                    };
                    let label_style = if deleting {
                        Style::default()
                            .fg(label_color)
                            .add_modifier(Modifier::ITALIC)
                    } else {
                        Style::default().fg(label_color)
                    };
                    let has_pr = self.pr_statuses.contains_key(&session.id);
                    let swap_pending = self.running_provider_for(session) != session.provider;
                    let upstream_ahead = self
                        .change_bases
                        .get(&session.id)
                        .map_or(0, |base| base.upstream_ahead);
                    let upstream_marker =
                        (upstream_ahead > 0).then(|| format!(" ↑{upstream_ahead}"));
                    let related_count = project_tree_related_badge_count(
                        session,
                        &self.sessions,
                        &related_group_ids,
                    );
                    let is_orchestrator = session.role.is_orchestrator();
                    let mut trailing_width = 0;
                    if has_pr {
                        trailing_width += display_width(" (PR)");
                    }
                    if swap_pending {
                        trailing_width += display_width(" (↻)");
                    }
                    if let Some(marker) = &upstream_marker {
                        trailing_width += display_width(marker);
                    }
                    if is_orchestrator {
                        trailing_width += display_width(" ORCH");
                    }
                    if let Some(count) = related_count {
                        trailing_width += display_width(&format!(" ⇄ {count}"));
                    }
                    let dot_width = display_width(&format!("{dot} "));
                    let mut spans = if is_related_origin {
                        vec![Span::styled(
                            "⇄ ",
                            Style::default().fg(self.theme.related_link_fg),
                        )]
                    } else {
                        let depth = related_session_depth(&self.sessions, session);
                        let indent = if is_related {
                            "  ".repeat(depth.max(1))
                        } else {
                            String::new()
                        };
                        vec![Span::styled(
                            format!("{indent}{connector}"),
                            Style::default().fg(self.theme.project_icon),
                        )]
                    };
                    if is_related {
                        spans.push(Span::styled(
                            "↳ ",
                            Style::default().fg(self.theme.related_link_fg),
                        ));
                        let project_name = self
                            .projects
                            .iter()
                            .find(|project| project.id == session.project_id)
                            .map(|project| project.name.clone())
                            .unwrap_or_else(|| session.project_id.clone());
                        // Leave room for the dot, status markers, and related
                        // count so a long repo name cannot hide them.
                        let used_width: usize = spans
                            .iter()
                            .map(|span| display_width(span.content.as_ref()))
                            .sum();
                        let name_budget = usize::from(projects_inner_width)
                            .saturating_sub(used_width + dot_width + trailing_width);
                        let name_suffix_width = display_width(" · ");
                        if name_budget > name_suffix_width {
                            let name =
                                truncate_to_width(&project_name, name_budget - name_suffix_width);
                            if !name.is_empty() {
                                spans.push(related_repo_name_span(&name, &self.theme));
                            }
                        }
                    }
                    spans.push(Span::styled(format!("{dot} "), label_style));
                    let title_style = if is_related_origin {
                        label_style.add_modifier(Modifier::BOLD)
                    } else {
                        label_style
                    };
                    let used_width: usize = spans
                        .iter()
                        .map(|span| display_width(span.content.as_ref()))
                        .sum();
                    let label_budget = usize::from(projects_inner_width)
                        .saturating_sub(used_width + trailing_width);
                    let label = truncate_to_width(&label, label_budget);
                    spans.push(Span::styled(label, title_style));
                    if is_orchestrator {
                        spans.push(Span::styled(
                            " ORCH",
                            Style::default().fg(self.theme.related_link_fg),
                        ));
                    }
                    if let Some(marker) = upstream_marker {
                        spans.push(Span::styled(
                            marker,
                            if deleting {
                                label_style
                            } else {
                                Style::default().fg(self.theme.warning_fg)
                            },
                        ));
                    }
                    if has_pr {
                        spans.push(Span::styled(
                            " (PR)",
                            if deleting {
                                label_style
                            } else {
                                Style::default().fg(label_color)
                            },
                        ));
                    }
                    if swap_pending {
                        // Provider-neutral marker for a queued swap; the pane
                        // title shows which provider is still running.
                        spans.push(Span::styled(
                            " (↻)",
                            if deleting {
                                label_style
                            } else {
                                Style::default().fg(self.theme.status_busy_fg)
                            },
                        ));
                    }
                    if let Some(related_count) = related_count {
                        spans.push(Span::styled(
                            format!(" ⇄ {related_count}"),
                            Style::default().fg(self.theme.related_link_fg),
                        ));
                    }
                    ListItem::new(Line::from(
                        spans
                            .into_iter()
                            .chain(companion_terminal_row_badge(
                                self.companion_terminal_status(&session.id),
                                &self.theme,
                            ))
                            .chain(macro_delivery_row_badge(
                                self.macro_deliveries.get(&session.id),
                                &self.theme,
                            ))
                            .collect::<Vec<_>>(),
                    ))
                }
                LeftItem::Delegation(index) => {
                    let Some(delegation) = self.delegations.get(*index) else {
                        return ListItem::new(Line::from(""));
                    };
                    let (glyph, color) = delegation_state_dot(&self.theme, delegation.state);
                    let depth = self
                        .sessions
                        .iter()
                        .find(|session| session.id == delegation.parent_session_id)
                        .map(|parent| related_session_depth(&self.sessions, parent) + 1)
                        .unwrap_or(1);
                    let indent = "  ".repeat(depth);
                    let is_last = !matches!(
                        left_items.get(i + 1),
                        Some(LeftItem::Delegation(next_index))
                            if self.delegations.get(*next_index).is_some_and(|next| {
                                next.group_id == delegation.group_id
                                    && next.parent_session_id == delegation.parent_session_id
                            })
                    );
                    let connector = if is_last { "└ " } else { "├ " };
                    let project = delegation
                        .project_id
                        .as_deref()
                        .and_then(|id| self.projects.iter().find(|project| project.id == id))
                        .map(|project| project.name.as_str())
                        .unwrap_or("-");
                    let mut detail = format!(" · {} · {project}", delegation.state.as_str());
                    if let Some(reason) = delegation.state_reason.as_deref() {
                        let reason = reason.replace(['\n', '\r'], " ");
                        if !reason.trim().is_empty() {
                            detail.push_str(" · ");
                            detail.push_str(reason.trim());
                        }
                    }
                    let prefix_width = display_width(&indent)
                        + display_width(connector)
                        + display_width(&glyph)
                        + 1;
                    let total_width = usize::from(projects_inner_width);
                    // Let the label keep enough room to stay identifiable;
                    // the state reason is the least important part of the row.
                    let label_budget = total_width.saturating_sub(prefix_width + 12);
                    let label = truncate_to_width(delegation.label(), label_budget);
                    let detail = truncate_to_width(
                        &detail,
                        total_width.saturating_sub(prefix_width + display_width(&label)),
                    );
                    ListItem::new(Line::from(vec![
                        Span::styled(indent, Style::default().fg(self.theme.project_icon)),
                        Span::styled(connector, Style::default().fg(self.theme.project_icon)),
                        Span::styled(format!("{glyph} "), Style::default().fg(color)),
                        Span::styled(label, Style::default().fg(self.theme.hint_dim_desc_fg)),
                        Span::styled(detail, Style::default().fg(self.theme.hint_dim_desc_fg)),
                    ]))
                }
                LeftItem::RelatedSeparator => ListItem::new(left_section_separator_line(
                    projects_inner_width,
                    &self.theme,
                    "Orchestrated work",
                )),
                LeftItem::RelatedGroupLabel(group_index) => {
                    let group = &self.groups[*group_index];
                    let label = related_group_label_for(&self.sessions, group);
                    let count = self
                        .sessions
                        .iter()
                        .filter(|session| {
                            session.group_id.as_deref() == Some(group.id.as_str())
                                && session.parent_session_id.is_some()
                        })
                        .count();
                    ListItem::new(Line::from(vec![
                        Span::styled("⇄ ", Style::default().fg(self.theme.related_link_fg)),
                        Span::styled(
                            label,
                            Style::default()
                                .fg(self.theme.hint_dim_desc_fg)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!(" ({count})"),
                            Style::default().fg(self.theme.provider_label_fg),
                        ),
                    ]))
                }
                LeftItem::StartingSeparator => ListItem::new(Line::from(Span::styled(
                    "─",
                    Style::default().fg(self.theme.header_separator_fg),
                ))),
                LeftItem::StartingHeader => {
                    let icon = if self.collapsed_projects.contains(STARTING_PROJECT_ID) {
                        "▸ "
                    } else {
                        "▾ "
                    };
                    let spans = vec![
                        Span::styled(icon, Style::default().fg(self.theme.project_icon)),
                        Span::styled(
                            STARTING_PROJECT_NAME.to_string(),
                            Style::default()
                                .fg(self.theme.text_fg)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            " (orchestrator)",
                            Style::default().fg(self.theme.hint_dim_desc_fg),
                        ),
                    ];
                    ListItem::new(Line::from(spans))
                }
                LeftItem::StartingEmpty => {
                    let spans = vec![
                        Span::styled("  ＋ ", Style::default().fg(self.theme.project_icon)),
                        Span::styled(
                            "Start something new",
                            Style::default().fg(self.theme.hint_dim_desc_fg),
                        ),
                    ];
                    ListItem::new(Line::from(spans))
                }
                LeftItem::EmptyProjectsSeparator => {
                    after_empty_projects_separator = true;
                    ListItem::new(left_section_separator_line(
                        projects_inner_width,
                        &self.theme,
                        "Projects with no agents",
                    ))
                }
            })
            .collect::<Vec<_>>();
        // The search field lives inside the projects block, above the list.
        projects_block.render(projects_area, frame.buffer_mut());
        let (search_area, list_area) = if show_search && search_fits {
            let [sa, la] = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(2), Constraint::Min(1)])
                .areas(projects_inner);
            (Some(sa), la)
        } else {
            (None, projects_inner)
        };

        if let Some(search_area) = search_area {
            let query = self.left_search.text.clone();
            let search_line = if self.left_search_active {
                let mut line = render_single_line_cursor_input(
                    "/ ",
                    &query,
                    self.left_search.cursor,
                    self.theme.input_cursor_fg,
                    self.theme.input_cursor_bg,
                );
                if query.is_empty() {
                    line.spans.push(Span::styled(
                        " Type to filter projects and agents…",
                        Style::default().fg(self.theme.hint_dim_desc_fg),
                    ));
                }
                line
            } else {
                Line::from(vec![
                    Span::styled("/ ", Style::default().fg(self.theme.hint_dim_desc_fg)),
                    Span::styled(query, Style::default().fg(self.theme.hint_dim_desc_fg)),
                ])
            };
            Paragraph::new(search_line)
                .block(
                    Block::default()
                        .borders(Borders::BOTTOM)
                        .border_style(Style::default().fg(self.theme.border_normal)),
                )
                .render(search_area, frame.buffer_mut());
        }

        self.mouse_layout.left_list = list_area;
        let mut state =
            ListState::default().with_selected(if self.left_section == LeftSection::Projects {
                Some(self.selected_left)
            } else {
                None
            });
        if items.is_empty() && self.left_search_is_filtering() {
            let message = format!(
                "No projects or agents match \"{}\"",
                self.left_search.text.trim()
            );
            let message = truncate_to_width(&message, list_area.width as usize);
            Paragraph::new(Line::from(Span::styled(
                message,
                Style::default().fg(self.theme.hint_dim_desc_fg),
            )))
            .render(list_area, frame.buffer_mut());
            self.mouse_layout.left_list_offset = 0;
        } else {
            StatefulWidget::render(
                List::new(items).highlight_style(self.theme.selection_style()),
                list_area,
                frame.buffer_mut(),
                &mut state,
            );
            self.mouse_layout.left_list_offset = state.offset();
        }

        // Render terminals section if any terminals exist.

        if let Some(term_area) = terminals_area {
            let terminals_focused = focused && self.left_section == LeftSection::Terminals;
            let term_title = format!("Terminals ({})", terminal_render_data.len());
            self.mouse_layout.terminal_list = self
                .themed_block(&term_title, terminals_focused)
                .inner(term_area);
            let term_items: Vec<ListItem> = terminal_render_data
                .iter()
                .map(|(id, label, fg_cmd)| {
                    let color = self.theme.session_active;
                    let mut spans = vec![Span::styled("● ", Style::default().fg(color))];
                    if let Some(cmd) = fg_cmd {
                        spans.push(Span::styled(cmd.clone(), Style::default().fg(color)));
                        spans.push(Span::styled(
                            format!(" · {label}"),
                            Style::default().fg(self.theme.provider_label_fg),
                        ));
                    } else {
                        spans.push(Span::styled(label.clone(), Style::default().fg(color)));
                    }
                    if let Some(delivery) = self
                        .macro_deliveries
                        .values()
                        .find(|delivery| delivery.terminal_id.as_deref() == Some(id.as_str()))
                    {
                        let (icon, badge_color) =
                            macro_delivery_state_badge(delivery.state, &self.theme);
                        spans.push(Span::styled(
                            format!(" {icon} macro"),
                            Style::default().fg(badge_color),
                        ));
                    }
                    ListItem::new(Line::from(spans))
                })
                .collect();
            let mut term_state = ListState::default().with_selected(
                if self.left_section == LeftSection::Terminals {
                    Some(self.selected_terminal_index)
                } else {
                    None
                },
            );
            StatefulWidget::render(
                List::new(term_items)
                    .block(self.themed_block(&term_title, terminals_focused))
                    .highlight_style(self.theme.selection_style()),
                term_area,
                frame.buffer_mut(),
                &mut term_state,
            );
        } else {
            self.mouse_layout.terminal_list = Rect::default();
        }
    }

    fn render_center(&mut self, frame: &mut Frame, area: Rect) {
        let focused = self.focus == FocusPane::Center;

        // Determine if a PR banner should be shown above the center pane.
        let is_input = matches!(
            (self.input_target, self.session_surface),
            (InputTarget::Agent, SessionSurface::Agent)
                | (InputTarget::Terminal, SessionSurface::Terminal)
        );
        let pr_info = if !is_input {
            self.selected_session()
                .and_then(|s| self.pr_statuses.get(&s.id))
                .cloned()
        } else {
            None
        };
        let delegation_banner = if !is_input {
            self.selected_session().and_then(|session| {
                let delegation = self.delegation_for_session(&session.id)?.clone();
                let parent_label = self
                    .sessions
                    .iter()
                    .find(|candidate| candidate.id == delegation.parent_session_id)
                    .map(|parent| parent.mission_name())
                    .unwrap_or_else(|| "a parent agent".to_string());
                Some((delegation, parent_label))
            })
        } else {
            None
        };
        let pr_banner_at_top = pr_info.is_some() && !self.pr_banner_at_bottom;
        let pr_banner_at_bottom = pr_info.is_some() && self.pr_banner_at_bottom;
        let top_banner_height =
            u16::from(pr_banner_at_top) + u16::from(delegation_banner.is_some());
        let bottom_banner_height = u16::from(pr_banner_at_bottom);

        let [top_banner_area, pane_area, bottom_banner_area] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(top_banner_height),
                Constraint::Min(1),
                Constraint::Length(bottom_banner_height),
            ])
            .areas(area);

        let mut banner_y = top_banner_area.y;
        if pr_banner_at_top && let Some(ref pr) = pr_info {
            let pr_area = Rect {
                x: top_banner_area.x,
                y: banner_y,
                width: top_banner_area.width,
                height: 1,
            };
            self.render_pr_banner(frame, pr_area, pr);
            banner_y = banner_y.saturating_add(1);
        }
        if let Some((delegation, parent_label)) = delegation_banner.as_ref()
            && banner_y < area.y.saturating_add(area.height)
        {
            let delegation_area = Rect {
                x: top_banner_area.x,
                y: banner_y,
                width: top_banner_area.width,
                height: 1,
            };
            self.render_delegation_banner(frame, delegation_area, delegation, parent_label);
        }
        if pr_banner_at_bottom && let Some(ref pr) = pr_info {
            self.render_pr_banner(frame, bottom_banner_area, pr);
        }

        match &self.center_mode {
            CenterMode::Diff { .. } => {
                self.render_diff(frame, pane_area, focused);
            }
            CenterMode::Agent if !matches!(self.fullscreen_overlay, FullscreenOverlay::None) => {
                // Skip agent rendering here — fullscreen overlay handles it.
                // Rendering in both places causes the PTY to be resized twice
                // per frame (once to the small pane, once to the overlay).
                let title = self.center_pane_agent_title();
                self.themed_block(&title, focused)
                    .render(pane_area, frame.buffer_mut());
            }
            CenterMode::Agent => {
                let title = self.center_pane_agent_title();
                // Center pane always renders the agent; terminal is an overlay.
                let saved = self.session_surface;
                self.session_surface = SessionSurface::Agent;
                self.render_agent_terminal(frame, pane_area, &title, focused);
                self.session_surface = saved;
            }
        }
    }

    fn render_diff(&mut self, frame: &mut Frame, area: Rect, focused: bool) {
        let (lines, meta, scroll, gutter_width) = match &self.center_mode {
            CenterMode::Diff {
                lines,
                meta,
                scroll,
                gutter_width,
                ..
            } => (Arc::clone(lines), Arc::clone(meta), *scroll, *gutter_width),
            _ => return,
        };

        let outer_block = self.themed_block("Diff", focused);
        let inner = outer_block.inner(area);
        outer_block.render(area, frame.buffer_mut());

        if inner.height < 3 || inner.width < 4 {
            return;
        }

        let hint_height = 2;
        let [content_area, hint_area] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(hint_height)])
            .areas(inner);
        self.mouse_layout.agent_term = Some(content_area);

        self.last_diff_height = content_area.height;

        let w = content_area.width.max(1) as usize;
        let selected_range = self
            .diff_selection
            .as_ref()
            .map(|selection| selection.ordered_range());
        let selected_style = Style::default().bg(self.theme.selection_bg);
        let display_lines = lines
            .iter()
            .enumerate()
            .map(|(idx, line)| {
                if selected_range.is_some_and(|(start, end)| idx >= start && idx <= end) {
                    Line::from(
                        line.spans
                            .iter()
                            .map(|span| {
                                let mut style = span.style;
                                style = style.bg(self.theme.selection_bg);
                                Span::styled(span.content.to_string(), style)
                            })
                            .collect::<Vec<_>>(),
                    )
                    .style(selected_style)
                } else {
                    line.clone()
                }
            })
            .collect::<Vec<_>>();
        self.last_diff_visual_map.clear();

        if gutter_width > 0 {
            // Gutter-aware wrapping: continuation lines are indented to align
            // with the content column past the gutter.
            let mut wrapped = Vec::new();
            for (logical_idx, line) in display_lines.iter().enumerate() {
                let single = [line.clone()];
                let mut visual = crate::diff::wrap_diff_lines(&single, w, gutter_width);
                self.last_diff_visual_map
                    .extend(std::iter::repeat_n(logical_idx, visual.len()));
                wrapped.append(&mut visual);
            }
            self.last_diff_visual_lines = wrapped.len() as u16;

            let max_scroll = self
                .last_diff_visual_lines
                .saturating_sub(content_area.height);
            let scroll = scroll.min(max_scroll);
            if let CenterMode::Diff {
                scroll: stored_scroll,
                ..
            } = &mut self.center_mode
            {
                *stored_scroll = scroll;
            }

            Paragraph::new(wrapped)
                .scroll((scroll, 0))
                .render(content_area, frame.buffer_mut());
        } else {
            // No gutter — fall back to ratatui's built-in wrapping.
            self.last_diff_visual_lines = display_lines
                .iter()
                .enumerate()
                .map(|(idx, l)| {
                    let lw = l.width();
                    let visual_count = if lw <= w { 1u16 } else { lw.div_ceil(w) as u16 };
                    self.last_diff_visual_map
                        .extend(std::iter::repeat_n(idx, visual_count as usize));
                    visual_count
                })
                .sum();

            let max_scroll = self
                .last_diff_visual_lines
                .saturating_sub(content_area.height);
            let scroll = scroll.min(max_scroll);
            if let CenterMode::Diff {
                scroll: stored_scroll,
                ..
            } = &mut self.center_mode
            {
                *stored_scroll = scroll;
            }

            Paragraph::new(display_lines)
                .wrap(Wrap { trim: false })
                .scroll((scroll, 0))
                .render(content_area, frame.buffer_mut());
        }
        self.diff_cursor = self.diff_cursor.min(meta.len().saturating_sub(1));

        // Hint bar with top border (same style as agent terminal).
        if hint_area.height > 0 {
            let desc_style = Style::default().fg(self.theme.hint_dim_desc_fg);
            let scroll_down = self.bindings.labels_for(Action::ScrollPageDown);
            let scroll_up = self.bindings.labels_for(Action::ScrollPageUp);
            let scroll_line = self.bindings.label_for(Action::ScrollLineDown);
            let close = self.bindings.label_for(Action::CloseOverlay);
            let select = self.bindings.label_for(Action::StartDiffSelection);
            let comment = self.bindings.label_for(Action::CaptureDiffComment);
            let mut spans: Vec<Span> = Vec::new();

            if scroll > 0 {
                spans.extend(self.theme.dim_key_badge_default(&scroll_down));
                spans.push(Span::styled(" down, ", desc_style));
                spans.extend(self.theme.dim_key_badge_default(&scroll_up));
                spans.push(Span::styled(" up, ", desc_style));
                spans.extend(self.theme.dim_key_badge_default(&scroll_line));
                spans.push(Span::styled(" one line. ", desc_style));
            } else {
                spans.extend(self.theme.dim_key_badge_default(&scroll_up));
                spans.push(Span::styled(" ", desc_style));
                spans.extend(self.theme.dim_key_badge_default(&scroll_down));
                spans.push(Span::styled(" to scroll. ", desc_style));
                spans.extend(self.theme.dim_key_badge_default(&scroll_line));
                spans.push(Span::styled(" one line. ", desc_style));
            }
            spans.extend(self.theme.dim_key_badge_default(&close));
            spans.push(Span::styled(" close diff.", desc_style));
            spans.push(Span::raw("  "));
            spans.extend(self.theme.dim_key_badge_default(&select));
            spans.push(Span::styled(" select. ", desc_style));
            spans.extend(self.theme.dim_key_badge_default(&comment));
            spans.push(Span::styled(" comment.", desc_style));

            Paragraph::new(Line::from(spans))
                .block(
                    Block::default()
                        .borders(Borders::TOP)
                        .border_style(Style::default().fg(self.theme.border_normal)),
                )
                .render(hint_area, frame.buffer_mut());
        }
    }

    /// Render the ASCII "yvo" logo centered in the given area, with an
    /// optional feature tip displayed below.
    fn render_ascii_logo(&mut self, frame: &mut Frame, area: Rect) {
        if area.width < ASCII_LOGO_WIDTH || area.height < ASCII_LOGO_HEIGHT {
            return;
        }

        // Rotate the tip when the logo becomes visible again after being
        // hidden, or when the selected left-pane item changes while the logo
        // stays visible.
        if !self.welcome_logo_visible || self.welcome_tip_selection != self.selected_left {
            self.welcome_tip_index = self.welcome_tip_index.wrapping_add(1);
        }
        self.welcome_logo_visible = true;
        self.welcome_tip_selection = self.selected_left;

        let (logo, logo_w, logo_h) = (ASCII_LOGO, ASCII_LOGO_WIDTH, ASCII_LOGO_HEIGHT);

        let total_height = logo_h + TIP_GAP + TIP_MAX_LINES;
        let show_tip = area.width >= TIP_MAX_WIDTH && area.height >= total_height;

        let block_height = if show_tip { total_height } else { logo_h };
        let x = area.x + (area.width - logo_w) / 2;
        let y = area.y + (area.height - block_height) / 2;

        // --- logo ---
        let style = Style::default().fg(self.theme.border_normal);
        let lines: Vec<Line> = logo.iter().map(|l| Line::styled(*l, style)).collect();
        Paragraph::new(lines).render(Rect::new(x, y, logo_w, logo_h), frame.buffer_mut());

        // --- tip pill ---
        if show_tip {
            let text_fn = &WELCOME_TIPS[self.welcome_tip_index % WELCOME_TIPS.len()];
            let tip_text = text_fn(&self.bindings);

            let pill_span = Span::styled(
                " Tip ",
                Style::default()
                    .fg(self.theme.tip_pill_fg)
                    .bg(self.theme.tip_pill_bg)
                    .add_modifier(Modifier::BOLD),
            );

            let normal = Style::default().fg(self.theme.tip_text_fg);
            let highlight = Style::default()
                .fg(self.theme.tip_highlight_fg)
                .add_modifier(Modifier::BOLD);

            let mut spans: Vec<Span> = vec![pill_span, Span::raw(" ")];
            let mut inside_backtick = false;
            for segment in tip_text.split('`') {
                if !segment.is_empty() {
                    spans.push(Span::styled(
                        segment.to_owned(),
                        if inside_backtick { highlight } else { normal },
                    ));
                }
                inside_backtick = !inside_backtick;
            }

            let tip_line = Line::from(spans);
            let tip_width = TIP_MAX_WIDTH.min(area.width.saturating_sub(2));
            let tip_x = area.x + (area.width - tip_width) / 2;
            let tip_y = y + logo_h + TIP_GAP;

            Paragraph::new(vec![tip_line])
                .wrap(Wrap { trim: false })
                .alignment(ratatui::layout::Alignment::Center)
                .render(
                    Rect::new(tip_x, tip_y, tip_width, TIP_MAX_LINES),
                    frame.buffer_mut(),
                );
        }
    }

    fn render_terminal_placeholder(
        &self,
        frame: &mut Frame,
        area: Rect,
        status: CompanionTerminalStatus,
        command_name: Option<&str>,
    ) {
        if area.width < 4 || area.height < 3 {
            return;
        }

        let (icon, label) = companion_terminal_status_meta(status);
        let command_name = command_name.unwrap_or("terminal");
        let lines = match status {
            CompanionTerminalStatus::NotLaunched => vec![
                Line::from(Span::styled(
                    format!("{icon} Companion terminal not launched"),
                    Style::default().fg(companion_terminal_status_color(&self.theme, status)),
                )),
                Line::from(Span::styled(
                    format!(
                        "Launch {command_name} explicitly when you need a shell in this worktree."
                    ),
                    Style::default().fg(self.theme.hint_dim_desc_fg),
                )),
            ],
            CompanionTerminalStatus::Running => vec![
                Line::from(Span::styled(
                    format!("{icon} Companion terminal {label}"),
                    Style::default().fg(companion_terminal_status_color(&self.theme, status)),
                )),
                Line::from(Span::styled(
                    "The PTY is alive even when hidden from the center pane.",
                    Style::default().fg(self.theme.hint_dim_desc_fg),
                )),
            ],
            CompanionTerminalStatus::Exited => vec![
                Line::from(Span::styled(
                    format!("{icon} Companion terminal exited"),
                    Style::default().fg(companion_terminal_status_color(&self.theme, status)),
                )),
                Line::from(Span::styled(
                    "Relaunch it explicitly to start a fresh shell.",
                    Style::default().fg(self.theme.hint_dim_desc_fg),
                )),
            ],
        };

        let height = lines.len() as u16;
        let y = area.y + area.height.saturating_sub(height) / 2;
        Paragraph::new(lines)
            .alignment(ratatui::layout::Alignment::Center)
            .render(
                Rect::new(area.x, y, area.width, height.max(1)),
                frame.buffer_mut(),
            );
    }

    fn render_agent_terminal(&mut self, frame: &mut Frame, area: Rect, title: &str, focused: bool) {
        let nudge_active = self.is_nudge_active();
        let outer_block = if nudge_active {
            self.themed_block(title, focused)
                .border_style(Style::default().fg(self.theme.nudge_border))
        } else {
            self.themed_block(title, focused)
        };
        let inner = outer_block.inner(area);
        outer_block.render(area, frame.buffer_mut());

        if inner.height < 2 || inner.width < 4 {
            return;
        }

        let active_surface = self.session_surface;
        let terminal_status = self.selected_companion_terminal_status();
        let is_input = matches!(
            (self.input_target, active_surface),
            (InputTarget::Agent, SessionSurface::Agent)
                | (InputTarget::Terminal, SessionSurface::Terminal)
        );
        let mut scrollback_offset: usize = 0;
        let mut rendered_content = false;

        // Reserve 2 lines at the bottom for the hint bar (top border + text).
        let hint_height = 2;
        let [term_area, hint_area] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(hint_height)])
            .areas(inner);
        self.mouse_layout.agent_term = Some(term_area);

        // Get the selected session's PTY screen.
        let session_id = self.selected_session().map(|s| s.id.clone());
        let session_provider_name = match active_surface {
            SessionSurface::Agent => self
                .selected_session()
                .map(|s| self.running_provider_for(s).as_str().to_owned()),
            SessionSurface::Terminal => Some(
                self.config
                    .terminal
                    .command
                    .rsplit(std::path::MAIN_SEPARATOR)
                    .next()
                    .unwrap_or(self.config.terminal.command.as_str())
                    .to_string(),
            ),
        };
        let session_active = match active_surface {
            SessionSurface::Agent => session_id
                .as_ref()
                .map(|id| self.providers.contains_key(id))
                .unwrap_or(false),
            SessionSurface::Terminal => terminal_status.is_running(),
        };
        let new_size = (term_area.height, term_area.width);
        let should_resize = new_size != self.last_pty_size && new_size.0 > 0 && new_size.1 > 0;
        if should_resize {
            self.last_pty_size = new_size;
        }

        if let Some(provider) = self.selected_terminal_surface_client() {
            rendered_content = true;
            // Resize PTY if needed.
            if should_resize {
                let _ = provider.resize(new_size.0, new_size.1);
            }

            if !provider.has_output() {
                // Show a centered loading card until the PTY produces output.
                let idx = self.spinner_frame_index();
                let spinner = crate::theme::SPINNER_FRAMES[idx];
                let (label_spans, label_len) = match session_provider_name.as_deref() {
                    Some(name) => {
                        let prefix = match active_surface {
                            SessionSurface::Agent => "Starting ",
                            SessionSurface::Terminal => "Launching ",
                        };
                        let text_len = prefix.len() + name.len() + "...".len();
                        let spans = vec![
                            Span::styled(prefix, Style::default().fg(self.theme.hint_desc_fg)),
                            Span::styled(
                                name.to_owned(),
                                Style::default().fg(self.theme.branch_fg),
                            ),
                            Span::styled("...", Style::default().fg(self.theme.hint_desc_fg)),
                        ];
                        (spans, text_len)
                    }
                    None => {
                        let text = match active_surface {
                            SessionSurface::Agent => "Starting agent...",
                            SessionSurface::Terminal => "Launching terminal...",
                        };
                        let spans = vec![Span::styled(
                            text,
                            Style::default().fg(self.theme.hint_desc_fg),
                        )];
                        (spans, text.len())
                    }
                };

                // Card dimensions: border + padding + content + padding + border.
                // +2 for spinner + space prefix.
                let content_w = label_len as u16 + 2;
                let card_w = (content_w + 2 + 6).min(term_area.width); // 2 borders + 6 padding
                let card_h: u16 = 5; // top border, blank, spinner, blank, bottom border

                if term_area.width >= card_w && term_area.height >= card_h {
                    let cx = term_area.x + (term_area.width - card_w) / 2;
                    let cy = term_area.y + (term_area.height - card_h) / 2;
                    let card_area = Rect::new(cx, cy, card_w, card_h);

                    let card_block = Block::default()
                        .borders(Borders::ALL)
                        .border_type(ratatui::widgets::BorderType::Rounded)
                        .border_style(Style::default().fg(self.theme.border_normal));
                    let card_inner = card_block.inner(card_area);
                    card_block.render(card_area, frame.buffer_mut());

                    // Render spinner + label centered inside the card.
                    let mut spans = vec![Span::styled(
                        format!("{spinner} "),
                        Style::default()
                            .fg(self.theme.hint_key_fg)
                            .add_modifier(Modifier::BOLD),
                    )];
                    spans.extend(label_spans);
                    let line = Line::from(spans);
                    Paragraph::new(line)
                        .alignment(ratatui::layout::Alignment::Center)
                        .render(
                            Rect::new(
                                card_inner.x,
                                card_inner.y + card_inner.height / 2,
                                card_inner.width,
                                1,
                            ),
                            frame.buffer_mut(),
                        );
                }
            } else {
                // Capture alt-screen state before mutable borrows — we need
                // it below (after `refresh_snapshot_buf` takes &mut self) to
                // decide whether the scrollback indicator applies.
                let is_alt_screen = provider.is_alt_screen();

                // Render the current terminal viewport into the ratatui
                // buffer, reusing the pre-allocated snapshot buffer to
                // avoid per-frame heap allocation.
                self.refresh_snapshot_buf();
                scrollback_offset = self.snapshot_buf.scrollback_offset;

                // When returning from scrollback to the live bottom,
                // clear the PTY area so stale cells don't linger in
                // ratatui's diff buffer.
                if scrollback_offset != self.prev_scrollback_offset {
                    Clear.render(term_area, frame.buffer_mut());
                }
                self.prev_scrollback_offset = scrollback_offset;

                let hyperlink_ranges = terminal_links::ranges(&self.snapshot_buf);
                let selection_right_boundary = self
                    .terminal_selection
                    .as_ref()
                    .and_then(|sel| self.terminal_selection_right_boundary(sel));
                let buf = frame.buffer_mut();
                for cell in &self.snapshot_buf.cells {
                    if cell.row >= self.snapshot_buf.rows
                        || cell.col >= self.snapshot_buf.cols
                        || cell.row >= term_area.height
                        || cell.col >= term_area.width
                    {
                        continue;
                    }
                    let mut style = terminal_snapshot_cell_style(
                        cell,
                        self.snapshot_buf.cursor,
                        is_input,
                        &self.theme,
                    );
                    // Overlay selection highlight if this cell is selected.
                    if let Some(sel) = &self.terminal_selection
                        && sel.anchor != sel.end
                        && sel.contains(cell.row, cell.col)
                        && selection_right_boundary.is_none_or(|divider| cell.col < divider)
                    {
                        style = self.theme.selection_style();
                    }
                    let hyperlink = terminal_links::url_for_cell(cell, &hyperlink_ranges);
                    draw_terminal_snapshot_cell(buf, term_area, cell, style, hyperlink);
                }

                // Suppress the scrollback indicator when the child is using
                // the alternate screen buffer — the alt grid has no history,
                // so the label would be misleading even if it somehow rendered.
                if !is_alt_screen
                    && let Some(label) = scrollback_indicator_label(
                        self.snapshot_buf.scrollback_offset,
                        self.snapshot_buf.scrollback_total,
                    )
                {
                    let badge_width = label.len() as u16;
                    if term_area.height > 0 && badge_width <= term_area.width {
                        Paragraph::new(label)
                            .style(
                                Style::default()
                                    .fg(self.theme.scroll_indicator_fg)
                                    .bg(self.theme.scroll_indicator_bg),
                            )
                            .render(
                                Rect::new(
                                    term_area.x + term_area.width - badge_width,
                                    term_area.y,
                                    badge_width,
                                    1,
                                ),
                                frame.buffer_mut(),
                            );
                    }
                }
            }
        }

        if rendered_content {
            self.welcome_logo_visible = false;
        } else {
            match active_surface {
                SessionSurface::Agent => self.render_ascii_logo(frame, term_area),
                SessionSurface::Terminal => {
                    self.welcome_logo_visible = false;
                    self.render_terminal_placeholder(
                        frame,
                        term_area,
                        terminal_status,
                        session_provider_name.as_deref(),
                    );
                }
            }
        }

        // Hint bar with top border.
        if hint_area.height > 0 {
            // Pre-compute all key labels so they outlive the Span borrows.
            let exit_key = self.bindings.label_for(Action::ExitInteractive);
            let scroll_down = self.bindings.labels_for(Action::ScrollPageDown);
            let scroll_up = self.bindings.labels_for(Action::ScrollPageUp);
            let scroll_line = self.bindings.label_for(Action::ScrollLineDown);
            let focus_agent = self.bindings.labels_for(Action::FocusAgent);
            let reconnect = self.bindings.labels_for(Action::ReconnectAgent);

            let macro_key = self.bindings.label_for(Action::OpenMacroBar);
            let hint_line = if is_input {
                let desc_style = Style::default().fg(self.theme.hint_dim_desc_fg);
                let mut spans: Vec<Span> = Vec::new();
                spans.extend(self.theme.dim_key_badge_default(&exit_key));
                spans.push(Span::styled(" return  ", desc_style));
                spans.extend(self.theme.dim_key_badge_default(&scroll_up));
                spans.push(Span::styled(" up  ", desc_style));
                spans.extend(self.theme.dim_key_badge_default(&scroll_down));
                if scrollback_offset > 0 {
                    spans.push(Span::styled(" down  ", desc_style));
                    spans.extend(self.theme.dim_key_badge_default(&scroll_line));
                    spans.push(Span::styled(" down one line", desc_style));
                } else {
                    spans.push(Span::styled(" down", desc_style));
                }
                if !self.filtered_macros("").is_empty() && !macro_key.is_empty() {
                    spans.push(Span::styled(" ", desc_style));
                    spans.extend(self.theme.dim_key_badge_default(&macro_key));
                    spans.push(Span::styled(" macros.", desc_style));
                }
                Line::from(spans)
            } else if scrollback_offset > 0 {
                let desc_style = Style::default().fg(self.theme.hint_dim_desc_fg);
                let mut spans: Vec<Span> = Vec::new();
                spans.extend(self.theme.dim_key_badge_default(&scroll_down));
                spans.push(Span::styled(" down, ", desc_style));
                spans.extend(self.theme.dim_key_badge_default(&scroll_up));
                spans.push(Span::styled(" up, ", desc_style));
                spans.extend(self.theme.dim_key_badge_default(&scroll_line));
                spans.push(Span::styled(" one line.", desc_style));
                Line::from(spans)
            } else {
                let desc_style = Style::default().fg(self.theme.hint_dim_desc_fg);
                let mut spans: Vec<Span> = Vec::new();
                if matches!(active_surface, SessionSurface::Terminal) {
                    match terminal_status {
                        CompanionTerminalStatus::Running => {
                            spans.push(Span::styled(
                                "Companion terminal is running. Hidden terminals stay alive in this worktree.",
                                desc_style,
                            ));
                        }
                        CompanionTerminalStatus::Exited => {
                            spans.push(Span::styled(
                                "Companion terminal exited. Relaunch it explicitly to start a fresh shell.",
                                desc_style,
                            ));
                        }
                        CompanionTerminalStatus::NotLaunched => {
                            spans.push(Span::styled(
                                "Companion terminal is not launched yet. Launch it explicitly when needed.",
                                desc_style,
                            ));
                        }
                    }
                } else if session_active && nudge_active {
                    let warn_style = Style::default().fg(self.theme.nudge_border);
                    spans.push(Span::styled(
                        "Read-only \u{2014} agent needs full keyboard control. ",
                        warn_style,
                    ));
                    spans.extend(self.theme.dim_key_badge_default(&focus_agent));
                    spans.push(Span::styled(" to interact.", desc_style));
                } else if session_active {
                    spans.extend(self.theme.dim_key_badge_default(&focus_agent));
                    spans.push(Span::styled(" to interact. ", desc_style));
                    spans.extend(self.theme.dim_key_badge_default(&scroll_up));
                    spans.push(Span::styled(" ", desc_style));
                    spans.extend(self.theme.dim_key_badge_default(&scroll_down));
                    spans.push(Span::styled(" to scroll. ", desc_style));
                    spans.extend(self.theme.dim_key_badge_default(&scroll_line));
                    spans.push(Span::styled(" one line.", desc_style));
                } else if session_id.is_some() {
                    spans.push(Span::styled("Agent CLI exited. Press ", desc_style));
                    spans.extend(self.theme.dim_key_badge_default(&reconnect));
                    spans.push(Span::styled(" to relaunch or ", desc_style));
                    spans.extend(self.theme.dim_key_badge_default(&focus_agent));
                    spans.push(Span::styled(" to interact.", desc_style));
                } else {
                    spans.push(Span::styled("No agent selected.", desc_style));
                }
                Line::from(spans)
            };
            Paragraph::new(hint_line)
                .block(
                    Block::default()
                        .borders(Borders::TOP)
                        .border_style(Style::default().fg(self.theme.border_normal)),
                )
                .render(hint_area, frame.buffer_mut());
        }
    }

    fn render_files(&mut self, frame: &mut Frame, mut area: Rect) {
        if self.right_pane_hidden() {
            return;
        }

        if self.right_collapsed {
            let focused = self.focus == FocusPane::Files;
            let all_files: Vec<(&str, Color)> = self
                .unstaged_files
                .iter()
                .chain(self.staged_files.iter())
                .map(|f| (f.status.as_str(), self.theme.file_status_fg))
                .collect();
            let items: Vec<ListItem> = all_files
                .iter()
                .map(|(s, color)| {
                    ListItem::new(Line::from(Span::styled(
                        s.to_string(),
                        Style::default().fg(*color),
                    )))
                })
                .collect();
            let mut state = ListState::default().with_selected(Some(self.files_index));
            StatefulWidget::render(
                List::new(items)
                    .block(self.themed_block("", focused))
                    .highlight_style(self.theme.selection_style()),
                area,
                frame.buffer_mut(),
                &mut state,
            );
            return;
        }

        let focused = self.focus == FocusPane::Files;

        let pr_rows = self.selected_pr_section_rows();
        if !pr_rows.is_empty() {
            let max_rows = usize::from(self.config.ui.pr_section_max_rows.max(1));
            let content_rows = pr_rows.len().min(max_rows);
            let desired_height = (content_rows + 2) as u16;
            let available = area.height.saturating_sub(3);
            let pr_height = desired_height.min(available);
            if pr_height >= 3 {
                let [pr_area, files_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Length(pr_height), Constraint::Min(3)])
                    .areas(area);
                self.render_pull_request_section(frame, pr_area, &pr_rows, focused);
                area = files_area;
            } else {
                self.mouse_layout.pr_list = None;
            }
        } else {
            self.mouse_layout.pr_list = None;
        }

        // A starting mission root has no worktree of its own, but its delegated
        // children still have PRs worth showing above the workspace info pane.
        if self
            .selected_session()
            .is_some_and(|session| session.is_starting())
        {
            self.render_starting_workspace_pane(frame, area);
            return;
        }

        let session_id = self.selected_session().map(|session| session.id.as_str());
        let change_base = self
            .selected_session()
            .and_then(|session| self.change_base_for_session(session))
            .cloned();
        let changes_title = match &change_base {
            Some(base) => format!("Changes vs {}", base.base_label),
            None => "Changes".to_string(),
        };
        let queued_count = self
            .queued_diff_comments
            .iter()
            .filter(|comment| Some(comment.session_id.as_str()) == session_id)
            .count();

        if let Some(base) = change_base.as_ref().filter(|base| base.upstream_ahead > 0)
            && area.height >= 7
        {
            let banner_height = 4u16;
            let [banner_area, files_area] = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(banner_height), Constraint::Min(3)])
                .areas(area);
            self.render_upstream_base_banner(frame, banner_area, base);
            area = files_area;
        }

        if queued_count > 0 {
            let comments_height = (queued_count as u16 + 2).clamp(4, area.height / 2).max(4);
            let [files_area, comments_area] = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(1), Constraint::Length(comments_height)])
                .areas(area);
            let list_rect = self.render_file_list(
                frame,
                files_area,
                &changes_title,
                &self.unstaged_files,
                RightSection::Unstaged,
                true,
            );
            self.mouse_layout.unstaged_list = Some(list_rect);
            self.mouse_layout.staged_list = None;
            self.mouse_layout.commit_area = None;
            self.mouse_layout.commit_text_area = None;
            self.render_diff_comment_queue(frame, comments_area, focused);
        } else {
            let list_rect = self.render_file_list(
                frame,
                area,
                &changes_title,
                &self.unstaged_files,
                RightSection::Unstaged,
                true,
            );
            self.mouse_layout.unstaged_list = Some(list_rect);
            self.mouse_layout.staged_list = None;
            self.mouse_layout.commit_area = None;
            self.mouse_layout.commit_text_area = None;
        }
    }

    fn render_upstream_base_banner(
        &self,
        frame: &mut Frame,
        area: Rect,
        change_base: &BranchChangeBase,
    ) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let rebase_key = self.bindings.label_for(Action::RebaseCurrentBranch);
        let (first, second) = upstream_base_banner_lines(change_base, &rebase_key);
        let style = Style::default().fg(self.theme.warning_fg);
        let lines = vec![
            Line::from(Span::styled(
                format!(" {first}"),
                style.add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(format!(" {second}"), style)),
        ];
        Paragraph::new(lines)
            .style(style)
            .wrap(Wrap { trim: true })
            .render(area, frame.buffer_mut());
    }

    fn render_pull_request_section(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        rows: &[PrSectionRow],
        pane_focused: bool,
    ) {
        let is_active = pane_focused && self.right_section == RightSection::PullRequests;
        let title = format!("Pull Requests ({})", rows.len());
        let block = self.themed_block(&title, is_active);
        let inner = block.inner(area);
        block.render(area, frame.buffer_mut());
        if inner.width == 0 || inner.height == 0 {
            self.mouse_layout.pr_list = None;
            return;
        }

        let selected = is_active.then_some(self.pr_index.min(rows.len().saturating_sub(1)));
        let mut state = ListState::default().with_selected(selected);
        let row_width = inner.width as usize;
        let items = rows
            .iter()
            .map(|row| self.pull_request_list_item(row, row_width))
            .collect::<Vec<_>>();
        StatefulWidget::render(
            List::new(items).highlight_style(self.theme.selection_style()),
            inner,
            frame.buffer_mut(),
            &mut state,
        );
        self.mouse_layout.pr_list = Some(inner);
        self.mouse_layout.pr_list_offset = state.offset();
    }

    fn pull_request_list_item(&self, row: &PrSectionRow, width: usize) -> ListItem<'static> {
        let Some(pr) = self.pull_requests.get(&row.key) else {
            return ListItem::new(Line::from(Span::styled(
                format!("? #{}", row.key.number),
                Style::default().fg(self.theme.hint_dim_desc_fg),
            )));
        };

        let (glyph, state_color) = match pr.state {
            crate::model::PrState::Open if pr.is_draft => ("◌", self.theme.pr_open_label),
            crate::model::PrState::Open => ("●", self.theme.pr_open_label),
            crate::model::PrState::Merged => ("✔", self.theme.pr_merged_label),
            crate::model::PrState::Closed => ("✖", self.theme.pr_closed_label),
        };
        let indent = "  ".repeat(row.depth);
        let connector = if row.depth > 0 { "└ " } else { "" };
        let related_prefix = if row.is_related { "⇄ " } else { "" };
        let number = if row.is_related {
            format!("{}#{}", pr.owner_repo, pr.number)
        } else {
            format!("#{}", pr.number)
        };
        let prefix = format!("{indent}{connector}{glyph} {related_prefix}");
        let prefix_width = display_width(&prefix);
        let number_width = display_width(&number);
        let gap = 1usize;
        let title_budget = width.saturating_sub(prefix_width + number_width + gap);
        let title = if title_budget == 0 {
            String::new()
        } else {
            truncate_to_width(pr.title.trim(), title_budget)
        };

        let mut spans = vec![Span::styled(
            format!("{indent}{connector}"),
            Style::default().fg(self.theme.related_link_fg),
        )];
        spans.push(Span::styled(
            format!("{glyph} {related_prefix}"),
            Style::default().fg(state_color),
        ));
        let number_style = if row.is_current {
            Style::default()
                .fg(state_color)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(self.theme.text_fg)
        };
        spans.push(Span::styled(number, number_style));
        if !title.is_empty() {
            spans.push(Span::styled(" ", Style::default()));
            let title_style = if row.is_current {
                Style::default().add_modifier(Modifier::BOLD)
            } else if row.is_related {
                Style::default().fg(self.theme.hint_dim_desc_fg)
            } else {
                Style::default().fg(self.theme.text_fg)
            };
            spans.push(Span::styled(title, title_style));
        }
        ListItem::new(Line::from(spans))
    }

    fn render_starting_workspace_pane(&mut self, frame: &mut Frame, area: Rect) {
        let focused = self.focus == FocusPane::Files;
        let block = self.themed_block("Starting Point", focused);
        let inner = block.inner(area);
        block.render(area, frame.buffer_mut());
        self.mouse_layout.unstaged_list = None;
        self.mouse_layout.staged_list = None;
        self.mouse_layout.commit_area = None;
        self.mouse_layout.commit_text_area = None;

        let Some(session) = self.selected_session() else {
            return;
        };
        let workspace = session.worktree_path.clone();
        let group_ids = self.mission_group_ids_for(session);
        let mission_children = self
            .sessions
            .iter()
            .filter(|candidate| {
                candidate.id != session.id
                    && (candidate.parent_session_id.as_deref() == Some(session.id.as_str())
                        || candidate
                            .group_id
                            .as_deref()
                            .is_some_and(|id| group_ids.iter().any(|gid| gid == id)))
            })
            .collect::<Vec<_>>();
        let pending_delegations = self
            .delegations
            .iter()
            .filter(|delegation| {
                delegation.parent_session_id == session.id && delegation.child_session_id.is_none()
            })
            .count();
        let mut repositories = mission_children
            .iter()
            .map(|child| self.project_name_for_session(child))
            .collect::<Vec<_>>();
        repositories.sort();
        repositories.dedup();

        let mut lines = vec![
            Line::from(""),
            Line::from(Span::styled(
                " This agent runs outside a git repository.",
                Style::default().fg(self.theme.text_fg),
            )),
            Line::from(""),
            Line::from(Span::styled(
                " Starting folder:",
                Style::default().fg(self.theme.provider_label_fg),
            )),
            Line::from(Span::styled(
                format!(
                    " {}",
                    git::ellipsize_middle(&workspace, inner.width.saturating_sub(2) as usize)
                ),
                Style::default().fg(self.theme.branch_fg),
            )),
            Line::from(""),
            Line::from(Span::styled(
                format!(" Mission agents: {}", mission_children.len()),
                Style::default().fg(self.theme.provider_label_fg),
            )),
        ];
        if mission_children.is_empty() {
            lines.push(Line::from(Span::styled(
                "  No delegated agents yet.",
                Style::default().fg(self.theme.hint_desc_fg),
            )));
        } else {
            for child in mission_children.iter().take(6) {
                lines.push(Line::from(Span::styled(
                    format!(
                        "  • {} ({})",
                        git::ellipsize_middle(
                            &child.display_name(),
                            inner.width.saturating_sub(8) as usize
                        ),
                        child.status.as_str()
                    ),
                    Style::default().fg(self.theme.hint_desc_fg),
                )));
            }
            if mission_children.len() > 6 {
                lines.push(Line::from(Span::styled(
                    format!("  … {} more", mission_children.len() - 6),
                    Style::default().fg(self.theme.hint_desc_fg),
                )));
            }
        }
        if pending_delegations > 0 {
            lines.push(Line::from(Span::styled(
                format!("  {pending_delegations} pending delegation(s)"),
                Style::default().fg(self.theme.hint_desc_fg),
            )));
        }
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            " Repositories:",
            Style::default().fg(self.theme.provider_label_fg),
        )));
        if repositories.is_empty() {
            lines.push(Line::from(Span::styled(
                "  none yet",
                Style::default().fg(self.theme.hint_desc_fg),
            )));
        } else {
            for repository in repositories.iter().take(4) {
                lines.push(Line::from(Span::styled(
                    format!("  • {repository}"),
                    Style::default().fg(self.theme.hint_desc_fg),
                )));
            }
        }
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            " File changes and diffs are unavailable until this agent is promoted to a project.",
            Style::default().fg(self.theme.hint_desc_fg),
        )));
        lines.push(Line::from(Span::styled(
            " Use the agent terminal, or open the starting folder in your editor.",
            Style::default().fg(self.theme.hint_desc_fg),
        )));
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .render(inner, frame.buffer_mut());
    }

    fn render_diff_comment_queue(&self, frame: &mut Frame, area: Rect, pane_focused: bool) {
        let session_id = self.selected_session().map(|session| session.id.as_str());
        let comments = self
            .queued_diff_comments
            .iter()
            .filter(|comment| Some(comment.session_id.as_str()) == session_id)
            .collect::<Vec<_>>();
        let block = self.themed_block("Agent Comments", pane_focused);
        let inner = block.inner(area);
        block.render(area, frame.buffer_mut());

        let send_key = self.bindings.label_for(Action::SendDiffComments);
        let (list_area, hint_area) = if inner.height >= 3 {
            let [list_area, hint_area] = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(1), Constraint::Length(1)])
                .areas(inner);
            (list_area, Some(hint_area))
        } else {
            (inner, None)
        };

        let width = list_area.width as usize;
        let items = comments
            .iter()
            .map(|comment| {
                let text = format!(
                    "{}:{}-{} {}",
                    comment.file_path,
                    comment.start_line + 1,
                    comment.end_line + 1,
                    comment.command
                );
                let text = if display_width(&text) > width {
                    truncate_to_width(&text, width)
                } else {
                    text
                };
                ListItem::new(Line::from(Span::styled(
                    text,
                    Style::default().fg(self.theme.hint_desc_fg),
                )))
            })
            .collect::<Vec<_>>();
        StatefulWidget::render(
            List::new(items),
            list_area,
            frame.buffer_mut(),
            &mut ListState::default(),
        );

        if let Some(hint_area) = hint_area {
            let desc_style = Style::default().fg(self.theme.hint_dim_desc_fg);
            let mut spans = Vec::new();
            spans.extend(self.theme.dim_key_badge_default(&send_key));
            spans.push(Span::styled(" Send all", desc_style));
            Paragraph::new(Line::from(spans)).render(hint_area, frame.buffer_mut());
        }
    }

    /// Render the "Staged Changes" file list and the commit input as two
    /// separate bordered blocks (bubbles).
    #[allow(dead_code)]
    fn render_staged_with_commit(&mut self, frame: &mut Frame, area: Rect, pane_focused: bool) {
        let commit_pct = self.commit_pane_height_pct.clamp(10, 80);
        let staged_pct = 100u16.saturating_sub(commit_pct).max(20);
        let [files_area, commit_area] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Percentage(staged_pct),
                Constraint::Percentage(commit_pct),
            ])
            .areas(area);

        // Staged files — normal titled block.
        let list_rect = self.render_file_list(
            frame,
            files_area,
            "Staged Changes",
            &self.staged_files,
            RightSection::Staged,
            false,
        );
        self.mouse_layout.staged_list = Some(list_rect);

        // Commit input block.
        self.render_commit_input_inner(frame, commit_area, pane_focused);
    }

    /// Render a file list inside a bordered block and return the inner `Rect`
    /// where file rows were actually placed.  Callers store this in
    /// `mouse_layout` so that mouse-hit detection matches the real rendering.
    fn render_file_list(
        &self,
        frame: &mut Frame,
        area: Rect,
        title_prefix: &str,
        files: &[ChangedFile],
        section: RightSection,
        show_hint: bool,
    ) -> Rect {
        let pane_focused = self.focus == FocusPane::Files;
        let is_active_section = pane_focused && self.right_section == section;
        let title = format!("{title_prefix} ({})", files.len());
        let block = self.themed_block(&title, is_active_section);
        let inner = block.inner(area);
        block.render(area, frame.buffer_mut());

        let (summary_area, after_summary) = if inner.height >= 3 {
            let [summary, rest] = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(2), Constraint::Min(0)])
                .areas(inner);
            (Some(summary), rest)
        } else {
            (None, inner)
        };

        if let Some(summary_area) = summary_area {
            Paragraph::new(file_list_summary_line(files, &self.theme))
                .block(
                    Block::default()
                        .borders(Borders::BOTTOM)
                        .border_style(Style::default().fg(self.theme.border_normal)),
                )
                .render(summary_area, frame.buffer_mut());
        }

        let show_search =
            is_active_section && (self.files_search_active || self.has_files_search());
        let (search_area, list_inner) = if show_search && after_summary.height >= 4 {
            let [sa, la] = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(2), Constraint::Min(1)])
                .areas(after_summary);
            (Some(sa), la)
        } else {
            (None, after_summary)
        };

        // Optionally reserve 2 lines at the bottom for the hint bar (border + text).
        let (list_area, hint_area) = if show_hint && pane_focused && list_inner.height >= 4 {
            let [la, ha] = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(1), Constraint::Length(2)])
                .areas(list_inner);
            (la, Some(ha))
        } else {
            (list_inner, None)
        };

        if let Some(search_area) = search_area {
            let query = format!("/ {}", self.files_search.text);
            Paragraph::new(query)
                .block(
                    Block::default()
                        .borders(Borders::BOTTOM)
                        .border_style(Style::default().fg(self.theme.border_normal)),
                )
                .render(search_area, frame.buffer_mut());
        }

        let inner_width = list_area.width as usize;
        let sel_style = self.theme.selection_style();
        let items = files
            .iter()
            .enumerate()
            .map(|(index, file)| {
                let is_selected = is_active_section && index == self.files_index;

                // Build the right-aligned stats string, e.g. "+12 -3".
                let stats =
                    format_line_stats(file.additions, file.deletions, file.binary, &self.theme);
                let stats_width = stats.iter().map(|s| s.width()).sum::<usize>();

                // Status prefix takes 3 chars ("M  ").
                let prefix_width = 3;
                // Leave 1 char gap between path and stats.
                let path_budget = inner_width
                    .saturating_sub(prefix_width)
                    .saturating_sub(stats_width)
                    .saturating_sub(1);

                let path = ellipsize_middle_display(&file.path, path_budget);

                let path_display_width = display_width(&path);
                let padding = inner_width
                    .saturating_sub(prefix_width)
                    .saturating_sub(path_display_width)
                    .saturating_sub(stats_width);

                let base_style = if is_selected {
                    sel_style
                } else {
                    Style::default()
                };

                let mut spans = vec![
                    Span::styled(
                        format!("{:>2} ", file.status),
                        base_style.fg(self.theme.file_status_fg),
                    ),
                    Span::styled(path, base_style),
                    Span::styled(" ".repeat(padding), base_style),
                ];
                // For stats spans, keep their green/red fg but apply selection bg when selected.
                let stats_base = if is_selected {
                    Style::default()
                        .bg(self.theme.selection_bg)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                spans.extend(stats.into_iter().map(|s| {
                    let fg = s.style.fg.unwrap_or(Color::Reset);
                    Span::styled(s.content, stats_base.fg(fg))
                }));
                ListItem::new(Line::from(spans))
            })
            .collect::<Vec<_>>();
        let selected = if is_active_section {
            Some(self.files_index)
        } else {
            None
        };
        let mut state = ListState::default().with_selected(selected);
        StatefulWidget::render(List::new(items), list_area, frame.buffer_mut(), &mut state);

        // Hint bar inside the block (same style as agent terminal / diff view).
        if let Some(ha) = hint_area {
            let stage_key = self.bindings.label_for(Action::StageUnstage);
            let search_key = self.bindings.label_for(Action::SearchFiles);
            let next_key = self.bindings.label_for(Action::SearchNext);
            let desc_style = Style::default().fg(self.theme.hint_dim_desc_fg);
            let mut spans: Vec<Span> = Vec::new();
            spans.extend(self.theme.dim_key_badge_default(&stage_key));
            spans.push(Span::styled(" stage/unstage.", desc_style));
            spans.push(Span::raw("  "));
            if self.files_search_active {
                spans.extend(self.theme.dim_key_badge_default("Enter"));
                spans.push(Span::styled(" done  ", desc_style));
                spans.extend(self.theme.dim_key_badge_default("Esc"));
                spans.push(Span::styled(" clear", desc_style));
            } else {
                spans.extend(self.theme.dim_key_badge_default(&search_key));
                spans.push(Span::styled(" search", desc_style));
                if self.has_files_search() {
                    spans.push(Span::raw("  "));
                    spans.extend(self.theme.dim_key_badge_default(&next_key));
                    spans.push(Span::styled(" next match", desc_style));
                }
            }
            Paragraph::new(Line::from(spans))
                .block(
                    Block::default()
                        .borders(Borders::TOP)
                        .border_style(Style::default().fg(self.theme.border_normal)),
                )
                .render(ha, frame.buffer_mut());
        }

        list_area
    }

    /// Render the commit input as its own bordered block.
    #[allow(dead_code)]
    fn render_commit_input_inner(&mut self, frame: &mut Frame, area: Rect, pane_focused: bool) {
        self.mouse_layout.commit_area = Some(area);
        let is_active_section = pane_focused && self.right_section == RightSection::CommitInput;
        let focused = self.input_target == InputTarget::CommitMessage;

        let block = self.themed_block("Commit Message", is_active_section || focused);
        let inner = block.inner(area);
        block.render(area, frame.buffer_mut());

        // Reserve 1 line at the bottom for the hint bar.
        let [text_area, hint_area] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(1)])
            .areas(inner);
        self.mouse_layout.commit_text_area = Some(text_area);

        // Update TextInput's display dimensions to match the available area.
        let text_w = text_area.width as usize;
        self.commit_input
            .set_display_width(if text_w > 0 { Some(text_w) } else { None });
        self.commit_input
            .set_visible_lines(text_area.height as usize);

        if let Some(overlay) = self.commit_input.overlay() {
            // Overlay (e.g. "Generating commit message…") with spinner prefix.
            let idx = self.spinner_frame_index();
            let spinner = crate::theme::SPINNER_FRAMES[idx];
            let text = format!("{spinner} {overlay}");
            Paragraph::new(text)
                .style(Style::default().fg(self.theme.hint_desc_fg))
                .render(text_area, frame.buffer_mut());
        } else if self.commit_input.is_empty() && !focused {
            // Show placeholder when unfocused and empty — nothing to render
            // (the placeholder is shown only when focused, below).
        } else {
            // Render visible lines from TextInput (handles wrapping + scroll).
            let visible = self.commit_input.visible_lines();
            let (cursor_row, cursor_col) = self.commit_input.cursor_display_position();
            let is_empty = self.commit_input.is_empty();

            // When empty and focused, show the placeholder.
            if is_empty {
                if let Some(ph) = self.commit_input.placeholder() {
                    Paragraph::new(ph.to_string())
                        .style(Style::default().fg(self.theme.hint_desc_fg))
                        .render(text_area, frame.buffer_mut());
                }
            } else {
                for (i, line_text) in visible.iter().enumerate() {
                    if i >= text_area.height as usize {
                        break;
                    }
                    let y = text_area.y + i as u16;
                    let line_area = Rect::new(text_area.x, y, text_area.width, 1);
                    Paragraph::new(line_text.as_str()).render(line_area, frame.buffer_mut());
                }
            }

            // Position the hardware cursor when focused.
            if focused && !is_empty {
                let cx = text_area.x + cursor_col as u16;
                let cy = text_area.y + cursor_row as u16;
                if cx < text_area.x + text_area.width && cy < text_area.y + text_area.height {
                    frame.set_cursor_position((cx, cy));
                }
            }
        }

        // Hint bar.
        if hint_area.height > 0 {
            let desc_style = Style::default().fg(self.theme.hint_dim_desc_fg);
            let exit = self.bindings.labels_for(Action::ExitCommitInput);
            let engage = self.bindings.labels_for(Action::EngageCommitInput);
            let ai_msg = self.bindings.label_for(Action::GenerateCommitMessage);
            let commit = self.bindings.label_for(Action::CommitChanges);
            let mut spans: Vec<Span> = Vec::new();
            if focused {
                spans.extend(self.theme.dim_key_badge_default(&exit));
                spans.push(Span::styled(" Exit", desc_style));
            } else {
                spans.extend(self.theme.dim_key_badge_default(&engage));
                spans.push(Span::styled(" Edit  ", desc_style));
                spans.extend(self.theme.dim_key_badge_default(&ai_msg));
                spans.push(Span::styled(" AI msg  ", desc_style));
                spans.extend(self.theme.dim_key_badge_default(&commit));
                spans.push(Span::styled(" Commit", desc_style));
            }
            Paragraph::new(Line::from(spans)).render(hint_area, frame.buffer_mut());
        }
    }

    fn render_footer(&self, frame: &mut Frame, area: Rect) {
        let is_on_project = !matches!(
            self.left_items().get(self.selected_left),
            Some(LeftItem::Session(_))
        );
        let ctx = match self.focus {
            FocusPane::Left if self.left_section == LeftSection::Terminals => {
                HintContext::LeftTerminal
            }
            FocusPane::Left if is_on_project => HintContext::LeftProject,
            FocusPane::Left => HintContext::LeftSession,
            FocusPane::Center => HintContext::Center,
            FocusPane::Files if self.right_section == RightSection::PullRequests => {
                HintContext::PullRequests
            }
            FocusPane::Files => HintContext::Files,
        };
        let hints = self.footer_hints_for(ctx);
        let [hints_area, status_area] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(1)])
            .areas(area);
        let max_w = hints_area.width as usize;
        let ellipsis = "…";
        let ellipsis_w = 1;

        let mut hint_spans: Vec<Span> = Vec::new();
        let bar_bg = self.theme.hint_bar_bg;
        let mut used = 0usize;
        for (i, (key, desc)) in hints.iter().enumerate() {
            // width of this hint: separator + <key> + space + desc
            let sep = if i > 0 { 1 } else { 0 };
            let hint_w = sep + key.len() + 2 + 1 + desc.len();
            if used + hint_w > max_w {
                if used + ellipsis_w <= max_w {
                    hint_spans.push(Span::styled(
                        ellipsis,
                        Style::default().fg(self.theme.hint_desc_fg).bg(bar_bg),
                    ));
                }
                break;
            }
            if i > 0 {
                hint_spans.push(Span::styled(" ", Style::default().bg(bar_bg)));
            }
            hint_spans.extend(self.theme.key_badge(key, bar_bg));
            hint_spans.push(Span::styled(
                format!(" {desc}"),
                Style::default().fg(self.theme.hint_desc_fg).bg(bar_bg),
            ));
            used += hint_w;
        }

        Paragraph::new(Line::from(hint_spans))
            .style(Style::default().bg(self.theme.hint_bar_bg))
            .render(hints_area, frame.buffer_mut());

        let tone = self.status.tone();
        let (dot, dot_color) = self.theme.status_dot(tone);
        let status_text = self.status.text();
        let msg_color = match tone {
            StatusTone::Info => self.theme.status_info_fg,
            StatusTone::Busy => self.theme.status_busy_fg,
            StatusTone::Warning => self.theme.warning_fg,
            StatusTone::Error => self.theme.status_error_fg,
        };
        let status_bg = match tone {
            StatusTone::Info => self.theme.status_info_bg,
            StatusTone::Busy => self.theme.status_busy_bg,
            StatusTone::Warning => self.theme.status_info_bg,
            StatusTone::Error => self.theme.status_error_bg,
        };
        let prefix = format!(" {dot} ");
        let prefix_w = prefix.chars().count();
        let max_status_chars = (status_area.width as usize) * (status_area.height as usize);
        let available = max_status_chars.saturating_sub(prefix_w);
        let truncated = truncate_status_text(&status_text, available);
        let status_line = Line::from(vec![
            Span::styled(prefix, Style::default().fg(dot_color).bg(status_bg)),
            Span::styled(truncated, Style::default().fg(msg_color).bg(status_bg)),
        ]);
        Paragraph::new(status_line)
            .style(Style::default().bg(status_bg))
            .wrap(Wrap { trim: false })
            .render(status_area, frame.buffer_mut());
    }

    pub(crate) fn footer_hints_for(&self, ctx: HintContext) -> Vec<(String, &'static str)> {
        let mut hints = self.bindings.hints_for(ctx);
        if matches!(ctx, HintContext::Center) && self.current_pr_info().is_some() {
            let key = self.bindings.label_for(Action::OpenCurrentPullRequest);
            if !key.is_empty() {
                hints.insert(0, (key, "PR"));
            }
        }
        hints
    }

    fn render_help(&mut self, frame: &mut Frame) {
        self.render_dim_overlay(frame);
        let area = centered_rect(72, 70, frame.area());
        self.clear_overlay_area(frame, area);

        let outer_block = self.themed_overlay_block("Help");
        let inner = outer_block.inner(area);
        outer_block.render(area, frame.buffer_mut());

        if inner.height < 3 || inner.width < 4 {
            return;
        }

        let hint_height = 2;
        let [content_area, hint_area] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(hint_height)])
            .areas(inner);
        self.overlay_layout.active = OverlayMouseLayout::Help;

        // Build help content lines.
        let mut lines: Vec<Line> = Vec::new();
        let content_width = content_area.width as usize;

        let banner_style = Style::default()
            .fg(self.theme.help_banner_fg)
            .bg(self.theme.help_banner_bg)
            .add_modifier(Modifier::BOLD);
        let body_style = Style::default().fg(self.theme.help_body_fg);

        // Helper: push a full-width banner line.
        let push_banner = |lines: &mut Vec<Line>, title: &str, width: usize| {
            let padding = width.saturating_sub(title.chars().count() + 3);
            let text = format!(" {title}{}", " ".repeat(padding));
            if !lines.is_empty() {
                lines.push(Line::from(""));
            }
            lines.push(Line::from(Span::styled(text, banner_style)));
            lines.push(Line::from(""));
        };

        // ── About yvo ──────────────────────────────────────────
        push_banner(&mut lines, "About yvo", content_width);
        lines.push(Line::from(Span::styled(
            "yvo is a terminal UI for orchestrating AI coding agents.",
            body_style,
        )));
        lines.push(Line::from(Span::styled(
            "Each project maps to a git worktree, and you can spawn",
            body_style,
        )));
        lines.push(Line::from(Span::styled(
            "unlimited agents — and unlimited companion terminals for",
            body_style,
        )));
        lines.push(Line::from(Span::styled(
            "each agent — all running side by side.",
            body_style,
        )));
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Any CLI tool can be a provider: Claude, Codex,",
            body_style,
        )));
        lines.push(Line::from(Span::styled(
            "OpenCode, or anything else you configure.",
            body_style,
        )));
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Every keybinding shown below is fully rebindable.",
            body_style,
        )));
        lines.push(Line::from(vec![
            Span::styled(
                "Your config file is self-documented — open it and explore: ",
                body_style,
            ),
            Span::styled(
                self.paths.config_path.display().to_string(),
                Style::default()
                    .fg(self.theme.hint_key_fg)
                    .add_modifier(Modifier::BOLD),
            ),
        ]));

        // ── Keybindings ─────────────────────────────────────────
        push_banner(&mut lines, "Keybindings", content_width);

        let help_bindings = self.bindings.help_sections();
        for (i, (section, bindings)) in help_bindings.iter().enumerate() {
            if i > 0 {
                lines.push(Line::from(""));
            }
            lines.push(Line::from(Span::styled(
                section.to_string(),
                Style::default()
                    .fg(self.theme.help_section_header_fg)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            )));
            for (key, desc) in bindings {
                let padding = 14usize.saturating_sub(key.len() + 2);
                let mut spans = vec![Span::raw("  ")];
                spans.extend(self.theme.key_badge_default(key));
                spans.push(Span::raw(" ".repeat(padding)));
                spans.push(Span::styled(
                    desc.to_string(),
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                lines.push(Line::from(spans));
            }
        }

        // ── Reference ───────────────────────────────────────────
        push_banner(&mut lines, "Reference", content_width);

        // Key notation legend
        lines.push(Line::from(Span::styled(
            "Key notation",
            Style::default()
                .fg(self.theme.help_section_header_fg)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        )));
        {
            let key = "Ctrl-x";
            let desc = "Hold Ctrl and press X (e.g. Ctrl-p)";
            let padding = 14usize.saturating_sub(key.len() + 2);
            let mut spans = vec![Span::raw("  ")];
            spans.extend(self.theme.key_badge_default(key));
            spans.push(Span::raw(" ".repeat(padding)));
            spans.push(Span::styled(
                desc,
                Style::default().fg(self.theme.hint_desc_fg),
            ));
            lines.push(Line::from(spans));
        }
        // Session state legend
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Session states",
            Style::default()
                .fg(self.theme.help_section_header_fg)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        )));
        let session_states: &[(&str, Color, &str)] = &[
            ("●", self.theme.session_active, "Active — agent is running"),
            (
                "◐",
                self.theme.session_detached,
                "Detached — agent process disconnected",
            ),
            (
                "○",
                self.theme.session_exited,
                "Exited — agent has finished",
            ),
        ];
        for (dot, color, desc) in session_states {
            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(*dot, Style::default().fg(*color)),
                Span::raw("  "),
                Span::styled(
                    desc.to_string(),
                    Style::default().fg(self.theme.hint_desc_fg),
                ),
            ]));
        }

        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Companion terminal states",
            Style::default()
                .fg(self.theme.help_section_header_fg)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        )));
        for status in [
            CompanionTerminalStatus::NotLaunched,
            CompanionTerminalStatus::Running,
            CompanionTerminalStatus::Exited,
        ] {
            let (icon, label) = companion_terminal_status_meta(status);
            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(
                    icon,
                    Style::default().fg(companion_terminal_status_color(&self.theme, status)),
                ),
                Span::raw("  "),
                Span::styled(
                    match status {
                        CompanionTerminalStatus::NotLaunched => {
                            format!("{label} — shell has not been started")
                        }
                        CompanionTerminalStatus::Running => {
                            format!("{label} — companion shell is alive")
                        }
                        CompanionTerminalStatus::Exited => {
                            format!("{label} — shell finished and awaits relaunch")
                        }
                    },
                    Style::default().fg(self.theme.hint_desc_fg),
                ),
            ]));
        }

        // GitHub integration status.
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "GitHub integration",
            Style::default()
                .fg(self.theme.help_section_header_fg)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        )));
        {
            use crate::model::GhStatus;
            let (icon, desc) = if !self.github_integration_enabled {
                (
                    "○",
                    "Disabled — enable via command palette (toggle-github-integration)".to_string(),
                )
            } else {
                match self.gh_status {
                    GhStatus::Unknown => ("◐", "Checking gh CLI availability…".to_string()),
                    GhStatus::NotInstalled => (
                        "⚠",
                        "gh CLI not found — install from https://cli.github.com".to_string(),
                    ),
                    GhStatus::NotAuthenticated => (
                        "⚠",
                        "gh CLI not authenticated — run: gh auth login".to_string(),
                    ),
                    GhStatus::Available => {
                        let count = self.pr_statuses.len();
                        let noun = if count == 1 { "session" } else { "sessions" };
                        ("✓", format!("Active — tracking PRs for {count} {noun}"))
                    }
                }
            };
            let icon_color = match self.gh_status {
                GhStatus::Available if self.github_integration_enabled => self.theme.session_active,
                _ if !self.github_integration_enabled => self.theme.session_exited,
                _ => self.theme.warning_fg,
            };
            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(icon, Style::default().fg(icon_color)),
                Span::raw("  "),
                Span::styled(desc, Style::default().fg(self.theme.hint_desc_fg)),
            ]));
        }

        // Track content size for scroll clamping in input handler.
        let total_lines = lines.len() as u16;
        self.last_help_lines = total_lines;
        self.last_help_height = content_area.height;

        // Clamp scroll offset.
        let max_scroll = total_lines.saturating_sub(content_area.height);
        let scroll = self.help_scroll.unwrap_or(0).min(max_scroll);

        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0))
            .render(content_area, frame.buffer_mut());

        // Hint bar with top border (same pattern as diff view).
        if hint_area.height > 0 {
            let desc_style = Style::default().fg(self.theme.hint_dim_desc_fg);
            let scroll_down = self.bindings.labels_for(Action::ScrollPageDown);
            let scroll_up = self.bindings.labels_for(Action::ScrollPageUp);
            let move_down = self.bindings.label_for(Action::MoveDown);
            let move_up = self.bindings.label_for(Action::MoveUp);
            let close = self.bindings.label_for(Action::CloseOverlay);
            let mut spans: Vec<Span> = Vec::new();

            spans.extend(self.theme.dim_key_badge_default(&move_down));
            spans.push(Span::styled(" ", desc_style));
            spans.extend(self.theme.dim_key_badge_default(&move_up));
            spans.push(Span::styled(" or ", desc_style));
            spans.extend(self.theme.dim_key_badge_default("Space"));
            spans.push(Span::styled(" scroll, ", desc_style));
            spans.extend(self.theme.dim_key_badge_default(&scroll_down));
            spans.push(Span::styled(" ", desc_style));
            spans.extend(self.theme.dim_key_badge_default(&scroll_up));
            spans.push(Span::styled(" page. ", desc_style));
            spans.extend(self.theme.dim_key_badge_default(&close));
            spans.push(Span::styled(" close.", desc_style));

            Paragraph::new(Line::from(spans))
                .block(
                    Block::default()
                        .borders(Borders::TOP)
                        .border_style(Style::default().fg(self.theme.border_normal)),
                )
                .render(hint_area, frame.buffer_mut());
        }
    }

    fn render_prompt(&mut self, frame: &mut Frame) {
        match &self.prompt {
            PromptState::Command { input, selected } => {
                self.render_dim_overlay(frame);
                let popup = centered_rect(72, 40, frame.area());
                self.clear_overlay_area(frame, popup);
                let commands = self.filtered_palette_commands(&input.text);
                let items = if commands.is_empty() {
                    vec![ListItem::new("No matching commands.")]
                } else {
                    let name_col = commands
                        .iter()
                        .map(|b| display_width(b.palette_name.unwrap()))
                        .max()
                        .unwrap_or(0);
                    let inner_w = popup.width as usize - 3;
                    let gap = 2usize;
                    commands
                        .iter()
                        .map(|binding| {
                            let name = binding.palette_name.unwrap();
                            let name_padded = format!(
                                "{name}{}",
                                " ".repeat(name_col.saturating_sub(display_width(name)))
                            );
                            let mut spans = vec![Span::styled(
                                name_padded,
                                Style::default()
                                    .fg(self.theme.help_section_header_fg)
                                    .add_modifier(Modifier::BOLD),
                            )];
                            let desc_avail = inner_w.saturating_sub(name_col + gap);
                            let desc = binding.palette_description.unwrap_or("");
                            let desc_display = if display_width(desc) > desc_avail {
                                format!("  {}", truncate_to_width(desc, desc_avail))
                            } else {
                                format!(
                                    "  {desc}{}",
                                    " ".repeat(desc_avail.saturating_sub(display_width(desc)))
                                )
                            };
                            spans.push(Span::styled(
                                desc_display,
                                Style::default().fg(self.theme.hint_desc_fg),
                            ));
                            ListItem::new(Line::from(spans))
                        })
                        .collect::<Vec<_>>()
                };
                let mut state = ListState::default()
                    .with_selected(Some((*selected).min(commands.len().saturating_sub(1))));
                let [input_area, list_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Length(3), Constraint::Min(3)])
                    .areas(popup);
                let title = "Command Palette";
                let confirm_key = self.bindings.label_for(Action::Confirm);
                let close_key = self.bindings.label_for(Action::CloseOverlay);
                let mut bottom_spans = vec![Span::raw(" ")];
                bottom_spans.extend(self.theme.key_badge_default(&confirm_key));
                bottom_spans.push(Span::styled(
                    " run  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                // Tab autocomplete is text-input behavior, not a rebindable action.
                bottom_spans.extend(self.theme.key_badge_default("Tab"));
                bottom_spans.push(Span::styled(
                    " complete  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&close_key));
                bottom_spans.push(Span::styled(
                    " cancel",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                let prompt_prefix = "> ";
                let input_block = self
                    .themed_overlay_block(title)
                    .title_bottom(Line::from(bottom_spans));
                let input_inner = input_block.inner(input_area);
                Paragraph::new(render_single_line_cursor_input(
                    prompt_prefix,
                    &input.text,
                    input.cursor,
                    self.theme.input_cursor_fg,
                    self.theme.input_cursor_bg,
                ))
                .block(input_block)
                .render(input_area, frame.buffer_mut());
                let list_block = Block::default()
                    .borders(Borders::LEFT | Borders::RIGHT | Borders::BOTTOM)
                    .border_type(ratatui::widgets::BorderType::Rounded)
                    .border_style(Style::default().fg(self.theme.overlay_border))
                    .style(Style::default().bg(self.theme.overlay_bg));
                let list_inner = list_block.inner(list_area);
                StatefulWidget::render(
                    List::new(items)
                        .block(list_block)
                        .highlight_style(self.theme.selection_style()),
                    list_area,
                    frame.buffer_mut(),
                    &mut state,
                );
                self.overlay_layout.active = OverlayMouseLayout::Command {
                    input: input_inner,
                    list: list_inner,
                    items: commands.len(),
                    offset: state.offset(),
                };
            }
            PromptState::DiffCommentInput {
                file_path,
                start_line,
                end_line,
                input,
                ..
            } => {
                self.render_dim_overlay(frame);
                let popup = centered_rect(70, 22, frame.area());
                self.clear_overlay_area(frame, popup);
                let block = self.themed_overlay_block("Agent Comment");
                let inner = block.inner(popup);
                block.render(popup, frame.buffer_mut());

                let [label_area, input_area, hint_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(2),
                        Constraint::Length(3),
                        Constraint::Length(1),
                    ])
                    .areas(inner);
                let label = format!("{}:{}-{}", file_path, start_line + 1, end_line + 1);
                Paragraph::new(label)
                    .style(Style::default().fg(self.theme.hint_desc_fg))
                    .render(label_area, frame.buffer_mut());

                let input_block = Block::default()
                    .borders(Borders::ALL)
                    .border_set(border::ROUNDED)
                    .border_style(Style::default().fg(self.theme.border_normal));
                let input_inner = input_block.inner(input_area);
                input_block.render(input_area, frame.buffer_mut());
                let text = if input.text.is_empty() {
                    input.placeholder().unwrap_or("")
                } else {
                    input.text.as_str()
                };
                let style = if input.text.is_empty() {
                    Style::default().fg(self.theme.hint_desc_fg)
                } else {
                    Style::default().fg(self.theme.text_fg)
                };
                Paragraph::new(text)
                    .style(style)
                    .render(input_inner, frame.buffer_mut());
                let cursor_x = input_inner.x + input.cursor_display_position().1 as u16;
                if cursor_x < input_inner.x + input_inner.width {
                    frame.set_cursor_position((cursor_x, input_inner.y));
                }

                let confirm_key = self.bindings.label_for(Action::Confirm);
                let close_key = self.bindings.label_for(Action::CloseOverlay);
                let desc_style = Style::default().fg(self.theme.hint_dim_desc_fg);
                let mut spans = Vec::new();
                spans.extend(self.theme.dim_key_badge_default(&confirm_key));
                spans.push(Span::styled(" Save  ", desc_style));
                spans.extend(self.theme.dim_key_badge_default(&close_key));
                spans.push(Span::styled(" Cancel", desc_style));
                Paragraph::new(Line::from(spans)).render(hint_area, frame.buffer_mut());
            }
            PromptState::BrowseProjects {
                current_dir,
                entries,
                loading,
                selected,
                filter,
                searching,
                editing_path,
                path_input,
                tab_completions,
                tab_index,
            } => {
                self.render_dim_overlay(frame);
                let area = centered_rect(72, 70, frame.area());
                self.clear_overlay_area(frame, area);
                let visible: Vec<_> = if filter.is_empty() {
                    entries.iter().collect()
                } else {
                    let needle = filter.text.to_lowercase();
                    entries
                        .iter()
                        .filter(|e| e.label.to_lowercase().contains(&needle))
                        .collect()
                };
                let completion_items = tab_completions
                    .iter()
                    .map(|completion| {
                        ListItem::new(Line::from(vec![Span::styled(
                            path_completion_display_label(completion),
                            Style::default().fg(self.theme.text_fg),
                        )]))
                    })
                    .collect::<Vec<_>>();
                let items = if *editing_path {
                    if completion_items.is_empty() {
                        vec![ListItem::new("No matching directories.")]
                    } else {
                        completion_items
                    }
                } else if *loading {
                    let idx = self.spinner_frame_index();
                    let spinner = crate::theme::SPINNER_FRAMES[idx];
                    vec![ListItem::new(Line::from(vec![
                        Span::styled(
                            format!("{spinner} "),
                            Style::default().fg(self.theme.hint_desc_fg),
                        ),
                        Span::styled("Loading…", Style::default().fg(self.theme.text_fg)),
                    ]))]
                } else if visible.is_empty() {
                    vec![ListItem::new(if filter.is_empty() {
                        "No child directories here."
                    } else {
                        "No matching entries."
                    })]
                } else {
                    let last = visible.len() - 1;
                    visible
                        .iter()
                        .enumerate()
                        .map(|(i, entry)| {
                            let prefix = if entry.label == "../" {
                                ""
                            } else if i == last {
                                "└── "
                            } else {
                                "├── "
                            };
                            ListItem::new(Line::from(vec![
                                Span::styled(
                                    prefix.to_string(),
                                    Style::default().fg(self.theme.hint_desc_fg),
                                ),
                                Span::styled(
                                    entry.label.clone(),
                                    Style::default().fg(self.theme.text_fg),
                                ),
                            ]))
                        })
                        .collect::<Vec<_>>()
                };
                let item_count = if *editing_path {
                    tab_completions.len()
                } else {
                    visible.len()
                };
                let selected_index = if *editing_path { *tab_index } else { *selected };
                let mut state = ListState::default()
                    .with_selected(Some(selected_index.min(item_count.saturating_sub(1))));
                let has_filter = !filter.is_empty();
                let show_top_input = *searching || has_filter || *editing_path;
                let (top_areas, list_render_area) = if show_top_input {
                    let [filter_area, list_area] = Layout::default()
                        .direction(Direction::Vertical)
                        .constraints([Constraint::Length(3), Constraint::Min(3)])
                        .areas(area);
                    (Some(filter_area), list_area)
                } else {
                    (None, area)
                };
                if let Some(filter_area) = top_areas {
                    let title = format!("Add Project: {}", current_dir.display());
                    let (prefix, text, cursor) = if *editing_path {
                        ("go: ", path_input.text.as_str(), path_input.cursor)
                    } else {
                        ("/ ", filter.text.as_str(), filter.cursor)
                    };
                    let input_block = self.themed_overlay_block(&title);
                    let input_inner = input_block.inner(filter_area);
                    Paragraph::new(render_single_line_cursor_input(
                        prefix,
                        text,
                        cursor,
                        self.theme.input_cursor_fg,
                        self.theme.input_cursor_bg,
                    ))
                    .block(input_block)
                    .render(filter_area, frame.buffer_mut());
                    let confirm_key = self.bindings.label_for(Action::Confirm);
                    let close_key = self.bindings.label_for(Action::CloseOverlay);
                    let search_key = self.bindings.label_for(Action::SearchToggle);
                    let open_key = self.bindings.label_for(Action::OpenEntry);
                    let goto_key = self.bindings.label_for(Action::GoToPath);
                    let exit_path_key = self.bindings.label_for(Action::ExitPathEditorOnProjectAdd);
                    let mut bottom_spans = vec![Span::raw(" ")];
                    if *editing_path {
                        // Path editor: Tab/Enter are text-input controls, not rebindable.
                        bottom_spans.extend(self.theme.key_badge_default("Tab"));
                        bottom_spans.push(Span::styled(
                            " complete  ",
                            Style::default().fg(self.theme.hint_desc_fg),
                        ));
                        bottom_spans.extend(self.theme.key_badge_default("Enter"));
                        bottom_spans.push(Span::styled(
                            " add  ",
                            Style::default().fg(self.theme.hint_desc_fg),
                        ));
                        bottom_spans.extend(self.theme.key_badge_default(&exit_path_key));
                        bottom_spans.push(Span::styled(
                            " browse",
                            Style::default().fg(self.theme.hint_desc_fg),
                        ));
                    } else if *searching {
                        bottom_spans.extend(self.theme.key_badge_default(&confirm_key));
                        bottom_spans.push(Span::styled(
                            " done  ",
                            Style::default().fg(self.theme.hint_desc_fg),
                        ));
                        bottom_spans.extend(self.theme.key_badge_default(&close_key));
                        bottom_spans.push(Span::styled(
                            " clear",
                            Style::default().fg(self.theme.hint_desc_fg),
                        ));
                    } else {
                        bottom_spans.extend(self.theme.key_badge_default(&search_key));
                        bottom_spans.push(Span::styled(
                            " search  ",
                            Style::default().fg(self.theme.hint_desc_fg),
                        ));
                        bottom_spans.extend(self.theme.key_badge_default(&open_key));
                        bottom_spans.push(Span::styled(
                            " open  ",
                            Style::default().fg(self.theme.hint_desc_fg),
                        ));
                        bottom_spans.extend(self.theme.key_badge_default(&goto_key));
                        bottom_spans.push(Span::styled(
                            " go to  ",
                            Style::default().fg(self.theme.hint_desc_fg),
                        ));
                        bottom_spans.extend(self.theme.key_badge_default(&close_key));
                        bottom_spans.push(Span::styled(
                            " cancel",
                            Style::default().fg(self.theme.hint_desc_fg),
                        ));
                    }
                    let list_block = Block::default()
                        .borders(Borders::LEFT | Borders::RIGHT | Borders::BOTTOM)
                        .border_style(Style::default().fg(self.theme.overlay_border))
                        .style(Style::default().bg(self.theme.overlay_bg))
                        .title_bottom(Line::from(bottom_spans));
                    let list_inner = list_block.inner(list_render_area);
                    StatefulWidget::render(
                        List::new(items)
                            .block(list_block)
                            .highlight_style(self.theme.selection_style()),
                        list_render_area,
                        frame.buffer_mut(),
                        &mut state,
                    );
                    self.overlay_layout.active = OverlayMouseLayout::BrowseProjects {
                        input: Some(input_inner),
                        list: list_inner,
                        items: item_count,
                        offset: state.offset(),
                    };
                } else {
                    let search_key = self.bindings.label_for(Action::SearchToggle);
                    let open_key = self.bindings.label_for(Action::OpenEntry);
                    let add_key = self.bindings.label_for(Action::AddCurrentDir);
                    let goto_key = self.bindings.label_for(Action::GoToPath);
                    let close_key = self.bindings.label_for(Action::CloseOverlay);
                    let mut bottom_spans = vec![Span::raw(" ")];
                    bottom_spans.extend(self.theme.key_badge_default(&search_key));
                    bottom_spans.push(Span::styled(
                        " search  ",
                        Style::default().fg(self.theme.hint_desc_fg),
                    ));
                    bottom_spans.extend(self.theme.key_badge_default(&open_key));
                    bottom_spans.push(Span::styled(
                        " open  ",
                        Style::default().fg(self.theme.hint_desc_fg),
                    ));
                    bottom_spans.extend(self.theme.key_badge_default(&add_key));
                    bottom_spans.push(Span::styled(
                        " add current  ",
                        Style::default().fg(self.theme.hint_desc_fg),
                    ));
                    bottom_spans.extend(self.theme.key_badge_default(&goto_key));
                    bottom_spans.push(Span::styled(
                        " go to  ",
                        Style::default().fg(self.theme.hint_desc_fg),
                    ));
                    bottom_spans.extend(self.theme.key_badge_default(&close_key));
                    bottom_spans.push(Span::styled(
                        " cancel",
                        Style::default().fg(self.theme.hint_desc_fg),
                    ));
                    let title = format!("Add Project: {}", current_dir.display());
                    let list_block = self
                        .themed_overlay_block(&title)
                        .title_bottom(Line::from(bottom_spans));
                    let list_inner = list_block.inner(list_render_area);
                    StatefulWidget::render(
                        List::new(items)
                            .block(list_block)
                            .highlight_style(self.theme.selection_style()),
                        list_render_area,
                        frame.buffer_mut(),
                        &mut state,
                    );
                    self.overlay_layout.active = OverlayMouseLayout::BrowseProjects {
                        input: None,
                        list: list_inner,
                        items: item_count,
                        offset: state.offset(),
                    };
                }
            }
            PromptState::ChangeAgentProvider(prompt) => {
                self.render_dim_overlay(frame);
                let area = centered_rect(72, 42, frame.area());
                self.clear_overlay_area(frame, area);

                let move_down = self.bindings.label_for(Action::MoveDown);
                let move_up = self.bindings.label_for(Action::MoveUp);
                let toggle_key = self.bindings.label_for(Action::ToggleSelection);
                let confirm_key = self.bindings.label_for(Action::Confirm);
                let close_key = self.bindings.label_for(Action::CloseOverlay);

                let mut bottom_spans = vec![Span::raw(" ")];
                bottom_spans.extend(self.theme.key_badge_default(&move_down));
                bottom_spans.push(Span::styled(
                    " down  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&move_up));
                bottom_spans.push(Span::styled(
                    " up  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&toggle_key));
                bottom_spans.push(Span::styled(
                    " buttons  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&confirm_key));
                bottom_spans.push(Span::styled(
                    " choose  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&close_key));
                bottom_spans.push(Span::styled(
                    " cancel",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));

                let [details_area, list_area, buttons_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(4),
                        Constraint::Min(6),
                        Constraint::Length(3),
                    ])
                    .areas(area);

                let detail_lines = vec![
                    Line::from(vec![
                        Span::styled(" Agent: ", Style::default().fg(self.theme.hint_desc_fg)),
                        Span::styled(
                            prompt.session_label.as_str(),
                            Style::default()
                                .fg(self.theme.text_fg)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ]),
                    Line::from(vec![
                        Span::styled(" Path: ", Style::default().fg(self.theme.hint_desc_fg)),
                        Span::styled(
                            prompt.worktree_path.as_str(),
                            Style::default().fg(self.theme.text_fg),
                        ),
                    ]),
                ];
                Paragraph::new(detail_lines)
                    .block(
                        self.themed_overlay_block("Change Agent Provider")
                            .title_bottom(Line::from(bottom_spans)),
                    )
                    .render(details_area, frame.buffer_mut());

                let provider_col = prompt
                    .options
                    .iter()
                    .map(|option| option.provider.as_str().chars().count())
                    .max()
                    .unwrap_or(0)
                    .max(8);
                let items = prompt
                    .options
                    .iter()
                    .map(|option| {
                        let status = if option.is_current {
                            "current"
                        } else if option.resume_available {
                            "a previous session was found; it'll be continued"
                        } else if !option.supports_resume {
                            "this provider doesn't support resume; it'll start fresh every time"
                        } else {
                            "no prior session; will start fresh"
                        };
                        let name =
                            format!("{:width$}", option.provider.as_str(), width = provider_col);
                        ListItem::new(Line::from(vec![
                            Span::styled(
                                name,
                                Style::default()
                                    .fg(self.theme.help_section_header_fg)
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(
                                format!("  {status}"),
                                Style::default().fg(self.theme.hint_desc_fg),
                            ),
                        ]))
                    })
                    .collect::<Vec<_>>();
                let mut state = ListState::default().with_selected(Some(
                    prompt.selected.min(prompt.options.len().saturating_sub(1)),
                ));
                let list_block = Block::default()
                    .borders(Borders::LEFT | Borders::RIGHT | Borders::BOTTOM)
                    .border_style(Style::default().fg(self.theme.overlay_border))
                    .style(Style::default().bg(self.theme.overlay_bg));
                let list_inner = list_block.inner(list_area);
                let highlight_style = if matches!(prompt.focus, ChangeAgentProviderFocus::List) {
                    self.theme.selection_style()
                } else {
                    Style::default()
                        .fg(self.theme.help_section_header_fg)
                        .add_modifier(Modifier::BOLD)
                };
                StatefulWidget::render(
                    List::new(items)
                        .block(list_block)
                        .highlight_style(highlight_style),
                    list_area,
                    frame.buffer_mut(),
                    &mut state,
                );

                let btn_width = 18u16;
                let gap = 2u16;
                let total = btn_width * 2 + gap;
                let left_offset = buttons_area.width.saturating_sub(total) / 2;
                let cancel_area = Rect {
                    x: buttons_area.x + left_offset,
                    y: buttons_area.y,
                    width: btn_width,
                    height: 3,
                };
                let apply_area = Rect {
                    x: cancel_area.x + btn_width + gap,
                    y: buttons_area.y,
                    width: btn_width,
                    height: 3,
                };

                let apply_enabled = prompt
                    .options
                    .get(prompt.selected)
                    .map(|option| !option.is_current)
                    .unwrap_or(false);

                Button::new("Cancel")
                    .kind(ButtonKind::Confirm)
                    .state(button_state_for(
                        ButtonPressedTarget::ChangeAgentProviderCancel,
                        self.pressed_button,
                        matches!(prompt.focus, ChangeAgentProviderFocus::Cancel),
                        true,
                    ))
                    .render(frame, cancel_area, &self.theme);

                Button::new("Use Provider")
                    .kind(ButtonKind::Confirm)
                    .state(button_state_for(
                        ButtonPressedTarget::ChangeAgentProviderApply,
                        self.pressed_button,
                        matches!(prompt.focus, ChangeAgentProviderFocus::Apply),
                        apply_enabled,
                    ))
                    .render(frame, apply_area, &self.theme);

                self.overlay_layout.active = OverlayMouseLayout::ChangeAgentProvider {
                    list: list_inner,
                    items: prompt.options.len(),
                    offset: state.offset(),
                    cancel_button: cancel_area,
                    apply_button: apply_area,
                };
            }
            PromptState::ChangeDefaultProvider(prompt) => {
                self.render_dim_overlay(frame);
                let area = centered_rect(72, 42, frame.area());
                self.clear_overlay_area(frame, area);

                let move_down = self.bindings.label_for(Action::MoveDown);
                let move_up = self.bindings.label_for(Action::MoveUp);
                let toggle_key = self.bindings.label_for(Action::ToggleSelection);
                let confirm_key = self.bindings.label_for(Action::Confirm);
                let close_key = self.bindings.label_for(Action::CloseOverlay);

                let mut bottom_spans = vec![Span::raw(" ")];
                bottom_spans.extend(self.theme.key_badge_default(&move_down));
                bottom_spans.push(Span::styled(
                    " down  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&move_up));
                bottom_spans.push(Span::styled(
                    " up  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&toggle_key));
                bottom_spans.push(Span::styled(
                    " buttons  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&confirm_key));
                bottom_spans.push(Span::styled(
                    " choose  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&close_key));
                bottom_spans.push(Span::styled(
                    " cancel",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));

                let [details_area, list_area, buttons_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(4),
                        Constraint::Min(6),
                        Constraint::Length(3),
                    ])
                    .areas(area);

                let detail_lines = vec![
                    Line::from(vec![
                        Span::styled(
                            " Current global default: ",
                            Style::default().fg(self.theme.hint_desc_fg),
                        ),
                        Span::styled(
                            prompt.current.as_str().to_string(),
                            Style::default()
                                .fg(self.theme.text_fg)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ]),
                    Line::from(vec![Span::styled(
                        " Projects with an explicit project provider keep their override. Existing agents keep their current provider.",
                        Style::default().fg(self.theme.hint_desc_fg),
                    )]),
                ];
                Paragraph::new(detail_lines)
                    .block(
                        self.themed_overlay_block("Change Default Provider")
                            .title_bottom(Line::from(bottom_spans)),
                    )
                    .render(details_area, frame.buffer_mut());

                let provider_col = prompt
                    .options
                    .iter()
                    .map(|option| option.provider.as_str().chars().count())
                    .max()
                    .unwrap_or(0)
                    .max(8);
                let items = prompt
                    .options
                    .iter()
                    .map(|option| {
                        let status = if option.is_current {
                            "current global default"
                        } else {
                            "available"
                        };
                        let name =
                            format!("{:width$}", option.provider.as_str(), width = provider_col);
                        ListItem::new(Line::from(vec![
                            Span::styled(
                                name,
                                Style::default()
                                    .fg(self.theme.help_section_header_fg)
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(
                                format!("  {status}"),
                                Style::default().fg(self.theme.hint_desc_fg),
                            ),
                        ]))
                    })
                    .collect::<Vec<_>>();
                let mut state = ListState::default().with_selected(Some(
                    prompt.selected.min(prompt.options.len().saturating_sub(1)),
                ));
                let list_block = Block::default()
                    .borders(Borders::LEFT | Borders::RIGHT | Borders::BOTTOM)
                    .border_style(Style::default().fg(self.theme.overlay_border))
                    .style(Style::default().bg(self.theme.overlay_bg));
                let list_inner = list_block.inner(list_area);
                let highlight_style = if matches!(prompt.focus, ChangeDefaultProviderFocus::List) {
                    self.theme.selection_style()
                } else {
                    Style::default()
                        .fg(self.theme.help_section_header_fg)
                        .add_modifier(Modifier::BOLD)
                };
                StatefulWidget::render(
                    List::new(items)
                        .block(list_block)
                        .highlight_style(highlight_style),
                    list_area,
                    frame.buffer_mut(),
                    &mut state,
                );

                let btn_width = 18u16;
                let gap = 2u16;
                let total = btn_width * 2 + gap;
                let left_offset = buttons_area.width.saturating_sub(total) / 2;
                let cancel_area = Rect {
                    x: buttons_area.x + left_offset,
                    y: buttons_area.y,
                    width: btn_width,
                    height: 3,
                };
                let apply_area = Rect {
                    x: cancel_area.x + btn_width + gap,
                    y: buttons_area.y,
                    width: btn_width,
                    height: 3,
                };

                let apply_enabled = prompt
                    .options
                    .get(prompt.selected)
                    .map(|option| !option.is_current)
                    .unwrap_or(false);

                Button::new("Cancel")
                    .kind(ButtonKind::Confirm)
                    .state(button_state_for(
                        ButtonPressedTarget::ChangeDefaultProviderCancel,
                        self.pressed_button,
                        matches!(prompt.focus, ChangeDefaultProviderFocus::Cancel),
                        true,
                    ))
                    .render(frame, cancel_area, &self.theme);

                Button::new("Set Global")
                    .kind(ButtonKind::Confirm)
                    .state(button_state_for(
                        ButtonPressedTarget::ChangeDefaultProviderApply,
                        self.pressed_button,
                        matches!(prompt.focus, ChangeDefaultProviderFocus::Apply),
                        apply_enabled,
                    ))
                    .render(frame, apply_area, &self.theme);

                self.overlay_layout.active = OverlayMouseLayout::ChangeDefaultProvider {
                    list: list_inner,
                    items: prompt.options.len(),
                    offset: state.offset(),
                    cancel_button: cancel_area,
                    apply_button: apply_area,
                };
            }
            PromptState::ChangeProjectDefaultProvider(prompt) => {
                self.render_dim_overlay(frame);
                let area = centered_rect(64, 60, frame.area());
                self.clear_overlay_area(frame, area);

                let move_down = self.bindings.label_for(Action::MoveDown);
                let move_up = self.bindings.label_for(Action::MoveUp);
                let toggle = self.bindings.label_for(Action::ToggleSelection);
                let confirm = self.bindings.label_for(Action::Confirm);
                let close_key = self.bindings.label_for(Action::CloseOverlay);

                let mut bottom_spans = vec![Span::raw(" ")];
                bottom_spans.extend(self.theme.key_badge_default(&move_down));
                bottom_spans.push(Span::styled(
                    "/",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&move_up));
                bottom_spans.push(Span::styled(
                    " move  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&toggle));
                bottom_spans.push(Span::styled(
                    " buttons  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&confirm));
                bottom_spans.push(Span::styled(
                    " choose  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&close_key));
                bottom_spans.push(Span::styled(
                    " cancel",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));

                let [details_area, list_area, buttons_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(5),
                        Constraint::Min(6),
                        Constraint::Length(3),
                    ])
                    .areas(area);

                let project_mode = if prompt.inherits_global_default {
                    "inherits global default"
                } else {
                    "project override"
                };
                let detail_lines = vec![
                    Line::from(vec![
                        Span::styled(" Project: ", Style::default().fg(self.theme.hint_desc_fg)),
                        Span::styled(
                            prompt.project_name.clone(),
                            Style::default()
                                .fg(self.theme.text_fg)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ]),
                    Line::from(vec![
                        Span::styled(
                            " Current provider: ",
                            Style::default().fg(self.theme.hint_desc_fg),
                        ),
                        Span::styled(
                            format!("{} ({project_mode})", prompt.current.as_str()),
                            Style::default()
                                .fg(self.theme.text_fg)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ]),
                    Line::from(vec![
                        Span::styled(
                            " Global default: ",
                            Style::default().fg(self.theme.hint_desc_fg),
                        ),
                        Span::styled(
                            prompt.global_default.as_str().to_string(),
                            Style::default()
                                .fg(self.theme.text_fg)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ]),
                    Line::from(vec![Span::styled(
                        " Choose \"inherit global default\" to remove the project-specific override. Existing agents keep their current provider.",
                        Style::default().fg(self.theme.hint_desc_fg),
                    )]),
                ];
                Paragraph::new(detail_lines)
                    .block(
                        self.themed_overlay_block("Change Project Provider")
                            .title_bottom(Line::from(bottom_spans)),
                    )
                    .render(details_area, frame.buffer_mut());

                let provider_col = prompt
                    .options
                    .iter()
                    .map(|option| match &option.provider {
                        Some(provider) => provider.as_str().chars().count(),
                        None => "inherit global default".chars().count(),
                    })
                    .max()
                    .unwrap_or(0)
                    .max(8);
                let items = prompt
                    .options
                    .iter()
                    .map(|option| {
                        let name = match &option.provider {
                            Some(provider) => provider.as_str().to_string(),
                            None => "inherit global default".to_string(),
                        };
                        let status = match (&option.provider, option.is_current) {
                            (None, true) => "current setting",
                            (None, false) => "remove project override",
                            (Some(_), true) => "current project override",
                            (Some(provider), false)
                                if provider.as_str() == prompt.global_default.as_str() =>
                            {
                                "matches global default"
                            }
                            _ => "available",
                        };
                        let name = format!("{name:width$}", width = provider_col);
                        ListItem::new(Line::from(vec![
                            Span::styled(
                                name,
                                Style::default()
                                    .fg(self.theme.help_section_header_fg)
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(
                                format!("  {status}"),
                                Style::default().fg(self.theme.hint_desc_fg),
                            ),
                        ]))
                    })
                    .collect::<Vec<_>>();
                let mut state = ListState::default().with_selected(Some(
                    prompt.selected.min(prompt.options.len().saturating_sub(1)),
                ));
                let list_block = Block::default()
                    .borders(Borders::LEFT | Borders::RIGHT | Borders::BOTTOM)
                    .border_style(Style::default().fg(self.theme.overlay_border))
                    .style(Style::default().bg(self.theme.overlay_bg));
                let list_inner = list_block.inner(list_area);
                let highlight_style = if matches!(prompt.focus, ChangeDefaultProviderFocus::List) {
                    self.theme.selection_style()
                } else {
                    Style::default()
                        .fg(self.theme.help_section_header_fg)
                        .add_modifier(Modifier::BOLD)
                };
                StatefulWidget::render(
                    List::new(items)
                        .block(list_block)
                        .highlight_style(highlight_style),
                    list_area,
                    frame.buffer_mut(),
                    &mut state,
                );

                let btn_width = 18u16;
                let gap = 2u16;
                let total = btn_width * 2 + gap;
                let left_offset = buttons_area.width.saturating_sub(total) / 2;
                let cancel_area = Rect {
                    x: buttons_area.x + left_offset,
                    y: buttons_area.y,
                    width: btn_width,
                    height: 3,
                };
                let apply_area = Rect {
                    x: cancel_area.x + btn_width + gap,
                    y: buttons_area.y,
                    width: btn_width,
                    height: 3,
                };

                let apply_enabled = prompt
                    .options
                    .get(prompt.selected)
                    .map(|option| !option.is_current)
                    .unwrap_or(false);

                Button::new("Cancel")
                    .kind(ButtonKind::Confirm)
                    .state(button_state_for(
                        ButtonPressedTarget::ChangeProjectDefaultProviderCancel,
                        self.pressed_button,
                        matches!(prompt.focus, ChangeDefaultProviderFocus::Cancel),
                        true,
                    ))
                    .render(frame, cancel_area, &self.theme);

                Button::new("Set Project")
                    .kind(ButtonKind::Confirm)
                    .state(button_state_for(
                        ButtonPressedTarget::ChangeProjectDefaultProviderApply,
                        self.pressed_button,
                        matches!(prompt.focus, ChangeDefaultProviderFocus::Apply),
                        apply_enabled,
                    ))
                    .render(frame, apply_area, &self.theme);

                self.overlay_layout.active = OverlayMouseLayout::ChangeProjectDefaultProvider {
                    list: list_inner,
                    items: prompt.options.len(),
                    offset: state.offset(),
                    cancel_button: cancel_area,
                    apply_button: apply_area,
                };
            }
            PromptState::ChangeTheme(prompt) => {
                self.render_dim_overlay(frame);
                let area = centered_rect(60, 60, frame.area());
                self.clear_overlay_area(frame, area);

                let move_down = self.bindings.label_for(Action::MoveDown);
                let move_up = self.bindings.label_for(Action::MoveUp);
                let confirm_key = self.bindings.label_for(Action::Confirm);
                let close_key = self.bindings.label_for(Action::CloseOverlay);

                let mut bottom_spans = vec![Span::raw(" ")];
                bottom_spans.extend(self.theme.key_badge_default(&move_down));
                bottom_spans.push(Span::styled(
                    " down  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&move_up));
                bottom_spans.push(Span::styled(
                    " up  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&confirm_key));
                bottom_spans.push(Span::styled(
                    " apply  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&close_key));
                bottom_spans.push(Span::styled(
                    " cancel",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));

                let [details_area, list_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Length(4), Constraint::Min(6)])
                    .areas(area);

                let detail_lines = vec![
                    Line::from(vec![
                        Span::styled(
                            " Current theme: ",
                            Style::default().fg(self.theme.hint_desc_fg),
                        ),
                        Span::styled(
                            prompt.current.clone(),
                            Style::default()
                                .fg(self.theme.text_fg)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ]),
                    Line::from(vec![Span::styled(
                        " Selecting a theme applies it instantly and saves it to config.toml.",
                        Style::default().fg(self.theme.hint_desc_fg),
                    )]),
                ];
                Paragraph::new(detail_lines)
                    .block(
                        self.themed_overlay_block("Change Theme")
                            .title_bottom(Line::from(bottom_spans)),
                    )
                    .render(details_area, frame.buffer_mut());

                let id_col = prompt
                    .options
                    .iter()
                    .map(|option| option.id.chars().count())
                    .max()
                    .unwrap_or(0)
                    .max(8);
                let items = prompt
                    .options
                    .iter()
                    .map(|option| {
                        let source_label = match option.source {
                            crate::theme::ThemeSource::Bundled => "bundled",
                            crate::theme::ThemeSource::Opaline => "opaline",
                            crate::theme::ThemeSource::User => "user",
                        };
                        let is_current = option.id == prompt.current;
                        let suffix = if is_current {
                            format!("  {source_label} · current")
                        } else {
                            format!("  {source_label}")
                        };
                        let id_padded = format!("{:width$}", option.id, width = id_col);
                        ListItem::new(Line::from(vec![
                            Span::styled(
                                id_padded,
                                Style::default()
                                    .fg(self.theme.help_section_header_fg)
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(
                                format!("  {}", option.display_name),
                                Style::default().fg(self.theme.hint_desc_fg),
                            ),
                            Span::styled(suffix, Style::default().fg(self.theme.hint_dim_desc_fg)),
                        ]))
                    })
                    .collect::<Vec<_>>();
                let mut state = ListState::default().with_selected(Some(
                    prompt.selected.min(prompt.options.len().saturating_sub(1)),
                ));
                let list_block = Block::default()
                    .borders(Borders::LEFT | Borders::RIGHT | Borders::BOTTOM)
                    .border_style(Style::default().fg(self.theme.overlay_border))
                    .style(Style::default().bg(self.theme.overlay_bg));
                let list_inner = list_block.inner(list_area);
                StatefulWidget::render(
                    List::new(items)
                        .block(list_block)
                        .highlight_style(self.theme.selection_style()),
                    list_area,
                    frame.buffer_mut(),
                    &mut state,
                );

                self.overlay_layout.active = OverlayMouseLayout::ChangeTheme {
                    list: list_inner,
                    items: prompt.options.len(),
                    offset: state.offset(),
                };
            }
            PromptState::ConfigureStartupCommand {
                project_name,
                input,
                ..
            }
            | PromptState::ConfigureProjectEnv {
                project_name,
                input,
                ..
            }
            | PromptState::ConfigureGlobalEnv {
                project_name,
                input,
                ..
            } => {
                let is_env = matches!(
                    &self.prompt,
                    PromptState::ConfigureProjectEnv { .. }
                        | PromptState::ConfigureGlobalEnv { .. }
                );
                let is_global_env = matches!(&self.prompt, PromptState::ConfigureGlobalEnv { .. });
                self.render_dim_overlay(frame);
                let area = centered_rect_exact(76, if is_env { 18 } else { 16 }, frame.area());
                self.clear_overlay_area(frame, area);
                let outer = self.themed_overlay_block(if is_global_env {
                    "Configure Global Environment"
                } else if is_env {
                    "Configure Project Environment"
                } else {
                    "Configure Startup Command"
                });
                let inner = outer.inner(area);
                outer.render(area, frame.buffer_mut());
                let [label_area, input_area, hint_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(2),
                        Constraint::Min(3),
                        Constraint::Length(1),
                    ])
                    .areas(inner);
                Paragraph::new(vec![
                    Line::from(vec![
                        Span::styled(
                            if is_global_env {
                                " Scope: "
                            } else {
                                " Project: "
                            },
                            Style::default().fg(self.theme.input_label_fg),
                        ),
                        Span::styled(
                            project_name.clone(),
                            Style::default().fg(self.theme.input_label_fg),
                        ),
                    ]),
                    Line::from(Span::styled(
                        if is_env {
                            " Enter one variable per line as KEY=value:"
                        } else {
                            " Enter a command to run before the provider launches:"
                        },
                        Style::default().fg(self.theme.input_label_fg),
                    )),
                ])
                .render(label_area, frame.buffer_mut());

                let focused = self.input_target == InputTarget::StartupCommand;
                let input_block = Block::default()
                    .borders(Borders::ALL)
                    .border_set(border::ROUNDED)
                    .border_style(Style::default().fg(if focused {
                        self.theme.border_focused
                    } else {
                        self.theme.overlay_border
                    }));
                let text_area = input_block.inner(input_area);
                input_block.render(input_area, frame.buffer_mut());

                let mut render_input = input.clone();
                render_input
                    .set_display_width((text_area.width > 0).then_some(text_area.width as usize));
                render_input.set_visible_lines(text_area.height as usize);
                let visible = render_input.visible_lines();
                let is_empty = render_input.is_empty();
                if is_empty {
                    if let Some(placeholder) = render_input.placeholder() {
                        Paragraph::new(placeholder.to_string())
                            .style(Style::default().fg(self.theme.hint_desc_fg))
                            .render(text_area, frame.buffer_mut());
                    }
                } else {
                    for (index, line_text) in visible.iter().enumerate() {
                        if index >= text_area.height as usize {
                            break;
                        }
                        let line_area =
                            Rect::new(text_area.x, text_area.y + index as u16, text_area.width, 1);
                        Paragraph::new(line_text.as_str()).render(line_area, frame.buffer_mut());
                    }
                }
                if focused {
                    let (cursor_row, cursor_col) = render_input.cursor_display_position();
                    let cx = text_area.x + cursor_col as u16;
                    let cy = text_area.y + cursor_row as u16;
                    if cx < text_area.x + text_area.width && cy < text_area.y + text_area.height {
                        frame.set_cursor_position((cx, cy));
                    }
                }

                let confirm_key = self.bindings.label_for(Action::Confirm);
                let close_key = self.bindings.label_for(Action::CloseOverlay);
                let edit_key = self.bindings.label_for(Action::EngageCommitInput);
                let exit_key = self.bindings.labels_for(Action::ExitCommitInput);
                let clear_key = "Ctrl-d";
                let mut hints = vec![Span::raw(" ")];
                if focused {
                    hints.extend(self.theme.key_badge_default(&exit_key));
                    hints.push(Span::styled(
                        " exit edit  ",
                        Style::default().fg(self.theme.hint_desc_fg),
                    ));
                    hints.extend(self.theme.key_badge_default(clear_key));
                    hints.push(Span::styled(
                        " clear",
                        Style::default().fg(self.theme.hint_desc_fg),
                    ));
                } else {
                    hints.extend(self.theme.key_badge_default(&edit_key));
                    hints.push(Span::styled(
                        " edit  ",
                        Style::default().fg(self.theme.hint_desc_fg),
                    ));
                    hints.extend(self.theme.key_badge_default(&confirm_key));
                    hints.push(Span::styled(
                        " save  ",
                        Style::default().fg(self.theme.hint_desc_fg),
                    ));
                    hints.extend(self.theme.key_badge_default(clear_key));
                    hints.push(Span::styled(
                        " clear  ",
                        Style::default().fg(self.theme.hint_desc_fg),
                    ));
                    hints.extend(self.theme.key_badge_default(&close_key));
                    hints.push(Span::styled(
                        " cancel",
                        Style::default().fg(self.theme.hint_desc_fg),
                    ));
                }
                Paragraph::new(Line::from(hints)).render(hint_area, frame.buffer_mut());
                self.overlay_layout.active =
                    OverlayMouseLayout::ConfigureStartupCommand { input: text_area };
            }
            PromptState::StartupCommandLogs(prompt) => {
                self.render_dim_overlay(frame);
                let area = centered_rect(92, 82, frame.area());
                self.clear_overlay_area(frame, area);
                let close_key = self.bindings.label_for(Action::CloseOverlay);
                let mut bottom_spans = vec![Span::raw(" ")];
                let move_keys = self.bindings.labels_for(Action::MoveDown);
                let search_key = self.bindings.label_for(Action::SearchToggle);
                let open_file_key = self.bindings.label_for(Action::OpenStartupCommandLogFile);
                let open_folder_key = self.bindings.label_for(Action::OpenStartupCommandLogFolder);
                bottom_spans.extend(self.theme.key_badge_default(&move_keys));
                bottom_spans.push(Span::styled(
                    " logs  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&search_key));
                bottom_spans.push(Span::styled(
                    " search  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default("PgUp/PgDn"));
                bottom_spans.push(Span::styled(
                    " scroll  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&open_file_key));
                bottom_spans.push(Span::styled(
                    " Open file  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&open_folder_key));
                bottom_spans.push(Span::styled(
                    " Open folder  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&close_key));
                bottom_spans.push(Span::styled(
                    " close",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));

                let title = format!("Startup Command Logs - {}", prompt.scope_label);
                let block = self
                    .themed_overlay_block(&title)
                    .title_bottom(Line::from(bottom_spans))
                    .border_style(Style::default().fg(self.theme.overlay_border));
                let inner = block.inner(area);
                block.render(area, frame.buffer_mut());
                let [content_area, button_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Min(6), Constraint::Length(3)])
                    .areas(inner);
                let [left_area, _, body_area] = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([
                        Constraint::Length(34),
                        Constraint::Length(1),
                        Constraint::Min(20),
                    ])
                    .areas(content_area);
                let (filter_area, list_area) = if prompt.searching || !prompt.filter.is_empty() {
                    let [filter_area, list_area] = Layout::default()
                        .direction(Direction::Vertical)
                        .constraints([Constraint::Length(3), Constraint::Min(1)])
                        .areas(left_area);
                    (Some(filter_area), list_area)
                } else {
                    (None, left_area)
                };
                let visible_indices = Self::startup_command_log_filtered_indices(prompt);
                let items = if prompt.entries.is_empty() {
                    vec![ListItem::new("No logs")]
                } else if visible_indices.is_empty() {
                    vec![ListItem::new("No matching logs")]
                } else {
                    visible_indices
                        .iter()
                        .filter_map(|index| prompt.entries.get(*index))
                        .map(|entry| {
                            let modified = entry
                                .modified_at
                                .map(|ts| ts.format("%Y-%m-%d %H:%M:%S").to_string())
                                .unwrap_or_else(|| "unknown time".to_string());
                            ListItem::new(vec![
                                Line::from(Span::styled(
                                    entry.display_name.clone(),
                                    Style::default()
                                        .fg(self.theme.help_section_header_fg)
                                        .add_modifier(Modifier::BOLD),
                                )),
                                Line::from(Span::styled(
                                    modified,
                                    Style::default().fg(self.theme.hint_desc_fg),
                                )),
                            ])
                        })
                        .collect::<Vec<_>>()
                };
                let selected_visual =
                    Self::startup_command_log_selected_visual_index(prompt, &visible_indices);
                let mut state = ListState::default().with_selected(selected_visual);
                if let Some(filter_area) = filter_area {
                    let filter_block = Block::default()
                        .title(" Filter ")
                        .borders(Borders::ALL)
                        .border_set(border::ROUNDED)
                        .border_style(Style::default().fg(if prompt.searching {
                            self.theme.border_focused
                        } else {
                            self.theme.overlay_border
                        }))
                        .style(Style::default().bg(self.theme.overlay_bg));
                    let filter_inner = filter_block.inner(filter_area);
                    filter_block.render(filter_area, frame.buffer_mut());
                    let text = if prompt.filter.is_empty() && prompt.searching {
                        "type to filter logs"
                    } else {
                        prompt.filter.text.as_str()
                    };
                    Paragraph::new(text)
                        .style(Style::default().fg(if prompt.filter.is_empty() {
                            self.theme.hint_desc_fg
                        } else {
                            self.theme.text_fg
                        }))
                        .render(filter_inner, frame.buffer_mut());
                    if prompt.searching {
                        let cursor_x = filter_inner
                            .x
                            .saturating_add(prompt.filter.cursor as u16)
                            .min(filter_inner.x + filter_inner.width.saturating_sub(1));
                        frame.set_cursor_position((cursor_x, filter_inner.y));
                    }
                }
                let list_block = Block::default()
                    .title(" Runs ")
                    .borders(Borders::ALL)
                    .border_set(border::ROUNDED)
                    .border_style(Style::default().fg(self.theme.overlay_border))
                    .style(Style::default().bg(self.theme.overlay_bg));
                let list_inner = list_block.inner(list_area);
                StatefulWidget::render(
                    List::new(items)
                        .block(list_block)
                        .highlight_style(self.theme.selection_style()),
                    list_area,
                    frame.buffer_mut(),
                    &mut state,
                );
                let body_block = Block::default()
                    .title(" Output ")
                    .borders(Borders::ALL)
                    .border_set(border::ROUNDED)
                    .border_style(Style::default().fg(self.theme.overlay_border))
                    .style(Style::default().bg(self.theme.overlay_bg));
                let body_inner = body_block.inner(body_area);
                body_block.render(body_area, frame.buffer_mut());
                let content_lines = crate::app::input::startup_command_log_visual_lines(
                    &prompt.content,
                    body_inner.width,
                );
                let max_scroll = u16::try_from(content_lines.len())
                    .unwrap_or(u16::MAX)
                    .saturating_sub(body_inner.height);
                let scroll_offset = prompt.scroll_offset.min(max_scroll);
                for (display_row, line) in content_lines
                    .iter()
                    .skip(scroll_offset as usize)
                    .take(body_inner.height as usize)
                    .enumerate()
                {
                    let y = body_inner.y + display_row as u16;
                    let mut display_col = 0usize;
                    for ch in line.chars() {
                        let ch_width = ch.width().unwrap_or(0);
                        if display_col + ch_width > body_inner.width as usize {
                            break;
                        }
                        let x = body_inner.x + display_col as u16;
                        let selected =
                            self.startup_log_selection
                                .as_ref()
                                .is_some_and(|selection| {
                                    selection.anchor != selection.end
                                        && selection.contains(
                                            scroll_offset + display_row as u16,
                                            display_col as u16,
                                        )
                                });
                        let style = if selected {
                            self.theme.selection_style()
                        } else {
                            Style::default().fg(self.theme.text_fg)
                        };
                        frame.buffer_mut().set_string(x, y, ch.to_string(), style);
                        display_col += ch_width;
                    }
                }

                let close_width = 16;
                let close_area = Rect {
                    x: button_area.x + button_area.width.saturating_sub(close_width) / 2,
                    y: button_area.y,
                    width: close_width.min(button_area.width),
                    height: 3,
                };
                Button::new("Close")
                    .kind(ButtonKind::Confirm)
                    .state(button_state_for(
                        ButtonPressedTarget::StartupCommandLogsClose,
                        self.pressed_button,
                        false,
                        true,
                    ))
                    .render(frame, close_area, &self.theme);
                self.overlay_layout.active = OverlayMouseLayout::StartupCommandLogs {
                    area,
                    list: list_inner,
                    body: body_inner,
                    items: visible_indices.len(),
                    offset: state.offset(),
                    close_button: close_area,
                };
            }
            PromptState::PickEditor {
                session_label,
                worktree_path,
                editors,
                selected,
            } => {
                self.render_dim_overlay(frame);
                let area = centered_rect(64, 34, frame.area());
                self.clear_overlay_area(frame, area);

                let confirm_key = self.bindings.label_for(Action::Confirm);
                let close_key = self.bindings.label_for(Action::CloseOverlay);
                let move_down = self.bindings.label_for(Action::MoveDown);
                let move_up = self.bindings.label_for(Action::MoveUp);
                let mut bottom_spans = vec![Span::raw(" ")];
                bottom_spans.extend(self.theme.key_badge_default(&move_down));
                bottom_spans.push(Span::styled(
                    " down  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&move_up));
                bottom_spans.push(Span::styled(
                    " up  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&confirm_key));
                bottom_spans.push(Span::styled(
                    " open  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&close_key));
                bottom_spans.push(Span::styled(
                    " cancel",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));

                let [details_area, list_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Length(4), Constraint::Min(4)])
                    .areas(area);

                let detail_lines = vec![
                    Line::from(vec![
                        Span::styled(" Agent: ", Style::default().fg(self.theme.hint_desc_fg)),
                        Span::styled(
                            session_label.as_str(),
                            Style::default()
                                .fg(self.theme.text_fg)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ]),
                    Line::from(vec![
                        Span::styled(" Path: ", Style::default().fg(self.theme.hint_desc_fg)),
                        Span::styled(
                            worktree_path.as_str(),
                            Style::default().fg(self.theme.text_fg),
                        ),
                    ]),
                ];
                Paragraph::new(detail_lines)
                    .block(
                        self.themed_overlay_block("Open Worktree In")
                            .title_bottom(Line::from(bottom_spans)),
                    )
                    .render(details_area, frame.buffer_mut());

                let configured_default = self.config.editor.default.trim();
                let items = editors
                    .iter()
                    .map(|editor| {
                        let mut spans = vec![Span::styled(
                            format!("{:<14}", editor.label),
                            Style::default()
                                .fg(self.theme.help_section_header_fg)
                                .add_modifier(Modifier::BOLD),
                        )];
                        spans.push(Span::styled(
                            format!(" {}", editor.command),
                            Style::default().fg(self.theme.hint_desc_fg),
                        ));
                        if crate::editor::matches_configured_editor(editor, configured_default) {
                            spans.push(Span::styled(
                                "  default",
                                Style::default().fg(self.theme.branch_fg),
                            ));
                        }
                        ListItem::new(Line::from(spans))
                    })
                    .collect::<Vec<_>>();
                let mut state = ListState::default()
                    .with_selected(Some((*selected).min(editors.len().saturating_sub(1))));
                let list_block = Block::default()
                    .borders(Borders::LEFT | Borders::RIGHT | Borders::BOTTOM)
                    .border_style(Style::default().fg(self.theme.overlay_border))
                    .style(Style::default().bg(self.theme.overlay_bg));
                let list_inner = list_block.inner(list_area);
                StatefulWidget::render(
                    List::new(items)
                        .block(list_block)
                        .highlight_style(self.theme.selection_style()),
                    list_area,
                    frame.buffer_mut(),
                    &mut state,
                );
                self.overlay_layout.active = OverlayMouseLayout::PickEditor {
                    list: list_inner,
                    items: editors.len(),
                    offset: state.offset(),
                };
            }
            PromptState::PickProjectWorktree(prompt) => {
                self.render_dim_overlay(frame);
                let area = centered_rect(78, 58, frame.area());
                self.clear_overlay_area(frame, area);

                let confirm_key = self.bindings.label_for(Action::Confirm);
                let close_key = self.bindings.label_for(Action::CloseOverlay);
                let move_down = self.bindings.label_for(Action::MoveDown);
                let move_up = self.bindings.label_for(Action::MoveUp);
                let mut bottom_spans = vec![Span::raw(" ")];
                bottom_spans.extend(self.theme.key_badge_default(&move_down));
                bottom_spans.push(Span::styled(
                    " down  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&move_up));
                bottom_spans.push(Span::styled(
                    " up  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&confirm_key));
                bottom_spans.push(Span::styled(
                    " use  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&close_key));
                bottom_spans.push(Span::styled(
                    " cancel",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));

                let [details_area, search_area, list_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(5),
                        Constraint::Length(3),
                        Constraint::Min(6),
                    ])
                    .areas(area);

                let detail_lines = vec![
                    Line::from(vec![
                        Span::styled(" Project: ", Style::default().fg(self.theme.hint_desc_fg)),
                        Span::styled(
                            prompt.project.name.as_str(),
                            Style::default()
                                .fg(self.theme.text_fg)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ]),
                    Line::from(vec![
                        Span::styled(" Repo: ", Style::default().fg(self.theme.hint_desc_fg)),
                        Span::styled(
                            prompt.project.path.as_str(),
                            Style::default().fg(self.theme.text_fg),
                        ),
                    ]),
                    Line::from(vec![
                        Span::styled(" Branch: ", Style::default().fg(self.theme.hint_desc_fg)),
                        Span::styled(
                            prompt.project.current_branch.as_str(),
                            Style::default().fg(self.theme.branch_fg),
                        ),
                    ]),
                ];
                Paragraph::new(detail_lines)
                    .block(
                        self.themed_overlay_block("New Agent From Worktree")
                            .title_bottom(Line::from(bottom_spans)),
                    )
                    .render(details_area, frame.buffer_mut());

                let search_block = Block::default()
                    .borders(Borders::LEFT | Borders::RIGHT)
                    .border_style(Style::default().fg(self.theme.overlay_border))
                    .style(Style::default().bg(self.theme.overlay_bg));
                Paragraph::new(render_single_line_cursor_input(
                    " Search: ",
                    &prompt.filter.text,
                    prompt.filter.cursor,
                    self.theme.input_cursor_fg,
                    self.theme.input_cursor_bg,
                ))
                .block(search_block)
                .render(search_area, frame.buffer_mut());

                let rows = project_worktree_visual_rows(
                    &prompt.entries,
                    prompt.loading,
                    prompt.error.as_deref(),
                    &prompt.filter.text,
                );
                let path_col = prompt
                    .entries
                    .iter()
                    .map(|entry| entry.display_name().chars().count())
                    .max()
                    .unwrap_or(8)
                    .clamp(8, 24);
                let items = rows
                    .iter()
                    .map(|row| match row {
                        ProjectWorktreeVisualRow::Header(label) => {
                            ListItem::new(Line::from(Span::styled(
                                format!(" {label}"),
                                Style::default()
                                    .fg(self.theme.help_section_header_fg)
                                    .add_modifier(Modifier::BOLD),
                            )))
                        }
                        ProjectWorktreeVisualRow::Empty(message) => {
                            ListItem::new(Line::from(Span::styled(
                                format!("  {message}"),
                                Style::default().fg(self.theme.hint_dim_desc_fg),
                            )))
                        }
                        ProjectWorktreeVisualRow::Entry(index) => {
                            let entry = &prompt.entries[*index];
                            let style = if entry.is_selectable {
                                Style::default().fg(self.theme.text_fg)
                            } else {
                                Style::default().fg(self.theme.hint_dim_desc_fg)
                            };
                            let kind = if entry.is_project_checkout {
                                "project"
                            } else if entry.is_external {
                                "external"
                            } else {
                                "managed"
                            };
                            let session_suffix = entry
                                .existing_session_id
                                .as_ref()
                                .map(|id| format!("  agent {id}"))
                                .unwrap_or_default();
                            let kind_style = if !entry.is_selectable {
                                Style::default().fg(self.theme.hint_dim_desc_fg)
                            } else if entry.is_managed_by_yvo {
                                Style::default().fg(self.theme.branch_fg)
                            } else {
                                Style::default().fg(self.theme.hint_desc_fg)
                            };
                            let branch_label_style = Style::default().fg(if entry.is_selectable {
                                self.theme.branch_fg
                            } else {
                                self.theme.hint_dim_desc_fg
                            });
                            let branch_value_style = Style::default().fg(if entry.is_selectable {
                                self.theme.hint_desc_fg
                            } else {
                                self.theme.hint_dim_desc_fg
                            });
                            let name = git::ellipsize_middle(&entry.display_name(), path_col);
                            ListItem::new(Line::from(vec![
                                Span::styled(
                                    format!("  {:path_col$}", name),
                                    style.add_modifier(Modifier::BOLD),
                                ),
                                Span::styled(format!("  {:<8}", kind), kind_style),
                                Span::styled("  branch: ", branch_label_style),
                                Span::styled(entry.branch_name.as_str(), branch_value_style),
                                Span::styled(
                                    session_suffix,
                                    Style::default().fg(self.theme.hint_dim_desc_fg),
                                ),
                            ]))
                        }
                    })
                    .collect::<Vec<_>>();
                let selected_visual = prompt.selected.and_then(|selected| {
                    rows.iter().position(|row| {
                        matches!(row, ProjectWorktreeVisualRow::Entry(index) if *index == selected)
                    })
                });
                let mut state = ListState::default().with_selected(selected_visual);
                let list_block = Block::default()
                    .borders(Borders::LEFT | Borders::RIGHT | Borders::BOTTOM)
                    .border_style(Style::default().fg(self.theme.overlay_border))
                    .style(Style::default().bg(self.theme.overlay_bg));
                let list_inner = list_block.inner(list_area);
                StatefulWidget::render(
                    List::new(items)
                        .block(list_block)
                        .highlight_style(self.theme.selection_style()),
                    list_area,
                    frame.buffer_mut(),
                    &mut state,
                );
                self.overlay_layout.active = OverlayMouseLayout::PickProjectWorktree {
                    list: list_inner,
                    items: rows.len(),
                    offset: state.offset(),
                };
            }
            PromptState::RecoverDeletedAgent(prompt) => {
                self.overlay_layout.active = OverlayMouseLayout::None;
                self.render_dim_overlay(frame);
                let area = centered_rect(78, 58, frame.area());
                self.clear_overlay_area(frame, area);
                let confirm_key = self.bindings.label_for(Action::Confirm);
                let close_key = self.bindings.label_for(Action::CloseOverlay);
                let move_down = self.bindings.label_for(Action::MoveDown);
                let move_up = self.bindings.label_for(Action::MoveUp);
                let mut bottom_spans = vec![Span::raw(" ")];
                bottom_spans.extend(self.theme.key_badge_default(&move_down));
                bottom_spans.push(Span::styled(
                    " down  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&move_up));
                bottom_spans.push(Span::styled(
                    " up  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&confirm_key));
                bottom_spans.push(Span::styled(
                    " restore  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                bottom_spans.extend(self.theme.key_badge_default(&close_key));
                bottom_spans.push(Span::styled(
                    " cancel",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                let [details_area, search_area, list_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(4),
                        Constraint::Length(3),
                        Constraint::Min(6),
                    ])
                    .areas(area);
                Paragraph::new(vec![
                    Line::from(Span::styled(
                        "Deleted agents are newest first.",
                        Style::default().fg(self.theme.text_fg).add_modifier(Modifier::BOLD),
                    )),
                    Line::from(Span::styled(
                        "An agent can be restored only if its project and preserved worktree still exist.",
                        Style::default().fg(self.theme.hint_desc_fg),
                    )),
                ])
                .block(self.themed_overlay_block("Recover Deleted Agent").title_bottom(Line::from(bottom_spans)))
                .render(details_area, frame.buffer_mut());
                Paragraph::new(render_single_line_cursor_input(
                    " Search: ",
                    &prompt.filter.text,
                    prompt.filter.cursor,
                    self.theme.input_cursor_fg,
                    self.theme.input_cursor_bg,
                ))
                .block(
                    Block::default()
                        .borders(Borders::LEFT | Borders::RIGHT)
                        .border_style(Style::default().fg(self.theme.overlay_border))
                        .style(Style::default().bg(self.theme.overlay_bg)),
                )
                .render(search_area, frame.buffer_mut());
                let matching =
                    deleted_agent_indices_for_filter(&prompt.entries, &prompt.filter.text);
                let items = if prompt.loading {
                    vec![ListItem::new(Line::from(Span::styled(
                        "  Loading deleted agents...",
                        Style::default().fg(self.theme.hint_dim_desc_fg),
                    )))]
                } else if let Some(error) = &prompt.error {
                    vec![ListItem::new(Line::from(Span::styled(
                        format!("  Could not load deleted agents: {error}"),
                        Style::default().fg(self.theme.status_error_fg),
                    )))]
                } else if matching.is_empty() {
                    vec![ListItem::new(Line::from(Span::styled(
                        "  No deleted agents match this search.",
                        Style::default().fg(self.theme.hint_dim_desc_fg),
                    )))]
                } else {
                    matching
                        .iter()
                        .map(|index| {
                            let entry = &prompt.entries[*index];
                            let name = entry
                                .session
                                .title
                                .as_deref()
                                .unwrap_or(&entry.session.branch_name);
                            ListItem::new(vec![
                                Line::from(vec![
                                    Span::styled(
                                        format!("  {name}"),
                                        Style::default()
                                            .fg(self.theme.text_fg)
                                            .add_modifier(Modifier::BOLD),
                                    ),
                                    Span::styled(
                                        format!("  {}", entry.session.provider.as_str()),
                                        Style::default().fg(self.theme.branch_fg),
                                    ),
                                    Span::styled(
                                        format!(
                                            "  deleted {}",
                                            entry.deleted_at.format("%Y-%m-%d %H:%M UTC")
                                        ),
                                        Style::default().fg(self.theme.hint_dim_desc_fg),
                                    ),
                                ]),
                                Line::from(Span::styled(
                                    format!("    {}", entry.session.worktree_path),
                                    Style::default().fg(self.theme.hint_desc_fg),
                                )),
                            ])
                        })
                        .collect()
                };
                let selected = prompt
                    .selected
                    .and_then(|selected| matching.iter().position(|index| *index == selected));
                let mut state = ListState::default().with_selected(selected);
                let list_block = Block::default()
                    .borders(Borders::LEFT | Borders::RIGHT | Borders::BOTTOM)
                    .border_style(Style::default().fg(self.theme.overlay_border))
                    .style(Style::default().bg(self.theme.overlay_bg));
                StatefulWidget::render(
                    List::new(items)
                        .block(list_block)
                        .highlight_style(self.theme.selection_style()),
                    list_area,
                    frame.buffer_mut(),
                    &mut state,
                );
            }
            PromptState::KillRunning(prompt) => {
                self.render_dim_overlay(frame);
                let popup = centered_rect(78, 72, frame.area());
                self.clear_overlay_area(frame, popup);

                let visible_indices = Self::visible_kill_running_indices(prompt);
                let items = if visible_indices.is_empty() {
                    vec![ListItem::new("No matching running agents or terminals.")]
                } else {
                    let label_col = visible_indices
                        .iter()
                        .filter_map(|index| prompt.runtimes.get(*index))
                        .map(|runtime| runtime.label.chars().count())
                        .max()
                        .unwrap_or(0)
                        .min(28);
                    visible_indices
                        .iter()
                        .filter_map(|index| prompt.runtimes.get(*index))
                        .map(|runtime| {
                            let checkbox = Checkbox::new("")
                                .checked(prompt.selected_ids.contains(&runtime.id))
                                .state(CheckboxState::Normal);
                            let label = if runtime.label.chars().count() > label_col {
                                runtime.label.chars().take(label_col).collect::<String>()
                            } else {
                                runtime.label.clone()
                            };
                            let label_padded = format!("{label:label_col$}");
                            let kind_color = match runtime.kind {
                                KillableRuntimeKind::Agent => self.theme.session_active,
                                KillableRuntimeKind::Terminal => self.theme.session_detached,
                            };
                            let mut spans =
                                checkbox.inline_prefix(Style::default().fg(self.theme.hint_key_fg));
                            spans.extend([
                                Span::styled(
                                    format!("{:>6} ", runtime.kind.badge()),
                                    Style::default().fg(kind_color).add_modifier(Modifier::BOLD),
                                ),
                                Span::styled(
                                    label_padded,
                                    Style::default().add_modifier(Modifier::BOLD),
                                ),
                            ]);
                            spans.extend(runtime_context_spans(
                                &format!("  {}", runtime.context),
                                Style::default()
                                    .fg(self.theme.hint_dim_desc_fg)
                                    .add_modifier(Modifier::DIM),
                                Style::default().fg(self.theme.runtime_context_value_fg),
                            ));
                            ListItem::new(Line::from(spans))
                        })
                        .collect::<Vec<_>>()
                };
                let mut state = ListState::default().with_selected(Some(
                    prompt
                        .hovered_visible_index
                        .min(visible_indices.len().saturating_sub(1)),
                ));
                let show_top_input = prompt.searching || !prompt.filter.is_empty();
                let (top_area, body_area) = if show_top_input {
                    let [input_area, rest] = Layout::default()
                        .direction(Direction::Vertical)
                        .constraints([Constraint::Length(3), Constraint::Min(6)])
                        .areas(popup);
                    (Some(input_area), rest)
                } else {
                    (None, popup)
                };
                let [list_area, legend_area, buttons_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Min(6),
                        Constraint::Length(2),
                        Constraint::Length(3),
                    ])
                    .areas(body_area);

                let search_key = self.bindings.label_for(Action::SearchToggle);
                let toggle_key = self.bindings.label_for(Action::ToggleMarked);
                let confirm_key = self.bindings.label_for(Action::Confirm);
                let close_key = self.bindings.label_for(Action::CloseOverlay);
                let next_key = self.bindings.label_for(Action::FocusNext);
                let prev_key = self.bindings.label_for(Action::FocusPrev);
                let mut hint_spans = vec![Span::raw(" ")];
                if prompt.searching {
                    hint_spans.extend(self.theme.key_badge_default(&confirm_key));
                    hint_spans.push(Span::styled(
                        " done  ",
                        Style::default().fg(self.theme.hint_desc_fg),
                    ));
                    hint_spans.extend(self.theme.key_badge_default(&close_key));
                    hint_spans.push(Span::styled(
                        " clear",
                        Style::default().fg(self.theme.hint_desc_fg),
                    ));
                } else {
                    hint_spans.extend(self.theme.key_badge_default(&toggle_key));
                    hint_spans.push(Span::styled(
                        " select  ",
                        Style::default().fg(self.theme.hint_desc_fg),
                    ));
                    hint_spans.extend(self.theme.key_badge_default(&search_key));
                    hint_spans.push(Span::styled(
                        " search  ",
                        Style::default().fg(self.theme.hint_desc_fg),
                    ));
                    hint_spans.extend(self.theme.key_badge_default(&next_key));
                    hint_spans.push(Span::styled(
                        "/",
                        Style::default().fg(self.theme.hint_desc_fg),
                    ));
                    hint_spans.extend(self.theme.key_badge_default(&prev_key));
                    hint_spans.push(Span::styled(
                        " actions  ",
                        Style::default().fg(self.theme.hint_desc_fg),
                    ));
                    hint_spans.extend(self.theme.key_badge_default(&confirm_key));
                    hint_spans.push(Span::styled(
                        " use",
                        Style::default().fg(self.theme.hint_desc_fg),
                    ));
                }

                let title = if prompt.searching {
                    "Kill Running (searching)"
                } else {
                    "Kill Running"
                };
                if let Some(input_area) = top_area {
                    let input_block = self.themed_overlay_block(title);
                    let input_inner = input_block.inner(input_area);
                    Paragraph::new(render_single_line_cursor_input(
                        "/ ",
                        &prompt.filter.text,
                        prompt.filter.cursor,
                        self.theme.input_cursor_fg,
                        self.theme.input_cursor_bg,
                    ))
                    .block(input_block)
                    .render(input_area, frame.buffer_mut());
                    let list_block = Block::default()
                        .borders(Borders::LEFT | Borders::RIGHT | Borders::BOTTOM)
                        .border_type(ratatui::widgets::BorderType::Rounded)
                        .border_style(Style::default().fg(self.theme.overlay_border))
                        .style(Style::default().bg(self.theme.overlay_bg))
                        .title_bottom(Line::from(hint_spans));
                    let list_inner = list_block.inner(list_area);
                    StatefulWidget::render(
                        List::new(items)
                            .block(list_block)
                            .highlight_style(self.theme.selection_style()),
                        list_area,
                        frame.buffer_mut(),
                        &mut state,
                    );
                    self.overlay_layout.active = OverlayMouseLayout::KillRunning {
                        input: Some(input_inner),
                        list: list_inner,
                        items: visible_indices.len(),
                        offset: state.offset(),
                        cancel_button: Rect::default(),
                        hovered_button: Rect::default(),
                        selected_button: Rect::default(),
                        visible_button: Rect::default(),
                    };
                } else {
                    let list_block = self
                        .themed_overlay_block(title)
                        .title_bottom(Line::from(hint_spans));
                    let list_inner = list_block.inner(list_area);
                    StatefulWidget::render(
                        List::new(items)
                            .block(list_block)
                            .highlight_style(self.theme.selection_style()),
                        list_area,
                        frame.buffer_mut(),
                        &mut state,
                    );
                    self.overlay_layout.active = OverlayMouseLayout::KillRunning {
                        input: None,
                        list: list_inner,
                        items: visible_indices.len(),
                        offset: state.offset(),
                        cancel_button: Rect::default(),
                        hovered_button: Rect::default(),
                        selected_button: Rect::default(),
                        visible_button: Rect::default(),
                    };
                }

                let legend = Line::from(vec![
                    Span::raw("  "),
                    Span::styled("Legend: ", Style::default().fg(self.theme.hint_desc_fg)),
                    Span::styled(
                        "AGENT",
                        Style::default()
                            .fg(self.theme.session_active)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        " = running agent CLI  |  ",
                        Style::default().fg(self.theme.hint_dim_desc_fg),
                    ),
                    Span::styled(
                        "TERM",
                        Style::default()
                            .fg(self.theme.session_detached)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        " = companion terminal  |  dim text = source context",
                        Style::default().fg(self.theme.hint_dim_desc_fg),
                    ),
                    Span::raw("  "),
                ]);
                Paragraph::new(legend)
                    .wrap(Wrap { trim: false })
                    .render(legend_area, frame.buffer_mut());

                let buttons = [
                    KillRunningFooterAction::Cancel,
                    KillRunningFooterAction::Hovered,
                    KillRunningFooterAction::Selected,
                    KillRunningFooterAction::Visible,
                ];
                let gap = 2u16;
                // This footer pre-dates the Button widget's standard sizing —
                // its labels are long ("Kill Hovered" etc.) and it lays four
                // buttons in a row. The wider per-label width (label_chars + 6)
                // keeps the row visually balanced; Button still handles the
                // colors and bold-when-enabled rules.
                let button_widths = buttons.map(|action| {
                    let label_chars =
                        u16::try_from(action.button_label().chars().count()).unwrap_or(u16::MAX);
                    label_chars.saturating_add(6)
                });
                let total_width = button_widths.iter().sum::<u16>() + gap * 3;
                let start_x = buttons_area.x + buttons_area.width.saturating_sub(total_width) / 2;
                let mut cursor_x = start_x;
                let mut button_rects = [Rect::default(); 4];
                for (index, action) in buttons.iter().enumerate() {
                    let rect = Rect {
                        x: cursor_x,
                        y: buttons_area.y,
                        width: button_widths[index],
                        height: 3,
                    };
                    button_rects[index] = rect;
                    let enabled = Self::kill_running_footer_enabled(prompt, *action);
                    let focused = matches!(
                        prompt.focus,
                        KillRunningFocus::Footer(current) if current == *action
                    );
                    let kind = if matches!(action, KillRunningFooterAction::Cancel) {
                        ButtonKind::Confirm
                    } else {
                        ButtonKind::Danger
                    };
                    let press_target = match action {
                        KillRunningFooterAction::Cancel => ButtonPressedTarget::RuntimeKillCancel,
                        KillRunningFooterAction::Hovered => ButtonPressedTarget::RuntimeKillHovered,
                        KillRunningFooterAction::Selected => {
                            ButtonPressedTarget::RuntimeKillSelected
                        }
                        KillRunningFooterAction::Visible => ButtonPressedTarget::RuntimeKillVisible,
                    };
                    let state =
                        button_state_for(press_target, self.pressed_button, focused, enabled);
                    Button::new(action.button_label())
                        .kind(kind)
                        .state(state)
                        .render(frame, rect, &self.theme);
                    cursor_x += button_widths[index] + gap;
                }
                self.overlay_layout.active = OverlayMouseLayout::KillRunning {
                    input: match self.overlay_layout.active {
                        OverlayMouseLayout::KillRunning { input, .. } => input,
                        _ => None,
                    },
                    list: match self.overlay_layout.active {
                        OverlayMouseLayout::KillRunning { list, .. } => list,
                        _ => Rect::default(),
                    },
                    items: visible_indices.len(),
                    offset: state.offset(),
                    cancel_button: button_rects[0],
                    hovered_button: button_rects[1],
                    selected_button: button_rects[2],
                    visible_button: button_rects[3],
                };
            }
            PromptState::ConfirmKillRunning(confirm_prompt) => {
                self.render_dim_overlay(frame);
                let area = centered_rect(56, 32, frame.area());
                self.clear_overlay_area(frame, area);
                let outer = self.themed_overlay_block("Confirm Kill");
                let inner = outer.inner(area);
                outer.render(area, frame.buffer_mut());

                let [body_area, _, buttons_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Min(1),
                        Constraint::Length(1),
                        Constraint::Length(3),
                    ])
                    .areas(inner);

                let targets = confirm_prompt.target_ids.len();
                let (agent_count, terminal_count) = confirm_prompt.target_ids.iter().fold(
                    (0usize, 0usize),
                    |(agents, terminals), target_id| match target_id {
                        RuntimeTargetId::Agent(_) => (agents + 1, terminals),
                        RuntimeTargetId::Terminal(_) => (agents, terminals + 1),
                    },
                );
                let mut summary = Vec::new();
                if agent_count > 0 {
                    summary.push(format!(
                        "{agent_count} agent{}",
                        if agent_count == 1 { "" } else { "s" }
                    ));
                }
                if terminal_count > 0 {
                    summary.push(format!(
                        "{terminal_count} terminal{}",
                        if terminal_count == 1 { "" } else { "s" }
                    ));
                }
                let lines = vec![
                    Line::from(""),
                    Line::from(vec![
                        Span::raw(format!(
                            " {} will stop ",
                            confirm_prompt.action.button_label()
                        )),
                        Span::styled(
                            format!(
                                "{targets} running process{}",
                                if targets == 1 { "" } else { "es" }
                            ),
                            Style::default().add_modifier(Modifier::BOLD),
                        ),
                        Span::raw("."),
                    ]),
                    Line::from(format!(" Affected: {}", summary.join(" and "))),
                    Line::from(""),
                    Line::from(Span::styled(
                        " In-progress CLI work will be lost immediately.",
                        Style::default().fg(self.theme.warning_fg),
                    )),
                    Line::from(Span::styled(
                        " Worktree files remain on disk for review or relaunch.",
                        Style::default().fg(self.theme.hint_desc_fg),
                    )),
                ];
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .render(body_area, frame.buffer_mut());

                let btn_width = 16u16;
                let gap = 2u16;
                let total = btn_width * 2 + gap;
                let left_offset = buttons_area.width.saturating_sub(total) / 2;

                let cancel_area = Rect {
                    x: buttons_area.x + left_offset,
                    y: buttons_area.y,
                    width: btn_width,
                    height: 3,
                };
                let kill_area = Rect {
                    x: cancel_area.x + btn_width + gap,
                    y: buttons_area.y,
                    width: btn_width,
                    height: 3,
                };

                Button::new("Cancel")
                    .kind(ButtonKind::Confirm)
                    .state(button_state_for(
                        ButtonPressedTarget::ConfirmKillCancel,
                        self.pressed_button,
                        !confirm_prompt.confirm_selected,
                        true,
                    ))
                    .render(frame, cancel_area, &self.theme);

                Button::new("Kill")
                    .kind(ButtonKind::Danger)
                    .state(button_state_for(
                        ButtonPressedTarget::ConfirmKillConfirm,
                        self.pressed_button,
                        confirm_prompt.confirm_selected,
                        true,
                    ))
                    .render(frame, kill_area, &self.theme);

                self.overlay_layout.active = OverlayMouseLayout::ConfirmKillRunning {
                    cancel_button: cancel_area,
                    kill_button: kill_area,
                };
            }
            PromptState::ConfigReloadFailed {
                error,
                recover_old_config,
                focus,
            } => {
                self.render_dim_overlay(frame);
                let dialog_width = 68.min(frame.area().width.max(1));
                let inner_width = dialog_width.saturating_sub(2);
                let checkbox_label = "Recover last working config";
                let checkbox_state = if *focus == ConfigReloadFailedFocus::Checkbox {
                    CheckboxState::Focused
                } else {
                    CheckboxState::Normal
                };
                let checkbox = Checkbox::new(checkbox_label)
                    .checked(*recover_old_config)
                    .state(checkbox_state);
                let checkbox_height = checkbox
                    .layout(
                        inner_width,
                        checkbox.marker_style(Style::default()),
                        checkbox.label_style(Style::default()),
                    )
                    .height;

                let mut body_lines = vec![
                    Line::from(""),
                    Line::from(Span::styled(
                        " config.toml could not be reloaded, so the running config was kept.",
                        Style::default().fg(self.theme.warning_fg),
                    )),
                    Line::from(""),
                    Line::from(Span::styled(
                        " Validation error:",
                        Style::default().fg(self.theme.hint_desc_fg),
                    )),
                ];
                for line in error.lines().take(6) {
                    body_lines.push(Line::from(format!(" {line}")));
                }
                let body_height = wrapped_line_count(&body_lines, inner_width, false);
                let area = centered_rect_exact(
                    dialog_width,
                    2 + body_height + 1 + checkbox_height + 3,
                    frame.area(),
                );
                self.clear_overlay_area(frame, area);
                let outer = self.themed_overlay_block("Reload Config Failed");
                let inner = outer.inner(area);
                outer.render(area, frame.buffer_mut());

                let [body_area, _, checkbox_area, buttons_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(body_height),
                        Constraint::Length(1),
                        Constraint::Length(checkbox_height),
                        Constraint::Length(3),
                    ])
                    .areas(inner);

                Paragraph::new(body_lines)
                    .wrap(Wrap { trim: false })
                    .render(body_area, frame.buffer_mut());

                let (checkbox_rect, _) = self.render_overlay_checkbox(
                    frame,
                    checkbox_area,
                    checkbox_label,
                    *recover_old_config,
                    checkbox_state,
                    None,
                );
                let checkbox = OverlayCheckbox {
                    id: OverlayCheckboxId::ConfigReloadRecoverOldConfig,
                    rect: checkbox_rect,
                };

                let btn_width = shared_button_width(&["Close", "Recover"]);
                let gap = 2u16;
                let total = btn_width * 2 + gap;
                let left_offset = buttons_area.width.saturating_sub(total) / 2;

                let close_area = Rect {
                    x: buttons_area.x + left_offset,
                    y: buttons_area.y,
                    width: btn_width,
                    height: 3,
                };
                let apply_area = Rect {
                    x: close_area.x + btn_width + gap,
                    y: buttons_area.y,
                    width: btn_width,
                    height: 3,
                };

                Button::new("Close")
                    .kind(ButtonKind::Confirm)
                    .state(button_state_for(
                        ButtonPressedTarget::ConfigReloadFailedClose,
                        self.pressed_button,
                        *focus == ConfigReloadFailedFocus::Close,
                        true,
                    ))
                    .render(frame, close_area, &self.theme);

                Button::new("Recover")
                    .kind(ButtonKind::Confirm)
                    .state(button_state_for(
                        ButtonPressedTarget::ConfigReloadFailedApply,
                        self.pressed_button,
                        *focus == ConfigReloadFailedFocus::Apply,
                        *recover_old_config,
                    ))
                    .render(frame, apply_area, &self.theme);

                self.overlay_layout.active = OverlayMouseLayout::ConfigReloadFailed {
                    close_button: close_area,
                    apply_button: apply_area,
                    checkbox,
                };
            }
            PromptState::AddProjectFailed { message, .. } => {
                self.render_dim_overlay(frame);
                let dialog_width = 68.min(frame.area().width.max(1));
                let inner_width = dialog_width.saturating_sub(2);
                let mut body_lines = vec![
                    Line::from(""),
                    Line::from(Span::styled(
                        " The project could not be added.",
                        Style::default().fg(self.theme.warning_fg),
                    )),
                    Line::from(""),
                ];
                for line in message.lines().take(6) {
                    body_lines.push(Line::from(format!(" {line}")));
                }
                let body_height = wrapped_line_count(&body_lines, inner_width, false);
                let area = centered_rect_exact(dialog_width, 2 + body_height + 3, frame.area());
                self.clear_overlay_area(frame, area);
                let outer = self.themed_overlay_block("Add Project Failed");
                let inner = outer.inner(area);
                outer.render(area, frame.buffer_mut());

                let [body_area, buttons_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Length(body_height), Constraint::Length(3)])
                    .areas(inner);

                Paragraph::new(body_lines)
                    .wrap(Wrap { trim: false })
                    .render(body_area, frame.buffer_mut());

                let btn_width = shared_button_width(&["OK"]);
                let ok_area = Rect {
                    x: buttons_area.x + buttons_area.width.saturating_sub(btn_width) / 2,
                    y: buttons_area.y,
                    width: btn_width,
                    height: 3,
                };

                Button::new("OK")
                    .kind(ButtonKind::Confirm)
                    .state(button_state_for(
                        ButtonPressedTarget::AddProjectFailedOk,
                        self.pressed_button,
                        true,
                        true,
                    ))
                    .render(frame, ok_area, &self.theme);

                self.overlay_layout.active =
                    OverlayMouseLayout::AddProjectFailed { ok_button: ok_area };
            }
            PromptState::ConfirmDeleteAgent {
                session_id,
                branch_name,
                focus,
                ..
            } => {
                let is_starting = self
                    .sessions
                    .iter()
                    .find(|session| session.id == *session_id)
                    .is_some_and(|session| session.is_starting());
                let subagent_count = self.descendant_session_count(session_id);
                self.render_dim_overlay(frame);
                let dialog_width = 56.min(frame.area().width.max(1));
                let inner_width = dialog_width.saturating_sub(2);
                let mut body_lines = vec![
                    Line::from(""),
                    Line::from(vec![
                        Span::raw(" Are you sure you want to delete "),
                        Span::styled(
                            branch_name.as_str(),
                            Style::default().add_modifier(Modifier::BOLD),
                        ),
                        Span::raw("?"),
                    ]),
                    Line::from(""),
                ];
                if subagent_count > 0 {
                    let subagent_label = if subagent_count == 1 {
                        "subagent"
                    } else {
                        "subagents"
                    };
                    body_lines.push(Line::from(Span::styled(
                        format!(
                            " This will also delete all {subagent_count} {subagent_label} under it."
                        ),
                        Style::default().fg(self.theme.warning_fg),
                    )));
                    body_lines.push(Line::from(""));
                }
                body_lines.push(Line::from(Span::styled(
                    if is_starting && subagent_count > 0 {
                        " The starting folder, worktrees, and branches will be preserved on disk."
                    } else if is_starting {
                        " The starting folder and its files will be preserved on disk."
                    } else if subagent_count > 0 {
                        " Worktrees and branches will be preserved on disk."
                    } else {
                        " Worktree and branch will be preserved on disk."
                    },
                    Style::default().fg(self.theme.hint_desc_fg),
                )));
                let body_height = wrapped_line_count(&body_lines, inner_width, false);
                let area = centered_rect_exact(dialog_width, 2 + body_height + 3, frame.area());
                self.clear_overlay_area(frame, area);
                let outer = self.themed_overlay_block("Delete Agent");
                let inner = outer.inner(area);
                outer.render(area, frame.buffer_mut());

                let [body_area, buttons_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Length(body_height), Constraint::Length(3)])
                    .areas(inner);

                Paragraph::new(body_lines)
                    .wrap(Wrap { trim: false })
                    .render(body_area, frame.buffer_mut());

                // Button area: two bordered panels side by side.
                let btn_width = 16u16;
                let gap = 2u16;
                let total = btn_width * 2 + gap;
                let left_offset = buttons_area.width.saturating_sub(total) / 2;

                let cancel_area = Rect {
                    x: buttons_area.x + left_offset,
                    y: buttons_area.y,
                    width: btn_width,
                    height: 3,
                };
                let delete_area = Rect {
                    x: cancel_area.x + btn_width + gap,
                    y: buttons_area.y,
                    width: btn_width,
                    height: 3,
                };

                Button::new("Cancel")
                    .kind(ButtonKind::Confirm)
                    .state(button_state_for(
                        ButtonPressedTarget::ConfirmDeleteCancel,
                        self.pressed_button,
                        *focus == DeleteAgentFocus::Cancel,
                        true,
                    ))
                    .render(frame, cancel_area, &self.theme);

                Button::new("Delete")
                    .kind(ButtonKind::Danger)
                    .state(button_state_for(
                        ButtonPressedTarget::ConfirmDeleteConfirm,
                        self.pressed_button,
                        *focus == DeleteAgentFocus::Delete,
                        true,
                    ))
                    .render(frame, delete_area, &self.theme);

                self.overlay_layout.active = OverlayMouseLayout::ConfirmDeleteAgent {
                    cancel_button: cancel_area,
                    delete_button: delete_area,
                };
            }
            PromptState::WorktreeCleanupStart => {
                self.render_dim_overlay(frame);
                let dialog_width = 72.min(frame.area().width.max(1));
                let dialog_height = 12.min(frame.area().height.max(1));
                let area = centered_rect_exact(dialog_width, dialog_height, frame.area());
                self.clear_overlay_area(frame, area);
                let outer = self.themed_overlay_block("Cleanup Workspaces");
                let inner = outer.inner(area);
                outer.render(area, frame.buffer_mut());
                let confirm_key = self.bindings.label_for(Action::Confirm);
                let close_key = self.bindings.label_for(Action::CloseOverlay);

                let lines = vec![
                    Line::from(""),
                    Line::from(
                        " Cleanup removes inactive yvo-managed worktrees and starting folders.",
                    ),
                    Line::from(""),
                    Line::from(Span::styled(
                        " Entries are eligible when their latest activity is at least two weeks old and no agent is open.",
                        Style::default().fg(self.theme.warning_fg),
                    )),
                    Line::from(""),
                    Line::from(format!(
                        " Press {confirm_key} to scan for eligible entries. Press {close_key} to cancel."
                    )),
                ];
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .render(inner, frame.buffer_mut());
                self.overlay_layout.active = OverlayMouseLayout::None;
            }
            PromptState::ConfirmWorktreeCleanup {
                candidates,
                selected,
                cursor,
                scroll_offset,
            } => {
                self.render_dim_overlay(frame);
                let area = centered_rect(92, 82, frame.area());
                self.clear_overlay_area(frame, area);
                let outer = self.themed_overlay_block("Cleanup Workspaces");
                let inner = outer.inner(area);
                outer.render(area, frame.buffer_mut());

                let [intro_area, list_area, footer_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(6),
                        Constraint::Min(3),
                        Constraint::Length(2),
                    ])
                    .areas(inner);
                self.worktree_cleanup_visible_candidates = usize::from(list_area.height).max(1);

                let selected_count = selected.iter().filter(|is_selected| **is_selected).count();
                let move_up = self.bindings.labels_for(Action::MoveUp);
                let move_down = self.bindings.labels_for(Action::MoveDown);
                let confirm_key = self.bindings.label_for(Action::Confirm);
                let close_key = self.bindings.label_for(Action::CloseOverlay);
                let intro = if candidates.is_empty() {
                    vec![
                        Line::from(""),
                        Line::from(
                            " No inactive yvo-managed worktrees or starting folders meet the cleanup criteria.",
                        ),
                        Line::from(""),
                        Line::from(Span::styled(
                            " Entries are eligible when their latest activity is at least two weeks old and no agent is open.",
                            Style::default().fg(self.theme.warning_fg),
                        )),
                    ]
                } else {
                    vec![
                        Line::from(format!(
                            " {} inactive entries found. {} selected for cleanup.",
                            candidates.len(),
                            selected_count
                        )),
                        Line::from(""),
                        Line::from(Span::styled(
                            " Uncommitted changes in selected worktrees and all files in selected starting folders will be lost.",
                            Style::default().fg(self.theme.warning_fg),
                        )),
                        Line::from(""),
                        Line::from(format!(
                            " Use {move_up}/{move_down} to move, Space to keep/remove an entry, {confirm_key} to remove selected."
                        )),
                    ]
                };
                Paragraph::new(intro)
                    .wrap(Wrap { trim: false })
                    .render(intro_area, frame.buffer_mut());

                let mut rows: Vec<Line<'static>> = Vec::new();
                let height = usize::from(list_area.height);
                let start_candidate = usize::from(*scroll_offset).min(candidates.len());
                let mut last_project: Option<&str> = None;
                for (index, candidate) in candidates.iter().enumerate().skip(start_candidate) {
                    let needs_header = last_project != Some(candidate.project_name.as_str());
                    let header_rows =
                        usize::from(needs_header) + usize::from(needs_header && !rows.is_empty());
                    if !rows.is_empty() && rows.len() + header_rows + 2 > height {
                        break;
                    }
                    if needs_header {
                        if !rows.is_empty() {
                            rows.push(Line::from(""));
                        }
                        rows.push(Line::from(Span::styled(
                            format!(" {}", candidate.project_name),
                            Style::default()
                                .fg(self.theme.header_fg)
                                .add_modifier(Modifier::BOLD),
                        )));
                        last_project = Some(candidate.project_name.as_str());
                    }
                    let is_starting = candidate.project_id == STARTING_PROJECT_ID;
                    let session_count = candidate.session_ids.len();
                    let session_label = if is_starting {
                        "starting folder".to_string()
                    } else if session_count == 0 {
                        "no database session".to_string()
                    } else if session_count == 1 {
                        "1 session".to_string()
                    } else {
                        format!("{session_count} sessions")
                    };
                    let activity_label = if is_starting {
                        "last activity"
                    } else {
                        "last commit"
                    };
                    let is_cursor = index == *cursor;
                    let style = if is_cursor {
                        self.theme.selection_style()
                    } else {
                        Style::default()
                    };
                    let marker = if selected.get(index).copied().unwrap_or(false) {
                        "[x]"
                    } else {
                        "[ ]"
                    };
                    rows.push(Line::from(vec![
                        Span::styled(format!(" {marker} "), style),
                        Span::styled(
                            candidate.branch_name.clone(),
                            style.add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!(
                                " - {session_label}, {activity_label} {}",
                                candidate.last_commit_at.format("%Y-%m-%d")
                            ),
                            style,
                        ),
                    ]));
                    rows.push(Line::from(Span::styled(
                        format!("    {}", candidate.worktree_path),
                        style.fg(self.theme.hint_desc_fg),
                    )));
                }

                let visible_rows: Vec<Line<'static>> = rows.into_iter().take(height).collect();
                Paragraph::new(visible_rows)
                    .wrap(Wrap { trim: false })
                    .render(list_area, frame.buffer_mut());

                let footer = if candidates.is_empty() {
                    Line::from(format!(" {close_key} close"))
                } else {
                    Line::from(format!(
                        " Space toggle  {confirm_key} cleanup selected  {close_key} cancel"
                    ))
                };
                Paragraph::new(footer)
                    .block(
                        Block::default()
                            .borders(Borders::TOP)
                            .border_style(Style::default().fg(self.theme.border_normal)),
                    )
                    .render(footer_area, frame.buffer_mut());
                self.overlay_layout.active = OverlayMouseLayout::None;
            }
            PromptState::WorktreeCleanupSummary {
                removed,
                failed,
                scroll_offset,
            } => {
                self.render_dim_overlay(frame);
                let area = centered_rect(92, 82, frame.area());
                self.clear_overlay_area(frame, area);
                let outer = self.themed_overlay_block("Cleanup Complete");
                let inner = outer.inner(area);
                outer.render(area, frame.buffer_mut());

                let [intro_area, list_area, footer_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(4),
                        Constraint::Min(3),
                        Constraint::Length(2),
                    ])
                    .areas(inner);

                let intro = vec![
                    Line::from(format!(
                        " Removed {} entries. {} failure(s).",
                        removed.len(),
                        failed.len()
                    )),
                    Line::from(""),
                    Line::from(" Cleanup summary:"),
                ];
                Paragraph::new(intro).render(intro_area, frame.buffer_mut());

                let mut rows: Vec<Line<'static>> = Vec::new();
                let mut last_project: Option<&str> = None;
                for candidate in removed {
                    if last_project != Some(candidate.project_name.as_str()) {
                        if !rows.is_empty() {
                            rows.push(Line::from(""));
                        }
                        rows.push(Line::from(Span::styled(
                            format!(" {}", candidate.project_name),
                            Style::default()
                                .fg(self.theme.header_fg)
                                .add_modifier(Modifier::BOLD),
                        )));
                        last_project = Some(candidate.project_name.as_str());
                    }
                    rows.push(Line::from(vec![
                        Span::styled(" removed ", Style::default().fg(self.theme.session_active)),
                        Span::styled(
                            candidate.branch_name.clone(),
                            Style::default().add_modifier(Modifier::BOLD),
                        ),
                    ]));
                    rows.push(Line::from(Span::styled(
                        format!("    {}", candidate.worktree_path),
                        Style::default().fg(self.theme.hint_desc_fg),
                    )));
                }
                for failure in failed {
                    if last_project != Some(failure.candidate.project_name.as_str()) {
                        if !rows.is_empty() {
                            rows.push(Line::from(""));
                        }
                        rows.push(Line::from(Span::styled(
                            format!(" {}", failure.candidate.project_name),
                            Style::default()
                                .fg(self.theme.header_fg)
                                .add_modifier(Modifier::BOLD),
                        )));
                        last_project = Some(failure.candidate.project_name.as_str());
                    }
                    rows.push(Line::from(vec![
                        Span::styled(" failed  ", Style::default().fg(self.theme.status_error_fg)),
                        Span::styled(
                            failure.candidate.branch_name.clone(),
                            Style::default().add_modifier(Modifier::BOLD),
                        ),
                    ]));
                    rows.push(Line::from(Span::styled(
                        format!("    {}", failure.candidate.worktree_path),
                        Style::default().fg(self.theme.hint_desc_fg),
                    )));
                    rows.push(Line::from(Span::styled(
                        format!("    {}", failure.message),
                        Style::default().fg(self.theme.status_error_fg),
                    )));
                }

                let start = usize::from(*scroll_offset).min(rows.len().saturating_sub(1));
                let height = usize::from(list_area.height);
                let visible_rows: Vec<Line<'static>> =
                    rows.into_iter().skip(start).take(height).collect();
                Paragraph::new(visible_rows)
                    .wrap(Wrap { trim: false })
                    .render(list_area, frame.buffer_mut());

                let close_key = self.bindings.label_for(Action::CloseOverlay);
                Paragraph::new(Line::from(format!(" {close_key} close")))
                    .block(
                        Block::default()
                            .borders(Borders::TOP)
                            .border_style(Style::default().fg(self.theme.border_normal)),
                    )
                    .render(footer_area, frame.buffer_mut());
                self.overlay_layout.active = OverlayMouseLayout::None;
            }
            PromptState::ConfirmDeleteTerminal {
                terminal_label,
                confirm_selected,
                ..
            } => {
                self.render_dim_overlay(frame);
                let area = centered_rect(56, 30, frame.area());
                self.clear_overlay_area(frame, area);
                let outer = self.themed_overlay_block("Delete Terminal");
                let inner = outer.inner(area);
                outer.render(area, frame.buffer_mut());

                let [body_area, _, buttons_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Min(1),
                        Constraint::Length(1),
                        Constraint::Length(3),
                    ])
                    .areas(inner);

                let lines = vec![
                    Line::from(""),
                    Line::from(vec![
                        Span::raw(" Are you sure you want to delete "),
                        Span::styled(
                            terminal_label.as_str(),
                            Style::default().add_modifier(Modifier::BOLD),
                        ),
                        Span::raw("?"),
                    ]),
                    Line::from(""),
                    Line::from(Span::styled(
                        " The running process will be killed.",
                        Style::default().fg(self.theme.warning_fg),
                    )),
                ];
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .render(body_area, frame.buffer_mut());

                let btn_width = 16u16;
                let gap = 2u16;
                let total = btn_width * 2 + gap;
                let left_offset = buttons_area.width.saturating_sub(total) / 2;

                let cancel_area = Rect {
                    x: buttons_area.x + left_offset,
                    y: buttons_area.y,
                    width: btn_width,
                    height: 3,
                };
                let delete_area = Rect {
                    x: cancel_area.x + btn_width + gap,
                    y: buttons_area.y,
                    width: btn_width,
                    height: 3,
                };

                Button::new("Cancel")
                    .kind(ButtonKind::Confirm)
                    .state(button_state_for(
                        ButtonPressedTarget::ConfirmDeleteTerminalCancel,
                        self.pressed_button,
                        !confirm_selected,
                        true,
                    ))
                    .render(frame, cancel_area, &self.theme);

                Button::new("Delete")
                    .kind(ButtonKind::Danger)
                    .state(button_state_for(
                        ButtonPressedTarget::ConfirmDeleteTerminalConfirm,
                        self.pressed_button,
                        *confirm_selected,
                        true,
                    ))
                    .render(frame, delete_area, &self.theme);

                self.overlay_layout.active = OverlayMouseLayout::ConfirmDeleteTerminal {
                    cancel_button: cancel_area,
                    delete_button: delete_area,
                };
            }
            PromptState::ConfirmQuit {
                agent_count,
                terminal_count,
                confirm_selected,
            } => {
                self.render_dim_overlay(frame);
                let area = centered_rect(56, 30, frame.area());
                self.clear_overlay_area(frame, area);
                let outer = self.themed_overlay_block("Quit yvo");
                let inner = outer.inner(area);
                outer.render(area, frame.buffer_mut());

                let [body_area, _, buttons_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Min(1),
                        Constraint::Length(1),
                        Constraint::Length(3),
                    ])
                    .areas(inner);

                let process_desc = quit_process_description(*agent_count, *terminal_count);
                let lines = vec![
                    Line::from(""),
                    Line::from(vec![
                        Span::raw(format!(" {process_desc} will be ")),
                        Span::styled(
                            "killed",
                            Style::default()
                                .fg(self.theme.button_danger_border)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::raw(" if you quit."),
                    ]),
                    Line::from(""),
                    Line::from(Span::styled(
                        " Any in-progress work will be lost.",
                        Style::default().fg(self.theme.warning_fg),
                    )),
                    Line::from(Span::styled(
                        " File changes in worktrees are preserved.",
                        Style::default().fg(self.theme.hint_desc_fg),
                    )),
                ];
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .render(body_area, frame.buffer_mut());

                let btn_width = 16u16;
                let gap = 2u16;
                let total = btn_width * 2 + gap;
                let left_offset = buttons_area.width.saturating_sub(total) / 2;

                let cancel_area = Rect {
                    x: buttons_area.x + left_offset,
                    y: buttons_area.y,
                    width: btn_width,
                    height: 3,
                };
                let quit_area = Rect {
                    x: cancel_area.x + btn_width + gap,
                    y: buttons_area.y,
                    width: btn_width,
                    height: 3,
                };

                Button::new("Cancel")
                    .kind(ButtonKind::Confirm)
                    .state(button_state_for(
                        ButtonPressedTarget::ConfirmQuitCancel,
                        self.pressed_button,
                        !confirm_selected,
                        true,
                    ))
                    .render(frame, cancel_area, &self.theme);

                Button::new("Quit")
                    .kind(ButtonKind::Danger)
                    .state(button_state_for(
                        ButtonPressedTarget::ConfirmQuitConfirm,
                        self.pressed_button,
                        *confirm_selected,
                        true,
                    ))
                    .render(frame, quit_area, &self.theme);

                self.overlay_layout.active = OverlayMouseLayout::ConfirmQuit {
                    cancel_button: cancel_area,
                    quit_button: quit_area,
                };
            }
            PromptState::ConfirmDiscardFile {
                file_path,
                confirm_selected,
                ..
            } => {
                self.render_dim_overlay(frame);
                let area = centered_rect(56, 30, frame.area());
                self.clear_overlay_area(frame, area);
                let outer = self.themed_overlay_block("Discard Changes");
                let inner = outer.inner(area);
                outer.render(area, frame.buffer_mut());

                let [body_area, _, buttons_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Min(1),
                        Constraint::Length(1),
                        Constraint::Length(3),
                    ])
                    .areas(inner);

                let lines = vec![
                    Line::from(""),
                    Line::from(vec![
                        Span::raw(" Discard all changes to \""),
                        Span::styled(
                            file_path.as_str(),
                            Style::default().add_modifier(Modifier::BOLD),
                        ),
                        Span::raw("\"?"),
                    ]),
                    Line::from(""),
                    Line::from(Span::styled(
                        " This action cannot be undone.",
                        Style::default().fg(self.theme.warning_fg),
                    )),
                ];
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .render(body_area, frame.buffer_mut());

                let btn_width = 16u16;
                let gap = 2u16;
                let total = btn_width * 2 + gap;
                let left_offset = buttons_area.width.saturating_sub(total) / 2;

                let cancel_area = Rect {
                    x: buttons_area.x + left_offset,
                    y: buttons_area.y,
                    width: btn_width,
                    height: 3,
                };
                let discard_area = Rect {
                    x: cancel_area.x + btn_width + gap,
                    y: buttons_area.y,
                    width: btn_width,
                    height: 3,
                };

                Button::new("Cancel")
                    .kind(ButtonKind::Confirm)
                    .state(button_state_for(
                        ButtonPressedTarget::ConfirmDiscardCancel,
                        self.pressed_button,
                        !confirm_selected,
                        true,
                    ))
                    .render(frame, cancel_area, &self.theme);

                Button::new("Discard")
                    .kind(ButtonKind::Danger)
                    .state(button_state_for(
                        ButtonPressedTarget::ConfirmDiscardConfirm,
                        self.pressed_button,
                        *confirm_selected,
                        true,
                    ))
                    .render(frame, discard_area, &self.theme);

                self.overlay_layout.active = OverlayMouseLayout::ConfirmDiscardFile {
                    cancel_button: cancel_area,
                    discard_button: discard_area,
                };
            }
            PromptState::ConfirmNonDefaultBranch {
                action,
                current_branch,
                kind,
                focus,
                checkout_default,
                ..
            } => {
                self.render_dim_overlay(frame);
                let dialog_width = 60u16.min(frame.area().width.max(1));
                let inner_width = dialog_width.saturating_sub(2);
                let has_checkbox =
                    matches!(kind, BranchWarningKind::Known { .. }) && action.allows_add_anyway();

                // Body: warning text + the "new worktrees branch from …" note,
                // plus a dim info line on the heuristic path explaining why yvo
                // won't offer to switch branches automatically.
                let mut body_lines = vec![Line::from("")];
                match kind {
                    BranchWarningKind::Known { default_branch } => {
                        body_lines.push(Line::from(vec![
                            Span::raw(" This repository is on branch "),
                            Span::styled(
                                current_branch.as_str(),
                                Style::default().add_modifier(Modifier::BOLD),
                            ),
                            Span::raw(", but the"),
                        ]));
                        body_lines.push(Line::from(vec![
                            Span::raw(" remote default branch is "),
                            Span::styled(
                                default_branch.as_str(),
                                Style::default().add_modifier(Modifier::BOLD),
                            ),
                            Span::raw("."),
                        ]));
                    }
                    BranchWarningKind::Heuristic => {
                        body_lines.push(Line::from(vec![
                            Span::raw(" This repository is on branch "),
                            Span::styled(
                                current_branch.as_str(),
                                Style::default().add_modifier(Modifier::BOLD),
                            ),
                            Span::raw(","),
                        ]));
                        body_lines.push(Line::from(" which doesn't appear to be the main branch."));
                    }
                }
                body_lines.push(Line::from(""));
                let worktree_warning =
                    format!(" New worktrees will branch from \"{current_branch}\".");
                body_lines.push(Line::from(Span::styled(
                    worktree_warning,
                    Style::default().fg(self.theme.warning_fg),
                )));
                if matches!(kind, BranchWarningKind::Heuristic) {
                    body_lines.push(Line::from(""));
                    body_lines.push(Line::from(Span::styled(
                        " Yvo can't confidently identify this repo's default",
                        Style::default().fg(self.theme.hint_desc_fg),
                    )));
                    body_lines.push(Line::from(Span::styled(
                        " branch, so it won't change branches for you.",
                        Style::default().fg(self.theme.hint_desc_fg),
                    )));
                }
                let body_height = wrapped_line_count(&body_lines, inner_width, false);

                // Checkbox height is measured up-front so the outer rect can
                // be sized exactly — mirrors the Delete Agent modal.
                let checkbox_height = if has_checkbox {
                    let BranchWarningKind::Known { default_branch } = kind else {
                        unreachable!("has_checkbox requires a known default branch");
                    };
                    let state = if *focus == ConfirmNonDefaultBranchFocus::Checkbox {
                        CheckboxState::Focused
                    } else {
                        CheckboxState::Normal
                    };
                    let label = format!("Check out \"{default_branch}\" before adding");
                    let checkbox = Checkbox::new(&label)
                        .checked(*checkout_default)
                        .state(state);
                    checkbox
                        .layout(
                            inner_width,
                            checkbox.marker_style(Style::default()),
                            checkbox.label_style(Style::default()),
                        )
                        .height
                } else {
                    0
                };
                let checkbox_spacing = u16::from(has_checkbox);

                let area = centered_rect_exact(
                    dialog_width,
                    2 + body_height + checkbox_spacing + checkbox_height + 3,
                    frame.area(),
                );
                self.clear_overlay_area(frame, area);
                let outer = self.themed_overlay_block("Non-Default Branch");
                let inner = outer.inner(area);
                outer.render(area, frame.buffer_mut());

                let [body_area, _, checkbox_area, buttons_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(body_height),
                        Constraint::Length(checkbox_spacing),
                        Constraint::Length(checkbox_height),
                        Constraint::Length(3),
                    ])
                    .areas(inner);

                Paragraph::new(body_lines)
                    .wrap(Wrap { trim: false })
                    .render(body_area, frame.buffer_mut());

                let checkbox_rect = if has_checkbox {
                    let BranchWarningKind::Known { default_branch } = kind else {
                        unreachable!("has_checkbox requires a known default branch");
                    };
                    let checkbox_state = if *focus == ConfirmNonDefaultBranchFocus::Checkbox {
                        CheckboxState::Focused
                    } else {
                        CheckboxState::Normal
                    };
                    let label = format!("Check out \"{default_branch}\" before adding");
                    let (rect, _) = self.render_overlay_checkbox(
                        frame,
                        checkbox_area,
                        &label,
                        *checkout_default,
                        checkbox_state,
                        None,
                    );
                    Some(OverlayCheckbox {
                        id: OverlayCheckboxId::NonDefaultBranchCheckoutDefault,
                        rect,
                    })
                } else {
                    None
                };

                // Both buttons share a single width derived from the longest
                // label that could appear in either slot. Including
                // "Check Out & Add" and "Add Anyway" in the calculation keeps
                // the layout stable when the user toggles the checkbox —
                // otherwise the buttons would resize mid-modal.
                let btn_width = shared_button_width(&["Cancel", "Add Anyway", "Check Out & Add"]);
                let gap = 2u16;
                let total = btn_width * 2 + gap;
                let left_offset = buttons_area.width.saturating_sub(total) / 2;

                let cancel_area = Rect {
                    x: buttons_area.x + left_offset,
                    y: buttons_area.y,
                    width: btn_width,
                    height: 3,
                };
                let add_area = Rect {
                    x: cancel_area.x + btn_width + gap,
                    y: buttons_area.y,
                    width: btn_width,
                    height: 3,
                };

                // Swap the confirm button label so the user sees exactly what
                // pressing it will do. When the checkbox is on and we know the
                // default branch, the action is a two-step (switch + add),
                // otherwise it's the original "Add Anyway" add-as-is.
                let add_label = if has_checkbox && *checkout_default {
                    "Check Out & Add"
                } else {
                    "Add Anyway"
                };

                Button::new("Cancel")
                    .kind(ButtonKind::Confirm)
                    .state(button_state_for(
                        ButtonPressedTarget::ConfirmNonDefaultBranchCancel,
                        self.pressed_button,
                        *focus == ConfirmNonDefaultBranchFocus::Cancel,
                        true,
                    ))
                    .render(frame, cancel_area, &self.theme);

                Button::new(add_label)
                    .kind(ButtonKind::Danger)
                    .state(button_state_for(
                        ButtonPressedTarget::ConfirmNonDefaultBranchAdd,
                        self.pressed_button,
                        *focus == ConfirmNonDefaultBranchFocus::Add,
                        true,
                    ))
                    .render(frame, add_area, &self.theme);

                self.overlay_layout.active = OverlayMouseLayout::ConfirmNonDefaultBranch {
                    cancel_button: cancel_area,
                    add_button: add_area,
                    checkbox: checkbox_rect,
                };
            }
            PromptState::ConfirmUseExistingBranch {
                branch_name,
                location,
                confirm_selected,
                ..
            } => {
                self.render_dim_overlay(frame);
                let area = centered_rect(60, 30, frame.area());
                self.clear_overlay_area(frame, area);
                let outer = self.themed_overlay_block("Branch Already Exists");
                let inner = outer.inner(area);
                outer.render(area, frame.buffer_mut());

                let [body_area, _, buttons_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Min(1),
                        Constraint::Length(1),
                        Constraint::Length(3),
                    ])
                    .areas(inner);

                let location_label = match location {
                    crate::git::BranchLocation::Local => "local",
                    crate::git::BranchLocation::Remote => "remote",
                };
                let mut lines = vec![Line::from("")];
                lines.push(Line::from(vec![
                    Span::raw(" A "),
                    Span::raw(location_label),
                    Span::raw(" branch named "),
                    Span::styled(
                        branch_name.as_str(),
                        Style::default().add_modifier(Modifier::BOLD),
                    ),
                ]));
                lines.push(Line::from(" already exists."));
                lines.push(Line::from(""));
                lines.push(Line::from(Span::styled(
                    " A new worktree will be created using this branch,",
                    Style::default().fg(self.theme.warning_fg),
                )));
                lines.push(Line::from(Span::styled(
                    " allowing you to continue working on it.",
                    Style::default().fg(self.theme.warning_fg),
                )));
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .render(body_area, frame.buffer_mut());

                let btn_width = 16u16;
                let gap = 2u16;
                let total = btn_width * 2 + gap;
                let left_offset = buttons_area.width.saturating_sub(total) / 2;

                let cancel_area = Rect {
                    x: buttons_area.x + left_offset,
                    y: buttons_area.y,
                    width: btn_width,
                    height: 3,
                };
                let use_area = Rect {
                    x: cancel_area.x + btn_width + gap,
                    y: buttons_area.y,
                    width: btn_width,
                    height: 3,
                };

                Button::new("Cancel")
                    .kind(ButtonKind::Confirm)
                    .state(button_state_for(
                        ButtonPressedTarget::ConfirmUseExistingBranchCancel,
                        self.pressed_button,
                        !confirm_selected,
                        true,
                    ))
                    .render(frame, cancel_area, &self.theme);

                // "Use Existing" reuses a branch that already exists — not
                // destructive, so it shares the Confirm kind with Cancel.
                Button::new("Use Existing")
                    .kind(ButtonKind::Confirm)
                    .state(button_state_for(
                        ButtonPressedTarget::ConfirmUseExistingBranchUse,
                        self.pressed_button,
                        *confirm_selected,
                        true,
                    ))
                    .render(frame, use_area, &self.theme);

                self.overlay_layout.active = OverlayMouseLayout::ConfirmUseExistingBranch {
                    cancel_button: cancel_area,
                    use_button: use_area,
                };
            }
            PromptState::PromoteStartingPoint {
                session_label,
                input,
                ..
            } => {
                self.render_dim_overlay(frame);
                let dialog_width = 68.min(frame.area().width.max(1));
                let area = centered_rect_exact(dialog_width, 12, frame.area());
                self.clear_overlay_area(frame, area);
                let outer = self.themed_overlay_block("Promote Starting Point to Project");
                let inner = outer.inner(area);
                outer.render(area, frame.buffer_mut());

                let [label_area, context_area, input_area, hint_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(1),
                        Constraint::Length(3),
                        Constraint::Length(3),
                        Constraint::Min(1),
                    ])
                    .areas(inner);

                Paragraph::new(Line::from(Span::styled(
                    format!(" Promote \"{session_label}\" into a new project."),
                    Style::default().fg(self.theme.input_label_fg),
                )))
                .render(label_area, frame.buffer_mut());
                Paragraph::new(vec![
                    Line::from(Span::styled(
                        " Destination path:",
                        Style::default().fg(self.theme.provider_label_fg),
                    )),
                    Line::from(Span::styled(
                        " Files are copied there, git is initialized, and the agent moves to a managed worktree.",
                        Style::default().fg(self.theme.hint_desc_fg),
                    )),
                    Line::from(Span::styled(
                        " The starting folder is kept as a backup for the cleanup workflow.",
                        Style::default().fg(self.theme.hint_desc_fg),
                    )),
                ])
                .wrap(Wrap { trim: false })
                .render(context_area, frame.buffer_mut());

                let display = if input.cursor < input.text.len() {
                    let (before, after) = input.text.split_at(input.cursor);
                    let (cursor_char, rest) = after.split_at(1);
                    Line::from(vec![
                        Span::raw(format!(" {before}")),
                        Span::styled(
                            cursor_char.to_string(),
                            Style::default()
                                .fg(self.theme.input_cursor_fg)
                                .bg(self.theme.input_cursor_bg),
                        ),
                        Span::raw(rest.to_string()),
                    ])
                } else {
                    Line::from(vec![
                        Span::raw(format!(" {}", input.text)),
                        Span::styled(
                            " ",
                            Style::default()
                                .fg(self.theme.input_cursor_fg)
                                .bg(self.theme.input_cursor_bg),
                        ),
                    ])
                };
                Paragraph::new(display)
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .border_set(border::ROUNDED)
                            .border_style(Style::default().fg(self.theme.overlay_border)),
                    )
                    .render(input_area, frame.buffer_mut());

                let confirm_key = self.bindings.label_for(Action::Confirm);
                let close_key = self.bindings.label_for(Action::CloseOverlay);
                let mut hints = vec![Span::raw(" ")];
                hints.extend(self.theme.key_badge_default(&confirm_key));
                hints.push(Span::styled(
                    " convert  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                hints.extend(self.theme.key_badge_default(&close_key));
                hints.push(Span::styled(
                    " cancel",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                Paragraph::new(Line::from(hints)).render(hint_area, frame.buffer_mut());
            }
            PromptState::PickStartingProject {
                session_label,
                projects,
                selected,
                filter,
                ..
            } => {
                self.render_dim_overlay(frame);
                let dialog_width = 72.min(frame.area().width.max(1));
                let available_height = frame.area().height.saturating_sub(2);
                let area =
                    centered_rect_exact(dialog_width, available_height.min(20), frame.area());
                self.clear_overlay_area(frame, area);
                let outer = self.themed_overlay_block("Attach Starting Point to Project");
                let inner = outer.inner(area);
                outer.render(area, frame.buffer_mut());

                let [label_area, filter_area, list_area, hint_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(2),
                        Constraint::Length(1),
                        Constraint::Min(3),
                        Constraint::Length(1),
                    ])
                    .areas(inner);

                Paragraph::new(vec![
                    Line::from(Span::styled(
                        format!(" Attach \"{session_label}\" to an existing project."),
                        Style::default().fg(self.theme.input_label_fg),
                    )),
                    Line::from(Span::styled(
                        " A fresh worktree is created, and starting files are copied into it.",
                        Style::default().fg(self.theme.hint_desc_fg),
                    )),
                ])
                .render(label_area, frame.buffer_mut());

                let filter_label = if filter.text.is_empty() {
                    " type to filter projects".to_string()
                } else {
                    format!(" filter: {}", filter.text)
                };
                Paragraph::new(Line::from(Span::styled(
                    filter_label,
                    Style::default().fg(self.theme.hint_dim_desc_fg),
                )))
                .render(filter_area, frame.buffer_mut());

                let matching = filtered_project_indices(projects, &filter.text);
                let rows = usize::from(list_area.height).max(1);
                let offset = selected.saturating_sub(rows.saturating_sub(1));
                let items = matching
                    .iter()
                    .skip(offset)
                    .take(rows)
                    .map(|index| {
                        let project = &projects[*index];
                        ListItem::new(Line::from(vec![
                            Span::styled(
                                project.name.clone(),
                                Style::default().fg(self.theme.text_fg),
                            ),
                            Span::styled(
                                format!("  {}", project.path),
                                Style::default().fg(self.theme.hint_dim_desc_fg),
                            ),
                        ]))
                    })
                    .collect::<Vec<_>>();
                let mut state = ListState::default().with_selected(
                    (!matching.is_empty()).then_some(selected.saturating_sub(offset)),
                );
                StatefulWidget::render(
                    List::new(items).highlight_style(self.theme.selection_style()),
                    list_area,
                    frame.buffer_mut(),
                    &mut state,
                );

                let confirm_key = self.bindings.label_for(Action::Confirm);
                let close_key = self.bindings.label_for(Action::CloseOverlay);
                let mut hints = vec![Span::raw(" ")];
                hints.extend(self.theme.key_badge_default(&confirm_key));
                hints.push(Span::styled(
                    " choose  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                hints.extend(self.theme.key_badge_default(&close_key));
                hints.push(Span::styled(
                    " cancel",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                Paragraph::new(Line::from(hints)).render(hint_area, frame.buffer_mut());
            }
            PromptState::RenameSession {
                input,
                rename_branch,
                ..
            } => {
                self.render_dim_overlay(frame);
                let checkbox = Checkbox::new("Also rename the git branch")
                    .checked(*rename_branch)
                    .state(CheckboxState::Normal);
                let dialog_width = 62.min(frame.area().width.max(1));
                let inner_width = dialog_width.saturating_sub(2);
                let checkbox_height = checkbox
                    .layout(
                        inner_width,
                        checkbox.marker_style(Style::default()),
                        checkbox.label_style(Style::default()),
                    )
                    .height
                    .saturating_add(1);
                let checkbox_spacing = 1;
                let area = centered_rect_exact(
                    dialog_width,
                    9 + checkbox_spacing + checkbox_height,
                    frame.area(),
                );
                self.clear_overlay_area(frame, area);

                let outer = self.themed_overlay_block("Rename Agent");
                let inner = outer.inner(area);
                outer.render(area, frame.buffer_mut());

                let [label_area, input_area, _, checkbox_area, hint_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(1),
                        Constraint::Length(3),
                        Constraint::Length(checkbox_spacing),
                        Constraint::Length(checkbox_height),
                        Constraint::Min(1),
                    ])
                    .areas(inner);

                Paragraph::new(Line::from(Span::styled(
                    " Enter a new name (empty to reset):",
                    Style::default().fg(self.theme.input_label_fg),
                )))
                .render(label_area, frame.buffer_mut());

                // Show the input with a cursor indicator.
                let display = if input.cursor < input.text.len() {
                    let (before, after) = input.text.split_at(input.cursor);
                    let (cursor_char, rest) = after.split_at(1);
                    Line::from(vec![
                        Span::raw(format!(" {before}")),
                        Span::styled(
                            cursor_char.to_string(),
                            Style::default()
                                .fg(self.theme.input_cursor_fg)
                                .bg(self.theme.input_cursor_bg),
                        ),
                        Span::raw(rest.to_string()),
                    ])
                } else {
                    Line::from(vec![
                        Span::raw(format!(" {}", input.text)),
                        Span::styled(
                            " ",
                            Style::default()
                                .fg(self.theme.input_cursor_fg)
                                .bg(self.theme.input_cursor_bg),
                        ),
                    ])
                };
                let input_block = Block::default()
                    .borders(Borders::ALL)
                    .border_set(border::ROUNDED)
                    .border_style(Style::default().fg(self.theme.overlay_border));
                let input_inner = input_block.inner(input_area);
                Paragraph::new(display)
                    .block(input_block)
                    .render(input_area, frame.buffer_mut());

                let (checkbox_rect, _) = self.render_overlay_checkbox(
                    frame,
                    checkbox_area,
                    "Also rename the git branch",
                    *rename_branch,
                    CheckboxState::Normal,
                    Some(Line::from(Span::styled(
                        format!(
                            "{}Open PRs will still reference the old branch name",
                            Checkbox::indent()
                        ),
                        Style::default().fg(self.theme.hint_desc_fg),
                    ))),
                );

                let confirm_key = self.bindings.label_for(Action::Confirm);
                let close_key = self.bindings.label_for(Action::CloseOverlay);
                let toggle_key = self.bindings.label_for(Action::ToggleSelection);
                let mut hints = vec![Span::raw(" ")];
                hints.extend(self.theme.key_badge_default(&confirm_key));
                hints.push(Span::styled(
                    " confirm  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                hints.extend(self.theme.key_badge_default(&toggle_key));
                hints.push(Span::styled(
                    " toggle  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                hints.extend(self.theme.key_badge_default(&close_key));
                hints.push(Span::styled(
                    " cancel",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                Paragraph::new(Line::from(hints)).render(hint_area, frame.buffer_mut());
                self.overlay_layout.active = OverlayMouseLayout::RenameSession {
                    input: input_inner,
                    checkbox: Some(OverlayCheckbox {
                        id: OverlayCheckboxId::RenameSessionBranch,
                        rect: checkbox_rect,
                    }),
                };
            }
            PromptState::EditMacros { .. } => {
                // Full rendering implemented in Task #5.
                self.render_edit_macros(frame);
            }
            PromptState::ResourceMonitor {
                rows,
                scroll_offset,
                selected_row,
                expanded,
                first_sample,
                ..
            } => {
                let rows = rows.clone();
                let scroll_offset = *scroll_offset;
                let selected_row = *selected_row;
                let expanded = expanded.clone();
                let first_sample = *first_sample;
                self.render_resource_monitor(
                    frame,
                    &rows,
                    scroll_offset,
                    selected_row,
                    &expanded,
                    first_sample,
                );
            }
            PromptState::DebugInput {
                lines,
                scroll_offset,
            } => {
                self.render_dim_overlay(frame);
                let popup = centered_rect(80, 70, frame.area());
                self.clear_overlay_area(frame, popup);

                // Split: content area + 1-line footer hint.
                let chunks =
                    Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(popup);
                let content_area = chunks[0];
                let hint_area = chunks[1];

                let block = Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(self.theme.overlay_border))
                    .title(" Input Debugger ")
                    .title_style(
                        Style::default()
                            .fg(self.theme.help_section_header_fg)
                            .add_modifier(Modifier::BOLD),
                    );
                let inner = block.inner(content_area);
                block.render(content_area, frame.buffer_mut());

                // Compute the visible window.
                let visible_h = inner.height as usize;
                let total = lines.len();
                let max_offset = total.saturating_sub(visible_h);
                let offset = (*scroll_offset as usize).min(max_offset);

                // When scroll_offset exceeds max (auto-scroll sentinel), pin to bottom.
                let start = if *scroll_offset as usize >= total {
                    max_offset
                } else {
                    offset
                };

                let visible: Vec<Line> =
                    lines.iter().skip(start).take(visible_h).cloned().collect();

                let paragraph = Paragraph::new(visible);
                paragraph.render(inner, frame.buffer_mut());

                // Footer hint.
                let hint = Line::from(vec![
                    Span::styled("Esc", Style::default().add_modifier(Modifier::BOLD)),
                    Span::raw(" close  "),
                    Span::styled("Scroll", Style::default().add_modifier(Modifier::BOLD)),
                    Span::raw(" navigate"),
                ]);
                let hint_para = Paragraph::new(hint)
                    .alignment(ratatui::layout::Alignment::Center)
                    .style(
                        Style::default()
                            .fg(self.theme.hint_desc_fg)
                            .add_modifier(Modifier::DIM),
                    );
                hint_para.render(hint_area, frame.buffer_mut());
            }
            PromptState::NameNewAgent {
                request,
                input,
                role,
                randomize_name,
                focus,
                ..
            } => {
                self.render_dim_overlay(frame);
                // A starting agent is always an orchestrator. The checkbox is
                // only meaningful for project agents, where a worker is a valid
                // choice.
                let show_orchestrator_checkbox =
                    !matches!(request, CreateAgentRequest::Starting { .. });
                let orchestrator_checkbox = Checkbox::new("Orchestrator (coordinate only)")
                    .checked(role.is_orchestrator())
                    .state(if *focus == NameNewAgentFocus::OrchestratorCheckbox {
                        CheckboxState::Focused
                    } else {
                        CheckboxState::Normal
                    });
                let randomize_checkbox = Checkbox::new("Use randomized pet name")
                    .checked(*randomize_name)
                    .state(if *focus == NameNewAgentFocus::RandomizedNameCheckbox {
                        CheckboxState::Focused
                    } else {
                        CheckboxState::Normal
                    });
                let dialog_width = 60.min(frame.area().width.max(1));
                let inner_width = dialog_width.saturating_sub(2);
                let orchestrator_checkbox_height = if show_orchestrator_checkbox {
                    orchestrator_checkbox
                        .layout(
                            inner_width,
                            orchestrator_checkbox.marker_style(Style::default()),
                            orchestrator_checkbox.label_style(Style::default()),
                        )
                        .height
                        .saturating_add(1)
                } else {
                    0
                };
                let orchestrator_checkbox_spacing = if show_orchestrator_checkbox { 1 } else { 0 };
                let randomize_checkbox_height = randomize_checkbox
                    .layout(
                        inner_width,
                        randomize_checkbox.marker_style(Style::default()),
                        randomize_checkbox.label_style(Style::default()),
                    )
                    .height
                    .saturating_add(1);
                let checkbox_spacing = 1;
                let footer_spacing = 1;
                let context_line = match request {
                    CreateAgentRequest::Starting { .. } => Some(
                        " Starts a coordinate-only orchestrator in its own starting folder. It has no repository; use it for cross-repo work, system troubleshooting, or exploring an idea."
                            .to_string(),
                    ),
                    CreateAgentRequest::ExistingManagedWorktree { worktree_path, .. } => {
                        Some(format!(
                            " This starts a fresh agent session in {}.",
                            worktree_path.display()
                        ))
                    }
                    CreateAgentRequest::ForkExternalWorktree {
                        source_worktree_path,
                        ..
                    } => Some(format!(
                        " External worktree will be copied into a fresh managed yvo worktree: {}.",
                        source_worktree_path.display()
                    )),
                    _ => None,
                };
                let context_height = u16::from(context_line.is_some());
                let area = centered_rect_exact(
                    dialog_width,
                    10 + context_height
                        + orchestrator_checkbox_height
                        + orchestrator_checkbox_spacing
                        + randomize_checkbox_height
                        + footer_spacing,
                    frame.area(),
                );
                self.clear_overlay_area(frame, area);

                let title = if matches!(request, CreateAgentRequest::Starting { .. }) {
                    "Start a Mission"
                } else {
                    "Name New Agent"
                };
                let outer = self.themed_overlay_block(title);
                let inner = outer.inner(area);
                outer.render(area, frame.buffer_mut());

                let [
                    label_area,
                    context_area,
                    input_area,
                    _,
                    orchestrator_checkbox_area,
                    _,
                    randomize_checkbox_area,
                    _,
                    hint_area,
                ] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(1),
                        Constraint::Length(context_height),
                        Constraint::Length(3),
                        Constraint::Length(orchestrator_checkbox_spacing),
                        Constraint::Length(orchestrator_checkbox_height),
                        Constraint::Length(checkbox_spacing),
                        Constraint::Length(randomize_checkbox_height),
                        Constraint::Length(footer_spacing),
                        Constraint::Min(1),
                    ])
                    .areas(inner);

                let label = match request {
                    CreateAgentRequest::ExistingManagedWorktree { .. } => {
                        " Enter a display name for the new agent:"
                    }
                    CreateAgentRequest::Starting { .. } => {
                        " Name this starting point (used as folder name):"
                    }
                    _ => " Enter a name for the new agent (used as branch name):",
                };
                Paragraph::new(Line::from(Span::styled(
                    label,
                    Style::default().fg(self.theme.input_label_fg),
                )))
                .render(label_area, frame.buffer_mut());
                if let Some(context_line) = context_line {
                    Paragraph::new(Line::from(Span::styled(
                        git::ellipsize_middle(&context_line, inner.width as usize),
                        Style::default().fg(self.theme.hint_desc_fg),
                    )))
                    .render(context_area, frame.buffer_mut());
                }

                // Input field with cursor indicator.
                let display = if input.cursor < input.text.len() {
                    let (before, after) = input.text.split_at(input.cursor);
                    let (cursor_char, rest) = after.split_at(1);
                    Line::from(vec![
                        Span::raw(format!(" {before}")),
                        Span::styled(
                            cursor_char.to_string(),
                            Style::default()
                                .fg(self.theme.input_cursor_fg)
                                .bg(self.theme.input_cursor_bg),
                        ),
                        Span::raw(rest.to_string()),
                    ])
                } else {
                    Line::from(vec![
                        Span::raw(format!(" {}", input.text)),
                        Span::styled(
                            " ",
                            Style::default()
                                .fg(self.theme.input_cursor_fg)
                                .bg(self.theme.input_cursor_bg),
                        ),
                    ])
                };
                let input_block = Block::default()
                    .borders(Borders::ALL)
                    .border_set(border::ROUNDED)
                    .border_style(Style::default().fg(self.theme.overlay_border));
                let input_inner = input_block.inner(input_area);
                Paragraph::new(display)
                    .block(input_block)
                    .render(input_area, frame.buffer_mut());

                let mut orchestrator_checkbox_rect = None;
                if show_orchestrator_checkbox {
                    let (rect, _) = self.render_overlay_checkbox(
                        frame,
                        orchestrator_checkbox_area,
                        "Orchestrator (coordinate only)",
                        role.is_orchestrator(),
                        if *focus == NameNewAgentFocus::OrchestratorCheckbox {
                            CheckboxState::Focused
                        } else {
                            CheckboxState::Normal
                        },
                        Some(Line::from(Span::styled(
                            format!(
                                "{}Do not edit this worktree; delegate every change",
                                Checkbox::indent()
                            ),
                            Style::default().fg(self.theme.hint_desc_fg),
                        ))),
                    );
                    orchestrator_checkbox_rect = Some(OverlayCheckbox {
                        id: OverlayCheckboxId::NameNewAgentOrchestrator,
                        rect,
                    });
                }

                let (randomized_name_checkbox_rect, _) = self.render_overlay_checkbox(
                    frame,
                    randomize_checkbox_area,
                    "Use randomized pet name",
                    *randomize_name,
                    if *focus == NameNewAgentFocus::RandomizedNameCheckbox {
                        CheckboxState::Focused
                    } else {
                        CheckboxState::Normal
                    },
                    Some(Line::from(Span::styled(
                        format!(
                            "{}Fills this prompt with a fresh pet-tool name",
                            Checkbox::indent()
                        ),
                        Style::default().fg(self.theme.hint_desc_fg),
                    ))),
                );

                let confirm_key = self.bindings.label_for(Action::Confirm);
                let close_key = self.bindings.label_for(Action::CloseOverlay);
                let toggle_key = self.bindings.label_for(Action::ToggleSelection);
                let mut hints = vec![Span::raw(" ")];
                hints.extend(self.theme.key_badge_default(&confirm_key));
                hints.push(Span::styled(
                    " confirm  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                hints.extend(self.theme.key_badge_default(&toggle_key));
                hints.push(Span::styled(
                    " focus  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                hints.push(Span::styled(
                    "Space toggle  ",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                hints.extend(self.theme.key_badge_default(&close_key));
                hints.push(Span::styled(
                    " cancel",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                Paragraph::new(Line::from(hints)).render(hint_area, frame.buffer_mut());
                self.overlay_layout.active = OverlayMouseLayout::NameNewAgent {
                    input: input_inner,
                    orchestrator_checkbox: orchestrator_checkbox_rect,
                    checkbox: Some(OverlayCheckbox {
                        id: OverlayCheckboxId::NameNewAgentRandomizedPetName,
                        rect: randomized_name_checkbox_rect,
                    }),
                };
            }
            PromptState::PullRequestInput {
                project,
                input,
                purpose,
            } => {
                self.render_dim_overlay(frame);
                let area = centered_rect_exact(64, 8, frame.area());
                self.clear_overlay_area(frame, area);
                let (title, prompt_label, action_label) = match purpose {
                    PullRequestPromptPurpose::NewAgent => (
                        "Create Agent From PR",
                        " Paste a GitHub PR URL or enter a PR number:",
                        " resolve  ",
                    ),
                    PullRequestPromptPurpose::LinkStackParent { .. } => (
                        "Link PR Stack Parent",
                        " Enter the parent PR URL or number:",
                        " link  ",
                    ),
                };

                let outer = self.themed_overlay_block(title);
                let inner = outer.inner(area);
                outer.render(area, frame.buffer_mut());

                let [label_area, input_area, hint_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(2),
                        Constraint::Length(3),
                        Constraint::Min(1),
                    ])
                    .areas(inner);

                Paragraph::new(vec![
                    Line::from(Span::styled(
                        format!(" Project: {}", project.name),
                        Style::default().fg(self.theme.input_label_fg),
                    )),
                    Line::from(Span::styled(
                        prompt_label,
                        Style::default().fg(self.theme.input_label_fg),
                    )),
                ])
                .render(label_area, frame.buffer_mut());

                let display = if input.cursor < input.text.len() {
                    let (before, after) = input.text.split_at(input.cursor);
                    let (cursor_char, rest) = after.split_at(1);
                    Line::from(vec![
                        Span::raw(format!(" {before}")),
                        Span::styled(
                            cursor_char.to_string(),
                            Style::default()
                                .fg(self.theme.input_cursor_fg)
                                .bg(self.theme.input_cursor_bg),
                        ),
                        Span::raw(rest.to_string()),
                    ])
                } else {
                    Line::from(vec![
                        Span::raw(format!(" {}", input.text)),
                        Span::styled(
                            " ",
                            Style::default()
                                .fg(self.theme.input_cursor_fg)
                                .bg(self.theme.input_cursor_bg),
                        ),
                    ])
                };
                let input_block = Block::default()
                    .borders(Borders::ALL)
                    .border_set(border::ROUNDED)
                    .border_style(Style::default().fg(self.theme.overlay_border));
                Paragraph::new(display)
                    .block(input_block)
                    .render(input_area, frame.buffer_mut());

                let confirm_key = self.bindings.label_for(Action::Confirm);
                let close_key = self.bindings.label_for(Action::CloseOverlay);
                let mut hints = vec![Span::raw(" ")];
                hints.extend(self.theme.key_badge_default(&confirm_key));
                hints.push(Span::styled(
                    action_label,
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                hints.extend(self.theme.key_badge_default(&close_key));
                hints.push(Span::styled(
                    " cancel",
                    Style::default().fg(self.theme.hint_desc_fg),
                ));
                Paragraph::new(Line::from(hints)).render(hint_area, frame.buffer_mut());
                self.overlay_layout.active = OverlayMouseLayout::None;
            }
            PromptState::None => {}
        }
    }

    fn render_edit_macros(&mut self, frame: &mut Frame) {
        use super::MacroEditStage;

        // Pre-compute the popup layout so we can set the display width for
        // soft-wrapping before taking the immutable borrow on self.prompt.
        let popup = centered_rect_exact(80, 24, frame.area());
        {
            // Temporarily borrow prompt mutably to set the text input's
            // viewport to match the available inner area after all borders,
            // labels, and hint rows have been removed.
            if let PromptState::EditMacros {
                editing: Some(edit_state),
                ..
            } = &mut self.prompt
                && edit_state.stage == MacroEditStage::Text
            {
                sync_macro_text_input_layout(&mut edit_state.text_input, popup);
            }
        }

        let PromptState::EditMacros {
            entries,
            selected,
            editing,
            pending_delete,
        } = &self.prompt
        else {
            return;
        };

        self.render_dim_overlay(frame);
        self.clear_overlay_area(frame, popup);

        if let Some(edit_state) = editing {
            // ── Edit view ──
            let title = match &edit_state.id {
                Some(name) => format!("Edit Macro — {name}"),
                None => "New Macro".to_string(),
            };
            let outer = self.themed_overlay_block(&title);
            let inner = outer.inner(popup);
            outer.render(popup, frame.buffer_mut());

            match edit_state.stage {
                MacroEditStage::Name => {
                    let [
                        name_label_area,
                        name_input_area,
                        _,
                        surface_area,
                        submit_area,
                        focus_area,
                        ask_area,
                        _,
                        hint_area,
                    ] = Layout::default()
                        .direction(Direction::Vertical)
                        .constraints([
                            Constraint::Length(1),
                            Constraint::Length(3),
                            Constraint::Length(1),
                            Constraint::Length(1),
                            Constraint::Length(1),
                            Constraint::Length(1),
                            Constraint::Length(1),
                            Constraint::Min(1),
                            Constraint::Length(2),
                        ])
                        .areas(inner);

                    Paragraph::new(Line::from(Span::styled(
                        " Name (identifies this macro):",
                        Style::default().fg(self.theme.input_label_fg),
                    )))
                    .render(name_label_area, frame.buffer_mut());

                    self.render_single_line_input(&edit_state.name_input, name_input_area, frame);

                    // Destination radio buttons
                    let current = edit_state.surface;
                    let options = [
                        (MacroSurface::Agent, "Agent"),
                        (MacroSurface::Terminal, "Terminal"),
                        (MacroSurface::Both, "Active pane"),
                        (MacroSurface::Starting, "Starting Point"),
                    ];
                    let mut radio_spans: Vec<Span> = vec![Span::styled(
                        " Target:   ",
                        Style::default().fg(self.theme.input_label_fg),
                    )];
                    for (i, (variant, label)) in options.iter().enumerate() {
                        if i > 0 {
                            radio_spans.push(Span::styled("    ", Style::default()));
                        }
                        let bullet = if *variant == current { "● " } else { "○ " };
                        let style = if *variant == current {
                            Style::default().fg(self.theme.input_label_fg)
                        } else {
                            Style::default().fg(self.theme.hint_desc_fg)
                        };
                        radio_spans.push(Span::styled(bullet, style));
                        radio_spans.push(Span::styled(*label, style));
                    }
                    Paragraph::new(Line::from(radio_spans))
                        .render(surface_area, frame.buffer_mut());

                    let submit_marker = if edit_state.submit { "[x]" } else { "[ ]" };
                    let submit_style = if edit_state.submit {
                        Style::default().fg(self.theme.status_busy_fg)
                    } else {
                        Style::default().fg(self.theme.hint_desc_fg)
                    };
                    Paragraph::new(Line::from(vec![
                        Span::styled(
                            " Enter after sending: ",
                            Style::default().fg(self.theme.input_label_fg),
                        ),
                        Span::styled(submit_marker, submit_style),
                    ]))
                    .render(submit_area, frame.buffer_mut());

                    let focus_on_launch = edit_state
                        .focus_on_launch
                        .unwrap_or(self.config.ui.macro_focus_on_launch);
                    let focus_marker = if focus_on_launch { "[x]" } else { "[ ]" };
                    let focus_style = if focus_on_launch {
                        Style::default().fg(self.theme.status_busy_fg)
                    } else {
                        Style::default().fg(self.theme.hint_desc_fg)
                    };
                    Paragraph::new(Line::from(vec![
                        Span::styled(
                            " Focus on launch: ",
                            Style::default().fg(self.theme.input_label_fg),
                        ),
                        Span::styled(focus_marker, focus_style),
                        Span::styled(
                            "  Overrides global macro_focus_on_launch",
                            Style::default().fg(self.theme.hint_dim_desc_fg),
                        ),
                    ]))
                    .render(focus_area, frame.buffer_mut());

                    let ask_enabled = edit_state.surface == MacroSurface::Starting;
                    let ask_marker = if ask_enabled && edit_state.ask_name {
                        "[x]"
                    } else {
                        "[ ]"
                    };
                    let ask_style = if ask_enabled && edit_state.ask_name {
                        Style::default().fg(self.theme.status_busy_fg)
                    } else {
                        Style::default().fg(self.theme.hint_desc_fg)
                    };
                    let ask_label_style = if ask_enabled {
                        Style::default().fg(self.theme.input_label_fg)
                    } else {
                        Style::default().fg(self.theme.hint_dim_desc_fg)
                    };
                    Paragraph::new(Line::from(vec![
                        Span::styled(" Ask for agent name: ", ask_label_style),
                        Span::styled(ask_marker, ask_style),
                        Span::styled(
                            "  Starting Point target only",
                            Style::default().fg(self.theme.hint_dim_desc_fg),
                        ),
                    ]))
                    .render(ask_area, frame.buffer_mut());

                    let hints_line_1 = self.edit_macro_hints(&[
                        ("Enter", "next"),
                        ("Tab/Shift-Tab", "target"),
                        ("Esc", "cancel"),
                    ]);
                    let hints_line_2 = self.edit_macro_hints(&[
                        ("Ctrl-R", "auto-Enter"),
                        ("Ctrl-F", "focus"),
                        ("Ctrl-A", "ask name"),
                    ]);
                    Paragraph::new(vec![Line::from(hints_line_1), Line::from(hints_line_2)])
                        .render(hint_area, frame.buffer_mut());
                }
                MacroEditStage::Description => {
                    let [
                        label_area,
                        input_area,
                        help_area,
                        summary_area,
                        _,
                        hint_area,
                    ] = Layout::default()
                        .direction(Direction::Vertical)
                        .constraints([
                            Constraint::Length(1),
                            Constraint::Length(3),
                            Constraint::Length(1),
                            Constraint::Length(1),
                            Constraint::Min(1),
                            Constraint::Length(1),
                        ])
                        .areas(inner);

                    Paragraph::new(Line::from(Span::styled(
                        " Description (optional, shown in the macro list):",
                        Style::default().fg(self.theme.input_label_fg),
                    )))
                    .render(label_area, frame.buffer_mut());

                    self.render_single_line_input(&edit_state.description_input, input_area, frame);

                    Paragraph::new(Line::from(Span::styled(
                        " Keep it short. This is what the macro bar shows so you can pick the right one.",
                        Style::default().fg(self.theme.hint_dim_desc_fg),
                    )))
                    .render(help_area, frame.buffer_mut());

                    let submit_marker = if edit_state.submit { "[x]" } else { "[ ]" };
                    let submit_style = if edit_state.submit {
                        Style::default().fg(self.theme.status_busy_fg)
                    } else {
                        Style::default().fg(self.theme.hint_desc_fg)
                    };
                    Paragraph::new(Line::from(vec![
                        Span::styled(" Target: ", Style::default().fg(self.theme.input_label_fg)),
                        Span::styled(
                            edit_state.surface.short_label(),
                            Style::default().fg(self.theme.hint_desc_fg),
                        ),
                        Span::styled(
                            "    Enter after sending: ",
                            Style::default().fg(self.theme.input_label_fg),
                        ),
                        Span::styled(submit_marker, submit_style),
                    ]))
                    .render(summary_area, frame.buffer_mut());

                    let hints = self.edit_macro_hints(&[
                        ("Enter", "next"),
                        ("Ctrl-R", "auto-Enter"),
                        ("Esc", "back"),
                    ]);
                    Paragraph::new(Line::from(hints)).render(hint_area, frame.buffer_mut());
                }
                MacroEditStage::Text => {
                    let [label_area, bordered_area, submit_area, hint_area] = Layout::default()
                        .direction(Direction::Vertical)
                        .constraints([
                            Constraint::Length(1),
                            Constraint::Min(3),
                            Constraint::Length(1),
                            Constraint::Length(1),
                        ])
                        .areas(inner);

                    let surface_desc = match edit_state.surface {
                        MacroSurface::Agent => "agent",
                        MacroSurface::Terminal => "terminal",
                        MacroSurface::Both => "active pane",
                        MacroSurface::Starting => "Starting Point",
                    };
                    Paragraph::new(Line::from(Span::styled(
                        format!(" Text for the {surface_desc} macro:"),
                        Style::default().fg(self.theme.input_label_fg),
                    )))
                    .render(label_area, frame.buffer_mut());

                    // Draw border around the text area; pass inner rect to renderer.
                    let block = Block::default()
                        .borders(Borders::ALL)
                        .border_set(border::ROUNDED)
                        .border_style(Style::default().fg(self.theme.overlay_border));
                    let text_inner = block.inner(bordered_area);
                    block.render(bordered_area, frame.buffer_mut());

                    self.render_multiline_input(&edit_state.text_input, text_inner, frame);

                    let submit_marker = if edit_state.submit { "[x]" } else { "[ ]" };
                    let submit_style = if edit_state.submit {
                        Style::default().fg(self.theme.status_busy_fg)
                    } else {
                        Style::default().fg(self.theme.hint_desc_fg)
                    };
                    Paragraph::new(Line::from(vec![
                        Span::styled(
                            " Enter after sending: ",
                            Style::default().fg(self.theme.input_label_fg),
                        ),
                        Span::styled(submit_marker, submit_style),
                    ]))
                    .render(submit_area, frame.buffer_mut());

                    let hints = self.edit_macro_hints(&[
                        ("Enter", "newline"),
                        ("Ctrl-R", "auto-Enter"),
                        ("Esc", "save & close"),
                    ]);
                    Paragraph::new(Line::from(hints)).render(hint_area, frame.buffer_mut());
                }
            }
        } else {
            // ── List view ──
            let title = format!(" Text Macros · {} ", entries.len());
            let outer = self.themed_overlay_block(&title);
            let inner = outer.inner(popup);
            outer.render(popup, frame.buffer_mut());

            if entries.is_empty() {
                let [msg_area, _, hint_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(2),
                        Constraint::Min(1),
                        Constraint::Length(1),
                    ])
                    .areas(inner);

                Paragraph::new(vec![
                    Line::from(""),
                    Line::from(Span::styled(
                        " No macros defined. Press n to create one.",
                        Style::default().fg(self.theme.hint_desc_fg),
                    )),
                ])
                .render(msg_area, frame.buffer_mut());

                let hints = self.edit_macro_hints(&[("n", "new"), ("Esc", "close")]);
                Paragraph::new(Line::from(hints)).render(hint_area, frame.buffer_mut());
            } else {
                let [header_area, list_area, hint_area] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(1),
                        Constraint::Min(1),
                        Constraint::Length(1),
                    ])
                    .areas(inner);

                let name_col = entries
                    .iter()
                    .map(|entry| display_width(&entry.name))
                    .max()
                    .unwrap_or(0)
                    .min(24);
                let prefix_width = 1 + name_col + 2 + MACRO_TARGET_COL;
                let description_width = (list_area.width as usize).saturating_sub(prefix_width);

                let header = Line::from(vec![
                    Span::styled(
                        format!(" {}", pad_to_display_width("Name", name_col)),
                        Style::default()
                            .fg(self.theme.hint_dim_desc_fg)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("  ", Style::default()),
                    Span::styled(
                        pad_to_display_width("Target", MACRO_TARGET_COL),
                        Style::default()
                            .fg(self.theme.hint_dim_key_fg)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        truncate_to_width("Description", description_width),
                        Style::default()
                            .fg(self.theme.hint_dim_desc_fg)
                            .add_modifier(Modifier::BOLD),
                    ),
                ]);
                Paragraph::new(header).render(header_area, frame.buffer_mut());

                let items: Vec<ListItem> = entries
                    .iter()
                    .map(|entry| {
                        let name = pad_to_display_width(&entry.name, name_col);
                        let target = macro_target_cell(entry.surface, entry.submit);
                        let description = macro_description_line(&entry.description, &entry.text);
                        let has_description = !entry.description.trim().is_empty();
                        let mut spans = vec![
                            Span::styled(
                                format!(" {name}"),
                                Style::default()
                                    .fg(self.theme.input_label_fg)
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::styled("  ", Style::default()),
                            Span::styled(target, Style::default().fg(self.theme.hint_key_fg)),
                        ];
                        if description_width > 0 {
                            let style = if has_description {
                                Style::default().fg(self.theme.hint_desc_fg)
                            } else {
                                Style::default().fg(self.theme.hint_dim_desc_fg)
                            };
                            spans.push(Span::styled(
                                truncate_to_width(&description, description_width),
                                style,
                            ));
                        }
                        // Every row is two lines tall, including the last, so
                        // the selection highlight has the same height
                        // everywhere.
                        ListItem::new(vec![Line::from(spans), Line::from("")])
                    })
                    .collect();

                let list = List::new(items)
                    .highlight_style(self.theme.selection_style())
                    .highlight_symbol("");
                let mut state = ratatui::widgets::ListState::default();
                state.select(Some(*selected));
                ratatui::prelude::StatefulWidget::render(
                    list,
                    list_area,
                    frame.buffer_mut(),
                    &mut state,
                );

                let hints = self.edit_macro_hints(&[
                    ("Enter", "edit"),
                    ("n", "new"),
                    ("d", "delete"),
                    ("Esc", "close"),
                ]);
                Paragraph::new(Line::from(hints)).render(hint_area, frame.buffer_mut());
            }
        }

        let pending_delete_snapshot = pending_delete
            .as_ref()
            .map(|p| (p.name.clone(), p.confirm_selected));
        if let Some((name, confirm_selected)) = pending_delete_snapshot {
            self.render_confirm_delete_macro(frame, &name, confirm_selected);
        }
    }

    fn render_confirm_delete_macro(
        &mut self,
        frame: &mut Frame,
        name: &str,
        confirm_selected: bool,
    ) {
        self.render_dim_overlay(frame);
        let area = centered_rect(56, 30, frame.area());
        self.clear_overlay_area(frame, area);
        let outer = self.themed_overlay_block("Delete Macro");
        let inner = outer.inner(area);
        outer.render(area, frame.buffer_mut());

        let [body_area, _, buttons_area] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(1),
                Constraint::Length(1),
                Constraint::Length(3),
            ])
            .areas(inner);

        let lines = vec![
            Line::from(""),
            Line::from(vec![
                Span::raw(" Are you sure you want to delete "),
                Span::styled(name, Style::default().add_modifier(Modifier::BOLD)),
                Span::raw("?"),
            ]),
            Line::from(""),
        ];
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .render(body_area, frame.buffer_mut());

        let btn_width = 16u16;
        let gap = 2u16;
        let total = btn_width * 2 + gap;
        let left_offset = buttons_area.width.saturating_sub(total) / 2;

        let cancel_area = Rect {
            x: buttons_area.x + left_offset,
            y: buttons_area.y,
            width: btn_width,
            height: 3,
        };
        let delete_area = Rect {
            x: cancel_area.x + btn_width + gap,
            y: buttons_area.y,
            width: btn_width,
            height: 3,
        };

        Button::new("Cancel")
            .kind(ButtonKind::Confirm)
            .state(button_state_for(
                ButtonPressedTarget::ConfirmDeleteMacroCancel,
                self.pressed_button,
                !confirm_selected,
                true,
            ))
            .render(frame, cancel_area, &self.theme);

        Button::new("Delete")
            .kind(ButtonKind::Danger)
            .state(button_state_for(
                ButtonPressedTarget::ConfirmDeleteMacroConfirm,
                self.pressed_button,
                confirm_selected,
                true,
            ))
            .render(frame, delete_area, &self.theme);

        self.overlay_layout.active = OverlayMouseLayout::ConfirmDeleteMacro {
            cancel_button: cancel_area,
            delete_button: delete_area,
        };
    }

    /// Render a single-line TextInput with cursor in a bordered box.
    /// Uses the terminal's hardware cursor for a blinking caret.
    fn render_single_line_input(&self, input: &TextInput, area: Rect, frame: &mut Frame) {
        let display = Line::from(Span::raw(format!(" {}", input.text)));
        let block = Block::default()
            .borders(Borders::ALL)
            .border_set(border::ROUNDED)
            .border_style(Style::default().fg(self.theme.overlay_border));
        let inner = block.inner(area);
        Paragraph::new(display)
            .block(block)
            .render(area, frame.buffer_mut());

        // Position the hardware cursor (blinking caret).
        // Cursor column in chars + 1 for the leading space padding.
        let cursor_col = input.text[..input.cursor.min(input.text.len())]
            .chars()
            .count();
        let cx = inner.x + cursor_col as u16 + 1;
        let cy = inner.y;
        if cx < inner.x + inner.width && cy < inner.y + inner.height {
            frame.set_cursor_position((cx, cy));
        }
    }

    /// Render a multiline TextInput into the given area.
    ///
    /// The caller is responsible for drawing any border — this method renders
    /// text directly into `area`. Uses the terminal's hardware cursor for a
    /// blinking caret.
    fn render_multiline_input(&self, input: &TextInput, area: Rect, frame: &mut Frame) {
        let visible = input.visible_lines();
        let (cursor_row, cursor_col) = input.cursor_display_position();

        for (i, line_text) in visible.iter().enumerate() {
            if i >= area.height as usize {
                break;
            }
            let y = area.y + i as u16;
            let line_area = Rect::new(area.x, y, area.width, 1);
            let line = Line::from(Span::raw(format!(" {line_text}")));
            Paragraph::new(line).render(line_area, frame.buffer_mut());
        }

        // Position the hardware cursor (blinking caret).
        // +1 for the leading space padding on each line.
        let cx = area.x + cursor_col as u16 + 1;
        let cy = area.y + cursor_row as u16;
        if cx < area.x + area.width && cy < area.y + area.height {
            frame.set_cursor_position((cx, cy));
        }
    }

    /// Build hint spans from alternating key/description pairs.
    /// Each pair is (key_label, description). Spans are fully owned.
    fn edit_macro_hints(&self, pairs: &[(&str, &str)]) -> Vec<Span<'static>> {
        let mut spans = vec![Span::raw(" ")];
        for (key, desc) in pairs {
            // key_badge ties lifetime to &str, so we convert to owned spans.
            let badge = self.theme.key_badge_default(key);
            spans.extend(
                badge
                    .into_iter()
                    .map(|s| Span::styled(s.content.to_string(), s.style)),
            );
            spans.push(Span::styled(
                format!(" {desc}  "),
                Style::default().fg(self.theme.hint_desc_fg),
            ));
        }
        spans
    }

    fn render_overlay(&mut self, frame: &mut Frame) {
        if self.macro_bar.is_some() {
            self.render_macro_bar(frame);
            return;
        }
        match self.fullscreen_overlay {
            FullscreenOverlay::Agent => {
                self.render_fullscreen_agent(frame);
                return;
            }
            FullscreenOverlay::Terminal => {
                self.render_fullscreen_terminal(frame);
                return;
            }
            FullscreenOverlay::StartupLog => {
                self.render_fullscreen_startup_log(frame);
                return;
            }
            FullscreenOverlay::None => {}
        }
        if !matches!(self.prompt, PromptState::None) {
            self.render_prompt(frame);
            return;
        }
        if self.help_scroll.is_some() {
            self.render_help(frame);
        }
    }

    fn render_fullscreen_agent(&mut self, frame: &mut Frame) {
        self.render_dim_overlay(frame);
        let area = centered_rect(96, 94, frame.area());
        Clear.render(area, frame.buffer_mut());
        // Clear leaves cells at Color::Reset (terminal default). Repaint
        // with app_bg so the fullscreen agent surface — borders, the
        // loading card area, the gap above the hint bar — tracks the
        // active theme instead of falling through to the user's terminal
        // default.
        frame
            .buffer_mut()
            .set_style(area, Style::default().bg(self.theme.app_bg));
        let title = match self.selected_session() {
            Some(session) => {
                let provider = capitalize(self.running_provider_for(session).as_str());
                let name = session.display_name();
                let pr_suffix = self
                    .pr_statuses
                    .get(&session.id)
                    .map(|pr| format!(" · {}#{}", pr.owner_repo, pr.number))
                    .unwrap_or_default();
                format!(" {provider} agent · {name}{pr_suffix} ")
            }
            None => " Agent ".to_string(),
        };
        let saved = self.session_surface;
        self.session_surface = SessionSurface::Agent;
        self.render_agent_terminal(frame, area, &title, true);
        self.session_surface = saved;
    }

    fn render_fullscreen_terminal(&mut self, frame: &mut Frame) {
        self.render_dim_overlay(frame);
        let area = centered_rect(96, 94, frame.area());
        Clear.render(area, frame.buffer_mut());
        // Same reasoning as render_fullscreen_agent — fill with app_bg so
        // the fullscreen terminal surface follows the active theme.
        frame
            .buffer_mut()
            .set_style(area, Style::default().bg(self.theme.app_bg));
        let saved = self.session_surface;
        self.session_surface = SessionSurface::Terminal;
        self.render_agent_terminal(frame, area, " Terminal ", true);
        self.session_surface = saved;
    }

    fn render_fullscreen_startup_log(&mut self, frame: &mut Frame) {
        self.render_dim_overlay(frame);
        let area = centered_rect(96, 94, frame.area());
        Clear.render(area, frame.buffer_mut());
        frame
            .buffer_mut()
            .set_style(area, Style::default().bg(self.theme.app_bg));

        let title = self
            .startup_log_viewer
            .as_ref()
            .map(|viewer| {
                format!(
                    " Startup command log · {} · {} ",
                    viewer.scope_label, viewer.display_name
                )
            })
            .unwrap_or_else(|| " Startup command log ".to_string());
        let outer_block = self.themed_block(&title, true);
        let inner = outer_block.inner(area);
        outer_block.render(area, frame.buffer_mut());
        if inner.height < 2 || inner.width < 4 {
            return;
        }

        let [term_area, hint_area] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(2)])
            .areas(inner);
        self.mouse_layout.agent_term = Some(term_area);

        let Some(viewer) = &mut self.startup_log_viewer else {
            return;
        };
        let lines =
            crate::app::input::startup_command_log_visual_lines(&viewer.content, term_area.width);
        let max_scroll = u16::try_from(lines.len())
            .unwrap_or(u16::MAX)
            .saturating_sub(term_area.height);
        viewer.scroll_offset = viewer.scroll_offset.min(max_scroll);
        let query = viewer.search.text.trim().to_lowercase();

        for (row, line) in lines
            .iter()
            .skip(viewer.scroll_offset as usize)
            .take(term_area.height as usize)
            .enumerate()
        {
            let line_style = if !query.is_empty() && line.to_lowercase().contains(&query) {
                self.theme.selection_style()
            } else {
                Style::default().fg(self.theme.text_fg)
            };
            let y = term_area.y + row as u16;
            let mut col = 0usize;
            for ch in line.chars() {
                let ch_width = ch.width().unwrap_or(0);
                if col + ch_width > term_area.width as usize {
                    break;
                }
                let selected = self.terminal_selection.as_ref().is_some_and(|selection| {
                    selection.anchor != selection.end
                        && selection.contains(viewer.scroll_offset + row as u16, col as u16)
                });
                let style = if selected {
                    self.theme.selection_style()
                } else {
                    line_style
                };
                frame
                    .buffer_mut()
                    .set_string(term_area.x + col as u16, y, ch.to_string(), style);
                col += ch_width;
            }
        }

        let close_key = self.bindings.label_for(Action::CloseOverlay);
        let search_key = self.bindings.label_for(Action::SearchToggle);
        let scroll_up = self.bindings.labels_for(Action::ScrollPageUp);
        let scroll_down = self.bindings.labels_for(Action::ScrollPageDown);
        let open_file = self.bindings.label_for(Action::OpenStartupCommandLogFile);
        let open_folder = self.bindings.label_for(Action::OpenStartupCommandLogFolder);
        let desc_style = Style::default().fg(self.theme.hint_dim_desc_fg);
        let mut spans = Vec::new();
        if viewer.searching {
            spans.extend(self.theme.dim_key_badge_default(&close_key));
            spans.push(Span::styled(" close search", desc_style));
        } else {
            spans.extend(self.theme.dim_key_badge_default(&close_key));
            spans.push(Span::styled(" close  ", desc_style));
            spans.extend(self.theme.dim_key_badge_default(&scroll_up));
            spans.push(Span::styled("/", desc_style));
            spans.extend(self.theme.dim_key_badge_default(&scroll_down));
            spans.push(Span::styled(" scroll  ", desc_style));
            spans.extend(self.theme.dim_key_badge_default(&search_key));
            spans.push(Span::styled(" search  ", desc_style));
            spans.extend(self.theme.dim_key_badge_default(&open_file));
            spans.push(Span::styled(" Open file  ", desc_style));
            spans.extend(self.theme.dim_key_badge_default(&open_folder));
            spans.push(Span::styled(" Open folder", desc_style));
        }
        Paragraph::new(Line::from(spans))
            .block(
                Block::default()
                    .borders(Borders::TOP)
                    .border_style(Style::default().fg(self.theme.border_normal)),
            )
            .render(hint_area, frame.buffer_mut());

        if self
            .startup_log_viewer
            .as_ref()
            .is_some_and(|viewer| viewer.searching)
        {
            self.render_startup_log_search_bar(frame, inner);
        }
    }

    fn render_startup_log_search_bar(&mut self, frame: &mut Frame, area: Rect) {
        let Some(viewer) = &self.startup_log_viewer else {
            return;
        };
        let query = viewer.search.text.clone();
        let cursor = viewer.search.cursor.min(viewer.search.text.len());
        if area.height < 3 {
            return;
        }

        let bar_area = Rect::new(
            area.x,
            area.y + area.height.saturating_sub(3),
            area.width,
            3,
        );
        self.clear_overlay_area(frame, bar_area);

        let mut bottom_spans = vec![Span::raw(" ")];
        for (key, desc) in &[("Enter", "done"), ("Esc", "cancel")] {
            let badge = self.theme.key_badge_default(key);
            bottom_spans.extend(
                badge
                    .into_iter()
                    .map(|s| Span::styled(s.content.to_string(), s.style)),
            );
            bottom_spans.push(Span::styled(
                format!(" {desc}  "),
                Style::default().fg(self.theme.hint_desc_fg),
            ));
        }

        let input_block = self
            .themed_overlay_block("Search log")
            .title_bottom(Line::from(bottom_spans));
        let input_inner = input_block.inner(bar_area);
        Paragraph::new(render_single_line_cursor_input(
            "/ ",
            &query,
            cursor,
            self.theme.input_cursor_fg,
            self.theme.input_cursor_bg,
        ))
        .block(input_block)
        .render(bar_area, frame.buffer_mut());

        let cursor_col = query[..cursor].chars().count() + 2;
        let cx = input_inner.x + cursor_col as u16;
        let cy = input_inner.y;
        if cx < input_inner.x + input_inner.width && cy < input_inner.y + input_inner.height {
            frame.set_cursor_position((cx, cy));
        }
    }

    fn render_macro_bar(&mut self, frame: &mut Frame) {
        let (query, selected, cursor, cursor_fg, cursor_bg) = {
            let Some(bar) = &self.macro_bar else {
                return;
            };
            (
                bar.input.text.clone(),
                bar.selected,
                bar.input.cursor.min(bar.input.text.len()),
                self.theme.input_cursor_fg,
                self.theme.input_cursor_bg,
            )
        };

        let filtered = self.filtered_macros(&query);
        let area = frame.area();
        if area.width < 20 || area.height < 8 {
            return;
        }

        // One popup: input row, divider, column header, list, and a border.
        // Each macro row is two lines tall (content plus a spacer), including
        // the last one so every selection highlight has equal height.
        let visible_macros = (filtered.len() as u16).clamp(1, 10);
        let list_rows = visible_macros * 2;
        let width = area.width.saturating_sub(4).clamp(20, 84);
        let height = (list_rows + 5).min(area.height);
        let bar_area = centered_rect_exact(width, height, area);

        self.render_dim_overlay(frame);
        self.clear_overlay_area(frame, bar_area);

        let mut bottom_spans = vec![Span::raw(" ")];
        for (key, desc) in &[("Enter", "send"), ("Tab", "complete"), ("Esc", "cancel")] {
            let badge = self.theme.key_badge_default(key);
            bottom_spans.extend(
                badge
                    .into_iter()
                    .map(|s| Span::styled(s.content.to_string(), s.style)),
            );
            bottom_spans.push(Span::styled(
                format!(" {desc}  "),
                Style::default().fg(self.theme.hint_desc_fg),
            ));
        }

        let title = format!(" Macros · {} ", filtered.len());
        let block = self
            .themed_overlay_block(&title)
            .title_bottom(Line::from(bottom_spans));
        let inner = block.inner(bar_area);
        block.render(bar_area, frame.buffer_mut());

        let [input_area, separator_area, header_area, list_area] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(1),
            ])
            .areas(inner);

        // Search input.
        let input_prefix = "› ";
        Paragraph::new(render_single_line_cursor_input(
            input_prefix,
            &query,
            cursor,
            cursor_fg,
            cursor_bg,
        ))
        .render(input_area, frame.buffer_mut());

        let cursor_col = input_prefix.chars().count() + query[..cursor].chars().count();
        let cx = input_area.x + cursor_col as u16;
        let cy = input_area.y;
        if cx < input_area.x + input_area.width && cy < input_area.y + input_area.height {
            frame.set_cursor_position((cx, cy));
        }

        Paragraph::new(Line::from(Span::styled(
            "─".repeat(separator_area.width as usize),
            Style::default().fg(self.theme.overlay_border),
        )))
        .render(separator_area, frame.buffer_mut());

        // Shared column geometry for the header and rows.
        let name_col = filtered
            .iter()
            .map(|(name, _)| display_width(name))
            .max()
            .unwrap_or(0)
            .min(24);
        let prefix_width = 1 + name_col + 2 + MACRO_TARGET_COL;
        let description_width = (header_area.width as usize).saturating_sub(prefix_width);

        let header = Line::from(vec![
            Span::styled(
                format!(" {}", pad_to_display_width("Name", name_col)),
                Style::default()
                    .fg(self.theme.hint_dim_desc_fg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  ", Style::default()),
            Span::styled(
                pad_to_display_width("Target", MACRO_TARGET_COL),
                Style::default()
                    .fg(self.theme.hint_dim_key_fg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                truncate_to_width("Description", description_width),
                Style::default()
                    .fg(self.theme.hint_dim_desc_fg)
                    .add_modifier(Modifier::BOLD),
            ),
        ]);
        Paragraph::new(header).render(header_area, frame.buffer_mut());

        let items: Vec<ListItem> = if filtered.is_empty() {
            vec![ListItem::new(Line::from(Span::styled(
                " No matching macros.",
                Style::default().fg(self.theme.hint_desc_fg),
            )))]
        } else {
            filtered
                .iter()
                .map(|&(name, entry)| {
                    let unavailable_reason = self.macro_unavailable_reason(entry);
                    let name = pad_to_display_width(name, name_col);
                    let description = match unavailable_reason {
                        Some(reason) => format!("Unavailable · {reason}"),
                        None => macro_description_line(&entry.description, &entry.text),
                    };
                    let has_description =
                        unavailable_reason.is_none() && !entry.description.trim().is_empty();
                    let name_style = if unavailable_reason.is_some() {
                        Style::default().fg(self.theme.hint_dim_desc_fg)
                    } else {
                        Style::default()
                            .fg(self.theme.help_section_header_fg)
                            .add_modifier(Modifier::BOLD)
                    };
                    let target_color = if unavailable_reason.is_some() {
                        self.theme.hint_dim_key_fg
                    } else {
                        self.theme.hint_key_fg
                    };
                    let submit_color = if unavailable_reason.is_some() {
                        self.theme.hint_dim_desc_fg
                    } else {
                        self.theme.status_busy_fg
                    };
                    let mut spans = vec![
                        Span::styled(format!(" {name}"), name_style),
                        Span::styled("  ", Style::default()),
                        Span::styled(
                            macro_target_label(entry.surface),
                            Style::default().fg(target_color),
                        ),
                        Span::styled(
                            macro_submit_marker(entry.submit),
                            Style::default().fg(submit_color),
                        ),
                        Span::styled(" ".repeat(MACRO_TARGET_DESCRIPTION_GAP), Style::default()),
                    ];
                    if description_width > 0 {
                        let style = if has_description {
                            Style::default().fg(self.theme.hint_desc_fg)
                        } else {
                            Style::default().fg(self.theme.hint_dim_desc_fg)
                        };
                        spans.push(Span::styled(
                            truncate_to_width(&description, description_width),
                            style,
                        ));
                    }
                    // Every row is two lines tall, including the last, so the
                    // selection highlight has the same height everywhere.
                    ListItem::new(vec![Line::from(spans), Line::from("")])
                })
                .collect()
        };

        let mut list_state = ListState::default();
        if !filtered.is_empty() {
            list_state.select(Some(selected));
        }
        StatefulWidget::render(
            List::new(items).highlight_style(self.theme.selection_style()),
            list_area,
            frame.buffer_mut(),
            &mut list_state,
        );
    }

    fn themed_block<'a>(&self, title: &'a str, focused: bool) -> Block<'a> {
        Block::default()
            .title(Line::from(Span::styled(
                title,
                self.theme.title_style(focused),
            )))
            .borders(Borders::ALL)
            .border_set(border::ROUNDED)
            .border_style(self.theme.border_style(focused))
    }

    /// Reset `area` to a blank surface and fill it with the modal overlay
    /// background. Use this in place of a bare `Clear.render(area, ..)` for
    /// every modal popup so the entire popup — including any strip outside
    /// the inner `themed_overlay_block` (footer hints, gaps between stacked
    /// blocks, etc.) — tracks the active theme rather than reading whatever
    /// `Color::Reset` falls through to in the user's terminal.
    ///
    /// Fullscreen surfaces (the agent and terminal fullscreen overlays) want
    /// `app_bg` instead of `overlay_bg` and stay open-coded.
    fn clear_overlay_area(&self, frame: &mut Frame, area: Rect) {
        Clear.render(area, frame.buffer_mut());
        frame
            .buffer_mut()
            .set_style(area, Style::default().bg(self.theme.overlay_bg));
    }

    fn themed_overlay_block<'a>(&self, title: &'a str) -> Block<'a> {
        Block::default()
            .title(Line::from(Span::styled(
                title,
                Style::default()
                    .fg(self.theme.input_label_fg)
                    .add_modifier(Modifier::BOLD),
            )))
            .borders(Borders::ALL)
            .border_set(border::ROUNDED)
            .border_style(Style::default().fg(self.theme.overlay_border))
            // Modals are presented after a `Clear.render(..)` which resets the
            // popup cells to `Color::Reset`. Filling the block with overlay_bg
            // means the modal interior — borders, surrounding chrome, the gap
            // around the inner widgets — tracks the active theme instead of
            // reading terminal-default behind the border ring.
            .style(Style::default().bg(self.theme.overlay_bg))
    }

    fn center_pane_agent_title(&self) -> String {
        if let Some(session) = self.selected_session() {
            let provider = capitalize(self.running_provider_for(session).as_str());
            let base = format!("{provider} agent");
            let count = self.session_terminal_count(&session.id);
            if count == 1 {
                return format!("{base} (+ 1 terminal)");
            } else if count > 1 {
                return format!("{base} (+ {count} terminals)");
            }
            return base;
        }
        "Agent".to_string()
    }

    fn render_resource_monitor(
        &mut self,
        frame: &mut Frame,
        rows: &[ResourceStats],
        scroll_offset: u16,
        selected_row: usize,
        expanded: &HashSet<u32>,
        first_sample: bool,
    ) {
        use ratatui::widgets::{Cell, Row, Table, TableState};

        self.render_dim_overlay(frame);
        let popup = centered_rect(85, 78, frame.area());
        self.clear_overlay_area(frame, popup);

        let chunks = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(popup);
        let content_area = chunks[0];
        let hint_area = chunks[1];

        let block = self.themed_overlay_block(" Resource Monitor ");
        let inner = block.inner(content_area);
        block.render(content_area, frame.buffer_mut());

        let header_style = Style::default()
            .fg(self.theme.help_section_header_fg)
            .add_modifier(Modifier::BOLD);

        let header = Row::new(vec![
            Cell::from("Name").style(header_style),
            Cell::from("PID").style(header_style),
            Cell::from("Procs").style(header_style),
            Cell::from("CPU %").style(header_style),
            Cell::from("RSS").style(header_style),
        ]);

        let visual = build_visual_rows(rows, expanded);
        let dim_style = Style::default().fg(self.theme.hint_dim_desc_fg);

        let table_rows: Vec<Row> = visual
            .iter()
            .map(|vr| match vr {
                VisualRow::Parent(idx) => {
                    let stat = &rows[*idx];
                    let pid_str = stat.pid.map(|p| p.to_string()).unwrap_or_default();
                    let cpu_str = if first_sample {
                        format!("~{:.1}%", stat.cpu_percent)
                    } else {
                        format!("{:.1}%", stat.cpu_percent)
                    };
                    let rss_str = format_bytes(stat.rss_bytes);
                    let procs_str = stat.process_count.to_string();

                    let is_total = stat.label == "TOTAL";
                    let style = if is_total {
                        Style::default().add_modifier(Modifier::BOLD)
                    } else {
                        Style::default()
                    };

                    // Expand indicator: ▶/▼ for expandable rows, space for others.
                    let indicator = if !stat.children.is_empty() {
                        if let Some(pid) = stat.pid {
                            if expanded.contains(&pid) {
                                "▼ "
                            } else {
                                "▶ "
                            }
                        } else {
                            "  "
                        }
                    } else {
                        "  "
                    };
                    let label = format!("{indicator}{}", stat.label);

                    Row::new(vec![
                        Cell::from(label),
                        Cell::from(pid_str),
                        Cell::from(procs_str),
                        Cell::from(cpu_str),
                        Cell::from(rss_str),
                    ])
                    .style(style)
                }
                VisualRow::Child(parent_idx, child_idx) => {
                    let child = &rows[*parent_idx].children[*child_idx];
                    let is_last = *child_idx == rows[*parent_idx].children.len().saturating_sub(1);
                    let connector = if is_last { "└" } else { "├" };
                    let label = format!("    {connector} {}", child.name);
                    let cpu_str = if first_sample {
                        format!("~{:.1}%", child.cpu_percent)
                    } else {
                        format!("{:.1}%", child.cpu_percent)
                    };
                    let rss_str = format_bytes(child.rss_bytes);

                    Row::new(vec![
                        Cell::from(label),
                        Cell::from(child.pid.to_string()),
                        Cell::from(""),
                        Cell::from(cpu_str),
                        Cell::from(rss_str),
                    ])
                    .style(dim_style)
                }
            })
            .collect();

        let widths = [
            Constraint::Min(30),
            Constraint::Length(8),
            Constraint::Length(6),
            Constraint::Length(8),
            Constraint::Length(12),
        ];

        let highlight_style = self.theme.selection_style();
        let table = Table::new(table_rows, widths)
            .header(header)
            .row_highlight_style(highlight_style);

        let mut table_state = TableState::default()
            .with_offset(scroll_offset as usize)
            .with_selected(Some(selected_row));
        StatefulWidget::render(table, inner, frame.buffer_mut(), &mut table_state);

        let row_area = Rect::new(
            inner.x,
            inner.y.saturating_add(1),
            inner.width,
            inner.height.saturating_sub(1),
        );
        self.overlay_layout.active = OverlayMouseLayout::ResourceMonitor {
            list: row_area,
            items: visual.len(),
            offset: table_state.offset(),
        };

        // Footer hint.
        let close_key = self.bindings.label_for(Action::CloseOverlay);
        let desc_style = Style::default().fg(self.theme.hint_desc_fg);
        let mut spans = vec![Span::raw(" ")];
        spans.extend(self.theme.key_badge_default(&close_key));
        spans.push(Span::styled(" close  ", desc_style));
        spans.extend(self.theme.key_badge_default("Enter"));
        spans.push(Span::styled(" expand/collapse  ", desc_style));
        spans.extend(self.theme.key_badge_default("Scroll"));
        spans.push(Span::styled(" navigate  ", desc_style));
        spans.push(Span::styled(
            "refreshes every ~2s",
            Style::default().fg(self.theme.hint_dim_desc_fg),
        ));
        let hint_para =
            Paragraph::new(Line::from(spans)).alignment(ratatui::layout::Alignment::Center);
        hint_para.render(hint_area, frame.buffer_mut());
    }

    fn render_dim_overlay(&self, frame: &mut Frame) {
        let full = frame.area();
        // Keep the statusline (bottom rows) undimmed so errors stay visible.
        let status_text = self.status.text();
        let status_lines = status_footer_lines(&status_text, full.width);
        let footer_h = 1 + status_lines; // hints bar + status line(s)
        let dim_h = full.height.saturating_sub(footer_h);
        let buf = frame.buffer_mut();
        for y in full.y..full.y + dim_h {
            for x in full.x..full.x + full.width {
                let cell = &mut buf[(x, y)];
                cell.set_fg(self.theme.overlay_dim_fg);
                cell.set_bg(self.theme.overlay_dim_bg);
            }
        }
    }
}

/// Convert a [`Color`] to its grayscale equivalent using ITU-R BT.601
/// luminance weights (0.299 R + 0.587 G + 0.114 B).
///
/// - `Color::Rgb` values are converted directly.
/// - `Color::Indexed` values are resolved through the standard xterm-256
///   palette before conversion.
/// - All other variants (`Reset`, named ANSI colors, etc.) are returned as-is.
fn to_grayscale(color: Color) -> Color {
    match color {
        Color::Rgb(r, g, b) => {
            let l = (0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64).round() as u8;
            Color::Rgb(l, l, l)
        }
        Color::Indexed(idx) => {
            let (r, g, b) = xterm256_to_rgb(idx);
            let l = (0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64).round() as u8;
            Color::Rgb(l, l, l)
        }
        other => other,
    }
}

/// Resolve a xterm-256 palette index to (R, G, B).
fn xterm256_to_rgb(idx: u8) -> (u8, u8, u8) {
    #[rustfmt::skip]
    const BASIC: [(u8, u8, u8); 16] = [
        (0,0,0),       (128,0,0),     (0,128,0),     (128,128,0),
        (0,0,128),     (128,0,128),   (0,128,128),   (192,192,192),
        (128,128,128), (255,0,0),     (0,255,0),     (255,255,0),
        (0,0,255),     (255,0,255),   (0,255,255),   (255,255,255),
    ];

    match idx {
        0..=15 => BASIC[idx as usize],
        16..=231 => {
            let val = idx - 16;
            let r_idx = val / 36;
            let g_idx = (val % 36) / 6;
            let b_idx = val % 6;
            let to_level = |i: u8| if i == 0 { 0 } else { 55 + 40 * i };
            (to_level(r_idx), to_level(g_idx), to_level(b_idx))
        }
        232..=255 => {
            let level = 8 + 10 * (idx - 232);
            (level, level, level)
        }
    }
}

/// Choose foreground/background colors for a PTY cell.
///
/// In interactive mode (`is_input == true`) the cell's original colors are
/// returned. In non-interactive mode the foreground is replaced with the
/// theme's dim color and the background is converted to grayscale, giving
/// the pane a muted appearance that signals it is read-only.
///
/// Resolve the foreground/background a single PTY cell should render with.
///
/// The bg is `Option<Color>` to give the caller a way to say "leave the
/// underlying buffer background alone": the rendering loop only applies bg
/// when this is `Some`, so `None` lets whatever was already in the buffer
/// (the frame-wide `app_bg` pre-fill, the dim overlay, the parent block
/// fill, …) show through.
///
/// Interactive mode (fullscreen agent or focused agent/terminal) always
/// passes the CLI's colors through unchanged so the user's configured
/// palette renders end-to-end without yvo fighting it.
///
/// Non-interactive (minimized / read-only) mode dims the foreground to a
/// single muted shade. Cells the CLI explicitly colored have their
/// background grayscaled, which is what produces the recognizable "this
/// pane is read-only" look. Cells the CLI emitted with `Color::Reset` are
/// returned with `bg = None` so the dim overlay / app surface continues to
/// show through them — only the solid CLI-painted backgrounds are
/// grayscaled, not the ambient surface around them.
fn pty_cell_colors(fg: Color, bg: Color, is_input: bool, theme: &Theme) -> (Color, Option<Color>) {
    if is_input {
        (fg, Some(bg))
    } else if bg == Color::Reset {
        (theme.overlay_dim_fg, None)
    } else {
        (theme.overlay_dim_fg, Some(to_grayscale(bg)))
    }
}

fn terminal_snapshot_cell_style(
    cell: &crate::pty::SnapshotCell,
    cursor: Option<crate::pty::SnapshotCursor>,
    is_input: bool,
    theme: &Theme,
) -> Style {
    let (fg, bg) = pty_cell_colors(cell.fg, cell.bg, is_input, theme);
    let mut modifier = cell.modifier;
    let is_cursor = cursor.is_some_and(|cursor| cursor.row == cell.row && cursor.col == cell.col);
    if is_cursor {
        modifier.remove(Modifier::REVERSED);
    }

    let mut style = Style::default().fg(fg).add_modifier(modifier);
    if let Some(bg) = bg {
        style = style.bg(bg);
    }
    if is_input && is_cursor {
        style = style.fg(theme.input_cursor_fg).bg(theme.input_cursor_bg);
    }
    style
}

fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = KIB * 1024;
    const GIB: u64 = MIB * 1024;
    if bytes >= GIB {
        format!("{:.1} GiB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.0} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes} B")
    }
}

fn quit_process_description(agents: usize, terminals: usize) -> String {
    match (agents, terminals) {
        (0, 1) => "1 running terminal".to_string(),
        (0, t) => format!("{t} running terminals"),
        (1, 0) => "1 running agent".to_string(),
        (a, 0) => format!("{a} running agents"),
        (a, t) => {
            let agent_word = if a == 1 { "agent" } else { "agents" };
            let term_word = if t == 1 { "terminal" } else { "terminals" };
            format!("{a} running {agent_word} and {t} {term_word}")
        }
    }
}

fn companion_terminal_status_meta(status: CompanionTerminalStatus) -> (&'static str, &'static str) {
    match status {
        CompanionTerminalStatus::NotLaunched => ("○", "not launched"),
        CompanionTerminalStatus::Running => ("●", "running"),
        CompanionTerminalStatus::Exited => ("◐", "exited"),
    }
}

fn companion_terminal_status_color(theme: &Theme, status: CompanionTerminalStatus) -> Color {
    match status {
        CompanionTerminalStatus::NotLaunched => theme.terminal_hint_fg,
        CompanionTerminalStatus::Running => theme.session_active,
        CompanionTerminalStatus::Exited => theme.session_detached,
    }
}

fn macro_delivery_state_badge(
    state: MacroDeliveryState,
    theme: &crate::theme::Theme,
) -> (&'static str, Color) {
    match state {
        MacroDeliveryState::Queued => ("⟳", theme.status_busy_fg),
        MacroDeliveryState::Sent => ("✓", theme.hint_dim_desc_fg),
    }
}

fn macro_delivery_row_badge(
    delivery: Option<&MacroDelivery>,
    theme: &crate::theme::Theme,
) -> Vec<Span<'static>> {
    let Some(delivery) = delivery else {
        return Vec::new();
    };
    let (icon, color) = macro_delivery_state_badge(delivery.state, theme);
    let target = match delivery.target {
        SessionSurface::Agent => "agent",
        SessionSurface::Terminal => "term",
    };
    vec![
        Span::raw(" "),
        Span::styled("[", Style::default().fg(theme.provider_label_fg)),
        Span::styled(format!("{icon} macro→{target}"), Style::default().fg(color)),
        Span::styled("]", Style::default().fg(theme.provider_label_fg)),
    ]
}

fn companion_terminal_row_badge(
    status: CompanionTerminalStatus,
    theme: &Theme,
) -> Vec<Span<'static>> {
    if matches!(status, CompanionTerminalStatus::NotLaunched) {
        return Vec::new();
    }
    let (icon, label) = companion_terminal_status_meta(status);
    vec![
        Span::raw(" "),
        Span::styled("[", Style::default().fg(theme.provider_label_fg)),
        Span::styled(
            format!("{icon} term {label}"),
            Style::default().fg(companion_terminal_status_color(theme, status)),
        ),
        Span::styled("]", Style::default().fg(theme.provider_label_fg)),
    ]
}

/// Format additions/deletions as right-aligned colored spans.
/// Returns an empty vec when both counts are zero for text files.
pub(crate) fn format_line_stats(
    additions: usize,
    deletions: usize,
    binary: bool,
    theme: &crate::theme::Theme,
) -> Vec<Span<'static>> {
    if binary {
        return vec![Span::styled(
            "bin",
            Style::default().fg(theme.diff_binary_fg),
        )];
    }
    if additions == 0 && deletions == 0 {
        return Vec::new();
    }
    let mut spans = Vec::new();
    if additions > 0 {
        spans.push(Span::styled(
            format!("+{additions}"),
            Style::default().fg(theme.diff_stat_add_fg),
        ));
    }
    if additions > 0 && deletions > 0 {
        spans.push(Span::raw(" "));
    }
    if deletions > 0 {
        spans.push(Span::styled(
            format!("-{deletions}"),
            Style::default().fg(theme.diff_stat_remove_fg),
        ));
    }
    spans
}

fn upstream_base_banner_lines(
    change_base: &BranchChangeBase,
    rebase_key: &str,
) -> (String, String) {
    let commits = if change_base.upstream_ahead == 1 {
        "1 commit".to_string()
    } else {
        format!("{} commits", change_base.upstream_ahead)
    };
    let action = if rebase_key.is_empty() {
        "Use the command palette to rebase".to_string()
    } else {
        format!("{rebase_key} to rebase")
    };
    (
        format!("↑ {} is {commits} ahead", change_base.upstream_ref),
        format!("Not shown below · {action}"),
    )
}

fn file_list_summary_line(files: &[ChangedFile], theme: &crate::theme::Theme) -> Line<'static> {
    let additions = files.iter().map(|file| file.additions).sum::<usize>();
    let deletions = files.iter().map(|file| file.deletions).sum::<usize>();
    let file_word = if files.len() == 1 { "file" } else { "files" };

    Line::from(vec![
        Span::raw(" "),
        Span::styled(
            format!("{} {file_word}", files.len()),
            Style::default().fg(theme.text_fg),
        ),
        Span::raw("  "),
        Span::styled(
            format!("+{additions}"),
            Style::default().fg(theme.diff_stat_add_fg),
        ),
        Span::raw("  "),
        Span::styled(
            format!("-{deletions}"),
            Style::default().fg(theme.diff_stat_remove_fg),
        ),
    ])
}

pub(crate) fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area)[1];
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical)[1]
}

pub(crate) fn centered_rect_exact(width: u16, height: u16, area: Rect) -> Rect {
    let width = width.min(area.width.max(1));
    let height = height.min(area.height.max(1));
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    Rect::new(x, y, width, height)
}

fn render_single_line_cursor_input(
    prefix: &str,
    text: &str,
    cursor: usize,
    cursor_fg: Color,
    cursor_bg: Color,
) -> Line<'static> {
    let cursor = cursor.min(text.len());
    if cursor < text.len() {
        let (before, after) = text.split_at(cursor);
        let cursor_char = after.chars().next().expect("cursor within text");
        let cursor_len = cursor_char.len_utf8();
        let rest = &after[cursor_len..];
        Line::from(vec![
            Span::raw(prefix.to_string()),
            Span::raw(before.to_string()),
            Span::styled(
                cursor_char.to_string(),
                Style::default().fg(cursor_fg).bg(cursor_bg),
            ),
            Span::raw(rest.to_string()),
        ])
    } else {
        Line::from(vec![
            Span::raw(format!("{prefix}{text}")),
            Span::styled(" ", Style::default().fg(cursor_fg).bg(cursor_bg)),
        ])
    }
}

fn runtime_context_spans(
    context: &str,
    prose_style: Style,
    quoted_style: Style,
) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut buf = String::new();
    let mut in_quotes = false;

    for ch in context.chars() {
        if ch == '"' {
            if in_quotes {
                buf.push(ch);
                spans.push(Span::styled(std::mem::take(&mut buf), quoted_style));
                in_quotes = false;
            } else {
                if !buf.is_empty() {
                    spans.push(Span::styled(std::mem::take(&mut buf), prose_style));
                }
                buf.push(ch);
                in_quotes = true;
            }
        } else {
            buf.push(ch);
        }
    }

    if !buf.is_empty() {
        let style = if in_quotes { quoted_style } else { prose_style };
        spans.push(Span::styled(buf, style));
    }

    spans
}

fn scrollback_indicator_label(scrolled: usize, total: usize) -> Option<String> {
    if scrolled == 0 {
        return None;
    }

    let total = total.max(scrolled);
    let noun = if total == 1 { "line" } else { "lines" };
    Some(format!(" {scrolled}/{total} {noun} "))
}

fn path_completion_display_label(completion: &str) -> String {
    let trimmed = completion.trim_end_matches('/');
    let Some(folder) = Path::new(trimmed)
        .file_name()
        .and_then(|part| part.to_str())
    else {
        return completion.to_string();
    };

    format!(".../{folder}/")
}

impl App {
    /// Render the GitHub PR pill as a single-line pill using Unicode
    /// half-block characters for the caps and a solid background:
    /// `▐ owner/repo#1234 │ PR title ellipsized… ▌`
    ///
    /// The left cap `▐` (U+2590) paints the right half of the cell in the
    /// state color; the right cap `▌` (U+258C) paints the left half. This
    /// creates a pill-like shape without requiring Powerline/Nerd Fonts.
    /// The `│` divider uses terminal default colors so it blends with the
    /// user's background.
    /// One-line context banner for a selected delegated worker. The sidebar
    /// tree shows the mission structure; this banner surfaces the worker's own
    /// state and result summary without repeating the whole tree in the right
    /// pane.
    fn render_delegation_banner(
        &self,
        frame: &mut Frame,
        area: Rect,
        delegation: &Delegation,
        parent_label: &str,
    ) {
        if area.height < 1 || area.width < 6 {
            return;
        }
        frame
            .buffer_mut()
            .set_style(area, Style::default().bg(self.theme.app_bg));
        Paragraph::new(delegation_banner_line(
            &self.theme,
            delegation,
            parent_label,
            usize::from(area.width),
        ))
        .style(Style::default().bg(self.theme.app_bg))
        .render(area, frame.buffer_mut());
    }

    fn render_pr_banner(&self, frame: &mut Frame, area: Rect, pr: &crate::model::PrInfo) {
        use crate::model::PrState;

        if area.height < 1 || area.width < 6 {
            return;
        }

        // Paint the row with the theme's app background first so the
        // half-block caps blend into a surface that actually changes with
        // the theme. Without this the caps render on top of whatever
        // cell colors the agent PTY left behind, which made the pill look
        // detached on light themes.
        frame
            .buffer_mut()
            .set_style(area, Style::default().bg(self.theme.app_bg));

        let bg = match pr.state {
            PrState::Open => self.theme.pr_open_bg,
            PrState::Merged => self.theme.pr_merged_bg,
            PrState::Closed => self.theme.pr_closed_bg,
        };
        let fg = self.theme.pr_banner_fg;
        // Half-block caps: fg is the pill color, bg is the freshly-painted
        // app surface so the pill arc sits on a theme-driven backdrop
        // instead of the terminal default.
        let cap_style = Style::default().fg(bg).bg(self.theme.app_bg);
        // Inner content: white text on colored background.
        let text_style = Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD);
        let title_style = Style::default()
            .fg(fg)
            .bg(bg)
            .add_modifier(Modifier::ITALIC);
        let fill_style = Style::default().fg(fg).bg(bg);

        // Half-block caps (universally supported Unicode).
        let left_cap = "\u{2590}"; // ▐ — right half block
        let right_cap = "\u{258c}"; // ▌ — left half block

        // Build the pill content as a single string.
        // With title:    " ⎇ owner/repo#1234 ▸ PR title here… "
        // Without title: " ⎇ owner/repo#1234 "
        let prefix = format!(" \u{2387} {}#{}", pr.owner_repo, pr.number);
        let title_trimmed = pr.title.trim();
        let has_title = !title_trimmed.is_empty();

        // Available content width inside the pill (between the two caps).
        let avail = area.width as usize;
        let inner_w = avail.saturating_sub(2); // 2 = left cap + right cap
        if inner_w < 4 {
            return;
        }

        let prefix_w = display_width(&prefix);
        let buf = frame.buffer_mut();
        let y = area.y;
        let sx = area.x;
        let content_x = sx.saturating_add(1);
        let right_cap_x = sx + area.width.saturating_sub(1);

        // Left cap.
        set_cell(buf, sx, y, left_cap, cap_style);

        let mut used = 0usize;
        if !has_title || inner_w <= prefix_w + 4 {
            // No title or not enough room — render just the prefix, padded.
            // " ⎇ owner/repo#1234 "
            let content = truncate_to_width(&format!("{prefix} "), inner_w);
            used = draw_text_cells(buf, content_x, y, inner_w, &content, text_style);
        } else {
            // Render prefix + arrow + title.
            // " ⎇ owner/repo#1234 ▸ PR title here "
            let arrow = " \u{2192} "; // " ▸ "
            let arrow_w = display_width(arrow);

            // Write prefix.
            used += draw_text_cells(buf, content_x, y, inner_w, &prefix, text_style);

            // Write arrow separator.
            used += draw_text_cells(
                buf,
                content_x.saturating_add(used as u16),
                y,
                inner_w.saturating_sub(used),
                arrow,
                fill_style,
            );

            // Remaining space for the title + trailing space.
            let title_budget = inner_w.saturating_sub((prefix_w + arrow_w) + 1);

            // Write title, ellipsized if needed.
            let title = truncate_to_width(title_trimmed, title_budget);
            used += draw_text_cells(
                buf,
                content_x.saturating_add(used as u16),
                y,
                inner_w.saturating_sub(used),
                &title,
                title_style,
            );
        }

        while used < inner_w {
            set_cell(
                buf,
                content_x.saturating_add(used as u16),
                y,
                " ",
                fill_style,
            );
            used += 1;
        }

        // Right cap.
        set_cell(buf, right_cap_x, y, right_cap, cap_style);
    }
}

/// Set a single cell in the buffer, bounds-checked.
fn set_cell(buf: &mut ratatui::buffer::Buffer, x: u16, y: u16, symbol: &str, style: Style) {
    let area = buf.area();
    if x >= area.x + area.width || y >= area.y + area.height {
        return;
    }
    buf[(x, y)].set_symbol(symbol).set_style(style);
}

fn display_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

/// Pad `text` with spaces to exactly `width` display columns. Text that is
/// wider than the column is truncated with an ellipsis.
fn pad_to_display_width(text: &str, width: usize) -> String {
    let clipped = truncate_to_width(text, width);
    let padding = width.saturating_sub(display_width(&clipped));
    format!("{clipped}{}", " ".repeat(padding))
}

/// Width of the longest macro surface label (`terminal`, `starting`).
const MACRO_TARGET_LABEL_WIDTH: usize = 8;
/// Blank columns between the target column and the description. The extra
/// space keeps the optional submit marker (`⏎`) from crowding the description.
const MACRO_TARGET_DESCRIPTION_GAP: usize = 3;
/// Total width reserved for the target column, including the submit marker and
/// the gap before the description.
const MACRO_TARGET_COL: usize = MACRO_TARGET_LABEL_WIDTH + 1 + MACRO_TARGET_DESCRIPTION_GAP;

/// Padded target label shared by the macro editor and the macro bar so both
/// tables line up.
fn macro_target_label(surface: MacroSurface) -> String {
    pad_to_display_width(surface.short_label(), MACRO_TARGET_LABEL_WIDTH)
}

/// The optional marker shown when a macro presses Enter after sending.
fn macro_submit_marker(submit: bool) -> &'static str {
    if submit { "⏎" } else { " " }
}

/// Full target cell for a macro row, including the padded label, submit
/// marker, and the gap before the description column.
fn macro_target_cell(surface: MacroSurface, submit: bool) -> String {
    format!(
        "{}{}{}",
        macro_target_label(surface),
        macro_submit_marker(submit),
        " ".repeat(MACRO_TARGET_DESCRIPTION_GAP)
    )
}

/// The short line shown beside a macro name. Falls back to a one-line text
/// preview for macros configured before descriptions were introduced.
fn macro_description_line(description: &str, text: &str) -> String {
    let description = description.trim();
    if description.is_empty() {
        text.replace('\n', "↵")
    } else {
        description.replace('\n', " ")
    }
}

fn truncate_to_width(text: &str, max_width: usize) -> String {
    if display_width(text) <= max_width {
        return text.to_string();
    }

    match max_width {
        0 => String::new(),
        1 => "…".to_string(),
        _ => {
            let mut out = String::new();
            let mut width = 0usize;
            let content_width = max_width - 1;
            for ch in text.chars() {
                let ch_width = ch.width().unwrap_or(0);
                if width + ch_width > content_width {
                    break;
                }
                out.push(ch);
                width += ch_width;
            }
            out.push('…');
            out
        }
    }
}

fn ellipsize_middle_display(input: &str, max_width: usize) -> String {
    if display_width(input) <= max_width {
        return input.to_string();
    }
    if max_width <= 3 {
        return ".".repeat(max_width);
    }

    let left_target = (max_width - 3) / 2;
    let right_target = max_width - 3 - left_target;
    let mut left = String::new();
    let mut left_width = 0usize;
    for ch in input.chars() {
        let ch_width = ch.width().unwrap_or(0);
        if left_width + ch_width > left_target {
            break;
        }
        left.push(ch);
        left_width += ch_width;
    }

    let mut right_chars = Vec::new();
    let mut right_width = 0usize;
    for ch in input.chars().rev() {
        let ch_width = ch.width().unwrap_or(0);
        if right_width + ch_width > right_target {
            break;
        }
        right_chars.push(ch);
        right_width += ch_width;
    }
    let right = right_chars.into_iter().rev().collect::<String>();
    format!("{left}...{right}")
}

fn draw_text_cells(
    buf: &mut ratatui::buffer::Buffer,
    x: u16,
    y: u16,
    max_width: usize,
    text: &str,
    style: Style,
) -> usize {
    let mut used = 0usize;
    for ch in text.chars() {
        let ch_width = ch.width().unwrap_or(0);
        if used + ch_width > max_width {
            break;
        }
        set_cell(
            buf,
            x.saturating_add(used as u16),
            y,
            &ch.to_string(),
            style,
        );
        used += ch_width;
    }
    used
}

fn osc8_link_symbol(symbol: &str, url: &str) -> String {
    let mut out = String::from("\x1b]8;;");
    out.push_str(url);
    out.push_str("\x1b\\");
    out.push_str(symbol);
    out.push_str("\x1b]8;;\x1b\\");
    out
}

fn draw_terminal_snapshot_cell(
    buf: &mut ratatui::buffer::Buffer,
    term_area: Rect,
    cell: &crate::pty::SnapshotCell,
    style: Style,
    hyperlink: Option<&str>,
) {
    if cell.row >= term_area.height || cell.col >= term_area.width {
        return;
    }

    let x = term_area.x + cell.col;
    let y = term_area.y + cell.row;
    let symbol_width = display_width(&cell.symbol).max(1);
    let remaining_width = usize::from(term_area.width - cell.col);
    if symbol_width > remaining_width {
        buf[(x, y)].set_symbol(" ").set_style(style);
        return;
    }

    let rendered_symbol = hyperlink
        .map(|link| osc8_link_symbol(&cell.symbol, link))
        .unwrap_or_else(|| cell.symbol.to_string());
    let target = &mut buf[(x, y)];
    target.set_symbol(&rendered_symbol).set_style(style);
    if hyperlink.is_some() {
        let forced_width = u16::try_from(symbol_width)
            .ok()
            .and_then(NonZeroU16::new)
            .unwrap_or(NonZeroU16::MIN);
        target.set_diff_option(ratatui::buffer::CellDiffOption::ForcedWidth(forced_width));
    }
    for offset in 1..symbol_width {
        let spacer_x = x.saturating_add(offset as u16);
        if spacer_x < term_area.x + term_area.width {
            buf[(spacer_x, y)].set_symbol(" ").set_style(style);
        }
    }
}

/// Truncate `text` to at most `available` **characters**, appending `…` when
/// trimmed. Using char-based counting avoids panics when the text contains
/// multi-byte UTF-8 (e.g. box-drawing or block characters).
fn truncate_status_text(text: &str, available: usize) -> String {
    let char_count = text.chars().count();
    if char_count <= available {
        return text.to_owned();
    }

    match available {
        0 => String::new(),
        1 => "…".to_string(),
        _ => {
            let mut truncated: String = text.chars().take(available - 1).collect();
            truncated.push('…');
            truncated
        }
    }
}

fn status_footer_lines(status_text: &str, width: u16) -> u16 {
    if width == 0 {
        return 1;
    }
    let status_text_len = status_text.chars().count() + 3; // " ● " prefix
    if status_text_len > width as usize {
        2
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_logo_dimensions_match_the_rendered_rect() {
        assert_eq!(ASCII_LOGO.len(), ASCII_LOGO_HEIGHT as usize);
        for line in ASCII_LOGO {
            assert_eq!(
                UnicodeWidthStr::width(*line),
                ASCII_LOGO_WIDTH as usize,
                "logo line has an unexpected display width: {line:?}"
            );
        }
    }

    #[test]
    fn ascii_logo_art_spells_yvo() {
        // The dimension check cannot catch a logo whose glyphs still spell the
        // pre-rename product name, so pin the artwork itself as a snapshot.
        let expected: &[&str] = &[
            " ░██    ░██ ░██    ░██  ░████████",
            " ░██    ░██ ░██    ░██ ░██    ░██",
            " ░██    ░██ ░██    ░██ ░██    ░██",
            " ░██    ░██  ░██  ░██  ░██    ░██",
            " ░██    ░██   ░██░██   ░██    ░██",
            "  ░████████    ░██      ░████████",
            "        ░██                      ",
            "        ░██                      ",
        ];
        assert_eq!(ASCII_LOGO, expected);
    }

    fn line_text(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    fn test_session(id: &str, project_id: &str) -> AgentSession {
        let now = chrono::Utc::now();
        AgentSession {
            id: id.to_string(),
            project_id: project_id.to_string(),
            project_path: Some(format!("/tmp/{project_id}")),
            provider: ProviderKind::from_str("codex"),
            source_branch: "main".to_string(),
            branch_name: id.to_string(),
            worktree_path: format!("/tmp/{project_id}/worktrees/{id}"),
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

    fn test_group(id: &str, origin: &str) -> AgentGroup {
        let mut group = AgentGroup::new(origin.to_string(), Some(origin.to_string()));
        group.id = id.to_string();
        group
    }

    fn test_pending_delegation(id: &str, parent: &str, title: &str) -> Delegation {
        let now = chrono::Utc::now();
        Delegation {
            id: id.to_string(),
            group_id: "g1".to_string(),
            parent_session_id: parent.to_string(),
            child_session_id: None,
            depth: 1,
            iteration: 1,
            title: title.to_string(),
            request_key: None,
            brief_path: format!("/tmp/delegations/{id}/brief.md"),
            project_id: Some("p1".to_string()),
            repo_path: Some("/tmp/p1".to_string()),
            base_mode: BaseMode::ParentHead,
            base_ref: Some("abc123".to_string()),
            base_label: Some("parent @ abc123".to_string()),
            requested_name: None,
            provider: Some("codex".to_string()),
            launch_mode: None,
            state: DelegationState::Queued,
            state_reason: None,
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
    fn pending_delegation_keeps_the_session_before_it_from_using_the_last_connector() {
        let mut origin = test_session("origin", "p1");
        origin.group_id = Some("g1".to_string());
        let mut child = test_session("child", "p1");
        child.group_id = Some("g1".to_string());
        child.parent_session_id = Some("origin".to_string());
        let sessions = vec![origin, child];
        let delegations = vec![test_pending_delegation("pending-1", "origin", "Ledger API")];
        let items = vec![
            LeftItem::Session(0),
            LeftItem::Session(1),
            LeftItem::Delegation(0),
        ];
        let related_group_ids: HashSet<&str> = ["g1"].into_iter().collect();

        assert!(!session_row_is_last_with_delegations(
            &items,
            1,
            &sessions[1],
            &sessions,
            &delegations,
            &related_group_ids
        ));
        assert!(
            !related_session_row_is_last(&items, 1, &sessions[1], &sessions, &delegations),
            "a pending sibling follows the last session sibling"
        );
    }

    #[test]
    fn pending_child_does_not_change_its_parent_session_connector() {
        let mut origin = test_session("origin", "p1");
        origin.group_id = Some("g1".to_string());
        let mut child = test_session("child", "p1");
        child.group_id = Some("g1".to_string());
        child.parent_session_id = Some("origin".to_string());
        let sessions = vec![origin, child];
        let delegations = vec![test_pending_delegation("pending-1", "child", "Ledger API")];
        let items = vec![
            LeftItem::Session(0),
            LeftItem::Session(1),
            LeftItem::Delegation(0),
        ];

        assert!(
            related_session_row_is_last(&items, 1, &sessions[1], &sessions, &delegations),
            "the child is still the last sibling even though its queued child renders below it"
        );
    }

    #[test]
    fn delegation_banner_reports_parent_state_and_result() {
        let theme = Theme::default_dark();
        let mut delegation = test_pending_delegation("delegation-1", "origin", "Ledger API");
        delegation.state = DelegationState::Completed;
        delegation.result_summary = Some("Added ledger entries.\nTests pass.".to_string());

        let line = delegation_banner_line(&theme, &delegation, "checkout-orchestrator", 120);

        assert_eq!(
            line_text(&line),
            "⇄ Delegated by checkout-orchestrator · ✓ completed · Added ledger entries. Tests pass."
        );
    }

    #[test]
    fn delegation_banner_truncates_a_long_parent_without_hiding_state() {
        let theme = Theme::default_dark();
        let delegation = test_pending_delegation("delegation-1", "origin", "Ledger API");
        let parent = "p".repeat(200);

        let line = delegation_banner_line(&theme, &delegation, &parent, 40);
        let text = line_text(&line);

        assert!(
            text.contains("queued"),
            "state must survive truncation: {text}"
        );
        assert!(
            !text.contains(&parent),
            "a long parent label must not push the state off screen"
        );
    }

    #[test]
    fn collapsed_project_icon_does_not_mark_an_origin_only_project_expanded() {
        let mut origin = test_session("origin", "p1");
        origin.group_id = Some("g1".to_string());
        let mut child = test_session("child", "p2");
        child.group_id = Some("g1".to_string());
        child.parent_session_id = Some("origin".to_string());
        let sessions = vec![origin, child];
        let groups = vec![test_group("g1", "origin")];
        let related_groups = related_group_indices(&groups, &sessions);
        let related_group_ids = related_section_group_ids(&groups, &related_groups);

        let has_visible_sessions =
            project_has_visible_sessions(&sessions, "p1", &related_group_ids);

        assert!(
            !has_visible_sessions,
            "the origin moved into Orchestrated work, so its project has no visible sessions"
        );
        assert_eq!(collapsed_project_icon(has_visible_sessions, false), "▸");
        assert_eq!(collapsed_project_icon(has_visible_sessions, true), "▸");
        assert_eq!(collapsed_project_icon(true, false), "▾");
    }

    #[test]
    fn last_child_of_a_multi_repo_group_gets_the_last_connector() {
        let mut origin_a = test_session("a-origin", "p1");
        origin_a.group_id = Some("g1".to_string());
        let mut child_a = test_session("a-child", "p2");
        child_a.group_id = Some("g1".to_string());
        child_a.parent_session_id = Some("a-origin".to_string());
        let mut origin_b = test_session("b-origin", "p1");
        origin_b.group_id = Some("g2".to_string());
        let mut child_b = test_session("b-child", "p3");
        child_b.group_id = Some("g2".to_string());
        child_b.parent_session_id = Some("b-origin".to_string());
        let sessions = vec![origin_a, child_a, origin_b, child_b];
        let related_group_ids: HashSet<&str> = ["g1", "g2"].into_iter().collect();
        let items = vec![
            LeftItem::Session(0),
            LeftItem::Session(1),
            LeftItem::Session(2),
            LeftItem::Session(3),
        ];

        assert!(!session_row_is_last(
            &items,
            0,
            &sessions[0],
            &sessions,
            &related_group_ids
        ));
        assert!(
            session_row_is_last(&items, 1, &sessions[1], &sessions, &related_group_ids),
            "the last child of group g1 ends its connector run before g2's origin"
        );
        assert!(!session_row_is_last(
            &items,
            2,
            &sessions[2],
            &sessions,
            &related_group_ids
        ));
        assert!(session_row_is_last(
            &items,
            3,
            &sessions[3],
            &sessions,
            &related_group_ids
        ));
    }

    #[test]
    fn a_project_session_run_is_not_broken_by_a_childless_group() {
        let mut first = test_session("first", "p1");
        first.group_id = Some("solo".to_string());
        let second = test_session("second", "p1");
        let sessions = vec![first, second];
        let items = vec![LeftItem::Session(0), LeftItem::Session(1)];
        let related_group_ids = HashSet::new();

        assert!(!session_row_is_last(
            &items,
            0,
            &sessions[0],
            &sessions,
            &related_group_ids
        ));
        assert!(session_row_is_last(
            &items,
            1,
            &sessions[1],
            &sessions,
            &related_group_ids
        ));
    }

    #[test]
    fn origin_rows_do_not_render_a_trailing_related_count() {
        let mut origin = test_session("origin", "p1");
        origin.group_id = Some("g1".to_string());
        let mut child = test_session("child", "p2");
        child.group_id = Some("g1".to_string());
        child.parent_session_id = Some("origin".to_string());
        let sessions = vec![origin, child];
        let related_group_ids: HashSet<&str> = ["g1"].into_iter().collect();

        assert_eq!(
            project_tree_related_badge_count(&sessions[0], &sessions, &related_group_ids),
            None,
            "the origin heading already marks the group and lists its children"
        );
        assert_eq!(
            project_tree_related_badge_count(&sessions[1], &sessions, &related_group_ids),
            None,
            "split-out members are already inside Orchestrated work"
        );
    }

    #[test]
    fn left_section_separator_line_uses_the_requested_label() {
        let theme = Theme::default_dark();

        assert_eq!(
            line_text(&left_section_separator_line(30, &theme, "Starting")),
            "────────── Starting ──────────"
        );
        assert_eq!(
            line_text(&left_section_separator_line(
                30,
                &theme,
                "Orchestrated work"
            )),
            "───── Orchestrated work ──────"
        );
    }

    #[test]
    fn left_section_separator_line_truncates_narrow_labels() {
        let theme = Theme::default_dark();

        assert_eq!(
            line_text(&left_section_separator_line(5, &theme, "Starting")),
            "Start"
        );
        assert_eq!(
            line_text(&left_section_separator_line(0, &theme, "Starting")),
            ""
        );
    }

    #[test]
    fn mission_root_label_uses_the_branch_name_not_the_title() {
        let mut session = test_session("origin", "frontend");
        session.branch_name = "add-address-field".to_string();
        session.title = Some("Address form work".to_string());

        assert_eq!(delegated_session_label(&session, true), "add-address-field");
        assert_eq!(
            delegated_session_label(&session, false),
            "Address form work",
            "delegated children keep their display title"
        );
    }

    #[test]
    fn related_repo_names_use_the_project_name_color() {
        let theme = Theme::default_dark();

        let span = related_repo_name_span("alpha", &theme);

        assert_eq!(span.content.as_ref(), "alpha · ");
        assert_eq!(span.style.fg, Some(theme.text_fg));
        assert_ne!(
            span.style.fg,
            Some(theme.hint_dim_desc_fg),
            "repo names in Orchestrated work must not be faded like hint text"
        );
    }

    #[test]
    fn draw_terminal_snapshot_cell_wraps_url_cells_with_osc8() {
        let mut buffer = ratatui::buffer::Buffer::with_lines(["x"]);
        let cell = crate::pty::SnapshotCell {
            row: 0,
            col: 0,
            symbol: "h".into(),
            fg: Color::White,
            bg: Color::Reset,
            modifier: Modifier::empty(),
        };

        draw_terminal_snapshot_cell(
            &mut buffer,
            Rect::new(0, 0, 1, 1),
            &cell,
            Style::default().fg(Color::White),
            Some("https://example.com"),
        );

        assert_eq!(
            buffer[(0, 0)].symbol(),
            "\x1b]8;;https://example.com\x1b\\h\x1b]8;;\x1b\\"
        );
        assert_eq!(
            buffer[(0, 0)].diff_option,
            ratatui::buffer::CellDiffOption::ForcedWidth(NonZeroU16::new(1).unwrap())
        );
    }

    #[test]
    fn scrollback_indicator_uses_fractional_label() {
        assert_eq!(
            scrollback_indicator_label(41, 800),
            Some(" 41/800 lines ".to_string())
        );
    }

    #[test]
    fn scrollback_indicator_handles_singular_total() {
        assert_eq!(
            scrollback_indicator_label(1, 1),
            Some(" 1/1 line ".to_string())
        );
    }

    #[test]
    fn scrollback_indicator_hides_at_live_bottom() {
        assert_eq!(scrollback_indicator_label(0, 800), None);
    }

    #[test]
    fn companion_terminal_status_meta_covers_v1_states() {
        assert_eq!(
            companion_terminal_status_meta(CompanionTerminalStatus::NotLaunched),
            ("○", "not launched")
        );
        assert_eq!(
            companion_terminal_status_meta(CompanionTerminalStatus::Running),
            ("●", "running")
        );
        assert_eq!(
            companion_terminal_status_meta(CompanionTerminalStatus::Exited),
            ("◐", "exited")
        );
    }

    #[test]
    fn row_badge_hidden_until_terminal_is_launched() {
        let theme = Theme::default_dark();
        assert!(
            companion_terminal_row_badge(CompanionTerminalStatus::NotLaunched, &theme).is_empty()
        );
        assert!(!companion_terminal_row_badge(CompanionTerminalStatus::Running, &theme).is_empty());
    }

    #[test]
    fn runtime_context_spans_highlight_quoted_values() {
        let prose = Style::default().fg(Color::DarkGray);
        let quoted = Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD);
        let spans = runtime_context_spans(
            "on agent \"foxy-basilisk\" under project \"http-server\"",
            prose,
            quoted,
        );

        assert_eq!(spans.len(), 4);
        assert_eq!(spans[0].content.as_ref(), "on agent ");
        assert_eq!(spans[1].content.as_ref(), "\"foxy-basilisk\"");
        assert_eq!(spans[2].content.as_ref(), " under project ");
        assert_eq!(spans[3].content.as_ref(), "\"http-server\"");
        assert_eq!(spans[0].style, prose);
        assert_eq!(spans[1].style, quoted);
        assert_eq!(spans[3].style, quoted);
    }

    #[test]
    fn path_completion_display_label_handles_unicode_leaf() {
        assert_eq!(path_completion_display_label("/tmp/项目/"), ".../项目/");
    }

    #[test]
    fn path_completion_display_label_keeps_root_without_leaf() {
        assert_eq!(path_completion_display_label("/"), "/");
    }

    #[test]
    fn render_single_line_cursor_input_supports_empty_prefix() {
        let line = render_single_line_cursor_input("", "macro", 2, Color::White, Color::Black);

        assert_eq!(line.spans.len(), 4);
        assert_eq!(line.spans[0].content.as_ref(), "");
        assert_eq!(line.spans[1].content.as_ref(), "ma");
        assert_eq!(line.spans[2].content.as_ref(), "c");
        assert_eq!(line.spans[3].content.as_ref(), "ro");
    }

    #[test]
    fn centered_rect_exact_centers_requested_size() {
        let area = Rect::new(0, 0, 100, 40);
        assert_eq!(centered_rect_exact(56, 9, area), Rect::new(22, 15, 56, 9));
    }

    #[test]
    fn centered_rect_exact_clamps_to_available_area() {
        let area = Rect::new(0, 0, 40, 6);
        assert_eq!(centered_rect_exact(56, 9, area), area);
    }

    #[test]
    fn macro_edit_text_inner_area_accounts_for_borders_and_chrome() {
        let popup = Rect::new(0, 0, 64, 20);

        assert_eq!(macro_edit_text_inner_area(popup), Rect::new(2, 3, 60, 14));
    }

    #[test]
    fn macro_text_input_layout_uses_drawable_inner_height() {
        let popup = Rect::new(0, 0, 64, 20);
        let text = (0..20)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut input = TextInput::with_text(text).with_multiline(8);

        assert_eq!(input.visible_lines().len(), 8);

        sync_macro_text_input_layout(&mut input, popup);

        assert_eq!(input.visible_lines().len(), 14);
        assert_eq!(input.scroll_offset(), 6);
        assert_eq!(
            input.visible_lines().first().map(String::as_str),
            Some("line 6")
        );
        assert_eq!(
            input.visible_lines().last().map(String::as_str),
            Some("line 19")
        );
    }

    #[test]
    fn wrapped_line_count_counts_unwrapped_lines() {
        let lines = vec![Line::from(" short line"), Line::from(" another short line")];

        assert_eq!(wrapped_line_count(&lines, 40, false), 2);
    }

    #[test]
    fn wrapped_line_count_grows_for_narrow_widths() {
        let lines = vec![Line::from(vec![
            Span::raw(" Are you sure you want to delete "),
            Span::styled(
                "very-long-branch-name",
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::raw("?"),
        ])];

        assert!(wrapped_line_count(&lines, 20, false) > 1);
    }

    // ── Unit tests for capitalize ─────────────────────────────────

    #[test]
    fn capitalize_normal_string() {
        assert_eq!(capitalize("claude"), "Claude");
    }

    #[test]
    fn capitalize_already_capitalized() {
        assert_eq!(capitalize("Claude"), "Claude");
    }

    #[test]
    fn capitalize_single_char() {
        assert_eq!(capitalize("c"), "C");
    }

    #[test]
    fn capitalize_empty_string() {
        assert_eq!(capitalize(""), "");
    }

    #[test]
    fn capitalize_all_uppercase() {
        assert_eq!(capitalize("CODEX"), "CODEX");
    }

    // ── Unit tests for pty_cell_colors ────────────────────────────

    #[test]
    fn pty_cell_colors_passes_through_in_interactive_mode() {
        let theme = Theme::default_dark();
        let fg = Color::Rgb(200, 100, 50);
        let bg = Color::Rgb(10, 20, 30);
        assert_eq!(pty_cell_colors(fg, bg, true, &theme), (fg, Some(bg)));
    }

    #[test]
    fn pty_cell_colors_preserves_default_bg_in_interactive_mode() {
        // Color::Reset must pass through so the agent/terminal pane shows
        // whatever the user's CLI configured rather than fighting it with
        // a yvo-themed surface.
        let theme = Theme::default_dark();
        let fg = Color::Rgb(200, 100, 50);
        assert_eq!(
            pty_cell_colors(fg, Color::Reset, true, &theme),
            (fg, Some(Color::Reset))
        );
    }

    #[test]
    fn pty_cell_colors_grayscales_solid_bg_in_non_interactive_mode() {
        let theme = Theme::default_dark();
        let fg = Color::Rgb(200, 100, 50);
        let bg = Color::Rgb(10, 20, 30);
        let (result_fg, result_bg) = pty_cell_colors(fg, bg, false, &theme);
        assert_eq!(result_fg, theme.overlay_dim_fg);
        // Solid CLI-painted backgrounds get grayscaled, marking them as
        // read-only.
        assert_eq!(result_bg, Some(to_grayscale(bg)));
        // Sanity: the grayscale value is a uniform grey, not near-black.
        let expected_l = (0.299 * 10.0_f64 + 0.587 * 20.0 + 0.114 * 30.0).round() as u8;
        assert_eq!(
            result_bg,
            Some(Color::Rgb(expected_l, expected_l, expected_l))
        );
    }

    #[test]
    fn pty_cell_colors_lets_default_bg_show_through_in_non_interactive_mode() {
        let theme = Theme::default_dark();
        let fg = Color::Rgb(200, 100, 50);
        // Cells the CLI emitted with no explicit background return `None`
        // for the bg so the rendering loop leaves the underlying buffer
        // bg untouched — that lets the dim overlay / app surface show
        // through the minimized PTY view, only grayscaling the cells the
        // CLI actually painted.
        assert_eq!(
            pty_cell_colors(fg, Color::Reset, false, &theme),
            (theme.overlay_dim_fg, None)
        );
    }

    #[test]
    fn terminal_snapshot_cell_style_strips_reverse_from_cursor_cell() {
        let theme = Theme::default_dark();
        let cell = crate::pty::SnapshotCell {
            row: 2,
            col: 4,
            symbol: "X".into(),
            fg: Color::White,
            bg: Color::Reset,
            modifier: Modifier::REVERSED | Modifier::BOLD,
        };

        let style = terminal_snapshot_cell_style(
            &cell,
            Some(crate::pty::SnapshotCursor { row: 2, col: 4 }),
            true,
            &theme,
        );

        assert!(
            !style.add_modifier.contains(Modifier::REVERSED),
            "the PTY cursor cell must not paint a second cursor-looking block"
        );
        assert!(
            style.add_modifier.contains(Modifier::BOLD),
            "non-cursor styling on the cursor cell should be preserved"
        );
        assert_eq!(style.fg, Some(theme.input_cursor_fg));
        assert_eq!(style.bg, Some(theme.input_cursor_bg));
    }

    #[test]
    fn terminal_snapshot_cell_style_preserves_reverse_away_from_cursor() {
        let theme = Theme::default_dark();
        let cell = crate::pty::SnapshotCell {
            row: 2,
            col: 4,
            symbol: "X".into(),
            fg: Color::White,
            bg: Color::Reset,
            modifier: Modifier::REVERSED,
        };

        let style = terminal_snapshot_cell_style(
            &cell,
            Some(crate::pty::SnapshotCursor { row: 2, col: 5 }),
            true,
            &theme,
        );

        assert!(
            style.add_modifier.contains(Modifier::REVERSED),
            "reverse-video content away from the active cursor should still render"
        );
    }

    // ── Unit tests for to_grayscale / xterm256_to_rgb ──────────────

    #[test]
    fn to_grayscale_rgb() {
        // Pure red (255,0,0) → luminance ≈ 76
        assert_eq!(to_grayscale(Color::Rgb(255, 0, 0)), Color::Rgb(76, 76, 76));
        // Pure green (0,255,0) → luminance ≈ 150
        assert_eq!(
            to_grayscale(Color::Rgb(0, 255, 0)),
            Color::Rgb(150, 150, 150)
        );
        // Pure white → stays white
        assert_eq!(
            to_grayscale(Color::Rgb(255, 255, 255)),
            Color::Rgb(255, 255, 255)
        );
        // Pure black → stays black
        assert_eq!(to_grayscale(Color::Rgb(0, 0, 0)), Color::Rgb(0, 0, 0));
    }

    #[test]
    fn to_grayscale_indexed() {
        // Index 1 = red (128,0,0) → luminance ≈ 38
        let result = to_grayscale(Color::Indexed(1));
        assert_eq!(result, Color::Rgb(38, 38, 38));
        // Index 244 = grayscale ramp entry → 8 + 10*(244-232) = 128
        assert_eq!(to_grayscale(Color::Indexed(244)), Color::Rgb(128, 128, 128));
    }

    #[test]
    fn to_grayscale_reset_passthrough() {
        assert_eq!(to_grayscale(Color::Reset), Color::Reset);
    }

    #[test]
    fn xterm256_basic_colors() {
        assert_eq!(xterm256_to_rgb(0), (0, 0, 0));
        assert_eq!(xterm256_to_rgb(7), (192, 192, 192));
        assert_eq!(xterm256_to_rgb(15), (255, 255, 255));
    }

    #[test]
    fn xterm256_cube_colors() {
        // Index 16 = (0,0,0)
        assert_eq!(xterm256_to_rgb(16), (0, 0, 0));
        // Index 196 = (255,0,0): (196-16)=180, r=180/36=5, g=0, b=0 → (255,0,0)
        assert_eq!(xterm256_to_rgb(196), (255, 0, 0));
    }

    #[test]
    fn xterm256_grayscale_ramp() {
        assert_eq!(xterm256_to_rgb(232), (8, 8, 8));
        assert_eq!(xterm256_to_rgb(255), (238, 238, 238));
    }

    #[test]
    fn format_bytes_zero() {
        assert_eq!(format_bytes(0), "0 B");
    }

    #[test]
    fn format_bytes_below_kib() {
        assert_eq!(format_bytes(1023), "1023 B");
    }

    #[test]
    fn format_bytes_exactly_one_kib() {
        assert_eq!(format_bytes(1024), "1 KiB");
    }

    #[test]
    fn format_bytes_mib_range() {
        assert_eq!(format_bytes(1024 * 1024), "1.0 MiB");
        assert_eq!(format_bytes(1024 * 1024 * 512), "512.0 MiB");
    }

    #[test]
    fn format_bytes_gib_range() {
        assert_eq!(format_bytes(1024 * 1024 * 1024), "1.0 GiB");
        assert_eq!(format_bytes(1024 * 1024 * 1024 * 3), "3.0 GiB");
    }

    #[test]
    fn path_completion_display_label_shows_folder_only() {
        assert_eq!(
            path_completion_display_label("/Users/patrick/project/"),
            ".../project/"
        );
    }

    #[test]
    fn truncate_status_text_ascii_short_enough() {
        assert_eq!(truncate_status_text("hello", 10), "hello");
    }

    #[test]
    fn truncate_status_text_ascii_exact_fit() {
        assert_eq!(truncate_status_text("hello", 5), "hello");
    }

    #[test]
    fn truncate_status_text_ascii_truncated() {
        assert_eq!(truncate_status_text("hello world", 6), "hello…");
    }

    #[test]
    fn truncate_status_text_multibyte_no_panic() {
        // Box-drawing char ─ is 3 bytes but 1 char.
        let text = "Copied: ─────end";
        let result = truncate_status_text(text, 10);
        assert_eq!(result.chars().count(), 10);
        assert!(result.ends_with('…'));
    }

    #[test]
    fn truncate_status_text_block_characters() {
        // Block characters like ██▛▘ are multi-byte; slicing by byte would panic.
        let text = "██▛▘ Opus 4.6 (1M context) · Claude Max";
        let result = truncate_status_text(text, 12);
        assert_eq!(result.chars().count(), 12);
        assert!(result.ends_with('…'));
    }

    #[test]
    fn truncate_status_text_available_zero() {
        assert_eq!(truncate_status_text("hello", 0), "");
    }

    #[test]
    fn truncate_status_text_available_one() {
        assert_eq!(truncate_status_text("hello", 1), "…");
    }

    #[test]
    fn truncate_status_text_empty_input() {
        assert_eq!(truncate_status_text("", 10), "");
    }

    #[test]
    fn status_footer_lines_allows_at_most_two_status_rows() {
        assert_eq!(status_footer_lines("short", 40), 1);
        assert_eq!(status_footer_lines("this message is too wide", 10), 2);
        assert_eq!(status_footer_lines("anything", 0), 1);
    }

    #[test]
    fn truncate_to_width_respects_wide_characters() {
        let result = truncate_to_width("ab界cd", 4);

        assert_eq!(result, "ab…");
        assert!(display_width(&result) <= 4);
    }

    #[test]
    fn pad_to_display_width_pads_and_truncates() {
        assert_eq!(pad_to_display_width("abc", 6), "abc   ");
        assert_eq!(pad_to_display_width("abcdef", 4), "abc…");

        let padded = pad_to_display_width("日本", 4);
        assert_eq!(display_width(&padded), 4);
    }

    #[test]
    fn macro_target_cell_keeps_space_before_description() {
        for surface in [
            MacroSurface::Agent,
            MacroSurface::Terminal,
            MacroSurface::Both,
            MacroSurface::Starting,
        ] {
            for submit in [false, true] {
                let cell = macro_target_cell(surface, submit);

                assert_eq!(display_width(&cell), MACRO_TARGET_COL);
            }

            // The submit marker must not touch the description column.
            assert!(macro_target_cell(surface, true).ends_with("   "));
        }
    }

    #[test]
    fn macro_description_line_prefers_description() {
        assert_eq!(
            macro_description_line("Review the diff", "some long text"),
            "Review the diff"
        );
        assert_eq!(
            macro_description_line("  Review\nthe diff  ", "unused"),
            "Review the diff"
        );
    }

    #[test]
    fn macro_description_line_falls_back_to_text_preview() {
        assert_eq!(
            macro_description_line("", "first line\nsecond line"),
            "first line↵second line"
        );
        assert_eq!(macro_description_line("   ", "prompt text"), "prompt text");
    }

    #[test]
    fn ellipsize_middle_display_respects_wide_characters() {
        let result = ellipsize_middle_display("src/界界界/file.rs", 10);

        assert!(display_width(&result) <= 10);
        assert!(result.contains("..."));
    }

    #[test]
    fn draw_text_cells_stops_before_wide_character_would_overflow() {
        let mut buffer = ratatui::buffer::Buffer::empty(Rect::new(0, 0, 4, 1));
        let used = draw_text_cells(
            &mut buffer,
            0,
            0,
            3,
            "ab界",
            Style::default().fg(Color::White),
        );

        assert_eq!(used, 2);
        assert_eq!(buffer[(0, 0)].symbol(), "a");
        assert_eq!(buffer[(1, 0)].symbol(), "b");
        assert_eq!(buffer[(2, 0)].symbol(), " ");
    }

    #[test]
    fn draw_terminal_snapshot_cell_clears_wide_character_spacer() {
        let mut buffer = ratatui::buffer::Buffer::with_lines(["abcd"]);
        let cell = crate::pty::SnapshotCell {
            row: 0,
            col: 1,
            symbol: "界".into(),
            fg: Color::White,
            bg: Color::Reset,
            modifier: Modifier::empty(),
        };

        draw_terminal_snapshot_cell(
            &mut buffer,
            Rect::new(0, 0, 4, 1),
            &cell,
            Style::default().fg(Color::White),
            None,
        );

        assert_eq!(buffer[(1, 0)].symbol(), "界");
        assert_eq!(buffer[(2, 0)].symbol(), " ");
    }

    #[test]
    fn draw_terminal_snapshot_cell_does_not_draw_wide_character_past_right_edge() {
        let mut buffer = ratatui::buffer::Buffer::with_lines(["abc│"]);
        let cell = crate::pty::SnapshotCell {
            row: 0,
            col: 2,
            symbol: "界".into(),
            fg: Color::White,
            bg: Color::Reset,
            modifier: Modifier::empty(),
        };

        draw_terminal_snapshot_cell(
            &mut buffer,
            Rect::new(0, 0, 3, 1),
            &cell,
            Style::default().fg(Color::White),
            None,
        );

        assert_eq!(buffer[(2, 0)].symbol(), " ");
        assert_eq!(buffer[(3, 0)].symbol(), "│");
    }

    #[test]
    fn unchanged_box_drawing_cells_do_not_produce_diff_output() {
        let prev = ratatui::buffer::Buffer::with_lines(["╭─╮", "│x│", "╰─╯"]);
        let next = prev.clone();

        assert!(
            prev.diff(&next).is_empty(),
            "unchanged ordinary borders must not produce continuous terminal output"
        );
    }

    #[test]
    fn replacing_wide_glyph_with_border_repaints_trailing_cell() {
        let mut prev = ratatui::buffer::Buffer::empty(Rect::new(0, 0, 3, 1));
        prev[(1, 0)].set_symbol("界");
        let mut next = ratatui::buffer::Buffer::empty(Rect::new(0, 0, 3, 1));
        next[(1, 0)].set_symbol("x");
        next[(2, 0)].set_symbol("│");

        let diff = prev.diff(&next);
        assert!(
            diff.iter()
                .any(|(x, y, cell)| *x == 2 && *y == 0 && cell.symbol() == "│"),
            "the trailing border must be emitted after replacing a wide glyph"
        );
    }
    fn render_rows_for_app(app: &mut App, width: u16, height: u16) -> String {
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
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn overlay_test_app() -> App {
        let project = crate::app::test_support::test_project("project-1", "demo", "/tmp/demo");
        let session = crate::app::test_support::test_session("session-1", "project-1", "/tmp/demo");
        let mut app = crate::app::test_support::new_test_app(
            crate::app::test_support::test_bindings(),
            vec![project],
            vec![session],
        );
        app.rebuild_left_items();
        app
    }

    #[test]
    fn render_changes_pane_shows_fork_point_title_and_upstream_banner() {
        let mut app = overlay_test_app();
        let session_id = app.sessions[0].id.clone();
        app.selected_left = app
            .left_items()
            .iter()
            .position(|item| matches!(item, LeftItem::Session(_)))
            .expect("session row");
        app.change_bases.insert(
            session_id.clone(),
            crate::app::test_support::test_change_base(3),
        );

        let (first, second) =
            upstream_base_banner_lines(&crate::app::test_support::test_change_base(3), "Ctrl-r");
        assert_eq!(first, "↑ origin/main is 3 commits ahead");
        assert_eq!(second, "Not shown below · Ctrl-r to rebase");

        let rendered = render_rows_for_app(&mut app, 120, 40);
        assert!(rendered.contains("Changes vs main"), "{rendered}");
        assert!(rendered.contains("origin/main is 3 commits"), "{rendered}");
        assert!(rendered.contains("Not shown below"), "{rendered}");
        assert!(rendered.contains("↑3"), "{rendered}");
        assert!(!rendered.contains("press Ctrl-r to rebase"), "{rendered}");

        app.change_bases
            .insert(session_id, crate::app::test_support::test_change_base(0));
        let rendered = render_rows_for_app(&mut app, 120, 40);
        assert!(rendered.contains("Changes vs main"), "{rendered}");
        assert!(!rendered.contains("is 3 commits ahead"), "{rendered}");
        assert!(!rendered.contains("Not shown below"), "{rendered}");
    }

    #[test]
    fn render_help_overlay_shows_sections_and_tracks_scroll_metrics() {
        let mut app = overlay_test_app();
        app.help_scroll = Some(0);
        let rendered = render_rows_for_app(&mut app, 120, 40);
        assert!(rendered.contains("Help"), "{rendered}");
        assert!(rendered.contains("About yvo"));
        assert!(rendered.contains("Keybindings"));
        assert!(app.last_help_lines > 0);
        assert!(app.last_help_height > 0);

        app.help_scroll = Some(9999);
        let _ = render_rows_for_app(&mut app, 120, 40);
        app.help_scroll = Some(0);
        let _ = render_rows_for_app(&mut app, 20, 6);
    }

    #[test]
    fn render_edit_macros_covers_list_edit_stages_and_delete_confirmation() {
        let mut app = overlay_test_app();
        let entry = MacroEditorEntry {
            name: "ship".to_string(),
            description: "Commit and push".to_string(),
            text: "git commit".to_string(),
            surface: MacroSurface::Agent,
            submit: true,
            focus_on_launch: Some(true),
            ask_name: false,
        };

        app.prompt = PromptState::EditMacros {
            entries: Vec::new(),
            selected: 0,
            editing: None,
            pending_delete: None,
        };
        let rendered = render_rows_for_app(&mut app, 120, 40);
        assert!(rendered.contains("Text Macros"), "{rendered}");
        assert!(rendered.contains("No macros defined"));

        app.prompt = PromptState::EditMacros {
            entries: vec![entry],
            selected: 0,
            editing: None,
            pending_delete: None,
        };
        let rendered = render_rows_for_app(&mut app, 120, 40);
        assert!(rendered.contains("Text Macros"));
        assert!(rendered.contains("ship"));
        assert!(rendered.contains("Commit and push"));

        let edit_state = |stage: MacroEditStage| MacroEditState {
            id: None,
            name_input: TextInput::with_text("ship".to_string()),
            description_input: TextInput::with_text("Commit and push".to_string()),
            text_input: TextInput::with_text("git commit".to_string()).with_multiline(4),
            surface: MacroSurface::Starting,
            submit: true,
            focus_on_launch: Some(true),
            ask_name: true,
            stage,
        };
        app.prompt = PromptState::EditMacros {
            entries: Vec::new(),
            selected: 0,
            editing: Some(edit_state(MacroEditStage::Name)),
            pending_delete: None,
        };
        let rendered = render_rows_for_app(&mut app, 120, 40);
        assert!(rendered.contains("New Macro"));
        assert!(rendered.contains("Name (identifies this macro):"));
        assert!(rendered.contains("Focus on launch:"));
        assert!(rendered.contains("Ask for agent name:"));

        app.prompt = PromptState::EditMacros {
            entries: Vec::new(),
            selected: 0,
            editing: Some(edit_state(MacroEditStage::Description)),
            pending_delete: None,
        };
        let rendered = render_rows_for_app(&mut app, 120, 40);
        assert!(rendered.contains("Description (optional"));
        assert!(rendered.contains("Target:"));

        app.prompt = PromptState::EditMacros {
            entries: Vec::new(),
            selected: 0,
            editing: Some(MacroEditState {
                surface: MacroSurface::Agent,
                stage: MacroEditStage::Text,
                ..edit_state(MacroEditStage::Text)
            }),
            pending_delete: None,
        };
        let rendered = render_rows_for_app(&mut app, 120, 40);
        assert!(rendered.contains("Text for the agent macro:"));
        assert!(rendered.contains("Enter after sending:"));

        app.prompt = PromptState::EditMacros {
            entries: Vec::new(),
            selected: 0,
            editing: None,
            pending_delete: Some(PendingMacroDelete {
                name: "ship".to_string(),
                confirm_selected: false,
            }),
        };
        let _ = render_rows_for_app(&mut app, 120, 40);
        app.prompt = PromptState::EditMacros {
            entries: Vec::new(),
            selected: 0,
            editing: None,
            pending_delete: Some(PendingMacroDelete {
                name: "ship".to_string(),
                confirm_selected: true,
            }),
        };
        let rendered = render_rows_for_app(&mut app, 120, 40);
        assert!(rendered.contains("Delete Macro"));
        assert!(rendered.contains("Are you sure you want to delete"));
        assert!(rendered.contains("Cancel"));
        assert!(rendered.contains("Delete"));
        assert!(matches!(
            app.overlay_layout.active,
            OverlayMouseLayout::ConfirmDeleteMacro { .. }
        ));
    }

    #[test]
    fn render_resource_monitor_draws_rows_children_and_expansion_state() {
        let mut app = overlay_test_app();
        let rows = vec![
            ResourceStats {
                label: "TOTAL".to_string(),
                pid: Some(100),
                cpu_percent: 3.5,
                rss_bytes: 4096,
                process_count: 2,
                children: Vec::new(),
            },
            ResourceStats {
                label: "agent".to_string(),
                pid: Some(101),
                cpu_percent: 1.5,
                rss_bytes: 2048,
                process_count: 1,
                children: vec![ProcessInfo {
                    name: "worker-child".to_string(),
                    pid: 102,
                    cpu_percent: 0.5,
                    rss_bytes: 1024,
                }],
            },
        ];
        let mut expanded = HashSet::new();
        expanded.insert(101);
        app.prompt = PromptState::ResourceMonitor {
            rows: rows.clone(),
            scroll_offset: 0,
            selected_row: 1,
            expanded: expanded.clone(),
            last_refresh: Instant::now(),
            first_sample: true,
        };
        let rendered = render_rows_for_app(&mut app, 120, 35);
        assert!(rendered.contains("Resource Monitor"), "{rendered}");
        assert!(rendered.contains("TOTAL"));
        assert!(rendered.contains("agent"));
        assert!(rendered.contains("worker-child"));
        assert!(rendered.contains("▼"));
        assert!(rendered.contains("~3.5%"));
        assert!(matches!(
            app.overlay_layout.active,
            OverlayMouseLayout::ResourceMonitor { .. }
        ));

        app.prompt = PromptState::ResourceMonitor {
            rows,
            scroll_offset: 0,
            selected_row: 1,
            expanded: HashSet::new(),
            last_refresh: Instant::now(),
            first_sample: false,
        };
        let rendered = render_rows_for_app(&mut app, 120, 35);
        assert!(rendered.contains("▶"));
        assert!(!rendered.contains("worker-child"));
        assert!(rendered.contains("3.5%"));
    }

    #[test]
    fn render_fullscreen_startup_log_search_bar_and_selection() {
        let mut app = overlay_test_app();
        app.fullscreen_overlay = FullscreenOverlay::StartupLog;
        app.startup_log_viewer = Some(StartupLogViewer {
            scope_label: "project demo".to_string(),
            path: Some(PathBuf::from("/tmp/demo.log")),
            display_name: "demo.log".to_string(),
            content: "first line\nsecond matching line\nthird line\n".to_string(),
            scroll_offset: 1,
            search: TextInput::with_text("matching".to_string()),
            searching: true,
        });
        app.terminal_selection = Some(TerminalSelection {
            anchor: TermGridPos { row: 0, col: 0 },
            end: TermGridPos { row: 0, col: 4 },
            dragging: false,
        });
        let rendered = render_rows_for_app(&mut app, 120, 35);
        assert!(rendered.contains("Startup command log"), "{rendered}");
        assert!(rendered.contains("Search log"));
        assert!(rendered.contains("matching"));

        app.startup_log_viewer.as_mut().unwrap().searching = false;
        app.terminal_selection = None;
        let rendered = render_rows_for_app(&mut app, 120, 35);
        assert!(rendered.contains("Startup command log"));
        assert!(rendered.contains("search"));
        assert!(rendered.contains("Open file"));
    }

    #[test]
    fn render_terminal_placeholder_covers_terminal_statuses() {
        let mut app = overlay_test_app();
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let render = |app: &mut App, status: CompanionTerminalStatus, command: Option<&str>| {
            let mut terminal = Terminal::new(TestBackend::new(80, 20)).expect("terminal");
            terminal
                .draw(|frame| {
                    app.render_terminal_placeholder(
                        frame,
                        Rect::new(0, 0, 80, 20),
                        status,
                        command,
                    );
                })
                .expect("render placeholder");
            terminal
                .backend()
                .buffer()
                .content
                .chunks(80)
                .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let rendered = render(&mut app, CompanionTerminalStatus::NotLaunched, Some("bash"));
        assert!(rendered.contains("Companion terminal not launched"));
        assert!(rendered.contains("Launch bash explicitly"));

        let rendered = render(&mut app, CompanionTerminalStatus::Running, None);
        assert!(rendered.contains("Companion terminal"));
        assert!(rendered.contains("PTY is alive"));

        let rendered = render(&mut app, CompanionTerminalStatus::Exited, None);
        assert!(rendered.contains("Companion terminal exited"));
        assert!(rendered.contains("Relaunch it explicitly"));
    }

    #[test]
    fn render_commit_input_covers_empty_focused_text_and_overlay_states() {
        let mut app = overlay_test_app();
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let render_commit = |app: &mut App, focused: bool| {
            app.input_target = if focused {
                InputTarget::CommitMessage
            } else {
                InputTarget::None
            };
            let mut terminal = Terminal::new(TestBackend::new(60, 14)).expect("terminal");
            terminal
                .draw(|frame| {
                    app.render_commit_input_inner(frame, Rect::new(0, 0, 60, 14), focused);
                })
                .expect("render commit input");
            terminal
                .backend()
                .buffer()
                .content
                .chunks(60)
                .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n")
        };

        app.commit_input = TextInput::new()
            .with_multiline(4)
            .with_placeholder("Type your commit message");
        let rendered = render_commit(&mut app, true);
        assert!(rendered.contains("Commit Message"));
        assert!(rendered.contains("Type your commit message"));
        assert!(rendered.contains("Exit"));

        app.commit_input = TextInput::new();
        let rendered = render_commit(&mut app, false);
        assert!(rendered.contains("Commit Message"));
        assert!(rendered.contains("Edit"));
        assert!(rendered.contains("Commit"));

        app.commit_input = TextInput::with_text("feat: add commit input".to_string())
            .with_multiline(4)
            .with_placeholder("Type your commit message");
        let rendered = render_commit(&mut app, true);
        assert!(rendered.contains("feat: add commit input"));

        app.commit_input
            .set_overlay("Generating commit message\u{2026}");
        let rendered = render_commit(&mut app, true);
        assert!(rendered.contains("Generating commit message"));
    }

    #[test]
    fn render_prompt_covers_simple_modal_variants() {
        let mut app = overlay_test_app();
        let default_theme = crate::theme::ThemeListing {
            id: "yvo_dark".to_string(),
            display_name: "yvo_dark".to_string(),
            source: crate::theme::ThemeSource::Bundled,
        };
        let project = crate::app::test_support::test_project("project-1", "demo", "/tmp/demo");
        let key = crate::model::PrKey::new("github.com", "owner/repo", 7);
        let variants: Vec<(PromptState, &str)> = vec![
            (
                PromptState::ChangeTheme(ChangeThemePrompt {
                    options: vec![default_theme],
                    selected: 0,
                    current: "yvo_dark".to_string(),
                }),
                "Change Theme",
            ),
            (
                PromptState::ConfigureStartupCommand {
                    project_id: "project-1".to_string(),
                    project_name: "demo".to_string(),
                    input: TextInput::with_text("echo hi".to_string()),
                },
                "Configure Startup Command",
            ),
            (
                PromptState::ConfigureProjectEnv {
                    project_id: "project-1".to_string(),
                    project_name: "demo".to_string(),
                    input: TextInput::with_text("A=1".to_string()),
                },
                "Configure Project Environment",
            ),
            (
                PromptState::ConfigureGlobalEnv {
                    project_name: "All projects".to_string(),
                    input: TextInput::with_text("A=1".to_string()),
                },
                "Configure Global Environment",
            ),
            (
                PromptState::ConfirmQuit {
                    agent_count: 2,
                    terminal_count: 1,
                    confirm_selected: false,
                },
                "Quit yvo",
            ),
            (
                PromptState::ConfirmQuit {
                    agent_count: 0,
                    terminal_count: 0,
                    confirm_selected: true,
                },
                "Quit yvo",
            ),
            (
                PromptState::ConfirmDeleteTerminal {
                    terminal_id: "term-1".to_string(),
                    terminal_label: "shell".to_string(),
                    confirm_selected: false,
                },
                "Delete Terminal",
            ),
            (
                PromptState::ConfirmDeleteTerminal {
                    terminal_id: "term-1".to_string(),
                    terminal_label: "shell".to_string(),
                    confirm_selected: true,
                },
                "Delete Terminal",
            ),
            (
                PromptState::ConfirmDiscardFile {
                    file_path: "src/main.rs".to_string(),
                    is_untracked: false,
                    confirm_selected: false,
                },
                "Discard Changes",
            ),
            (
                PromptState::ConfirmDiscardFile {
                    file_path: "new.txt".to_string(),
                    is_untracked: true,
                    confirm_selected: true,
                },
                "Discard Changes",
            ),
            (
                PromptState::DebugInput {
                    lines: vec![Line::raw("Input Debugger"), Line::raw("debug line two")],
                    scroll_offset: 0,
                },
                "Input Debugger",
            ),
            (
                PromptState::RenameSession {
                    session_id: "session-1".to_string(),
                    input: TextInput::with_text("renamed".to_string()),
                    rename_branch: true,
                },
                "Rename Agent",
            ),
            (
                PromptState::RenameSession {
                    session_id: "session-1".to_string(),
                    input: TextInput::with_text("renamed".to_string()),
                    rename_branch: false,
                },
                "Rename Agent",
            ),
            (
                PromptState::PromoteStartingPoint {
                    session_id: "starting-1".to_string(),
                    session_label: "Starting".to_string(),
                    input: TextInput::with_text("/tmp/new-project".to_string()),
                },
                "Promote Starting Point to Project",
            ),
            (
                PromptState::PickStartingProject {
                    session_id: "starting-1".to_string(),
                    session_label: "Starting".to_string(),
                    projects: vec![project.clone()],
                    selected: 0,
                    filter: TextInput::new(),
                },
                "Attach Starting Point to Project",
            ),
            (
                PromptState::PullRequestInput {
                    project: project.clone(),
                    input: TextInput::with_text("42".to_string()),
                    purpose: PullRequestPromptPurpose::NewAgent,
                },
                "PR",
            ),
            (
                PromptState::PullRequestInput {
                    project,
                    input: TextInput::with_text("43".to_string()),
                    purpose: PullRequestPromptPurpose::LinkStackParent { child: key },
                },
                "PR",
            ),
            (PromptState::WorktreeCleanupStart, "Cleanup Workspaces"),
            (
                PromptState::WorktreeCleanupSummary {
                    removed: Vec::new(),
                    failed: Vec::new(),
                    scroll_offset: 0,
                },
                "Cleanup Complete",
            ),
            (
                PromptState::ConfigReloadFailed {
                    error: "unknown action".to_string(),
                    recover_old_config: true,
                    focus: ConfigReloadFailedFocus::Checkbox,
                },
                "Reload Config Failed",
            ),
            (
                PromptState::ConfigReloadFailed {
                    error: "unknown\naction".to_string(),
                    recover_old_config: false,
                    focus: ConfigReloadFailedFocus::Apply,
                },
                "Reload Config Failed",
            ),
            (
                PromptState::ConfirmDeleteAgent {
                    session_id: "session-1".to_string(),
                    branch_name: "branch".to_string(),
                    focus: DeleteAgentFocus::Cancel,
                },
                "Delete Agent",
            ),
            (
                PromptState::ConfirmDeleteAgent {
                    session_id: "session-1".to_string(),
                    branch_name: "branch".to_string(),
                    focus: DeleteAgentFocus::Delete,
                },
                "Delete Agent",
            ),
            (
                PromptState::ConfirmUseExistingBranch {
                    request: CreateAgentRequest::Starting {
                        project: crate::app::test_support::test_project(
                            "project-1",
                            "demo",
                            "/tmp/demo",
                        ),
                        custom_name: None,
                        focus_on_ready: false,
                        initial_prompt: None,
                    },
                    branch_name: "existing".to_string(),
                    location: crate::git::BranchLocation::Local,
                    role: crate::model::AgentRole::Worker,
                    confirm_selected: false,
                },
                "Branch Already Exists",
            ),
            (
                PromptState::ConfirmUseExistingBranch {
                    request: CreateAgentRequest::Starting {
                        project: crate::app::test_support::test_project(
                            "project-1",
                            "demo",
                            "/tmp/demo",
                        ),
                        custom_name: None,
                        focus_on_ready: false,
                        initial_prompt: None,
                    },
                    branch_name: "existing".to_string(),
                    location: crate::git::BranchLocation::Remote,
                    role: crate::model::AgentRole::Worker,
                    confirm_selected: true,
                },
                "Branch Already Exists",
            ),
        ];

        for (state, expected) in variants {
            app.prompt = state;
            let rendered = render_rows_for_app(&mut app, 120, 40);
            assert!(
                rendered.contains(expected),
                "expected {expected:?} in rendered overlay:\n{rendered}"
            );
        }
    }
}
