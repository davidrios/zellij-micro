//! The `[cli_client]` is used to attach to a running server session
//! and dispatch actions, that are specified through the command line.

use std::process;

use std::{fs, path::PathBuf};

use crate::os_input_output::ClientOsApi;

use zellij_utils::{
    input::actions::Action,
    ipc::{ClientToServerMsg, ExitReason, IpcReceiveError, ServerToClientMsg},
};

pub fn start_cli_client(
    mut os_input: Box<dyn ClientOsApi>,
    session_name: &str,
    actions: Vec<Action>,
) -> i32 {
    let zellij_ipc_pipe: PathBuf = {
        let sock_dir = zellij_utils::consts::ZELLIJ_SOCK_DIR.clone();
        fs::create_dir_all(&sock_dir).unwrap();
        zellij_utils::shared::set_permissions(&sock_dir, 0o700).unwrap();
        zellij_utils::sessions::resolve_session_socket_path(session_name)
            .unwrap_or_else(|| sock_dir.join(session_name))
    };
    crate::check_ipc_pipe_length(&zellij_ipc_pipe);
    if let Err(e) = os_input.connect_to_running_server(&*zellij_ipc_pipe) {
        eprintln!("{}", crate::connect_error_message(e));
        process::exit(1);
    }
    let pane_id = os_input
        .env_variable("UZELLIJ_PANE_ID")
        .and_then(|e| e.trim().parse().ok());

    for action in actions {
        match action {
            action => {
                if let Some(exit_status) =
                    individual_messages_client(&mut os_input, action, pane_id)
                {
                    return exit_status;
                }
            },
        }
    }
    os_input.send_to_server(ClientToServerMsg::ClientExited);
    0
}

fn individual_messages_client(
    os_input: &mut Box<dyn ClientOsApi>,
    action: Action,
    pane_id: Option<u32>,
) -> Option<i32> {
    let is_blocking = matches!(
        &action,
        Action::NewBlockingPane {
            unblock_condition: Some(_),
            ..
        }
    );
    let msg = ClientToServerMsg::Action {
        action,
        terminal_id: pane_id,
        client_id: None,
        is_cli_client: true,
    };
    os_input.send_to_server(msg);
    loop {
        match os_input
            .try_recv_from_server()
            .map_err(|e| matches!(e, IpcReceiveError::Disconnected))
        {
            Ok((ServerToClientMsg::UnblockInputThread, _)) if !is_blocking => {
                return None;
            },
            Ok((ServerToClientMsg::Log { lines: log_lines }, _)) => {
                log_lines.iter().for_each(|line| println!("{line}"));
                return None;
            },
            Ok((ServerToClientMsg::LogError { lines: log_lines }, _)) => {
                log_lines.iter().for_each(|line| eprintln!("{line}"));
                return Some(2);
            },
            Ok((ServerToClientMsg::Exit { exit_reason }, _)) => match exit_reason {
                ExitReason::Error(e) => {
                    eprintln!("{}", e);
                    return Some(2);
                },
                ExitReason::CustomExitStatus(exit_status) => {
                    return Some(exit_status);
                },
                _ => {
                    return None;
                },
            },
            Err(true) => {
                eprintln!("The session closed the connection before the action finished.");
                return Some(2);
            },
            _ => {},
        }
    }
}
