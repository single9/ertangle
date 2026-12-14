//! Project strip: the left of the header's first row, showing every project's state, so a
//! project waiting for the user is noticed without opening the picker. It only renders and drives
//! the existing project scope; it is not a mode of its own.

use std::collections::BTreeMap;

use ertangle_core::{Session, SessionStatus, State};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame as TuiFrame;
use tr::tr;
use unicode_width::UnicodeWidthStr;

use crate::app::{truncate_width, App};

/// Whether the session is blocked on the user (question or permission prompt).
pub(crate) fn is_waiting(state: &State, s: &Session) -> bool {
    s.status == SessionStatus::WaitingApproval
        || state
            .pending_permissions
            .values()
            .any(|p| p.session == s.id)
        || state.pending_questions.values().any(|q| q.session == s.id)
}

/// Session counts of one project, by the states the strip reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub(crate) waiting: usize,
    /// Failed (including agents that ran out of quota) and not looked at yet.
    pub(crate) failed: usize,
    pub(crate) running: usize,
}

impl Counts {
    fn add(&mut self, state: &State, s: &Session, seen: bool) {
        let n = if s.status.is_live() && is_waiting(state, s) {
            &mut self.waiting
        } else if s.status == SessionStatus::Failed && !seen {
            &mut self.failed
        } else if matches!(s.status, SessionStatus::Busy | SessionStatus::Starting) {
            &mut self.running
        } else {
            return;
        };
        *n = n.saturating_add(1);
    }

    /// Waiting carries its count, the number of things to answer. Failed and running are marks
    /// only: that something failed or runs matters, how many does not.
    fn badges(&self) -> String {
        let mut out = String::new();
        if self.waiting > 0 {
            out.push_str(&format!(" ⏸{}", self.waiting));
        }
        if self.failed > 0 {
            out.push_str(" ✗");
        }
        if self.running > 0 {
            out.push_str(" ●");
        }
        out
    }
}

/// The scope a chip switches to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    All,
    /// Project root (single host).
    Root(String),
    /// Cross-host logical project (multiple hosts).
    Logical(String),
    /// The "+N" overflow marker: opens the project picker.
    Picker,
}

#[derive(Clone, Debug)]
pub(crate) struct Entry {
    pub(crate) target: Target,
    pub(crate) name: String,
    pub(crate) counts: Counts,
    pub(crate) current: bool,
    /// Digit key that jumps to this chip: `0` for all projects, `1`-`9` for the first nine.
    pub(crate) key: Option<char>,
}

/// The key a session's project has in the strip: the logical project across hosts, else its root.
fn project_key(app: &App, multi: bool, host: &str, s: &Session) -> String {
    let root = s.project_root();
    if multi {
        app.resolve_logical_project(host, root)
    } else {
        root.to_string()
    }
}

/// Record the failures the user is looking at, so the strip stops reporting them: those of the
/// project in scope and the selected session. A session that is no longer failed is forgotten,
/// so a later failure shows again. Written to `seen_failures_path` when it changes.
pub(crate) fn mark_seen_failures(app: &mut App) {
    let multi = app.has_multiple_hosts();
    let scope = if multi {
        app.effective_project_scope()
    } else if app.scope_here {
        Some(app.home_project.clone())
    } else {
        None
    };
    let selected = app.selected_id();
    // Runs on every frame: allocate only when something actually changes.
    let mut looked_at = Vec::new();
    let mut recovered = Vec::new();
    for (host, state) in app.host_states() {
        for s in state.sessions.values() {
            let seen = app.seen_failures.contains(&s.id);
            if s.status != SessionStatus::Failed {
                // Forget only sessions known to have left the failed state: a host that has not
                // connected yet, or a state that has not arrived, must not wipe what was kept
                // from the last run.
                if seen {
                    recovered.push(s.id.clone());
                }
                continue;
            }
            if seen {
                continue;
            }
            let in_scope = scope.as_deref() == Some(project_key(app, multi, host, s).as_str());
            if in_scope || selected.as_deref() == Some(s.id.as_str()) {
                looked_at.push(s.id.clone());
            }
        }
    }
    if looked_at.is_empty() && recovered.is_empty() {
        return;
    }
    for id in &recovered {
        app.seen_failures.remove(id);
    }
    app.seen_failures.extend(looked_at);
    save_seen_failures(app, &recovered);
}

