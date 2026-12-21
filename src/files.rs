//! Workspace paths are relative to the canonical root. Never follow a link
//! introduced after the tree was scanned or save over an externally edited file.
pub mod search;
use anyhow::{Context, Result, ensure};
use ignore::WalkBuilder;
use std::{
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

const LIMIT: usize = 1024 * 1024;

pub struct Entry {
    pub path: PathBuf,
    pub folder: bool,
}

pub fn scan(root: &Path) -> Result<(Vec<Entry>, bool)> {
    let mut entries = Vec::new();
    let mut incomplete = false;
    let walk = WalkBuilder::new(root)
        .hidden(false)
        .follow_links(false)
        .max_depth(Some(32))
        .require_git(false)
        .sort_by_file_path(|a, b| a.cmp(b))
        .filter_entry(|e| {
            e.depth() == 0
                || !matches!(
                    e.file_name().to_str(),
                    Some(".git" | "target" | "node_modules" | ".tele_bot_uploads")
                )
        })
        .build();
    for item in walk {
        let Ok(entry) = item else {
            incomplete = true;
            continue;
        };
        if entry.depth() == 0 {
            continue;
        }
        let Some(kind) = entry.file_type() else {
            continue;
        };
        if !(kind.is_file() || kind.is_dir()) {
            continue;
        }
        let path = entry.path().strip_prefix(root)?;
        if path.to_str().is_none() {
            incomplete = true;
            continue;
        }
        if entries.len() >= 6000 {
            incomplete = true;
            break;
        }
        if entry.depth() == 32 && kind.is_dir() {
            incomplete = true;
        }
        entries.push(Entry {
            path: path.to_owned(),
            folder: kind.is_dir(),
        });
    }
    Ok((entries, incomplete))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Document {
    pub path: PathBuf,
    pub original: String,
    crlf: bool,
}
pub(crate) fn check_name(name: &std::ffi::OsStr) -> Result<()> {
    let name = name.to_str().context("文件名需要 UTF-8")?;
    ensure!(
        !name
            .trim_end_matches([' ', '.'])
            .eq_ignore_ascii_case(".git")
            && !name.contains(':')
            && !name.chars().any(char::is_control),
        "不支持此文件名或 Git 管理目录"
    );
    Ok(())
}

fn destination(root: &Path, path: &Path) -> Result<PathBuf> {
    ensure!(root.canonicalize()? == root, "工作区位置已改变，请重新打开");
    let mut full = root.to_owned();
    let mut parts = path.components().peekable();
    ensure!(parts.peek().is_some(), "请输入工作区相对路径");
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            anyhow::bail!("请输入工作区内的相对路径")
        };
        check_name(name)?;
        full.push(name);
        if parts.peek().is_some() {
            let meta = full.symlink_metadata().context("请先创建上级目录")?;
            ensure!(
                meta.is_dir() && !meta.is_symlink() && full.canonicalize()?.starts_with(root),
                "不跟随链接或访问工作区以外的目录"
            );
        }
    }
    ensure!(
        full.symlink_metadata().is_err(),
        "目标已存在，请使用其他名称"
    );
    Ok(full)
}

pub fn create_folder(root: &Path, path: &Path) -> Result<()> {
    fs::create_dir(destination(root, path)?)?;
    Ok(())
}

