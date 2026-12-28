//! TUI theme tokens, built-in presets, and user-defined theme files.
//!
//! Every widget color should come from a semantic [`Theme`] token instead of a hard-coded
//! `Color::*`. Presets are selected by name in `[tui].theme`, tweaked per token via
//! `[tui.theme_colors]`, and may be replaced by `~/.config/ertangle/themes/<name>.toml`.
//!
//! Resolution is resilient by design: an unknown preset, an unreadable file, or an
//! unparseable color silently falls back to the default (`amber`) instead of panicking.

use ratatui::style::{Color, Modifier, Style};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Name of the default preset.
pub const DEFAULT_THEME_NAME: &str = "mint";

/// Preset an external theme file inherits when it names no `base`. Kept apart from the default
/// theme so that changing the default does not recolor existing theme files.
const EXTERNAL_BASE_THEME: &str = "amber";

/// Built-in preset names, in the order shown by pickers and `:theme`.
pub const BUILTIN_THEMES: &[&str] = &[
    "mint",
    "amber",
    "monochrome",
    "tokyo-night",
    "catppuccin-mocha",
    "light",
    "ansi",
];

/// Semantic color tokens used across the TUI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    /// Global background; `Color::Reset` keeps the terminal's own background.
    pub bg: Color,
    /// Subtle surface tint (selection background, active row highlight).
    pub surface: Color,
    /// Default border color.
    pub border: Color,
    /// Border color for the focused pane.
    pub border_focused: Color,
    /// Hairline rule color.
    pub rule: Color,
    /// Underline color for tabs and section headers.
    pub underline: Color,
    /// Highest-emphasis text (headings, titles).
    pub title: Color,
    /// Primary text.
    pub text: Color,
    /// Long-form body text.
    pub body: Color,
    /// Field labels and key hints.
    pub label: Color,
    /// Secondary/metadata text.
    pub muted: Color,
    /// Lowest-emphasis text (timestamps, separators).
    pub dim: Color,
    /// Primary accent (focused borders, active tabs, key hints).
    pub accent: Color,
    /// Secondary accent.
    pub accent_secondary: Color,
    /// Success status.
    pub success: Color,
    /// Warning status.
    pub warn: Color,
    /// Error status.
    pub error: Color,
    /// Informational status.
    pub info: Color,
    /// Added lines in diffs.
    pub diff_add: Color,
    /// Removed lines in diffs.
    pub diff_del: Color,
    /// Diff hunk headers.
    pub diff_hunk: Color,
    /// Inline code and code blocks.
    pub code: Color,
    /// Optional dedicated color for user prompts (`❯ ...`) in transcripts; falls back to `success`.
    pub user_prompt: Option<Color>,
    /// Optional dedicated color for peer/agent prompts (`❯[name] ...`) in transcripts; falls back to `warn`.
    pub peer_prompt: Option<Color>,
    /// Distinct colors for project labels and badges.
    pub project_palette: Vec<Color>,
    /// Preset or external file name this theme was loaded from.
    pub name: String,
}

impl Default for Theme {
    fn default() -> Self {
        mint()
    }
}

impl Theme {
    /// Returns the built-in preset `name`, or `None` when it is unknown.
    ///
    /// Matching is ASCII case-insensitive.
    pub fn builtin(name: &str) -> Option<Theme> {
        match name.trim().to_ascii_lowercase().as_str() {
            "amber" => Some(amber()),
            "mint" => Some(mint()),
            "monochrome" => Some(monochrome()),
            "tokyo-night" => Some(tokyo_night()),
            "catppuccin-mocha" => Some(catppuccin_mocha()),
            "light" => Some(light()),
            "ansi" => Some(ansi()),
            _ => None,
        }
    }

    /// Color for project `idx`, wrapping around the palette and falling back to the accent
    /// when the palette is empty.
    pub fn project_color(&self, idx: usize) -> Color {
        match self.project_palette.len() {
            0 => self.accent,
            len => self
                .project_palette
                .get(idx % len)
                .copied()
                .unwrap_or(self.accent),
        }
    }

    /// Foreground that stays readable on a surface or badge filled with `fill`.
    ///
    /// RGB fills pick whichever of near-white / near-black has the higher contrast; the 16-color
    /// names pick white or black, so they never depend on the terminal's default foreground.
    pub fn badge_fg(&self, fill: Color) -> Color {
        match fill {
            Color::Rgb(..) => {
                if contrast_ratio(fill, ON_DARK) >= contrast_ratio(fill, ON_LIGHT) {
                    ON_DARK
                } else {
                    ON_LIGHT
                }
            }
            Color::Black | Color::Blue | Color::DarkGray => Color::White,
            Color::Reset => self.text,
            _ => Color::Black,
        }
    }

    /// Style of the selected row in a list: a surface tint that keeps each column's own colour.
    ///
    /// Reverse video would turn every coloured column into a block of its own colour, so it is
    /// only the fallback for themes whose surface may equal the terminal background (`ansi`).
    pub fn selection(&self) -> Style {
        let style = Style::default().add_modifier(Modifier::BOLD);
        match self.surface {
            Color::Reset | Color::Black => style.add_modifier(Modifier::REVERSED),
            surface => style.bg(surface),
        }
    }

    /// Color for user prompt lines (`❯ ...`) in transcripts; falls back to `success`.
    pub fn user_prompt_color(&self) -> Color {
        self.user_prompt.unwrap_or(self.success)
    }

    /// Color for peer/agent prompt lines (`❯[name] ...`) in transcripts; falls back to `warn`.
    pub fn peer_prompt_color(&self) -> Color {
        self.peer_prompt.unwrap_or(self.warn)
    }

