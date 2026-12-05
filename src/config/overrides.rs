//! Command-line overrides of display settings (`--graphics`, `--truecolor`,
//! `--animations`, `--language`, `--reshape-rtl` and their `--no-` forms).
//!
//! An override replaces the loaded value for this run only. [`Config::save`]
//! writes the value from the config file back in its place, so a session
//! started with `rc --language de` never makes German the saved language. The
//! one exception is a setting the user changes in Settings: once its live value
//! differs from the override, that is a deliberate choice and it is saved.

use super::Config;
use std::sync::OnceLock;

/// The settings forced from the command line; `None` leaves a setting alone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CliOverrides {
    /// Canonical `graphics` value: `auto`, `off`, `kitty`, `sixel` or `iterm`.
    pub graphics: Option<String>,
    pub truecolor: Option<bool>,
    pub animation: Option<bool>,
    /// A language's display name (as [`Config::language`] stores it). While the
    /// command line is parsed it holds the name or code the user typed, which
    /// `main` then resolves against the language files.
    pub language: Option<String>,
    pub reshape_rtl: Option<bool>,
}

impl CliOverrides {
    pub fn is_empty(&self) -> bool {
        *self == CliOverrides::default()
    }

    /// The override as the value `Config::language` holds (English = `None`).
    fn language_value(&self) -> Option<Option<String>> {
        self.language.as_ref().map(|name| (name != "English").then(|| name.clone()))
    }
}

/// The canonical `graphics` value for a command-line argument, or `None` when
/// it names no known mode.
pub fn graphics_mode(arg: &str) -> Option<&'static str> {
    match arg.trim().to_ascii_lowercase().as_str() {
        "auto" => Some("auto"),
        "off" | "none" => Some("off"),
        "kitty" => Some("kitty"),
        "sixel" => Some("sixel"),
        "iterm" | "iterm2" => Some("iterm"),
        _ => None,
    }
}

/// The overrides from the command line, set once by `main` before the config
/// is loaded.
static CLI_OVERRIDES: OnceLock<CliOverrides> = OnceLock::new();

/// Record the command-line overrides that [`Config::load`] applies.
pub fn set_cli_overrides(overrides: CliOverrides) {
    let _ = CLI_OVERRIDES.set(overrides);
}

pub(super) fn cli_overrides() -> Option<&'static CliOverrides> {
    CLI_OVERRIDES.get().filter(|o| !o.is_empty())
}

/// The overrides in force plus the values they replaced, so `save` can put the
/// file's own values back.
#[derive(Debug, Clone)]
pub(crate) struct Overridden {
    overrides: CliOverrides,
    graphics: String,
    truecolor: Option<bool>,
    animation: bool,
    language: Option<String>,
    reshape_rtl: bool,
}

impl Config {
    /// Replace the overridden settings for this run, remembering the values
    /// they replace.
    pub fn apply_cli_overrides(&mut self, o: &CliOverrides) {
        if o.is_empty() {
            return;
        }
        self.cli_overridden = Some(Box::new(Overridden {
            overrides: o.clone(),
            graphics: self.graphics.clone(),
            truecolor: self.truecolor,
            animation: self.animation,
            language: self.language.clone(),
            reshape_rtl: self.reshape_rtl,
        }));
        if let Some(g) = &o.graphics {
            self.graphics = g.clone();
        }
        if let Some(t) = o.truecolor {
            self.truecolor = Some(t);
        }
        if let Some(a) = o.animation {
            self.animation = a;
        }
        if let Some(lang) = o.language_value() {
            self.language = lang;
        }
        if let Some(r) = o.reshape_rtl {
            self.reshape_rtl = r;
        }
    }

    /// The config as it should be written to disk: each setting still at its
    /// command-line override goes back to the value it replaced.
    pub(super) fn for_disk(&self) -> std::borrow::Cow<'_, Config> {
        let Some(prev) = &self.cli_overridden else {
            return std::borrow::Cow::Borrowed(self);
        };
        let o = &prev.overrides;
        let mut c = self.clone();
        c.cli_overridden = None;
        if o.graphics.as_ref() == Some(&c.graphics) {
            c.graphics = prev.graphics.clone();
        }
        if o.truecolor.is_some() && o.truecolor == c.truecolor {
            c.truecolor = prev.truecolor;
        }
        if o.animation == Some(c.animation) {
            c.animation = prev.animation;
        }
        if o.language_value().as_ref() == Some(&c.language) {
            c.language = prev.language.clone();
        }
        if o.reshape_rtl == Some(c.reshape_rtl) {
            c.reshape_rtl = prev.reshape_rtl;
        }
        std::borrow::Cow::Owned(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved() -> Config {
        Config {
            graphics: "sixel".into(),
            truecolor: None,
            animation: false,
            language: Some("Deutsch".into()),
            reshape_rtl: true,
            ..Config::default()
        }
    }

    fn all_overrides() -> CliOverrides {
        CliOverrides {
            graphics: Some("off".into()),
            truecolor: Some(true),
            animation: Some(true),
            language: Some("English".into()),
            reshape_rtl: Some(false),
        }
    }

    #[test]
    fn overrides_replace_the_loaded_values() {
        let mut c = saved();
        c.apply_cli_overrides(&all_overrides());
        assert_eq!(c.graphics, "off");
        assert_eq!(c.truecolor, Some(true));
        assert!(c.animation);
        assert_eq!(c.language, None, "English is stored as no language");
        assert!(!c.reshape_rtl);
    }

    #[test]
    fn saving_writes_the_file_values_back_not_the_overrides() {
        let mut c = saved();
        c.apply_cli_overrides(&all_overrides());
        // An unrelated setting changed during the session is still saved.
        c.theme = "Other".into();
        let disk = c.for_disk();
        assert_eq!(disk.graphics, "sixel");
        assert_eq!(disk.truecolor, None);
        assert!(!disk.animation);
        assert_eq!(disk.language.as_deref(), Some("Deutsch"));
        assert!(disk.reshape_rtl);
        assert_eq!(disk.theme, "Other");
        // And the TOML written carries no trace of the overrides.
        let text = toml::to_string_pretty(&*disk).unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.graphics, "sixel");
        assert_eq!(back.language.as_deref(), Some("Deutsch"));
    }

    #[test]
    fn a_setting_changed_in_settings_after_an_override_is_saved() {
        let mut c = saved();
        c.apply_cli_overrides(&all_overrides());
        // The user picks other values in the Settings dialog.
        c.graphics = "kitty".into();
        c.language = Some("Français".into());
        c.animation = false;
        let disk = c.for_disk();
        assert_eq!(disk.graphics, "kitty");
        assert_eq!(disk.language.as_deref(), Some("Français"));
        assert!(!disk.animation);
        // Untouched overrides still revert.
        assert_eq!(disk.truecolor, None);
        assert!(disk.reshape_rtl);
    }

    #[test]
    fn without_overrides_the_config_is_saved_as_is() {
        let mut c = saved();
        c.apply_cli_overrides(&CliOverrides::default());
        assert!(c.cli_overridden.is_none());
        assert!(matches!(c.for_disk(), std::borrow::Cow::Borrowed(_)));
    }

    #[test]
    fn graphics_modes_are_canonicalized() {
        assert_eq!(graphics_mode("Kitty"), Some("kitty"));
        assert_eq!(graphics_mode("iterm2"), Some("iterm"));
        assert_eq!(graphics_mode("none"), Some("off"));
        assert_eq!(graphics_mode("AUTO"), Some("auto"));
        assert_eq!(graphics_mode("vga"), None);
    }
}
