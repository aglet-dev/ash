//! Core library of `ash`. The CLI is a thin layer over these modules.

pub mod background;
pub mod capture;
pub mod cleanup;
pub mod client;
pub mod cmdline;
pub mod config;
pub mod env_file;
pub mod errors;
pub mod eval;
pub mod fold;
pub mod http;
pub mod jobs;
pub mod model;
pub mod output;
pub mod process;
pub mod program;
pub mod protocol;
pub mod record;
pub mod rerun;
pub mod session;
pub mod supervisor;
pub mod targets;
pub mod text;
