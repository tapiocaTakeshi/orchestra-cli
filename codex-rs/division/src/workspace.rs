//! Reads the workspace for the roles: the local stand-in for the file-searcher.
//!
//! The Division API runs on a server and cannot see the user's files, so the CLI
//! sends their text. The limits follow Orchestra's file search.

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::path::PathBuf;

const IGNORED_DIRS: [&str; 21] = [
    ".codex",
    "node_modules",
    ".git",
    ".next",
    "dist",
    "build",
    "out",
    ".cache",
    ".turbo",
    ".vercel",
    ".nuxt",
    "coverage",
    "__pycache__",
    ".venv",
    "venv",
    ".idea",
    ".vscode",
    "target",
    ".gradle",
    ".division",
    ".DS_Store",
];

const TEXT_EXTENSIONS: [&str; 45] = [
    "ts", "tsx", "js", "jsx", "mjs", "cjs", "json", "md", "mdx", "html", "css", "scss", "sass",
    "less", "vue", "svelte", "py", "rb", "go", "rs", "java", "kt", "swift", "dart", "c", "cpp",
    "h", "hpp", "cs", "php", "sh", "bash", "zsh", "yml", "yaml", "toml", "xml", "txt", "sql",
    "graphql", "gradle", "ini", "cfg", "conf", "lock",
];

/// Files that are never sent, even with a text extension.
const SKIPPED_FILES: [&str; 6] = [
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "cargo.lock",
    "division_auth.json",
    ".env",
];

pub const MAX_FILES: usize = 400;
pub const MAX_FILE_BYTES: u64 = 100 * 1024;
pub const MAX_TOTAL_CHARS: usize = 180_000;
const MAX_LISTED_PATHS: usize = 2_000;

/// The workspace as the roles see it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct WorkspaceContext {
    /// Every text file found, relative to the root, with `/` separators.
    pub paths: Vec<String>,
    /// The files whose text is included, with their text.
    pub files: Vec<(String, String)>,
    /// Files left out because of the size limits.
    pub omitted: usize,
}

impl WorkspaceContext {
    /// The context as Markdown: the file list, then each included file.
    pub fn to_markdown(&self) -> String {
        if self.paths.is_empty() {
            return String::new();
        }
        let mut out =
            String::from("## ワークスペースのファイル (file-searcher)\n\n### ファイル一覧\n\n");
        for path in self.paths.iter().take(MAX_LISTED_PATHS) {
            out.push_str("- `");
            out.push_str(path);
            out.push_str("`\n");
        }
        if self.paths.len() > MAX_LISTED_PATHS {
            out.push_str(&format!(
                "- …ほか {} ファイル\n",
                self.paths.len() - MAX_LISTED_PATHS
            ));
        }
        for (path, text) in &self.files {
            let fence = fence_for(text);
            out.push_str(&format!("\n### {path}\n\n{fence}\n{text}"));
            if !text.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&fence);
            out.push('\n');
        }
        if self.omitted > 0 {
            out.push_str(&format!(
                "\n(サイズの上限のため、{} ファイルの本文は含めていません)\n",
                self.omitted
            ));
        }
        out
    }
}

/// A fence longer than any backtick run in the text.
fn fence_for(text: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in text.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat((longest + 1).max(3))
}

/// Reads the text files under `root`, within the size limits. Files are taken
/// in path order, shallow ones first.
pub fn collect_workspace(root: &Path) -> WorkspaceContext {
    collect_with_priority(root, &HashSet::new())
}