pub fn create_file(root: &Path, path: &Path, text: &str) -> Result<()> {
    ensure!(
        text.len() <= LIMIT && !text.contains('\0'),
        "内容超过 1 MiB 或含有空字节"
    );
    let full = destination(root, path)?;
    let mut tmp = tempfile::NamedTempFile::new_in(full.parent().context("没有父目录")?)?;
    tmp.write_all(text.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(full)?;
    Ok(())
}

pub(crate) fn resolve(root: &Path, path: &Path) -> Result<PathBuf> {
    resolve_entry(root, path, false)
}
fn resolve_entry(root: &Path, path: &Path, allow_folder: bool) -> Result<PathBuf> {
    let mut full = root.to_owned();
    ensure!(root.canonicalize()? == root, "工作区位置已改变，请重新打开");
    for part in path.components() {
        let Component::Normal(name) = part else {
            anyhow::bail!("无效的相对路径")
        };
        check_name(name)?;
        full.push(name);
        ensure!(!full.symlink_metadata()?.is_symlink(), "不跟随符号链接");
    }
    ensure!(
        (full.is_file() || (allow_folder && full.is_dir() && full != root))
            && full.canonicalize()?.starts_with(root),
        "请选择工作区内的普通文件"
    );
    Ok(full)
}

/// Insert an explicit path only. No file bytes are sent or read here.
pub fn mention(root: &Path, relative: &Path) -> Result<String> {
    resolve_entry(root, relative, true)?;
    let text = relative.to_str().context("文件名不是 UTF-8")?;
    ensure!(!text.chars().any(char::is_control), "文件名含控制字符");
    let path = text.replace(std::path::MAIN_SEPARATOR, "/");
    Ok(format!("@{}", serde_json::to_string(&path)?))
}

impl Document {
    pub fn open(root: &Path, path: &Path) -> Result<Self> {
        let full = resolve(root, path)?;
        let mut bytes = Vec::new();
        let file = fs::File::open(full)?;
        ensure!(
            file.metadata()?.len() <= LIMIT as u64,
            "仅支持 1 MiB 以内的文本文件"
        );
        file.take((LIMIT + 1) as u64).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= LIMIT, "仅支持 1 MiB 以内的文本文件");
        ensure!(!bytes.contains(&0), "无法编辑二进制文件");
        let text = String::from_utf8(bytes).context("文件不是 UTF-8 文本")?;
        let crlf = text.contains("\r\n");
        ensure!(
            !crlf || text.matches("\r\n").count() == text.matches('\n').count(),
            "暂不编辑混合换行格式的文件"
        );
        let original = if crlf {
            text.replace("\r\n", "\n")
        } else {
            text
        };
        Ok(Self {
            path: path.into(),
            original,
            crlf,
        })
    }
    pub fn rename(&mut self, root: &Path, path: &Path) -> Result<()> {
        let source = resolve(root, &self.path)?;
        let current = Self::open(root, &self.path)?;
        ensure!(
            current.original == self.original && current.crlf == self.crlf,
            "磁盘文件已改变，请重新载入后再改名"
        );
        let target = destination(root, path)?;
        // Never use a replacing rename. Both names refer to the same file until unlink succeeds.
        fs::hard_link(&source, &target).context("无法改名，目标已存在或文件系统不支持硬链接")?;
        fs::remove_file(source).context("已创建新名称，旧名称仍保留，请刷新核对")?;
        self.path = path.to_owned();
        Ok(())
    }
    pub fn save_as(&self, root: &Path, path: &Path, value: &str) -> Result<()> {
        if self.crlf {
            create_file(root, path, &value.replace('\n', "\r\n"))
        } else {
            create_file(root, path, value)
        }
    }
    pub fn save(&mut self, root: &Path, value: &str) -> Result<()> {
        let full = resolve(root, &self.path)?;
        let perms = full.metadata()?.permissions();
        ensure!(!perms.readonly(), "文件为只读");
        let mut draft = tempfile::NamedTempFile::new_in(full.parent().context("没有父目录")?)?;
        let text = if self.crlf {
            value.replace('\n', "\r\n")
        } else {
            value.into()
        };
        ensure!(
            text.len() <= LIMIT && !text.contains('\0'),
            "内容超过 1 MiB 或含有空字节"
        );
        draft.write_all(text.as_bytes())?;
        draft.as_file().set_permissions(perms)?;
        draft.as_file().sync_all()?;
        let current = Self::open(root, &self.path)?;
        ensure!(
            current.original == self.original && current.crlf == self.crlf,
            "磁盘文件已被修改，保存已阻止。请先复制你的修改，再重新载入。"
        );
        draft.persist(full)?;
        self.original = value.into();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn file_operations_never_overwrite_or_leave_the_workspace() {
        use super::*;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        create_folder(&root, Path::new("src")).unwrap();
        let file = Path::new("src/one.txt");
        create_file(&root, file, "one\r\n").unwrap();
        assert!(create_file(&root, file, "two").is_err());
        for bad in [
            "../x",
            ".git/config",
            "src/../x",
            "/tmp/escape",
            "missing/test",
        ] {
            assert!(create_file(&root, Path::new(bad), "").is_err());
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("src"), root.join("link")).unwrap();
            assert!(create_file(&root, Path::new("link/file"), "").is_err());
        }
        let mut doc = Document::open(&root, file).unwrap();
        let copy = Path::new("copy.txt");
        doc.save_as(&root, copy, "draft\n").unwrap();
        assert_eq!(fs::read(root.join(copy)).unwrap(), b"draft\r\n");
        assert!(doc.rename(&root, copy).is_err());
        doc.rename(&root, Path::new("new.txt")).unwrap();
        assert!(!root.join(file).exists());
        assert_eq!(fs::read(root.join(&doc.path)).unwrap(), b"one\r\n");
        fs::write(root.join(&doc.path), "external").unwrap();
        assert!(doc.rename(&root, file).is_err());
    }

    #[test]
    fn references_reject_escape_and_never_embed_data() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        std::fs::write(root.join("示 例.rs"), "not shared").unwrap();
        assert_eq!(
            super::mention(&root, std::path::Path::new("示 例.rs")).unwrap(),
            r#"@"示 例.rs""#
        );
        assert!(super::mention(&root, std::path::Path::new("../outside")).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("示 例.rs"), root.join("link")).unwrap();
            assert!(super::mention(&root, std::path::Path::new("link")).is_err());
        }
    }
    use super::*;
    #[test]
    fn respects_ignores_and_detects_conflicts() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::write(root.join(".gitignore"), "cache/\n").unwrap();
        fs::create_dir(root.join("cache")).unwrap();
        fs::write(root.join("cache/hidden"), "hidden").unwrap();
        let path = Path::new("test.rs");
        fs::write(root.join(path), "// before\r\n").unwrap();
        assert!(
            !scan(&root)
                .unwrap()
                .0
                .iter()
                .any(|e| e.path.starts_with("cache"))
        );
        let mut doc = Document::open(&root, path).unwrap();
        doc.save(&root, "// changed\n").unwrap();
        assert_eq!(fs::read(root.join(path)).unwrap(), b"// changed\r\n");
        fs::write(root.join(path), "external").unwrap();
        assert!(doc.save(&root, "overwrite").is_err());
        assert_eq!(fs::read(root.join(path)).unwrap(), b"external");
        assert!(Document::open(&root, Path::new("../other")).is_err());
        fs::write(root.join(path), b"a\0b").unwrap();
        assert!(Document::open(&root, path).is_err());
        #[cfg(unix)]
        {
            let link = root.join("alias");
            std::os::unix::fs::symlink(root.join(path), &link).unwrap();
            assert!(resolve(&root, Path::new("alias")).is_err());
        }
    }
}