    /// Color of the token `key` of `[tui.theme_colors]`, except `project_palette`.
    pub(crate) fn token(&self, key: &str) -> Option<Color> {
        Some(match key {
            "bg" => self.bg,
            "surface" => self.surface,
            "border" => self.border,
            "border_focused" => self.border_focused,
            "rule" => self.rule,
            "underline" => self.underline,
            "title" => self.title,
            "text" => self.text,
            "body" => self.body,
            "label" => self.label,
            "muted" => self.muted,
            "dim" => self.dim,
            "accent" => self.accent,
            "accent_secondary" => self.accent_secondary,
            "success" => self.success,
            "warn" => self.warn,
            "error" => self.error,
            "info" => self.info,
            "diff_add" => self.diff_add,
            "diff_del" => self.diff_del,
            "diff_hunk" => self.diff_hunk,
            "code" => self.code,
            "user_prompt" => self.user_prompt_color(),
            "peer_prompt" => self.peer_prompt_color(),
            _ => return None,
        })
    }

    /// Whether `[tui.theme_colors]` would use `key = value`, rather than silently skip it.
    pub fn is_valid_override(key: &str, value: &str) -> bool {
        if key == "project_palette" {
            let mut parts = value.split(',').map(str::trim).filter(|s| !s.is_empty());
            return parse_palette(value).is_some() && parts.all(|c| parse_color(c).is_some());
        }
        COLOR_TOKENS.contains(&key) && parse_color(value).is_some()
    }

    /// Applies `[tui.theme_colors]`-style token overrides in place.
    ///
    /// Unknown token names and unparseable values are ignored, so a typo never breaks the UI.
    /// `project_palette` accepts a comma-separated list; when it is absent or fully invalid the
    /// existing palette is kept.
    pub fn apply_overrides(&mut self, overrides: &BTreeMap<String, String>) {
        for (key, value) in overrides {
            let key = key.trim();
            if key == "project_palette" {
                if let Some(palette) = parse_palette(value) {
                    self.project_palette = palette;
                }
                continue;
            }
            let Some(color) = parse_color(value) else {
                continue;
            };
            match key {
                "bg" => self.bg = color,
                "surface" => self.surface = color,
                "border" => self.border = color,
                "border_focused" => self.border_focused = color,
                "rule" => self.rule = color,
                "underline" => self.underline = color,
                "title" => self.title = color,
                "text" => self.text = color,
                "body" => self.body = color,
                "label" => self.label = color,
                "muted" => self.muted = color,
                "dim" => self.dim = color,
                "accent" => self.accent = color,
                "accent_secondary" => self.accent_secondary = color,
                "success" => self.success = color,
                "warn" => self.warn = color,
                "error" => self.error = color,
                "info" => self.info = color,
                "diff_add" => self.diff_add = color,
                "diff_del" => self.diff_del = color,
                "diff_hunk" => self.diff_hunk = color,
                "code" => self.code = color,
                "user_prompt" => self.user_prompt = Some(color),
                "peer_prompt" => self.peer_prompt = Some(color),
                _ => {}
            }
        }
    }

    /// Loads an external theme file, optionally inheriting a built-in `base` (default `amber`).
    ///
    /// Color tokens may live at the top level or under `[colors]`; `[colors]` wins on conflicts.
    /// Returns `None` when the file is missing or not valid TOML.
    pub fn load_from_file(path: &Path, name: &str) -> Option<Theme> {
        let src = std::fs::read_to_string(path).ok()?;
        let doc: toml::Table = src.parse().ok()?;
        let base = doc
            .get("base")
            .and_then(toml::Value::as_str)
            .unwrap_or(EXTERNAL_BASE_THEME);
        let mut theme = Theme::builtin(base).unwrap_or_else(amber);
        theme.name = name.to_string();

        let mut overrides: BTreeMap<String, String> = BTreeMap::new();
        for (key, value) in &doc {
            if key == "base" || key == "colors" {
                continue;
            }
            if let Some(text) = override_text(key, value) {
                overrides.insert(key.clone(), text);
            }
        }
        if let Some(colors) = doc.get("colors").and_then(toml::Value::as_table) {
            for (key, value) in colors {
                if let Some(text) = override_text(key, value) {
                    overrides.insert(key.clone(), text);
                }
            }
        }
        theme.apply_overrides(&overrides);
        Some(theme)
    }

    /// Whether selecting `name` would really load that theme rather than silently fall back:
    /// an existing `<themes_dir>/<name>.toml` must parse, otherwise `name` must be a built-in.
    pub fn is_loadable(name: &str, themes_dir: Option<&Path>) -> bool {
        if !is_safe_name(name) {
            return false;
        }
        match themes_dir.map(|dir| dir.join(format!("{name}.toml"))) {
            Some(path) if path.exists() => Theme::load_from_file(&path, name).is_some(),
            _ => Theme::builtin(name).is_some(),
        }
    }

    /// Resolves the effective theme.
    ///
    /// Order: external `<themes_dir>/<name>.toml` (safe file names only), then the built-in
    /// preset `name`, then the default. `overrides` are applied last.
    pub fn resolve(
        name: Option<&str>,
        overrides: &BTreeMap<String, String>,
        themes_dir: Option<&Path>,
    ) -> Theme {
        let name = name
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or(DEFAULT_THEME_NAME);
        let mut theme = lookup(name, themes_dir).unwrap_or_default();
        theme.apply_overrides(overrides);
        theme
    }
}

/// All selectable theme names: built-ins first, then sorted custom `.toml` stems.
pub fn available_themes(themes_dir: Option<&Path>) -> Vec<String> {
    let mut names: Vec<String> = BUILTIN_THEMES.iter().map(|s| (*s).to_string()).collect();
    let seen: BTreeSet<String> = names.iter().cloned().collect();
    let Some(dir) = themes_dir else {
        return names;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return names;
    };
    let mut custom: BTreeSet<String> = BTreeSet::new();
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if !path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("toml"))
        {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if is_safe_name(stem) && !seen.contains(stem) {
            custom.insert(stem.to_string());
        }
    }
    names.extend(custom);
    names
}