/// Give changed files the first share of the budget without bypassing exclusions.
pub(crate) fn collect_with_priority(root: &Path, changed: &HashSet<PathBuf>) -> WorkspaceContext {
    let mut paths = Vec::new();
    walk(root, root, &mut paths);
    paths.sort_by(|a, b| {
        let depth = |p: &String| p.matches('/').count();
        depth(a).cmp(&depth(b)).then_with(|| a.cmp(b))
    });
    if !changed.is_empty() {
        paths.sort_by_cached_key(|path| !changed.contains(&root.join(path)));
    }

    let mut context = WorkspaceContext::default();
    let mut total = 0usize;
    for relative in &paths {
        if context.files.len() >= MAX_FILES {
            context.omitted += 1;
            continue;
        }
        let full = root.join(relative);
        let too_big = fs::metadata(&full).map_or(true, |meta| meta.len() > MAX_FILE_BYTES);
        let text = if too_big {
            None
        } else {
            fs::read_to_string(&full).ok()
        };
        match text {
            Some(text) if total + text.len() <= MAX_TOTAL_CHARS => {
                total += text.len();
                context.files.push((relative.clone(), text));
            }
            _ => context.omitted += 1,
        }
    }
    context.paths = paths;
    context
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        if file_type.is_dir() {
            if !IGNORED_DIRS.contains(&name.as_ref()) {
                walk(root, &path, out);
            }
            continue;
        }
        let lower = name.to_ascii_lowercase();
        if !file_type.is_file()
            || SKIPPED_FILES.contains(&lower.as_str())
            || lower.starts_with(".env.")
        {
            continue;
        }
        let extension = path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(str::to_ascii_lowercase);
        let is_text = extension
            .as_deref()
            .is_some_and(|ext| TEXT_EXTENSIONS.contains(&ext))
            || matches!(name.as_ref(), "Dockerfile" | "Makefile" | "justfile");
        if !is_text {
            continue;
        }
        if let Ok(relative) = path.strip_prefix(root) {
            let relative: Vec<String> = relative
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            out.push(relative.join("/"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn collects_text_files_and_skips_ignored_ones() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src/deep")).unwrap();
        fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        fs::write(root.join("README.md"), "# App\n").unwrap();
        fs::write(root.join("src/main.ts"), "console.log(1)\n").unwrap();
        fs::write(root.join("src/deep/util.rs"), "fn x() {}\n").unwrap();
        fs::write(root.join("node_modules/pkg/index.js"), "x").unwrap();
        fs::write(root.join("image.png"), [0u8, 1, 2]).unwrap();
        fs::write(root.join(".env"), "SECRET=1").unwrap();
        fs::write(root.join("package-lock.json"), "{}").unwrap();

        let context = collect_workspace(root);
        assert_eq!(
            context.paths,
            vec!["README.md", "src/main.ts", "src/deep/util.rs"]
        );
        assert_eq!(context.files.len(), 3);
        assert_eq!(context.omitted, 0);

        let markdown = context.to_markdown();
        assert!(markdown.contains("- `src/main.ts`"));
        assert!(markdown.contains("### src/deep/util.rs\n\n```\nfn x() {}\n```"));
        assert!(!markdown.contains("SECRET"));
    }

    #[test]
    fn changed_files_take_priority_but_credentials_stay_excluded() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("src")).unwrap();
        fs::create_dir(root.join(".codex")).unwrap();
        for path in [
            "prod.env",
            ".ENV.local",
            "division_auth.json",
            ".codex/auth.json",
        ] {
            fs::write(root.join(path), "private").unwrap();
        }
        fs::write(root.join("a.txt"), "a".repeat(100_000)).unwrap();
        fs::write(root.join("src/b.txt"), "b".repeat(90_000)).unwrap();
        let changed = HashSet::from([root.join("src/b.txt"), root.join("prod.env")]);
        let context = collect_with_priority(root, &changed);
        assert_eq!(context.paths, ["src/b.txt", "a.txt"]);
        assert_eq!(context.files.len(), 1);
        assert_eq!(context.files[0].0, "src/b.txt");
        assert!(!context.to_markdown().contains("private"));
    }

    #[test]
    fn leaves_out_file_text_over_the_size_limit() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(
            root.join("big.txt"),
            "x".repeat(MAX_FILE_BYTES as usize + 1),
        )
        .unwrap();
        fs::write(root.join("small.txt"), "ok\n").unwrap();
        let context = collect_workspace(root);
        assert_eq!(context.paths, vec!["big.txt", "small.txt"]);
        assert_eq!(
            context.files,
            vec![("small.txt".to_string(), "ok\n".to_string())]
        );
        assert_eq!(context.omitted, 1);
    }

    #[test]
    fn fences_text_that_contains_backticks() {
        assert_eq!(fence_for("plain"), "```");
        assert_eq!(fence_for("a ```js\n``` b"), "````");
    }

    #[test]
    fn empty_workspaces_have_no_context() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(collect_workspace(dir.path()).to_markdown(), "");
    }
}
