//! Shared core domain types, layered capability state machine, safe Windows
//! file path validation, and redaction helpers for HyperConnect-RS.
//!
//! No network I/O, no UI, no official Xiaomi runtime dependencies, no AI/telemetry.

pub mod capability;
pub mod error;
pub mod paths;
pub mod redact;

pub use capability::{EvidenceSource, MobileKind, PeerCapabilityState, PeerRecord};
pub use error::{CoreError, CoreResult};
pub use paths::{PathSafetyError, sanitize_file_name, unique_destination_path};
pub use redact::Redacted;
