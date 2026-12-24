use std::{
    borrow::Cow,
    cmp::Reverse,
    collections::HashSet,
    ffi::OsString,
    fs::read_dir,
    path::{MAIN_SEPARATOR, is_separator},
};

use ignore::WalkBuilder;
use named::names;
use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{Atom, AtomKind, CaseMatching, Normalization},
};
use owner::visible_name;
use picker::Step;

use super::{
    session::{Session, WorkspaceId},
    *,
};

impl Session {
    pub(super) fn complete_project_path(&mut self, backward: bool) -> bool {
        if !matches!(self.workspace_id(), WorkspaceId::Remote { .. }) {
            return false;
        }
        let e = self.active();
        if e.mode() != Mode::Command
            || e.interaction.completion.is_some()
            || e.has_japanese_preedit()
        {
            return false;
        }
        let Some((verb, _)) = e.cmd.split_once(' ') else { return false };
        if !matches!(verb, "open" | "w" | "wq")
            && Builtin::lookup(verb).and_then(Builtin::file_command_name).is_none()
        {
            return false;
        }
        self.request_completion(backward);
        true
    }
}

pub(super) struct Completion {
    pub(super) start: usize,
    selected: Option<usize>,
    names: Vec<Cow<'static, str>>,
}

impl Editor {
    pub fn completion_key(&mut self, key: K, extra: &[&'static str]) -> bool {
        if self.mode() != Mode::Command {
            return false;
        }
        let Some(step) = Step::from_key(key) else { return false };
        if self.interaction.completion.is_none() && !matches!(key, K::Tab | K::BackTab) {
            return false;
        }
        self.prompt_cursor = None;
        if let Some(menu) = &mut self.interaction.completion {
            let i = step.index(menu.selected, menu.names.len());
            self.cmd.replace_range(menu.start.., &menu.names[i]);
            menu.selected = Some(i);
            return true;
        }
        self.start_completion(extra, step == Step::Previous, None);
        true
    }
    fn command_matches(&self, extra: &[&'static str]) -> Vec<Cow<'static, str>> {
        let atom = fuzzy(&self.cmd);
        let mut matcher = Matcher::new(Config::DEFAULT);
        let mut buf = Vec::new();
        let mut hits: Vec<_> = names()
            .chain(extra.iter().copied())
            .filter_map(|name| {
                let (rank, score) = if name.starts_with(&self.cmd) {
                    (0, 0)
                } else if name.contains(&self.cmd) {
                    (1, 0)
                } else {
                    (2, atom.score(Utf32Str::new(name, &mut buf), &mut matcher)?)
                };
                Some((rank, Reverse(score), name))
            })
            .collect();
        hits.sort_unstable();
        hits.into_iter().map(|(_, _, name)| Cow::Borrowed(name)).collect()
    }

    /// Preview names without changing the prompt. Once Tab starts a completion,
    /// keep its original matches even as the selected name replaces the query.
    pub fn palette_candidates(&self, extra: &[&'static str]) -> (Vec<Cow<'_, str>>, Option<usize>) {
        if let Some(menu) = &self.interaction.completion {
            (menu.names.iter().map(|s| Cow::Borrowed(s.as_ref())).collect(), menu.selected)
        } else if self.cmd.contains(' ') {
            (Vec::new(), None)
        } else {
            let names = self.command_matches(extra);
            let selected = names.first().is_some_and(|name| *name == self.cmd).then_some(0);
            (names, selected)
        }
    }

    /// Arrows select a row immediately; Tab may fill only the shared prefix.
    pub fn palette_key(&mut self, key: K, extra: &[&'static str]) -> bool {
        if self.mode() == Mode::Command
            && matches!(key, K::Up | K::Down)
            && self.interaction.completion.is_none()
            && !self.cmd.contains(' ')
        {
            let names = self.command_matches(extra);
            if names.is_empty() {
                return true;
            }
            let selected = (names[0] == self.cmd).then_some(0);
            self.interaction.completion = Some(Completion { start: 0, selected, names });
        }
        self.completion_key(key, extra)
    }

    pub fn choose_completion(&mut self, name: &str) {
        let start = self.interaction.completion.as_ref().map_or(0, |menu| menu.start);
        self.prompt_replace(start..self.cmd.len(), name);
    }

    pub(super) fn start_completion(
        &mut self,
        extra: &[&'static str],
        backward: bool,
        rows: Option<&[String]>,
    ) {
        if !self.cmd.contains(' ') {
            let names = self.command_matches(extra);
            self.apply_candidates(0, names, backward);
            return;
        }
        let Some((verb, arg)) = self.cmd.split_once(' ') else {
            return;
        };
        let project =
            rows.is_some() || Builtin::lookup(verb).and_then(Builtin::file_command_name).is_some();
        if !project && !matches!(verb, "open" | "open-folder" | "w" | "wq") {
            return;
        }
        let leaf = arg.rsplit(is_separator).next().unwrap();
        let dir = &arg[..arg.len() - leaf.len()];
        let start = self.cmd.len() - leaf.len();
        let entries: Box<dyn Iterator<Item = (OsString, bool)> + '_> = if let Some(rows) = rows {
            let mut seen = HashSet::new();
            Box::new(rows.iter().filter_map(move |path| {
                if !visible_name(path.trim_end_matches('/')) {
                    return None;
                }
                let tail = path.strip_prefix(dir)?;
                let (name, folder) =
                    tail.split_once('/').map_or((tail, false), |(name, _)| (name, true));
                (!name.is_empty() && seen.insert((name, folder))).then(|| (name.into(), folder))
            }))
        } else if project {
            let Some(path) = self.project_completion_dir(dir) else {
                return;
            };
            let walk = WalkBuilder::new(path).require_git(false).max_depth(Some(1)).build();
            Box::new(walk.flatten().filter_map(|entry| {
                let kind = entry.file_type()?;
                (entry.depth() == 1 && !kind.is_symlink())
                    .then(|| (entry.file_name().to_owned(), kind.is_dir()))
            }))
        } else {
            let dir = if dir.is_empty() { "." } else { dir };
            let Ok(entries) = read_dir(self.command_path(dir)) else {
                return;
            };
            Box::new(entries.flatten().map(|e| (e.file_name(), e.path().is_dir())))
        };
        let atom = fuzzy(leaf);
        let mut matcher = Matcher::new(Config::DEFAULT.match_paths());
        let mut buf = Vec::new();
        let mut hits: Vec<_> = entries
            .filter_map(|(name, directory)| {
                let mut name = name.into_string().ok()?;
                if name.chars().any(char::is_control)
                    || (project && (name.contains([':', '\\']) || name.ends_with([' ', '.'])))
                    || (name.starts_with('.') && !leaf.starts_with('.'))
                {
                    return None;
                }
                if directory {
                    name.push(if project { '/' } else { MAIN_SEPARATOR });
                } else if verb == "open-folder" {
                    return None;
                }
                let score = atom.score(Utf32Str::new(&name, &mut buf), &mut matcher)?;
                Some((!name.starts_with(leaf), Reverse(score), name))
            })
            .collect();
        hits.sort_unstable();
        let names = hits.into_iter().map(|(_, _, name)| Cow::Owned(name)).collect();
        self.apply_candidates(start, names, backward);
    }
    pub(super) fn apply_candidates(
        &mut self,
        start: usize,
        names: Vec<Cow<'static, str>>,
        backward: bool,
    ) {
        let Some(first) = names.first() else { return };
        let last = names.last().unwrap();
        let typed = &self.cmd[start..];
        let mut common = first.as_ref();
        for name in &names[1..] {
            let len: usize = common
                .chars()
                .zip(name.chars())
                .take_while(|(a, b)| a == b)
                .map(|(c, _)| c.len_utf8())
                .sum();
            common = &common[..len];
            if common.len() <= typed.len() {
                break;
            }
        }
        let candidate = if backward {
            last
        } else if common.len() > typed.len() && common.starts_with(typed) {
            common
        } else {
            first
        };
        self.cmd.replace_range(start.., candidate);
        if start == 0 || names.len() > 1 {
            let selected = names.iter().position(|name| name == &self.cmd[start..]);
            self.interaction.completion = Some(Completion { start, selected, names });
        }
    }
    pub(super) fn candidates(&self, limit: usize) -> impl Iterator<Item = (&str, bool)> {
        self.interaction.completion.iter().flat_map(move |menu| {
            let start = menu.selected.unwrap_or(0) / limit.max(1) * limit;
            menu.names
                .iter()
                .enumerate()
                .skip(start)
                .take(limit)
                .map(|(i, name)| (name.as_ref(), Some(i) == menu.selected))
        })
    }
}

fn fuzzy(query: &str) -> Atom {
    Atom::new(query, CaseMatching::Smart, Normalization::Smart, AtomKind::Fuzzy, false)
}