/// Keys of `[tui.theme_colors]` besides `project_palette`.
pub(crate) const COLOR_TOKENS: [&str; 24] = [
    "bg",
    "surface",
    "border",
    "border_focused",
    "rule",
    "underline",
    "title",
    "text",
    "body",
    "label",
    "muted",
    "dim",
    "accent",
    "accent_secondary",
    "success",
    "warn",
    "error",
    "info",
    "diff_add",
    "diff_del",
    "diff_hunk",
    "code",
    "user_prompt",
    "peer_prompt",
];

/// Writes `color` the way [`parse_color`] reads it.
pub(crate) fn color_spec(color: Color) -> String {
    let name = match color {
        Color::Rgb(r, g, b) => return format!("#{r:02x}{g:02x}{b:02x}"),
        Color::Indexed(n) => return format!("ansi({n})"),
        Color::Reset => "reset",
        Color::Black => "black",
        Color::Red => "red",
        Color::Green => "green",
        Color::Yellow => "yellow",
        Color::Blue => "blue",
        Color::Magenta => "magenta",
        Color::Cyan => "cyan",
        Color::Gray => "gray",
        Color::DarkGray => "dark_gray",
        Color::LightRed => "light_red",
        Color::LightGreen => "light_green",
        Color::LightYellow => "light_yellow",
        Color::LightBlue => "light_blue",
        Color::LightMagenta => "light_magenta",
        Color::LightCyan => "light_cyan",
        Color::White => "white",
    };
    name.to_string()
}

/// Parses a color spec into a [`Color`].
///
/// Supported forms: `#rrggbb`, `#rgb`, `reset`/`none`/`transparent`, ANSI names
/// (`yellow`, `dark_gray`, `light_cyan`, ...), `ansi(N)`, and bare indices `0..=255`.
pub fn parse_color(spec: &str) -> Option<Color> {
    let spec = spec.trim();
    if spec.is_empty() {
        return None;
    }
    if let Some(hex) = spec.strip_prefix('#') {
        return parse_hex(hex);
    }
    let normalized = spec.to_ascii_lowercase().replace('-', "_");
    if let Some(inner) = normalized
        .strip_prefix("ansi(")
        .and_then(|s| s.strip_suffix(')'))
    {
        return inner.trim().parse::<u8>().ok().map(Color::Indexed);
    }
    if let Some(color) = ansi_name(&normalized) {
        return Some(color);
    }
    normalized.parse::<u8>().ok().map(Color::Indexed)
}

/// Near-white and near-black candidates for [`Theme::badge_fg`].
const ON_DARK: Color = Color::Rgb(250, 250, 250);
const ON_LIGHT: Color = Color::Rgb(24, 24, 27);

/// WCAG contrast ratio of two RGB colors; non-RGB colors count as black.
fn contrast_ratio(a: Color, b: Color) -> f32 {
    fn luminance(color: Color) -> f32 {
        fn linear(channel: u8) -> f32 {
            let c = f32::from(channel) / 255.0;
            if c <= 0.040_45 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        }
        match color {
            Color::Rgb(r, g, b) => 0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b),
            _ => 0.0,
        }
    }
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// Text form of a theme-file value; `project_palette` also accepts an array of strings.
fn override_text(key: &str, value: &toml::Value) -> Option<String> {
    match value {
        toml::Value::String(text) => Some(text.clone()),
        toml::Value::Array(items) if key == "project_palette" => Some(
            items
                .iter()
                .filter_map(toml::Value::as_str)
                .collect::<Vec<_>>()
                .join(","),
        ),
        _ => None,
    }
}

fn lookup(name: &str, themes_dir: Option<&Path>) -> Option<Theme> {
    if is_safe_name(name) {
        if let Some(dir) = themes_dir {
            if let Some(theme) = Theme::load_from_file(&dir.join(format!("{name}.toml")), name) {
                return Some(theme);
            }
        }
        if let Some(theme) = Theme::builtin(name) {
            return Some(theme);
        }
    }
    None
}

/// Rejects path traversal and odd file names: ASCII alphanumerics, `-`, and `_` only.
fn is_safe_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub(crate) fn parse_palette(spec: &str) -> Option<Vec<Color>> {
    let palette: Vec<Color> = spec
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(parse_color)
        .collect();
    (!palette.is_empty()).then_some(palette)
}

fn parse_hex(hex: &str) -> Option<Color> {
    // `from_str_radix` accepts a leading `+`, so check the digits first.
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        6 => {
            let r = u8::from_str_radix(hex.get(0..2)?, 16).ok()?;
            let g = u8::from_str_radix(hex.get(2..4)?, 16).ok()?;
            let b = u8::from_str_radix(hex.get(4..6)?, 16).ok()?;
            Some(Color::Rgb(r, g, b))
        }
        3 => {
            let mut digits = hex.chars().map(|c| c.to_digit(16));
            let r = u8::try_from(digits.next()??).ok()?;
            let g = u8::try_from(digits.next()??).ok()?;
            let b = u8::try_from(digits.next()??).ok()?;
            Some(Color::Rgb(r * 17, g * 17, b * 17))
        }
        _ => None,
    }
}

fn ansi_name(name: &str) -> Option<Color> {
    match name {
        "reset" | "none" | "transparent" => Some(Color::Reset),
        "black" => Some(Color::Black),
        "red" => Some(Color::Red),
        "green" => Some(Color::Green),
        "yellow" => Some(Color::Yellow),
        "blue" => Some(Color::Blue),
        "magenta" => Some(Color::Magenta),
        "cyan" => Some(Color::Cyan),
        "gray" | "grey" => Some(Color::Gray),
        "dark_gray" | "dark_grey" | "darkgray" | "darkgrey" => Some(Color::DarkGray),
        "light_red" => Some(Color::LightRed),
        "light_green" => Some(Color::LightGreen),
        "light_yellow" => Some(Color::LightYellow),
        "light_blue" => Some(Color::LightBlue),
        "light_magenta" => Some(Color::LightMagenta),
        "light_cyan" => Some(Color::LightCyan),
        "white" => Some(Color::White),
        _ => None,
    }
}

