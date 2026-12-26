use std::{
    collections::HashSet,
    fs::read_to_string,
    hash::RandomState,
    io::{ErrorKind, Result},
    sync::atomic::{AtomicBool, Ordering::Relaxed},
};

use hashbrown::{HashMap, hash_map::EntryRef};
use ignore::WalkBuilder;
use untitled_search::Literal;
use untitled_store::{
    self as store,
    chat::{path, search},
    checkpoint,
};

use super::{Entry, Scope, Target};
use crate::editor::{
    archive,
    archive::{Kind, describe, visit},
    revision_sqlite::decode_editor,
};

// The close list also contains saved files and disconnected browser tabs. Never use
// it directly as a list of chat permissions.
fn documents(
    scope: &Scope,
    history: bool,
    all_scratch: bool,
    cancelled: &AtomicBool,
) -> Result<Vec<String>> {
    if cancelled.load(Relaxed)
        || (!history && !all_scratch && scope.closed.is_empty())
        || !scope.db.try_exists()?
    {
        return Ok(Vec::new());
    }
    let mut visible = HashSet::new();
    if history && let Some(root) = &scope.project {
        for entry in WalkBuilder::new(root).require_git(false).build().flatten() {
            if cancelled.load(Relaxed) {
                return Ok(Vec::new());
            }
            if entry.file_type().is_some_and(|ty| ty.is_file()) {
                visible.insert(entry.into_path());
            }
        }
    }

    // Keep only IDs across the transaction: replay opens a separate store runtime
    // and must not block the listing transaction while the result channel is full.
    let ids = store::documents(&scope.db, |doc| {
        if cancelled.load(Relaxed) {
            return Err(ErrorKind::Interrupted.into());
        }
        let open = scope.open.contains_key(&doc.id);
        let closed = !open
            && (doc.closed && (scope.closed.contains_key(&doc.id) || all_scratch)
                || all_scratch && scope.closed.contains_key(&doc.id));
        if !(closed || history && (open || !visible.is_empty())) {
            return Ok(None);
        }
        let (entry, in_project) = archive::Entry::decode(doc, &visible)?;
        let allowed = match entry.kind {
            Kind::Scratch => closed || history && open,
            Kind::Saved => history && (open || in_project),
            Kind::GhostText => false,
        };
        Ok(allowed.then_some(entry.id))
    });
    if cancelled.load(Relaxed) {
        return Ok(Vec::new());
    }
    Ok(ids?.into_iter().flatten().collect())
}

pub(super) fn archived(
    scope: &Scope,
    query: &str,
    history: bool,
    cancelled: &AtomicBool,
    mut send: impl FnMut(Entry) -> bool,
) -> Result<()> {
    let literal = Literal::new(query)?;
    for id in documents(scope, history, !history && scope.all_scratch, cancelled)? {
        if cancelled.load(Relaxed) {
            break;
        }
        let doc = checkpoint(&scope.db, &id)?;
        let editor = decode_editor(&doc.state)?;
        let (kind, title) = describe(&editor);
        if kind == Kind::GhostText {
            continue;
        }
        let workspace = if kind == Kind::Scratch {
            scope.closed.get(&id).unwrap_or(&scope.workspace)
        } else {
            &scope.workspace
        };
        if !history {
            if (!doc.closed && !scope.all_scratch) || kind != Kind::Scratch {
                continue;
            }
            for (line, content) in editor.buffer.text().lines().enumerate() {
                if cancelled.load(Relaxed) {
                    return Ok(());
                }
                if let Some(at) = literal.find(content)
                    && !send(Entry::matched(
                        format!("Closed · {workspace} · {title}").into(),
                        Target::Closed(id.clone()),
                        line,
                        content,
                        at,
                    ))
                {
                    return Ok(());
                }
            }
            continue;
        }

        // The stored head can lag unsaved edits or an external change on disk.
        let current = if let Some(live) = scope.open.get(&id) {
            live.clone()
        } else if kind == Kind::Saved {
            let Ok(text) = read_to_string(&editor.path) else {
                continue;
            };
            text.into()
        } else {
            editor.buffer.snapshot()
        };
        // Unchanged lines recur across revisions. Own each matching line only once.
        let mut seen = HashMap::<String, (), RandomState>::default();
        for content in current.lines() {
            if cancelled.load(Relaxed) {
                return Ok(());
            }
            if literal.find(content).is_some() {
                seen.entry_ref(content).or_insert(());
            }
        }
        let mut running = true;
        visit(&scope.db, &id, |node, text| {
            let revision = node.ids.0;
            if cancelled.load(Relaxed) {
                return false;
            }
            for (line, content) in text.lines().enumerate() {
                if cancelled.load(Relaxed) {
                    return false;
                }
                if let Some(at) = literal.find(content)
                    && let EntryRef::Vacant(entry) = seen.entry_ref(content)
                {
                    entry.insert(());
                    running = send(Entry::matched(
                        format!("History · {workspace} · {title} · r{revision}").into(),
                        Target::Revision(id.clone(), revision),
                        line,
                        content,
                        at,
                    ));
                    if !running {
                        return false;
                    }
                }
            }
            true
        })?;
        if !running {
            break;
        }
    }
    Ok(())
}

