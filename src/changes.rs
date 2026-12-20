//! User-triggered local Git operations. Never submit the diff to a model.
pub mod baseline;
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command, time::timeout};

const LIMIT: usize = 128 * 1024;

fn command(program: &Path, root: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(program);
    command
        .current_dir(root)
        .args([
            "--no-optional-locks",
            "--no-pager",
            "--literal-pathspecs",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.quotePath=false",
        ])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_EXTERNAL_DIFF",
    ] {
        command.env_remove(key);
    }
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    command
}

async fn git(program: &Path, root: &Path, args: &[&str]) -> Result<Option<Output>> {
    let mut child = command(program, root, args)
        .spawn()
        .context("无法启动 Git")?;
    let mut stdout = child.stdout.take().unwrap().take((LIMIT + 1) as u64);
    let mut bytes = Vec::new();
    let result = timeout(Duration::from_secs(4), async {
        stdout.read_to_end(&mut bytes).await?;
        let truncated = bytes.len() > LIMIT;
        if truncated {
            child.kill().await?;
            bytes.truncate(LIMIT);
        } else if !child.wait().await?.success() {
            return Ok(None);
        }
        Ok(Some(Output {
            text: String::from_utf8_lossy(&bytes).into_owned(),
            truncated,
        }))
    })
    .await;
    match result {
        Ok(r) => r,
        Err(_) => {
            let _ = child.kill().await;
            bail!("读取 Git 变更超时")
        }
    }
}

struct Output {
    text: String,
    truncated: bool,
}
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    Staged,
    Working,
    Untracked,
}

pub struct Section {
    hashes: Vec<[u8; 32]>,
    pub group: Group,
    pub fingerprint: Option<[u8; 32]>,
    pub untracked: Vec<String>,
    pub name: &'static str,
    pub content: Body,
    pub truncated: bool,
}
pub enum Body {
    Files(Vec<gpui_kit::component::diff::DiffFile>),
    Text(String),
}
fn push_patch(
    result: &mut Vec<Section>,
    group: Group,
    name: &'static str,
    output: Output,
    fingerprint: Option<[u8; 32]>,
) -> Result<()> {
    use gpui_kit::component::diff::{DiffFile, DiffParseOptions};
    let Output { text, truncated } = output;
    if text.is_empty() {
        return Ok(());
    }
    ensure!(!text.contains('\0'), "无法预览二进制内容");
    let hashes = baseline::fingerprints(&text);
    let content =
        match DiffFile::parse_with(&text, DiffParseOptions::new().truncated_hunks(truncated)) {
            Ok(files) if !files.is_empty() => Body::Files(files),
            _ => Body::Text(format!("此补丁无法结构化显示，以下为原始内容。\n\n{text}")),
        };
    result.push(Section {
        hashes,
        group,
        fingerprint,
        untracked: Vec::new(),
        name,
        content,
        truncated,
    });
    Ok(())
}
// Never run a git supplied by the project through a relative or empty PATH entry.
fn git_program(paths: &std::ffi::OsStr) -> Option<std::path::PathBuf> {
    let dirs = std::env::split_paths(paths).filter(|p| p.is_absolute());
    let search = std::env::join_paths(dirs).ok()?;
    if search.is_empty() {
        return None;
    }
    which::which_in_global("git", Some(search))
        .ok()?
        .find(|p| p.is_absolute())
}

