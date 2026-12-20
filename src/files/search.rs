//! Local, single-line literal search over the same paths and text as the editor.
use super::{Document, LIMIT};
use regex::RegexBuilder;
use std::{
    ops::Range,
    path::{Path, PathBuf},
};

const MAX_ROWS: usize = 300;
const MAX_QUERY: usize = 256;

#[derive(Default)]
pub struct Results {
    pub rows: Vec<Hit>,
    pub files: usize,
    pub skipped: usize,
    pub truncated: bool,
}

pub struct Hit {
    pub path: PathBuf,
    pub line: usize,
    pub preview: String,
    pub highlight: Range<usize>,
    offset: Range<usize>,
}

impl Hit {
    // The file or its open buffer may have changed since the background scan.
    pub fn selection(&self, text: &str) -> Option<Range<usize>> {
        let found = text.get(self.offset.clone())?;
        (found == &self.preview[self.highlight.clone()]
            && text[..self.offset.start].matches('\n').count() + 1 == self.line)
            .then(|| self.offset.clone())
    }
}

pub fn run(
    root: &Path,
    paths: impl IntoIterator<Item = PathBuf>,
    query: &str,
    exact_case: bool,
    buffer: impl Fn(&Path) -> Option<String>,
    cancelled: impl Fn() -> bool,
) -> anyhow::Result<Results> {
    anyhow::ensure!(
        !query.is_empty() && !query.contains(['\n', '\r']) && query.len() <= MAX_QUERY,
        "请输入单行搜索内容，最长 {MAX_QUERY} 字节"
    );
    let pattern = RegexBuilder::new(&regex::escape(query))
        .case_insensitive(!exact_case)
        .build()?;
    let mut out = Results::default();
    for path in paths {
        if cancelled() {
            break;
        }
        let Some(text) = buffer(&path)
            .or_else(|| Document::open(root, &path).ok().map(|d| d.original))
            .filter(|s| s.len() <= LIMIT)
        else {
            out.skipped += 1;
            continue;
        };
        let mut from = 0;
        let mut line = 1;
        while let Some(found) = pattern.find_at(&text, from) {
            if out.rows.len() == MAX_ROWS {
                out.truncated = true;
                return Ok(out);
            }
            if from == 0 {
                out.files += 1;
            }
            let before = &text[from..found.start()];
            line += before.matches('\n').count();
            let prefix = before.rsplit('\n').next().unwrap().trim_start();
            let prefix = &prefix[prefix.ceil_char_boundary(prefix.len().saturating_sub(22))..];
            let after = &text[found.end()..];
            let suffix = after.split('\n').next().unwrap();
            let end = suffix.floor_char_boundary(suffix.len().min(100));
            let preview = format!("{prefix}{}{}", found.as_str(), &suffix[..end]);
            out.rows.push(Hit {
                path: path.clone(),
                line,
                highlight: prefix.len()..prefix.len() + found.len(),
                preview,
                offset: found.range(),
            });
            if suffix.len() == after.len() {
                break;
            }
            from = found.end() + suffix.len() + 1;
            line += 1;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn unicode_literals_and_byte_ranges_survive_crlf_and_long_lines() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let path = PathBuf::from("示例.txt");
        let text = format!("x\r\n\r\n{}Ä[.] Ä[.]\r\nä[.]\r\nÄx\r\n", "你好".repeat(300));
        fs::write(root.join(&path), &text).unwrap();
        let find =
            |exact| run(&root, vec![path.clone()], "ä[.]", exact, |_| None, || false).unwrap();
        let results = find(false);
        assert_eq!(results.files, 1);
        assert_eq!(
            results.rows.iter().map(|r| r.line).collect::<Vec<_>>(),
            [3, 4]
        );
        let hit = &results.rows[0];
        assert!(hit.preview.len() < 50);
        let normalized = text.replace("\r\n", "\n");
        assert_eq!(&normalized[hit.selection(&normalized).unwrap()], "Ä[.]");
        assert!(hit.selection("changed").is_none());
        assert!(hit.selection(&normalized.replace("Ä", "A")).is_none());
        assert_eq!(find(true).rows[0].line, 4);
    }

    #[test]
    fn buffers_override_disk_and_search_is_bounded_and_cancellable() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::write(root.join("a"), "disk").unwrap();
        let search = |q: &str, stop| {
            run(
                &root,
                vec!["a".into()],
                q,
                false,
                |_| Some("draft\n".repeat(MAX_ROWS + 1)),
                || stop,
            )
            .unwrap()
        };
        assert!(search("disk", false).rows.is_empty());
        assert!(search("draft", true).rows.is_empty());
        let result = search("draft", false);
        assert!(result.truncated);
        assert_eq!(result.rows.len(), MAX_ROWS);
    }

    #[test]
    fn search_respects_tree_exclusions_and_editor_file_rules() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::write(root.join(".gitignore"), "private\n").unwrap();
        fs::write(root.join("private"), "needle").unwrap();
        fs::write(root.join("binary"), "needle\0").unwrap();
        fs::write(root.join("ok"), "needle").unwrap();
        let mut paths: Vec<_> = super::super::scan(&root)
            .unwrap()
            .0
            .into_iter()
            .filter(|e| !e.folder)
            .map(|e| e.path)
            .collect();
        paths.push("../outside".into());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("private"), root.join("link")).unwrap();
            paths.push("link".into());
        }
        let results = run(&root, paths, "needle", false, |_| None, || false).unwrap();
        assert_eq!(results.rows.len(), 1);
        assert_eq!(results.rows[0].path, Path::new("ok"));
        assert!(results.skipped >= 2);
    }
}
