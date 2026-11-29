use std::path::{Path, PathBuf};
use std::sync::Once;

#[cfg(unix)]
#[cfg(unix)]
use zellij_utils::consts::{
    system_default_config_dir, ZELLIJ_CACHE_DIR, ZELLIJ_TMP_DIR, ZELLIJ_TMP_LOG_FILE,
};
use zellij_utils::distribution::{self, Distribution, DistributionError, DistributionLayout};
#[cfg(unix)]
#[cfg(unix)]
use zellij_utils::home::{home_config_dir, system_data_dir};
use zellij_utils::input::config::Config;
use zellij_utils::input::layout::Layout;

const NAME: &str = "testdist";

const BUNDLED_CONFIG: &str = r#"
default_layout "bundled"
scroll_buffer_size 4321
"#;

const BUNDLED_LAYOUT: &str = r#"
layout {
    pane
    pane size=1 borderless=true
}
"#;

const CLI_STACK_SIZE: usize = 16 * 1024 * 1024;

fn on_large_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(CLI_STACK_SIZE)
        .spawn(f)
        .expect("failed to spawn the cli test thread")
        .join()
        .expect("the cli test thread panicked")
}

static INSTALL: Once = Once::new();

fn install() {
    INSTALL.call_once(|| {
        distribution::set_distribution(
            Distribution::new(NAME, "9.9.9")
                .with_display_name("Test Distribution")
                .with_config(BUNDLED_CONFIG)
                .with_layout(DistributionLayout::new("bundled", BUNDLED_LAYOUT)),
        )
        .expect("the test distribution should install");
    });
}

#[test]
fn the_installed_distribution_is_reported() {
    install();
    let distribution = distribution::distribution();
    assert!(!distribution.is_stock_zellij());
    assert_eq!(distribution.name, NAME);
    assert_eq!(distribution.display_name, "Test Distribution");
    assert_eq!(distribution.version, "9.9.9");
}

#[test]
fn a_distribution_may_only_be_installed_once() {
    install();
    assert_eq!(
        distribution::set_distribution(Distribution::new("other", "0.0.0")),
        Err(DistributionError::AlreadySet)
    );
}

#[test]
fn the_bundled_config_is_layered_over_zellij_defaults() {
    install();
    let config = Config::from_default_assets().expect("the layered config should parse");

    assert_eq!(
        config.options.default_layout,
        Some(PathBuf::from("bundled")),
        "a bundled option should override Zellij's default"
    );
    assert_eq!(config.options.scroll_buffer_size, Some(4321));
    assert!(
        !config.keybinds.0.is_empty(),
        "Zellij's default keybinds should survive the layering"
    );
}

#[test]
fn a_bundled_layout_is_addressable_by_name() {
    install();
    let (description, layout) = Layout::stringified_from_default_assets(Path::new("bundled"))
        .expect("the bundled layout should be found");
    assert_eq!(description, "bundled layout");
    assert_eq!(layout, BUNDLED_LAYOUT);
}

#[test]
fn zellijs_own_layouts_are_still_addressable() {
    install();
    let (_, layout) = Layout::stringified_from_default_assets(Path::new("default"))
        .expect("the default layout should still be found");
    assert_eq!(layout, Layout::stringified_default_from_assets().unwrap());
}

#[cfg(unix)]
#[test]
fn every_path_is_named_after_the_distribution() {
    install();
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
            path.contains(NAME),
            "the {} should be named after the distribution, got '{}'",
            what,
            path
        );
        assert!(
            !path.contains("zellij"),
            "the {} should not refer to zellij, got '{}'",
            what,
            path
        );
    }
}

#[cfg(unix)]
#[test]
fn the_paths_the_distribution_spells_itself_are_its_own() {
    install();
    assert!(home_config_dir()
        .expect("a home dir")
        .ends_with(format!(".config/{}", NAME)));
    assert_eq!(
        system_default_config_dir(),
        PathBuf::from("/etc").join(NAME)
    );
    assert!(system_data_dir().ends_with(format!("share/{}", NAME)));
    assert!(ZELLIJ_TMP_LOG_FILE.ends_with(format!("{}.log", NAME)));
    assert!(ZELLIJ_CACHE_DIR.ends_with(NAME));
}

#[test]
fn the_command_is_named_after_the_distribution() {
    install();
    let (name, version) = on_large_stack(|| {
        let command = zellij_utils::cli::CliArgs::command_for_distribution();
        (
            command.get_name().to_owned(),
            command.get_version().map(|v| v.to_string()),
        )
    });
    assert_eq!(name, NAME);
    assert_eq!(
        version.expect("a version should be set"),
        format!("9.9.9 (zellij {})", zellij_utils::consts::VERSION)
    );
}
