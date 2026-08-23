//! Interface language, shared by every ACDF process.
//!
//! ACDF ships two languages and no translation files: the pair lives inline at
//! each call site behind [`tr!`], so a string and its counterpart are always
//! reviewed together and a missing key cannot exist. The selected language is
//! process-global because it is a single user preference read from
//! [`Config`](crate::Config), not a per-request parameter — the daemon sets it
//! once at startup and again whenever the config is saved or reloaded.
//!
//! Anything that crosses the IPC boundary as *data* (alert wire lines, rank
//! entries, log records) stays language-neutral; only what a human reads is
//! translated, and it is translated by whichever process renders it.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum Lang {
    /// Simplified Chinese — the default, matching the project's home audience.
    #[default]
    #[serde(rename = "zh-CN", alias = "zh", alias = "zh-Hans", alias = "chinese")]
    Zh = 0,
    #[serde(rename = "en", alias = "en-US", alias = "english")]
    En = 1,
}

impl Lang {
    pub const ALL: [Lang; 2] = [Lang::Zh, Lang::En];

    /// BCP-47-ish tag as persisted in `config.json`.
    pub fn tag(self) -> &'static str {
        match self {
            Lang::Zh => "zh-CN",
            Lang::En => "en",
        }
    }

    /// Endonym, so the picker is readable in whichever language is active.
    pub fn native_name(self) -> &'static str {
        match self {
            Lang::Zh => "中文",
            Lang::En => "English",
        }
    }

    /// Lenient tag parse: anything starting with `zh`/`en` counts, so an
    /// installer or a hand-edited config need not know the exact spelling.
    pub fn from_tag(tag: &str) -> Option<Self> {
        let tag = tag.trim().to_ascii_lowercase();
        if tag.starts_with("zh") || tag.starts_with("chinese") || tag == "cn" {
            Some(Lang::Zh)
        } else if tag.starts_with("en") {
            Some(Lang::En)
        } else {
            None
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }

    pub fn from_index(index: usize) -> Self {
        Self::ALL.get(index).copied().unwrap_or_default()
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(Lang::Zh as u8);

/// Language every [`tr!`] in this process resolves against.
pub fn lang() -> Lang {
    match CURRENT.load(Ordering::Relaxed) {
        1 => Lang::En,
        _ => Lang::Zh,
    }
}

pub fn set_lang(lang: Lang) {
    CURRENT.store(lang as u8, Ordering::Relaxed);
}

static SWITCH_LOCK: Mutex<()> = Mutex::new(());

struct Restore(Lang);

impl Drop for Restore {
    fn drop(&mut self) {
        set_lang(self.0);
    }
}

/// Render something in one specific language, then restore the process
/// language. Calls are serialised, so parallel test threads cannot observe each
/// other's switch — which is the whole reason a global is safe here.
pub fn with_lang<R>(lang: Lang, render: impl FnOnce() -> R) -> R {
    let _serialise = SWITCH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _restore = Restore(self::lang());
    set_lang(lang);
    render()
}

/// Pick the Chinese or English form of one string.
///
/// Both arms are expressions, so a formatted message localises the same way as
/// a literal: `tr!(format!("已添加 {name}"), format!("Added {name}"))`.
#[macro_export]
macro_rules! tr {
    ($zh:expr, $en:expr) => {
        match $crate::i18n::lang() {
            $crate::i18n::Lang::Zh => $zh,
            $crate::i18n::Lang::En => $en,
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_round_trip_and_accept_common_spellings() {
        for lang in Lang::ALL {
            assert_eq!(Lang::from_tag(lang.tag()), Some(lang));
        }
        assert_eq!(Lang::from_tag("zh"), Some(Lang::Zh));
        assert_eq!(Lang::from_tag("zh-Hans-CN"), Some(Lang::Zh));
        assert_eq!(Lang::from_tag("EN-GB"), Some(Lang::En));
        assert_eq!(Lang::from_tag("de"), None);
    }

    #[test]
    fn json_uses_stable_tags_and_accepts_aliases() {
        assert_eq!(serde_json::to_string(&Lang::Zh).unwrap(), "\"zh-CN\"");
        assert_eq!(serde_json::to_string(&Lang::En).unwrap(), "\"en\"");
        assert_eq!(serde_json::from_str::<Lang>("\"en-US\"").unwrap(), Lang::En);
        assert_eq!(serde_json::from_str::<Lang>("\"zh\"").unwrap(), Lang::Zh);
    }

    #[test]
    fn default_is_chinese() {
        assert_eq!(Lang::default(), Lang::Zh);
        assert_eq!(Lang::from_index(usize::MAX), Lang::Zh);
    }

    #[test]
    fn with_lang_restores_the_previous_language() {
        let before = lang();
        let rendered = with_lang(Lang::En, || crate::tr!("中文", "English"));
        assert_eq!(rendered, "English");
        assert_eq!(lang(), before);
    }

    #[test]
    fn with_lang_restores_the_previous_language_after_a_panic() {
        let before = lang();
        let panicked = std::panic::catch_unwind(|| {
            with_lang(Lang::En, || panic!("render failed"));
        });
        assert!(panicked.is_err());
        assert_eq!(lang(), before);
    }
}
