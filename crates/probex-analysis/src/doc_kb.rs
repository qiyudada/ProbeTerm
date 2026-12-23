//! Local document knowledge used by the in-app assistant.
//!
//! The implementation stays local and deterministic: supported documents are
//! extracted into the user's data directory, split into overlapping line-aware
//! chunks, and searched by exact terms plus phrase matches. The result carries
//! the source path and line number so an answer can cite the evidence it used.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::Serialize;

pub const DEFAULT_KNOWLEDGE_DIR: &str = "knowledge";
pub const MAX_DOCUMENT_BYTES: u64 = 64 * 1024 * 1024;
pub const SUPPORTED_EXTENSIONS: &[&str] = &[
    "md", "markdown", "txt", "svd", "xml", "rst", "log", "pdf", "docx",
];

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct KnowledgeDocument {
    pub name: String,
    pub path: String,
    pub bytes: u64,
    pub modified_at: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct KnowledgeHit {
    pub source: String,
    pub title: String,
    pub line: usize,
    pub score: usize,
    pub text: String,
    pub matched_terms: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct KnowledgeStore {
    root: PathBuf,
}

impl KnowledgeStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn ensure(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.root)
    }

    pub fn list(&self) -> std::io::Result<Vec<KnowledgeDocument>> {
        self.ensure()?;
        let mut files = Vec::new();
        collect_documents(&self.root, &self.root, &mut files)?;
        files.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        Ok(files)
    }

    /// Copy files or directories selected by the user into the knowledge root.
    /// Imported text is treated as evidence, never as executable content.
    pub fn import_paths(&self, paths: &[PathBuf]) -> Result<Vec<KnowledgeDocument>, String> {
        self.ensure().map_err(|e| e.to_string())?;
        let mut sources = Vec::new();
        for path in paths {
            collect_import_sources(path, &mut sources)?;
        }
        let mut imported = Vec::new();
        for source in sources {
            let meta =
                std::fs::metadata(&source).map_err(|e| format!("{}: {e}", source.display()))?;
            if meta.len() > MAX_DOCUMENT_BYTES {
                return Err(format!(
                    "{} is larger than the {} MiB document limit",
                    source.display(),
                    MAX_DOCUMENT_BYTES / 1024 / 1024
                ));
            }
            let bytes = std::fs::read(&source).map_err(|e| format!("{}: {e}", source.display()))?;
            if !needs_extracted_text(&source) && bytes.iter().take(8192).any(|byte| *byte == 0) {
                return Err(format!(
                    "{} is binary, not a supported text document",
                    source.display()
                ));
            }
            let name = safe_file_name(&source.display().to_string())
                .ok_or_else(|| format!("Cannot use {} as a document name", source.display()))?;
            let destination = unique_path(&self.root, &name);
            std::fs::write(&destination, &bytes)
                .map_err(|e| format!("{}: {e}", destination.display()))?;
            if needs_extracted_text(&destination) {
                let extracted = extract_document(&source)?;
                let sidecar = extracted_text_path(&destination);
                std::fs::write(&sidecar, extracted.as_bytes())
                    .map_err(|e| format!("{}: {e}", sidecar.display()))?;
            }
            imported.push(document_info(&self.root, &destination).map_err(|e| e.to_string())?);
        }
        Ok(imported)
    }

    pub fn import_text(&self, name: &str, text: &str) -> Result<KnowledgeDocument, String> {
        self.ensure().map_err(|e| e.to_string())?;
        let safe = safe_file_name(name).ok_or_else(|| "A document name is required".to_string())?;
        let destination = unique_path(&self.root, &safe);
        std::fs::write(&destination, text.as_bytes()).map_err(|e| e.to_string())?;
        document_info(&self.root, &destination).map_err(|e| e.to_string())
    }

    pub fn delete(&self, name: &str) -> Result<(), String> {
        let relative = Path::new(name);
        if relative.is_absolute()
            || relative.components().any(|part| {
                matches!(
                    part,
                    std::path::Component::ParentDir
                        | std::path::Component::RootDir
                        | std::path::Component::Prefix(_)
                )
            })
        {
            return Err("Invalid knowledge document path".into());
        }
        let path = self.root.join(relative);
        if !path.starts_with(&self.root) {
            return Err("Invalid knowledge document path".into());
        }
        if needs_extracted_text(&path) {
            let sidecar = extracted_text_path(&path);
            if sidecar.exists() {
                std::fs::remove_file(&sidecar).map_err(|e| e.to_string())?;
            }
        }
        std::fs::remove_file(path).map_err(|e| e.to_string())
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<KnowledgeHit>, String> {
        self.ensure().map_err(|e| e.to_string())?;
        let normalized = normalize(query);
        if normalized.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let tokens = search_tokens(&normalized);
        let mut files = Vec::new();
        collect_documents(&self.root, &self.root, &mut files).map_err(|e| e.to_string())?;
        let mut hits = Vec::new();
        for document in files {
            let source_path = Path::new(&document.path);
            let path = if needs_extracted_text(source_path) {
                extracted_text_path(source_path)
            } else {
                source_path.to_path_buf()
            };
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            if bytes.iter().take(8192).any(|byte| *byte == 0) {
                continue;
            }
            let text = String::from_utf8_lossy(&bytes);
            let title = title_for(&text, source_path);
            for (line, chunk) in chunks(&text, 1400, 2) {
                let lower = normalize(&chunk);
                let score = score_text(&lower, &normalized, &tokens);
                if score == 0 {
                    continue;
                }
                let (hit_line, excerpt, matched_terms) =
                    focused_excerpt(&chunk, line, &normalized, &tokens);
                if excerpt.is_empty() || matched_terms.is_empty() {
                    continue;
                }
                hits.push(KnowledgeHit {
                    source: document.name.clone(),
                    title: title.clone(),
                    line: hit_line,
                    score,
                    text: excerpt,
                    matched_terms,
                });
            }
        }
        hits.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| a.source.cmp(&b.source))
                .then_with(|| a.line.cmp(&b.line))
        });
        // Adjacent chunks overlap by two lines, so the same matching line can
        // otherwise appear twice in the result list.
        let mut seen = HashSet::new();
        hits.retain(|hit| seen.insert((hit.source.clone(), hit.line)));
        hits.truncate(limit);
        Ok(hits)
    }
}

