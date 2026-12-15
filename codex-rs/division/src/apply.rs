//! Applies the code a Division role writes to the workspace.
//!
//! Roles answer in the format Orchestra asks for (see
//! [`CODE_OUTPUT_INSTRUCTIONS`](crate::orchestrate::CODE_OUTPUT_INSTRUCTIONS)):
//!
//! - ```` ```lang:path/to/file ```` (or ```` ```lang // path ````): the whole file, or
//!   SEARCH/REPLACE pairs when it holds them and the file exists.
//! - ```` ```bash ```` without a path: a command to run in the workspace.

use std::fs;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

/// Code and commands found in a role's output.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ParsedOutput {
    pub files: Vec<FileChange>,
    pub commands: Vec<String>,
}

/// A change to one file of the workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    /// The path as the role wrote it.
    pub path: String,
    pub kind: FileChangeKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileChangeKind {
    /// Write the whole file.
    Write(String),
    /// Replace each `search` text with its `replace` text.
    Edit(Vec<SearchReplace>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchReplace {
    pub search: String,
    pub replace: String,
}

/// What happened to one [`FileChange`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyResult {
    pub path: String,
    pub outcome: ApplyOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyOutcome {
    Created,
    Overwritten,
    /// The SEARCH/REPLACE pairs were applied.
    Edited,
    /// Not applied, with the reason.
    Skipped(String),
}

const COMMAND_LANGUAGES: [&str; 6] = ["bash", "sh", "shell", "terminal", "cmd", "console"];

/// Finds the file blocks and commands in a role's output.
pub fn parse_output(output: &str) -> ParsedOutput {
    try_parse_output(output).unwrap_or_default()
}

/// Validate the whole response before applying even the first file or command.
pub fn try_parse_output(output: &str) -> Result<ParsedOutput, String> {
    let mut parsed = ParsedOutput::default();
    let mut lines = output.lines();
    while let Some(line) = lines.next() {
        let Some(info) = line.trim_start().strip_prefix("```") else {
            continue;
        };
        if info.starts_with('`') {
            // A four-backtick fence: its body is quoted text, not a file.
            for inner in lines.by_ref() {
                if inner.trim_start().starts_with("````") {
                    break;
                }
            }
            continue;
        }
        let (language, path) = parse_info(info);
        let is_command = COMMAND_LANGUAGES.contains(&language.to_ascii_lowercase().as_str());
        let mut body = Vec::new();
        let mut closed = false;
        for inner in lines.by_ref() {
            if inner.trim() == "```" {
                closed = true;
                break;
            }
            body.push(inner);
        }
        if !closed && (path.is_some() || is_command) {
            return Err(format!("unclosed code block: {info}"));
        }
        let mut code = body.join("\n");
        if !code.is_empty() {
            code.push('\n');
        }
        if code.trim().is_empty() {
            continue;
        }
        match path {
            None if is_command => {
                parsed.commands.push(code.trim().to_string());
            }
            None => {}
            Some(path) => {
                let kind = match parse_search_replace(&code).map_err(|e| format!("{path}: {e}"))? {
                    Some(pairs) => FileChangeKind::Edit(pairs),
                    None => FileChangeKind::Write(code),
                };
                parsed.files.push(FileChange { path, kind });
            }
        }
    }
    Ok(parsed)
}

/// Splits a fence's info string into its language and its file path, if any:
/// `ts:src/a.ts` or `ts // src/a.ts`.
fn parse_info(info: &str) -> (&str, Option<String>) {
    let info = info.trim();
    let language_end = info
        .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '+' || c == '-'))
        .unwrap_or(info.len());
    let (language, rest) = info.split_at(language_end);
    let rest = rest.trim_start();
    let path = rest
        .strip_prefix(':')
        .or_else(|| rest.strip_prefix("//"))
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(str::to_string);
    (language, path)
}

fn marker_line(line: &str, mark: char, labels: &[&str]) -> bool {
    let line = line.trim();
    let count = line.chars().take_while(|c| *c == mark).count();
    if count < 3 {
        return false;
    }
    let rest = line[count..].trim_start();
    if labels.is_empty() {
        return rest.is_empty();
    }
    labels.iter().any(|label| {
        rest.strip_prefix(label)
            .is_some_and(|after| after.is_empty() || after.starts_with(char::is_whitespace))
    })
}

