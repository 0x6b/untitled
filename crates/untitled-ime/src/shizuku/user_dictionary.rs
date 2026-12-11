use std::{
    collections::HashMap,
    fs::{metadata, read_to_string},
    io::{Error, ErrorKind, Result},
    path::PathBuf,
    rc::Rc,
    time::SystemTime,
};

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

pub type Entries = HashMap<String, Vec<Rc<Elem>>>;

#[derive(Default)]
pub struct UserDictionary {
    pub path: Option<PathBuf>,
    pub stamp: Option<(SystemTime, u64)>,
    entries: Entries,
}

impl UserDictionary {
    pub fn entries(&mut self) -> &Entries {
        if let Some(path) = &self.path {
            match metadata(path) {
                Ok(meta) => {
                    let stamp = meta.modified().ok().map(|time| (time, meta.len()));
                    if stamp.is_none() || self.stamp != stamp {
                        self.stamp = stamp;
                        if let Ok(text) = read_to_string(path)
                            && let Ok(entries) = parse(&text)
                        {
                            self.entries = entries;
                        }
                    }
                }
                Err(err) if err.kind() == ErrorKind::NotFound => {
                    self.stamp = None;
                    self.entries.clear();
                }
                Err(_) => {}
            }
        }
        &self.entries
    }
}

pub fn parse(text: &str) -> Result<Entries> {
    let mut entries = Entries::new();
    for (i, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let invalid = |reason| {
            Error::new(ErrorKind::InvalidData, format!("User dictionary line {}: {reason}", i + 1))
        };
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
        let group = entries.entry(ruby.clone()).or_default();
        if !group.iter().any(|entry| entry.word == word && entry.lcid == cid) {
            // Prefer registered words while keeping their normal connection costs.
            group.push(Rc::new(Elem::new(word.into(), ruby, cid, cid, MID_GENERAL, 0.0)));
        }
    }
    Ok(entries)
}
