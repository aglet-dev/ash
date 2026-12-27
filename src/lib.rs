//! The engine of `ash`, which runs commands and keeps what they print short.
//!
//! Another program uses it through [`embed`], and nothing else here is meant for
//! that: the other modules belong to the program `ash` and change with it.
//!
//! The feature `eval` is for the scripts of `ash eval`, and only the program needs
//! it. With `default-features = false`, no script engine is built.

#[doc(hidden)]
pub mod background;
#[doc(hidden)]
pub mod capture;
#[doc(hidden)]
pub mod chosen;
#[doc(hidden)]
pub mod cleanup;
#[doc(hidden)]
pub mod client;
#[doc(hidden)]
pub mod cmdline;
#[doc(hidden)]
pub mod condense;
#[doc(hidden)]
pub mod config;
pub mod embed;
mod encoded;
#[doc(hidden)]
pub mod env_file;
#[doc(hidden)]
pub mod errors;
#[doc(hidden)]
#[cfg(feature = "eval")]
pub mod eval;
#[doc(hidden)]
pub mod excerpt;
#[doc(hidden)]
pub mod failures;
mod focus;
#[doc(hidden)]
pub mod fold;
#[doc(hidden)]
pub mod http;
#[doc(hidden)]
pub mod jobs;
#[doc(hidden)]
pub mod model;
#[doc(hidden)]
pub mod output;
mod passing;
#[doc(hidden)]
pub mod process;
#[doc(hidden)]
pub mod program;
#[doc(hidden)]
pub mod protocol;
mod purpose;
#[doc(hidden)]
pub mod record;
#[doc(hidden)]
pub mod rerun;
#[doc(hidden)]
pub mod results;
#[doc(hidden)]
pub mod secrets;
#[doc(hidden)]
pub mod session;
#[doc(hidden)]
pub mod stats;
mod summary;
#[doc(hidden)]
pub mod supervisor;
#[doc(hidden)]
pub mod targets;
#[doc(hidden)]
pub mod text;
#[doc(hidden)]
pub mod voice;
