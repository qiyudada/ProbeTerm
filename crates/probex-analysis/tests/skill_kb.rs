//! Port of tests/test_skill_kb.py.

use probex_analysis::skill_kb::{CorpusRoot, SkillKnowledgeBase, BUILTIN_PREFIX};

#[test]
fn skill_search_returns_markdown_match() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Ql_UART_Open.md"),
        "# Ql_UART_Open\n\nOpen UART port.\n",
    )
    .unwrap();
    let results = SkillKnowledgeBase::for_dir(dir.path()).search("UART", 10);
    assert!(!results.is_empty());
    assert_eq!(results[0].title, "Ql_UART_Open");
}

#[test]
fn same_relative_path_prefers_the_earlier_root() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    let bundled = dir.path().join("bundled");
    for (root, title) in [
        (&workspace, "Local UART notes"),
        (&bundled, "Bundled UART notes"),
    ] {
        std::fs::create_dir_all(root.join("skills")).unwrap();
        std::fs::write(
            root.join("skills").join("uart.md"),
            format!("# {title}\n\nUART details.\n"),
        )
        .unwrap();
    }
    let kb = SkillKnowledgeBase::new(vec![
        CorpusRoot::Dir(workspace.clone()),
        CorpusRoot::Dir(bundled),
    ]);
    let results = kb.search("UART", 10);
    assert_eq!(
        results.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(),
        vec!["Local UART notes"]
    );
    assert_eq!(results[0].path, workspace.join("skills").join("uart.md"));
}

#[test]
fn unique_files_from_every_root_are_kept() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    let bundled = dir.path().join("bundled");
    std::fs::create_dir_all(workspace.join("commands")).unwrap();
    std::fs::write(
        workspace.join("commands").join("quick-at.md"),
        "# Quick\n\nAT+UART\n",
    )
    .unwrap();
    std::fs::create_dir_all(bundled.join("skills")).unwrap();
    std::fs::write(
        bundled.join("skills").join("uart.md"),
        "# SDK UART\n\nUART docs.\n",
    )
    .unwrap();
    let kb = SkillKnowledgeBase::new(vec![CorpusRoot::Dir(workspace), CorpusRoot::Dir(bundled)]);
    let mut titles: Vec<String> = kb.search("UART", 10).into_iter().map(|r| r.title).collect();
    titles.sort();
    assert_eq!(titles, vec!["Quick", "SDK UART"]);
}

#[test]
fn workspace_corpus_includes_the_bundled_reference() {
    // Upstream searches "Quectel", which the bundled corpus does not contain
    // (that Python test fails on main); "error" exercises the same path.
    let dir = tempfile::tempdir().unwrap();
    let results = SkillKnowledgeBase::for_workspace(dir.path()).search("error", 10);
    assert!(!results.is_empty());
    assert!(results.iter().all(|r| r.path.starts_with(BUILTIN_PREFIX)));
}

#[test]
fn workspace_copy_overrides_the_builtin_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("knowledge")).unwrap();
    std::fs::write(
        dir.path().join("knowledge").join("error-codes.md"),
        "# Local codes\n\nerror 1\n",
    )
    .unwrap();
    let results = SkillKnowledgeBase::for_workspace(dir.path()).search("error", 10);
    let codes: Vec<_> = results
        .iter()
        .filter(|r| r.path.ends_with("error-codes.md"))
        .collect();
    assert_eq!(codes.len(), 1);
    assert_eq!(codes[0].title, "Local codes");
}
