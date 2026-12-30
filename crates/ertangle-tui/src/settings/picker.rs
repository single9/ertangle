//! Two-step pickers for the lists whose entries have parts: handoff targets (agent, then model)
//! and theme colors (token, then color). Nothing has to be typed in a `a:b` or `NAME=VALUE` form.

use crossterm::event::{KeyCode, KeyEvent};
use ertangle_core::AgentKind;
use ertangle_daemon::config::{Config, ListEdit, TomlValue};
use ratatui::style::Color;
use tr::tr;

use super::{
    edit_config_list, installed_agents, invalid_fallback_reason, model_choices_for, theme_locked,
    Item, ListKey, Settings, Sub,
};
use crate::app::App;
use crate::theme::{color_spec, parse_color, parse_palette, Theme, BUILTIN_THEMES, COLOR_TOKENS};

/// Marks a row (or a step) that adds an agent instead of editing the entry of that name.
const ADD: char = '+';
const PALETTE: &str = "project_palette";

/// Colors offered for a token. Any other color can be typed.
const SWATCHES: [&str; 22] = [
    "#ef4444", "#f97316", "#ea9a66", "#f59e0b", "#eab308", "#84cc16", "#22c55e", "#10b981",
    "#14b8a6", "#06b6d4", "#0ea5e9", "#3b82f6", "#6366f1", "#8b5cf6", "#d946ef", "#ec4899",
    "#ffffff", "#d4d4d8", "#a1a1aa", "#52525b", "#27272a", "#000000",
];

impl Item {
    /// Lists edited with a two-step picker.
    pub(crate) fn has_picker(self) -> bool {
        matches!(
            self,
            Item::List(ListKey::HandoffFallback | ListKey::ThemeColors)
        )
    }
}

/// What a color token is used for, in a few words.
fn token_label(token: &str) -> String {
    match token {
        "bg" => tr!("背景"),
        "surface" => tr!("浮層與選取列背景"),
        "border" => tr!("外框"),
        "border_focused" => tr!("焦點外框"),
        "rule" => tr!("分隔線"),
        "underline" => tr!("分頁底線"),
        "title" => tr!("標題"),
        "text" => tr!("主要文字"),
        "body" => tr!("說明文字"),
        "label" => tr!("區塊小標"),
        "muted" => tr!("輔助提示"),
        "dim" => tr!("停用與摺疊項目"),
        "accent" => tr!("主強調色"),
        "accent_secondary" => tr!("次強調色"),
        "success" => tr!("成功"),
        "warn" => tr!("警告"),
        "error" => tr!("錯誤"),
        "info" => tr!("資訊與連結"),
        "diff_add" => tr!("Diff 新增行"),
        "diff_del" => tr!("Diff 刪除行"),
        "diff_hunk" => tr!("Diff 區塊標頭"),
        "code" => tr!("程式碼"),
        "user_prompt" => tr!("你的訊息"),
        "peer_prompt" => tr!("其他 agent 的訊息"),
        PALETTE => tr!("專案區分色"),
        _ => token.to_string(),
    }
}

/// Splits a handoff target into its agent and model (empty = the agent's default).
fn split_target(entry: &str) -> (&str, &str) {
    entry.split_once(':').unwrap_or((entry, ""))
}

fn target_label(entry: &str) -> String {
    match split_target(entry) {
        (agent, "") => tr!("{agent} · 預設模型", agent = agent),
        (agent, model) => format!("{agent} · {model}"),
    }
}

/// The agent whose model the second step picks.
fn step_agent(step: &str) -> &str {
    split_target(step.trim_start_matches(ADD)).0
}

impl Settings {
    fn step(&self) -> Option<&str> {
        self.sub.as_ref()?.step.as_deref()
    }

