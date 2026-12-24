use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet, hash_map},
    fmt::Write as _,
    path::Path,
    sync::Arc,
};

use jiff::{Timestamp, ZonedDateTime, civil::Date};
use rune_kit::TreeModel;

use super::{Entry, History, HistoryFile, Version};

const IDLE_MS: i64 = 10 * 60 * 1000;

impl Entry {
    fn new(stamp: &str, title: &str) -> Self {
        Self {
            label: format!("{stamp} {title}").trim().to_owned(),
            stamp: stamp.into(),
            compact: Default::default(),
            file: Default::default(),
            version: None,
            commit: None,
            parent: 0,
        }
    }

    pub(super) fn row_label(&self) -> String {
        let skip = self.compact.get();
        if skip == 0 { self.label.clone() } else { format!("     {}", &self.label[skip..]) }
    }
}

pub(super) fn day_label(today: Date, day: Date) -> String {
    match today.since(day).unwrap().get_days() {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        n @ 2..=6 => format!("{n} days ago"),
        _ if today.year() == day.year() => day.strftime("%m-%d").to_string(),
        _ => day.to_string(),
    }
}

fn local(now: &ZonedDateTime, time: i64) -> ZonedDateTime {
    Timestamp::from_millisecond(time)
        .unwrap_or(Timestamp::UNIX_EPOCH)
        .to_zoned_datetime(now.time_zone().clone())
}

fn clock(now: &ZonedDateTime, time: i64) -> String {
    local(now, time).strftime("%H:%M").to_string()
}

enum Event {
    Edit(usize),
    Commit(Vec<usize>),
}

impl History {
    pub(super) fn base(&self, selected: &Entry) -> Option<&Entry> {
        let base = self.tree.get(self.pinned.as_deref()?)?;
        (base.file.path == selected.file.path
            && (base.file.document == selected.file.document
                || matches!(base.version, Some(Version::Commit(_)))
                || matches!(selected.version, Some(Version::Commit(_)))))
        .then_some(base)
    }

    pub(super) fn compact_times(&self) {
        let mut previous = "";
        for index in 0..self.tree.visible_len() {
            let Some((entry, _)) = self.tree.row(index) else { continue };
            let stamp = entry.stamp.as_str();
            entry.compact.set(if stamp == previous { stamp.len() } else { 0 });
            previous = stamp;
        }
    }

    fn revision_id(&self, i: usize) -> String {
        let (f, v) = &self.local[i];
        format!("{}:r{}", f.document, v.revision)
    }

    fn revision(&self, i: usize, stamp: &str, title: &str) -> Entry {
        let (file, v) = &self.local[i];
        let mut e = Entry::new(stamp, title);
        e.file = file.clone();
        e.version = Some(Version::Local(v.revision));
        e.parent = v.parent;
        e
    }

    pub(super) fn populate_group(&mut self, group: &str) {
        if !self.tree.is_expanded(group) {
            return;
        }
        let Some(indices) = self.groups.remove(group) else { return };
        let now = ZonedDateTime::now();
        for i in indices {
            let e = self.revision(i, &clock(&now, self.local[i].1.time), "");
            self.tree.insert(Some(group), self.revision_id(i), e);
        }
    }

