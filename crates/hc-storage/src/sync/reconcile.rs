//! Reconcile only changes that can be applied without replacing a remote edit.
use super::*;
use hc_cloud::notes::images::{attachments, referenced_images, set_attachments};

pub(super) fn files_preserved(local: &NoteEntry, remote: &NoteEntry) -> bool {
    let (Ok(original), Ok(saved)) = (attachments(&local.extra), attachments(&remote.extra)) else {
        return false;
    };
    original
        .iter()
        .all(|(id, a)| saved.get(id).is_some_and(|b| a.file_id == b.file_id))
}

// Compare with the last acknowledged version, never with the other
// device's timestamp. Equal values and one-sided edits need no guesswork.
fn value<'a>(base: &str, local: &'a str, remote: &'a str) -> Option<&'a str> {
    if local == remote || local == base {
        Some(remote)
    } else if remote == base {
        Some(local)
    } else {
        None
    }
}

// Use one replacement range per side. A conservative bound on comparisons
// and memory is preferable to an unbounded diff on a multi-megabyte note.
fn changed_range(
    base: &[&str],
    edited: &[&str],
) -> (std::ops::Range<usize>, std::ops::Range<usize>) {
    let start = base.iter().zip(edited).take_while(|(a, b)| a == b).count();
    let suffix = base[start..]
        .iter()
        .rev()
        .zip(edited[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    (start..base.len() - suffix, start..edited.len() - suffix)
}

fn separate_edits(base: &str, local: &str, remote: &str) -> Option<String> {
    let split = |s: &str| s.bytes().filter(|b| *b == b'\n').take(32768).count() < 32768;
    if ![base, local, remote].into_iter().all(split) {
        return None;
    }
    let original: Vec<_> = base.split('\n').collect();
    let a: Vec<_> = local.split('\n').collect();
    let b: Vec<_> = remote.split('\n').collect();
    let (ra, sa) = changed_range(&original, &a);
    let (rb, sb) = changed_range(&original, &b);
    let mut edits = [(ra, &a[sa]), (rb, &b[sb])];
    edits.sort_by_key(|(range, _)| range.start);
    let [(first, x), (second, y)] = edits;
    if first.end > second.start || first.start == second.start {
        return None;
    }
    // A deletion and an addition at the same boundary may describe a
    // replacement on the other device, not two independent changes.
    if first.end == second.start && second.is_empty() && x.is_empty() {
        return None;
    }
    let result = [
        &original[..first.start],
        x,
        &original[first.end..second.start],
        y,
        &original[second.end..],
    ]
    .concat();
    Some(result.join("\n"))
}

// Some clients add a blank line between paragraphs and a space before
// a newline. Do not normalize indentation, Markdown hard breaks or code.
fn block(line: &str) -> &str {
    if line.ends_with("  ") {
        line
    } else {
        line.strip_suffix(' ').unwrap_or(line)
    }
}
fn blocks(s: &str) -> impl Iterator<Item = &str> {
    s.lines().map(block).filter(|s| !s.is_empty())
}

fn with_cloud_spacing(base: &str, local: &str, remote: &str) -> Option<String> {
    if !blocks(base).eq(blocks(remote)) || base.trim().is_empty() {
        return None;
    }
    // Retain the cloud layout, including any trailing newline, when
    // appending text, screenshots or complete additional paragraphs.
    if let Some(tail) = local.strip_prefix(base.trim_end_matches(['\n', '\r']))
        && tail.starts_with(['\n', '\r'])
        && !tail.trim().is_empty()
    {
        let mut merged = remote.to_owned();
        let mut extra = tail;
        if merged.ends_with('\n') {
            extra = extra
                .strip_prefix("\r\n")
                .or_else(|| extra.strip_prefix('\n'))?;
        }
        merged.push_str(extra);
        return Some(merged);
    }
    // For in-place text edits keep all the remote separators. Refuse any
    // ambiguous row alignment or competing whitespace edits.
    let mut originals = base.lines();
    let mut updated = local.lines();
    let mut merged = String::new();
    for chunk in remote.split_inclusive('\n') {
        let line = chunk.trim_end_matches(['\n', '\r']);
        if block(line).is_empty() {
            merged.push_str(chunk);
            continue;
        }
        let (old, new) = loop {
            let (old, new) = (originals.next()?, updated.next()?);
            if !block(old).is_empty() {
                break (old, new);
            }
            if old != new {
                return None;
            }
        };
        if old == new {
            merged.push_str(chunk);
        } else {
            if block(new).is_empty() || block(old) == block(new) {
                return None;
            }
            merged.push_str(new);
            if line != old && line.ends_with(' ') && !new.ends_with(' ') {
                merged.push(' ');
            }
            merged.push_str(&chunk[line.len()..]);
        }
    }
    if !originals.eq(updated) || base.ends_with('\n') != local.ends_with('\n') {
        return None;
    }
    Some(merged)
}

fn body(base: &str, local: &str, remote: &str) -> Option<String> {
    if let Some(text) = value(base, local, remote) {
        return Some(text.to_owned());
    }
    if [base, local, remote].iter().any(|s| {
        s.contains("```")
            || s.contains("~~~")
            || s.lines()
                .any(|l| l.starts_with("    ") || l.starts_with('\t'))
    }) {
        return None;
    }
    if blocks(local).eq(blocks(remote)) && !blocks(local).eq(blocks(base)) {
        return Some(remote.to_owned());
    }
    with_cloud_spacing(base, local, remote)
        .or_else(|| {
            // A full replacement (e.g. selecting a picture note and typing
            // a short highlighted line) leaves no old separators to reapply.
            // Only allow this when the cloud changed layout alone.
            if !blocks(base).eq(blocks(remote)) || local.trim().is_empty() {
                return None;
            }
            let mut new = blocks(local);
            let single = new.next()?;
            (new.next().is_none() && !blocks(base).any(|line| line == single))
                .then(|| local.to_owned())
        })
        .or_else(|| separate_edits(base, local, remote))
}

pub(super) fn rebase(
    data: &Snapshot,
    remote: &NoteEntry,
    sent: Option<&NoteEntry>,
) -> Option<(NoteEntry, bool)> {
    let key = &remote.id;
    let book = &data.profile.notebook;
    let base = book.edit_bases.get(key)?;
    let local = data.notes.iter().find(|n| &n.id == key)?;
    if !book.dirty.contains(key)
        || !can_edit_snapshot(data, key)
        || base.sync_tag != local.sync_tag
        || base.id != *key
        || remote.kind != base.kind
        || remote.folder_id != base.folder_id
        || !edit::supported_fields(&remote.extra)
        || !files_preserved(base, remote)
        || !files_preserved(base, local)
    {
        return None;
    }
    // A prior write with a lost acknowledgement can itself be the common
    // ancestor. Require the full contents and all its bound image IDs.
    let ancestor = sent
        .filter(|n| {
            n.id == *key
                && n.sync_tag == base.sync_tag
                && n.title == remote.title
                && n.body == remote.body
                && files_preserved(n, remote)
        })
        .unwrap_or(base);
    let title = value(&ancestor.title, &local.title, &remote.title);
    let text = body(&ancestor.body, &local.body, &remote.body);
    // Keep a single editable draft if two devices changed the same field.
    // The cloud contents remain the base and cannot be replaced silently.
    let review = title.is_none() || text.is_none() || book.review.contains(key);
    let title = title.unwrap_or(&local.title);
    let text = text.unwrap_or_else(|| local.body.clone());
    if text.len() > MAX_NOTE {
        return None;
    }
    let mut files = attachments(&remote.extra).ok()?;
    if referenced_images(&remote.body).any(|id| !files.contains_key(id)) {
        return None;
    }
    let referenced: HashSet<_> = referenced_images(&text).collect();
    for (id, item) in attachments(&local.extra).ok()? {
        if let Some(seen) = files.get(&id) {
            if seen.file_id != item.file_id {
                return None;
            }
        } else if referenced.contains(id.as_str()) {
            files.insert(id, item);
        } else {
            return None;
        }
    }
    if files.len() > 512 || referenced.into_iter().any(|id| !files.contains_key(id)) {
        return None;
    }
    let mut merged = remote.clone();
    merged.apply_markdown_edit(title.to_owned(), text).ok()?;
    edit::sync_title(&mut merged).ok()?;
    set_attachments(&mut merged.extra, &files).ok()?;
    if let Some(stamp) = local.extra.get("modifyDate") {
        merged.extra.insert("modifyDate".into(), stamp.clone());
    }
    Some((merged, review))
}

#[cfg(test)]
mod tests {
    use super::body;

    #[test]
    fn uses_incoming_paragraph_spacing_without_rewriting_markdown() {
        let base = "# 计划\n第一项\n第二项";
        let incoming = "# 计划\n\n第一项 \n\n第二项";
        assert_eq!(
            body(base, "# 计划\n完成第一项\n第二项", incoming).as_deref(),
            Some("# 计划\n\n完成第一项 \n\n第二项")
        );
        assert_eq!(
            body(base, "# 计划\n第一项\n第二项\n第三项", incoming).as_deref(),
            Some("# 计划\n\n第一项 \n\n第二项\n第三项")
        );
        assert_eq!(
            body("旧内容", "甲\n乙", "甲\n\n乙 ").as_deref(),
            Some("甲\n\n乙 ")
        );
    }

    #[test]
    fn overlap_never_chooses_a_winner_or_concatenates_both() {
        assert!(body("旧段落", "电脑修改", "手机修改").is_none());
        assert!(body("甲\n乙", "甲\n电脑\n乙", "甲\n手机\n乙").is_none());
        assert!(body("甲\n乙", "甲", "甲\n手机").is_none());
        assert!(body("a\nb", "a\nb\nc", "a\nb\nd").is_none());
        assert!(body("a\nb", "a\nb  ", "a\nB").is_none());
        assert!(body("~~~\na\nb\n~~~", "~~~\nA\nb\n~~~", "~~~\na\nB\n~~~").is_none());
    }

    #[test]
    fn disjoint_changes_preserve_line_endings_and_order() {
        for (a, b) in [
            ("A\r\nb\r\nc\r\n", "a\r\nb\r\nC\r\n"),
            ("a\r\nb\r\nC\r\n", "A\r\nb\r\nc\r\n"),
        ] {
            assert_eq!(
                body("a\r\nb\r\nc\r\n", a, b).as_deref(),
                Some("A\r\nb\r\nC\r\n")
            );
        }
        assert_eq!(body("a\nb\nc", "a\nc", "a\nb\nC").as_deref(), Some("a\nC"));
    }
}