/// Most ids kept between runs; sessions removed for good leave their id behind.
const SEEN_FAILURES_KEPT: usize = 2000;

/// Read the failures looked at in earlier runs from `path` and keep writing changes there.
pub(crate) fn load_seen_failures(app: &mut App, path: std::path::PathBuf) {
    let ids: Vec<String> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    app.seen_failures.extend(ids);
    app.seen_failures_path = Some(path);
}

/// At most `keep` ids, those of sessions that still exist first: session ids are random, so
/// the set has no age order, and an id whose session is gone for good is the one to lose.
fn cap_seen_failures(
    ids: std::collections::BTreeSet<&String>,
    live: impl Fn(&str) -> bool,
    keep: usize,
) -> Vec<&String> {
    let (mut kept, gone): (Vec<&String>, Vec<&String>) =
        ids.into_iter().partition(|id| live(id.as_str()));
    kept.extend(gone);
    kept.truncate(keep);
    kept
}

/// Write the set to its file. Called only when the set changed. Another TUI may have written
/// since this one read the file, so its ids are merged in, except those this TUI just saw recover.
fn save_seen_failures(app: &App, recovered: &[String]) {
    let Some(path) = &app.seen_failures_path else {
        return;
    };
    let on_disk: Vec<String> = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let mut ids: std::collections::BTreeSet<&String> = app.seen_failures.iter().collect();
    ids.extend(on_disk.iter().filter(|id| !recovered.contains(id)));
    let states = app.host_states();
    let live = |id: &str| states.iter().any(|(_, st)| st.sessions.contains_key(id));
    let ids = cap_seen_failures(ids, live, SEEN_FAILURES_KEPT);
    let Ok(text) = serde_json::to_string(&ids) else {
        return;
    };
    if let Some(dir) = path.parent() {
        // Best effort: without the file the marks come back on the next start, nothing more.
        let _ = std::fs::create_dir_all(dir);
    }
    // Write beside the file and rename, so a reader never sees half a file.
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp); // best effort clean-up of the temporary file
    }
}

/// "All projects" followed by every project of the picker, in name order so chips stay put.
/// Empty when there are fewer than two projects.
pub(crate) fn entries(app: &App) -> Vec<Entry> {
    let multi = app.has_multiple_hosts();
    let mut counts: BTreeMap<String, Counts> = BTreeMap::new();
    for (host, state) in app.host_states() {
        for s in state.sessions.values() {
            let seen = app.seen_failures.contains(&s.id);
            counts
                .entry(project_key(app, multi, host, s))
                .or_default()
                .add(state, s, seen);
        }
    }
    let mut projects: Vec<Entry> = if multi {
        let scope = app.effective_project_scope();
        app.all_logical_project_entries()
            .into_iter()
            .map(|p| Entry {
                counts: counts.get(&p.name).copied().unwrap_or_default(),
                current: scope.as_deref() == Some(p.name.as_str()),
                target: Target::Logical(p.name.clone()),
                name: p.name,
                key: None,
            })
            .collect()
    } else {
        app.all_project_entries()
            .into_iter()
            .filter(|(key, ..)| !key.root.trim().is_empty())
            .map(|(key, name, ..)| Entry {
                counts: counts.get(&key.root).copied().unwrap_or_default(),
                current: app.scope_here && key.root == app.home_project,
                target: Target::Root(key.root),
                name,
                key: None,
            })
            .collect()
    };
    if projects.len() < 2 {
        return Vec::new();
    }
    projects.sort_by_cached_key(|e| (e.name.to_lowercase(), e.name.clone()));
    let all = Entry {
        target: Target::All,
        name: tr!("全部"),
        counts: Counts::default(),
        current: !projects.iter().any(|e| e.current),
        key: None,
    };
    let mut entries: Vec<Entry> = std::iter::once(all).chain(projects).collect();
    for (e, key) in entries.iter_mut().zip('0'..='9') {
        e.key = Some(key);
    }
    entries
}