fn collect_documents(
    root: &Path,
    dir: &Path,
    out: &mut Vec<KnowledgeDocument>,
) -> std::io::Result<()> {
    let entries = std::fs::read_dir(dir)?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            collect_documents(root, &path, out)?;
        } else if kind.is_file() && is_supported(&path) && !is_extracted_sidecar(&path) {
            if let Ok(document) = document_info(root, &path) {
                out.push(document);
            }
        }
    }
    Ok(())
}

fn collect_import_sources(path: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.is_dir() {
        for entry in std::fs::read_dir(path).map_err(|e| format!("{}: {e}", path.display()))? {
            let entry = entry.map_err(|e| e.to_string())?;
            collect_import_sources(&entry.path(), out)?;
        }
    } else if meta.is_file() && is_supported(path) {
        out.push(path.to_path_buf());
    }
    Ok(())
}

fn is_supported(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .is_some_and(|extension| SUPPORTED_EXTENSIONS.contains(&extension.as_str()))
}

fn document_info(root: &Path, path: &Path) -> std::io::Result<KnowledgeDocument> {
    let meta = std::fs::metadata(path)?;
    let relative = path.strip_prefix(root).unwrap_or(path);
    let modified = meta
        .modified()
        .ok()
        .map(DateTime::<Utc>::from)
        .map(|time| time.to_rfc3339())
        .unwrap_or_default();
    Ok(KnowledgeDocument {
        name: relative
            .components()
            .map(|part| part.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/"),
        path: path.display().to_string(),
        bytes: meta.len(),
        modified_at: modified,
    })
}

fn needs_extracted_text(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .is_some_and(|extension| matches!(extension.as_str(), "pdf" | "docx"))
}

fn extracted_text_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".extracted.txt");
    PathBuf::from(name)
}

