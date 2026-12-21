//! Recognize only ForgeDesk's explicit, JSON-quoted workspace references.
//! Reading a conversation never resolves paths or invokes Git.
use super::*;
use changes::Group;
use gpui_kit::component::diff::{DiffLineRange, DiffSide};
use std::sync::LazyLock;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Reference {
    pub path: String,
    pub lines: Option<(usize, usize)>,
    pub group: Option<Group>,
    deleted: bool,
    diff: Option<DiffLineRange>,
}

impl Reference {
    pub(super) fn patch_range(&self, group: Group) -> Option<DiffLineRange> {
        // Ordinary editor references only describe the working tree, never the index.
        match self.group {
            Some(expected) if expected == group => self.diff.clone(),
            None if group == Group::Working => {
                let (start, end) = self.lines?;
                Some(DiffLineRange::new(
                    self.path.clone(),
                    DiffSide::Modified,
                    start,
                    end,
                ))
            }
            _ => None,
        }
    }
}

const LIMIT: usize = 6;

fn references(input: &str, output: &str) -> Vec<Reference> {
    static TOKEN: LazyLock<regex::Regex> = LazyLock::new(|| {
        let quoted = r#""(?:[^"\\\r\n]|\\.)*""#;
        regex::Regex::new(&format!(
            r"(?:\[(已暂存|未暂存|未跟踪)\] (?:@{quoted} (?:重命名为|复制为) )?)?@({quoted})(?:(（已删除）)| 第 ([0-9]+)(?:–([0-9]+))? 行)?"
        )).unwrap()
    });
    let mut out = Vec::new();
    for text in [input, output] {
        if !text.contains("@\"") {
            continue;
        }
        for cap in TOKEN.captures_iter(text) {
            let Ok(path) = serde_json::from_str::<String>(&cap[2]) else {
                continue;
            };
            if path.len() > 4096
                || !review::safe_path(&path)
                || path.split('/').any(|part| {
                    part.is_empty() || part == "." || files::check_name(part.as_ref()).is_err()
                })
            {
                continue;
            }
            let group = cap.get(1).map(|g| match g.as_str() {
                "已暂存" => Group::Staged,
                "未暂存" => Group::Working,
                _ => Group::Untracked,
            });
            // Diff positions can refer to HEAD or the index, never assume they
            // correspond to lines in the current editor buffer.
            let lines = (|| {
                if group.is_some() {
                    return None;
                }
                let start = cap.get(4)?.as_str().parse::<usize>().ok()?;
                let end = match cap.get(5) {
                    Some(n) => n.as_str().parse().ok()?,
                    None => start,
                };
                (start > 0 && end >= start).then_some((start, end))
            })();
            let suffix = &text[cap.get(0).unwrap().end()..];
            let diff = group.and_then(|g| review::parse_range(g, &path, suffix));
            let item = Reference {
                diff,
                path,
                lines,
                group,
                deleted: cap.get(3).is_some() && group.is_some(),
            };
            if !out.contains(&item) {
                out.push(item);
                if out.len() == LIMIT {
                    return out;
                }
            }
        }
    }
    out
}

impl Reading {
    pub(crate) fn index_references(turns: &[turnforge::Turn]) -> Vec<Vec<Reference>> {
        turns
            .iter()
            .map(|turn| references(&turn.input, &turn.output))
            .collect()
    }
}

