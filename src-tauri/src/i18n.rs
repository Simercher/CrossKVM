//! Interface language of the menus, notices and native windows.
//!
//! The whole backend writes fixed source texts, mostly Simplified Chinese: logs,
//! errors and what goes to the other computer. `tr` translates such a text where it is shown. The main window
//! does the same with the same catalog, see src/i18n/runtime-messages.ts; the
//! rules here and there must stay equal, tests/fixtures/backend-translations.json
//! checks both.

use regex::Regex;
use serde::Deserialize;
#[cfg(not(test))]
use std::sync::atomic::{AtomicU8, Ordering};
use std::{collections::HashMap, path::Path, sync::LazyLock};

/// Remembers the language of the last run, because the window that owns the
/// choice loads after the menus and the startup error are already shown.
const LOCALE_FILE: &str = "ui-locale";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Locale {
    Simplified,
    Traditional,
    English,
}

#[cfg(not(test))]
mod store {
    use super::{AtomicU8, Locale, Ordering};
    static CURRENT: AtomicU8 = AtomicU8::new(Locale::Simplified as u8);

    pub(super) fn load() -> u8 {
        CURRENT.load(Ordering::Acquire)
    }
    pub(super) fn swap(next: Locale) -> u8 {
        CURRENT.swap(next as u8, Ordering::AcqRel)
    }
}

/// One language for each test thread, so tests that run side by side do not see
/// each other's choice.
#[cfg(test)]
mod store {
    use super::Locale;
    use std::cell::Cell;
    thread_local! { static CURRENT: Cell<u8> = const { Cell::new(Locale::Simplified as u8) }; }

    pub(super) fn load() -> u8 {
        CURRENT.get()
    }
    pub(super) fn swap(next: Locale) -> u8 {
        CURRENT.replace(next as u8)
    }
}

impl Locale {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "zh-CN" => Some(Self::Simplified),
            "zh-TW" => Some(Self::Traditional),
            "en" => Some(Self::English),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Simplified => "zh-CN",
            Self::Traditional => "zh-TW",
            Self::English => "en",
        }
    }

    /// The same rule as `localeForSystem` in src/i18n/index.ts.
    fn for_system(tag: &str) -> Self {
        let tag = tag.to_ascii_lowercase();
        let mut subtags = tag.split(['-', '_', '.', '@']);
        if subtags.next() != Some("zh") {
            return Self::English;
        }
        let subtags: Vec<_> = subtags.collect();
        if !subtags.contains(&"hans")
            && ["hant", "tw", "hk", "mo"]
                .iter()
                .any(|traditional| subtags.contains(traditional))
        {
            Self::Traditional
        } else {
            Self::Simplified
        }
    }
}

pub fn current() -> Locale {
    match store::load() {
        value if value == Locale::Traditional as u8 => Locale::Traditional,
        value if value == Locale::English as u8 => Locale::English,
        _ => Locale::Simplified,
    }
}

/// Returns whether the language changed. Unknown names change nothing.
pub fn set_locale(name: &str) -> bool {
    Locale::from_name(name).is_some_and(|next| store::swap(next) != next as u8)
}

/// Picks the language for everything shown before the window reports its choice.
pub fn initialize(directory: &Path) {
    let system = sys_locale::get_locale().unwrap_or_default();
    set_locale(startup_locale(directory, &system).name());
}

fn startup_locale(directory: &Path, system: &str) -> Locale {
    // A missing or damaged file only means that the system language decides.
    std::fs::read_to_string(directory.join(LOCALE_FILE))
        .ok()
        .and_then(|name| Locale::from_name(name.trim()))
        .unwrap_or_else(|| Locale::for_system(system))
}

pub fn remember(directory: &Path) -> anyhow::Result<()> {
    let name = current().name();
    let file = directory.join(LOCALE_FILE);
    if std::fs::read_to_string(&file).is_ok_and(|saved| saved == name) {
        return Ok(());
    }
    crate::store::atomic_write(&file, name.as_bytes())
}

/// Translates a text of the backend for display.
pub fn tr(source: &str) -> String {
    translate(source, current()).unwrap_or_else(|| source.to_owned())
}

/// Translates the wording around file names, never a name that happens to equal a message.
pub fn tr_label(label: &str) -> String {
    translate_template(label, current(), false).unwrap_or_else(|| label.to_owned())
}

#[derive(Deserialize)]
struct Translation {
    en: String,
    #[serde(rename = "zh-TW")]
    traditional: String,
    /// Only where the source is English.
    #[serde(rename = "zh-CN")]
    simplified: Option<String>,
}

