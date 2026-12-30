//! Per-session clipboard echo suppression. The default never reads the OS clipboard.
use sha2::{Digest, Sha256};
use std::path::PathBuf;

#[derive(Clone, Default)]
pub struct Payload {
    pub text: Option<String>,
    pub files: Vec<PathBuf>,
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{
    baseline, preview_image, read_if_changed, sequence, write_if_unchanged,
    write_if_unchanged_while,
};

#[cfg(not(windows))]
pub fn baseline() -> Option<u32> {
    None
}
#[cfg(not(windows))]
pub fn sequence() -> u32 {
    0
}
#[cfg(not(windows))]
pub fn read_if_changed(_: u32, _: &std::path::Path) -> Option<Payload> {
    None
}
#[cfg(not(windows))]
pub fn write_if_unchanged(_: u32, _: &Payload) -> Option<u32> {
    None
}
#[cfg(not(windows))]
pub fn write_if_unchanged_while(_: u32, _: &Payload, _: impl Fn() -> bool) -> Option<u32> {
    None
}

#[derive(Default)]
pub struct TextSync {
    active: Option<u64>,
    last: Option<[u8; 32]>,
}
impl TextSync {
    pub fn configure(&mut self, opt_in: bool, authorized_session: Option<u64>) {
        self.active = authorized_session.filter(|_| opt_in);
        self.last = None
    }
    pub fn disconnect(&mut self) {
        *self = Self::default()
    }
    /// Called before writing either direction. Only the digest is retained.
    pub fn should_forward(&mut self, session: u64, text: &str) -> bool {
        if self.active != Some(session)
            || text.is_empty()
            || text.len() > 1024 * 1024
            || text.contains('\0')
        {
            return false;
        }
        let digest = Sha256::digest(text.replace("\r\n", "\n").as_bytes()).into();
        if self.last == Some(digest) {
            return false;
        }
        self.last = Some(digest);
        true
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn needs_consent_and_no_echo() {
        let mut sync = TextSync::default();
        assert!(!sync.should_forward(0, "隐私"));
        sync.configure(true, Some(2));
        assert!(sync.should_forward(2, "你\n好"));
        assert!(!sync.should_forward(2, "你\r\n好"));
        assert!(!sync.should_forward(1, "late"));
        sync.disconnect();
        assert!(!sync.should_forward(2, "late"));
    }
}
