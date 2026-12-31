//! Interface language. English is the default, French the only translation.
//! Each text is written in both languages where it is used, with `tr!`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    Fr,
}

impl Lang {
    /// `setting` is "en", "fr" or "auto" (the system language).
    pub fn resolve(setting: &str) -> Lang {
        match setting {
            "en" => Lang::En,
            "fr" => Lang::Fr,
            _ => system(),
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Fr => "fr",
        }
    }
}

fn system() -> Lang {
    static SYSTEM: OnceLock<Lang> = OnceLock::new();
    *SYSTEM.get_or_init(|| match sys_locale::get_locale() {
        Some(l) if l.to_lowercase().starts_with("fr") => Lang::Fr,
        _ => Lang::En,
    })
}

static FRENCH: AtomicBool = AtomicBool::new(false);

/// Language for texts built away from the config (errors, menus…). Updated each time the config is read.
pub fn current() -> Lang {
    if FRENCH.load(Ordering::Relaxed) {
        Lang::Fr
    } else {
        Lang::En
    }
}

pub fn set_current(lang: Lang) {
    FRENCH.store(lang == Lang::Fr, Ordering::Relaxed);
}

/// `tr!(lang, "English {}", "Français {}", args…)`: formats the text of the given language.
#[macro_export]
macro_rules! tr {
    ($lang:expr, $en:literal, $fr:literal $(, $arg:expr)* $(,)?) => {
        match $lang {
            $crate::i18n::Lang::En => format!($en $(, $arg)*),
            $crate::i18n::Lang::Fr => format!($fr $(, $arg)*),
        }
    };
}
