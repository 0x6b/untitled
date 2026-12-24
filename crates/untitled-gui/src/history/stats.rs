use std::{
    cell::RefCell,
    collections::HashMap,
    io::Result,
    ops::Range,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc,
        mpsc::{Sender, channel},
    },
    thread::spawn,
};

use imara_diff::{Algorithm, Diff, InternedInput, Token};
use rune::AppHandle;
use unicode_segmentation::UnicodeSegmentation;
use untitled_core::editor::archive::read;
use untitled_network::ProjectReader;

use super::{HistoryFile, Version, Workspace, commit_text, line_diff};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Counts {
    Pending,
    Ready(u32, u32),
    Unavailable,
}

type StatsRequest = (String, Arc<HistoryFile>, Version, i64);

#[derive(Default)]
pub(super) struct Stats {
    queue: Option<Sender<StatsRequest>>,
    cache: RefCell<HashMap<String, Counts>>,
    pub(super) excerpts: Rc<RefCell<HashMap<String, String>>>,
}

// Refine just the first meaningful line change, not the whole manuscript.
fn excerpt(lines: &InternedInput<&str>, diff: &Diff) -> String {
    let mut chars = InternedInput::default();
    for hunk in diff.hunks() {
        let before = &lines.before[hunk.before.start as usize..hunk.before.end as usize];
        let after = &lines.after[hunk.after.start as usize..hunk.after.end as usize];
        let graphemes = |token: &Token| lines.interner[*token].graphemes(true);
        if before.is_empty() || after.is_empty() {
            let (sign, tokens) = if before.is_empty() { ("+", after) } else { ("−", before) };
            if let Some(line) = tokens
                .iter()
                .map(|&t| lines.interner[t].trim())
                .find(|s| !s.is_empty())
            {
                return format!("{sign} {}", shorten(line.graphemes(true)));
            }
            continue;
        }
        chars.update_before(before.iter().flat_map(graphemes));
        chars.update_after(after.iter().flat_map(graphemes));
        let changes = Diff::compute(Algorithm::Myers, &chars);
        for change in changes.hunks() {
            let part = |tokens: &[Token], range: Range<u32>| {
                let tokens = &tokens[range.start as usize..range.end as usize];
                shorten(tokens.iter().map(|&t| chars.interner[t]))
            };
            let old = part(&chars.before, change.before);
            let new = part(&chars.after, change.after);
            match (old.is_empty(), new.is_empty()) {
                (true, true) => continue,
                (true, false) => return format!("+ {new}"),
                (false, true) => return format!("− {old}"),
                _ => return format!("{old} → {new}"),
            };
        }
    }
    if diff.hunks().next().is_none() { "No changes" } else { "Whitespace" }.into()
}

fn shorten<'a>(parts: impl Iterator<Item = &'a str>) -> String {
    let mut parts = parts.skip_while(|s| s.trim().is_empty());
    let text: String = parts.by_ref().take(40).collect();
    let mut text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if parts.next().is_some() {
        text.push('…');
    }
    text
}

#[test]
fn excerpts_show_only_the_first_changed_span() {
    for (before, after, expected) in [
        ("港まで十分だった。", "港まで五分だった。", "十 → 五"),
        ("海が見えた。", "青い海が見えた。", "+ 青い"),
        ("海がよく見えた。", "海が見えた。", "− よく"),
        ("朝は寒い。夜は暗い。", "朝は暑い。夜は明るい。", "寒 → 暑"),
        ("a👩‍💻b", "a👩‍🚀b", "👩‍💻 → 👩‍🚀"),
        ("a\n", "a\n\n追記\n", "+ 追記"),
        ("空 白", "空白", "Whitespace"),
    ] {
        let input = InternedInput::new(before, after);
        assert_eq!(excerpt(&input, &line_diff(&input)), expected);
    }
}

impl Stats {
    // Only virtual rows requested by the tree enqueue work. One reader per panel
    // keeps rapid scrolling from starting a thread for every revision.
    pub(super) fn start(
        db: PathBuf,
        scan: &Arc<()>,
        handle: AppHandle<Workspace>,
        reader: Option<ProjectReader>,
    ) -> Self {
        let (queue, requests) = channel::<StatsRequest>();
        let ticket = Arc::downgrade(scan);
        spawn(move || {
            for (key, file, version, parent) in requests {
                let path = &file.path;
                let local = |id| {
                    if id == 0 { Ok(String::new()) } else { read(&db, &file.document, id) }
                };
                if ticket.upgrade().is_none() {
                    break;
                }
                let result = (|| -> Result<_> {
                    let local_only = matches!(version, Version::Local(_));
                    let (before, after) = match version {
                        Version::Local(id) => (local(parent)?, local(id)?),
                        Version::Commit(v) => (
                            commit_text(reader.as_ref(), path, &v, true)?,
                            commit_text(reader.as_ref(), path, &v, false)?,
                        ),
                        Version::Current => unreachable!(),
                    };
                    let input = InternedInput::new(before.as_str(), after.as_str());
                    let diff = line_diff(&input);
                    let counts = Counts::Ready(diff.count_additions(), diff.count_removals());
                    Ok((counts, local_only.then(|| excerpt(&input, &diff))))
                })();
                let pending = ticket.clone();
                handle.update_if(move |s, _| {
                    if pending.upgrade().is_none() {
                        return false;
                    }
                    let stats = &mut s.history.stats;
                    let (counts, excerpt) = result.unwrap_or((Counts::Unavailable, None));
                    if let Some(text) = excerpt {
                        stats.excerpts.borrow_mut().insert(key.clone(), text);
                    }
                    stats.cache.get_mut().insert(key, counts);
                    true
                });
            }
        });
        Self { queue: Some(queue), ..Default::default() }
    }

    pub(super) fn get(
        &self,
        key: &str,
        file: &Arc<HistoryFile>,
        version: &Version,
        parent: i64,
    ) -> Counts {
        let mut cache = self.cache.borrow_mut();
        if let Some(&counts) = cache.get(key) {
            return counts;
        }
        let Some(queue) = &self.queue else { return Counts::Unavailable };
        if queue
            .send((key.to_owned(), file.clone(), version.clone(), parent))
            .is_err()
        {
            return Counts::Unavailable;
        }
        cache.insert(key.to_owned(), Counts::Pending);
        Counts::Pending
    }
}
