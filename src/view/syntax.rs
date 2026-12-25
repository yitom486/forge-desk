//! Small path and interpreter hints for GPUI Kit's existing Syntect backend.
//! The fallback passes extensions through, so new grammars need no desktop entry.
use super::*;
use gpui_kit::component::diff::{DiffFile, DiffSide};

const MAX_LINE_BYTES: usize = 16 * 1024;
// Syntect's TextMate Markdown grammar runs heavy backtracking regexes synchronously
// on the UI thread for documents up to 64 KiB. Above 16 KiB, fall back to plain
// text by default so source preview and typing stay responsive.
const MAX_MARKDOWN_HIGHLIGHT_BYTES: usize = 16 * 1024;

pub(super) const CHOICES: &[(&str, &str)] = &[
    ("text", "纯文本"),
    ("rust", "Rust"),
    ("toml", "TOML"),
    ("python", "Python"),
    ("bash", "Shell"),
    ("javascript", "JavaScript"),
    ("typescript", "TypeScript"),
    ("tsx", "TSX"),
    ("json", "JSON"),
    ("yaml", "YAML"),
    ("md", "Markdown"),
    ("html", "HTML"),
    ("css", "CSS"),
    ("vue", "Vue"),
    ("go", "Go"),
    ("java", "Java"),
    ("c", "C"),
    ("cpp", "C++"),
    ("cs", "C#"),
    ("sql", "SQL"),
    ("dockerfile", "Dockerfile"),
    ("make", "Makefile"),
    ("cmake", "CMake"),
    ("env", "DotENV"),
    ("diff", "Diff"),
    ("xml", "XML"),
    ("ruby", "Ruby"),
    ("lua", "Lua"),
];

pub(super) fn label(token: &str) -> &str {
    CHOICES
        .iter()
        .find(|(id, _)| *id == token)
        .map_or(token, |(_, label)| *label)
}

fn interpreter(line: &str) -> Option<&'static str> {
    let mut words = line
        .strip_prefix('\u{feff}')
        .unwrap_or(line)
        .strip_prefix("#!")?
        .split_whitespace();
    let mut program = words.next()?.rsplit('/').next()?;
    if program == "env" {
        program = words.find(|w| !w.starts_with('-') && !w.contains('='))?;
    }
    Some(match program {
        "sh" | "bash" | "dash" | "zsh" | "ksh" => "bash",
        "fish" => "fish",
        "node" | "nodejs" | "bun" => "javascript",
        "ruby" => "ruby",
        "perl" => "perl",
        "lua" => "lua",
        "php" => "php",
        p if p
            .strip_prefix("python")
            .is_some_and(|s| s.chars().all(|c| c.is_ascii_digit() || c == '.')) =>
        {
            "python"
        }
        _ => return None,
    })
}

fn detect(path: &Path, first: &str) -> String {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match name.as_str() {
        "dockerfile" | "containerfile" => "dockerfile",
        n if n.starts_with("dockerfile.") || n.starts_with("containerfile.") => "dockerfile",
        "makefile" | "gnumakefile" | "bsdmakefile" => "make",
        "cmakelists.txt" => "cmake",
        "cargo.lock" | "poetry.lock" | "uv.lock" => "toml",
        ".env" => "env",
        n if n.starts_with(".env.") => "env",
        ".gitignore" | ".dockerignore" | ".ignore" => "gitignore",
        ".gitmodules" | ".gitconfig" => "gitconfig",
        ".bashrc" | ".bash_profile" | ".zshrc" | ".profile" | ".envrc" => "bash",
        ".editorconfig" => "ini",
        "gemfile" | "rakefile" => "ruby",
        "nginx.conf" => "nginx",
        _ => match ext.as_str() {
            "" => interpreter(first).unwrap_or("text"),
            "txt" => "text",
            "rs" => "rust",
            "js" | "jsx" | "mjs" | "cjs" => "javascript",
            "ts" | "mts" | "cts" => "typescript",
            "jsonc" | "json5" => "json",
            "py" | "pyi" | "pyw" => "python",
            "zsh" | "sh" => "bash",
            "rb" => "ruby",
            "markdown" | "mdx" => "md",
            "yml" => "yaml",
            "cc" | "cxx" | "c++" | "hpp" | "hh" | "hxx" => "cpp",
            "h" => "c",
            "htm" => "html",
            "mk" => "make",
            "patch" => "diff",
            "gql" => "graphql",
            "exs" => "elixir",
            "conf" => "ini",
            _ => return ext,
        },
    }
    .to_owned()
}

pub(super) fn editor(path: &Path, text: &str) -> String {
    // Do not run a regex grammar on huge, often minified, single lines.
    if text.len() > MAX_LINE_BYTES && text.lines().any(|s| s.len() > MAX_LINE_BYTES) {
        return "text".into();
    }
    let language = detect(path, text.lines().next().unwrap_or_default());
    if language == "md" && text.len() > MAX_MARKDOWN_HIGHLIGHT_BYTES {
        return "text".into();
    }
    language
}

