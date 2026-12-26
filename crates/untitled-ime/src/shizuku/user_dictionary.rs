use std::{collections::HashMap, fmt, sync::Arc};

use unicode_normalization::UnicodeNormalization;

use super::{
    dict::to_katakana,
    elem::{
        CID_ADVERB, CID_COMMON_NOUN, CID_COUNTER, CID_GIVEN_NAME, CID_ORGANIZATION_NAME,
        CID_PERSON_NAME, CID_PLACE_NAME, CID_PREFIX, CID_PROPER_NOUN, CID_SUFFIX, CID_SURNAME,
        Elem, MID_GENERAL,
    },
    lattice::MAX_LENGTH,
};

pub type Entries = HashMap<String, Vec<Arc<Elem>>>;

#[derive(Debug)]
pub enum DictionaryError {
    InvalidLine { line: usize, reason: &'static str },
    InvalidWord,
}

impl fmt::Display for DictionaryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLine { line, reason } => write!(f, "User dictionary line {line}: {reason}"),
            Self::InvalidWord => f.write_str("Expected a kana reading and a single-line spelling"),
        }
    }
}

impl core::error::Error for DictionaryError {}

pub fn for_each_entry(
    text: &str,
    mut visit: impl FnMut(String, &str, usize),
) -> Result<(), DictionaryError> {
    for (i, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let invalid = |reason| DictionaryError::InvalidLine { line: i + 1, reason };
        let mut fields = line.split('\t').map(str::trim);
        let reading = fields.next().unwrap().nfc().collect::<String>();
        let ruby = to_katakana(&reading);
        if ruby.is_empty()
            || ruby.chars().count() > MAX_LENGTH
            || !ruby.chars().all(|c| matches!(c, 'ァ'..='ヶ' | 'ー'))
        {
            return Err(invalid("expected a kana reading (1–20 characters)"));
        }
        let word = fields
            .next()
            .filter(|w| !w.is_empty() && !w.chars().any(char::is_control));
        let word = word.ok_or_else(|| invalid("expected a spelling after a Tab"))?;
        let cid = match fields.next() {
            None | Some("" | "noun") => CID_COMMON_NOUN,
            Some("proper-noun") => CID_PROPER_NOUN,
            Some("adverb") => CID_ADVERB,
            Some("person-name") => CID_PERSON_NAME,
            Some("surname") => CID_SURNAME,
            Some("given-name") => CID_GIVEN_NAME,
            Some("organization-name") => CID_ORGANIZATION_NAME,
            Some("place-name") => CID_PLACE_NAME,
            Some("prefix") => CID_PREFIX,
            Some("suffix") => CID_SUFFIX,
            Some("counter") => CID_COUNTER,
            Some(_) => return Err(invalid("unknown part of speech (see the dictionary guide)")),
        };
        if fields.next().is_some() {
            return Err(invalid("expected two or three Tab-separated columns"));
        }
        visit(ruby, word, cid);
    }
    Ok(())
}

pub fn parse(text: &str) -> Result<Entries, DictionaryError> {
    let mut entries = Entries::new();
    for_each_entry(text, |ruby, word, cid| {
        let group = entries.entry(ruby.clone()).or_default();
        if !group.iter().any(|entry| entry.word == word && entry.lcid == cid) {
            // Prefer registered words while keeping their normal connection costs.
            group.push(Arc::new(Elem::new(word.into(), ruby, cid, cid, MID_GENERAL, 0.0)));
        }
    })?;
    Ok(entries)
}
