//! Design tokens shared by every view: spacing, marks and text styles, plus the two shapes built
//! from them (overlay box, selectable row). `docs/TUI-DESIGN-SYSTEM.md` explains the rules.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders};
use unicode_width::UnicodeWidthStr;

use crate::theme::Theme;

/// Blank columns between two table columns (24pt).
pub(crate) const COLUMN_GAP: usize = 3;
/// Widest row of prose, so that the eye finds the start of the next row on a wide screen. Code,
/// tables, diffs and command output use the whole pane.
pub(crate) const MEASURE: usize = 100;

/// Columns a session title gets where it stands next to other text. Titles come from prompts and
/// agents and may be much longer than a label.
pub(crate) const TITLE_WIDTH: usize = 24;
/// Columns dividing two panels: a blank one and a faint line. The padding column of the second
/// panel follows, for a gap of 3 columns (24pt) with the line in the middle.
pub(crate) const PANEL_GAP: u16 = 2;
/// Screen height from which the transcript has blank rows between its title, prompts and replies.
pub(crate) const AIRY_MIN_HEIGHT: u16 = 30;
/// Bar in the first column of the selected row.
pub(crate) const SELECT_BAR: &str = "▌";
/// The first two columns of a selectable row: the bar and one space.
const SELECT_MARK: &str = "▌ ";
/// Collapsed and expanded groups.
pub(crate) const FOLDED: &str = "▸";
pub(crate) const UNFOLDED: &str = "▾";

/// Heading of a panel, a section or an overlay.
pub(crate) fn title(theme: &Theme) -> Style {
    Style::default()
        .fg(theme.title)
        .add_modifier(Modifier::BOLD)
}

/// Secondary information: anything the user may skip.
pub(crate) fn meta(theme: &Theme) -> Style {
    Style::default().fg(theme.muted)
}

/// Fold arrow of a group.
pub(crate) fn fold_arrow(open: bool) -> &'static str {
    if open {
        UNFOLDED
    } else {
        FOLDED
    }
}

/// The box of every overlay. Only overlays have a box, so a box always means "on top".
pub(crate) fn overlay_block(theme: &Theme, text: impl Into<String>) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.border))
        .title(Line::styled(text.into(), title(theme)))
}

/// A row of a list the cursor moves in: two mark columns, then `spans`. The selected row has the
/// accent bar and the selection tint across `width` columns, and keeps its own text colours.
pub(crate) fn select_row(
    spans: Vec<Span<'static>>,
    selected: bool,
    width: usize,
    theme: &Theme,
) -> Line<'static> {
    let mark = if selected { SELECT_MARK } else { "  " };
    let mut line = Line::from(Span::styled(mark, Style::default().fg(theme.accent)));
    line.spans.extend(spans);
    if !selected {
        return line;
    }
    let used: usize = line.spans.iter().map(|s| s.content.width()).sum();
    line.push_span(Span::raw(" ".repeat(width.saturating_sub(used))));
    line.patch_style(theme.selection())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_row_marks_and_tints_only_the_selected_row() {
        let theme = Theme::default();
        let spans = || vec![Span::raw("名稱")];
        let plain = select_row(spans(), false, 10, &theme);
        assert_eq!(plain.to_string(), "  名稱");
        assert_eq!(plain.style, Style::default());

        let selected = select_row(spans(), true, 10, &theme);
        assert_eq!(selected.to_string(), "▌ 名稱    ");
        assert_eq!(selected.width(), 10);
        assert_eq!(selected.style, theme.selection());
        assert_eq!(selected.spans[0].style.fg, Some(theme.accent));

        // Too narrow to pad: the text is left as it is.
        assert_eq!(select_row(spans(), true, 3, &theme).to_string(), "▌ 名稱");
    }
}