    /// All rows of the open picker as `(value, label)`, before filtering.
    fn picker_rows(&self, list: ListKey) -> Vec<(String, String)> {
        match (list, self.step()) {
            (ListKey::ThemeColors, None) => COLOR_TOKENS
                .iter()
                .chain([&PALETTE])
                .map(|token| {
                    let own = self.cfg.tui.theme_colors.get(*token);
                    let own = own.map(|v| format!(" = {v}")).unwrap_or_default();
                    let label = format!("{} ({token}){own}", token_label(token));
                    (token.to_string(), label)
                })
                .collect(),
            (ListKey::ThemeColors, Some(token)) => {
                let mut rows = vec![(String::new(), tr!("使用主題的顏色"))];
                if token == PALETTE {
                    rows.extend(BUILTIN_THEMES.iter().filter_map(|name| {
                        let colors = Theme::builtin(name)?.project_palette;
                        let spec: Vec<String> = colors.into_iter().map(color_spec).collect();
                        Some((spec.join(","), tr!("{name} 的色組", name = name)))
                    }));
                } else {
                    rows.extend(SWATCHES.map(|c| (c.to_string(), c.to_string())));
                    rows.push(("reset".to_string(), tr!("終端機預設 (reset)")));
                }
                rows
            }
            (_, None) => {
                let entries = &self.cfg.handoff.fallback;
                let mut rows: Vec<(String, String)> = entries
                    .iter()
                    .enumerate()
                    .map(|(i, e)| (e.clone(), format!("{}. {}", i + 1, target_label(e))))
                    .collect();
                rows.extend(installed_agents().into_iter().map(|agent| {
                    let label = tr!("＋ 新增 {agent}", agent = agent);
                    (format!("{ADD}{agent}"), label)
                }));
                rows
            }
            (_, Some(step)) => model_choices_for(self, step_agent(step)),
        }
    }

    /// Rows matching the typed text, preceded by the text itself where a value may be typed.
    pub(super) fn picker_visible(&self, list: ListKey) -> Vec<(String, String)> {
        let typed = self.sub.as_ref().map_or("", |sub| sub.filter.trim());
        let filter = typed.to_lowercase();
        let mut rows = self.picker_rows(list);
        let known = rows.iter().any(|(v, _)| v == typed);
        rows.retain(|(v, l)| {
            v.to_lowercase().contains(&filter) || l.to_lowercase().contains(&filter)
        });
        let valid = self.step().is_some_and(|step| match list {
            ListKey::ThemeColors => Theme::is_valid_override(step, typed),
            _ => invalid_fallback_reason(&format!("{}:{typed}", step_agent(step))).is_none(),
        });
        if valid && !known && !typed.is_empty() {
            rows.insert(0, (typed.to_string(), tr!("自訂：{value}", value = typed)));
        }
        rows
    }

    /// Whether the picker row `value` is in use; `None` when no two-step picker is open.
    pub(crate) fn picker_mark(&self, value: &str) -> Option<bool> {
        let item = self.item().filter(|item| item.has_picker())?;
        let colors = &self.cfg.tui.theme_colors;
        let is_colors = item == Item::List(ListKey::ThemeColors);
        Some(match self.step() {
            None if is_colors => colors.contains_key(value),
            None => !value.starts_with(ADD),
            Some(token) if is_colors => colors.get(token).map_or("", String::as_str) == value,
            Some(step) => !step.starts_with(ADD) && split_target(step).1 == value,
        })
    }

    /// Colors to show in front of the picker row `value`.
    pub(crate) fn picker_swatch(&self, value: &str, theme: &Theme) -> Vec<Color> {
        if self.item() != Some(Item::List(ListKey::ThemeColors)) {
            return Vec::new();
        }
        match self.step() {
            None if value == PALETTE => theme.project_palette.clone(),
            None => theme.token(value).into_iter().collect(),
            Some(PALETTE) => parse_palette(value).unwrap_or_default(),
            Some(_) => parse_color(value).into_iter().collect(),
        }
    }

