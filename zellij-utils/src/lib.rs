pub mod cli;
pub mod client_server_contract;
pub mod consts;
pub mod data;
pub mod distribution;
pub mod envs;
pub mod errors;
pub mod graphemes;
pub mod home;
#[cfg(not(windows))]
mod home_unix;
#[cfg(windows)]
mod home_windows;
pub mod input;
pub mod kdl;
pub mod pane_size;
pub mod position;
pub mod session_history;
pub mod session_serialization;
pub mod setup;
pub mod shared;
pub mod shell_integration;

// The following modules can't be used when targeting wasm
#[cfg(not(target_family = "wasm"))]
#[cfg(not(target_family = "wasm"))]
pub mod channels; // Requires tokio
#[cfg(not(target_family = "wasm"))]
pub mod common_path;
#[cfg(not(target_family = "wasm"))]
#[cfg(not(target_family = "wasm"))]
pub mod ipc; // Requires interprocess
#[cfg(not(target_family = "wasm"))]
pub mod logging; // Requires log4rs
#[cfg(windows)]
pub mod pipe_access;
#[cfg(windows)]
pub mod pipe_pairs;
#[cfg(not(target_family = "wasm"))]
pub mod session_index;
#[cfg(not(target_family = "wasm"))]
pub mod sessions;

// TODO(hartan): Remove this re-export for the next minor release.
pub use ::prost;

// Vendored libraries
pub mod vendored;