fn amber() -> Theme {
    Theme {
        bg: Color::Reset,
        surface: Color::Rgb(39, 39, 42),
        border: Color::Rgb(82, 82, 91),
        border_focused: Color::Rgb(234, 154, 102),
        rule: Color::Rgb(45, 45, 50),
        underline: Color::Rgb(63, 63, 70),
        title: Color::Rgb(244, 244, 245),
        text: Color::Rgb(244, 244, 245),
        body: Color::Rgb(212, 212, 216),
        label: Color::Rgb(161, 161, 170),
        muted: Color::Rgb(113, 113, 122),
        dim: Color::Rgb(82, 82, 91),
        accent: Color::Rgb(234, 154, 102),
        accent_secondary: Color::Rgb(232, 179, 132),
        success: Color::Rgb(134, 239, 172),
        warn: Color::Rgb(252, 211, 77),
        error: Color::Rgb(248, 113, 113),
        info: Color::Rgb(125, 211, 252),
        diff_add: Color::Rgb(134, 239, 172),
        diff_del: Color::Rgb(248, 113, 113),
        diff_hunk: Color::Rgb(125, 211, 252),
        code: Color::Rgb(253, 186, 116),
        project_palette: vec![
            Color::Rgb(234, 154, 102),
            Color::Rgb(125, 211, 252),
            Color::Rgb(134, 239, 172),
            Color::Rgb(252, 211, 77),
            Color::Rgb(240, 171, 252),
            Color::Rgb(165, 180, 252),
            Color::Rgb(253, 164, 175),
            Color::Rgb(103, 232, 249),
        ],
        user_prompt: None,
        peer_prompt: None,
        name: "amber".to_string(),
    }
}

/// The website's palette: its raised dark grey as a fixed background, neutral greys, and the logo's
/// mint for text and lines.
fn mint() -> Theme {
    Theme {
        bg: Color::Rgb(18, 18, 20),
        surface: Color::Rgb(32, 32, 36),
        border: Color::Rgb(86, 85, 91),
        border_focused: Color::Rgb(127, 227, 212),
        rule: Color::Rgb(43, 43, 48),
        underline: Color::Rgb(47, 47, 52),
        title: Color::Rgb(255, 255, 255),
        text: Color::Rgb(244, 242, 239),
        body: Color::Rgb(195, 193, 197),
        label: Color::Rgb(165, 163, 168),
        muted: Color::Rgb(143, 141, 147),
        dim: Color::Rgb(86, 85, 91),
        accent: Color::Rgb(127, 227, 212),
        accent_secondary: Color::Rgb(42, 138, 126),
        success: Color::Rgb(166, 227, 119),
        warn: Color::Rgb(245, 200, 92),
        error: Color::Rgb(255, 122, 122),
        info: Color::Rgb(138, 180, 248),
        diff_add: Color::Rgb(166, 227, 119),
        diff_del: Color::Rgb(255, 122, 122),
        diff_hunk: Color::Rgb(127, 227, 212),
        code: Color::Rgb(143, 230, 217),
        project_palette: vec![
            Color::Rgb(127, 227, 212),
            Color::Rgb(138, 180, 248),
            Color::Rgb(245, 200, 92),
            Color::Rgb(244, 160, 200),
            Color::Rgb(184, 164, 255),
            Color::Rgb(255, 170, 110),
            Color::Rgb(166, 227, 119),
            Color::Rgb(255, 122, 122),
        ],
        user_prompt: None,
        peer_prompt: None,
        name: "mint".to_string(),
    }
}

fn monochrome() -> Theme {
    Theme {
        bg: Color::Reset,
        surface: Color::Rgb(39, 39, 42),
        border: Color::Rgb(82, 82, 91),
        border_focused: Color::Rgb(161, 161, 170),
        rule: Color::Rgb(45, 45, 50),
        underline: Color::Rgb(63, 63, 70),
        title: Color::Rgb(244, 244, 245),
        text: Color::Rgb(244, 244, 245),
        body: Color::Rgb(212, 212, 216),
        label: Color::Rgb(161, 161, 170),
        muted: Color::Rgb(113, 113, 122),
        dim: Color::Rgb(82, 82, 91),
        accent: Color::Rgb(244, 244, 245),
        accent_secondary: Color::Rgb(161, 161, 170),
        success: Color::Rgb(212, 212, 216),
        warn: Color::Rgb(161, 161, 170),
        error: Color::Rgb(250, 250, 250),
        info: Color::Rgb(113, 113, 122),
        diff_add: Color::Rgb(212, 212, 216),
        diff_del: Color::Rgb(244, 244, 245),
        diff_hunk: Color::Rgb(161, 161, 170),
        code: Color::Rgb(228, 228, 231),
        project_palette: vec![
            Color::Rgb(250, 250, 250),
            Color::Rgb(228, 228, 231),
            Color::Rgb(212, 212, 216),
            Color::Rgb(161, 161, 170),
            Color::Rgb(113, 113, 122),
            Color::Rgb(82, 82, 91),
        ],
        user_prompt: None,
        peer_prompt: None,
        name: "monochrome".to_string(),
    }
}

