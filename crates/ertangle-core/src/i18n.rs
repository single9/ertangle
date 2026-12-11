//! UI language: translate user-facing strings via gettext `.po` catalogs.
//!
//! Traditional Chinese in source code is the `msgid`; translations for each language live in
//! `locales/<lang>.po` at the repo root and are embedded via `include_str!`. Strings are wrapped
//! with [`tr::tr!`]; missing translations (or empty `msgstr`) fall back to the original string.
//!
//! `tr` registers translators per crate (using the first segment of `module_path!()` as domain),
//! so switching languages requires registering all crates that call `tr!`; see [`DOMAINS`].

use std::borrow::Cow;
use std::cell::Cell;

#[doc(hidden)]
pub use tr as __tr;

/// Mark a string literal for translation without translating it immediately (gettext `N_`):
/// for `&'static str` tables so `xtr -k tr_noop` can extract it; translate at display time with [`tr_dyn!`].
#[macro_export]
macro_rules! tr_noop {
    ($s:literal) => {
        $s
    };
}

/// Translate a string known only at runtime (usually from a [`tr_noop!`]-marked table), returning `String`.
/// Because it is not a literal, `xtr` cannot extract it, so the original text must be marked elsewhere with `tr_noop!` or `tr!`.
#[macro_export]
macro_rules! tr_dyn {
    ($s:expr) => {
        $crate::i18n::__tr::internal::with_translator(module_path!(), |t| {
            t.translate($s, None).into_owned()
        })
    };
}
use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, OnceLock};

/// UI language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    /// Traditional Chinese (original text, no translation file needed).
    ZhTw,
    En,
}

/// Available languages: `(config_value, display_name)`. Display names use each language's own script and are not translated.
pub const LANGUAGES: [(Language, &str, &str); 2] = [
    (Language::ZhTw, "zh-TW", "繁體中文"),
    (Language::En, "en", "English"),
];

/// Crates that call `tr!` (crate names in snake_case). Add new crates here when needed.
const DOMAINS: [&str; 5] = [
    "ertangle",
    "ertangle_core",
    "ertangle_adapter",
    "ertangle_daemon",
    "ertangle_tui",
];

const EN_PO: &str = include_str!("../locales/en.po");

static CURRENT: AtomicU8 = AtomicU8::new(0);

impl Language {
    /// Parse config or env var value into a language. Recognizes forms like `zh`, `zh_TW.UTF-8`, `en_US`.
    pub fn parse(s: &str) -> Option<Language> {
        let s = s.trim().to_ascii_lowercase().replace('_', "-");
        let base = s.split(['.', '@']).next().unwrap_or("");
        if base.starts_with("zh") {
            Some(Language::ZhTw)
        } else if base == "en" || base.starts_with("en-") {
            Some(Language::En)
        } else {
            None
        }
    }

    /// Value written to the config file.
    pub fn code(self) -> &'static str {
        match self {
            Language::ZhTw => "zh-TW",
            Language::En => "en",
        }
    }
}

/// Resolve language: config value (`auto` or blank treated as unset) -> `LC_ALL`/`LC_MESSAGES`/`LANG` -> Traditional Chinese.
pub fn resolve(setting: Option<&str>) -> Language {
    resolve_with(setting, |k| std::env::var(k).ok())
}

fn resolve_with(setting: Option<&str>, env: impl Fn(&str) -> Option<String>) -> Language {
    if let Some(l) = setting
        .filter(|s| !s.trim().is_empty() && !s.trim().eq_ignore_ascii_case("auto"))
        .and_then(Language::parse)
    {
        return l;
    }
    // Pick the first non-empty variable in POSIX priority order; unrecognized values like `C`/`POSIX` fall back to default.
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|k| env(k).filter(|v| !v.is_empty()))
        .and_then(|v| Language::parse(&v))
        .unwrap_or(Language::ZhTw)
}

/// Current UI language.
pub fn current() -> Language {
    match CURRENT.load(Ordering::Relaxed) {
        1 => Language::En,
        _ => Language::ZhTw,
    }
}

