use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;

#[cfg(unix)]
#[cfg(unix)]
use zellij_utils::consts::{
    system_default_config_dir, ZELLIJ_CACHE_DIR, ZELLIJ_TMP_DIR, ZELLIJ_TMP_LOG_FILE,
};
use zellij_utils::distribution;
#[cfg(unix)]
#[cfg(unix)]
use zellij_utils::home::{home_config_dir, system_data_dir};
use zellij_utils::input::config::Config;
use zellij_utils::input::layout::Layout;

#[test]
fn the_default_distribution_is_stock_uzellij() {
    let distribution = distribution::distribution();
    assert!(distribution.is_stock_zellij());
    assert_eq!(distribution.name, "uzellij");
    assert_eq!(distribution.display_name, "uzellij");
    assert_eq!(distribution.version, zellij_utils::consts::VERSION);
}

#[test]
fn stock_uzellij_bundles_nothing_of_its_own() {
    assert!(distribution::bundled_config().is_none());
    assert!(distribution::builtin_layout("anything").is_none());
    assert!(distribution::builtin_keybind_presets().is_empty());
}

#[test]
fn the_default_config_parses() {
    let config = Config::from_default_assets().expect("the default config should parse");
    assert_eq!(config.options.default_layout, None);
    assert!(!config.keybinds.0.is_empty());
}

#[test]
fn only_the_default_layouts_are_addressable() {
    for name in ["default", "compact"] {
        assert!(
            Layout::stringified_from_default_assets(Path::new(name)).is_ok(),
            "'{}' should be a builtin layout",
            name
        );
    }
    assert!(Layout::stringified_from_default_assets(Path::new("strider")).is_err());
    assert!(Layout::stringified_from_default_assets(Path::new("bundled")).is_err());
}

#[cfg(unix)]
#[test]
fn every_path_is_named_after_uzellij() {
    let paths: Vec<(&str, PathBuf)> = vec![
        ("home config dir", home_config_dir().expect("a home dir")),
        ("system config dir", system_default_config_dir()),
        ("system data dir", system_data_dir()),
        ("cache dir", ZELLIJ_CACHE_DIR.clone()),
        ("tmp dir", ZELLIJ_TMP_DIR.clone()),
        ("log file", ZELLIJ_TMP_LOG_FILE.clone()),
    ];
    for (what, path) in paths {
        let path = path.display().to_string().to_lowercase();
        assert!(
            path.contains("uzellij"),
            "the {} should be named after uzellij, got '{}'",
            what,
            path
        );
    }
}

#[cfg(unix)]
#[test]
fn the_paths_uzellij_spells_itself() {
    assert!(home_config_dir()
        .expect("a home dir")
        .ends_with(".config/uzellij"));
    assert_eq!(system_default_config_dir(), PathBuf::from("/etc/uzellij"));
    assert!(system_data_dir().ends_with("share/uzellij"));
    assert!(ZELLIJ_TMP_LOG_FILE.ends_with("uzellij.log"));
    assert!(ZELLIJ_TMP_DIR
        .file_name()
        .expect("the tmp dir should have a file name")
        .to_string_lossy()
        .starts_with("uzellij-"));
}

#[cfg(target_os = "linux")]
#[test]
fn the_platform_directories_are_lowercase_on_linux() {
    assert!(ZELLIJ_CACHE_DIR.ends_with("uzellij"));
}

#[test]
fn the_command_is_named_uzellij_and_carries_the_version() {
    let (name, version) = std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            let command = zellij_utils::cli::CliArgs::command_for_distribution();
            (
                command.get_name().to_owned(),
                command.get_version().map(|v| v.to_string()),
            )
        })
        .expect("failed to spawn the cli test thread")
        .join()
        .expect("the cli test thread panicked");
    assert_eq!(name, "uzellij");
    assert_eq!(
        version.expect("a version should be set"),
        zellij_utils::consts::VERSION
    );
}