impl Translation {
    fn get<'a>(&'a self, source: &'a str, locale: Locale) -> &'a str {
        match locale {
            Locale::Simplified => self.simplified.as_deref().unwrap_or(source),
            Locale::Traditional => &self.traditional,
            Locale::English => &self.en,
        }
    }
}

struct Template {
    pattern: Regex,
    names: Vec<String>,
    source: &'static str,
    chinese: bool,
    /// Ends with a nested message, which may itself be a chain of errors.
    open: bool,
}

static PLACEHOLDER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{(\w+)\}").expect("valid pattern"));

static OPEN_END: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{message\d*\}$").expect("valid pattern"));

static CATALOG: LazyLock<HashMap<String, Translation>> = LazyLock::new(|| {
    let read = |json| -> HashMap<String, Translation> {
        serde_json::from_str(json).expect("the message catalog is valid, see tests")
    };
    // The second holds what only a computer with version 0.5.0 still sends.
    read(include_str!("../../src/i18n/backend-messages.json"))
        .into_iter()
        .chain(read(include_str!("../../src/i18n/peer-messages.json")))
        .collect()
});

/// Longer fixed texts are more specific and go first.
static TEMPLATES: LazyLock<Vec<Template>> = LazyLock::new(|| {
    let mut templates: Vec<_> = CATALOG
        .keys()
        .filter(|source| source.contains('{'))
        .map(|source| compile_template(source))
        .collect();
    templates.sort_by_key(|template| {
        let fixed = PLACEHOLDER.replace_all(template.source, "");
        (
            std::cmp::Reverse(fixed.encode_utf16().count()),
            template.source,
        )
    });
    templates
});

fn compile_template(source: &'static str) -> Template {
    let pattern = PLACEHOLDER
        .split(source)
        .map(regex::escape)
        .collect::<Vec<_>>()
        .join("(.+?)");
    Template {
        pattern: Regex::new(&format!("(?s)^{pattern}$")).expect("escaped pattern"),
        names: PLACEHOLDER
            .captures_iter(source)
            .map(|name| name[1].to_owned())
            .collect(),
        source,
        chinese: source.contains(is_han),
        open: OPEN_END.is_match(source),
    }
}

fn is_han(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{3ffff}')
}

fn translate(source: &str, locale: Locale) -> Option<String> {
    translate_exact(source, locale)
        .or_else(|| translate_template(source, locale, true))
        .or_else(|| translate_chain(source, locale))
        .or_else(|| translate_template(source, locale, false))
        .or_else(|| translate_lines(source, locale))
}

fn translate_exact(source: &str, locale: Locale) -> Option<String> {
    CATALOG
        .get(source)
        .map(|translation| translation.get(source, locale).to_owned())
}

/// anyhow joins causes as `outer: inner`. Splits only behind a known message,
/// because a path or a system error may contain the same separator. The first
/// known one from the left cannot be a chain itself, so nothing recurses here and
/// the cost does not explode with the number of separators.
fn translate_chain(source: &str, locale: Locale) -> Option<String> {
    source.match_indices(": ").find_map(|(at, separator)| {
        let outer = &source[..at];
        let head =
            translate_exact(outer, locale).or_else(|| translate_template(outer, locale, false))?;
        let tail = &source[at + separator.len()..];
        let tail = translate(tail, locale).unwrap_or_else(|| tail.to_owned());
        Some(format!("{head}: {tail}"))
    })
}

fn translate_template(source: &str, locale: Locale, only_open: bool) -> Option<String> {
    let chinese = source.contains(is_han);
    TEMPLATES
        .iter()
        .filter(|template| (chinese || !template.chinese) && (template.open || !only_open))
        .find_map(|template| {
            let found = template.pattern.captures(source)?;
            let target = CATALOG.get(template.source)?.get(template.source, locale);
            let values: HashMap<_, _> = template
                .names
                .iter()
                .zip(found.iter().skip(1).flatten())
                .map(|(name, value)| (name.as_str(), translate_value(name, value.as_str(), locale)))
                .collect();
            let text = PLACEHOLDER.replace_all(target, |name: &regex::Captures| {
                values.get(&name[1]).cloned().unwrap_or_default()
            });
            Some(text.into_owned())
        })
}

fn translate_value(name: &str, value: &str, locale: Locale) -> String {
    let translated = if name.starts_with("message") {
        translate(value, locale)
    } else if name == "label" {
        translate_template(value, locale, false)
    } else {
        None
    };
    translated.unwrap_or_else(|| value.to_owned())
}

