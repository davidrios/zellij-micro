//! Zellij distributions.
//!
//! A distribution is a build that bundles its own name, configuration, layouts and keybinding
//! presets into the executable.
//!
//! Stock Zellij is itself expressed as a distribution (see [`Distribution::zellij`]), so there is
//! only ever one code path.
//!
//! Distributions are declared at compile time by depending on the `zellij` crate and calling
//! `zellij::run` with a [`Distribution`] instead of using the `zellij` binary directly.

use std::sync::OnceLock;

/// A layout bundled into the executable, addressable by name wherever a builtin layout name is
/// accepted (`--layout`, `default_layout`, `zellij setup --dump-layout`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DistributionLayout {
    pub name: &'static str,
    pub layout: &'static str,
}

impl DistributionLayout {
    pub fn new(name: &'static str, layout: &'static str) -> Self {
        DistributionLayout { name, layout }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DistributionKeybindPreset {
    pub name: &'static str,
    pub preset: &'static str,
}

impl DistributionKeybindPreset {
    pub fn new(name: &'static str, preset: &'static str) -> Self {
        DistributionKeybindPreset { name, preset }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Distribution {
    /// Lowercase, filesystem-safe identifier. Every path this distribution owns is named after
    /// it: `~/.config/<name>`, `/etc/<name>`, `<prefix>/share/<name>`, the temporary directory,
    /// the log file, and the command name shown in help output.
    pub name: &'static str,
    /// Human-readable name, shown in `zellij setup --check`. Defaults to `name`.
    pub display_name: &'static str,
    pub app_id: &'static str,
    pub version: &'static str,
    /// `(qualifier, organization, application)` for the platform-specific config, cache, data and
    /// runtime directories. Defaults to `("", "", name)`.
    pub project_dirs: Option<(&'static str, &'static str, &'static str)>,
    /// Layered between Zellij's default configuration and the user's `config.kdl`
    pub config: Option<&'static str>,
    pub layouts: Vec<DistributionLayout>,
    pub keybind_presets: Vec<DistributionKeybindPreset>,
    is_stock_zellij: bool,
}

impl Distribution {
    pub fn new(name: &'static str, version: &'static str) -> Self {
        Distribution {
            name,
            display_name: name,
            app_id: name,
            version,
            project_dirs: None,
            config: None,
            layouts: vec![],
            keybind_presets: vec![],
            is_stock_zellij: false,
        }
    }
    pub fn with_display_name(mut self, display_name: &'static str) -> Self {
        self.display_name = display_name;
        self
    }
    pub fn with_config(mut self, config: &'static str) -> Self {
        self.config = Some(config);
        self
    }
    pub fn with_layout(mut self, layout: DistributionLayout) -> Self {
        self.layouts.push(layout);
        self
    }
    /// uzellij. All of its paths (config, cache, sockets, logs) are named `uzellij`
    /// so it can run side by side with a regular Zellij install without sharing state.
    pub fn zellij() -> Self {
        Distribution {
            name: "uzellij",
            display_name: "uzellij",
            app_id: ZELLIJ_APP_ID,
            version: crate::consts::VERSION,
            project_dirs: None,
            config: None,
            layouts: vec![],
            keybind_presets: vec![],
            is_stock_zellij: true,
        }
    }
    pub fn is_stock_zellij(&self) -> bool {
        self.is_stock_zellij
    }
    /// The `(qualifier, organization, application)` triple for the platform directories
    pub fn project_dirs(&self) -> (&'static str, &'static str, &'static str) {
        if let Some(project_dirs) = self.project_dirs {
            return project_dirs;
        }
        ("", "", self.name)
    }
    fn layout(&self, name: &str) -> Option<&DistributionLayout> {
        self.layouts.iter().find(|layout| layout.name == name)
    }
    fn keybind_preset(&self, name: &str) -> Option<&DistributionKeybindPreset> {
        self.keybind_presets
            .iter()
            .find(|preset| preset.name == name)
    }
}

pub const ZELLIJ_APP_ID: &str = "dev.zellij.Zellij";

static DISTRIBUTION: OnceLock<Distribution> = OnceLock::new();

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DistributionError {
    AlreadySet,
    InvalidName(String),
    DuplicateLayoutName(String),
    DuplicateKeybindPresetName(String),
}

impl std::fmt::Display for DistributionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DistributionError::AlreadySet => {
                write!(f, "A distribution has already been set for this process")
            },
            DistributionError::InvalidName(name) => write!(
                f,
                "'{}' is not a usable distribution name. It names the configuration, cache, data \
                 and temporary directories as well as the command itself, so it must be non-empty \
                 and contain only lowercase letters, digits, '-' and '_'. Use with_display_name() \
                 for a human-readable name.",
                name
            ),
            DistributionError::DuplicateLayoutName(name) => {
                write!(f, "Layout name '{}' is declared more than once", name)
            },
            DistributionError::DuplicateKeybindPresetName(name) => {
                write!(
                    f,
                    "Keybinding preset name '{}' is declared more than once",
                    name
                )
            },
        }
    }
}

impl std::error::Error for DistributionError {}

/// Install a distribution for this process.
///
/// Must be called before anything reads the distribution, and may only be called once.
pub fn set_distribution(distribution: Distribution) -> Result<(), DistributionError> {
    validate(&distribution)?;
    DISTRIBUTION
        .set(distribution)
        .map_err(|_| DistributionError::AlreadySet)
}

/// Check a distribution's name and that its layout and preset names are unique.
fn validate(distribution: &Distribution) -> Result<(), DistributionError> {
    if !is_usable_name(distribution.name) {
        return Err(DistributionError::InvalidName(distribution.name.to_owned()));
    }
    for (i, layout) in distribution.layouts.iter().enumerate() {
        if distribution.layouts[..i]
            .iter()
            .any(|existing| existing.name == layout.name)
        {
            return Err(DistributionError::DuplicateLayoutName(
                layout.name.to_owned(),
            ));
        }
    }
    for (i, preset) in distribution.keybind_presets.iter().enumerate() {
        if distribution.keybind_presets[..i]
            .iter()
            .any(|existing| existing.name == preset.name)
        {
            return Err(DistributionError::DuplicateKeybindPresetName(
                preset.name.to_owned(),
            ));
        }
    }
    Ok(())
}

fn is_usable_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// The distribution this process is running, defaulting to stock Zellij
pub fn distribution() -> &'static Distribution {
    DISTRIBUTION.get_or_init(Distribution::zellij)
}

/// The configuration bundled by this distribution, layered between Zellij's defaults and the
/// user's own configuration
pub fn bundled_config() -> Option<&'static str> {
    distribution().config
}

