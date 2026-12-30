//! Safe Windows filename sanitization and collision-free destination resolution.
//!
//! Rejects path traversal, drive/UNC prefixes, control characters, alternate
//! data stream syntax (`:`), and Windows reserved device names (`CON`, `NUL`,
//! `COM1..9`, `LPT1..9`, etc.).

use std::path::{Path, PathBuf};

use thiserror::Error;

pub const MAX_FILE_NAME_BYTES: usize = 240;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PathSafetyError {
    #[error("file name is empty")]
    Empty,
    #[error("file name exceeds {MAX_FILE_NAME_BYTES} UTF-8 bytes")]
    TooLong,
    #[error("file name contains path separator or traversal")]
    PathTraversal,
    #[error("file name contains disallowed character")]
    DisallowedCharacter,
    #[error("file name matches a Windows reserved device name")]
    ReservedDeviceName,
    #[error("destination escapes target directory")]
    EscapesDestinationDir,
}

fn is_windows_reserved_stem(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Validate and normalize a single incoming file name before combining with a
/// trusted download directory.
pub fn sanitize_file_name(raw: &str) -> Result<String, PathSafetyError> {
    if raw.is_empty() {
        return Err(PathSafetyError::Empty);
    }
    if raw == "." || raw == ".." {
        return Err(PathSafetyError::PathTraversal);
    }
    if raw.contains('/') || raw.contains('\\') || raw.contains(':') {
        return Err(PathSafetyError::PathTraversal);
    }
    if raw
        .chars()
        .any(|c| c.is_control() || matches!(c, '<' | '>' | '"' | '|' | '?' | '*'))
    {
        return Err(PathSafetyError::DisallowedCharacter);
    }
    // Windows strips trailing spaces and dots, which can turn names into reserved aliases.
    let trimmed = raw.trim_end_matches([' ', '.']);
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return Err(PathSafetyError::PathTraversal);
    }
    if trimmed.len() > MAX_FILE_NAME_BYTES {
        return Err(PathSafetyError::TooLong);
    }
    if is_windows_reserved_stem(trimmed) {
        return Err(PathSafetyError::ReservedDeviceName);
    }
    Ok(trimmed.to_string())
}

/// Resolve a collision-free destination path inside `dir` for a validated name.
pub fn unique_destination_path(dir: &Path, raw_name: &str) -> Result<PathBuf, PathSafetyError> {
    let safe = sanitize_file_name(raw_name)?;
    let candidate = dir.join(&safe);
    if candidate.parent() != Some(dir) {
        return Err(PathSafetyError::EscapesDestinationDir);
    }
    if !candidate.exists() {
        return Ok(candidate);
    }

    let path = Path::new(&safe);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| safe.clone());
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();

    for idx in 1..=10_000u32 {
        let next_name = format!("{stem} ({idx}){ext}");
        if next_name.len() > MAX_FILE_NAME_BYTES {
            return Err(PathSafetyError::TooLong);
        }
        let next = dir.join(&next_name);
        if next.parent() != Some(dir) {
            return Err(PathSafetyError::EscapesDestinationDir);
        }
        if !next.exists() {
            return Ok(next);
        }
    }
    Err(PathSafetyError::TooLong)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_normal_and_cjk_names() {
        assert_eq!(sanitize_file_name("photo.jpg").unwrap(), "photo.jpg");
        assert_eq!(
            sanitize_file_name("测试文档 01.pdf").unwrap(),
            "测试文档 01.pdf"
        );
        assert_eq!(sanitize_file_name("video.mp4 ").unwrap(), "video.mp4");
    }

    #[test]
    fn rejects_traversal_ads_and_reserved_names() {
        assert_eq!(
            sanitize_file_name("..\\secret.txt"),
            Err(PathSafetyError::PathTraversal)
        );
        assert_eq!(
            sanitize_file_name("../a"),
            Err(PathSafetyError::PathTraversal)
        );
        assert_eq!(
            sanitize_file_name("C:\\Windows\\win.ini"),
            Err(PathSafetyError::PathTraversal)
        );
        assert_eq!(
            sanitize_file_name("file.txt:stream"),
            Err(PathSafetyError::PathTraversal)
        );
        assert_eq!(
            sanitize_file_name("CON"),
            Err(PathSafetyError::ReservedDeviceName)
        );
        assert_eq!(
            sanitize_file_name("nul.txt"),
            Err(PathSafetyError::ReservedDeviceName)
        );
        assert_eq!(
            sanitize_file_name("COM1.bin"),
            Err(PathSafetyError::ReservedDeviceName)
        );
        assert_eq!(
            sanitize_file_name("bad\0name"),
            Err(PathSafetyError::DisallowedCharacter)
        );
    }

    #[test]
    fn unique_destination_adds_suffix_on_collision() {
        let dir = std::env::temp_dir().join(format!("hc-core-path-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p0 = unique_destination_path(&dir, "report.txt").unwrap();
        std::fs::write(&p0, b"a").unwrap();
        let p1 = unique_destination_path(&dir, "report.txt").unwrap();
        assert_eq!(p1.file_name().unwrap(), "report (1).txt");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