/// One chip as drawn: its digit key, the name and its badges, padded so a filled chip reads as a
/// pill.
fn chip_text(e: &Entry, cap: usize) -> String {
    let key = e.key.map(|k| format!("{k} ")).unwrap_or_default();
    let name = truncate_width(&e.name, cap);
    format!(" {key}{name}{} ", e.counts.badges())
}

/// Unfilled columns between two chips, so neighbouring pills do not run together.
const GAP: usize = 1;

/// Columns a chip takes on the line, gap included.
fn chip_width(text: &str) -> usize {
    text.width().saturating_add(GAP)
}

/// Lower ranks are kept first when not every chip fits.
fn keep_rank(e: &Entry) -> u8 {
    match (e.current, e.counts) {
        (_, c) if c.waiting > 0 => 0,
        (true, _) => 1,
        (_, c) if c.failed > 0 => 2,
        (_, c) if c.running > 0 => 3,
        _ if e.target != Target::All => 4,
        _ => 5,
    }
}

/// Narrowest width that still shows every chip (names shortened as far as `fit` goes).
pub(crate) fn min_width(entries: &[Entry]) -> usize {
    entries.iter().map(|e| chip_width(&chip_text(e, 6))).sum()
}

/// Chips to draw for `width` columns: names are shortened first, then whole chips are hidden
/// (those needing attention last) and counted in a trailing "+N".
pub(crate) fn fit(entries: &[Entry], width: usize) -> Vec<(Target, String, Counts, bool)> {
    let chip = |e: &Entry, cap| (e.target.clone(), chip_text(e, cap), e.counts, e.current);
    for cap in [usize::MAX, 16, 12, 10, 8, 6] {
        let total: usize = entries.iter().map(|e| chip_width(&chip_text(e, cap))).sum();
        if total <= width {
            return entries.iter().map(|e| chip(e, cap)).collect();
        }
    }
    // Room for the widest possible "+N ⏸" marker.
    let budget = width.saturating_sub(chip_width(&format!(" +{} ⏸ ", entries.len())));
    let mut order: Vec<usize> = (0..entries.len()).collect();
    order.sort_by_key(|&i| entries.get(i).map(keep_rank));
    let mut used = 0usize;
    let mut kept = vec![false; entries.len()];
    for i in order {
        let Some(e) = entries.get(i) else { continue };
        let w = chip_width(&chip_text(e, 6));
        if used.saturating_add(w) > budget {
            break;
        }
        used = used.saturating_add(w);
        if let Some(k) = kept.get_mut(i) {
            *k = true;
        }
    }
    let mut out = Vec::new();
    let mut hidden = Counts::default();
    let mut hidden_n = 0usize;
    for (e, keep) in entries.iter().zip(kept) {
        if keep {
            out.push(chip(e, 6));
        } else {
            hidden_n = hidden_n.saturating_add(1);
            hidden.waiting = hidden.waiting.saturating_add(e.counts.waiting);
        }
    }
    let mark = if hidden.waiting > 0 { " ⏸" } else { "" };
    out.push((
        Target::Picker,
        format!(" +{hidden_n}{mark} "),
        hidden,
        false,
    ));
    out
}