impl Desk {
    pub(super) fn reference_rows(&self, ix: usize, desk: Entity<Self>) -> impl IntoElement {
        let refs = self.reading.references.get(ix).into_iter().flatten();
        v_flex().gap_1().children(refs.enumerate().map(|(n, item)| {
            let mut label = item.path.clone();
            if let Some((start, end)) = item.lines {
                label.push_str(&format!(" · 第 {start}"));
                if start != end {
                    label.push_str(&format!("–{end}"));
                }
                label.push_str(" 行");
            }
            let handle = desk.clone();
            if let (Some(group), Some(range)) = (item.group, &item.diff) {
                label.push_str(" · ");
                label.push_str(&review::range_label(group, range));
            }
            let target = item.clone();
            h_flex()
                .w_full()
                .gap_2()
                .px_2()
                .rounded_md()
                .bg(rgb(palette().sidebar))
                .child(icon(I::FileText, palette().muted, 14.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.))
                        .child(label),
                )
                .when(!item.deleted, |el| {
                    let path = PathBuf::from(&item.path);
                    let lines = item.lines;
                    el.child(
                        Button::new(("chat-file", ix * LIMIT + n))
                            .small()
                            .ghost()
                            .label("打开文件")
                            .tooltip(format!("在编辑器打开 {}", item.path))
                            .on_click(move |_, _, cx| {
                                handle.update(cx, |s, cx| {
                                    s.show_project(Some((path.clone(), lines)), false, cx);
                                })
                            }),
                    )
                })
                .when(item.group != Some(Group::Untracked), |el| {
                    let handle = desk.clone();
                    let action = match item.group {
                        Some(Group::Staged) => "已暂存 Diff",
                        Some(Group::Working) => "未暂存 Diff",
                        _ => "查看 Diff",
                    };
                    el.child(
                        Button::new(("chat-diff", ix * LIMIT + n))
                            .small()
                            .ghost()
                            .label(action)
                            .disabled(self.job.is_some() || self.loading_changes)
                            .tooltip(format!("查看 {} 当前的 Git 变更", item.path))
                            .on_click(move |_, _, cx| {
                                handle
                                    .update(cx, |s, cx| s.preview_target(Some(target.clone()), cx))
                            }),
                    )
                })
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::{Group, LIMIT, references};
    #[test]
    fn chat_references_round_trip_and_distinguish_diff_sides() {
        let input = r#"@"src/文 件.rs" 第 2–4 行
- [已暂存] @"old.rs" 重命名为 @"src/new.rs" · HEAD第 9 行
- [未暂存] @"gone"（已删除）
- [未跟踪] @"new note.txt""#;
        let items = references(input, r#"@"src/文 件.rs" 第 2–4 行 @"x\"y" 第 7 行"#);
        assert_eq!(items.len(), 5);
        assert_eq!(items[0].lines, Some((2, 4)));
        assert_eq!(items[1].path, "src/new.rs");
        assert!(items[1].group == Some(Group::Staged) && items[1].lines.is_none());
        assert!(items[2].deleted && items[2].group == Some(Group::Working));
        assert!(items[3].group == Some(Group::Untracked));
        assert_eq!(items[4].path, "x\"y");
        assert_eq!(items[4].lines, Some((7, 7)));
    }

    #[test]
    fn review_positions_remain_distinct_and_never_become_editor_lines() {
        use gpui_kit::component::diff::DiffSide::{Modified, Original};
        let text = r#"- [未暂存] @"src/目录.rs" · 工作区第 108–110 行 first
- [未暂存] @"src/目录.rs" · 暂存区第 108 行 second
- [已暂存] @"src/目录.rs" · HEAD第 9 行 ↔ 暂存区第 3 行 third
- [已暂存] @"gone"（已删除） · HEAD第 1 行"#;
        let items = references(text, text);
        assert_eq!(items.len(), 4);
        assert!(items.iter().all(|item| item.lines.is_none()));
        assert!(items[3].deleted);
        for (item, (group, side, start, end_side, end)) in items.iter().zip([
            (Group::Working, Modified, 108, Modified, 110),
            (Group::Working, Original, 108, Original, 108),
            (Group::Staged, Original, 9, Modified, 3),
            (Group::Staged, Original, 1, Original, 1),
        ]) {
            let range = item.patch_range(group).unwrap();
            assert_eq!(range.path().as_str(), item.path);
            assert_eq!(
                (range.side(), range.start(), range.end_side(), range.end()),
                (side, start, end_side, end)
            );
        }
        assert!(items[0].patch_range(Group::Staged).is_none());
        assert!(items[2].patch_range(Group::Working).is_none());
    }

    #[test]
    fn invalid_or_mismatched_review_locations_only_open_the_file() {
        for spec in [
            "HEAD第 9 行",
            "工作区第 0 行",
            "工作区第 4–3 行",
            "工作区第 3 行 ↔ HEAD第 4 行",
            "工作区第 2 行 ↔ 暂存区第 0 行",
            "工作区第 18446744073709551616 行",
            "暂存区第 3 行 ↔ 未知第 7 行",
        ] {
            let refs = references(&format!(r#"[未暂存] @"x.rs" · {spec}"#), "");
            assert_eq!(refs.len(), 1);
            assert!(
                refs[0].lines.is_none() && refs[0].patch_range(Group::Working).is_none(),
                "{spec}"
            );
        }
    }

    #[test]
    fn plain_editor_position_is_only_valid_on_the_working_tree_side() {
        let refs = references(r#"@"x.rs" 第 18–23 行"#, "");
        let range = refs[0].patch_range(Group::Working).unwrap();
        assert_eq!(range.side(), gpui_kit::component::diff::DiffSide::Modified);
        assert_eq!((range.start(), range.end()), (18, 23));
        assert!(refs[0].patch_range(Group::Staged).is_none());
    }

    #[test]
    fn references_reject_escapes_urls_and_control_characters_and_limit_rows() {
        assert!(references(r#"@"/abs" @"a/../b" @".git/config" @"C:/dir" @"a\nb" @"a//b" @"https://x" [x](file:///s)"#, "").is_empty());
        let text = (0..50).map(|i| format!("@\"p{i}\" ")).collect::<String>();
        assert_eq!(references("", &text).len(), LIMIT);
    }
}
