//! Kana-kanji conversion from Shizuku Android. See `assets/NOTICE` in this crate.
#![forbid(unsafe_code)]

mod dict;
mod elem;
mod lattice;
mod louds;
mod result;
pub(super) mod user_dictionary;
mod wise;

use std::{
    cell::RefCell,
    cmp::Reverse,
    collections::{BTreeMap, HashSet},
};

pub(super) use dict::to_katakana;
use dict::{DictError, Dictionary};
pub(super) use lattice::MAX_LENGTH;
use lattice::{Lattice, LookupCache};
use result::{Cand, process};
use user_dictionary::UserDictionary;

pub(super) fn halfwidth(c: char) -> char {
    match c {
        '　' => ' ',
        '！'..='～' => {
            let ascii = char::from_u32(c as u32 - 0xfee0).unwrap();
            if ascii.is_ascii_alphanumeric() || "()'\":;#$%&@\\^_`|*+-/<=>".contains(ascii) {
                ascii
            } else {
                c
            }
        }
        _ => c,
    }
}

struct KkcCore {
    dict: Dictionary,
    cache: RefCell<LookupCache>,
}

thread_local! {
    static CORE: KkcCore = KkcCore::open().expect("valid embedded Shizuku dictionary");
    pub(super) static USER_DICTIONARY: RefCell<UserDictionary> = RefCell::default();
}

impl KkcCore {
    fn open() -> Result<Self, DictError> {
        Ok(Self {
            dict: Dictionary::open_default()?,
            cache: RefCell::default(),
        })
    }

    fn convert_all(&self, reading: &str) -> Vec<Cand> {
        let katakana = to_katakana(reading);
        let chars: Vec<_> = katakana.chars().collect();
        let lattice = USER_DICTIONARY
            .with_borrow_mut(|dictionary| {
                Lattice::build(
                    &self.dict,
                    &mut self.cache.borrow_mut(),
                    &chars,
                    dictionary.entries(),
                )
            })
            .run(&self.dict, 9, None);
        process(&self.dict, &lattice, &katakana)
    }
}

pub(super) fn reading_score(reading: &str, boundaries: &[usize]) -> (usize, f32) {
    let katakana = to_katakana(reading);
    CORE.with(|core| {
        let best = core
            .convert_all(reading)
            .into_iter()
            .find(|c| !c.clause_ends.is_empty() && c.matches_reading(&katakana));
        let Some(best) = best else { return (0, f32::NEG_INFINITY) };
        // A word spanning ん and the following kana supports the interpretation better
        // than separate words that happen to score well next to each other.
        let mut start = 0;
        let mut covered = 0;
        for word in &best.data {
            let end = start + word.ruby.len();
            covered += boundaries.iter().filter(|&&at| start < at && at < end).count();
            start = end;
        }
        (covered, best.value)
    })
}

pub(super) fn convert(reading: &str) -> Vec<String> {
    convert_with_clauses(reading, &BTreeMap::new()).0
}

/// Ranked whole-reading candidates and clauses from a nearby path favored by local history.
pub(super) fn convert_with_clauses(
    reading: &str,
    preferences: &BTreeMap<usize, bool>,
) -> (Vec<String>, Vec<(String, String)>) {
    if reading.is_empty() {
        return (vec![String::new()], Vec::new());
    }
    let katakana = to_katakana(reading);
    let ranked = CORE.with(|core| {
        core.convert_all(reading)
            .into_iter()
            // The editor confirms the whole preedit, not only its first clause.
            .filter(|c| c.matches_reading(&katakana) && !c.text.chars().any(char::is_control))
            .take(30)
            .collect::<Vec<_>>()
    });
    let mut clauses = Vec::new();
    let best = if preferences.is_empty() {
        ranked.first()
    } else {
        ranked
            .iter()
            .take(3)
            .enumerate()
            .filter(|(rank, candidate)| *rank == 0 || !candidate.clause_ends.is_empty())
            .max_by_key(|(rank, candidate)| {
                let mut words = 0;
                let mut bytes = 0;
                let ends: HashSet<_> = candidate
                    .clause_ends
                    .iter()
                    .map(|&end| {
                        bytes += candidate.data[words..end]
                            .iter()
                            .map(|word| word.ruby.len())
                            .sum::<usize>();
                        words = end;
                        bytes
                    })
                    .collect();
                let matches = preferences
                    .iter()
                    .filter(|(at, split)| ends.contains(at) == **split)
                    .count();
                // One additional match can move a path one rank, not two.
                (3 * matches as i32 - 2 * *rank as i32, Reverse(*rank))
            })
            .map(|(_, candidate)| candidate)
    };
    if let Some(best) = best {
        let mut words = 0;
        let mut bytes = 0;
        for &end in &best.clause_ends {
            let data = &best.data[words..end];
            let len: usize = data.iter().map(|word| word.ruby.len()).sum();
            if len != 0 {
                let text = data
                    .iter()
                    .flat_map(|word| word.word.chars())
                    .map(halfwidth)
                    .collect();
                clauses.push((reading[bytes..bytes + len].to_owned(), text));
                bytes += len;
            }
            words = end;
        }
    }
    let mut candidates: Vec<String> = ranked
        .into_iter()
        .map(|c| c.text.chars().map(halfwidth).collect())
        .collect();
    for literal in [reading.to_owned(), katakana] {
        candidates.push(literal.chars().map(halfwidth).collect());
    }
    let mut seen = HashSet::new();
    candidates.retain(|candidate| seen.insert(candidate.clone()));
    (candidates, clauses)
}