    /// Title of the open two-step picker, with its keys.
    pub(crate) fn picker_title(&self) -> Option<String> {
        let item = self.item().filter(|item| item.has_picker())?;
        let is_colors = item == Item::List(ListKey::ThemeColors);
        Some(match self.step() {
            None if is_colors => tr!(" {item} ", item = item.label(self)),
            None => tr!(" {item} ", item = item.label(self)),
            Some(token) if is_colors => {
                tr!(" {item} ", item = token_label(token))
            }
            Some(step) => {
                let agent = step_agent(step);
                let loading = if self.loading_models_for(agent) {
                    tr!("(載入中…)")
                } else {
                    String::new()
                };
                tr!(
                    " {agent} 的模型{loading} ",
                    agent = agent,
                    loading = loading
                )
            }
        })
    }

    /// Keys of the open value or list picker for the status line, most important first.
    pub(crate) fn sub_hints(&self) -> Vec<String> {
        let Some(item) = self.item() else {
            return Vec::new();
        };
        let is_colors = item == Item::List(ListKey::ThemeColors);
        if item.has_picker() {
            return match self.step() {
                None if is_colors => {
                    vec![tr!("Enter 選顏色"), tr!("Esc 返回"), tr!("Del 還原")]
                }
                None => vec![
                    tr!("Enter 選模型"),
                    tr!("Esc 返回"),
                    tr!("←→ 調整順序"),
                    tr!("Del 刪除"),
                ],
                Some(_) => vec![tr!("Enter 選定"), tr!("Esc 上一步")],
            };
        }
        if item.is_list() {
            vec![tr!("Enter 新增"), tr!("Esc 返回"), tr!("Del 刪除")]
        } else {
            vec![tr!("Enter 選定"), tr!("Esc 返回")]
        }
    }

    /// Whether the open picker accepts a typed value besides filtering.
    pub(crate) fn picker_accepts_text(&self) -> bool {
        self.step().is_some()
    }

    /// Opens `step` (`None` = the list) with the cursor on the row `on`.
    fn show_step(&mut self, list: ListKey, step: Option<String>, on: &str) {
        self.sub = Some(Sub {
            step,
            ..Sub::default()
        });
        let row = self.picker_rows(list).iter().position(|(v, _)| v == on);
        if let Some(sub) = self.sub.as_mut() {
            sub.cursor = row.unwrap_or(0);
        }
    }
}

/// Keys of an open two-step picker.
pub(super) fn handle_key(app: &mut App, list: ListKey, key: KeyEvent) {
    let Some(s) = app.settings.as_mut() else {
        return;
    };
    let rows = s.picker_visible(list);
    let Some(sub) = s.sub.as_mut() else { return };
    let step = sub.step.clone();
    let picked = rows.get(sub.cursor).map(|(v, _)| v.clone());
    let last = rows.len().saturating_sub(1);
    match key.code {
        KeyCode::Esc => match step {
            Some(step) => {
                s.show_step(list, None, &step);
                restore_colors(app, list);
            }
            None => s.sub = None,
        },
        KeyCode::Down => sub.cursor = (sub.cursor + 1).min(last),
        KeyCode::Up => sub.cursor = sub.cursor.saturating_sub(1),
        KeyCode::PageDown => sub.cursor = (sub.cursor + 10).min(last),
        KeyCode::PageUp => sub.cursor = sub.cursor.saturating_sub(10),
        KeyCode::Backspace => {
            sub.filter.pop();
            sub.cursor = 0;
        }
        KeyCode::Char(c) => {
            sub.filter.push(c);
            sub.cursor = 0;
        }
        KeyCode::Enter => {
            let Some(value) = picked else { return };
            match step {
                None => open_step(app, list, value),
                Some(step) if list == ListKey::ThemeColors => save_color(app, &step, &value),
                Some(step) => save_target(app, &step, &value),
            }
            return;
        }
        KeyCode::Delete if step.is_none() => {
            let Some(value) = picked else { return };
            if list == ListKey::ThemeColors {
                save_color(app, &value, "");
            } else if !value.starts_with(ADD) {
                app.status = edit_config_list(s, list, ListEdit::Remove(&value));
                let last = s.picker_visible(list).len().saturating_sub(1);
                if let Some(sub) = s.sub.as_mut() {
                    sub.cursor = sub.cursor.min(last);
                }
            }
            return;
        }
        KeyCode::Left | KeyCode::Right if step.is_none() && list == ListKey::HandoffFallback => {
            if let Some(value) = picked {
                app.status = move_target(s, &value, key.code == KeyCode::Right);
            }
            return;
        }
        _ => return,
    }
    preview_color(app, list);
}