async fn index_id(program: &Path, root: &Path) -> Result<[u8; 32]> {
    let mut hash = Sha256::new();
    for args in [
        &["symbolic-ref", "-q", "HEAD"][..],
        &["rev-parse", "--verify", "HEAD"],
        &[
            "diff",
            "--cached",
            "--raw",
            "-z",
            "--no-abbrev",
            "--no-renames",
            "--ignore-submodules=none",
            "--no-ext-diff",
            "--no-textconv",
        ],
    ] {
        if let Some(out) = git(program, root, args).await? {
            ensure!(
                !out.truncated && !out.text.contains(char::REPLACEMENT_CHARACTER),
                "暂存清单过长或路径编码不支持"
            );
            if args[0] == "diff" {
                ensure!(!out.text.is_empty(), "没有暂存内容");
                ensure!(
                    !out.text
                        .split('\0')
                        .step_by(2)
                        .any(|header| header.starts_with(":160000 ")
                            || header.split_ascii_whitespace().nth(1) == Some("160000")
                            || header.ends_with(" U")),
                    "子模块或冲突请在终端处理"
                );
            }
            hash.update(out.text.as_bytes());
        } else {
            ensure!(args[0] != "diff", "无法核对暂存清单");
        }
        hash.update([0]);
    }
    Ok(hash.finalize().into())
}

fn executable() -> Result<std::path::PathBuf> {
    std::env::var_os("PATH")
        .and_then(|p| git_program(&p))
        .context("未找到 Git，请检查 PATH。")
}

// Match parsed paths against Git's NUL-delimited names. A lossy or partial
// patch may still be displayed, but must never be used to select files for writes.
async fn verify_paths(program: &Path, root: &Path, section: &Section) -> Result<bool> {
    use gpui_kit::component::diff::DiffFileStatus;
    let Body::Files(files) = &section.content else {
        return Ok(false);
    };
    let mut parsed = Vec::new();
    for file in files {
        if file.is_truncated() || file.status() == DiffFileStatus::Conflicted {
            return Ok(false);
        }
        parsed.push(file.path().as_str());
        if file.status() == DiffFileStatus::Renamed
            && let Some(old) = file.original_path()
        {
            parsed.push(old.as_str());
        }
    }
    let mut args = vec![
        "diff",
        "--name-only",
        "-z",
        "--relative",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
        "--ignore-submodules=all",
    ];
    if section.group == Group::Staged {
        args.push("--cached");
    }
    args.extend(["--", "."]);
    let Some(out) = git(program, root, &args).await? else {
        return Ok(false);
    };
    if out.truncated || out.text.contains(char::REPLACEMENT_CHARACTER) {
        return Ok(false);
    }
    let mut actual = out.text.split_terminator('\0').collect::<Vec<_>>();
    actual.sort_unstable();
    parsed.sort_unstable();
    Ok(actual == parsed)
}

pub fn read(root: &Path) -> Result<Vec<Section>> {
    let program = executable()?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let run = |args| git(&program, root, args);
            let files = run(&[
                "ls-files",
                "-z",
                "--others",
                "--exclude-standard",
                "--",
                ".",
            ])
            .await?
            .context("无法读取 Git 工作区，请确认目录属于受信任的仓库。")?;
            let mut flags = vec![
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--relative",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "--ignore-submodules=all",
                "--full-index",
            ];
            let mut result = Vec::new();
            // Keep the index visible even when a working edit cancels a staged change.
            let mut cached = flags.clone();
            cached.extend(["--cached", "--", "."]);
            flags.extend(["--", "."]);
            let fingerprint = index_id(&program, root).await.ok();
            let staged = git(&program, root, &cached)
                .await?
                .context("读取暂存区失败")?;
            let working = git(&program, root, &flags)
                .await?
                .context("读取工作区失败")?;
            let working_label = if staged.text.is_empty() {
                "工作区"
            } else {
                "未暂存"
            };
            push_patch(&mut result, Group::Staged, "已暂存", staged, fingerprint)?;
            let work_id = Sha256::digest(working.text.as_bytes()).into();
            push_patch(
                &mut result,
                Group::Working,
                working_label,
                working,
                Some(work_id),
            )?;
            for section in &mut result {
                if section.truncated
                    || section.fingerprint.is_none()
                    || !verify_paths(&program, root, section).await.unwrap_or(false)
                {
                    section.fingerprint = None;
                }
            }
            if !files.text.is_empty() {
                let untracked = files
                    .text
                    .split_terminator('\0')
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                result.push(Section {
                    group: Group::Untracked,
                    hashes: Vec::new(),
                    fingerprint: None,
                    name: "未跟踪文件",
                    content: Body::Text(format!(
                        "未跟踪文件（仅列出路径）\n\n{}",
                        untracked.join("\n")
                    )),
                    untracked,
                    truncated: files.truncated,
                });
            }
            Ok(result)
        })
}

