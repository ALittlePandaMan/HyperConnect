//! Authenticated LAN-only subset of mi-hyperconnect-lite. MIT (see LICENSE).
pub mod discovery;
pub mod session;
pub mod features {
    pub mod clipboard;
    pub(crate) mod files;
    pub mod mishare;
}
mod common;
pub mod identity;
mod proximity;
pub mod transport;
pub use mi_proto as protocol;
pub use proximity::WifiCapabilities;
pub use session::{ConnectOptions, LinkKind, Session};
pub type Result<T> = anyhow::Result<T>;
pub const DEFAULT_DEVICE_NAME: &str = "HyperConnect-RS";