fn tokyo_night() -> Theme {
    Theme {
        bg: Color::Reset,
        surface: Color::Rgb(31, 35, 53),
        border: Color::Rgb(59, 66, 97),
        border_focused: Color::Rgb(122, 162, 247),
        rule: Color::Rgb(41, 46, 66),
        underline: Color::Rgb(59, 66, 97),
        title: Color::Rgb(192, 202, 245),
        text: Color::Rgb(192, 202, 245),
        body: Color::Rgb(169, 177, 214),
        label: Color::Rgb(154, 165, 206),
        muted: Color::Rgb(86, 95, 137),
        dim: Color::Rgb(65, 72, 104),
        accent: Color::Rgb(122, 162, 247),
        accent_secondary: Color::Rgb(187, 154, 247),
        success: Color::Rgb(158, 206, 106),
        warn: Color::Rgb(224, 175, 104),
        error: Color::Rgb(247, 118, 142),
        info: Color::Rgb(125, 207, 255),
        diff_add: Color::Rgb(158, 206, 106),
        diff_del: Color::Rgb(247, 118, 142),
        diff_hunk: Color::Rgb(122, 162, 247),
        code: Color::Rgb(255, 158, 100),
        project_palette: vec![
            Color::Rgb(122, 162, 247),
            Color::Rgb(187, 154, 247),
            Color::Rgb(158, 206, 106),
            Color::Rgb(224, 175, 104),
            Color::Rgb(247, 118, 142),
            Color::Rgb(125, 207, 255),
            Color::Rgb(255, 158, 100),
            Color::Rgb(115, 218, 202),
        ],
        user_prompt: None,
        peer_prompt: None,
        name: "tokyo-night".to_string(),
    }
}

fn catppuccin_mocha() -> Theme {
    Theme {
        bg: Color::Reset,
        surface: Color::Rgb(49, 50, 68),
        border: Color::Rgb(69, 71, 90),
        border_focused: Color::Rgb(203, 166, 247),
        rule: Color::Rgb(49, 50, 68),
        underline: Color::Rgb(69, 71, 90),
        title: Color::Rgb(205, 214, 244),
        text: Color::Rgb(205, 214, 244),
        body: Color::Rgb(186, 194, 222),
        label: Color::Rgb(166, 173, 200),
        muted: Color::Rgb(108, 112, 134),
        dim: Color::Rgb(88, 91, 112),
        accent: Color::Rgb(250, 179, 135),
        accent_secondary: Color::Rgb(203, 166, 247),
        success: Color::Rgb(166, 227, 161),
        warn: Color::Rgb(249, 226, 175),
        error: Color::Rgb(243, 139, 168),
        info: Color::Rgb(137, 220, 235),
        diff_add: Color::Rgb(166, 227, 161),
        diff_del: Color::Rgb(243, 139, 168),
        diff_hunk: Color::Rgb(137, 180, 250),
        code: Color::Rgb(245, 224, 220),
        project_palette: vec![
            Color::Rgb(250, 179, 135),
            Color::Rgb(203, 166, 247),
            Color::Rgb(166, 227, 161),
            Color::Rgb(249, 226, 175),
            Color::Rgb(243, 139, 168),
            Color::Rgb(137, 220, 235),
            Color::Rgb(180, 190, 254),
            Color::Rgb(148, 226, 213),
        ],
        user_prompt: None,
        peer_prompt: None,
        name: "catppuccin-mocha".to_string(),
    }
}

fn light() -> Theme {
    Theme {
        bg: Color::Rgb(250, 250, 250),
        surface: Color::Rgb(228, 228, 231),
        border: Color::Rgb(212, 212, 216),
        border_focused: Color::Rgb(194, 65, 12),
        rule: Color::Rgb(228, 228, 231),
        underline: Color::Rgb(212, 212, 216),
        title: Color::Rgb(24, 24, 27),
        text: Color::Rgb(24, 24, 27),
        body: Color::Rgb(39, 39, 42),
        label: Color::Rgb(63, 63, 70),
        muted: Color::Rgb(113, 113, 122),
        dim: Color::Rgb(120, 120, 130),
        accent: Color::Rgb(194, 65, 12),
        accent_secondary: Color::Rgb(15, 118, 110),
        success: Color::Rgb(21, 128, 61),
        warn: Color::Rgb(161, 98, 7),
        error: Color::Rgb(185, 28, 28),
        info: Color::Rgb(29, 78, 216),
        diff_add: Color::Rgb(21, 128, 61),
        diff_del: Color::Rgb(185, 28, 28),
        diff_hunk: Color::Rgb(29, 78, 216),
        code: Color::Rgb(154, 52, 18),
        project_palette: vec![
            Color::Rgb(194, 65, 12),
            Color::Rgb(29, 78, 216),
            Color::Rgb(21, 128, 61),
            Color::Rgb(161, 98, 7),
            Color::Rgb(126, 34, 206),
            Color::Rgb(15, 118, 110),
            Color::Rgb(185, 28, 28),
            Color::Rgb(3, 105, 161),
        ],
        user_prompt: None,
        peer_prompt: None,
        name: "light".to_string(),
    }
}

