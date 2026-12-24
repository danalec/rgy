// SPDX-License-Identifier: AGPL-3.0-only

//! The language the launcher speaks.
//!
//! Priority order:
//! 1. `RGY_LANG` (program-specific override)
//! 2. `LC_ALL` / `LANG` (POSIX environment variables)
//! 3. On Windows, `GetUserDefaultLocaleName` via clean-room `kernel32` FFI
//! 4. Fallback to [`Lang::English`]
//!
//! When the user chooses an explicit `language` in settings (`settings.tsv` or
//! `settings.json`), [`resolve`] applies it on top of the detected OS language.

use rgy_launcher::settings::Settings;
use rgy_launcher::text::Lang;

/// The language the environment / operating system asks for.
pub fn from_env() -> Lang {
    if let Some(lang) = from_opt(|name| std::env::var(name).ok()) {
        return lang;
    }
    #[cfg(windows)]
    if let Some(code) = windows_user_locale()
        && let Some(lang) = Lang::try_from_code(&code)
    {
        return lang;
    }
    Lang::English
}

/// Resolve the active UI language from saved settings and OS environment.
pub fn resolve(settings: &Settings) -> Lang {
    settings.effective_lang(from_env())
}

/// Query Windows `GetUserDefaultLocaleName` without any external crate.
#[cfg(windows)]
fn windows_user_locale() -> Option<String> {
    const LOCALE_NAME_MAX_LENGTH: usize = 85;
    unsafe extern "system" {
        fn GetUserDefaultLocaleName(lpLocaleName: *mut u16, cchLocaleName: i32) -> i32;
    }
    let mut buf = [0u16; LOCALE_NAME_MAX_LENGTH];
    // SAFETY: `buf` is writable for `LOCALE_NAME_MAX_LENGTH` UTF-16 code units.
    let len = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    if len <= 1 {
        return None;
    }
    let slice = &buf[..(len as usize - 1)];
    String::from_utf16(slice).ok()
}

/// The language the environment asks for, read through `get`.
fn from_opt(get: impl Fn(&str) -> Option<String>) -> Option<Lang> {
    for name in ["RGY_LANG", "LC_ALL", "LANG"] {
        let Some(code) = get(name) else {
            continue;
        };
        let code = code.trim();
        if !code.is_empty() {
            return Some(Lang::from_code(code));
        }
    }
    None
}

#[cfg(test)]
fn from(get: impl Fn(&str) -> Option<String>) -> Lang {
    from_opt(get).unwrap_or(Lang::English)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_programs_own_variable_wins() {
        let lang = from(|name| match name {
            "RGY_LANG" => Some("pt-BR".to_string()),
            "LC_ALL" => Some("en_US.UTF-8".to_string()),
            "LANG" => Some("en_US.UTF-8".to_string()),
            _ => None,
        });
        assert_eq!(lang, Lang::Portuguese);
    }

    #[test]
    fn the_locale_all_wins_over_the_locale() {
        let lang = from(|name| match name {
            "LC_ALL" => Some("ja_JP.UTF-8".to_string()),
            "LANG" => Some("en_US.UTF-8".to_string()),
            _ => None,
        });
        assert_eq!(lang, Lang::Japanese);
    }

    #[test]
    fn the_locale_is_the_last_word() {
        let lang = from(|name| match name {
            "LANG" => Some("pt".to_string()),
            _ => None,
        });
        assert_eq!(lang, Lang::Portuguese);
    }

    #[test]
    fn a_machine_that_says_nothing_gets_english() {
        assert_eq!(from(|_| None), Lang::English);
    }

    #[test]
    fn an_empty_variable_does_not_answer_the_question() {
        let lang = from(|name| match name {
            "RGY_LANG" => Some(String::new()),
            "LANG" => Some("es-MX".to_string()),
            _ => None,
        });
        assert_eq!(lang, Lang::Spanish);
    }
}