/// Reads the SEARCH/REPLACE pairs of a block, in any of the variants roles write
/// (`<<<SEARCH`/`===`/`>>>REPLACE`, `<<<<<<< ORIGINAL`/`=======`/`>>>>>>> UPDATED`).
/// Only a block without edit markers can be treated as a whole-file write.
fn parse_search_replace(code: &str) -> Result<Option<Vec<SearchReplace>>, String> {
    #[derive(PartialEq)]
    enum State {
        Outside,
        Search,
        Replace,
    }
    let mut pairs = Vec::new();
    let mut state = State::Outside;
    let mut search = Vec::new();
    let mut replace = Vec::new();
    for line in code.lines() {
        if marker_line(line, '<', &["SEARCH", "ORIGINAL"]) {
            if state != State::Outside {
                return Err("nested SEARCH block".to_string());
            }
            state = State::Search;
        } else if marker_line(line, '>', &["REPLACE", "UPDATED"]) {
            if state != State::Replace {
                return Err("unexpected REPLACE marker".to_string());
            }
            pairs.push(SearchReplace {
                search: search.join("\n"),
                replace: replace.join("\n"),
            });
            search.clear();
            replace.clear();
            state = State::Outside;
        } else {
            match state {
                State::Outside => {}
                State::Search if marker_line(line, '=', &[]) => state = State::Replace,
                State::Search => search.push(line),
                State::Replace => replace.push(line),
            }
        }
    }
    if state != State::Outside {
        return Err("incomplete SEARCH/REPLACE block".to_string());
    }
    Ok((!pairs.is_empty()).then_some(pairs))
}