/// A layout bundled by this distribution, addressable by name
pub fn builtin_layout(name: &str) -> Option<&'static DistributionLayout> {
    distribution().layout(name)
}

pub fn builtin_keybind_preset(name: &str) -> Option<&'static DistributionKeybindPreset> {
    distribution().keybind_preset(name)
}

pub fn builtin_keybind_presets() -> &'static [DistributionKeybindPreset] {
    &distribution().keybind_presets
}

/// The lowercase identifier every path and the command name are derived from
pub fn name() -> &'static str {
    distribution().name
}

/// The human-readable name
pub fn display_name() -> &'static str {
    distribution().display_name
}

pub fn app_id() -> &'static str {
    distribution().app_id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_distribution_may_not_declare_the_same_layout_twice() {
        let distribution = Distribution::new("test", "0.0.0")
            .with_layout(DistributionLayout::new("mine", "layout {}"))
            .with_layout(DistributionLayout::new("mine", "layout {}"));
        assert_eq!(
            validate(&distribution),
            Err(DistributionError::DuplicateLayoutName("mine".to_owned()))
        );
    }

    #[test]
    fn a_distribution_may_not_declare_the_same_keybind_preset_twice() {
        let mut distribution = Distribution::new("test", "0.0.0");
        distribution
            .keybind_presets
            .push(DistributionKeybindPreset::new("mine", "keybinds {}"));
        distribution
            .keybind_presets
            .push(DistributionKeybindPreset::new("mine", "keybinds {}"));
        assert_eq!(
            validate(&distribution),
            Err(DistributionError::DuplicateKeybindPresetName(
                "mine".to_owned()
            ))
        );
    }

    #[test]
    fn a_valid_distribution_passes_validation() {
        let distribution = Distribution::new("test", "0.0.0")
            .with_config("keybinds {}")
            .with_layout(DistributionLayout::new("one", "layout {}"))
            .with_layout(DistributionLayout::new("two", "layout {}"));
        assert_eq!(validate(&distribution), Ok(()));
    }

    #[test]
    fn distribution_name_must_be_usable_as_a_directory_name() {
        for name in ["", "Yazelix", "my distribution", "dist/ro", "diström"] {
            assert_eq!(
                validate(&Distribution::new(name, "0.0.0")),
                Err(DistributionError::InvalidName(name.to_owned())),
                "'{}' should have been rejected",
                name
            );
        }
        assert!(is_usable_name("yazelix"));
        assert!(is_usable_name("my-dist_2"));
    }

    #[test]
    fn stock_distribution_is_named_uzellij() {
        let zellij = Distribution::zellij();
        assert!(zellij.is_stock_zellij());
        assert_eq!(zellij.name, "uzellij");
        assert_eq!(zellij.display_name, "uzellij");
        assert_eq!(zellij.app_id, "dev.zellij.Zellij");
        assert_eq!(zellij.project_dirs(), ("", "", "uzellij"));
    }

    #[test]
    fn a_distribution_derives_its_platform_dirs_from_its_name() {
        let distribution = Distribution::new("yazelix", "0.9.0").with_display_name("Yazelix");
        assert_eq!(distribution.project_dirs(), ("", "", "yazelix"));
        assert_eq!(distribution.app_id, "yazelix");
        assert_eq!(distribution.display_name, "Yazelix");
        assert!(!distribution.is_stock_zellij());
    }
}