thread_local! {
    /// Language forced on this thread, overriding the UI language.
    static OVERRIDE: Cell<Option<Language>> = const { Cell::new(None) };
}

/// Restores the previous override when dropped.
#[must_use]
pub struct LanguageScope(Option<Language>);

impl Drop for LanguageScope {
    fn drop(&mut self) {
        OVERRIDE.set(self.0);
    }
}

fn scope(lang: Option<Language>) -> LanguageScope {
    LanguageScope(OVERRIDE.replace(lang))
}

/// Makes `tr!` on this thread answer in English, for text an agent reads.
pub fn agent_scope() -> LanguageScope {
    // Without the catalog the text stays in the source language, which is all that can be done.
    let _ = install();
    scope(Some(Language::En))
}

/// Back to the UI language inside an [`agent_scope`], for text a human reads.
pub fn ui_scope() -> LanguageScope {
    scope(None)
}

/// Registers the translators once; which language they answer in is decided per call.
fn install() -> Result<(), String> {
    static INSTALLED: OnceLock<Result<(), String>> = OnceLock::new();
    INSTALLED
        .get_or_init(|| {
            let catalog = catalog()?;
            for d in DOMAINS {
                tr::internal::set_translator(d, Switched(Shared(catalog.clone())));
            }
            Ok(())
        })
        .clone()
}

/// Switch UI language; takes effect immediately for all subsequent `tr!` calls. Keeps original text and returns an error if parsing fails.
pub fn set_language(lang: Language) -> Result<(), String> {
    install()?;
    CURRENT.store(lang as u8, Ordering::Relaxed);
    Ok(())
}

/// Parse the English catalog (Traditional Chinese needs none) only once.
fn catalog() -> Result<Arc<Catalog>, String> {
    static EN: OnceLock<Result<Arc<Catalog>, String>> = OnceLock::new();
    EN.get_or_init(|| Catalog::parse(EN_PO).map(Arc::new))
        .clone()
}

/// Translations for one language: `(msgctxt, msgid)` -> singular or plural forms.
///
/// Avoids `tr::PoTranslator`: its `from_vec_u8` passes content to rspolib's `byte_content`,
/// which rspolib ignores when reading `.po` files, yielding an empty table (tr 0.1.11 / rspolib 0.1.2).
/// Building the map directly also skips fuzzy, obsolete (`#~`), and empty `msgstr` entries so they fall back to original text.
struct Catalog {
    map: HashMap<(Option<String>, String), Vec<String>>,
}

impl Catalog {
    fn parse(src: &str) -> Result<Catalog, String> {
        let file = rspolib::pofile(src).map_err(|e| e.to_string())?;
        let map = file
            .entries
            .into_iter()
            .filter(|e| !e.obsolete && !e.flags.iter().any(|f| f == "fuzzy"))
            .filter_map(|e| {
                let forms = if e.msgid_plural.is_some() {
                    e.msgstr_plural
                } else {
                    e.msgstr.into_iter().collect()
                };
                (!forms.is_empty() && forms.iter().all(|f| !f.is_empty()))
                    .then_some(((e.msgctxt, e.msgid), forms))
            })
            .collect();
        Ok(Catalog { map })
    }

    fn get(&self, msgid: &str, context: Option<&str>) -> Option<&[String]> {
        self.map
            .get(&(context.map(str::to_string), msgid.to_string()))
            .map(Vec::as_slice)
    }
}

/// Multiple domains share the same translation catalog.
struct Shared(Arc<Catalog>);

impl tr::Translator for Shared {
    fn translate<'a>(&'a self, string: &'a str, context: Option<&'a str>) -> Cow<'a, str> {
        match self.0.get(string, context) {
            Some([t, ..]) => Cow::Borrowed(t),
            _ => Cow::Borrowed(string),
        }
    }

    /// Plural forms only support `nplurals=2; plural=(n != 1)` (English); extend when adding languages with other rules.
    fn ntranslate<'a>(
        &'a self,
        n: u64,
        singular: &'a str,
        plural: &'a str,
        context: Option<&'a str>,
    ) -> Cow<'a, str> {
        let idx = usize::from(n != 1);
        match self.0.get(singular, context).and_then(|f| f.get(idx)) {
            Some(t) => Cow::Borrowed(t),
            None => Cow::Borrowed(if n == 1 { singular } else { plural }),
        }
    }
}