pub(super) fn patch(file: DiffFile) -> DiffFile {
    if file.is_binary() {
        return file;
    }
    if file
        .source_lines()
        .any(|(_, line)| line.len() > MAX_LINE_BYTES)
    {
        return file.with_language("text");
    }
    // GPUI Kit detects renames per side; a single override would lose that.
    if let (Some(a), Some(b)) = (file.original_path(), file.modified_path())
        && a != b
    {
        return file;
    }
    let path = Path::new(file.path().as_str());
    let token = detect(path, "");
    if token != "text" || path.extension().is_some() {
        return file.with_language(token);
    }
    // A partial hunk need not contain the shebang. Never guess from the
    // first visible line, or from a shebang removed in the current change.
    let script = file.source_lines().find_map(|(pos, line)| {
        (pos.line() == 1 && (pos.side() == DiffSide::Modified || file.modified_path().is_none()))
            .then(|| interpreter(line))
            .flatten()
    });
    if let Some(language) = script {
        file.with_language(language)
    } else {
        file
    }
}

pub(crate) fn install_palette(cx: &mut App) {
    let p = theme::markdown_palette();
    let style = &mut std::sync::Arc::make_mut(&mut Theme::global_mut(cx).highlight_theme).style;
    style.editor_background = Some(rgb(p.background).into());
    style.editor_foreground = Some(rgb(p.text).into());
    style.editor_line_number = Some(rgb(p.line_number).into());
    style.editor_active_line_number = Some(rgb(p.accent).into());
    style.editor_active_line = Some(rgb(p.active_line).into());
    let colors = &mut style.syntax;
    let Some(base) = colors.keyword else { return };
    let tint = |color| {
        let mut token = base;
        token.color = Some(rgb(color).into());
        Some(token)
    };
    colors.keyword = tint(p.keyword);
    colors.preproc = colors.keyword;
    colors.function = tint(p.function);
    colors.type_ = tint(p.type_name);
    colors.constructor = colors.type_;
    colors.string = tint(p.string);
    colors.string_escape = tint(p.escape);
    colors.comment = tint(p.comment);
    colors.comment_doc = colors.comment;
    colors.number = tint(p.accent);
    colors.boolean = colors.number;
    colors.constant = colors.number;
    colors.operator = tint(p.operator);
    colors.property = tint(p.property);
    colors.tag = tint(p.tag);
    Theme::sync_base(cx);
}

#[cfg(test)]
mod tests {
    use super::{DiffFile, Path, editor, patch};
    #[test]
    fn syntax_uses_project_names_aliases_and_extensionless_scripts() {
        for (path, first, expected) in [
            ("api/Dockerfile.dev", "FROM scratch", "dockerfile"),
            ("Makefile", "", "make"),
            ("web/Widget.MTS", "", "typescript"),
            ("app.jsx", "", "javascript"),
            (".env.local", "", "env"),
            ("Cargo.lock", "", "toml"),
            ("CMakeLists.txt", "", "cmake"),
            ("tools/test", "#!/usr/bin/env -S python3.12 -u", "python"),
            ("setup", "#!/bin/sh", "bash"),
            ("notes.txt", "#!/bin/sh", "text"),
            ("readme", "echo python", "text"),
            ("server.rs", "#!/bin/sh", "rust"),
            ("a.tsx", "", "tsx"),
            ("future.xyz", "", "xyz"),
        ] {
            assert_eq!(editor(Path::new(path), first), expected, "{path}");
        }
        assert_eq!(editor(Path::new("min.js"), &"a".repeat(16_385)), "text");
        assert_eq!(editor(Path::new("notes.md"), "# short\n"), "md");
        assert_eq!(editor(Path::new("long.md"), &"line\n".repeat(4000)), "text");
    }
    #[test]
    fn diff_skips_long_lines_and_does_not_infer_from_a_partial_hunk() {
        let parsed = |path: &str, n: usize, before: &str, after: &str| {
            let text = format!(
                "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -{n} +{n} @@\n-{before}\n+{after}\n"
            );
            patch(DiffFile::parse(&text).unwrap().remove(0))
        };
        for (before, after) in [
            ("old".into(), "x".repeat(16_385)),
            ("x".repeat(16_385), "new".into()),
        ] {
            assert_eq!(
                parsed("app.js", 1, &before, &after).language().as_str(),
                "text"
            );
        }
        assert_ne!(
            parsed("install", 5, "old", "#!/bin/bash")
                .language()
                .as_str(),
            "bash"
        );
        assert_ne!(
            parsed("install", 1, "#!/bin/bash", "plain")
                .language()
                .as_str(),
            "bash"
        );
    }
    #[test]
    fn diff_uses_the_same_syntax_without_changing_patch_identity() {
        for (path, line) in [
            ("Cargo.lock", "version = 1"),
            ("script", "#!/bin/bash"),
            (".env.dev", "KEY=a"),
            ("Dockerfile", "FROM scratch"),
        ] {
            let text = format!(
                "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -1 +1 @@\n-old\n+{line}\n"
            );
            let file = patch(DiffFile::parse(&text).unwrap().remove(0));
            assert_eq!(file.path().as_str(), path);
            assert_eq!(file.language().as_str(), editor(Path::new(path), line));
            assert_eq!((file.additions(), file.deletions()), (1, 1));
        }
    }
}