/// Draw the chips into `area` and return the columns they take, the trailing gap excluded.
pub(crate) fn draw(f: &mut TuiFrame, area: Rect, app: &mut App, entries: &[Entry]) -> u16 {
    let theme = &app.theme;
    let mut spans = Vec::new();
    let mut areas = Vec::new();
    let mut x = area.x;
    for (target, text, counts, current) in fit(entries, area.width as usize) {
        let w = u16::try_from(text.width()).unwrap_or(u16::MAX);
        let visible = w.min(area.right().saturating_sub(x));
        if visible > 0 {
            areas.push((Rect::new(x, area.y, visible, 1), target.clone()));
        }
        x = x.saturating_add(w).saturating_add(GAP as u16);
        // The current project and a project waiting for the user are pills: filled with the
        // accent and the warning colour. Everything else is quiet text.
        let fill = if current {
            Some(theme.accent)
        } else if counts.waiting > 0 {
            Some(theme.warn)
        } else {
            None
        };
        if let Some(fill) = fill {
            let style = Style::default()
                .fg(theme.badge_fg(fill))
                .bg(fill)
                .add_modifier(Modifier::BOLD);
            spans.push(Span::styled(text, style));
            spans.push(Span::raw(" ".repeat(GAP)));
            continue;
        }
        let style = Style::default().fg(theme.muted);
        // Colour the failed and running badges on their own.
        let mut rest = text.as_str();
        for (glyph, count, color) in [
            ("✗", counts.failed, theme.error),
            ("●", counts.running, theme.success),
        ] {
            if let Some((before, after)) = rest.rsplit_once(glyph).filter(|_| count > 0) {
                spans.push(Span::styled(before.to_string(), style));
                spans.push(Span::styled(glyph, style.fg(color)));
                rest = after;
            }
        }
        spans.push(Span::styled(rest.to_string(), style));
        spans.push(Span::raw(" ".repeat(GAP)));
    }
    let used = areas
        .last()
        .map_or(0, |(r, _)| r.right().saturating_sub(area.x));
    app.strip_areas = areas;
    f.render_widget(Paragraph::new(Line::from(spans)), area);
    used
}

/// Switch the project scope to `target`.
pub(crate) fn switch(app: &mut App, target: &Target) {
    match target {
        Target::All => crate::menu::switch_to_all_projects(app),
        Target::Logical(name) => app.switch_to_logical_project(name),
        Target::Root(root) => {
            // Roots listed from sessions need not exist on disk any more.
            if app.set_active_project(std::path::Path::new(root)).is_ok() {
                app.sidebar_focus = None;
                app.clamp_selection();
            } else {
                let name = crate::app::project_name(root, &[]);
                app.switch_to_project_root(root, &name);
            }
        }
        Target::Picker => crate::menu::start_project_picker(app),
    }
}

/// Move the scope `delta` chips along the strip, wrapping. Returns `false` when there is no strip.
pub(crate) fn cycle(app: &mut App, delta: isize) -> bool {
    let entries = entries(app);
    let Ok(len) = isize::try_from(entries.len()) else {
        return false;
    };
    let pos = entries
        .iter()
        .position(|e| e.current)
        .and_then(|i| isize::try_from(i).ok())
        .unwrap_or(0);
    let Some(next) = pos
        .saturating_add(delta)
        .checked_rem_euclid(len)
        .and_then(|i| usize::try_from(i).ok())
        .and_then(|i| entries.get(i))
    else {
        return false;
    };
    switch(app, &next.target);
    true
}

/// Switch to the chip whose digit key is `key`. Returns `false` when no chip has that key.
pub(crate) fn jump(app: &mut App, key: char) -> bool {
    let entries = entries(app);
    let Some(entry) = entries.iter().find(|e| e.key == Some(key)) else {
        return false;
    };
    switch(app, &entry.target);
    true
}

#[cfg(test)]
mod seen_failures_tests {
    use super::*;

    #[test]
    fn the_cap_keeps_ids_of_sessions_that_still_exist() {
        let ids = ["ses_a", "ses_b", "ses_c", "ses_d"].map(String::from);
        let set = ids.iter().collect();
        let live = |id: &str| matches!(id, "ses_c" | "ses_d");
        assert_eq!(cap_seen_failures(set, live, 3), ["ses_c", "ses_d", "ses_a"]);
    }
}
