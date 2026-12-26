#[cfg(test)]
use std::fs::write;
use std::{
    cell::LazyCell,
    collections::{HashMap, HashSet},
    io::Result,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
};

use grep_searcher::{BinaryDetection, SearcherBuilder, sinks::UTF8};
use ignore::WalkBuilder;
#[cfg(test)]
use tempfile::tempdir;
use untitled_search::Literal;

use super::{Hit, Live};

const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;

pub(super) fn scan(
    root: &Path,
    query: &str,
    open: &HashMap<PathBuf, Arc<Live>>,
    cancelled: &AtomicBool,
    mut send: impl FnMut(Hit) -> bool,
) -> Result<()> {
    let matcher = Literal::new(query)?;
    let mut searcher = SearcherBuilder::new()
        .line_number(true)
        .binary_detection(BinaryDetection::quit(0))
        .heap_limit(Some(MAX_FILE_BYTES as usize * 2))
        .build();
    let mut running = true;
    let mut scanned = HashSet::with_capacity(open.len());
    root.read_dir()?;
    for entry in
        WalkBuilder::new(root).require_git(false).sort_by_file_path(Path::cmp).build().flatten()
    {
        if !running || cancelled.load(Relaxed) {
            break;
        }
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        let shared_path = LazyCell::new(|| Arc::<Path>::from(path));
        let sink = UTF8(|number, content: &str| {
            if cancelled.load(Relaxed) {
                return Ok(false);
            }
            let Some(m) = matcher.find(content) else {
                return Ok(true);
            };
            running = send(Hit::matched(Arc::clone(&shared_path), number as usize - 1, content, m));
            Ok(running)
        });
        if let Some((key, tab)) = open.get_key_value(path) {
            scanned.insert(key);
            let _ = searcher.search_slice(matcher.regex(), tab.text.as_bytes(), sink);
        } else if entry.metadata().is_ok_and(|m| m.len() <= MAX_FILE_BYTES) {
            let _ = searcher.search_path(matcher.regex(), path, sink);
        }
    }
    // A new or ignored file can still have a live tab in this workspace.
    for (path, tab) in open {
        if scanned.contains(path) || !path.starts_with(root) {
            continue;
        }
        let shared = Arc::<Path>::from(path.as_path());
        for (line, content) in tab.text.lines().enumerate() {
            if !running || cancelled.load(Relaxed) {
                return Ok(());
            }
            if let Some(at) = matcher.find(content) {
                running = send(Hit::matched(shared.clone(), line, content, at));
            }
        }
    }
    Ok(())
}

#[test]
fn searches_each_open_file_once_even_when_the_walk_skips_it() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path().join("book");
    std::fs::create_dir(&root)?;
    write(root.join(".gitignore"), "ignored.md\n")?;
    write(root.join("ignored.md"), "stale")?;
    write(root.join("saved.md"), "stale")?;
    let paths = [
        root.join("saved.md"),
        root.join("ignored.md"),
        root.join("new.md"),
        dir.path().join("outside.md"),
    ];
    let open = paths
        .iter()
        .enumerate()
        .map(|(index, path)| {
            (
                path.clone(),
                Arc::new(Live { id: None, index, text: Arc::new(format!("live {index}")) }),
            )
        })
        .collect();
    let mut hits = Vec::new();
    scan(&root, "live", &open, &AtomicBool::new(false), |hit| {
        hits.push(hit.path.to_path_buf());
        true
    })?;
    assert_eq!(hits[0], paths[0]);
    hits[1..].sort();
    assert_eq!(hits, paths[..3]);
    Ok(())
}

#[test]
fn searches_in_path_order_with_live_text_and_a_global_limit() -> Result<()> {
    let dir = tempdir()?;
    let first = dir.path().join("a");
    let second = dir.path().join("b");
    write(&second, "[猫]\n".repeat(1100))?;
    write(&first, "stale")?;
    let live = Live { id: None, index: 0, text: Arc::new("e\u{301}犬[猫]".to_owned()) };
    let mut hits = Vec::new();
    scan(
        dir.path(),
        "[猫]",
        &HashMap::from([(first.clone(), Arc::new(live))]),
        &AtomicBool::new(false),
        |hit| {
            hits.push(hit);
            hits.len() < 1000
        },
    )?;
    assert_eq!(hits.len(), 1000);
    assert_eq!(hits[0].path.as_ref(), first);
    let excerpt = &hits[0].excerpt;
    assert_eq!((hits[0].line, excerpt.column), (0, 2));
    assert_eq!(&excerpt.snippet[excerpt.highlight.clone()], "[猫]");
    assert_eq!(hits[999].path.as_ref(), second);
    assert!(Arc::ptr_eq(&hits[1].path, &hits[999].path));
    assert_eq!(hits[999].line, 998);
    Ok(())
}
