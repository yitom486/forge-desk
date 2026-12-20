use super::*;

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) enum Disk {
    #[default]
    Same,
    Changed,
    Unavailable,
}
impl Disk {
    fn read(root: &Path, file: &Document) -> Self {
        match Document::open(root, &file.path) {
            Ok(current) if &current == file => Self::Same,
            Ok(_) => Self::Changed,
            Err(_) => Self::Unavailable,
        }
    }
    pub(super) fn warning(self, dirty: bool) -> Option<&'static str> {
        match (self, dirty) {
            (Self::Same, _) => None,
            (Self::Changed, false) => Some("磁盘文件已更新。核对差异后可点击「重新载入」。"),
            (Self::Changed, true) => {
                Some("磁盘和编辑器都有修改，已阻止覆盖。可分屏对照，另存为副本后再重新载入。")
            }
            (Self::Unavailable, false) => Some("文件已移除或无法读取，仍显示上次打开的内容。"),
            (Self::Unavailable, true) => Some("文件已移除或无法读取，请另存为副本保留修改。"),
        }
    }
}

impl Project {
    pub(super) fn monitor(w: &mut Window, cx: &mut Context<Self>) {
        cx.observe_window_activation(w, |s, w, cx| {
            if w.is_window_active() {
                s.check_disk(true, cx);
            }
        })
        .detach();
        cx.observe_global::<Finished>(|s, cx| {
            let root = &cx.global::<Finished>().root;
            if s.root.starts_with(root) || root.starts_with(&s.root) {
                s.check_disk(true, cx);
                if !s.scanning {
                    s.refresh(cx);
                }
            }
        })
        .detach();
        // Only poll the foreground document. Activation and completed tasks
        // check all open tabs even when the last write kept its size or mtime.
        cx.spawn_in(w, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                if this
                    .update_in(cx, |s, w, cx| {
                        if w.is_window_active() {
                            s.check_disk(false, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn check_disk(&mut self, all: bool, cx: &mut Context<Self>) {
        if self.checking {
            self.recheck |= all;
            return;
        }
        if self.buffers.is_empty() {
            return;
        }
        let files: Vec<_> = self
            .buffers
            .iter()
            .enumerate()
            .filter(|(i, _)| all || *i == self.active)
            .map(|(_, b)| b.file.clone())
            .collect();
        let root = self.root.clone();
        self.checking = true;
        let task = cx.background_spawn(async move {
            files
                .into_iter()
                .map(|file| {
                    let state = Disk::read(&root, &file);
                    (file, state)
                })
                .collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let results = task.await;
            let _ = this.update(cx, |s, cx| {
                s.checking = false;
                for (baseline, state) in results {
                    // Saving, renaming, or reloading replaces the baseline.
                    if let Some(b) = s
                        .buffers
                        .iter_mut()
                        .find(|b| Arc::ptr_eq(&baseline, &b.file))
                        && b.disk != state
                    {
                        b.disk = state;
                        cx.notify();
                    }
                }
                if std::mem::take(&mut s.recheck) {
                    s.check_disk(true, cx);
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::{Disk, Document};
    use std::{fs, path::Path, sync::Arc};
    #[test]
    fn detects_same_length_edits_line_endings_removal_and_return() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = Path::new("a");
        let file = root.join(path);
        fs::write(&file, "abc\n").unwrap();
        let mut base = Arc::new(Document::open(&root, path).unwrap());
        for (text, expected) in [
            ("xyz\n", Disk::Changed),
            ("abc\r\n", Disk::Changed),
            ("abc\n", Disk::Same),
        ] {
            fs::write(&file, text).unwrap();
            assert_eq!(Disk::read(&root, &base), expected);
        }
        fs::remove_file(&file).unwrap();
        assert_eq!(Disk::read(&root, &base), Disk::Unavailable);
        fs::write(&file, "abc\n").unwrap();
        let pending = base.clone();
        Arc::make_mut(&mut base).save(&root, "saved").unwrap();
        assert!(!Arc::ptr_eq(&pending, &base));
        assert_eq!(Disk::read(&root, &pending), Disk::Changed);
        assert_eq!(Disk::read(&root, &base), Disk::Same);
    }
}