fn translate_lines(source: &str, locale: Locale) -> Option<String> {
    if !source.contains('\n') {
        return None;
    }
    let lines: Vec<_> = source
        .split('\n')
        .map(|line| (line, translate(line, locale)))
        .collect();
    lines
        .iter()
        .any(|(_, translated)| translated.is_some())
        .then(|| {
            lines
                .into_iter()
                .map(|(line, translated)| translated.unwrap_or_else(|| line.to_owned()))
                .collect::<Vec<_>>()
                .join("\n")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize)]
    struct Case {
        source: String,
        #[serde(flatten)]
        expected: Translation,
    }

    #[derive(Deserialize)]
    struct Fixture {
        messages: Vec<Case>,
        labels: Vec<Case>,
    }

    #[test]
    fn translates_like_the_main_window() {
        let fixture: Fixture = serde_json::from_str(include_str!(
            "../../tests/fixtures/backend-translations.json"
        ))
        .unwrap();
        for locale in [Locale::Simplified, Locale::Traditional, Locale::English] {
            set_locale(locale.name());
            for case in &fixture.messages {
                assert_eq!(tr(&case.source), case.expected.get(&case.source, locale));
            }
            for case in &fixture.labels {
                assert_eq!(
                    tr_label(&case.source),
                    case.expected.get(&case.source, locale)
                );
            }
        }
    }

    #[test]
    fn a_long_chain_of_errors_does_not_block_the_interface() {
        set_locale("en");
        let unknown = "x: ".repeat(500);
        let started = std::time::Instant::now();
        for source in [
            format!("启动检查：{unknown}"),
            format!("未知{unknown}"),
            format!("未知{unknown}共享中"),
            "启动检查：".repeat(200),
            "共享中: ".repeat(300),
        ] {
            tr(&source);
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
    }

    #[test]
    fn the_english_menu_keeps_its_wording() {
        set_locale("en");
        for (source, shown) in [
            ("打开主界面", "Open Deskflow DDC"),
            ("等待连接", "Waiting for peer"),
            ("停用显示器切换", "Disable Display Switching"),
            ("锁定 Windows 接收端", "Lock Windows Receiver"),
            ("停止共享并恢复本机输出", "Stop Sharing & Restore Display"),
        ] {
            assert_eq!(tr(source), shown);
        }
    }

    #[test]
    fn switches_between_the_three_languages_and_ignores_unknown_names() {
        set_locale("zh-CN");
        assert_eq!(tr("停止共享"), "停止共享");
        assert!(set_locale("en"));
        assert!(!set_locale("en"));
        assert_eq!(tr("停止共享"), "Stop Sharing");
        assert!(set_locale("zh-TW"));
        assert_eq!(tr("发送文件…"), "傳送檔案…");
        assert!(!set_locale("fr"));
        assert_eq!(current(), Locale::Traditional);
        set_locale("zh-CN");
    }

    #[test]
    fn the_system_language_selects_the_chinese_script() {
        for tag in [
            "zh-TW",
            "zh-HK",
            "zh-MO",
            "zh-Hant",
            "zh-Hant-HK",
            "zh_TW.UTF-8",
            "zh-Hant-CN",
        ] {
            assert_eq!(Locale::for_system(tag), Locale::Traditional, "{tag}");
        }
        for tag in ["zh", "zh-CN", "zh-SG", "zh-Hans-TW", "zh-Hans", "ZH_cn"] {
            assert_eq!(Locale::for_system(tag), Locale::Simplified, "{tag}");
        }
        for tag in ["en-US", "ja-JP", "", "zha"] {
            assert_eq!(Locale::for_system(tag), Locale::English, "{tag}");
        }
    }

    #[test]
    fn the_last_language_is_used_before_the_window_reports_one() {
        let directory = tempfile::tempdir().unwrap();
        assert_eq!(
            startup_locale(directory.path(), "zh-HK"),
            Locale::Traditional
        );
        set_locale("en");
        remember(directory.path()).unwrap();
        set_locale("zh-CN");
        assert_eq!(startup_locale(directory.path(), "zh-HK"), Locale::English);
        initialize(directory.path());
        assert_eq!(current(), Locale::English);
        std::fs::write(directory.path().join(LOCALE_FILE), "??").unwrap();
        assert_eq!(
            startup_locale(directory.path(), "zh-HK"),
            Locale::Traditional
        );
    }
}
