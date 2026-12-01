//! End-to-end: `tr!` results after switching language. Placed in a separate test binary
//! because language is global state and would interfere with unit tests asserting Chinese strings.

use ertangle_core::i18n::{self, Language};

/// Translate using the `ertangle_tui` domain (same path as `tr!` in TUI).
fn tui(msgid: &str) -> String {
    tr::internal::with_translator("ertangle_tui", |t| t.translate(msgid, None).into_owned())
}

#[test]
fn switch_language_round_trip() {
    assert_eq!(tui("介面語言"), "介面語言");

    i18n::set_language(Language::En).unwrap();
    assert_eq!(i18n::current(), Language::En);
    assert_eq!(tui("介面語言"), "Language");
    // Named placeholders are preserved for `runtime_format` substitution.
    assert_eq!(tui("{agent} 的預設 model"), "{agent} model");
    assert_eq!(
        tr::runtime_format!(tui("{agent} 的預設 model"), agent = "claude"),
        "claude model"
    );
    // Missing translations fall back to the original string.
    assert_eq!(tui("沒有這條翻譯"), "沒有這條翻譯");

    i18n::set_language(Language::ZhTw).unwrap();
    assert_eq!(i18n::current(), Language::ZhTw);
    assert_eq!(tui("介面語言"), "介面語言");
}
