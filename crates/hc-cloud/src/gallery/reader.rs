//! Serialized reads on a background worker. Every reader owns one fixed
//! account's service connection. The UI never supplies credentials or flags.
use super::catalog::{
    GalleryError, PageRequest, Photo, PhotoCatalog, Progress, Thumbnail, ThumbnailSize,
};
use std::time::Instant;
use thiserror::Error;
use uuid::Uuid;

mod original;
pub use original::{DownloadError, OriginalSource};

#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub enum AccessError {
    #[error("no active gallery read grant")]
    NoGrant,
    #[error("the account or its grant changed")]
    Expired,
    #[error("gallery is unavailable for this data center")]
    Unsupported,
    #[error("cloud privacy consent required")]
    ConsentRequired,
    #[error("cloud privacy consent revoked")]
    Revoked,
    #[error("additional verification required")]
    VerificationRequired,
    #[error("access check incomplete")]
    Unknown,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ReadError {
    #[error(transparent)]
    Access(#[from] AccessError),
    #[error(transparent)]
    Gallery(#[from] GalleryError),
    #[error("gallery request failed")]
    Transport,
}

/// Normalized facts from the service, independent of the passport login UI.
/// These describe an existing grant. This type cannot initiate sign-in.
pub struct Access {
    /// Local correlation ID, generated once for each authorized connection.
    /// Never derive this from the account suffix, phone or a service secret.
    pub generation: Uuid,
    pub expires_at: Instant,
    pub gallery_supported: bool,
    pub remote_consent: Option<bool>,
    pub local_consent: bool,
    pub verification_required: Option<bool>,
}

impl Access {
    fn check(&self) -> Result<(), AccessError> {
        if self.expires_at <= Instant::now() {
            return Err(AccessError::Expired);
        }
        if !self.gallery_supported {
            return Err(AccessError::Unsupported);
        }
        match self.remote_consent {
            None => return Err(AccessError::Unknown),
            Some(false) => return Err(AccessError::Revoked),
            Some(true) if !self.local_consent => return Err(AccessError::ConsentRequired),
            Some(true) => {}
        }
        match self.verification_required {
            None => Err(AccessError::Unknown),
            Some(true) => Err(AccessError::VerificationRequired),
            Some(false) => Ok(()),
        }
    }
}

/// Requires an independently authorized transport. No implementation for
/// personal::Identity: the sign-in suffix does not identify a service session.
/// access() reads the current local snapshot without network I/O. A source
/// must report Expired on logout or account switch, including during I/O.
/// Never retarget a source to a second account. Bound bodies while receiving
/// them, and report terminal denials as Access errors, never a valid page.
pub trait GallerySource {
    fn access(&self) -> Result<Access, AccessError>;
    fn page(&mut self, request: &PageRequest) -> Result<Vec<u8>, ReadError>;
    fn thumbnail(&mut self, photo: &Photo, size: ThumbnailSize) -> Result<Vec<u8>, ReadError>;
}

/// Access loss drops the source and catalog together. A successful new
/// authorization requires a new reader, even for the same account.
pub struct GalleryReader<S> {
    generation: Uuid,
    source: Result<S, AccessError>,
    catalog: PhotoCatalog,
}

impl<S: GallerySource> GalleryReader<S> {
    pub fn new(source: S) -> Result<Self, AccessError> {
        let access = source.access()?;
        access.check()?;
        Ok(Self {
            generation: access.generation,
            source: Ok(source),
            catalog: PhotoCatalog::default(),
        })
    }

    pub fn disconnect(&mut self) {
        self.invalidate(AccessError::Expired);
    }

    fn invalidate(&mut self, reason: AccessError) {
        self.source = Err(reason);
        self.catalog.clear();
    }

    fn check(&mut self) -> Result<(), AccessError> {
        let source = self.source.as_ref().map_err(|e| *e)?;
        let result = source.access().and_then(|access| {
            if self.generation != access.generation {
                return Err(AccessError::Expired);
            }
            access.check()
        });
        if let Err(e) = result {
            self.invalidate(e);
        }
        result
    }

    fn fetch<T>(
        &mut self,
        request: impl FnOnce(&mut S) -> Result<T, ReadError>,
    ) -> Result<T, ReadError> {
        self.check()?;
        let response = request(self.source.as_mut().map_err(|e| *e)?);
        self.check()?;
        match response {
            Err(ReadError::Access(reason)) => {
                self.invalidate(reason);
                Err(reason.into())
            }
            Err(ReadError::Gallery(GalleryError::AccessChanged)) => {
                self.invalidate(AccessError::Unknown);
                Err(GalleryError::AccessChanged.into())
            }
            other => other,
        }
    }

    pub fn next_page(&mut self) -> Result<Progress, ReadError> {
        let request = self.catalog.request();
        let data = self.fetch(|s| s.page(&request))?;
        let result = self.catalog.apply_response(&request, &data);
        if result == Err(GalleryError::AccessChanged) {
            self.invalidate(AccessError::Unknown);
        } else {
            self.check()?;
        }
        Ok(result?)
    }

    pub fn photos(&mut self) -> Result<Vec<&Photo>, AccessError> {
        self.check()?;
        Ok(self.catalog.newest_first())
    }

    pub fn thumbnail(&mut self, photo: &Photo) -> Result<Thumbnail<'_>, ReadError> {
        self.image(photo, ThumbnailSize::Small)
    }

    /// Detail views use the larger preview, never an implicit original download.
    pub fn preview(&mut self, photo: &Photo) -> Result<Thumbnail<'_>, ReadError> {
        self.image(photo, ThumbnailSize::Large)
    }

    fn image(&mut self, photo: &Photo, size: ThumbnailSize) -> Result<Thumbnail<'_>, ReadError> {
        self.check()?;
        if !self.catalog.is_current(photo) {
            return Err(GalleryError::Stale.into());
        }
        if !photo.supports(size) {
            return Err(GalleryError::Unavailable.into());
        }
        if !self.catalog.has_thumbnail_cached(photo, size) {
            let bytes = self.fetch(|s| s.thumbnail(photo, size))?;
            let decoded = self.catalog.put_image(photo, size, &bytes);
            self.check()?;
            decoded?;
        }
        self.catalog
            .image(photo, size)
            .ok_or(GalleryError::Unavailable.into())
    }
}

#[cfg(test)]
mod tests;
