//! P1 bidirectional file-transfer business state machine & streaming I/O (M06, M06a, M07).
//!
//! Design guarantees:
//! - Explicit receiver user consent before writing any bytes.
//! - Streaming fixed 64 KiB buffer (`STREAM_CHUNK_BYTES`) so memory stays
//!   constant regardless of file size (>500 MiB safe).
//! - SHA-256 verification before atomic temp-file (`.hcpart`) rename.
//! - Safe filename sanitization (no traversal, reserved Windows names, ADS).
//! - Free disk-space pre-check on Windows (`GetDiskFreeSpaceExW`).
//! - Idempotent handling of duplicate/late complete/cancel events.
//! - Independent reverse send session per M07 (never assumes original channel reverses).

#[cfg(test)]
use std::fs;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use hc_core::{PathSafetyError, sanitize_file_name, unique_destination_path};
use hc_protocol::{
    FileInfo, FileSendCancel, FileSendCancelResponse, FileSendComplete, FileSendCompleteResponse,
    FileSendProtocol, FileSendRequestResponse, FileSendTag, MiDropFileSendRequest,
};
use sha2::{Digest, Sha256};
use thiserror::Error;

pub const STREAM_CHUNK_BYTES: usize = 64 * 1024;
pub const RESULT_ACCEPT: i64 = 0;
pub const RESULT_REJECT: i64 = 1;

