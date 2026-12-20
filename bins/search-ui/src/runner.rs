// SPDX-License-Identifier: Apache-2.0

//! Host action backend for the terminal UI (`rgxy` implements [`Runner`]).
//! Lives here rather than in `rgy-launcher` because the model is `no_std`.

use rgy_launcher::text::Text;
use rgy_launcher::{Overrides, Queries, Settings, Stars};

/// Outcome of deleting the local name index (blob and sidecars).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deleted {
    Nothing,
    Files(usize),
}

impl Deleted {
    /// Localized summary sentence for the settings row.
    pub fn sentence(self, text: &Text) -> String {
        match self {
            Deleted::Nothing => text.index_deleted_nothing.to_string(),
            Deleted::Files(count) => {
                let word = if count == 1 {
                    text.index_file_one
                } else {
                    text.index_files_many
                };
                text.index_deleted
                    .replace("{}", &word.replace("{}", &count.to_string()))
            }
        }
    }
}

/// Formatted index summary for the settings panel, or `text.index_none`.
pub fn index_line(blob: Option<&std::path::Path>, lang: rgy_launcher::text::Lang) -> String {
    let text = Text::for_lang(lang);
    let Some(blob) = blob else {
        return text.index_none.to_string();
    };
    let Some((root, entries, bytes, built)) = rgy_name_core::persist::measure(blob) else {
        return text.index_none.to_string();
    };
    let root = if root.is_empty() {
        "—".to_string()
    } else {
        root
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Settings::index_line(&root, entries, bytes, built, now, lang)
}

/// Settings and stars loaded from an imported bundle, plus the source path.
#[derive(Debug, Clone, PartialEq)]
pub struct Bundle {
    pub settings: Settings,
    pub stars: Stars,
    pub path: String,
}

/// Platform actions provided by the host to the terminal UI.
pub trait Runner {
    /// Returns `false` for [`NoRunner`] so the UI falls back to informational notices.
    fn available(&self) -> bool {
        true
    }

    fn open(&self, path: &str) -> Result<(), String>;

    fn open_folder(&self, path: &str) -> Result<(), String>;

    fn open_terminal(&self, _path: &str) -> Result<(), String> {
        Err(String::from("no runner"))
    }

    /// Copy `path` to the clipboard and return the localized notice string.
    fn copy_path(&self, path: &str) -> Result<&'static str, String>;

    fn paste_text(&self) -> Option<String>;

    fn settings(&self) -> Settings;

    /// Keys locked by the hand-edited `settings.json` overlay as of the last [`Runner::settings`].
    fn overrides(&self) -> Overrides {
        Overrides::default()
    }

    fn save_settings(&self, settings: &Settings) -> Result<(), String>;

    fn queries(&self) -> Queries {
        Queries::new()
    }

    fn save_queries(&self, _queries: &Queries) -> Result<(), String> {
        Err(String::from("no runner"))
    }

    /// Start the daemon asynchronously; completion messages arrive via [`Runner::daemon_news`].
    fn start_daemon(&self) -> Result<String, String> {
        Err(String::from("no runner"))
    }

    /// Poll for completion output from [`Runner::start_daemon`].
    fn daemon_news(&self) -> Option<String> {
        None
    }

    fn stars(&self) -> Stars {
        Stars::new()
    }

    fn save_stars(&self, _stars: &Stars) -> Result<(), String> {
        Ok(())
    }

    fn stop_daemon(&self) -> Result<String, String> {
        Err(String::from("the terminal cannot stop the daemon here"))
    }

    fn index_blob(&self) -> Option<std::path::PathBuf> {
        None
    }

    fn delete_index(&self) -> Result<Deleted, String> {
        Err(String::from("the terminal cannot delete the index here"))
    }

    /// Export settings and stars to a bundle file, returning its full path.
    fn export_bundle(&self, _settings: &Settings, _stars: &Stars) -> Result<String, String> {
        Err(String::from("the terminal cannot export a bundle here"))
    }

    /// Atomically parse and apply a settings/stars bundle before persisting.
    fn import_bundle(&self) -> Result<Bundle, String> {
        Err(String::from("the terminal cannot import a bundle here"))
    }

    /// Ensure `settings.json` exists and open it in the user's editor/program.
    fn open_settings_json(&self) -> Result<String, String> {
        Err(String::from("the terminal cannot open settings.json here"))
    }

    /// Open `path` in the configured `$VISUAL`/`$EDITOR` (or platform default editor).
    fn open_editor(&self, _path: &str) -> Result<(), String> {
        Err(String::from("editor not configured"))
    }

    /// Whether opening the editor requires suspending the terminal raw/alternate screen.
    fn editor_needs_terminal(&self) -> bool {
        false
    }

    /// Run the configured editor in the foreground with inherited stdio while TUI is suspended.
    fn open_editor_foreground(&self, path: &str) -> Result<(), String> {
        self.open_editor(path)
    }

    /// Recently opened/searched items or queries supplied by the host runner.
    fn recents(&self) -> Vec<String> {
        Vec::new()
    }

    /// Validated custom user themes loaded from the host config directory.
    fn custom_themes(&self) -> Vec<(String, rgy_launcher::Theme)> {
        Vec::new()
    }

    /// Whether the host desktop/OS currently prefers a light colour scheme.
    fn system_is_light(&self) -> bool {
        false
    }
}

/// Fallback [`Runner`] when no host machine is attached (`available() == false`).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoRunner;

impl Runner for NoRunner {
    fn available(&self) -> bool {
        false
    }

    fn open(&self, _path: &str) -> Result<(), String> {
        Err(String::from("no runner"))
    }

    fn open_folder(&self, _path: &str) -> Result<(), String> {
        Err(String::from("no runner"))
    }

    fn copy_path(&self, _path: &str) -> Result<&'static str, String> {
        Err(String::from("no runner"))
    }

    fn paste_text(&self) -> Option<String> {
        None
    }

    fn settings(&self) -> Settings {
        Settings::default()
    }

    fn save_settings(&self, _settings: &Settings) -> Result<(), String> {
        Err(String::from("no runner"))
    }

    fn queries(&self) -> Queries {
        Queries::new()
    }

    fn save_queries(&self, _queries: &Queries) -> Result<(), String> {
        Err(String::from("no runner"))
    }

    fn start_daemon(&self) -> Result<String, String> {
        Err(String::from("no runner"))
    }
}
