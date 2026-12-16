use std::{
    borrow::Cow,
    cmp::Reverse,
    fs::read_dir,
    path::{MAIN_SEPARATOR, is_separator},
};

use named::names;
use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{Atom, AtomKind, CaseMatching, Normalization},
};
use picker::Step;

use super::*;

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
        if self.completion.is_none() && !matches!(key, K::Tab | K::BackTab) {
            return false;
        }
        self.prompt_cursor = None;
        if let Some(menu) = &mut self.completion {
            let i = step.index(menu.selected, menu.names.len());
            self.cmd.replace_range(menu.start.., &menu.names[i]);
            menu.selected = Some(i);
            return true;
        }
        self.start_completion(extra, step == Step::Previous);
        true
    }
    fn start_completion(&mut self, extra: &[&'static str], backward: bool) {
        let fuzzy = |query| {
            Atom::new(query, CaseMatching::Smart, Normalization::Smart, AtomKind::Fuzzy, false)
        };
        if !self.cmd.contains(' ') {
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
            let names = hits.into_iter().map(|(_, _, name)| Cow::Borrowed(name)).collect();
            self.apply_candidates(0, names, backward);
            return;
        }
        let Some(("open" | "w", arg)) = self.cmd.split_once(' ') else {
            return;
        };
        let leaf = arg.rsplit(is_separator).next().unwrap();
        let dir = &arg[..arg.len() - leaf.len()];
        let start = self.cmd.len() - leaf.len();
        let Ok(entries) = read_dir(if dir.is_empty() { "." } else { dir }) else {
            return;
        };
        let atom = fuzzy(leaf);
        let mut matcher = Matcher::new(Config::DEFAULT.match_paths());
        let mut buf = Vec::new();
        let mut hits: Vec<_> = entries
            .flatten()
            .filter_map(|entry| {
                let mut name = entry.file_name().into_string().ok()?;
                if name.chars().any(char::is_control)
                    || (name.starts_with('.') && !leaf.starts_with('.'))
                {
                    return None;
                }
                if entry.path().is_dir() {
                    name.push(MAIN_SEPARATOR);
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
            self.completion = Some(Completion { start, selected, names });
        }
    }
    pub(super) fn candidates(&self, limit: usize) -> impl Iterator<Item = (&str, bool)> {
        self.completion.iter().flat_map(move |menu| {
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