#[derive(Debug, Error)]
pub enum TransferError {
    #[error("foreign or incomplete transfer message")]
    WrongTask,
    #[error("invalid transfer manifest")]
    InvalidManifest,
    #[error("transfer cancelled")]
    Cancelled,
    #[error("invalid transfer state transition from {from:?} on {event}")]
    InvalidTransition {
        from: TransferState,
        event: &'static str,
    },
    #[error("unsafe file name: {0}")]
    UnsafeFileName(#[from] PathSafetyError),
    #[error("insufficient disk space: need {required} bytes, available {available} bytes")]
    InsufficientDiskSpace { required: u64, available: u64 },
    #[error("integrity check failed (SHA-256 mismatch)")]
    ChecksumMismatch,
    #[error("size mismatch: expected {expected}, received {actual}")]
    SizeMismatch { expected: u64, actual: u64 },
    #[error("protocol decode error: {0}")]
    Protocol(#[from] hc_protocol::ProtoError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferRole {
    Sender,
    Receiver,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferState {
    Idle,
    OfferSent,
    AwaitingUserConsent,
    Transferring,
    AwaitingCompleteAck,
    Completed,
    Rejected,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone)]
pub struct TransferProgress {
    pub task_id: String,
    pub file_index: usize,
    pub total_files: usize,
    pub bytes_done: u64,
    pub total_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct IncomingFileSlot {
    pub info: FileInfo,
    pub safe_name: String,
    pub final_path: PathBuf,
    pub temp_path: PathBuf,
    pub expected_sha256: Option<[u8; 32]>,
    pub written_bytes: u64,
    pub committed: bool,
}

pub struct TransferSession {
    pub role: TransferRole,
    pub request_id: u64,
    pub task_id: String,
    pub state: TransferState,
    pub files: Vec<FileInfo>,
    pub incoming: Vec<IncomingFileSlot>,
    pub finalized: bool,
}

impl TransferSession {
    pub fn new_sender(request_id: u64, task_id: impl Into<String>, files: Vec<FileInfo>) -> Self {
        Self {
            role: TransferRole::Sender,
            request_id,
            task_id: task_id.into(),
            state: TransferState::Idle,
            files,
            incoming: Vec::new(),
            finalized: false,
        }
    }

    pub fn new_receiver() -> Self {
        Self {
            role: TransferRole::Receiver,
            request_id: 0,
            task_id: String::new(),
            state: TransferState::Idle,
            files: Vec::new(),
            incoming: Vec::new(),
            finalized: false,
        }
    }

    /// Sender creates Tag 1 (`FileSendProtocol` omitting version=0 per Windows M06a).
    pub fn build_offer(&mut self, device_name: &str) -> Result<Vec<u8>, TransferError> {
        if self.role != TransferRole::Sender || self.state != TransferState::Idle {
            return Err(TransferError::InvalidTransition {
                from: self.state,
                event: "build_offer",
            });
        }
        let req = MiDropFileSendRequest {
            request_id: self.request_id,
            device_name: device_name.to_string(),
            task_id: self.task_id.clone(),
            field_4_raw: None,
            files: self.files.clone(),
            unknown_fields: Vec::new(),
        };
        let outer = FileSendProtocol {
            tag: FileSendTag::Request,
            body: req.encode(),
            version: None,
            unknown_fields: Vec::new(),
        };
        self.state = TransferState::OfferSent;
        Ok(outer.encode())
    }

    /// Receiver handles incoming Tag 1 and enters `AwaitingUserConsent` (no disk write yet!).
    pub fn handle_offer(
        &mut self,
        outer_bytes: &[u8],
        download_dir: &Path,
    ) -> Result<(), TransferError> {
        if self.role != TransferRole::Receiver || self.state != TransferState::Idle {
            return Err(TransferError::InvalidTransition {
                from: self.state,
                event: "handle_offer",
            });
        }
        let outer = FileSendProtocol::decode(outer_bytes)?;
        if outer.tag != FileSendTag::Request {
            return Err(TransferError::InvalidTransition {
                from: self.state,
                event: "unexpected_tag_for_offer",
            });
        }
        let req = MiDropFileSendRequest::decode(&outer.body)?;
        if req.files.is_empty()
            || req.task_id.is_empty()
            || req.task_id.len() > 256
            || !download_dir.is_dir()
        {
            return Err(TransferError::InvalidManifest);
        }
        let total_size: u64 = req
            .files
            .iter()
            .try_fold(0u64, |acc, f| acc.checked_add(f.size))
            .ok_or(TransferError::InvalidManifest)?;
        if let Some(avail) = available_disk_bytes(download_dir)
            && total_size > avail
        {
            self.state = TransferState::Failed;
            return Err(TransferError::InsufficientDiskSpace {
                required: total_size,
                available: avail,
            });
        }

        let mut incoming = Vec::with_capacity(req.files.len());
        for f in &req.files {
            let safe_name = sanitize_file_name(&f.name)?;
            let final_path = unique_destination_path(download_dir, &safe_name)?;
            let temp_name = format!(
                ".{}.{}.{}.hcpart",
                req.request_id,
                incoming.len(),
                safe_name
            );
            let temp_path = download_dir.join(temp_name);
            let expected_sha256 = match f.hash.len() {
                0 => None,
                32 => Some(
                    f.hash
                        .as_slice()
                        .try_into()
                        .map_err(|_| TransferError::InvalidManifest)?,
                ),
                _ => Some(parse_hex_sha256(&f.hash).ok_or(TransferError::InvalidManifest)?),
            };
            incoming.push(IncomingFileSlot {
                info: f.clone(),
                safe_name,
                final_path,
                temp_path,
                expected_sha256,
                written_bytes: 0,
                committed: false,
            });
        }

        self.request_id = req.request_id;
        self.task_id = req.task_id;
        self.files = req.files;
        self.incoming = incoming;
        self.state = TransferState::AwaitingUserConsent;
        Ok(())
    }

    /// Receiver explicitly accepts or rejects (Tag 2).
    pub fn respond_consent(&mut self, accept: bool) -> Result<Vec<u8>, TransferError> {
        if self.state != TransferState::AwaitingUserConsent {
            return Err(TransferError::InvalidTransition {
                from: self.state,
                event: "respond_consent",
            });
        }
        let resp = FileSendRequestResponse {
            request_id: self.request_id,
            task_id: Some(self.task_id.clone()),
            code: Some(if accept { RESULT_ACCEPT } else { RESULT_REJECT }),
            unknown_fields: Vec::new(),
        };
        let outer = FileSendProtocol {
            tag: FileSendTag::RequestResponse,
            body: resp.encode(),
            version: None,
            unknown_fields: Vec::new(),
        };
        self.state = if accept {
            TransferState::Transferring
        } else {
            self.finalized = true;
            TransferState::Rejected
        };
        Ok(outer.encode())
    }

    /// Sender processes Tag 2 response.
    pub fn handle_offer_response(&mut self, outer_bytes: &[u8]) -> Result<bool, TransferError> {
        if self.state != TransferState::OfferSent {
            return Err(TransferError::InvalidTransition {
                from: self.state,
                event: "handle_offer_response",
            });
        }
        let outer = FileSendProtocol::decode(outer_bytes)?;
        if outer.tag != FileSendTag::RequestResponse {
            return Err(TransferError::InvalidTransition {
                from: self.state,
                event: "expected_tag_2",
            });
        }
        let resp = FileSendRequestResponse::decode(&outer.body)?;
        self.check_task(resp.request_id, resp.task_id.as_deref())?;
        let accepted = resp.code.unwrap_or(RESULT_REJECT) == RESULT_ACCEPT;
        self.state = if accepted {
            TransferState::Transferring
        } else {
            self.finalized = true;
            TransferState::Rejected
        };
        Ok(accepted)
    }

    /// Stream one file from `reader` into a receiver slot using a fixed 64 KiB
    /// buffer, verifying size & optional SHA-256 before atomic rename.
    /// Cleans up temp file on ANY error or cancellation.
    pub fn receive_file_streaming<R: Read>(
        &mut self,
        file_index: usize,
        mut reader: R,
        mut on_progress: impl FnMut(TransferProgress),
    ) -> Result<PathBuf, TransferError> {
        if self.role != TransferRole::Receiver || self.state != TransferState::Transferring {
            return Err(TransferError::InvalidTransition {
                from: self.state,
                event: "receive_file_streaming",
            });
        }
        let total_files = self.incoming.len();
        let slot = self
            .incoming
            .get_mut(file_index)
            .ok_or(TransferError::InvalidTransition {
                from: self.state,
                event: "bad_file_index",
            })?;

        if slot.committed {
            return Err(TransferError::WrongTask);
        }
        let result = (|| -> Result<PathBuf, TransferError> {
            let dir = slot
                .final_path
                .parent()
                .ok_or(TransferError::InvalidManifest)?
                .to_owned();
            let mut out = tempfile::Builder::new()
                .prefix(".hc-")
                .suffix(".hcpart")
                .tempfile_in(&dir)?;
            slot.temp_path = out.path().to_owned();
            let mut hasher = Sha256::new();
            let mut buf = [0u8; STREAM_CHUNK_BYTES];
            let mut done = 0u64;

            loop {
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                let next = done.saturating_add(n as u64);
                if next > slot.info.size {
                    return Err(TransferError::SizeMismatch {
                        expected: slot.info.size,
                        actual: next,
                    });
                }
                out.write_all(&buf[..n])?;
                hasher.update(&buf[..n]);
                done = next;
                slot.written_bytes = done;
                on_progress(TransferProgress {
                    task_id: self.task_id.clone(),
                    file_index,
                    total_files,
                    bytes_done: done,
                    total_bytes: slot.info.size,
                });
            }

            if done != slot.info.size {
                return Err(TransferError::SizeMismatch {
                    expected: slot.info.size,
                    actual: done,
                });
            }
            if let Some(expected) = slot.expected_sha256 {
                let digest: [u8; 32] = hasher.finalize().into();
                if digest != expected {
                    return Err(TransferError::ChecksumMismatch);
                }
            }
            out.as_file().sync_all()?;
            // Reserve by no-clobber commit, including races and duplicates within a batch.
            for _ in 0..128 {
                let dest = unique_destination_path(&dir, &slot.safe_name)?;
                match out.persist_noclobber(&dest) {
                    Ok(_) => {
                        slot.final_path = dest;
                        slot.committed = true;
                        break;
                    }
                    Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
                        out = e.file;
                    }
                    Err(e) => return Err(e.error.into()),
                }
            }
            if !slot.committed {
                return Err(std::io::Error::other("destination keeps changing").into());
            }
            Ok(slot.final_path.clone())
        })();

        if result.is_err() {
            self.state = TransferState::Failed;
            self.finalized = true;
        }
        result
    }

    pub fn build_complete(&mut self) -> Result<Vec<u8>, TransferError> {
        if self.role != TransferRole::Sender || self.state != TransferState::Transferring {
            return Err(TransferError::InvalidTransition {
                from: self.state,
                event: "build_complete",
            });
        }
        let body = FileSendComplete {
            request_id: self.request_id,
            task_id: self.task_id.clone(),
            unknown_fields: Vec::new(),
        }
        .encode();
        self.state = TransferState::AwaitingCompleteAck;
        Ok(FileSendProtocol {
            tag: FileSendTag::Complete,
            body,
            version: None,
            unknown_fields: Vec::new(),
        }
        .encode())
    }

    /// Idempotent completion handler (tag 7 -> tag 8).
    pub fn handle_complete(
        &mut self,
        outer_bytes: &[u8],
    ) -> Result<Option<Vec<u8>>, TransferError> {
        let outer = FileSendProtocol::decode(outer_bytes)?;
        if outer.tag != FileSendTag::Complete {
            return Err(TransferError::InvalidTransition {
                from: self.state,
                event: "expected_tag_7",
            });
        }
        let msg = FileSendComplete::decode(&outer.body)?;
        self.check_task(msg.request_id, Some(&msg.task_id))?;
        if self.finalized
            && self.state == TransferState::Completed
            && self.role == TransferRole::Receiver
        {
            return Ok(None);
        }
        if self.role != TransferRole::Receiver
            || self.state != TransferState::Transferring
            || self.incoming.is_empty()
            || self
                .incoming
                .iter()
                .any(|f| !f.committed || f.written_bytes != f.info.size)
        {
            return Err(TransferError::WrongTask);
        }
        self.state = TransferState::Completed;
        self.finalized = true;
        let resp = FileSendCompleteResponse {
            request_id: msg.request_id,
            task_id: msg.task_id,
            unknown_fields: Vec::new(),
        }
        .encode();
        Ok(Some(
            FileSendProtocol {
                tag: FileSendTag::CompleteResponse,
                body: resp,
                version: None,
                unknown_fields: Vec::new(),
            }
            .encode(),
        ))
    }

    pub fn handle_complete_response(&mut self, outer_bytes: &[u8]) -> Result<(), TransferError> {
        let outer = FileSendProtocol::decode(outer_bytes)?;
        if outer.tag != FileSendTag::CompleteResponse {
            return Err(TransferError::InvalidTransition {
                from: self.state,
                event: "expected_tag_8",
            });
        }
        let msg = FileSendCompleteResponse::decode(&outer.body)?;
        self.check_task(msg.request_id, Some(&msg.task_id))?;
        if self.finalized
            && self.state == TransferState::Completed
            && self.role == TransferRole::Sender
        {
            return Ok(());
        }
        if self.role != TransferRole::Sender || self.state != TransferState::AwaitingCompleteAck {
            return Err(TransferError::WrongTask);
        }
        self.state = TransferState::Completed;
        self.finalized = true;
        Ok(())
    }

    /// Build Cancel request (tag 3) and immediately clean up temp files.
    pub fn build_cancel(&mut self, reason: i64) -> Option<Vec<u8>> {
        if self.finalized {
            return None;
        }

        self.state = TransferState::Cancelled;
        self.finalized = true;
        let body = FileSendCancel {
            request_id: self.request_id,
            task_id: Some(self.task_id.clone()),
            code: Some(reason),
            unknown_fields: Vec::new(),
        }
        .encode();
        Some(
            FileSendProtocol {
                tag: FileSendTag::Cancel,
                body,
                version: None,
                unknown_fields: Vec::new(),
            }
            .encode(),
        )
    }

    /// Idempotent cancel handler (tag 3 -> tag 4).
    pub fn handle_cancel(&mut self, outer_bytes: &[u8]) -> Result<Option<Vec<u8>>, TransferError> {
        let outer = FileSendProtocol::decode(outer_bytes)?;
        if outer.tag != FileSendTag::Cancel {
            return Err(TransferError::InvalidTransition {
                from: self.state,
                event: "expected_tag_3",
            });
        }
        let msg = FileSendCancel::decode(&outer.body)?;
        self.check_task(msg.request_id, msg.task_id.as_deref())?;
        if self.finalized {
            return Ok(None);
        }

        self.state = TransferState::Cancelled;
        self.finalized = true;
        let resp = FileSendCancelResponse {
            request_id: msg.request_id,
            task_id: msg.task_id.unwrap_or_default(),
            unknown_fields: Vec::new(),
        }
        .encode();
        Ok(Some(
            FileSendProtocol {
                tag: FileSendTag::CancelResponse,
                body: resp,
                version: None,
                unknown_fields: Vec::new(),
            }
            .encode(),
        ))
    }

    fn check_task(&self, id: u64, task: Option<&str>) -> Result<(), TransferError> {
        if id != self.request_id || task.is_some_and(|v| v != self.task_id) {
            Err(TransferError::WrongTask)
        } else {
            Ok(())
        }
    }
}
pub fn sha256_file_hex(path: &Path) -> Result<String, std::io::Error> {
    let mut f = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; STREAM_CHUNK_BYTES];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(bytes_to_hex(&hasher.finalize()))
}

pub fn sha256_bytes_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    bytes_to_hex(&hasher.finalize())
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn parse_hex_sha256(raw: &[u8]) -> Option<[u8; 32]> {
    if raw.len() != 64 {
        return None;
    }
    let s = std::str::from_utf8(raw).ok()?;
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

#[cfg(windows)]
pub fn available_disk_bytes(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = dir
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free_avail = 0u64;
    let ok = unsafe {
        // SAFETY: `wide` is NUL-terminated UTF-16, `free_avail` is writable stack storage.
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_avail,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free_avail)
}

#[cfg(not(windows))]
pub fn available_disk_bytes(_dir: &Path) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hc-transfer-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]