/// Answers in the thread's override or else the UI language.
struct Switched(Shared);

impl Switched {
    fn english(&self) -> bool {
        OVERRIDE.get().unwrap_or_else(current) == Language::En
    }
}

impl tr::Translator for Switched {
    fn translate<'a>(&'a self, string: &'a str, context: Option<&'a str>) -> Cow<'a, str> {
        if self.english() {
            self.0.translate(string, context)
        } else {
            Cow::Borrowed(string)
        }
    }

    fn ntranslate<'a>(
        &'a self,
        n: u64,
        singular: &'a str,
        plural: &'a str,
        context: Option<&'a str>,
    ) -> Cow<'a, str> {
        if self.english() {
            self.0.ntranslate(n, singular, plural, context)
        } else {
            Cow::Borrowed(if n == 1 { singular } else { plural })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_locale_strings() {
        assert_eq!(Language::parse("zh-TW"), Some(Language::ZhTw));
        assert_eq!(Language::parse("zh_TW.UTF-8"), Some(Language::ZhTw));
        assert_eq!(Language::parse("en"), Some(Language::En));
        assert_eq!(Language::parse("en_US.UTF-8"), Some(Language::En));
        assert_eq!(Language::parse("C"), None);
        assert_eq!(Language::parse("fr_FR"), None);
    }

    #[test]
    fn resolve_order() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            }
        };
        let none = env(&[]);
        assert_eq!(resolve_with(None, none), Language::ZhTw);
        assert_eq!(resolve_with(Some("en"), none), Language::En);
        let en = env(&[("LANG", "en_US.UTF-8")]);
        assert_eq!(resolve_with(Some("auto"), en), Language::En);
        assert_eq!(resolve_with(Some("zh-TW"), en), Language::ZhTw);
        // LC_ALL takes precedence over LANG.
        let mixed = env(&[("LC_ALL", "zh_TW.UTF-8"), ("LANG", "en_US.UTF-8")]);
        assert_eq!(resolve_with(None, mixed), Language::ZhTw);
        // Unrecognized value (C) uses default without falling through.
        let c = env(&[("LC_ALL", "C"), ("LANG", "en_US.UTF-8")]);
        assert_eq!(resolve_with(None, c), Language::ZhTw);
    }

    #[test]
    fn an_agent_scope_is_english_on_its_own_thread_only() {
        let say = || tr::tr!("已建立任務 {id}", id = 1);
        let zh = say();
        {
            let _agent = agent_scope();
            assert_eq!(say(), "Created task 1");
            let ui = ui_scope();
            assert_eq!(say(), zh);
            drop(ui);
            assert_eq!(std::thread::spawn(say).join().unwrap(), zh);
        }
        assert_eq!(say(), zh);
    }

    #[test]
    fn embedded_po_parses() {
        assert!(catalog().is_ok());
    }

    #[test]
    fn empty_msgstr_falls_back() {
        let po = "msgid \"\"\nmsgstr \"Content-Type: text/plain; charset=UTF-8\\n\"\n\n\
                  msgid \"甲\"\nmsgstr \"\"\n\nmsgid \"乙 {n}\"\nmsgstr \"B {n}\"\n\n\
                  #, fuzzy\nmsgid \"丙\"\nmsgstr \"C\"\n";
        let t = Shared(Arc::new(Catalog::parse(po).unwrap()));
        use tr::Translator;
        assert_eq!(t.translate("甲", None), "甲");
        assert_eq!(t.translate("乙 {n}", None), "B {n}");
        assert_eq!(t.translate("沒有這條", None), "沒有這條");
        // Fuzzy entries are ignored.
        assert_eq!(t.translate("丙", None), "丙");
    }
}