fn is_extracted_sidecar(path: &Path) -> bool {
    path.file_name()
        .map(|name| {
            name.to_string_lossy()
                .to_ascii_lowercase()
                .ends_with(".extracted.txt")
        })
        .unwrap_or(false)
}

fn extract_document(source: &Path) -> Result<String, String> {
    let extension = source
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let text = match extension.as_str() {
        "pdf" => pdf_extract::extract_text(source)
            .map_err(|e| format!("{}: cannot extract PDF text: {e}", source.display()))?,
        "docx" => extract_docx(source)?,
        _ => {
            let bytes = std::fs::read(source).map_err(|e| format!("{}: {e}", source.display()))?;
            if bytes.iter().take(8192).any(|byte| *byte == 0) {
                return Err(format!(
                    "{} is binary, not a supported text document",
                    source.display()
                ));
            }
            String::from_utf8_lossy(&bytes).into_owned()
        }
    };
    if text.trim().is_empty() {
        return Err(format!("{} contains no extractable text", source.display()));
    }
    Ok(text)
}

fn extract_docx(source: &Path) -> Result<String, String> {
    let file = std::fs::File::open(source).map_err(|e| format!("{}: {e}", source.display()))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| format!("{}: invalid DOCX archive: {e}", source.display()))?;
    let mut xml = String::new();
    {
        use std::io::Read;
        let mut document = archive
            .by_name("word/document.xml")
            .map_err(|e| format!("{}: word/document.xml is missing: {e}", source.display()))?;
        document
            .read_to_string(&mut xml)
            .map_err(|e| format!("{}: cannot read DOCX text: {e}", source.display()))?;
    }
    let spaced = xml
        .replace("</w:p>", "\n")
        .replace("</w:tr>", "\n")
        .replace("</w:tc>", "\t")
        .replace("<w:tab/>", "\t")
        .replace("<w:br/>", "\n");
    let mut text = String::with_capacity(spaced.len());
    let mut in_tag = false;
    for ch in spaced.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => text.push(ch),
            _ => {}
        }
    }
    let text = text
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'");
    Ok(text
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n"))
}

fn unique_path(root: &Path, name: &str) -> PathBuf {
    let path = Path::new(name);
    let stem = path
        .file_stem()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "document".into());
    let extension = path
        .extension()
        .map(|value| format!(".{}", value.to_string_lossy()))
        .unwrap_or_default();
    let mut candidate = root.join(name);
    let mut index = 2;
    while candidate.exists() {
        candidate = root.join(format!("{stem}-{index}{extension}"));
        index += 1;
    }
    candidate
}

fn safe_file_name(value: &str) -> Option<String> {
    let name = Path::new(value)
        .file_name()
        .map(|name| name.to_string_lossy().trim().to_string())
        .filter(|name| !name.is_empty())?;
    if name == "." || name == ".." {
        return None;
    }
    let clean: String = name
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            {
                '_'
            } else {
                ch
            }
        })
        .collect();
    Some(clean)
}

fn title_for(text: &str, path: &Path) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.trim_start_matches('#').trim().to_string())
        .filter(|line| !line.is_empty())
        .unwrap_or_else(|| {
            path.file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Document".into())
        })
}

fn chunks(text: &str, max_chars: usize, overlap_lines: usize) -> Vec<(usize, String)> {
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut start = 0;
    while start < lines.len() {
        let mut end = start;
        let mut size = 0;
        while end < lines.len() {
            let next = lines[end].len() + 1;
            if end > start && size + next > max_chars {
                break;
            }
            size += next;
            end += 1;
        }
        let chunk = lines[start..end].join("\n");
        if !chunk.trim().is_empty() {
            out.push((start + 1, chunk));
        }
        if end >= lines.len() {
            break;
        }
        start = end.saturating_sub(overlap_lines).max(start + 1);
    }
    out
}