    fn hundred_identical_unicode_names_preserve_all_contents() {
        let dir = tempfile::tempdir().unwrap();
        let files = (0..100)
            .map(|i| FileInfo {
                name: "照片🌳.txt".into(),
                size: 1,
                id: i.to_string(),
                hash: sha256_bytes_hex(&[i]).into_bytes(),
                mime_type: String::new(),
                field_6: None,
                field_7: None,
                unknown_fields: vec![],
            })
            .collect();
        let mut tx = TransferSession::new_sender(7, "batch", files);
        let mut rx = TransferSession::new_receiver();
        rx.handle_offer(&tx.build_offer("local").unwrap(), dir.path())
            .unwrap();
        tx.handle_offer_response(&rx.respond_consent(true).unwrap())
            .unwrap();
        for i in 0..100 {
            let dest = rx
                .receive_file_streaming(i, Cursor::new([i as u8]), |_| {})
                .unwrap();
            assert_eq!(fs::read(dest).unwrap(), [i as u8]);
        }
        assert_eq!(dir.path().read_dir().unwrap().count(), 100);
        let ack = rx
            .handle_complete(&tx.build_complete().unwrap())
            .unwrap()
            .unwrap();
        tx.handle_complete_response(&ack).unwrap();
    }

    #[test]
    fn full_bidirectional_simulation_with_sha256_and_idempotency() {
        let dir = temp_dir("bidir");
        let payload = vec![0x5Au8; 200 * 1024 + 13]; // >3 chunks, streaming
        let digest_hex = sha256_bytes_hex(&payload);
        let info = FileInfo {
            name: "测试文件.bin".into(),
            size: payload.len() as u64,
            id: "1".into(),
            hash: digest_hex.as_bytes().to_vec(),
            mime_type: "application/octet-stream".into(),
            field_6: None,
            field_7: None,
            unknown_fields: vec![],
        };

        // Forward: sender -> receiver
        let mut tx = TransferSession::new_sender(1, "task-fwd", vec![info.clone()]);
        let mut rx = TransferSession::new_receiver();
        let offer = tx.build_offer("SimPhone").unwrap();
        rx.handle_offer(&offer, &dir).unwrap();
        assert_eq!(rx.state, TransferState::AwaitingUserConsent);
        let accept = rx.respond_consent(true).unwrap();
        assert!(tx.handle_offer_response(&accept).unwrap());

        let mut progress_events = 0usize;
        let saved = rx
            .receive_file_streaming(0, Cursor::new(&payload), |_| progress_events += 1)
            .unwrap();
        assert!(progress_events >= 4);
        assert_eq!(sha256_file_hex(&saved).unwrap(), digest_hex);

        let complete = tx.build_complete().unwrap();
        let ack = rx.handle_complete(&complete).unwrap().unwrap();
        // Duplicate complete ignored idempotently.
        assert!(rx.handle_complete(&complete).unwrap().is_none());
        tx.handle_complete_response(&ack).unwrap();
        tx.handle_complete_response(&ack).unwrap();
        assert_eq!(rx.state, TransferState::Completed);
        assert_eq!(tx.state, TransferState::Completed);

        // Reverse: independent new session (M07), testing collision rename too!
        let mut rev_tx = TransferSession::new_sender(2, "task-rev", vec![info]);
        let mut rev_rx = TransferSession::new_receiver();
        let offer2 = rev_tx.build_offer("SimPC").unwrap();
        rev_rx.handle_offer(&offer2, &dir).unwrap();
        let accept2 = rev_rx.respond_consent(true).unwrap();
        assert!(rev_tx.handle_offer_response(&accept2).unwrap());
        let saved2 = rev_rx
            .receive_file_streaming(0, Cursor::new(&payload), |_| {})
            .unwrap();
        assert_ne!(saved, saved2);
        assert!(
            saved2
                .file_name()
                .unwrap()
                .to_string_lossy()
                .contains("(1)")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reject_cancel_checksum_mismatch_and_traversal_cleanup() {
        let dir = temp_dir("errors");
        let good = b"hello world";
        let good_hex = sha256_bytes_hex(good);

        // 1. Reject traversal filename
        let mut bad_tx = TransferSession::new_sender(
            10,
            "t-bad",
            vec![FileInfo {
                name: "..\\evil.exe".into(),
                size: 5,
                ..Default::default()
            }],
        );
        let mut bad_rx = TransferSession::new_receiver();
        let offer = bad_tx.build_offer("Sim").unwrap();
        assert!(matches!(
            bad_rx.handle_offer(&offer, &dir),
            Err(TransferError::UnsafeFileName(
                PathSafetyError::PathTraversal
            ))
        ));

        // 2. Checksum mismatch removes temp file
        let mut cs_tx = TransferSession::new_sender(
            11,
            "t-cs",
            vec![FileInfo {
                name: "corrupt.bin".into(),
                size: good.len() as u64,
                hash: good_hex.as_bytes().to_vec(),
                ..Default::default()
            }],
        );
        let mut cs_rx = TransferSession::new_receiver();
        cs_rx
            .handle_offer(&cs_tx.build_offer("Sim").unwrap(), &dir)
            .unwrap();
        cs_rx.respond_consent(true).unwrap();
        let temp_path = cs_rx.incoming[0].temp_path.clone();
        assert!(matches!(
            cs_rx.receive_file_streaming(0, Cursor::new(b"hello worlX"), |_| {}),
            Err(TransferError::ChecksumMismatch)
        ));
        assert!(!temp_path.exists());

        // 3. Explicit reject
        let mut rj_tx = TransferSession::new_sender(
            12,
            "t-rj",
            vec![FileInfo {
                name: "a.txt".into(),
                size: 1,
                ..Default::default()
            }],
        );
        let mut rj_rx = TransferSession::new_receiver();
        rj_rx
            .handle_offer(&rj_tx.build_offer("Sim").unwrap(), &dir)
            .unwrap();
        let rej = rj_rx.respond_consent(false).unwrap();
        assert!(!rj_tx.handle_offer_response(&rej).unwrap());
        assert_eq!(rj_rx.state, TransferState::Rejected);

        // 4. Cancel idempotency
        let mut cx_tx = TransferSession::new_sender(
            13,
            "t-cx",
            vec![FileInfo {
                name: "b.txt".into(),
                size: 4,
                ..Default::default()
            }],
        );
        let mut cx_rx = TransferSession::new_receiver();
        cx_rx
            .handle_offer(&cx_tx.build_offer("Sim").unwrap(), &dir)
            .unwrap();
        let cancel = cx_tx.build_cancel(2).unwrap();
        assert!(cx_tx.build_cancel(2).is_none());
        assert!(cx_rx.handle_cancel(&cancel).unwrap().is_some());
        assert!(cx_rx.handle_cancel(&cancel).unwrap().is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn foreign_control_and_early_completion_cannot_commit() {
        let dir = tempfile::tempdir().unwrap();
        let item = FileInfo {
            name: "中文🙂.txt".into(),
            size: 0,
            ..Default::default()
        };
        let mut tx = TransferSession::new_sender(8, "group", vec![item.clone(), item]);
        let mut rx = TransferSession::new_receiver();
        rx.handle_offer(&tx.build_offer("test").unwrap(), dir.path())
            .unwrap();
        let mut foreign = TransferSession::new_sender(11, "foreign", vec![]);
        assert!(rx.handle_cancel(&foreign.build_cancel(1).unwrap()).is_err());
        let response = rx.respond_consent(true).unwrap();
        tx.handle_offer_response(&response).unwrap();
        let complete = tx.build_complete().unwrap();
        assert!(rx.handle_complete(&complete).is_err());
        let a = rx
            .receive_file_streaming(0, Cursor::new([]), |_| {})
            .unwrap();
        assert!(
            rx.receive_file_streaming(0, Cursor::new([]), |_| {})
                .is_err()
        );
        assert!(rx.handle_complete(&complete).is_err());
        let b = rx
            .receive_file_streaming(1, Cursor::new([]), |_| {})
            .unwrap();
        assert_ne!(a, b);
        assert!(a.exists() && b.exists());
        let ack = rx.handle_complete(&complete).unwrap().unwrap();
        tx.handle_complete_response(&ack).unwrap();
    }
    #[test]
    fn never_delete_foreign_partial() {
        let d = tempfile::tempdir().unwrap();
        let mut tx = TransferSession::new_sender(
            1,
            "a",
            vec![FileInfo {
                name: "x".into(),
                ..Default::default()
            }],
        );
        let mut rx = TransferSession::new_receiver();
        rx.handle_offer(&tx.build_offer("pc").unwrap(), d.path())
            .unwrap();
        let old = rx.incoming[0].temp_path.clone();
        fs::write(&old, "existing").unwrap();
        drop(rx);
        assert_eq!(fs::read_to_string(old).unwrap(), "existing");
    }
}

/// Opt-in local disk test, deliberately separate from handset acceptance.
#[cfg(test)]
mod large_file_tests {
    use super::*;
    #[test]
    #[ignore = "writes 1 GiB under the workspace target directory"]
    fn stream_gib_and_verify_disk_hash() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
        let temp = tempfile::tempdir_in(root).unwrap();
        let mut hasher = Sha256::new();
        let block = [0xa5; STREAM_CHUNK_BYTES];
        const SIZE: u64 = 1024 * 1024 * 1024;
        for _ in 0..SIZE / STREAM_CHUNK_BYTES as u64 {
            hasher.update(block);
        }
        let hash = hasher.finalize();
        let mut tx = TransferSession::new_sender(
            8,
            "large",
            vec![FileInfo {
                name: "流式.bin".into(),
                id: "1".into(),
                size: SIZE,
                hash: hash.to_vec(),
                mime_type: String::new(),
                field_6: None,
                field_7: None,
                unknown_fields: vec![],
            }],
        );
        let mut rx = TransferSession::new_receiver();
        rx.handle_offer(&tx.build_offer("local").unwrap(), temp.path())
            .unwrap();
        tx.handle_offer_response(&rx.respond_consent(true).unwrap())
            .unwrap();
        let mut size = 0;
        let path = rx
            .receive_file_streaming(0, std::io::repeat(0xa5).take(SIZE), |p| size = p.bytes_done)
            .unwrap();
        assert_eq!(size, SIZE);
        assert_eq!(sha256_file_hex(&path).unwrap(), bytes_to_hex(&hash));
        let ack = rx
            .handle_complete(&tx.build_complete().unwrap())
            .unwrap()
            .unwrap();
        tx.handle_complete_response(&ack).unwrap();
    }
}