#[derive(Clone)]
pub enum Action {
    Stage {
        path: String,
        preview: Option<[u8; 32]>,
    },
    Unstage {
        paths: Vec<String>,
        index: [u8; 32],
    },
    Commit {
        message: String,
        index: [u8; 32],
    },
}

fn check_path(root: &Path, name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && !name.contains(char::REPLACEMENT_CHARACTER)
            && !name.chars().any(char::is_control),
        "不支持此路径"
    );
    let mut full = root.to_owned();
    let mut components = Path::new(name).components().peekable();
    while let Some(part) = components.next() {
        let std::path::Component::Normal(item) = part else {
            bail!("路径超出工作区")
        };
        ensure!(!item.eq_ignore_ascii_case(".git"), "不能操作 Git 管理目录");
        full.push(item);
        match full.symlink_metadata() {
            Ok(meta) if components.peek().is_none() => ensure!(!meta.is_dir(), "仅支持逐文件操作"),
            Ok(meta) => ensure!(meta.is_dir() && !meta.is_symlink(), "不能跟随目录链接"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

pub fn apply(root: &Path, action: Action) -> Result<String> {
    ensure!(root.canonicalize()? == root, "工作区位置已改变");
    let program = executable()?;
    // Recheck the working patch before staging a previously reviewed tracked file.
    if let Action::Stage {
        preview: Some(expected),
        path,
    } = &action
    {
        ensure!(
            read(root)?.iter().any(|s| s.group == Group::Working
                && !s.truncated
                && s.fingerprint == Some(*expected)
                && matches!(&s.content, Body::Files(files) if files.iter().any(|f| f.path().as_str()==path))),
            "工作区已变化，请刷新后再暂存"
        );
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let mut args = Vec::new();
            let success = match &action {
                Action::Stage { path, preview } => {
                    check_path(root, path)?;
                    if preview.is_none() {
                        let untracked = git(
                            &program,
                            root,
                            &[
                                "ls-files",
                                "-z",
                                "--others",
                                "--exclude-standard",
                                "--",
                                path,
                            ],
                        )
                        .await?
                        .context("无法确认未跟踪文件")?;
                        ensure!(
                            !untracked.truncated && untracked.text == format!("{path}\0"),
                            "文件状态已改变，请刷新"
                        );
                    }
                    args.extend(["add", "--", path.as_str()]);
                    "已暂存该文件的磁盘内容"
                }
                Action::Unstage { paths, index } => {
                    ensure!(!paths.is_empty(), "请选择文件");
                    args.extend(["reset", "-q", "--"]);
                    for path in paths {
                        check_path(root, path)?;
                        args.push(path.as_str());
                    }
                    ensure!(
                        index_id(&program, root).await? == *index,
                        "暂存区已变化，请刷新后再操作"
                    );
                    "已取消暂存，工作区内容保留"
                }
                Action::Commit { message, index } => {
                    let message = message.trim();
                    ensure!(
                        !message.is_empty() && message.len() <= 4096 && !message.contains('\0'),
                        "请填写不超过 4 KiB 的提交说明"
                    );
                    let prefix = git(&program, root, &["rev-parse", "--show-prefix"])
                        .await?
                        .context("无法确认仓库目录")?;
                    ensure!(
                        prefix.text.trim_end_matches(['\r', '\n']).is_empty(),
                        "请打开仓库根目录后再提交，避免提交当前目录之外的内容"
                    );
                    let dir = git(&program, root, &["rev-parse", "--absolute-git-dir"])
                        .await?
                        .context("无法确认 Git 状态")?;
                    let dir = Path::new(dir.text.trim_end_matches(['\r', '\n']));
                    ensure!(
                        dir.is_dir()
                            && ![
                                "MERGE_HEAD",
                                "CHERRY_PICK_HEAD",
                                "REVERT_HEAD",
                                "rebase-merge",
                                "rebase-apply",
                                "sequencer"
                            ]
                            .iter()
                            .any(|p| dir.join(p).exists()),
                        "请先在终端完成当前 Git 操作"
                    );
                    ensure!(
                        index_id(&program, root).await? == *index,
                        "暂存区或分支已变化，请刷新并重新核对"
                    );
                    args.extend(["commit", "-m", message]);
                    "已提交到本地仓库"
                }
            };
            let status = timeout(
                Duration::from_secs(60),
                command(&program, root, &args)
                    .stdout(Stdio::null())
                    .status(),
            )
            .await
            .context("Git 操作超时，结果未确认，请刷新核对")??;
            ensure!(
                status.success(),
                "Git 操作失败，请检查文件状态、用户身份、签名和仓库钩子后刷新"
            );
            Ok(success.to_owned())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::fixture_command;
    use std::fs;

    #[test]
    fn git_lookup_ignores_relative_and_empty_path_entries() {
        let unsafe_paths = std::env::join_paths(["", ".", "../bin"]).unwrap();
        assert!(git_program(&unsafe_paths).is_none());
        let git = git_program(&std::env::var_os("PATH").unwrap()).unwrap();
        let paths = std::env::join_paths([Path::new("."), git.parent().unwrap()]).unwrap();
        assert_eq!(git_program(&paths), Some(git));
    }

    #[test]
    fn staging_is_literal_and_commits_only_the_reviewed_index() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let git = |args: &[&str]| {
            let output = fixture_command("git")
                .current_dir(&root)
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{args:?}");
            String::from_utf8(output.stdout).unwrap()
        };
        git(&["init", "-q"]);
        for (key, value) in [
            ("user.name", "fixture"),
            ("user.email", "test@example.invalid"),
            ("commit.gpgsign", "false"),
            ("core.hooksPath", ".git/no-hooks"),
        ] {
            git(&["config", "--local", key, value]);
        }
        let file = "[ab].txt";
        let stage = |path: &str| {
            apply(
                &root,
                Action::Stage {
                    path: path.into(),
                    preview: None,
                },
            )
            .unwrap()
        };
        let index = || {
            read(&root)
                .unwrap()
                .into_iter()
                .find(|s| s.group == Group::Staged)
                .unwrap()
                .fingerprint
                .unwrap()
        };
        fs::write(root.join(file), "v1").unwrap();
        fs::write(root.join("a.txt"), "other").unwrap();
        stage(file);
        assert_eq!(git(&["ls-files", "-z"]), format!("{file}\0"));
        apply(
            &root,
            Action::Unstage {
                paths: vec![file.into()],
                index: index(),
            },
        )
        .unwrap();
        assert_eq!(git(&["ls-files"]), "");
        stage(file);
        let old = index();
        stage("a.txt");
        assert!(
            apply(
                &root,
                Action::Commit {
                    message: "stale".into(),
                    index: old
                }
            )
            .is_err()
        );
        apply(
            &root,
            Action::Unstage {
                paths: vec!["a.txt".into()],
                index: index(),
            },
        )
        .unwrap();
        fs::write(root.join(file), "v2").unwrap();
        apply(
            &root,
            Action::Commit {
                message: "initial".into(),
                index: index(),
            },
        )
        .unwrap();
        assert_eq!(git(&["show", "HEAD:[ab].txt"]), "v1");
        assert_eq!(fs::read_to_string(root.join(file)).unwrap(), "v2");
        let preview = read(&root).unwrap()[0].fingerprint;
        fs::write(root.join(file), "v3").unwrap();
        assert!(
            apply(
                &root,
                Action::Stage {
                    path: file.into(),
                    preview
                }
            )
            .is_err()
        );
        assert!(check_path(&root, "../outside").is_err());
        assert!(check_path(&root, ".git/config").is_err());
    }

    #[test]
    fn git_writes_require_a_visible_path_and_commits_require_the_repo_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let sub = root.join("sub");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("one file.rs"), "a").unwrap();
        fs::write(root.join("other"), "b").unwrap();
        for args in [["init", "-q"], ["add", "."]] {
            assert!(
                fixture_command("git")
                    .current_dir(&root)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let staged = read(&sub).unwrap();
        let error = apply(
            &sub,
            Action::Commit {
                message: "partial".into(),
                index: staged[0].fingerprint.unwrap(),
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("仓库根目录"));
        fs::write(sub.join("one file.rs"), "new").unwrap();
        fs::write(sub.join("hidden.txt"), "unrelated").unwrap();
        let preview = read(&sub).unwrap()[1].fingerprint.unwrap();
        assert!(
            apply(
                &sub,
                Action::Stage {
                    path: "hidden.txt".into(),
                    preview: Some(preview)
                }
            )
            .is_err()
        );
        apply(
            &sub,
            Action::Stage {
                path: "one file.rs".into(),
                preview: Some(preview),
            },
        )
        .unwrap();
        let sections = read(&sub).unwrap();
        assert_eq!(sections.len(), 2);
        assert_eq!(sections[1].untracked, ["hidden.txt"]);
    }

    #[test]
    fn preview_staged_unstaged_and_untracked() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path();
        assert!(read(path).is_err());
        let run = |args: &[&str]| {
            assert!(
                fixture_command("git")
                    .args(args)
                    .current_dir(path)
                    .status()
                    .unwrap()
                    .success()
            )
        };
        run(&["init", "-q"]);
        fs::write(path.join("lib.rs"), "before\n").unwrap();
        run(&["add", "lib.rs"]);
        fs::write(path.join("lib.rs"), "after\n").unwrap();
        fs::write(path.join("notes"), "untracked content").unwrap();
        let changes = read(path).unwrap();
        assert_eq!(
            changes.iter().map(|s| s.name).collect::<Vec<_>>(),
            ["已暂存", "未暂存", "未跟踪文件"]
        );
        assert!(matches!(&changes[0].content,Body::Files(files) if files.len()==1));
        assert!(matches!(&changes[1].content,Body::Files(files) if files.len()==1));
        assert!(
            matches!(&changes[2].content,Body::Text(text) if text.contains("notes")&&!text.contains("untracked content"))
        );
        run(&[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=.git/no-hooks",
            "commit",
            "-qm",
            "init",
        ]);
        let changes = read(path).unwrap();
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].name, "工作区");
        let Body::Files(files) = &changes[0].content else {
            panic!("expected a structured diff")
        };
        assert_eq!(files.len(), 1);
        assert_eq!((files[0].additions(), files[0].deletions()), (1, 1));
        let lines = files[0]
            .source_lines()
            .map(|(_, s)| s.as_ref())
            .collect::<Vec<&str>>();
        assert!(lines.contains(&"before") && lines.contains(&"after"));
        run(&["add", "lib.rs"]);
        fs::write(path.join("lib.rs"), "before\n").unwrap();
        let sections = read(path).unwrap();
        assert_eq!(
            sections.iter().map(|s| s.name).collect::<Vec<_>>(),
            ["已暂存", "未暂存", "未跟踪文件"]
        );
        fs::write(path.join("lib.rs"), "long changed line\n".repeat(10000)).unwrap();
        let changes = read(path).unwrap();
        assert!(changes[1].truncated);
        assert!(matches!(&changes[1].content,Body::Files(files) if files.len()==1));
    }
}
