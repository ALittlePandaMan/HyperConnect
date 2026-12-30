//! The original is a separate, explicitly requested byte stream. Only the
//! caller chooses the destination directory. No paths or URLs in errors.
use super::{GalleryError, GalleryReader, GallerySource, Photo, ReadError};
use hc_core::{sanitize_file_name, unique_destination_path};
use sha1::{Digest, Sha1};
use std::{
    io::{self, Read, Write},
    ops::ControlFlow,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;
use thiserror::Error;

pub trait OriginalSource: GallerySource {
    /// Bounded-memory stream of the authorized original for this revision.
    /// The source must propagate access loss through its access snapshot.
    type Body: Read;
    fn original(&mut self, photo: &Photo) -> Result<Self::Body, ReadError>;
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum DownloadError {
    #[error(transparent)]
    Read(#[from] ReadError),
    #[error("missing or invalid original metadata")]
    Metadata,
    #[error("invalid destination or filename")]
    Destination,
    #[error("file does not match the requested photo")]
    Integrity,
    #[error("download cancelled")]
    Cancelled,
    #[error("local photo storage error")]
    Storage,
}

fn matches_image(ext: &str, prefix: &[u8]) -> bool {
    use image::ImageFormat as F;
    match (ext, image::guess_format(prefix)) {
        ("jpg" | "jpeg", Ok(F::Jpeg))
        | ("png", Ok(F::Png))
        | ("webp", Ok(F::WebP))
        | ("gif", Ok(F::Gif))
        | ("avif", Ok(F::Avif)) => true,
        ("heic" | "heif", _) => {
            prefix.get(4..8) == Some(b"ftyp")
                && matches!(
                    prefix.get(8..12),
                    Some(b"heic" | b"heix" | b"mif1" | b"hevc" | b"hevx")
                )
        }
        _ => false,
    }
}

impl<S: OriginalSource> GalleryReader<S> {
    /// On a worker, stream a single image. Progress reports received bytes,
    /// not success. Only the returned path means the file was committed.
    pub fn download_original(
        &mut self,
        photo: &Photo,
        directory: &Path,
        mut progress: impl FnMut(u64, u64) -> ControlFlow<()>,
    ) -> Result<PathBuf, DownloadError> {
        use DownloadError::{Cancelled, Destination, Integrity, Metadata, Storage};
        self.check().map_err(ReadError::from)?;
        if !self.catalog.is_current(photo) {
            return Err(ReadError::Gallery(GalleryError::Stale).into());
        }
        let name =
            sanitize_file_name(photo.file_name().ok_or(Metadata)?).map_err(|_| Destination)?;
        let ext = Path::new(&name)
            .extension()
            .and_then(|s| s.to_str())
            .ok_or(Metadata)?
            .to_ascii_lowercase();
        if !matches!(
            ext.as_str(),
            "jpg" | "jpeg" | "png" | "gif" | "webp" | "avif" | "heif" | "heic"
        ) {
            return Err(Metadata);
        }
        let expected = photo.file_size().filter(|&size| size > 0).ok_or(Metadata)?;
        // The service's existing SHA-1 field is a transfer checksum only.
        // Authentication belongs exclusively to the service connection.
        let checksum = photo
            .sha1
            .as_deref()
            .filter(|s| s.len() == 40 && s.bytes().all(|v| v.is_ascii_hexdigit()))
            .ok_or(Metadata)?;
        if !directory.is_absolute() || !directory.is_dir() {
            return Err(Destination);
        }
        if progress(0, expected).is_break() {
            return Err(Cancelled);
        }
        let mut temporary = NamedTempFile::new_in(directory).map_err(|_| Storage)?;
        let mut body = self.fetch(|source| source.original(photo))?;
        let mut hash = Sha1::new();
        let mut received = 0u64;
        let mut buffer = vec![0u8; 64 * 1024];
        let mut prefix = Vec::with_capacity(32);
        loop {
            self.check().map_err(ReadError::from)?;
            let read = body.read(&mut buffer);
            self.check().map_err(ReadError::from)?;
            let n = match read {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(ReadError::Transport.into()),
            };
            received = received
                .checked_add(n as u64)
                .filter(|&n| n <= expected)
                .ok_or(Integrity)?;
            prefix.extend_from_slice(&buffer[..n.min(32 - prefix.len())]);
            hash.update(&buffer[..n]);
            temporary.write_all(&buffer[..n]).map_err(|_| Storage)?;
            if progress(received, expected).is_break() {
                return Err(Cancelled);
            }
        }
        if received != expected
            || !matches_image(&ext, &prefix)
            || !format!("{:x}", hash.finalize()).eq_ignore_ascii_case(checksum)
        {
            return Err(Integrity);
        }
        temporary.as_file().sync_all().map_err(|_| Storage)?;
        for _ in 0..=100 {
            let path = unique_destination_path(directory, &name).map_err(|_| Destination)?;
            self.check().map_err(ReadError::from)?;
            match temporary.persist_noclobber(&path) {
                Ok(_) => return Ok(path),
                Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => temporary = e.file,
                Err(_) => return Err(Storage),
            }
        }
        Err(Destination)
    }
}