pub(super) fn conversations(
    scope: &Scope,
    query: &str,
    excluded: Option<(i64, usize)>,
    cancelled: &AtomicBool,
    mut send: impl FnMut(Entry) -> bool,
) -> Result<()> {
    const PAGE: i64 = 64;
    if cancelled.load(Relaxed) || !path(&scope.db).try_exists()? {
        return Ok(());
    }
    let ids = if let Some(root) = &scope.project {
        vec![format!("project:{}", root.display())]
    } else {
        let mut ids = documents(scope, false, false, cancelled)?;
        ids.extend(scope.open.keys().cloned());
        ids
    };
    let mut cursor = 0;
    while !ids.is_empty() && !cancelled.load(Relaxed) {
        let page = search(&scope.db, 0, &ids, query, cursor, PAGE)?;
        let count = page.len() as i64;
        for hit in page {
            if cancelled.load(Relaxed) {
                return Ok(());
            }
            let thread = hit.conversation_id;
            let Ok(position) = usize::try_from(hit.position) else {
                continue;
            };
            if excluded == Some((thread, position)) {
                continue;
            }
            // SQLite clips long messages to a 400-character excerpt around the match.
            let at = hit.text.find(query).map_or(0..0, |start| start..start + query.len());
            if !send(Entry::matched(
                format!("Chat · {} · #{thread} · message {}", scope.workspace, position + 1).into(),
                Target::Chat(thread, position),
                0,
                &hit.text,
                at,
            )) {
                return Ok(());
            }
        }
        if count < PAGE {
            break;
        }
        cursor += count;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    #[cfg(test)]
    use untitled_store::chat::Message;
    #[cfg(test)]
    use untitled_store::chat::Role;
    #[cfg(test)]
    use untitled_store::chat::Store;
    #[cfg(test)]
    use untitled_store::chat::Thread;
    #[cfg(test)]
    use untitled_store::chat::path;

    use super::*;
    use crate::{
        editor::session::{LastTab, Session},
        test_support::tempdir,
    };

    fn scope(root: &Path) -> Scope {
        Scope {
            db: root.join("session.sqlite"),
            project: None,
            open: Default::default(),
            closed: Default::default(),
            workspace: "Scratch".into(),
            all_scratch: false,
        }
    }

    #[test]
    fn closed_search_requires_membership_and_history_omits_current_lines() -> Result<()> {
        let dir = tempdir()?;
        let mut scope = scope(dir.path());
        let mut session = Session::restore(&scope.db)?;
        session.add(None)?;
        let editor = session.active();
        let id = editor.persistent_document_id().unwrap().to_owned();
        editor.replace(0, 0, "match old\nmatch old\nmatch current");
        editor.replace(0, 20, "");
        session.close_tab(&scope.db, LastTab::NewScratch)?;
        let cancelled = AtomicBool::new(false);
        archived(&scope, "match", false, &cancelled, |_| panic!("unrelated scratch"))?;
        scope.closed.insert(id.clone(), scope.workspace.clone());
        for (history, expected) in [(false, "match current"), (true, "match old")] {
            let mut hits = Vec::new();
            archived(&scope, "match", history, &cancelled, |Entry { hit, target }| {
                match target {
                    Target::Closed(doc) if !history => assert_eq!(doc, id),
                    Target::Revision(doc, _) if history => assert_eq!(doc, id),
                    _ => panic!("wrong source"),
                }
                hits.push(hit.excerpt.snippet);
                true
            })?;
            assert_eq!(hits, [expected]);
        }
        Ok(())
    }

    #[test]
    fn project_chat_pages_only_the_project_thread_and_obeys_stop() -> Result<()> {
        let dir = tempdir()?;
        let mut scope = scope(dir.path());
        scope.project = Some(dir.path().into());
        scope.open.insert("other".into(), Default::default());
        let mut store = Store::open(&path(&scope.db))?;
        let message = Message::new(Role::User, "猫 Match");
        store.save(&mut Thread {
            document: Some("other".into()),
            messages: vec![message.clone()],
            ..Default::default()
        })?;
        let mut thread = Thread {
            document: Some(format!("project:{}", dir.path().display())),
            messages: vec![message; 70],
            ..Default::default()
        };
        store.save(&mut thread)?;
        let cancelled = AtomicBool::new(false);
        conversations(&scope, "match", None, &cancelled, |_| panic!("case mismatch"))?;
        for limit in [1, 71] {
            let mut positions = Vec::new();
            conversations(&scope, "Match", None, &cancelled, |Entry { hit, target }| {
                let Target::Chat(id, position) = target else { panic!("wrong source") };
                assert_eq!(id, thread.id);
                assert_eq!(&hit.excerpt.snippet[hit.excerpt.highlight], "Match");
                positions.push(position);
                positions.len() < limit
            })?;
            assert!(positions.into_iter().eq((0..70).rev().take(limit)));
        }
        Ok(())
    }
}
