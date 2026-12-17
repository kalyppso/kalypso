//! Checks a tar archive of picked files before it is unpacked in another sandbox (#102): the
//! sandbox that packed it is untrusted, so GNU tar on the other side must not be handed entries
//! that land outside `/work` or files the user didn't pick.

use std::path::{Component, Path, PathBuf};

use crate::error::{KalypsoError, Result};

/// The most a copy of picked files may hold.
pub const MAX_BYTES: usize = 512 << 20;

/// A path inside /work, with `./` removed; None for absolute paths and any `..`.
fn inside(p: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Normal(x) => out.push(x),
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(out)
}

/// Where a link at `at` pointing to `target` ends up, if that stays inside /work.
fn link_inside(at: &Path, target: &Path) -> bool {
    if target.is_absolute() {
        return false;
    }
    let mut depth = at.parent().map_or(0, |p| p.components().count()) as i64;
    for c in target.components() {
        match c {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir => depth -= 1,
            _ => return false,
        }
        if depth < 0 {
            return false;
        }
    }
    true
}

/// Every entry must be one of `picked` (or inside a picked folder), a file, folder or a link
/// that stays inside /work.
pub fn check(archive: &[u8], picked: &[String]) -> Result<()> {
    let bad = |why: String| Err(KalypsoError::Invalid(format!("refused the copy: {why}")));
    let picked: Vec<PathBuf> = picked.iter().filter_map(|p| inside(Path::new(p))).collect();
    let mut entries = tar::Archive::new(archive);
    for entry in entries.entries().map_err(|e| KalypsoError::Invalid(format!("refused the copy: not a tar archive: {e}")))? {
        let entry = entry.map_err(|e| KalypsoError::Invalid(format!("refused the copy: a broken entry: {e}")))?;
        let raw = entry.path().map_err(|e| KalypsoError::Invalid(format!("refused the copy: a bad name: {e}")))?.into_owned();
        let Some(path) = inside(&raw) else { return bad(format!("{} points outside /work", raw.display())) };
        if path.as_os_str().is_empty() {
            continue;
        }
        if !picked.iter().any(|p| path.starts_with(p)) {
            return bad(format!("{} wasn't picked", path.display()));
        }
        match entry.header().entry_type() {
            tar::EntryType::Regular | tar::EntryType::Directory => {}
            tar::EntryType::Symlink => {
                let target = entry.link_name().ok().flatten().map(|t| t.into_owned()).unwrap_or_default();
                if !link_inside(&path, &target) {
                    return bad(format!("{} links outside /work", path.display()));
                }
            }
            other => return bad(format!("{} is a {other:?}, not a file", path.display())),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn archive(entries: &[(&str, tar::EntryType, &str)]) -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        for (path, kind, link) in entries {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(*kind);
            h.set_size(0);
            h.set_mode(0o644);
            if !link.is_empty() {
                h.set_link_name(link).unwrap();
            }
            // Raw names, so "../x" and "/etc/x" can be written as an attacker would.
            let name = h.as_old_mut().name.as_mut();
            name[..path.len()].copy_from_slice(path.as_bytes());
            h.set_cksum();
            b.append(&h, std::io::empty()).unwrap();
        }
        b.into_inner().unwrap()
    }

    #[test]
    fn picked_files_pass_and_anything_reaching_outside_work_is_refused() {
        use tar::EntryType::{Directory, Link, Regular, Symlink};
        let picked = ["./src/a.rs".to_string(), "docs".to_string()];
        assert!(check(&archive(&[("./src/a.rs", Regular, ""), ("docs/", Directory, ""), ("docs/x.md", Regular, "")]), &picked).is_ok());
        assert!(check(&archive(&[("docs/up", Symlink, "../docs/x.md")]), &picked).is_ok(), "a link that stays inside");

        for (entries, why) in [
            (vec![("src/b.rs", Regular, "")], "not picked"),
            (vec![("../etc/passwd", Regular, "")], "parent dir"),
            (vec![("/home/agent/.bashrc", Regular, "")], "absolute"),
            (vec![("docs/home", Symlink, "/home/agent")], "absolute link"),
            (vec![("docs/up", Symlink, "../../.ssh")], "link escapes"),
            (vec![("docs/hard", Link, "/etc/passwd")], "hard link"),
        ] {
            assert!(check(&archive(&entries), &picked).is_err(), "{why}");
        }
    }
}