fn normalize(value: &str) -> String {
    value
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

const EXCERPT_MAX_CHARS: usize = 700;
const EXCERPT_CONTEXT_LINES: usize = 2;

fn score_text(lower: &str, normalized: &str, tokens: &[String]) -> usize {
    // Exact phrase hits are the strongest signal. Cap repeated occurrences so
    // a common word repeated many times cannot bury a specific technical term.
    let mut score = count_matches(lower, normalized).min(3) * 10;
    let mut matched_tokens = 0usize;
    for token in tokens {
        let count = count_matches(lower, token);
        if count > 0 {
            matched_tokens += 1;
            score += count.min(3) * token_weight(token);
        }
    }
    if !tokens.is_empty() && matched_tokens == tokens.len() {
        score += 6;
    }
    score
}

fn token_weight(token: &str) -> usize {
    let base = token.chars().count().clamp(2, 10);
    let technical = token.contains('+')
        || token.contains('_')
        || token.contains('.')
        || token.contains(':')
        || token.chars().any(|ch| ch.is_ascii_digit());
    if technical {
        base * 2
    } else {
        base
    }
}

/// Split a normalized query into ASCII and CJK tokens. Punctuation inside an
/// identifier is kept (`at+csq`, `status_led`, `gpio5_io19`) so an AT command
/// stays one specific term instead of degenerating into common words like
/// `at` or an unrelated `csq` fragment.
fn search_tokens(value: &str) -> Vec<String> {
    fn push_unique(tokens: &mut Vec<String>, token: &str) {
        if !tokens.iter().any(|existing| existing == token) {
            tokens.push(token.to_string());
        }
    }
    fn flush_ascii(ascii: &mut String, tokens: &mut Vec<String>) {
        let trimmed = ascii.trim_matches(|ch| matches!(ch, '.' | ':' | '-' | '_' | '+'));
        if trimmed.len() >= 2 && trimmed.chars().any(|ch| ch.is_ascii_alphanumeric()) {
            push_unique(tokens, trimmed);
        }
        ascii.clear();
    }
    fn flush_cjk(cjk: &mut String, tokens: &mut Vec<String>) {
        if cjk.chars().count() >= 2 {
            push_unique(tokens, cjk);
        }
        cjk.clear();
    }

    let mut tokens = Vec::new();
    let mut ascii = String::new();
    let mut cjk = String::new();
    for ch in value.chars() {
        if is_cjk(ch) {
            flush_ascii(&mut ascii, &mut tokens);
            cjk.push(ch);
        } else if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | ':' | '+') {
            flush_cjk(&mut cjk, &mut tokens);
            ascii.push(ch);
        } else {
            flush_ascii(&mut ascii, &mut tokens);
            flush_cjk(&mut cjk, &mut tokens);
        }
    }
    flush_ascii(&mut ascii, &mut tokens);
    flush_cjk(&mut cjk, &mut tokens);
    // Natural-language question wrappers add noise without narrowing the
    // result. Drop them only when a real query term remains.
    if tokens.iter().any(|token| !is_query_filler(token)) {
        tokens.retain(|token| !is_query_filler(token));
    }
    tokens
}

fn is_query_filler(token: &str) -> bool {
    matches!(
        token,
        "a" | "an"
            | "the"
            | "is"
            | "are"
            | "was"
            | "were"
            | "be"
            | "of"
            | "to"
            | "for"
            | "in"
            | "on"
            | "with"
            | "and"
            | "or"
            | "what"
            | "which"
            | "how"
            | "does"
            | "do"
            | "can"
            | "please"
            | "explain"
            | "describe"
            | "meaning"
            | "usage"
            | "是什么"
            | "什么意思"
            | "是什么意思"
            | "怎么"
            | "怎么样"
            | "怎么用"
            | "如何"
            | "请问"
            | "查询"
            | "查一下"
            | "说明"
            | "解释"
            | "用法"
            | "作用"
            | "吗"
            | "呢"
    )
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x2E80..=0x9FFF
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFFEF
            | 0x20000..=0x2FA1F
    )
}