fn open_step(app: &mut App, list: ListKey, value: String) {
    if list == ListKey::ThemeColors && theme_locked(app) {
        return;
    }
    let Some(s) = app.settings.as_mut() else {
        return;
    };
    let on = if list == ListKey::ThemeColors {
        s.cfg
            .tui
            .theme_colors
            .get(&value)
            .cloned()
            .unwrap_or_default()
    } else {
        s.fetch_models_for(step_agent(&value));
        split_target(&value).1.to_string()
    };
    s.show_step(list, Some(value), &on);
}

/// Shows the highlighted color on the whole screen without saving it.
fn preview_color(app: &mut App, list: ListKey) {
    let Some(s) = app.settings.as_ref() else {
        return;
    };
    let (ListKey::ThemeColors, Some(sub)) = (list, s.sub.as_ref()) else {
        return;
    };
    let Some(token) = sub.step.clone() else {
        return;
    };
    let Some((value, _)) = s.picker_visible(list).get(sub.cursor).cloned() else {
        return;
    };
    let mut colors = app.theme_overrides.clone();
    if value.is_empty() {
        colors.remove(&token);
    } else {
        colors.insert(token, value);
    }
    show_colors(app, &colors);
}

fn restore_colors(app: &mut App, list: ListKey) {
    if list == ListKey::ThemeColors {
        let colors = app.theme_overrides.clone();
        show_colors(app, &colors);
    }
}

fn show_colors(app: &mut App, colors: &std::collections::BTreeMap<String, String>) {
    let dir = crate::paths::themes_dir();
    app.theme = Theme::resolve(Some(&app.theme_name), colors, dir.as_deref());
}

/// Writes the color of `token` (empty = the theme's own) and applies it at once.
fn save_color(app: &mut App, token: &str, value: &str) {
    if theme_locked(app) {
        return;
    }
    let Some(s) = app.settings.as_mut() else {
        return;
    };
    let entry = format!("{token}={value}");
    let edit = if value.is_empty() {
        ListEdit::Remove(&entry)
    } else {
        ListEdit::Add(&entry)
    };
    let status = edit_config_list(s, ListKey::ThemeColors, edit);
    let saved = s.cfg.tui.theme_colors.get(token).map_or("", String::as_str) == value;
    app.status = match (saved, value.is_empty()) {
        (false, _) => status,
        (true, true) => tr!("{token} 使用主題的顏色", token = token),
        (true, false) => tr!("已套用 {token} = {value}", token = token, value = value),
    };
    s.show_step(ListKey::ThemeColors, None, token);
    app.theme_overrides = s.cfg.tui.theme_colors.clone();
    restore_colors(app, ListKey::ThemeColors);
    if let Some(s) = app.settings.as_mut() {
        s.saved_theme = app.theme.clone();
    }
}

/// Adds the target of `step` with `model`, or changes the model of the entry it names.
fn save_target(app: &mut App, step: &str, model: &str) {
    let Some(s) = app.settings.as_mut() else {
        return;
    };
    let agent = step_agent(step);
    let entry = if model.is_empty() {
        agent.to_string()
    } else {
        format!("{agent}:{model}")
    };
    app.status = if step.starts_with(ADD) {
        edit_config_list(s, ListKey::HandoffFallback, ListEdit::Add(&entry))
    } else if step == entry {
        String::new()
    } else {
        s.reload_configs();
        let mut entries = s.cfg.handoff.fallback.clone();
        if entries.contains(&entry) {
            tr!("清單裡已經有：{value}", value = entry)
        } else if let Some(slot) = entries.iter_mut().find(|e| *e == step) {
            slot.clone_from(&entry);
            write_targets(s, entries)
        } else {
            tr!("清單裡沒有：{value}", value = step)
        }
    };
    s.show_step(ListKey::HandoffFallback, None, &entry);
}

