//! Session-owned file staging for UniversalClipboard.
use super::{ClipboardContent, ClipboardFile, fetch, is_reparse_or_symlink, mime};
use crate::{Result, common::safe_name};
use anyhow::{Context, ensure};
use std::path::{Path, PathBuf};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(super) const MAX_TOTAL_BYTES: u64 = 128 * 1024 * 1024;
pub(super) const MAX_ITEMS: usize = 7;

fn check_local_path(path: &Path) -> Result<()> {
    ensure!(path.is_absolute(), "clipboard requires an absolute path");
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        ensure!(
            matches!(path.components().next(), Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))),
            "clipboard only accepts local drive paths"
        );
        // Colon past the drive designator can select an alternate data stream.
        ensure!(
            !path
                .components()
                .any(|c| matches!(c, Component::Normal(n) if n.as_encoded_bytes().contains(&b':'))),
            "clipboard does not support alternate data streams"
        );
    }
    Ok(())
}

fn private_builder() -> std::fs::DirBuilder {
    let builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = builder;
        builder.mode(0o700);
        builder
    };
    builder
}

fn private_dir(path: &Path) -> Result<()> {
    let builder = private_builder();
    match builder.create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let meta = std::fs::symlink_metadata(path)?;
    ensure!(
        meta.is_dir() && !is_reparse_or_symlink(&meta),
        "clipboard cache must be a regular directory"
    );
    Ok(())
}

pub(super) fn cache_dirs(root: &Path) -> Result<(PathBuf, PathBuf)> {
    check_local_path(root)?;
    // The caller supplies a cache within its own app-data directory. Check
    // components before traversing them, including any directory we create.
    for ancestor in root
        .ancestors()
        .filter(|p| p.has_root())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        if ancestor.parent().is_none_or(|p| !p.has_root()) {
            continue;
        }
        if let Ok(meta) = std::fs::symlink_metadata(ancestor) {
            ensure!(
                meta.is_dir() && !is_reparse_or_symlink(&meta),
                "invalid clipboard cache path"
            );
        } else {
            private_dir(ancestor)?;
        }
    }
    let inbound = root.join(super::INBOUND_CACHE_SUBDIR);
    private_dir(&inbound)?;
    let snapshots = root.join("snapshots");
    private_dir(&snapshots)?;
    super::prune_cache_dir(&snapshots);
    Ok((inbound, snapshots))
}

pub(super) struct StagingDir {
    pub(super) path: PathBuf,
    preserve: bool,
    _active: super::CachePathGuard,
}
impl StagingDir {
    pub(super) fn new(parent: &Path) -> Result<Self> {
        let path = parent.join(uuid::Uuid::new_v4().to_string());
        private_builder().create(&path)?;
        let active = super::CachePathGuard::acquire(path.clone());
        Ok(Self {
            path,
            preserve: false,
            _active: active,
        })
    }
    pub(super) fn preserve(&mut self) {
        self.preserve = true;
    }
}
impl Drop for StagingDir {
    fn drop(&mut self) {
        if !self.preserve {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

pub(super) fn safe_basename(name: &str) -> String {
    let clean = safe_name(name);
    let stem = clean
        .split('.')
        .next()
        .unwrap_or(&clean)
        .trim_end()
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CONIN$" | "CONOUT$" | "COM¹" | "COM²" | "COM³" | "LPT¹" | "LPT²" | "LPT³"
    ) {
        format!("_{clean}")
    } else {
        clean
    }
}

async fn open_source(path: &Path) -> Result<tokio::fs::File> {
    check_local_path(path)?;
    let meta = tokio::fs::symlink_metadata(path).await?;
    ensure!(
        meta.is_file() && !is_reparse_or_symlink(&meta),
        "clipboard only accepts regular files"
    );
    let canonical = tokio::fs::canonicalize(path).await?;
    check_local_path(&canonical)?;
    let mut options = tokio::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(canonical).await?;
    let meta = file.metadata().await?;
    ensure!(
        meta.is_file() && !is_reparse_or_symlink(&meta),
        "clipboard source changed while opening"
    );
    Ok(file)
}

pub(super) async fn snapshot(
    parent: &Path,
    content: &ClipboardContent,
) -> Result<(ClipboardContent, Option<StagingDir>)> {
    let text_item = content.text.is_some() || content.html.is_some();
    let count = usize::from(text_item) + content.files.len();
    ensure!(
        (1..=MAX_ITEMS).contains(&count),
        "unsupported number of clipboard items"
    );
    for text in content.text.iter().chain(&content.html) {
        ensure!(
            fetch::is_text_within_limit(text),
            "unsupported clipboard text"
        );
    }
    let mut copied = ClipboardContent {
        text: content.text.clone(),
        html: content.html.clone(),
        files: Vec::with_capacity(content.files.len()),
    };
    if content.files.is_empty() {
        return Ok((copied, None));
    }

    let staged = StagingDir::new(parent)?;
    let mut remaining = MAX_TOTAL_BYTES;
    for (index, entry) in content.files.iter().enumerate() {
        let name = entry
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .context("invalid clipboard file name")?;
        let mime_type = mime::name(mime::code(&entry.mime_type));
        let limit = fetch::clipboard_file_limit(mime_type).min(remaining);
        let source = open_source(&entry.path).await?;
        let length = source.metadata().await?.len();
        ensure!(length <= limit, "clipboard file batch exceeds limit");
        let folder = staged.path.join(index.to_string());
        private_dir(&folder)?;
        let path = folder.join(safe_basename(name));
        let mut options = tokio::fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut target = options.open(&path).await?;
        let copied_bytes = tokio::io::copy(&mut source.take(length + 1), &mut target).await?;
        ensure!(
            copied_bytes == length,
            "clipboard source size changed while copying"
        );
        target.flush().await?;
        remaining -= length;
        copied.files.push(ClipboardFile {
            path,
            mime_type: mime_type.to_owned(),
        });
    }
    Ok((copied, Some(staged)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn snapshots_are_independent_and_never_remove_the_clipboard_source() {
        let root = StagingDir::new(&std::env::temp_dir()).unwrap();
        let (inbound, outgoing) = cache_dirs(&root.path).unwrap();
        assert_eq!(inbound, root.path.join("files"));
        let source = root.path.join("document.txt");
        std::fs::write(&source, "old").unwrap();
        let content = ClipboardContent {
            files: vec![ClipboardFile {
                path: source.clone(),
                mime_type: "text/plain".into(),
            }],
            ..Default::default()
        };
        let (copy, staging) = snapshot(&outgoing, &content).await.unwrap();
        std::fs::write(&source, "new").unwrap();
        let dest = &copy.files[0].path;
        assert_eq!(std::fs::read_to_string(dest).unwrap(), "old");
        drop(staging);
        assert!(!dest.exists());
        assert_eq!(std::fs::read_to_string(source).unwrap(), "new");
    }

    #[test]
    fn rejects_ambiguous_paths_and_sanitizes_windows_device_names() {
        assert!(check_local_path(Path::new("relative.txt")).is_err());
        #[cfg(windows)]
        for invalid in [r"\\remote\share\a.txt", r"\\.\NUL", r"C:\a.txt:stream"] {
            assert!(check_local_path(Path::new(invalid)).is_err());
        }
        assert_eq!(safe_basename("folder/COM².txt"), "_COM².txt");
        assert_eq!(safe_basename("CONOUT$.txt"), "_CONOUT$.txt");
        assert_eq!(safe_basename("folder/file.txt:ads"), "file.txt_ads");
    }
}