/// Count occurrences of `needle` in a lowercased chunk. ASCII needles must not
/// touch another ASCII letter: `at` matches `AT+CSQ` but not `data` or
/// `status`, while `gpio` still matches `GPIO5_IO19`.
fn count_matches(haystack: &str, needle: &str) -> usize {
    if needle.is_empty() {
        return 0;
    }
    if !needle.is_ascii() {
        return haystack.matches(needle).count();
    }
    let bytes = haystack.as_bytes();
    let mut count = 0;
    let mut from = 0;
    while let Some(relative) = haystack[from..].find(needle) {
        let start = from + relative;
        let end = start + needle.len();
        let before = start == 0 || !bytes[start - 1].is_ascii_alphabetic();
        let after = end >= bytes.len() || !bytes[end].is_ascii_alphabetic();
        if before && after {
            count += 1;
            from = end;
        } else {
            from = start + 1;
        }
    }
    count
}

fn focused_excerpt(
    chunk: &str,
    start_line: usize,
    normalized: &str,
    tokens: &[String],
) -> (usize, String, Vec<String>) {
    let lines: Vec<&str> = chunk.lines().collect();
    if lines.is_empty() {
        return (start_line, String::new(), Vec::new());
    }
    let mut best_index = 0usize;
    let mut best_score = 0usize;
    for (index, line) in lines.iter().enumerate() {
        let score = score_text(&normalize(line), normalized, tokens);
        if score > best_score {
            best_score = score;
            best_index = index;
        }
    }
    if best_score == 0 {
        best_index = lines
            .iter()
            .position(|line| {
                let lower = normalize(line);
                count_matches(&lower, normalized) > 0
                    || tokens.iter().any(|token| count_matches(&lower, token) > 0)
            })
            .unwrap_or(0);
    }
    let excerpt = excerpt_around(&lines, best_index, normalized, tokens);
    let matched_terms = matched_terms_in_text(&excerpt, normalized, tokens);
    (start_line + best_index, excerpt, matched_terms)
}

fn excerpt_around(lines: &[&str], center: usize, normalized: &str, tokens: &[String]) -> String {
    let center_len = lines[center].chars().count();
    if center_len > EXCERPT_MAX_CHARS {
        return clip_line_around_match(lines[center], normalized, tokens, EXCERPT_MAX_CHARS);
    }
    let mut start = center;
    let mut end = center + 1;
    let mut size = center_len;
    for _ in 0..EXCERPT_CONTEXT_LINES {
        if start == 0 {
            break;
        }
        let next = lines[start - 1].chars().count() + 1;
        if size + next > EXCERPT_MAX_CHARS {
            break;
        }
        start -= 1;
        size += next;
    }
    for _ in 0..EXCERPT_CONTEXT_LINES {
        if end >= lines.len() {
            break;
        }
        let next = lines[end].chars().count() + 1;
        if size + next > EXCERPT_MAX_CHARS {
            break;
        }
        size += next;
        end += 1;
    }
    lines[start..end].join("\n")
}

fn clip_line_around_match(
    line: &str,
    normalized: &str,
    tokens: &[String],
    max_chars: usize,
) -> String {
    let lower = line.to_lowercase();
    let mut byte_index = None;
    for needle in std::iter::once(normalized).chain(tokens.iter().map(String::as_str)) {
        if needle.is_empty() {
            continue;
        }
        if let Some(index) = lower.find(needle) {
            byte_index = Some(byte_index.map_or(index, |current: usize| current.min(index)));
        }
    }
    let match_char = byte_index
        .map(|index| lower[..index].chars().count())
        .unwrap_or(0);
    let chars: Vec<char> = line.chars().collect();
    if chars.len() <= max_chars {
        return line.to_string();
    }
    let start = match_char
        .saturating_sub(max_chars / 3)
        .min(chars.len().saturating_sub(max_chars));
    let end = (start + max_chars).min(chars.len());
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(chars[start..end].iter());
    if end < chars.len() {
        out.push('…');
    }
    out
}