/// Moves `entry` one place later or earlier; the order is the order they are tried in.
fn move_target(s: &mut Settings, entry: &str, later: bool) -> String {
    if let Some(refusal) = s.trust_refusal(Item::List(ListKey::HandoffFallback), entry) {
        return refusal;
    }
    s.reload_configs();
    let mut entries = s.cfg.handoff.fallback.clone();
    let Some(from) = entries.iter().position(|e| e == entry) else {
        return String::new();
    };
    let to = if later {
        from + 1
    } else {
        from.saturating_sub(1)
    };
    if to == from || to >= entries.len() {
        return String::new();
    }
    entries.swap(from, to);
    let status = write_targets(s, entries);
    s.show_step(ListKey::HandoffFallback, None, entry);
    status
}

/// Writes all handoff targets to the file of the scope shown.
fn write_targets(s: &mut Settings, entries: Vec<String>) -> String {
    let path = s.target_path();
    let value = TomlValue::Array(entries.into_iter().map(TomlValue::String).collect());
    let saved = Config::set_toml(&path, &["handoff"], "fallback", Some(value));
    s.reload_configs();
    match saved {
        Ok(()) => tr!("已儲存到 {path}", path = path.display()),
        Err(e) => tr!("寫入設定失敗：{e}", e = e),
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{app_with_settings, press, trust_repo, type_text};
    use super::*;

    fn fallback(path: &std::path::Path) -> Vec<String> {
        Config::load_file(path).handoff.fallback
    }

    fn step_of(app: &App) -> Option<String> {
        app.settings.as_ref()?.sub.as_ref()?.step.clone()
    }

    #[test]
    fn handoff_targets_are_picked_reordered_and_removed() {
        let dir = ertangle_test_support::temp_dir("settings-picker-handoff");
        std::fs::write(
            dir.join("config.toml"),
            "[handoff]\nfallback = [\"claude\", \"copilot\"]\n",
        )
        .unwrap();
        let item = Item::List(ListKey::HandoffFallback);
        let (mut app, path) = app_with_settings(&dir, item);
        press(&mut app, KeyCode::Enter);

        // Pick a model for the first entry; a name not on the list can be typed.
        press(&mut app, KeyCode::Enter);
        assert_eq!(step_of(&app).as_deref(), Some("claude"));
        type_text(&mut app, "my-model");
        press(&mut app, KeyCode::Enter);
        assert_eq!(fallback(&path), ["claude:my-model", "copilot"]);
        assert_eq!(step_of(&app), None);

        // The cursor follows the entry while it moves, and stops at the ends.
        press(&mut app, KeyCode::Right);
        assert_eq!(fallback(&path), ["copilot", "claude:my-model"]);
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Left);
        press(&mut app, KeyCode::Left);
        assert_eq!(fallback(&path), ["claude:my-model", "copilot"]);

        press(&mut app, KeyCode::Delete);
        assert_eq!(fallback(&path), ["copilot"]);

        // Adding goes through the same model step; duplicates are refused.
        let s = app.settings.as_mut().unwrap();
        s.show_step(ListKey::HandoffFallback, Some("+codex".into()), "");
        press(&mut app, KeyCode::Enter);
        assert_eq!(fallback(&path), ["copilot", "codex"]);
        let s = app.settings.as_mut().unwrap();
        s.show_step(ListKey::HandoffFallback, Some("+codex".into()), "");
        press(&mut app, KeyCode::Enter);
        assert_eq!(fallback(&path), ["copilot", "codex"]);
        assert!(app.status.contains("已經有"), "{}", app.status);

        // `Esc` goes back one step, then closes the list.
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Esc);
        assert!(app.settings.as_ref().unwrap().sub.is_some());
        press(&mut app, KeyCode::Esc);
        assert!(app.settings.as_ref().unwrap().sub.is_none());
    }

    #[test]
    fn project_handoff_edits_leave_the_global_list_alone() {
        let dir = ertangle_test_support::temp_dir("settings-picker-project");
        let global = "[handoff]\nfallback = [\"claude\", \"copilot\"]\n";
        std::fs::write(dir.join("config.toml"), global).unwrap();
        let item = Item::List(ListKey::HandoffFallback);
        let (mut app, path) = app_with_settings(&dir, item);
        trust_repo(&mut app, &dir);
        press(&mut app, KeyCode::Char('s'));
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Right);
        let local = app.settings.as_ref().unwrap().target_path();
        assert_eq!(fallback(&local), ["copilot", "claude"]);
        assert_eq!(fallback(&path), ["claude", "copilot"]);
    }

    #[test]
    fn colors_are_previewed_saved_and_restored() {
        let dir = ertangle_test_support::temp_dir("settings-picker-colors");
        let item = Item::List(ListKey::ThemeColors);
        let (mut app, path) = app_with_settings(&dir, item);
        app.theme_overrides.clear();
        show_colors(&mut app, &Default::default());
        let own = app.theme.accent;
        let saved = || Config::load_file(&path).tui.theme_colors;
        press(&mut app, KeyCode::Enter);
        type_text(&mut app, "(accent)");
        press(&mut app, KeyCode::Enter);
        assert_eq!(step_of(&app).as_deref(), Some("accent"));

        // Moving shows the color at once, and `Esc` takes it back.
        press(&mut app, KeyCode::Down);
        assert_eq!(Some(app.theme.accent), parse_color(SWATCHES[0]));
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.theme.accent, own);
        assert!(saved().is_empty());

        // Back on the same token; a typed color works too, an invalid one is not offered.
        press(&mut app, KeyCode::Enter);
        type_text(&mut app, "#12345");
        press(&mut app, KeyCode::Enter);
        assert!(saved().is_empty());
        type_text(&mut app, "6");
        press(&mut app, KeyCode::Enter);
        assert_eq!(saved().get("accent").map(String::as_str), Some("#123456"));
        assert_eq!(app.theme.accent, Color::Rgb(0x12, 0x34, 0x56));
        assert_eq!(app.settings.as_ref().unwrap().saved_theme, app.theme);

        press(&mut app, KeyCode::Delete);
        assert!(saved().is_empty());
        assert_eq!(app.theme.accent, own);
    }

    #[test]
    fn every_offered_color_is_valid() {
        let dir = ertangle_test_support::temp_dir("settings-picker-offers");
        let (mut app, _) = app_with_settings(&dir, Item::List(ListKey::ThemeColors));
        let s = app.settings.as_mut().unwrap();
        for token in COLOR_TOKENS.iter().chain([&PALETTE]) {
            assert_ne!(token_label(token), *token);
            if *token != PALETTE {
                assert!(app.theme.token(token).is_some(), "{token}");
            }
            s.show_step(ListKey::ThemeColors, Some(token.to_string()), "");
            for (value, _) in s.picker_rows(ListKey::ThemeColors).iter().skip(1) {
                assert!(Theme::is_valid_override(token, value), "{token}={value}");
            }
        }
    }

    #[test]
    fn colors_cannot_be_changed_in_project_scope() {
        let dir = ertangle_test_support::temp_dir("settings-picker-locked");
        let (mut app, path) = app_with_settings(&dir, Item::List(ListKey::ThemeColors));
        press(&mut app, KeyCode::Char('s'));
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Enter);
        assert_eq!(step_of(&app), None);
        assert!(app.status.contains("全域"), "{}", app.status);
        press(&mut app, KeyCode::Delete);
        assert!(!path.exists());
    }
}