fn ansi() -> Theme {
    Theme {
        bg: Color::Reset,
        surface: Color::Black,
        border: Color::DarkGray,
        border_focused: Color::Yellow,
        rule: Color::DarkGray,
        underline: Color::DarkGray,
        title: Color::Reset,
        text: Color::Reset,
        body: Color::Gray,
        label: Color::Gray,
        muted: Color::DarkGray,
        dim: Color::DarkGray,
        accent: Color::Yellow,
        accent_secondary: Color::Magenta,
        success: Color::Green,
        warn: Color::Yellow,
        error: Color::Red,
        info: Color::Cyan,
        diff_add: Color::Green,
        diff_del: Color::Red,
        diff_hunk: Color::Cyan,
        code: Color::Blue,
        project_palette: vec![
            Color::Yellow,
            Color::Cyan,
            Color::Green,
            Color::Magenta,
            Color::Blue,
            Color::Red,
        ],
        user_prompt: None,
        peer_prompt: None,
        name: "ansi".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> PathBuf {
        ertangle_test_support::temp_dir(tag)
    }

    fn overrides(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    #[test]
    fn builtins_cover_all_presets_with_consistent_shape() {
        assert_eq!(Theme::builtin("amber").unwrap().name, "amber");
        assert_eq!(Theme::builtin("AMBER").unwrap().name, "amber");
        assert_eq!(Theme::builtin("mint").unwrap().name, "mint");
        assert_eq!(Theme::builtin(" monochrome ").unwrap().name, "monochrome");
        assert_eq!(Theme::builtin("tokyo-night").unwrap().name, "tokyo-night");
        assert_eq!(
            Theme::builtin("catppuccin-mocha").unwrap().name,
            "catppuccin-mocha"
        );
        assert_eq!(Theme::builtin("light").unwrap().name, "light");
        assert_eq!(Theme::builtin("ansi").unwrap().name, "ansi");
        assert!(Theme::builtin("does-not-exist").is_none());

        for name in BUILTIN_THEMES {
            let theme = Theme::builtin(name).unwrap();
            assert_eq!(&theme.name, name);
            assert!(
                theme.project_palette.len() >= 6,
                "{name} needs at least 6 project colors"
            );
            let distinct = theme.project_palette.iter().collect::<HashSet<_>>();
            assert_eq!(
                distinct.len(),
                theme.project_palette.len(),
                "{name} project colors must be distinct"
            );
            let expected_bg = match *name {
                "light" => Color::Rgb(250, 250, 250),
                "mint" => Color::Rgb(18, 18, 20),
                _ => Color::Reset,
            };
            assert_eq!(theme.bg, expected_bg, "{name} background");
        }
    }

    #[test]
    fn mint_uses_the_website_palette() {
        let theme = Theme::builtin("mint").unwrap();
        assert_eq!(theme.accent, Color::Rgb(127, 227, 212));
        assert_eq!(theme.border_focused, theme.accent);
        assert_eq!(theme.text, Color::Rgb(244, 242, 239));
        assert_eq!(theme.bg, Color::Rgb(18, 18, 20));
        assert_ne!(theme.surface, theme.bg);
        assert_eq!(Theme::default(), theme);
        assert_eq!(theme.name, DEFAULT_THEME_NAME);
        // Status colours must stay apart from the mint accent.
        for status in [theme.success, theme.warn, theme.error, theme.info] {
            assert_ne!(status, theme.accent);
        }
        // Text stays readable on the fixed background.
        for fg in [
            theme.text,
            theme.body,
            theme.label,
            theme.muted,
            theme.accent,
        ] {
            assert!(contrast_ratio(fg, theme.bg) >= 4.5, "{fg:?}");
        }
    }

    #[test]
    fn selection_tints_and_falls_back_to_reverse_video() {
        let amber = Theme::builtin("amber").unwrap().selection();
        assert_eq!(amber.bg, Some(Color::Rgb(39, 39, 42)));
        assert!(!amber.add_modifier.contains(Modifier::REVERSED));

        // A black or unset surface could be invisible on the terminal background.
        for surface in [Color::Black, Color::Reset] {
            let theme = Theme {
                surface,
                ..Theme::default()
            };
            assert_eq!(theme.selection().bg, None);
            assert!(theme.selection().add_modifier.contains(Modifier::REVERSED));
        }
    }

    #[test]
    fn amber_skeleton_and_accent() {
        let theme = Theme::builtin("amber").unwrap();
        assert_eq!(theme.bg, Color::Reset);
        assert_eq!(theme.border, Color::Rgb(82, 82, 91));
        assert_eq!(theme.title, Color::Rgb(244, 244, 245));
        assert_eq!(theme.body, Color::Rgb(212, 212, 216));
        assert_eq!(theme.label, Color::Rgb(161, 161, 170));
        assert_eq!(theme.muted, Color::Rgb(113, 113, 122));
        assert_eq!(theme.dim, Color::Rgb(82, 82, 91));
        assert_eq!(theme.rule, Color::Rgb(45, 45, 50));
        assert_eq!(theme.underline, Color::Rgb(63, 63, 70));
        assert_eq!(theme.surface, Color::Rgb(39, 39, 42));
        assert_eq!(theme.accent, Color::Rgb(234, 154, 102));
        assert_eq!(theme.border_focused, theme.accent);
    }

    #[test]
    fn light_theme_has_explicit_background_and_dark_text() {
        let theme = Theme::builtin("light").unwrap();
        assert_eq!(theme.bg, Color::Rgb(250, 250, 250));
        assert_eq!(theme.text, Color::Rgb(24, 24, 27));
        assert_eq!(theme.accent, Color::Rgb(194, 65, 12));
    }

    #[test]
    fn parse_color_hex() {
        assert_eq!(parse_color("#EA9A66"), Some(Color::Rgb(234, 154, 102)));
        assert_eq!(parse_color("#ea9a66"), Some(Color::Rgb(234, 154, 102)));
        assert_eq!(parse_color("#fa0"), Some(Color::Rgb(255, 170, 0)));
        assert_eq!(parse_color("#FFF"), Some(Color::Rgb(255, 255, 255)));
        assert_eq!(parse_color("#12345"), None);
        assert_eq!(parse_color("#gggggg"), None);
        assert_eq!(parse_color("#"), None);
    }

    #[test]
    fn parse_color_names_and_specials() {
        assert_eq!(parse_color("reset"), Some(Color::Reset));
        assert_eq!(parse_color("NONE"), Some(Color::Reset));
        assert_eq!(parse_color("transparent"), Some(Color::Reset));
        assert_eq!(parse_color("yellow"), Some(Color::Yellow));
        assert_eq!(parse_color("Dark-Gray"), Some(Color::DarkGray));
        assert_eq!(parse_color("light_cyan"), Some(Color::LightCyan));
        assert_eq!(parse_color("grey"), Some(Color::Gray));
        assert_eq!(parse_color("light-yellow"), Some(Color::LightYellow));
        assert_eq!(parse_color("  white  "), Some(Color::White));
        assert_eq!(parse_color("bogus"), None);
        assert_eq!(parse_color(""), None);
    }

    #[test]
    fn parse_color_indexed() {
        assert_eq!(parse_color("ansi(0)"), Some(Color::Indexed(0)));
        assert_eq!(parse_color("ANSI( 255 )"), Some(Color::Indexed(255)));
        assert_eq!(parse_color("ansi(256)"), None);
        assert_eq!(parse_color("42"), Some(Color::Indexed(42)));
        assert_eq!(parse_color("256"), None);
        assert_eq!(parse_color("ansi(x)"), None);
    }

    #[test]
    fn apply_overrides_known_tokens() {
        let mut theme = Theme::builtin("amber").unwrap();
        theme.apply_overrides(&overrides(&[
            ("accent", "#112233"),
            ("bg", "reset"),
            ("muted", "yellow"),
            ("unknown_token", "#ffffff"),
            ("error", "not-a-color"),
        ]));
        assert_eq!(theme.accent, Color::Rgb(17, 34, 51));
        assert_eq!(theme.bg, Color::Reset);
        assert_eq!(theme.muted, Color::Yellow);
        // Unknown keys and bad values are ignored rather than panicking.
        assert_eq!(theme.error, Color::Rgb(248, 113, 113));
    }

    #[test]
    fn apply_overrides_project_palette() {
        let mut theme = Theme::builtin("amber").unwrap();
        theme.apply_overrides(&overrides(&[(
            "project_palette",
            "#111111, #222222, yellow",
        )]));
        assert_eq!(
            theme.project_palette,
            vec![
                Color::Rgb(17, 17, 17),
                Color::Rgb(34, 34, 34),
                Color::Yellow
            ]
        );

        // A fully invalid palette keeps the previous one.
        theme.apply_overrides(&overrides(&[("project_palette", "nope,also-nope")]));
        assert_eq!(theme.project_palette.len(), 3);
    }

    #[test]
    fn project_color_is_safe() {
        let theme = Theme::builtin("amber").unwrap();
        assert_eq!(theme.project_color(0), theme.project_palette[0]);
        // Out-of-range indices wrap around instead of panicking.
        let wrapped = 99 % theme.project_palette.len();
        assert_eq!(theme.project_color(99), theme.project_palette[wrapped]);
        let empty = Theme {
            project_palette: Vec::new(),
            ..Theme::default()
        };
        assert_eq!(empty.project_color(42), empty.accent);
    }

    #[test]
    fn load_external_theme_with_top_level_and_colors_overrides() {
        let dir = temp_dir("theme-load");
        let path = dir.join("custom.toml");
        std::fs::write(
            &path,
            r##"
base = "tokyo-night"
accent = "#101010"
project_palette = ["#010101", "#020202"]

[colors]
accent = "#abcdef"
error = "light_red"
"##,
        )
        .unwrap();

        let theme = Theme::load_from_file(&path, "custom").unwrap();
        assert_eq!(theme.name, "custom");
        // Base tokens are inherited from tokyo-night.
        assert_eq!(theme.info, Color::Rgb(125, 207, 255));
        // `[colors]` wins over top-level.
        assert_eq!(theme.accent, Color::Rgb(0xab, 0xcd, 0xef));
        assert_eq!(theme.error, Color::LightRed);
        assert_eq!(
            theme.project_palette,
            vec![Color::Rgb(1, 1, 1), Color::Rgb(2, 2, 2)]
        );
    }

    #[test]
    fn load_external_theme_defaults_to_amber_base() {
        let dir = temp_dir("theme-base");
        let path = dir.join("warm.toml");
        std::fs::write(&path, "[colors]\naccent = \"#ff0000\"\n").unwrap();
        let theme = Theme::load_from_file(&path, "warm").unwrap();
        assert_eq!(theme.accent, Color::Rgb(255, 0, 0));
        assert_eq!(theme.border, Theme::builtin("amber").unwrap().border);
    }

    #[test]
    fn load_external_theme_handles_bad_input() {
        let dir = temp_dir("theme-bad");
        assert!(Theme::load_from_file(&dir.join("missing.toml"), "missing").is_none());

        let broken = dir.join("broken.toml");
        std::fs::write(&broken, "not = [valid").unwrap();
        assert!(Theme::load_from_file(&broken, "broken").is_none());

        // Unknown base falls back to the default theme.
        let weird = dir.join("weird.toml");
        std::fs::write(&weird, "base = \"nope\"\n").unwrap();
        let theme = Theme::load_from_file(&weird, "weird").unwrap();
        assert_eq!(theme.border, Theme::builtin("amber").unwrap().border);
    }

    #[test]
    fn resolve_prefers_external_then_builtin_then_default() {
        let dir = temp_dir("theme-resolve");
        std::fs::write(dir.join("amber.toml"), "[colors]\naccent = \"#00ff00\"\n").unwrap();

        let external = Theme::resolve(Some("amber"), &BTreeMap::new(), Some(&dir));
        assert_eq!(external.accent, Color::Rgb(0, 255, 0));
        assert_eq!(external.name, "amber");

        let builtin = Theme::resolve(Some("light"), &BTreeMap::new(), Some(&dir));
        assert_eq!(builtin.name, "light");
        assert_eq!(builtin.bg, Color::Rgb(250, 250, 250));

        let missing = Theme::resolve(Some("nope"), &BTreeMap::new(), Some(&dir));
        assert_eq!(missing, Theme::default());
        assert_eq!(missing.name, DEFAULT_THEME_NAME);

        // None/blank names resolve to the default.
        assert_eq!(
            Theme::resolve(None, &BTreeMap::new(), None),
            Theme::default()
        );
        assert_eq!(
            Theme::resolve(Some("   "), &BTreeMap::new(), None),
            Theme::default()
        );
    }

    #[test]
    fn resolve_applies_overrides_after_loading() {
        let theme = Theme::resolve(
            Some("light"),
            &overrides(&[("accent", "cyan"), ("unknown", "#123456")]),
            None,
        );
        assert_eq!(theme.accent, Color::Cyan);
        assert_eq!(theme.text, Color::Rgb(24, 24, 27));
    }

    #[test]
    fn resolve_rejects_path_traversal() {
        let dir = temp_dir("theme-traversal");
        let outside = dir.join("secret.toml");
        std::fs::write(&outside, "[colors]\naccent = \"#123456\"\n").unwrap();
        let themes = dir.join("themes");
        std::fs::create_dir_all(&themes).unwrap();

        for name in ["../secret", "..", "a/b", "a\\b", "", "."] {
            let theme = Theme::resolve(Some(name), &BTreeMap::new(), Some(&themes));
            assert_eq!(
                theme,
                Theme::default(),
                "unsafe name {name:?} must fall back"
            );
        }
    }

    #[test]
    fn available_themes_lists_builtins_then_sorted_custom() {
        let dir = temp_dir("theme-list");
        std::fs::write(dir.join("zeta.toml"), "").unwrap();
        std::fs::write(dir.join("alpha.toml"), "").unwrap();
        std::fs::write(dir.join("amber.toml"), "").unwrap();
        std::fs::write(dir.join("notes.txt"), "").unwrap();
        std::fs::write(dir.join("bad name.toml"), "").unwrap();

        let names = available_themes(Some(&dir));
        assert!(names.starts_with(
            &BUILTIN_THEMES
                .iter()
                .map(|s| (*s).to_string())
                .collect::<Vec<_>>()
        ));
        assert_eq!(
            names,
            vec![
                "mint",
                "amber",
                "monochrome",
                "tokyo-night",
                "catppuccin-mocha",
                "light",
                "ansi",
                "alpha",
                "zeta"
            ]
        );

        assert_eq!(
            available_themes(None),
            BUILTIN_THEMES
                .iter()
                .map(|s| (*s).to_string())
                .collect::<Vec<_>>()
        );
        // A missing directory still yields the built-ins.
        assert_eq!(
            available_themes(Some(&dir.join("missing"))),
            available_themes(None)
        );
    }

    #[test]
    fn prompt_colors_fall_back_and_override_independently() {
        let mut theme = Theme::default();
        assert_eq!(theme.user_prompt_color(), theme.success);
        assert_eq!(theme.peer_prompt_color(), theme.warn);

        // Overriding success/warn propagates when dedicated prompt tokens are unset.
        let mut ov = BTreeMap::new();
        ov.insert("success".into(), "#11aa22".into());
        ov.insert("warn".into(), "#cc8800".into());
        theme.apply_overrides(&ov);
        assert_eq!(theme.user_prompt_color(), Color::Rgb(0x11, 0xaa, 0x22));
        assert_eq!(theme.peer_prompt_color(), Color::Rgb(0xcc, 0x88, 0x00));

        // Setting dedicated user_prompt/peer_prompt overrides only prompts, not success/warn.
        let mut prompt_ov = BTreeMap::new();
        prompt_ov.insert("user_prompt".into(), "#ea9a66".into());
        prompt_ov.insert("peer_prompt".into(), "#7aa2f7".into());
        theme.apply_overrides(&prompt_ov);
        assert_eq!(theme.user_prompt_color(), Color::Rgb(0xea, 0x9a, 0x66));
        assert_eq!(theme.peer_prompt_color(), Color::Rgb(0x7a, 0xa2, 0xf7));
        assert_eq!(theme.success, Color::Rgb(0x11, 0xaa, 0x22));
        assert_eq!(theme.warn, Color::Rgb(0xcc, 0x88, 0x00));
    }

    #[test]
    fn builtins_keep_surfaces_and_badges_readable() {
        for name in BUILTIN_THEMES {
            let theme = Theme::builtin(name).unwrap();
            assert_ne!(theme.surface, theme.muted, "{name}: surface vs muted");
            if theme.bg != Color::Reset {
                assert_ne!(theme.surface, theme.bg, "{name}: surface vs bg");
            }
            let fills = [theme.accent, theme.muted, theme.warn, theme.surface];
            for fill in fills.into_iter().chain(theme.project_palette.clone()) {
                let fg = theme.badge_fg(fill);
                assert_ne!(fg, fill, "{name}: badge {fill:?}");
                if matches!(fill, Color::Rgb(..)) {
                    assert!(
                        contrast_ratio(fg, fill) >= 3.0,
                        "{name}: {fg:?} on {fill:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn parse_color_rejects_signed_hex() {
        assert_eq!(parse_color("#+f+f+f"), None);
        assert_eq!(parse_color("#+ff"), None);
    }

    #[test]
    fn external_project_palette_accepts_string_or_array_in_both_places() {
        let dir = temp_dir("theme-palette");
        let path = dir.join("p.toml");
        let load = |src: &str| {
            std::fs::write(&path, src).unwrap();
            Theme::load_from_file(&path, "p").unwrap().project_palette
        };
        let one = vec![Color::Rgb(1, 1, 1)];
        let two = vec![Color::Rgb(2, 2, 2)];
        assert_eq!(load("project_palette = \"#010101\""), one);
        assert_eq!(load("[colors]\nproject_palette = \"#010101\""), one);
        assert_eq!(load("[colors]\nproject_palette = [\"#010101\"]"), one);
        assert_eq!(
            load("project_palette = [\"#010101\"]\n[colors]\nproject_palette = \"#020202\""),
            two
        );
    }

    #[test]
    fn is_loadable_rejects_broken_and_missing_themes() {
        let dir = temp_dir("theme-loadable");
        std::fs::write(dir.join("broken.toml"), "not = [valid").unwrap();
        std::fs::write(dir.join("good.toml"), "").unwrap();
        assert!(Theme::is_loadable("good", Some(&dir)));
        assert!(Theme::is_loadable("amber", Some(&dir)));
        assert!(!Theme::is_loadable("broken", Some(&dir)));
        assert!(!Theme::is_loadable("gone", Some(&dir)));
        assert!(!Theme::is_loadable("../good", Some(&dir)));
    }
}
