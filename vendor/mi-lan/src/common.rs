use crate::Result;
pub use mi_proto::aes_encrypt;
pub fn epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
pub fn lock_or_recover<'a, T>(
    lock: &'a std::sync::Mutex<T>,
    _: &str,
) -> std::sync::MutexGuard<'a, T> {
    lock.lock().unwrap_or_else(|e| e.into_inner())
}
pub fn aes_decrypt(key: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    use ring::aead::*;
    anyhow::ensure!(data.len() >= 28, "invalid GCM message");
    let k = LessSafeKey::new(
        UnboundKey::new(&AES_256_GCM, key).map_err(|_| anyhow::anyhow!("bad key"))?,
    );
    let mut out = data[12..].to_vec();
    let len = k
        .open_in_place(
            Nonce::assume_unique_for_key(data[..12].try_into()?),
            Aad::empty(),
            &mut out,
        )
        .map_err(|_| anyhow::anyhow!("authentication failed"))?
        .len();
    out.truncate(len);
    Ok(out)
}
const MAX_SAFE_NAME_UNITS: usize = 200;

fn is_windows_illegal_char(c: char) -> bool {
    matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
}

fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_end_matches([' ', '.']);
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

fn truncate_to_limits(s: &str, max_bytes: usize, max_utf16: usize) -> &str {
    let mut bytes = 0usize;
    let mut utf16 = 0usize;
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        let b = ch.len_utf8();
        let u = ch.len_utf16();
        if bytes + b > max_bytes || utf16 + u > max_utf16 {
            break;
        }
        bytes += b;
        utf16 += u;
        end = idx + b;
    }
    &s[..end]
}

fn clamp_filename_length(name: &str) -> String {
    if name.len() <= MAX_SAFE_NAME_UNITS && name.encode_utf16().count() <= MAX_SAFE_NAME_UNITS {
        return name.to_owned();
    }
    if let Some((stem, ext)) = name.rsplit_once('.')
        && !stem.is_empty()
        && !ext.is_empty()
        && ext.len() <= 24
        && ext.encode_utf16().count() <= 24
    {
        let budget_bytes = MAX_SAFE_NAME_UNITS.saturating_sub(ext.len() + 1);
        let budget_utf16 = MAX_SAFE_NAME_UNITS.saturating_sub(ext.encode_utf16().count() + 1);
        let cut_stem = truncate_to_limits(stem, budget_bytes, budget_utf16)
            .trim_end_matches(|c: char| c.is_whitespace() || c == '.');
        if !cut_stem.is_empty() {
            return format!("{cut_stem}.{ext}");
        }
    }
    let cut = truncate_to_limits(name, MAX_SAFE_NAME_UNITS, MAX_SAFE_NAME_UNITS)
        .trim_end_matches(|c: char| c.is_whitespace() || c == '.');
    if cut.is_empty() {
        "file".into()
    } else {
        cut.to_owned()
    }
}

fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

pub fn safe_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && !is_bidi_control(*c))
        .map(|c| if is_windows_illegal_char(c) { '_' } else { c })
        .collect();
    let trimmed = cleaned
        .trim_start_matches(|c: char| c.is_whitespace() || c == '.')
        .trim_end_matches(|c: char| c.is_whitespace() || c == '.');
    if trimmed.is_empty() {
        return "file".into();
    }
    let prefixed = if is_windows_reserved_name(trimmed) {
        format!("_{trimmed}")
    } else {
        trimmed.to_owned()
    };
    clamp_filename_length(&prefixed)
}
