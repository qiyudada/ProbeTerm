//! Local Markdown knowledge search (`src/skill_kb.py`).
//!
//! Roots are searched in priority order and a file's *relative* path decides
//! precedence. The packaged corpus (`assets/knowledge`) is embedded in the
//! binary and exposed as [`CorpusRoot::Builtin`]; its results carry paths
//! under [`BUILTIN_PREFIX`].

use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub const KNOWLEDGE_DIR_NAME: &str = "knowledge";
pub const COMMANDS_DIR_NAME: &str = "commands";
/// Virtual location reported for files from the embedded corpus.
pub const BUILTIN_PREFIX: &str = "builtin/knowledge";

/// The packaged knowledge corpus: `(relative path, content)`.
pub const BUILTIN_CORPUS: &[(&str, &str)] = &[
    (
        "error-codes.md",
        include_str!("../../../assets/knowledge/error-codes.md"),
    ),
    (
        "skills/sdk-demo/api-docs/data.md",
        include_str!("../../../assets/knowledge/skills/sdk-demo/api-docs/data.md"),
    ),
    (
        "skills/sdk-demo/index.toml",
        include_str!("../../../assets/knowledge/skills/sdk-demo/index.toml"),
    ),
];

/// One corpus root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CorpusRoot {
    Dir(PathBuf),
    Builtin,
}

impl From<PathBuf> for CorpusRoot {
    fn from(path: PathBuf) -> Self {
        Self::Dir(path)
    }
}

impl From<&Path> for CorpusRoot {
    fn from(path: &Path) -> Self {
        Self::Dir(path.to_path_buf())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillSearchResult {
    pub path: PathBuf,
    pub title: String,
    pub score: usize,
    pub snippet: String,
}

/// Lightweight keyword search: no embeddings, no remote API, no tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillKnowledgeBase {
    pub roots: Vec<CorpusRoot>,
}

/// `knowledge_corpus_roots`: workspace `knowledge/`, workspace `commands/`,
/// then the packaged corpus.
pub fn knowledge_corpus_roots(workspace_dir: &Path) -> Vec<CorpusRoot> {
    vec![
        CorpusRoot::Dir(workspace_dir.join(KNOWLEDGE_DIR_NAME)),
        CorpusRoot::Dir(workspace_dir.join(COMMANDS_DIR_NAME)),
        CorpusRoot::Builtin,
    ]
}

fn collect_markdown(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_markdown(root, &path, out);
        } else if path.extension().map(|e| e == "md").unwrap_or(false) && path.is_file() {
            if let Ok(relative) = path.strip_prefix(root) {
                let relative = relative
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                out.push((relative, path));
            }
        }
    }
}

impl SkillKnowledgeBase {
    pub fn new(roots: Vec<CorpusRoot>) -> Self {
        Self { roots }
    }

    pub fn for_dir(root: impl Into<PathBuf>) -> Self {
        Self::new(vec![CorpusRoot::Dir(root.into())])
    }

    pub fn for_workspace(workspace_dir: &Path) -> Self {
        Self::new(knowledge_corpus_roots(workspace_dir))
    }

    pub fn search(&self, query: &str, limit: usize) -> Vec<SkillSearchResult> {
        let tokens: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        if tokens.is_empty() {
            return Vec::new();
        }
        let mut results = Vec::new();
        let mut claimed: HashSet<String> = HashSet::new();
        for root in &self.roots {
            let mut files: Vec<(String, PathBuf, Option<&'static str>)> = Vec::new();
            match root {
                CorpusRoot::Dir(dir) => {
                    if !dir.exists() {
                        continue;
                    }
                    let mut found = Vec::new();
                    collect_markdown(dir, dir, &mut found);
                    found.sort_by(|a, b| a.1.components().cmp(b.1.components()));
                    files.extend(found.into_iter().map(|(rel, path)| (rel, path, None)));
                }
                CorpusRoot::Builtin => {
                    for (relative, content) in BUILTIN_CORPUS {
                        if relative.ends_with(".md") {
                            files.push((
                                relative.to_string(),
                                Path::new(BUILTIN_PREFIX).join(relative),
                                Some(*content),
                            ));
                        }
                    }
                }
            }
            for (relative, path, embedded) in files {
                if !claimed.insert(relative) {
                    continue;
                }
                let text = match embedded {
                    Some(content) => content.to_string(),
                    None => match std::fs::read(&path) {
                        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                        Err(_) => continue,
                    },
                };
                let lower = text.to_lowercase();
                let score: usize = tokens
                    .iter()
                    .map(|token| lower.matches(token.as_str()).count())
                    .sum();
                if score == 0 {
                    continue;
                }
                let title = first_heading(&text)
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| {
                        path.file_stem()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_default()
                    });
                results.push(SkillSearchResult {
                    snippet: snippet(&text, &tokens),
                    path,
                    title,
                    score,
                });
            }
        }
        results.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| a.path.to_string_lossy().cmp(&b.path.to_string_lossy()))
        });
        results.truncate(limit);
        results
    }
}

fn first_heading(text: &str) -> Option<String> {
    crate::util::py_splitlines(text)
        .into_iter()
        .find(|line| line.starts_with('#'))
        .map(|line| line.trim_start_matches('#').trim().to_string())
}

fn snippet(text: &str, tokens: &[String]) -> String {
    let lines = crate::util::py_splitlines(text);
    for line in &lines {
        let lower = line.to_lowercase();
        if tokens.iter().any(|token| lower.contains(token.as_str())) {
            return crate::util::py_prefix(line.trim(), 240).to_string();
        }
    }
    let head = lines.iter().take(3).cloned().collect::<Vec<_>>().join("\n");
    crate::util::py_prefix(&head, 240).to_string()
}
