//! The local control API: how the CLI, the macOS app and agents' tools talk
//! to the daemon. Bound to 127.0.0.1 and protected by a per-run token.

pub mod client;
pub mod server;
pub mod types;
