//! Local inference through a persistent worker process (LOC-002, LOC-003).
//!
//! - [`protocol`]: versioned JSON-lines messages exchanged over stdin/stdout
//! - [`worker`]: one child process: start without a shell, handshake, timeouts, shutdown, crash
//! - [`resources`]: memory budget, budget profiles, admission of oversized jobs
//! - [`backend`]: [`backend::LocalBackend`], the `ImageBackend` for `Locality::Local`
//! - [`cli`]: the `--backend local` options and the backend built from them

pub mod backend;
pub mod cli;
pub mod protocol;
pub mod resources;
pub mod worker;