    pub(super) fn rebuild(&mut self) {
        let now = ZonedDateTime::now();
        let mut tree = TreeModel::new().key("history-tree");
        let root = self.project.as_ref().and_then(|p| p.root()).unwrap_or(Path::new(""));
        let title = |path: &Path| path.strip_prefix(root).unwrap_or(path).display().to_string();
        if let Some(document) = &self.document {
            let name = title(&self.path);
            let mut current = Entry::new(
                "",
                &format!("Current · {}", if name.is_empty() { "Scratch" } else { &name }),
            );
            current.version = Some(Version::Current);
            current.file = Arc::new(HistoryFile {
                document: document.clone(),
                path: self.path.clone(),
                title: name,
            });
            tree.insert(None, "current", current);
        }
        self.groups.clear();
        let mut events = Vec::new();
        let mut by_commit = HashMap::<_, Vec<usize>>::new();
        let mut matches = HashMap::new();
        for (i, (path, v)) in self.commits.iter().enumerate() {
            if self.filtered && path != &self.path {
                continue;
            }
            by_commit.entry(&v.id).or_default().push(i);
            if let Some(blob) = &v.blob {
                matches.entry((path, blob)).or_insert(i);
            }
        }
        let mut batches: Vec<_> = by_commit.into_values().collect();
        batches.sort_by_key(|indices| indices[0]);
        for batch in batches {
            events.push((self.commits[batch[0]].1.time, Event::Commit(batch)));
        }
        let mut paired = HashMap::new();
        let mut aliases = HashMap::new();
        let mut parents = HashSet::new();
        let mut forks = HashSet::new();
        for (i, (file, v)) in self.local.iter().enumerate() {
            if self.filtered && Some(&file.document) != self.document.as_ref() {
                continue;
            }
            let key = (&file.document, v.parent);
            if v.revision != 0 && !parents.insert(key) {
                forks.insert(key);
            }
            // Equal bytes at the same path, never a timestamp heuristic. Repeated
            // saves remain accessible even if one already shares the commit row.
            if let Some(&index) = v.blob.as_ref().and_then(|blob| matches.get(&(&file.path, blob)))
            {
                if let hash_map::Entry::Vacant(slot) = paired.entry(index) {
                    slot.insert(i);
                    continue;
                }
                aliases.insert(i, index);
            }
            events.push((v.time, Event::Edit(i)));
        }
        events.sort_by_key(|e| Reverse(e.0));
        let mut events = events.into_iter().peekable();
        let mut expanded = Vec::new();
        let branch = |i: usize| {
            let (f, v) = &self.local[i];
            forks.contains(&(&f.document, v.parent))
                || forks.contains(&(&f.document, v.revision))
                || aliases.contains_key(&i)
        };
        while let Some((time, event)) = events.next() {
            let date = local(&now, time).date();
            let day = date.to_string();
            if !tree.contains(&day) {
                tree.insert_branch(None, &day, Entry::new("", &day_label(now.date(), date)));
                tree.set_expanded(&day, !self.tree.contains(&day) || self.tree.is_expanded(&day));
            }
            let end = clock(&now, time);
            let first = match event {
                Event::Commit(indices) => {
                    let v = &self.commits[indices[0]].1;
                    let multi = indices.len() > 1;
                    if multi {
                        let mut e =
                            Entry::new(&end, &format!("{} · {} files", v.summary, indices.len()));
                        e.commit = Some(indices[0]);
                        tree.insert_branch(Some(&day), &v.id, e);
                        tree.set_expanded(&v.id, self.tree.is_expanded(&v.id));
                    }
                    for i in indices {
                        let (path, v) = &self.commits[i];
                        let name = title(path);
                        let label = if multi || v.summary.is_empty() {
                            name.clone()
                        } else {
                            format!("{} · {name}", v.summary)
                        };
                        let stamp = if multi { "" } else { &end };
                        let mut e = if let Some(&j) = paired.get(&i) {
                            self.revision(j, stamp, &label)
                        } else {
                            let mut e = Entry::new(stamp, &label);
                            e.version = Some(Version::Commit(v.clone()));
                            e.file = Arc::new(HistoryFile {
                                path: path.clone(),
                                title: name,
                                ..Default::default()
                            });
                            e
                        };
                        e.commit = Some(i);
                        tree.insert(
                            Some(if multi { &v.id } else { &day }),
                            format!("{}:{path:?}", v.id),
                            e,
                        );
                    }
                    continue;
                }
                Event::Edit(i) => i,
            };
            let mut oldest = time;
            let mut files = vec![vec![first]];
            let mut positions = HashMap::from([(&self.local[first].0.document, 0)]);
            while !branch(first)
                && let Some(&(t, Event::Edit(i))) = events.peek()
            {
                if oldest.saturating_sub(t) >= IDLE_MS || local(&now, t).date() != date || branch(i)
                {
                    break;
                }
                let (file, row) = &self.local[i];
                let pos = *positions.entry(&file.document).or_insert_with(|| {
                    files.push(Vec::new());
                    files.len() - 1
                });
                if let Some(&previous) = files[pos].last()
                    && self.local[previous].1.parent != row.revision
                {
                    break;
                }
                files[pos].push(i);
                oldest = t;
                events.next();
            }
            let start = clock(&now, oldest);
            let stamp = if start == end { end } else { format!("{start}–{end}") };
            let multi = files.len() > 1;
            let parent = if multi {
                let id = format!("session:{}", self.revision_id(first));
                let names = files
                    .iter()
                    .take(2)
                    .map(|rows| self.local[rows[0]].0.title.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                tree.insert_branch(
                    Some(&day),
                    &id,
                    Entry::new(&stamp, &format!("{} files · {names}", files.len())),
                );
                tree.set_expanded(&id, self.tree.is_expanded(&id));
                id
            } else {
                day
            };
            for rows in files {
                let i = rows[0];
                let (file, v) = &self.local[i];
                let mut label = file.title.clone();
                if forks.contains(&(&file.document, v.parent)) {
                    label.push_str(" · Branch");
                }
                let mut e = self.revision(i, if multi { "" } else { &stamp }, &label);
                if let Some(&index) = aliases.get(&i) {
                    e.commit = Some(index);
                    let _ = write!(e.label, " · {}", self.commits[index].1.summary);
                }
                let id = self.revision_id(i);
                if rows.len() == 1 {
                    tree.insert(Some(&parent), id, e);
                    continue;
                }
                e.parent = self.local[*rows.last().unwrap()].1.parent;
                let group = format!("group-{id}:{}", e.parent);
                tree.insert_branch(Some(&parent), &group, e);
                if self.tree.is_expanded(&group)
                    || rows.iter().any(|&i| {
                        let id = self.revision_id(i);
                        self.tree.cursor() == Some(&id) || self.pinned.as_ref() == Some(&id)
                    })
                {
                    tree.set_expanded(&group, true);
                    expanded.push(group.clone());
                }
                self.groups.insert(group, rows);
            }
        }
        if self.next.is_some() {
            tree.insert(None, "more", Entry::new("", "Load older versions…"));
        }
        let cursor = self.tree.cursor().map(str::to_owned);
        self.tree = tree;
        for id in expanded {
            self.populate_group(&id);
        }
        if let Some(id) = cursor
            .as_deref()
            .filter(|id| self.tree.visible_row(id).is_some())
            .or_else(|| self.tree.visible_id(0))
            .map(str::to_owned)
        {
            self.tree.select(&id);
        }
        self.compact_times();
    }
}
