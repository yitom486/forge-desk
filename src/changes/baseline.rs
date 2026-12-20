//! A user-pinned, window-local record of Git previews. Never use these
//! fingerprints for staging, committing, or attributing edits to a tool.
use super::{Body, Group, Section};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

type Fingerprint = [u8; 32];

// Git prefixes every hunk line. A column-zero file header therefore cannot
// be supplied by source text. Include headers, hunk positions and final LF.
pub(super) fn fingerprints(text: &str) -> Vec<Fingerprint> {
    if !text.starts_with("diff --git ") || text.contains(char::REPLACEMENT_CHARACTER) {
        return vec![];
    }
    let mut start = 0;
    text.match_indices("\ndiff --git ")
        .map(|(i, _)| i + 1)
        .chain(std::iter::once(text.len()))
        .map(|end| {
            let digest = Sha256::digest(&text.as_bytes()[start..end]).into();
            start = end;
            digest
        })
        .collect()
}

type Key = (Group, String);
pub struct Baseline(BTreeMap<Key, Option<Fingerprint>>);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Change {
    Entered,
    Changed,
    Left,
    PathOnly,
    Same,
}

impl Change {
    pub fn different(self) -> bool {
        matches!(self, Self::Entered | Self::Changed | Self::Left)
    }
}

pub struct Row {
    pub group: Group,
    pub path: String,
    pub change: Change,
}

impl Baseline {
    pub fn capture(sections: &[Section]) -> Option<Self> {
        let mut map = BTreeMap::new();
        for section in sections {
            if section.truncated {
                return None;
            }
            let mut insert = |path: &str, hash| {
                if path.is_empty()
                    || path.contains(char::REPLACEMENT_CHARACTER)
                    || path.chars().any(char::is_control)
                {
                    return None;
                }
                map.insert((section.group, path.to_owned()), hash)
                    .is_none()
                    .then_some(())
            };
            match &section.content {
                Body::Files(files)
                    if section.fingerprint.is_some() && section.hashes.len() == files.len() =>
                {
                    for (f, hash) in files.iter().zip(&section.hashes) {
                        if f.is_truncated() {
                            return None;
                        }
                        insert(f.path(), (!f.is_binary()).then_some(*hash))?;
                    }
                }
                Body::Text(_) if section.group == Group::Untracked => {
                    for path in &section.untracked {
                        insert(path, None)?;
                    }
                }
                _ => return None,
            }
        }
        Some(Self(map))
    }

    pub fn compare(&self, current: &Self) -> Vec<Row> {
        let mut rows = vec![];
        for (key, now) in &current.0 {
            let change = match (self.0.get(key), now) {
                (None, _) => Change::Entered,
                (Some(Some(old)), Some(new)) if old == new => Change::Same,
                (Some(Some(_)), Some(_)) => Change::Changed,
                _ => Change::PathOnly,
            };
            rows.push(Row {
                group: key.0,
                path: key.1.clone(),
                change,
            });
        }
        for key in self.0.keys().filter(|k| !current.0.contains_key(k)) {
            rows.push(Row {
                group: key.0,
                path: key.1.clone(),
                change: Change::Left,
            });
        }
        // The filter shows the first contiguous run of definite changes.
        rows.sort_by_key(|r| (!r.change.different(), r.change));
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::changes::{Output, push_patch, read};
    use crate::tests::fixture_command;
    use std::fs;

    #[test]
    fn comparison_rejects_incomplete_or_unverified_patches() {
        let text = "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-before\n+diff --git a/other b/other\n";
        assert_eq!(fingerprints(text).len(), 1);
        let mut sections = vec![];
        push_patch(
            &mut sections,
            Group::Working,
            "工作区",
            Output {
                text: text.into(),
                truncated: false,
            },
            None,
        )
        .unwrap();
        assert!(Baseline::capture(&sections).is_none());
        sections[0].fingerprint = Some([0; 32]);
        assert!(Baseline::capture(&sections).is_some());
        sections[0].truncated = true;
        assert!(Baseline::capture(&sections).is_none());
        assert!(fingerprints(&format!("{text}�")).is_empty());
    }

    #[test]
    fn binary_changes_never_claim_identical_contents() {
        let mut sections = vec![];
        let text = "diff --git a/img b/img\nBinary files a/img and b/img differ\n";
        push_patch(
            &mut sections,
            Group::Staged,
            "已暂存",
            Output {
                text: text.into(),
                truncated: false,
            },
            Some([0; 32]),
        )
        .unwrap();
        let base = Baseline::capture(&sections).unwrap();
        let rows = base.compare(&base);
        assert_eq!(rows[0].change, Change::PathOnly);
        assert!(!rows[0].change.different());
    }

    #[test]
    fn comparison_tracks_group_membership_separately_from_text_changes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = |args: &[&str]| {
            assert!(
                fixture_command("git")
                    .current_dir(root)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            )
        };
        let capture = || Baseline::capture(&read(root).unwrap()).unwrap();
        let write = |file: &str, value: &str| fs::write(root.join(file), value).unwrap();
        git(&["init", "-q"]);
        let clean = capture();
        for file in ["a", "b", "c"] {
            write(file, "original\n");
        }
        git(&["add", "a", "b", "c"]);
        write("a", "edit 1\n");
        write("b", "edit 2\n");
        write("note", "private text");
        let before = capture();
        assert_eq!(
            clean
                .compare(&before)
                .iter()
                .filter(|r| r.change == Change::Entered)
                .count(),
            6
        );
        write("a", "edit 3\n");
        write("b", "original\n");
        write("c", "edit 4\n");
        write("note", "different private text");
        let rows = before.compare(&capture());
        assert_eq!(rows.partition_point(|r| r.change.different()), 3);
        let lookup = |group, path: &str| {
            rows.iter()
                .find(|r| r.group == group && r.path == path)
                .unwrap()
                .change
        };
        assert_eq!(lookup(Group::Staged, "a"), Change::Same);
        assert_eq!(lookup(Group::Working, "a"), Change::Changed);
        assert_eq!(lookup(Group::Working, "b"), Change::Left);
        assert_eq!(lookup(Group::Working, "c"), Change::Entered);
        assert_eq!(lookup(Group::Untracked, "note"), Change::PathOnly);
        assert_eq!(
            before
                .compare(&clean)
                .iter()
                .filter(|r| r.change == Change::Left)
                .count(),
            6
        );
    }
}