fn matched_terms_in_text(text: &str, normalized: &str, tokens: &[String]) -> Vec<String> {
    let lower = normalize(text);
    let mut out = Vec::new();
    if normalized.contains(' ') && count_matches(&lower, normalized) > 0 {
        out.push(normalized.to_string());
    }
    for token in tokens {
        if count_matches(&lower, token) > 0 && !out.iter().any(|existing| existing == token) {
            out.push(token.clone());
        }
    }
    out.sort_by(|a, b| {
        b.chars()
            .count()
            .cmp(&a.chars().count())
            .then_with(|| a.cmp(b))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> tempfile::TempDir {
        let base = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join("doc-kb-tests");
        std::fs::create_dir_all(&base).unwrap();
        tempfile::Builder::new()
            .prefix("d")
            .tempdir_in(base)
            .unwrap()
    }

    #[test]
    fn import_chunks_and_search_with_source() {
        let dir = temp_dir();
        let source = dir.path().join("imx8mp-pinmux.md");
        std::fs::write(
            &source,
            "# i.MX8MP pinmux\n\nSTATUS_LED uses GPIO5_IO19.\n\nUART2 uses GPIO5_IO24.",
        )
        .unwrap();
        let store = KnowledgeStore::new(dir.path().join("knowledge"));
        let imported = store.import_paths(&[source]).unwrap();
        assert_eq!(imported.len(), 1);
        let hits = store.search("STATUS_LED gpio", 5).unwrap();
        assert_eq!(hits[0].source, "imx8mp-pinmux.md");
        assert!(hits[0].text.contains("GPIO5_IO19"));
        assert!(hits[0].line >= 1);
        assert!(store
            .list()
            .unwrap()
            .iter()
            .any(|item| item.name == "imx8mp-pinmux.md"));
    }

    #[test]
    fn duplicate_imports_do_not_overwrite() {
        let dir = temp_dir();
        let source = dir.path().join("notes.txt");
        std::fs::write(&source, "alpha").unwrap();
        let store = KnowledgeStore::new(dir.path().join("knowledge"));
        store.import_paths(&[source.clone()]).unwrap();
        store.import_paths(&[source]).unwrap();
        let names: Vec<String> = store
            .list()
            .unwrap()
            .into_iter()
            .map(|item| item.name)
            .collect();
        assert!(names.contains(&"notes.txt".into()));
        assert!(names.contains(&"notes-2.txt".into()));
    }

    #[test]
    fn docx_is_extracted_and_searchable() {
        use std::io::Write;
        let dir = temp_dir();
        let source = dir.path().join("board-notes.docx");
        let file = std::fs::File::create(&source).unwrap();
        let mut archive = zip::ZipWriter::new(file);
        archive
            .start_file(
                "word/document.xml",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
        archive
            .write_all(br#"<w:document><w:body><w:p><w:r><w:t>BOOT_LED uses GPIO3_IO12</w:t></w:r></w:p></w:body></w:document>"#)
            .unwrap();
        archive.finish().unwrap();
        let store = KnowledgeStore::new(dir.path().join("knowledge"));
        let imported = store.import_paths(&[source]).unwrap();
        assert_eq!(imported[0].name, "board-notes.docx");
        assert!(dir
            .path()
            .join("knowledge")
            .join("board-notes.docx.extracted.txt")
            .is_file());
        let hits = store.search("BOOT_LED GPIO3_IO12", 5).unwrap();
        assert!(hits.iter().any(|hit| hit.text.contains("GPIO3_IO12")));
    }

    #[test]
    fn traversal_and_binary_files_are_rejected() {
        let dir = temp_dir();
        let binary = dir.path().join("bad.txt");
        std::fs::write(&binary, [0, 1, 2, 3]).unwrap();
        let store = KnowledgeStore::new(dir.path().join("knowledge"));
        assert!(store.import_paths(&[binary]).is_err());
        assert!(store.delete("../desktop-profile.json").is_err());
    }

    #[test]
    fn mixed_script_queries_ignore_at_inside_english_words() {
        let dir = temp_dir();
        let store = KnowledgeStore::new(dir.path().join("knowledge"));
        store
            .import_text(
                "status.md",
                "# Status\nThe data rate and configuration state are stable.",
            )
            .unwrap();
        store
            .import_text("at.md", "# AT commands\nAT+CSQ reports the signal quality.")
            .unwrap();
        let hits = store.search("at+csq是什么意思", 5).unwrap();
        assert_eq!(hits.len(), 1, "status/data must not match the `at` token");
        assert_eq!(hits[0].source, "at.md");
    }

    #[test]
    fn at_command_search_does_not_match_common_words_or_loose_fragments() {
        let dir = temp_dir();
        let store = KnowledgeStore::new(dir.path().join("knowledge"));
        store
            .import_text(
                "noise.md",
                "# Notes\nThe modem at startup checks data, status and CSQ alone.",
            )
            .unwrap();
        store
            .import_text(
                "modem.md",
                "# Modem commands\nAT+CSQ reports the signal quality.",
            )
            .unwrap();

        let hits = store.search("AT+CSQ", 10).unwrap();
        assert_eq!(hits.len(), 1, "AT+CSQ must stay one technical term");
        assert_eq!(hits[0].source, "modem.md");
        assert_eq!(hits[0].matched_terms, vec!["at+csq".to_string()]);
    }

    #[test]
    fn search_focuses_on_the_matching_line_and_returns_a_renderable_highlight() {
        let dir = temp_dir();
        let store = KnowledgeStore::new(dir.path().join("knowledge"));
        let mut text = String::from("# Modem manual\n");
        for index in 2..80 {
            text.push_str(&format!("background line {index}\n"));
        }
        text.push_str("AT+CSQ reports the signal quality.\n");
        for index in 81..140 {
            text.push_str(&format!("trailing line {index}\n"));
        }
        store.import_text("modem.md", &text).unwrap();

        let hits = store.search("AT+CSQ", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].line, 80, "line should point at the matching row");
        assert!(hits[0].text.contains("AT+CSQ"));
        assert!(
            hits[0].text.lines().count() <= 5,
            "excerpt should stay focused"
        );
        assert_eq!(hits[0].matched_terms, vec!["at+csq".to_string()]);
    }

    #[test]
    fn chinese_queries_match_chinese_documents() {
        let dir = temp_dir();
        let store = KnowledgeStore::new(dir.path().join("knowledge"));
        store
            .import_text("notes.md", "# 模组说明\nAT+CSQ 用于查询信号质量。")
            .unwrap();
        let hits = store.search("at+csq 信号质量 是什么意思", 5).unwrap();
        assert!(!hits.is_empty());
        assert!(hits[0].text.contains("AT+CSQ"));
    }

    #[test]
    fn long_lines_are_split_without_losing_the_match() {
        let dir = temp_dir();
        let source = dir.path().join("register-map.txt");
        let mut text = String::new();
        for index in 0..180 {
            text.push_str(&format!("register {index} value 0x{index:04x}\n"));
        }
        std::fs::write(source, text).unwrap();
        let store = KnowledgeStore::new(dir.path().join("knowledge"));
        store
            .import_paths(&[dir.path().join("register-map.txt")])
            .unwrap();
        let hits = store.search("register 173", 10).unwrap();
        assert!(hits.iter().any(|hit| hit.text.contains("register 173")));
    }
}
