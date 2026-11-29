use clap::{CommandFactory, Parser};
use zellij_utils::cli::{AttachArgs, CliArgs, Command, Sessions};

const CLI_PARSE_TEST_STACK_SIZE: usize = 16 * 1024 * 1024;

fn on_large_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(CLI_PARSE_TEST_STACK_SIZE)
        .spawn(f)
        .expect("failed to spawn cli parse test thread")
        .join()
        .expect("cli parse test thread panicked")
}

fn try_parse(args: &[&str]) -> Result<CliArgs, clap::Error> {
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    on_large_stack(move || CliArgs::try_parse_from(args))
}

#[test]
fn verify_cli() {
    on_large_stack(|| CliArgs::command().debug_assert());
}

fn attach_args(argv: &[&str]) -> (AttachArgs, bool) {
    let mut args = vec!["zellij", "attach"];
    args.extend_from_slice(argv);
    match try_parse(&args).map(|parsed| parsed.command) {
        Ok(Some(Command::Sessions(Sessions::Attach {
            args,
            create_background,
        }))) => (args, create_background),
        other => panic!("expected an attach command, got {:?}", other),
    }
}

#[test]
fn attach_parses_its_session_and_flags() {
    let (args, create_background) = attach_args(&["my-session"]);
    assert_eq!(args.session_name.as_deref(), Some("my-session"));
    assert!(!args.create);
    assert!(!create_background);

    let (args, _) = attach_args(&["my-session", "-c", "--force-run-commands"]);
    assert!(args.create);
    assert!(args.force_run_commands);

    let (args, create_background) = attach_args(&["-b", "my-session"]);
    assert!(create_background);
    assert_eq!(args.session_name.as_deref(), Some("my-session"));

    let (args, _) = attach_args(&["--index", "2"]);
    assert_eq!(args.index, Some(2));
    assert_eq!(args.session_name, None);
}

#[test]
fn attach_takes_an_initial_command_after_a_separator() {
    let (args, _) = attach_args(&["my-session", "--close-on-exit", "--", "htop", "-d", "10"]);
    assert_eq!(args.session_name.as_deref(), Some("my-session"));
    assert!(args.close_on_exit);
    assert_eq!(args.initial_command, vec!["htop", "-d", "10"]);

    let (args, _) = attach_args(&["my-session", "--start-suspended", "--", "htop"]);
    assert!(args.start_suspended);
    assert_eq!(args.initial_command, vec!["htop"]);
}

#[test]
fn attach_accepts_session_options() {
    let (args, _) = attach_args(&["my-session", "options", "--simplified-ui", "true"]);
    assert!(args.options.is_some());
}

fn parse_action(args: &[&str]) -> zellij_utils::cli::CliAction {
    let mut line = vec!["zellij", "action"];
    line.extend_from_slice(args);
    match try_parse(&line) {
        Ok(CliArgs {
            command: Some(Command::Action(action)),
            ..
        }) => *action,
        other => panic!("{:?} did not parse as an action: {:?}", args, other),
    }
}

#[test]
fn the_session_switching_actions_parse_from_the_command_line() {
    use zellij_utils::cli::CliAction;
    assert!(matches!(
        parse_action(&["toggle-session"]),
        CliAction::ToggleSession
    ));
    assert!(matches!(
        parse_action(&["go-to-previous-session"]),
        CliAction::GoToPreviousSession
    ));
    assert!(matches!(
        parse_action(&["go-to-next-session"]),
        CliAction::GoToNextSession
    ));
}

#[test]
fn new_panes_and_runs_take_their_command_after_a_separator() {
    use zellij_utils::cli::CliAction;
    match parse_action(&["new-pane", "--", "make", "test"]) {
        CliAction::NewPane { command, .. } => {
            assert_eq!(command, vec!["make".to_owned(), "test".to_owned()])
        },
        other => panic!("zellij action new-pane did not parse: {:?}", other),
    }
    match try_parse(&["zellij", "run", "--", "make"]) {
        Ok(CliArgs {
            command: Some(Command::Sessions(Sessions::Run { command, .. })),
            ..
        }) => {
            assert_eq!(command, vec!["make".to_owned()]);
        },
        other => panic!("zellij run did not parse: {:?}", other),
    }
    assert!(try_parse(&["zellij", "run"]).is_err());
}

#[test]
fn removed_subcommands_no_longer_parse() {
    for removed in [
        &["zellij", "web"][..],
        &["zellij", "terminal"][..],
        &["zellij", "action", "toggle-floating-panes"][..],
        &["zellij", "action", "mark-all-seen"][..],
    ] {
        assert!(
            try_parse(removed).is_err(),
            "{:?} should not parse anymore",
            removed
        );
    }
}
