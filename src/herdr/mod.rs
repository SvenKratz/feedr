//! Herdr transport, per-socket supervision and session identity.
mod reconcile;
mod supervisor;
mod transport;

pub use reconcile::sessions_from_snapshot;
pub(crate) use reconcile::{Focus, provisional_id};
pub use supervisor::discover;
pub(crate) use supervisor::{RefreshQueue, is_socket, refresh, start};
pub(crate) use transport::pane_text;

#[cfg(test)]
pub(crate) use supervisor::watch;