/// Resolves a path a role wrote under the workspace root. Refuses absolute
/// paths outside the root and `..` that would leave it.
pub fn resolve_in_workspace(root: &Path, path: &str) -> Option<PathBuf> {
    let path = Path::new(path.trim().trim_start_matches("./"));
    let relative = if path.is_absolute() {
        path.strip_prefix(root).ok()?.to_path_buf()
    } else {
        path.to_path_buf()
    };
    let mut resolved = PathBuf::new();
    for component in relative.components() {
        match component {
            Component::Normal(part) => resolved.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                if !resolved.pop() {
                    return None;
                }
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if resolved.as_os_str().is_empty() {
        return None;
    }
    Some(root.join(resolved))
}

/// Applies file changes under `root`, in order.
pub fn apply_changes(root: &Path, changes: &[FileChange]) -> Vec<ApplyResult> {
    changes
        .iter()
        .map(|change| ApplyResult {
            path: change.path.clone(),
            outcome: apply_change(root, change),
        })
        .collect()
}

fn apply_change(root: &Path, change: &FileChange) -> ApplyOutcome {
    let Some(target) = resolve_in_workspace(root, &change.path) else {
        return ApplyOutcome::Skipped("the path is outside the workspace".to_string());
    };
    match &change.kind {
        FileChangeKind::Write(content) => {
            let existed = target.exists();
            if let Some(parent) = target.parent()
                && let Err(err) = fs::create_dir_all(parent)
            {
                return ApplyOutcome::Skipped(err.to_string());
            }
            match fs::write(&target, content) {
                Ok(()) if existed => ApplyOutcome::Overwritten,
                Ok(()) => ApplyOutcome::Created,
                Err(err) => ApplyOutcome::Skipped(err.to_string()),
            }
        }
        FileChangeKind::Edit(pairs) => {
            let original = match fs::read_to_string(&target) {
                Ok(text) => text,
                Err(err) => return ApplyOutcome::Skipped(format!("cannot read the file: {err}")),
            };
            match apply_search_replace(&original, pairs) {
                Ok(updated) => match fs::write(&target, updated) {
                    Ok(()) => ApplyOutcome::Edited,
                    Err(err) => ApplyOutcome::Skipped(err.to_string()),
                },
                Err(reason) => ApplyOutcome::Skipped(reason),
            }
        }
    }
}

/// Applies SEARCH/REPLACE pairs to a file's text. All pairs must apply, or none is.
pub fn apply_search_replace(original: &str, pairs: &[SearchReplace]) -> Result<String, String> {
    let mut text = original.to_string();
    for (index, pair) in pairs.iter().enumerate() {
        if pair.search.trim().is_empty() {
            return Err(format!("SEARCH block {} is empty", index + 1));
        }
        let range = find_unique(&text, &pair.search)
            .or_else(|| find_ignoring_trailing_whitespace(&text, &pair.search))
            .ok_or_else(|| format!("SEARCH block {} does not match the file", index + 1))?;
        text.replace_range(range, &pair.replace);
    }
    Ok(text)
}

fn find_unique(text: &str, search: &str) -> Option<std::ops::Range<usize>> {
    let start = text.find(search)?;
    if text[start + search.len()..].contains(search) {
        return None;
    }
    Some(start..start + search.len())
}

/// Matches `search` line by line, ignoring whitespace at the end of lines.
fn find_ignoring_trailing_whitespace(text: &str, search: &str) -> Option<std::ops::Range<usize>> {
    let wanted: Vec<&str> = search.lines().map(str::trim_end).collect();
    if wanted.is_empty() {
        return None;
    }
    let mut offsets = Vec::new();
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        offsets.push((offset, line));
        offset += line.len();
    }
    let mut found = None;
    for start in 0..offsets.len() {
        if start + wanted.len() > offsets.len() {
            break;
        }
        let matches = wanted.iter().enumerate().all(|(i, want)| {
            offsets[start + i]
                .1
                .trim_end_matches(['\n', '\r'])
                .trim_end()
                == *want
        });
        if matches {
            if found.is_some() {
                return None;
            }
            let (begin, _) = offsets[start];
            let (last_offset, last_line) = offsets[start + wanted.len() - 1];
            let end = last_offset + last_line.trim_end_matches(['\n', '\r']).len();
            found = Some(begin..end);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn parses_file_blocks_edits_and_commands() {
        let output = "Here is the change.\n\
```ts:src/new.ts\n\
export const a = 1;\n\
```\n\
```py // tools/run.py\n\
print('hi')\n\
```\n\
```ts:src/old.ts\n\
<<<SEARCH\n\
const a = 1;\n\
===\n\
const a = 2;\n\
>>>REPLACE\n\
<<<<<<< ORIGINAL\n\
let b = 1;\n\
=======\n\
let b = 2;\n\
>>>>>>> UPDATED\n\
```\n\
```bash\n\
npm install\n\
```\n\
```json\n\
{\"no\": \"path\"}\n\
```\n\
````markdown\n\
```ts:quoted.ts\n\
nope\n\
```\n\
````\n";
        let parsed = parse_output(output);
        assert_eq!(
            parsed,
            ParsedOutput {
                files: vec![
                    FileChange {
                        path: "src/new.ts".to_string(),
                        kind: FileChangeKind::Write("export const a = 1;\n".to_string()),
                    },
                    FileChange {
                        path: "tools/run.py".to_string(),
                        kind: FileChangeKind::Write("print('hi')\n".to_string()),
                    },
                    FileChange {
                        path: "src/old.ts".to_string(),
                        kind: FileChangeKind::Edit(vec![
                            SearchReplace {
                                search: "const a = 1;".to_string(),
                                replace: "const a = 2;".to_string(),
                            },
                            SearchReplace {
                                search: "let b = 1;".to_string(),
                                replace: "let b = 2;".to_string(),
                            },
                        ]),
                    },
                ],
                commands: vec!["npm install".to_string()],
            }
        );
    }

    #[test]
    fn resolves_paths_only_inside_the_workspace() {
        let root = Path::new("/work/app");
        assert_eq!(
            resolve_in_workspace(root, "./src/a.ts"),
            Some(PathBuf::from("/work/app/src/a.ts"))
        );
        assert_eq!(
            resolve_in_workspace(root, "/work/app/b.ts"),
            Some(PathBuf::from("/work/app/b.ts"))
        );
        assert_eq!(
            resolve_in_workspace(root, "src/../c.ts"),
            Some(PathBuf::from("/work/app/c.ts"))
        );
        assert_eq!(resolve_in_workspace(root, "../outside.ts"), None);
        assert_eq!(resolve_in_workspace(root, "/etc/passwd"), None);
        assert_eq!(resolve_in_workspace(root, "."), None);
    }

    #[test]
    fn applies_search_replace_exactly_or_ignoring_trailing_spaces() {
        let original = "fn a() {\n    1   \n}\nfn b() {}\n";
        let pairs = vec![
            SearchReplace {
                search: "fn b() {}".to_string(),
                replace: "fn b() { 2 }".to_string(),
            },
            SearchReplace {
                search: "fn a() {\n    1\n}".to_string(),
                replace: "fn a() {\n    3\n}".to_string(),
            },
        ];
        assert_eq!(
            apply_search_replace(original, &pairs),
            Ok("fn a() {\n    3\n}\nfn b() { 2 }\n".to_string())
        );
    }

    #[test]
    fn refuses_search_blocks_that_are_missing_or_ambiguous() {
        let missing = vec![SearchReplace {
            search: "nope".to_string(),
            replace: "x".to_string(),
        }];
        assert_eq!(
            apply_search_replace("a\n", &missing),
            Err("SEARCH block 1 does not match the file".to_string())
        );
        let ambiguous = vec![SearchReplace {
            search: "x".to_string(),
            replace: "y".to_string(),
        }];
        assert!(apply_search_replace("x\nx\n", &ambiguous).is_err());
    }

    #[test]
    fn rejects_incomplete_edits_and_commands_before_applying_anything() {
        let first = "```txt:first.txt\nok\n```\n";
        for block in [
            "```txt:app.txt\npartial",
            "```bash\necho partial",
            "```txt:app.txt\n<<<SEARCH\nold\n===\nnew\n```",
            "```txt:app.txt\n<<<SEARCH\nold\n>>>REPLACE\n```",
            "```txt:app.txt\n<<<SEARCH\na\n===\nb\n>>>REPLACE\n<<<SEARCH\nc\n```",
            "```txt:app.txt\n<<<SEARCH\na\n<<<SEARCH\nb\n===\nc\n>>>REPLACE\n```",
        ] {
            let response = format!("{first}{block}");
            assert!(try_parse_output(&response).is_err(), "{block}");
            assert_eq!(parse_output(&response), ParsedOutput::default());
        }
    }

    #[test]
    fn applies_changes_to_the_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("old.txt"), "keep\nold line\n").unwrap();
        let changes = vec![
            FileChange {
                path: "nested/new.txt".to_string(),
                kind: FileChangeKind::Write("new\n".to_string()),
            },
            FileChange {
                path: "old.txt".to_string(),
                kind: FileChangeKind::Edit(vec![SearchReplace {
                    search: "old line".to_string(),
                    replace: "new line".to_string(),
                }]),
            },
            FileChange {
                path: "../escape.txt".to_string(),
                kind: FileChangeKind::Write("no\n".to_string()),
            },
            FileChange {
                path: "missing.txt".to_string(),
                kind: FileChangeKind::Edit(vec![SearchReplace {
                    search: "a".to_string(),
                    replace: "b".to_string(),
                }]),
            },
        ];
        let results = apply_changes(root, &changes);
        let outcomes: Vec<_> = results.iter().map(|r| &r.outcome).collect();
        assert_eq!(outcomes[0], &ApplyOutcome::Created);
        assert_eq!(outcomes[1], &ApplyOutcome::Edited);
        assert!(matches!(outcomes[2], ApplyOutcome::Skipped(_)));
        assert!(matches!(outcomes[3], ApplyOutcome::Skipped(_)));
        assert_eq!(
            fs::read_to_string(root.join("nested/new.txt")).unwrap(),
            "new\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("old.txt")).unwrap(),
            "keep\nnew line\n"
        );
        assert!(!root.parent().unwrap().join("escape.txt").exists());
    }
}
