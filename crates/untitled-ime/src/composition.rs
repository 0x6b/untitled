use std::{
    array::from_fn,
    borrow::Cow,
    cmp::Reverse,
    io::{Error, Result},
    iter::once,
    mem::take,
    ops::Range,
    path::PathBuf,
    sync::LazyLock,
};

use crossterm::event::{KeyCode as K, KeyModifiers, ModifierKeyCode};
use jiff::{ToSpan, ZonedDateTime, civil::Date};
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    history::{self, History, read},
    shizuku::{
        MAX_LENGTH, USER_DICTIONARY, convert, convert_with_clauses, halfwidth, reading_score,
        to_katakana, user_dictionary,
    },
};

pub const USER_DICTIONARY_TEMPLATE: &str = "\
# Untitled Japanese user dictionary (UTF-8)\n\
# One entry per line: reading<Tab>spelling<Tab>part of speech\n\
# Press Tab between columns, not spaces. Blank lines and lines starting with # are ignored.\n\
# Readings: 1–20 hiragana or katakana characters, including ー.\n\
# Part of speech: noun (一般名詞; default), proper-noun (固有名詞), adverb (副詞).\n\
# Names: person-name (人名一般), surname (姓), given-name (名),\n\
#        organization-name (組織名), place-name (地名).\n\
# Affixes: prefix (接頭辞), suffix (接尾辞), counter (助数詞).\n\
# Inflected forms are not generated.\n\
# You can register multiple spellings for the same reading. Save with :w to apply changes.\n\
# Examples (remove the leading # and space to enable):\n\
# ふぉーく\tfork\n\
# さいとう\t齋藤\tsurname\n\
# すばやく\t素速く\tadverb\n";

/// Set the dictionary file on the thread that handles composition.
pub fn set_user_dictionary(path: PathBuf) {
    USER_DICTIONARY.with_borrow_mut(|dictionary| {
        if dictionary.path.as_ref() != Some(&path) {
            *dictionary = Default::default();
            dictionary.path = Some(path);
        }
        dictionary.stamp = None;
    });
}

pub fn validate_user_dictionary(text: &str) -> Result<()> {
    user_dictionary::parse(text).map(|_| ())
}

pub fn with_registered_word(text: &str, reading: &str, word: &str) -> Result<Option<String>> {
    use crate::shizuku::user_dictionary::parse;
    let invalid = || Error::other("Expected a kana reading and a single-line spelling");
    if !is_kana_reading(reading) || word.trim().is_empty() || word.chars().any(char::is_control) {
        return Err(invalid());
    }
    let word = word.trim();
    let line = format!("{reading}\t{word}\n");
    parse(&line)?;
    if parse(text)?
        .get(&to_katakana(reading))
        .is_some_and(|entries| entries.iter().any(|e| e.word == word))
    {
        return Ok(None);
    }
    let separator = if text.is_empty() || text.ends_with('\n') { "" } else { "\n" };
    Ok(Some(format!("{text}{separator}{line}")))
}

#[derive(Default)]
pub struct JapaneseInput {
    // Sealed runs are still preedit. Only the final run accepts new characters.
    prefix: Vec<JapaneseInput>,
    raw: String,
    reading: String,
    english: bool,
    literal: bool,
    shift_literal: bool,
    live: String,
    live_clauses: Vec<(String, String)>,
    reverted: bool,
    form: Option<Form>,
    conversion: Option<Conversion>,
    registration: Option<Box<Registration>>,
}

#[derive(Default)]
struct Registration {
    text: String,
    input: JapaneseInput,
}

enum Clause {
    Fixed(String),
    Convertible(Candidates),
}

struct Candidates {
    reading: String,
    candidates: Vec<String>,
    selected: usize,
    picked: bool,
}

struct Conversion {
    clauses: Vec<Clause>,
    active: usize,
    suffix: String,
    initial_boundaries: Vec<usize>,
}

#[derive(Clone, Copy)]
enum Form {
    Hiragana,
    Katakana,
}

pub struct Commit {
    pub text: String,
    pub reading: Option<String>,
    /// Reading and final spelling, without the conversion's trailing punctuation.
    pub clauses: Vec<(String, String)>,
}

pub enum KeyOutcome {
    /// Fall through to the editor keymap, after inserting any committed text.
    Pass(Option<Commit>),
    /// Consume the key and clear the editor's transient message.
    Handled(Option<Commit>),
    /// Consume the key without changing composition or the transient message.
    Ignored,
}

#[derive(Debug, PartialEq, Eq)]
pub struct CandidateRow {
    pub digit: char,
    pub text: String,
    pub selected: bool,
}

pub struct RegistrationDraft<'a> {
    pub reading: &'a str,
    pub text: &'a str,
    pub preedit: Option<Cow<'a, str>>,
}

impl JapaneseInput {
    pub fn start_registration(&mut self) -> bool {
        let Some(reading) = self.focused_reading() else { return false };
        if !is_kana_reading(reading) || reading.chars().count() > MAX_LENGTH {
            return false;
        }
        self.registration.get_or_insert_with(Default::default);
        true
    }

    fn focused_reading(&self) -> Option<&str> {
        let conversion = self.conversion.as_ref()?;
        Some(&conversion.active().reading)
    }

    pub fn registering(&self) -> bool {
        self.registration.is_some()
    }

    pub fn registration_entry(&self) -> Option<(&str, &str)> {
        let field = self.registration.as_ref()?;
        (!field.input.has_preedit() && !field.text.trim().is_empty())
            .then(|| (self.focused_reading().unwrap(), field.text.trim()))
    }

    pub fn finish_registration(&mut self) {
        let field = self.registration.take().unwrap();
        let conversion = self.conversion.as_mut().unwrap();
        let clause = conversion.active_mut();
        let word = field.text.trim();
        clause.candidates.retain(|candidate| candidate != word);
        clause.candidates.insert(0, word.to_owned());
        clause.selected = 0;
        clause.picked = true;
    }

    pub fn paste_registration(&mut self, text: &str) -> Option<bool> {
        let field = self.registration.as_mut()?;
        let text = text.trim();
        if text.chars().any(char::is_control) {
            return Some(false);
        }
        if field.input.has_preedit() {
            field.text.push_str(&field.input.commit().text);
        }
        field.text.push_str(text);
        Some(true)
    }

    pub fn shift_released(&mut self) -> bool {
        if let Some(field) = &mut self.registration {
            return field.input.shift_released();
        }
        if !take(&mut self.shift_literal) {
            return false;
        }
        let conversion = self.conversion.take();
        self.seal_run();
        self.conversion = conversion;
        true
    }

    fn seal_run(&mut self) {
        if !self.raw.is_empty() {
            let mut prefix = take(&mut self.prefix);
            prefix.push(take(self));
            self.prefix = prefix;
        }
    }

    pub fn has_preedit(&self) -> bool {
        !self.raw.is_empty() || !self.prefix.is_empty()
    }

    pub fn key(&mut self, key: K, mods: KeyModifiers, rows: usize) -> KeyOutcome {
        use KeyOutcome::{Handled, Ignored, Pass};

        if let Some(field) = &mut self.registration {
            if mods.is_empty() && !field.input.has_preedit() {
                match key {
                    K::Esc => self.registration = None,
                    K::Backspace => {
                        if let Some((at, _)) = field.text.grapheme_indices(true).next_back() {
                            field.text.truncate(at);
                        }
                    }
                    K::Char(' ') if !field.text.is_empty() => field.text.push(' '),
                    K::Enter => return Ignored,
                    _ => return field.key(key, mods, rows),
                }
                return Handled(None);
            }
            // Let the GUI's explicit clipboard shortcut reach clipboard_paste.
            if mods == (KeyModifiers::CONTROL | KeyModifiers::SHIFT)
                && matches!(key, K::Char('v' | 'V'))
            {
                return Pass(None);
            }
            return field.key(key, mods, rows);
        }
        if matches!(key, K::Modifier(ModifierKeyCode::LeftShift | ModifierKeyCode::RightShift)) {
            return if self.literal && self.conversion.is_none() {
                Handled(Some(self.commit()).filter(|commit| !commit.text.is_empty()))
            } else {
                Ignored
            };
        }
        // Legacy terminals report no modifier releases, but Crossterm infers Shift from capitals.
        if !mods.contains(KeyModifiers::SHIFT) {
            self.shift_released();
        }
        let shifted_letter =
            mods == KeyModifiers::SHIFT && matches!(key, K::Char(c) if c.is_ascii_alphabetic());
        let starts_literal = shifted_letter
            || (mods.is_empty() && matches!(key, K::Char(c) if c.is_ascii_uppercase()));

        // A literal ideographic space is text, unlike the Space key used for conversion.
        if key == K::Char('　') && mods.difference(KeyModifiers::SHIFT).is_empty() {
            let mut commit = self.commit();
            commit.text.push(' ');
            return Handled(Some(commit));
        }
        if self.has_preedit() && mods == KeyModifiers::CONTROL {
            let form = match key {
                K::Char('j') => Some(Form::Hiragana),
                K::Char('k') => Some(Form::Katakana),
                K::Char('i') if self.conversion.is_some() => Some(Form::Katakana),
                _ => None,
            };
            if let Some(form) = form {
                if let Some(conversion) = &mut self.conversion {
                    let clause = conversion.active_mut();
                    let text = match form {
                        Form::Hiragana => clause.reading.clone(),
                        Form::Katakana => to_katakana(&clause.reading),
                    };
                    clause.selected =
                        clause.candidates.iter().position(|c| *c == text).unwrap_or_else(|| {
                            clause.candidates.push(text);
                            clause.candidates.len() - 1
                        });
                    clause.picked = false;
                } else {
                    for run in &mut self.prefix {
                        if !run.literal {
                            run.form = Some(form);
                        }
                    }
                    if !self.raw.is_empty() && (self.prefix.is_empty() || !self.literal) {
                        self.form = Some(form);
                    }
                }
                return Handled(None);
            }
        }
        let (key, mods) = if self.has_preedit() {
            match (key, mods) {
                (K::Char('h'), KeyModifiers::CONTROL) => (K::Backspace, KeyModifiers::NONE),
                (K::Char('m'), KeyModifiers::CONTROL) => (K::Enter, KeyModifiers::NONE),
                (K::Tab | K::BackTab, KeyModifiers::NONE | KeyModifiers::SHIFT) => {
                    if self.conversion.is_none() {
                        if self.reverted
                            || self.form.is_some()
                            || (self.prefix.is_empty() && self.live_clauses.is_empty())
                        {
                            return Ignored;
                        }
                        // Explicit conversion can respell a live preview (e.g. an unfinished
                        // syllable).
                        let conversion = self.build_conversion();
                        if conversion.readings().nth(1).is_none()
                            || conversion.text() != self.preview()
                        {
                            return Ignored;
                        }
                        self.conversion = Some(conversion);
                    }
                    let backwards = key == K::BackTab || mods == KeyModifiers::SHIFT;
                    self.conversion.as_mut().unwrap().cycle_clause(backwards);
                    return Handled(None);
                }
                _ => (key, mods),
            }
        } else {
            (key, mods)
        };
        if starts_literal {
            if self.conversion.take().is_some() {
                self.revert_reading();
            }
            if !self.literal {
                self.seal_run();
            }
        }
        if let Some(conversion) = &mut self.conversion {
            match (key, mods) {
                (K::Char(d @ '1'..='9'), KeyModifiers::NONE) => {
                    let clause = conversion.active_mut();
                    let (start, limit) = clause.page(rows);
                    let row = (d as usize) - ('1' as usize);
                    if row < limit && start + row < clause.candidates.len() {
                        clause.selected = start + row;
                        clause.picked = true;
                        return Handled(Some(self.commit()));
                    }
                }
                (K::Enter, KeyModifiers::NONE) => return Handled(Some(self.commit())),
                (K::Esc | K::Backspace, KeyModifiers::NONE) => {
                    self.conversion = None;
                    self.revert_reading();
                }
                (K::Up, KeyModifiers::NONE) => {
                    if let Some(i) = conversion.clauses[..conversion.active]
                        .iter()
                        .rposition(Clause::is_convertible)
                    {
                        conversion.active = i;
                    }
                }
                (K::Down, KeyModifiers::NONE) => {
                    if let Some(i) = conversion.clauses[conversion.active + 1..]
                        .iter()
                        .position(Clause::is_convertible)
                    {
                        conversion.active += 1 + i;
                    }
                }
                (K::Left | K::Right, KeyModifiers::NONE) => conversion.resize(key == K::Right),
                (K::Char(' '), KeyModifiers::NONE | KeyModifiers::SHIFT) => {
                    let clause = conversion.active_mut();
                    let len = clause.candidates.len();
                    let step = if mods == KeyModifiers::SHIFT { len - 1 } else { 1 };
                    clause.selected = (clause.selected + step) % len;
                    clause.picked = clause.selected != 0;
                }
                (K::Char(c), KeyModifiers::NONE | KeyModifiers::SHIFT)
                    if input_char(halfwidth(c)) =>
                {
                    let text = self.commit();
                    self.push(halfwidth(c));
                    return Handled(Some(text));
                }
                _ => return Ignored,
            }
            return Handled(None);
        }
        if mods.difference(KeyModifiers::SHIFT).is_empty()
            && let K::Char(c) = key
            && input_char(halfwidth(c))
        {
            let literal = self.literal || starts_literal;
            let text = (self.form.is_some()
                || self.raw.chars().count()
                    + self.prefix.iter().map(|run| run.raw.chars().count()).sum::<usize>()
                    == 128)
                .then(|| self.commit());
            self.literal = literal;
            self.shift_literal |= shifted_letter;
            self.push(halfwidth(c));
            return Handled(text);
        } else if !self.has_preedit() {
            return Pass(None);
        } else if matches!(key, K::Up | K::Down | K::Left | K::Right) {
            return Ignored;
        } else if mods.difference(KeyModifiers::SHIFT).is_empty() {
            match key {
                K::Esc | K::Backspace
                    if self.form.is_some() || self.prefix.iter().any(|run| run.form.is_some()) =>
                {
                    self.revert_reading();
                }
                K::Esc => *self = Self::default(),
                K::Backspace => {
                    let run = if self.raw.is_empty() {
                        self.prefix.last_mut().unwrap()
                    } else {
                        &mut *self
                    };
                    if !run.english {
                        // Keep the resolved reading, even when the last romaji token produced two
                        // kana.
                        run.raw.clone_from(&run.reading);
                    }
                    run.raw.pop();
                    run.update_reading();
                    if self.prefix.last().is_some_and(|run| run.raw.is_empty()) {
                        self.prefix.pop();
                    }
                }
                K::Char(' ') => {
                    if mods.is_empty()
                        && (self.raw.is_empty() || self.form.is_none() && self.english)
                        && self.prefix.iter().all(|run| run.literal)
                    {
                        let literal = self.literal;
                        let mut commit = self.commit();
                        commit.text.push(' ');
                        self.literal = literal;
                        return Handled(Some(commit));
                    } else {
                        self.start_conversion();
                    }
                }
                K::Enter => return Handled(Some(self.commit())),
                K::Char(_) => return Pass(Some(self.commit())),
                _ => {
                    *self = Self::default();
                    return Pass(None);
                }
            }
        } else {
            *self = Self::default();
            return Pass(None);
        }
        Handled(None)
    }

    fn push(&mut self, c: char) {
        self.raw.push(c);
        self.reverted = false;
        self.update_reading();
        if !self.english && self.reading.ends_with(CONVERSION_PUNCTUATION) {
            self.start_conversion();
        }
    }

    fn revert_reading(&mut self) {
        self.form = None;
        self.reverted = true;
        for run in &mut self.prefix {
            run.revert_reading();
        }
    }

    pub fn commit(&mut self) -> Commit {
        let input = take(self);
        if ((!input.raw.is_empty() && !input.english) || input.prefix.iter().any(|r| !r.english))
            && let Some(conversion) = &input.conversion
        {
            history::learn(|history| conversion.learn(history));
        }
        let text = input.preview().into_owned();
        let reading = input.phrase_reading().is_some().then_some(input.reading);
        let clauses = if let Some(conversion) = input.conversion {
            conversion
                .clauses
                .into_iter()
                .filter_map(|clause| {
                    let Clause::Convertible(mut c) = clause else { return None };
                    Some((c.reading, c.candidates.swap_remove(c.selected)))
                })
                .collect()
        } else if input.form.is_none() && !input.reverted {
            input.live_clauses
        } else {
            Vec::new()
        };
        Commit { text, reading, clauses }
    }

    pub fn preedit(&self) -> Option<Cow<'_, str>> {
        self.has_preedit().then(|| self.preview())
    }

    pub fn phrase_reading(&self) -> Option<&str> {
        (self.prefix.is_empty() && !self.literal && !self.registering() && !self.reading.is_empty())
            .then_some(&self.reading)
    }

    /// Only completed syllables constrain a prediction. A lone n previews as ん
    /// but may still become な or にゃ; nn and n' explicitly finish it.
    pub fn prediction_prefix(&self) -> Option<&str> {
        let reading = self.phrase_reading()?;
        let mut stem = reading.trim_end_matches(|c: char| c.is_ascii_alphabetic());
        let tail = &reading[stem.len()..];
        if let Some(&first) = tail.as_bytes().first()
            && !ROMAJI[first as usize].iter().any(|rule| rule.key.starts_with(tail))
        {
            return None;
        }
        if matches!(tail, "" | "y")
            && let Some(raw) = self.raw.strip_suffix(tail)
            && raw.ends_with('n')
            && !raw.ends_with("nn")
            && let Some(prefix) = stem.strip_suffix('ん')
        {
            stem = prefix;
        }
        (!stem.is_empty()).then_some(stem)
    }

    /// Byte range in the preedit, not in the document.
    pub fn active_clause(&self) -> Option<Range<usize>> {
        let conversion = self.conversion.as_ref()?;
        let start = conversion.clauses[..conversion.active]
            .iter()
            .map(|c| c.text().len())
            .sum();
        let end = start + conversion.clauses[conversion.active].text().len();
        Some(
            start..if conversion.active + 1 == conversion.clauses.len() {
                end + conversion.suffix.len()
            } else {
                end
            },
        )
    }
    fn start_conversion(&mut self) {
        self.conversion = Some(self.build_conversion());
        self.form = None;
    }

    fn build_conversion(&self) -> Conversion {
        if self.prefix.is_empty() {
            self.convert_run()
        } else {
            let mut clauses = Vec::new();
            let mut suffix = String::new();
            let mut runs = self
                .prefix
                .iter()
                .chain(once(self))
                .filter(|run| !run.raw.is_empty())
                .peekable();
            while let Some(run) = runs.next() {
                if run.literal {
                    clauses.push(Clause::Fixed(run.raw.clone()));
                } else {
                    let conversion = run.convert_run();
                    clauses.extend(conversion.clauses);
                    if runs.peek().is_none() {
                        suffix = conversion.suffix;
                    } else if !conversion.suffix.is_empty() {
                        clauses.push(Clause::Fixed(conversion.suffix));
                    }
                }
            }
            if let Some(active) = clauses.iter().position(Clause::is_convertible) {
                Conversion {
                    clauses,
                    active,
                    suffix,
                    initial_boundaries: Vec::new(),
                }
            } else {
                // Shift-Space explicitly requests conversion of an English-only reading.
                let mut run = Self { literal: true, ..Self::default() };
                run.raw = clauses.iter().map(Clause::text).collect();
                run.update_reading();
                run.convert_run()
            }
        }
    }

    fn convert_run(&self) -> Conversion {
        let lowercase;
        let reading = if self.literal || self.raw.bytes().any(|c| c.is_ascii_uppercase()) {
            lowercase = kana(&self.raw.to_ascii_lowercase());
            lowercase.as_str()
        } else {
            &self.reading
        };
        // Keep numeric input (including month/day readings) and explicit English conversion intact.
        let stem = if !self.english && reading.chars().any(char::is_alphabetic) {
            reading.trim_end_matches(is_symbol)
        } else {
            reading.trim_end_matches(CONVERSION_PUNCTUATION)
        };
        let suffix = &reading[stem.len()..];
        let clauses = if !self.english
            && let Some((label, date, previous_week)) =
                date_reading(stem, ZonedDateTime::now().date())
        {
            let mut candidates = convert(stem);
            let formats: Vec<_> =
                once(date).chain(previous_week).flat_map(date_candidates).collect();
            candidates.retain(|text| text != label && !formats.contains(text));
            candidates.splice(..0, once(label.to_owned()).chain(formats));
            vec![Clause::Convertible(Candidates::new(stem.into(), candidates, None))]
        } else {
            let preferences = read(|history| history.boundaries(stem));
            let (candidates, parts) = convert_with_clauses(stem, &preferences);
            if !self.english && parts.len() > 1 {
                parts
                    .into_iter()
                    .map(|(reading, text)| Clause::new(reading, Some(text)))
                    .collect()
            } else {
                let mut clause = Candidates::new(stem.into(), candidates, None);
                if self.english && !clause.candidates.contains(&self.raw) {
                    clause.candidates.push(self.raw.clone());
                }
                vec![Clause::Convertible(clause)]
            }
        };
        let mut conversion = Conversion {
            clauses,
            active: 0,
            suffix: suffix.into(),
            initial_boundaries: Vec::new(),
        };
        conversion.initial_boundaries = conversion.boundaries().collect();
        conversion
    }

    fn update_reading(&mut self) {
        self.live_clauses.clear();
        if self.literal {
            self.reading.clone_from(&self.raw);
            self.live.clone_from(&self.raw);
            self.english = true;
            return;
        }
        self.reading = kana(&self.raw);
        let stem = self.reading.trim_end_matches(is_symbol);
        let (reading, tail) =
            stem.split_at(stem.trim_end_matches(|c: char| c.is_ascii_alphabetic()).len());
        // A trailing unfinished syllable should not hide an established Japanese reading.
        // A single kana is too weak a signal: English words like `test` start with one too.
        let mixed = !tail.is_empty()
            && !reading.chars().any(|c| c.is_ascii_alphabetic())
            && reading.chars().filter(|c| matches!(c, 'ぁ'..='ゖ')).take(2).count() == 2;
        self.english =
            !mixed && self.raw.is_ascii() && self.reading.chars().any(|c| c.is_ascii_alphabetic());
        if self.raw.is_empty() || self.reverted {
            self.live.clear();
        } else if self.english {
            self.live.clone_from(&self.raw);
        } else {
            let reading = if mixed { reading } else { stem };
            self.live = if reading.chars().any(|c| matches!(c, 'ぁ'..='ゖ' | 'ー')) {
                let preferences = read(|history| history.boundaries(reading));
                let (mut candidates, mut parts) = convert_with_clauses(reading, &preferences);
                if parts.len() > 1 {
                    for (reading, text) in &mut parts {
                        // Only look up alternatives if there is a learned spelling to check.
                        if read(|history| {
                            history.candidate(reading).is_some_and(|pick| pick != text)
                        }) {
                            Clause::new(reading.clone(), Some(take(text))).text().clone_into(text);
                        }
                    }
                    self.live_clauses = parts;
                    self.live_clauses.iter().map(|(_, text)| text.as_str()).collect()
                } else if !promote_learned_candidate(reading, &mut candidates)
                    && reading == "きょう"
                    && !USER_DICTIONARY
                        .with_borrow_mut(|dictionary| dictionary.entries().contains_key("キョウ"))
                {
                    "今日".into()
                } else {
                    candidates.remove(0)
                }
            } else {
                reading.to_owned()
            };
            self.live.push_str(&self.reading[reading.len()..]);
        }
    }

    fn preview(&self) -> Cow<'_, str> {
        if let Some(conversion) = &self.conversion {
            return conversion.text().into();
        }
        let current = match self.form {
            Some(Form::Hiragana) => Cow::Owned(kana(&self.raw.to_ascii_lowercase())),
            Some(Form::Katakana) => Cow::Owned(to_katakana(&kana(&self.raw.to_ascii_lowercase()))),
            None if self.reverted && self.english => Cow::Borrowed(self.raw.as_str()),
            None if self.reverted => Cow::Borrowed(self.reading.as_str()),
            None => Cow::Borrowed(self.live.as_str()),
        };
        if self.prefix.is_empty() {
            current
        } else {
            Cow::Owned(self.prefix.iter().map(Self::preview).chain(once(current)).collect())
        }
    }

    pub fn registration_draft(&self) -> Option<RegistrationDraft<'_>> {
        let field = self.registration.as_ref()?;
        Some(RegistrationDraft {
            reading: self.focused_reading()?,
            text: &field.text,
            preedit: field.input.preedit(),
        })
    }

    pub fn menu_rows(&self, rows: usize) -> Vec<CandidateRow> {
        if let Some(field) = &self.registration {
            return field.input.menu_rows(rows.saturating_sub(1));
        }
        let Some(conversion) = &self.conversion else {
            return Vec::new();
        };
        let clause = conversion.active();
        let suffix = if conversion.active + 1 == conversion.clauses.len() {
            conversion.suffix.as_str()
        } else {
            ""
        };
        let (start, limit) = clause.page(rows);
        clause
            .candidates
            .iter()
            .enumerate()
            .skip(start)
            .take(limit)
            .map(|(i, word)| CandidateRow {
                digit: char::from(b'1' + (i - start) as u8),
                text: format!("{word}{suffix}"),
                selected: i == clause.selected,
            })
            .collect()
    }
}

impl Registration {
    fn key(&mut self, key: K, mods: KeyModifiers, rows: usize) -> KeyOutcome {
        // Modified editor shortcuts must not cancel this field's own preedit.
        if !mods.difference(KeyModifiers::SHIFT).is_empty()
            && !(mods == KeyModifiers::CONTROL
                && (matches!(key, K::Char('h' | 'j' | 'k' | 'm'))
                    || (key == K::Char('i') && self.input.conversion.is_some())))
        {
            return KeyOutcome::Ignored;
        }
        match self.input.key(key, mods, rows.saturating_sub(1)) {
            KeyOutcome::Pass(text) | KeyOutcome::Handled(text) => {
                if let Some(commit) = text {
                    self.text.push_str(&commit.text);
                }
            }
            KeyOutcome::Ignored => return KeyOutcome::Ignored,
        }
        KeyOutcome::Handled(None)
    }
}

impl Clause {
    fn new(reading: String, preferred: Option<String>) -> Self {
        let candidates = convert(&reading);
        Self::Convertible(Candidates::new(reading, candidates, preferred))
    }

    fn is_convertible(&self) -> bool {
        matches!(self, Self::Convertible(_))
    }

    fn text(&self) -> &str {
        match self {
            Self::Fixed(text) => text,
            Self::Convertible(c) => c.text(),
        }
    }
}

impl Candidates {
    fn new(reading: String, mut candidates: Vec<String>, preferred: Option<String>) -> Self {
        if let Some(preferred) = preferred {
            candidates.retain(|candidate| candidate != &preferred);
            candidates.insert(0, preferred);
        }
        promote_learned_candidate(&reading, &mut candidates);
        Self { reading, candidates, selected: 0, picked: false }
    }

    fn text(&self) -> &str {
        &self.candidates[self.selected]
    }

    fn page(&self, rows: usize) -> (usize, usize) {
        let limit = rows.saturating_sub(3).min(9);
        (self.selected / limit.max(1) * limit, limit)
    }
}

fn promote_learned_candidate(reading: &str, candidates: &mut [String]) -> bool {
    read(|history| {
        if let Some(text) = history.candidate(reading)
            && let Some(at) = candidates.iter().position(|c| c == text)
        {
            candidates[..=at].rotate_right(1);
            true
        } else {
            false
        }
    })
}

impl Conversion {
    fn text(&self) -> String {
        self.clauses
            .iter()
            .map(Clause::text)
            .chain([self.suffix.as_str()])
            .collect()
    }

    fn active(&self) -> &Candidates {
        let Clause::Convertible(c) = &self.clauses[self.active] else { unreachable!() };
        c
    }

    fn active_mut(&mut self) -> &mut Candidates {
        let Clause::Convertible(c) = &mut self.clauses[self.active] else { unreachable!() };
        c
    }

    fn cycle_clause(&mut self, backwards: bool) {
        let len = self.clauses.len();
        let step = if backwards { len - 1 } else { 1 };
        loop {
            self.active = (self.active + step) % len;
            if self.clauses[self.active].is_convertible() {
                break;
            }
        }
    }

    fn readings(&self) -> impl Iterator<Item = &str> {
        self.clauses.iter().filter_map(|clause| match clause {
            Clause::Convertible(c) => Some(c.reading.as_str()),
            Clause::Fixed(_) => None,
        })
    }

    fn boundaries(&self) -> impl Iterator<Item = usize> {
        self.readings().take(self.clauses.len() - 1).scan(0, |at, reading| {
            *at += reading.len();
            Some(*at)
        })
    }

    fn learn(&self, history: &mut History) -> bool {
        let mut changed = false;
        for clause in &self.clauses {
            let Clause::Convertible(clause) = clause else { continue };
            if clause.picked && is_kana_reading(&clause.reading)
                // Generated dates are not stable preferences.
                && !(clause.text().starts_with(|c: char| c.is_ascii_digit())
                    && date_reading(&clause.reading, ZonedDateTime::now().date()).is_some())
            {
                history.remember_candidate(&clause.reading, clause.text());
                changed = true;
            }
        }
        if !self.clauses.iter().all(Clause::is_convertible) {
            return changed;
        }
        let boundaries: Vec<_> = self.boundaries().collect();
        if boundaries != self.initial_boundaries {
            let reading: String = self.readings().collect();
            if is_kana_reading(&reading) {
                for &at in &self.initial_boundaries {
                    if !boundaries.contains(&at) {
                        history.remember_boundary(&reading, at, false);
                    }
                }
                for at in boundaries {
                    if !self.initial_boundaries.contains(&at) {
                        history.remember_boundary(&reading, at, true);
                    }
                }
                changed = true;
            }
        }
        changed
    }

    fn resize(&mut self, grow: bool) {
        let i = self.active;
        let mut left = self.active().reading.clone();
        let (has_next, mut right) = match self.clauses.get(i + 1) {
            Some(Clause::Convertible(c)) => (true, c.reading.clone()),
            _ if grow => return,
            _ => (false, String::new()),
        };
        if grow {
            let Some(first) = right.graphemes(true).next() else {
                return;
            };
            left.push_str(first);
            right.drain(..first.len());
        } else {
            let Some((at, _)) = left.grapheme_indices(true).next_back().filter(|(at, _)| *at > 0)
            else {
                return;
            };
            right.insert_str(0, &left[at..]);
            left.truncate(at);
        }
        self.clauses[i] = Clause::new(left, None);
        if right.is_empty() {
            self.clauses.remove(i + 1);
        } else if has_next {
            self.clauses[i + 1] = Clause::new(right, None);
        } else {
            self.clauses.insert(i + 1, Clause::new(right, None));
        }
    }
}

const CONVERSION_PUNCTUATION: [char; 4] = ['、', '。', '？', '！'];

fn is_symbol(c: char) -> bool {
    // The long vowel mark ー is a letter, not punctuation.
    !c.is_alphanumeric()
}

fn is_kana_reading(reading: &str) -> bool {
    !reading.is_empty() && reading.chars().all(|c| matches!(c, 'ぁ'..='ゖ' | 'ー'))
}

fn date_candidates(date: Date) -> [String; 2] {
    let weekday =
        ['月', '火', '水', '木', '金', '土', '日'][date.weekday().to_monday_zero_offset() as usize];
    [format!("{}/{}({weekday})", date.month(), date.day()), date.to_string()]
}

fn date_reading(reading: &str, today: Date) -> Option<(&str, Date, Option<Date>)> {
    match reading {
        "きょう" | "今日" => return Some(("今日", today, None)),
        "あした" | "あす" | "明日" => return Some(("明日", today.tomorrow().ok()?, None)),
        "きのう" | "昨日" => return Some(("昨日", today.yesterday().ok()?, None)),
        _ => {}
    }
    let short = reading.strip_suffix(['日', 'び']);
    let (label, weekday) = match short.unwrap_or(reading) {
        "月曜" | "げつよう" => ("月曜日", 0i64),
        "火曜" | "かよう" => ("火曜日", 1),
        "水曜" | "すいよう" => ("水曜日", 2),
        "木曜" | "もくよう" => ("木曜日", 3),
        "金曜" | "きんよう" => ("金曜日", 4),
        "土曜" | "どよう" => ("土曜日", 5),
        "日曜" | "にちよう" => ("日曜日", 6),
        _ => {
            let (month, day) = reading.split_once('/')?;
            let parse = |s: &str| {
                (s.len() <= 2 && s.bytes().all(|c| c.is_ascii_digit()))
                    .then(|| s.parse::<i8>().ok())
                    .flatten()
            };
            return Some((
                reading,
                Date::new(today.year(), parse(month)?, parse(day)?).ok()?,
                None,
            ));
        }
    };
    let this_week_offset = weekday - i64::from(today.weekday().to_monday_zero_offset());
    let next = today.checked_add(this_week_offset.rem_euclid(7).days()).ok()?;
    let last_week = today.checked_add((this_week_offset - 7).days()).ok();
    let label = if short.is_some() { label } else { label.trim_end_matches('日') };
    Some((label, next, last_week))
}

fn input_char(c: char) -> bool {
    c.is_ascii_graphic()
        || matches!(c, 'ぁ'..='ゖ' | 'ァ'..='ヶ' | 'ー' | '今' | '明' | '昨' | '日' | '月' | '火' | '水' | '木' | '金' | '土' | '曜')
        || CONVERSION_PUNCTUATION.contains(&c)
}

fn hiragana(c: char) -> char {
    if matches!(c, 'ァ'..='ヶ') { char::from_u32(c as u32 - 0x60).unwrap() } else { c }
}

struct RomanRule {
    key: &'static str,
    kana: &'static str,
    consumed: usize,
}

static ROMAJI: LazyLock<[Vec<RomanRule>; 256]> = LazyLock::new(|| {
    let mut rules = from_fn(|_| Vec::new());
    for line in include_str!("../assets/romaji.tsv")
        .lines()
        .filter(|line| !line.starts_with('#'))
        .rev()
    {
        let mut fields = line.split('\t');
        let key = fields.next().unwrap();
        let kana = fields.next().unwrap();
        let pending = fields.next().unwrap_or("");
        // Pending letters remain in the input, e.g. tch consumes t and leaves ch.
        assert!(key.ends_with(pending) && pending.len() < key.len());
        let consumed = key.len() - pending.len();
        rules[key.as_bytes()[0] as usize].push(RomanRule { key, kana, consumed });
    }
    for group in &mut rules {
        group.sort_by_key(|rule| Reverse(rule.key.len()));
    }
    rules
});

fn kana(raw: &str) -> String {
    let (reading, boundaries) = roman_to_kana(raw, false);
    if !boundaries.is_empty() {
        let (shared, shared_boundaries) = roman_to_kana(raw, true);
        let pending = |c: char| c.is_ascii_alphabetic() || is_symbol(c);
        let stem = reading.trim_end_matches(pending);
        let shared_stem = shared.trim_end_matches(pending);
        // Compare the completed kana, even while the user is typing the next syllable.
        if is_kana_reading(stem)
            && is_kana_reading(shared_stem)
            && reading_score(shared_stem, &shared_boundaries) > reading_score(stem, &boundaries)
        {
            return shared;
        }
    }
    reading
}

fn roman_to_kana(raw: &str, share_n: bool) -> (String, Vec<usize>) {
    let mut output = String::new();
    let mut boundaries = Vec::new();
    let mut at = 0;
    while let Some(c) = raw[at..].chars().next() {
        let rest = &raw[at..];
        if c.is_ascii_uppercase() {
            output.push_str(rest);
            break;
        }
        // A second n can start a completed syllable, but a pending y alone cannot.
        let ambiguous = matches!(rest.as_bytes(), [b'n', b'n', vowel, ..]
            | [b'n', b'n', b'y', vowel, ..] if b"aiueo".contains(vowel));
        if ambiguous {
            boundaries.push(output.len() + 'ん'.len_utf8());
        }
        if share_n && ambiguous {
            output.push('ん');
            at += 1;
        } else if let Some(rule) = ROMAJI[raw.as_bytes()[at] as usize]
            .iter()
            .find(|rule| rest.starts_with(rule.key))
        {
            output.push_str(rule.kana);
            at += rule.consumed;
        } else {
            output.push(match c {
                '.' | ',' if at > 0 && raw.as_bytes()[at - 1].is_ascii_digit() => c,
                '-' => 'ー',
                ',' => '、',
                '.' => '。',
                '!' => '！',
                '?' => '？',
                '[' => '「',
                ']' => '」',
                '~' => '〜',
                '{' => '｛',
                '}' => '｝',
                _ => hiragana(c),
            });
            at += c.len_utf8();
        }
    }
    (output, boundaries)
}

#[cfg(test)]
mod tests {
    use std::{
        fs::{remove_file, write},
        io::Result,
    };

    use tempfile::tempdir;

    use super::*;
    use crate::load_history;

    #[test]
    fn double_n_and_reading_edits_keep_the_same_live_candidate() {
        let dir = tempdir().unwrap();
        load_history(&dir.path().join("session.sqlite"));
        let mut input = JapaneseInput::default();
        let key = |input: &mut JapaneseInput, key| input.key(key, KeyModifiers::NONE, 12);
        // Select a dictionary candidate with the unambiguous spelling first.
        for c in "joutaisen'i ".chars() {
            key(&mut input, K::Char(c));
        }
        key(&mut input, K::Down);
        let row = input
            .menu_rows(12)
            .into_iter()
            .find(|row| row.text == "遷移")
            .map(|row| row.digit)
            .expect("遷移 is a candidate for せんい");
        let KeyOutcome::Handled(Some(selected)) = key(&mut input, K::Char(row)) else { panic!() };
        assert_eq!(selected.text, "状態遷移");
        assert_eq!(selected.clauses[1], ("せんい".into(), "遷移".into()));

        for c in "joutaisenn".chars() {
            key(&mut input, K::Char(c));
        }
        let before_vowel = input.preedit().unwrap().into_owned();
        key(&mut input, K::Char('i'));
        assert_eq!(input.preedit().as_deref(), Some("状態遷移"));
        key(&mut input, K::Backspace);
        assert_eq!(input.preedit().unwrap(), before_vowel);
        key(&mut input, K::Char('i'));
        assert_eq!(input.preedit().as_deref(), Some("状態遷移"));
        let KeyOutcome::Handled(Some(committed)) = key(&mut input, K::Enter) else { panic!() };
        assert_eq!(committed.text, "状態遷移");
        assert_eq!(committed.clauses, selected.clauses);
    }

    #[test]
    fn specified_symbols_and_digits_stay_halfwidth() {
        let ascii = "0123456789()'\":;#$%&@\\^_`|*+/<=>";
        let wide = "０１２３４５６７８９（）＇＂：；＃＄％＆＠＼＾＿｀｜＊＋／＜＝＞";
        let key = |input: &mut JapaneseInput, c| input.key(K::Char(c), KeyModifiers::NONE, 12);
        for (narrow, wide) in ascii.chars().zip(wide.chars()) {
            for symbol in [narrow, wide] {
                let mut input = JapaneseInput::default();
                for c in "henkan".chars() {
                    key(&mut input, c);
                }
                // The extra kana avoids interpreting the apostrophe as part of n'.
                key(&mut input, 'a');
                key(&mut input, symbol);
                assert!(input.preedit().unwrap().ends_with(narrow), "{symbol}");
                assert!(
                    matches!(input.key(K::Enter, KeyModifiers::NONE, 12), KeyOutcome::Handled(Some(s)) if s.text.ends_with(narrow)),
                    "{symbol}"
                );
            }
        }
        let mut input = JapaneseInput::default();
        assert!(matches!(key(&mut input, '　'), KeyOutcome::Handled(Some(s)) if s.text == " "));
        assert_eq!(convert(&format!("{wide}　")).last().unwrap(), &format!("{ascii} "));
        for c in "henkan(+1/)".chars().chain([' ']) {
            key(&mut input, c);
        }
        let rows = input.menu_rows(12);
        assert!(!rows.is_empty());
        assert!(
            rows.iter()
                .all(|row| !row.text.contains(|c| c == '　' || wide.contains(c)))
        );
        assert!(
            matches!(input.key(K::Enter, KeyModifiers::NONE, 12), KeyOutcome::Handled(Some(s)) if s.text.ends_with("(+1/)"))
        );
    }

    #[test]
    fn hyphen_types_a_long_vowel_in_japanese_but_stays_ascii_in_english() {
        for (raw, expected) in [("ra-men", "ラーメン"), ("Git-Hub", "Git-Hub")] {
            let mut input = JapaneseInput::default();
            for c in raw.chars() {
                input.key(K::Char(c), KeyModifiers::NONE, 12);
            }
            assert_eq!(input.preedit().as_deref(), Some(expected), "{raw}");
            assert!(
                matches!(input.key(K::Enter, KeyModifiers::NONE, 12), KeyOutcome::Handled(Some(s)) if s.text == expected),
                "{raw}"
            );
        }
    }

    #[test]
    fn user_dictionary_reloads_words_used_inside_sentences() -> Result<()> {
        let dir = tempdir()?;
        let path = dir.path().join("ime-dictionary.tsv");
        set_user_dictionary(path.clone());
        let sentence = "このふぉーくをつかう";
        let live = |reading: &str| {
            let mut input = JapaneseInput::default();
            for c in reading.chars() {
                input.key(K::Char(c), KeyModifiers::NONE, 12);
            }
            input.preedit().unwrap().into_owned()
        };
        let original = convert(sentence);
        assert!(!original.iter().any(|text| text.contains("ForkKit")));

        write(
            &path,
            "# Example\nふぉーく\tForkKit\nフォーク\tFork Pro\tproper-noun\nへんかん\t偏換\n",
        )?;
        assert_eq!(live("henkan"), "偏換");
        assert_eq!(live(sentence), "このForkKitを使う");
        let isolated = convert("ふぉーく");
        assert!(isolated.contains(&"ForkKit".to_owned()), "{isolated:?}");
        assert!(isolated.contains(&"Fork Pro".to_owned()), "{isolated:?}");
        let in_sentence = convert(sentence);
        assert!(in_sentence.contains(&"このForkKitを使う".to_owned()), "{in_sentence:?}");

        let invalid = "# Example\nふぉーく\tWrong\tverb\n";
        assert!(
            validate_user_dictionary(invalid)
                .unwrap_err()
                .to_string()
                .contains("line 2")
        );
        write(&path, invalid)?;
        assert_eq!(convert(sentence), in_sentence);

        write(&path, "ふぉーく\tNewFork\n")?;
        let updated = convert(sentence);
        assert!(updated.contains(&"このNewForkを使う".to_owned()), "{updated:?}");
        assert!(!updated.iter().any(|text| text.contains("ForkKit")));
        assert_eq!(live(sentence), "このNewForkを使う");

        remove_file(path)?;
        assert_eq!(convert(sentence), original);
        Ok(())
    }

    #[test]
    fn registering_targets_only_the_focused_clause_without_its_punctuation() {
        let mut input = JapaneseInput::default();
        for c in "henkan.".chars() {
            input.key(K::Char(c), KeyModifiers::NONE, 12);
        }
        input.key(K::Left, KeyModifiers::NONE, 12);
        input.key(K::Down, KeyModifiers::NONE, 12);
        let before = input.preedit().unwrap().into_owned();
        let start = input.active_clause().unwrap().start;
        assert!(start > 0);
        assert!(input.start_registration());
        assert_eq!(input.paste_registration("独自語"), Some(true));
        let draft = input.registration_draft().unwrap();
        assert_eq!((draft.reading, draft.text, draft.preedit), ("ん", "独自語", None));
        assert!(input.menu_rows(12).is_empty());
        assert_eq!(input.registration_entry(), Some(("ん", "独自語")));
        assert_eq!(input.preedit().as_deref(), Some(before.as_str()));
        input.finish_registration();
        let expected = format!("{}独自語。", &before[..start]);
        assert_eq!(input.preedit().as_deref(), Some(expected.as_str()));
        assert!(
            matches!(input.key(K::Enter, KeyModifiers::NONE, 12), KeyOutcome::Handled(Some(s)) if s.text == expected)
        );
    }

    #[test]
    fn user_dictionary_connects_prefixes_and_suffixes_to_words() -> Result<()> {
        let dir = tempdir()?;
        let path = dir.path().join("ime-dictionary.tsv");
        write(&path, "み\t未了-\tprefix\nたち\t組々\tsuffix\n")?;
        set_user_dictionary(path);
        for (reading, expected) in [("みしょり", "未了-処理"), ("かいしゃたち", "会社組々")]
        {
            let candidates = convert(reading);
            assert!(candidates.iter().any(|text| text == expected), "{candidates:?}");
        }
        Ok(())
    }

    #[test]
    fn double_n_can_end_before_a_vowel_or_y() {
        for (raw, text) in [
            ("innyou", "引用"),
            ("gennin", "原因"),
            ("innyou.", "引用。"),
            ("annai", "案内"),
            ("konnichiha", "こんにちは"),
            ("shizennni", "自然に"),
        ] {
            let mut input = JapaneseInput::default();
            for c in raw.chars() {
                input.key(K::Char(c), KeyModifiers::NONE, 12);
            }
            assert_eq!(input.preedit().as_deref(), Some(text), "{raw}");
            if !raw.ends_with('.') {
                input.key(K::Char(' '), KeyModifiers::NONE, 12);
            }
            assert!(
                matches!(input.key(K::Enter, KeyModifiers::NONE, 12), KeyOutcome::Handled(Some(s)) if s.text == text),
                "{raw}"
            );
        }
    }

    #[test]
    fn unfinished_y_after_double_n_does_not_add_another_mora() {
        let mut input = JapaneseInput::default();
        for c in "inny".chars() {
            input.key(K::Char(c), KeyModifiers::NONE, 12);
        }
        input.key(K::Char('j'), KeyModifiers::CONTROL, 12);
        assert_eq!(input.preedit().as_deref(), Some("いんy"));
    }

    #[test]
    fn trailing_symbols_do_not_change_the_japanese_conversion() {
        let key = |input: &mut JapaneseInput, c| input.key(K::Char(c), KeyModifiers::NONE, 12);
        for raw in ["syokiunnyou", "shokiunnyou"] {
            let mut input = JapaneseInput::default();
            for c in raw.chars() {
                key(&mut input, c);
            }
            assert_eq!(input.preedit().as_deref(), Some("初期運用"), "{raw}");
            key(&mut input, ']');
            assert_eq!(input.preedit().as_deref(), Some("初期運用」"), "{raw}]");
            assert!(input.menu_rows(12).is_empty());
            input.key(K::Backspace, KeyModifiers::NONE, 12);
            assert_eq!(input.preedit().as_deref(), Some("初期運用"));
            for c in [']', '+', ' '] {
                key(&mut input, c);
            }
            assert_eq!(input.preedit().as_deref(), Some("初期運用」+"));
            input.key(K::Down, KeyModifiers::NONE, 12); // The suffix belongs to the last clause.
            let rows = input.menu_rows(12);
            assert!(!rows.is_empty() && rows.iter().all(|row| row.text.ends_with("」+")));
            assert!(
                matches!(input.key(K::Enter, KeyModifiers::NONE, 12), KeyOutcome::Handled(Some(s)) if s.text == "初期運用」+")
            );
        }
        for (raw, expected) in [("kyou]", "今日」"), ("nihongok]", "日本語k」"), ("test]", "test]")]
        {
            let mut input = JapaneseInput::default();
            for c in raw.chars() {
                key(&mut input, c);
            }
            assert_eq!(input.preedit().as_deref(), Some(expected), "{raw}");
            assert!(
                matches!(input.key(K::Enter, KeyModifiers::NONE, 12), KeyOutcome::Handled(Some(s)) if s.text == expected),
                "{raw}"
            );
        }
    }

    #[test]
    fn backspace_reconverts_after_deleting_one_reading_character() {
        let mut input = JapaneseInput::default();
        let key = |input: &mut JapaneseInput, key| input.key(key, KeyModifiers::NONE, 12);
        for c in "shizennnikanji".chars() {
            key(&mut input, K::Char(c));
        }
        assert_eq!(input.preedit().as_deref(), Some("自然に感じ"));
        assert!(matches!(key(&mut input, K::Backspace), KeyOutcome::Handled(None)));
        let mut shortened = JapaneseInput::default();
        for c in "しぜんにかん".chars() {
            key(&mut shortened, K::Char(c));
        }
        assert_eq!(input.preedit(), shortened.preedit());
        for c in "ji ".chars() {
            key(&mut input, K::Char(c));
        }
        assert_eq!(input.preedit().as_deref(), Some("自然に感じ"));
        assert!(!input.menu_rows(12).is_empty());
        key(&mut input, K::Backspace);
        assert_eq!(input.preedit().as_deref(), Some("しぜんにかんじ"));
        input.key(K::Char('h'), KeyModifiers::CONTROL, 12);
        assert_eq!(input.preedit().as_deref(), Some("しぜんにかん"));
    }

    #[test]
    fn backspace_keeps_the_first_kana_of_a_two_kana_romaji_token() {
        let mut input = JapaneseInput::default();
        for c in "kya".chars() {
            input.key(K::Char(c), KeyModifiers::NONE, 12);
        }
        input.key(K::Backspace, KeyModifiers::NONE, 12);
        input.key(K::Char('j'), KeyModifiers::CONTROL, 12);
        assert_eq!(input.preedit().as_deref(), Some("き"));
    }

    #[test]
    fn kana_shortcuts_keep_other_clauses_after_resizing_and_moving_focus() {
        for (shortcut, first, last) in
            [('j', "しょ", "きうんよう"), ('i', "ショ", "キウンヨウ"), ('k', "ショ", "キウンヨウ")]
        {
            let mut input = JapaneseInput::default();
            let key = |input: &mut JapaneseInput, key| input.key(key, KeyModifiers::NONE, 12);
            for c in "syokiunnyou.".chars() {
                key(&mut input, K::Char(c));
            }
            let initial = input.preedit().unwrap();
            assert_eq!(&initial[input.active_clause().unwrap()], "初期");
            key(&mut input, K::Left);
            let resized = input.preedit().unwrap().into_owned();
            let tail = &resized[input.active_clause().unwrap().end..];
            assert_eq!(input.focused_reading(), Some("しょ"));

            assert!(matches!(
                input.key(K::Char(shortcut), KeyModifiers::CONTROL, 12),
                KeyOutcome::Handled(None)
            ));
            assert_eq!(input.preedit().unwrap(), format!("{first}{tail}"));
            assert_eq!(input.focused_reading(), Some("しょ"));
            assert_eq!(input.active_clause(), Some(0..first.len()));

            key(&mut input, K::Down);
            assert_eq!(input.focused_reading(), Some("きうんよう"));
            input.key(K::Char(shortcut), KeyModifiers::CONTROL, 12);
            let expected = format!("{first}{last}。");
            let actual = input.preedit().unwrap();
            assert_eq!(actual, expected);
            assert_eq!(input.focused_reading(), Some("きうんよう"));
            assert_eq!(&actual[input.active_clause().unwrap()], format!("{last}。"));
            assert!(
                matches!(key(&mut input, K::Enter), KeyOutcome::Handled(Some(s)) if s.text == expected)
            );
        }
    }

    #[test]
    fn confirmed_candidate_is_shared_after_reload_and_used_for_live_preedit() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("session.sqlite");
        load_history(&path);
        let mut input = JapaneseInput::default();
        let key = |input: &mut JapaneseInput, key| input.key(key, KeyModifiers::NONE, 12);
        let start = |input: &mut JapaneseInput, expected| {
            for c in "henkan".chars() {
                key(input, K::Char(c));
            }
            assert_eq!(input.preedit().as_deref(), Some(expected));
            key(input, K::Char(' '));
        };
        start(&mut input, "変換");
        key(&mut input, K::Char(' '));
        key(&mut input, K::Esc);
        key(&mut input, K::Esc);
        assert!(read(|h| h.candidate("へんかん").is_none()));
        start(&mut input, "変換");
        assert!(
            matches!(key(&mut input, K::Enter), KeyOutcome::Handled(Some(s)) if s.text == "変換")
        );
        assert!(read(|h| h.candidate("へんかん").is_none()));
        start(&mut input, "変換");
        assert!(
            matches!(key(&mut input, K::Char('2')), KeyOutcome::Handled(Some(s)) if s.text == "返還")
        );
        load_history(&path);
        start(&mut input, "返還");
        assert_eq!(
            input.menu_rows(12)[0],
            CandidateRow { digit: '1', text: "返還".into(), selected: true }
        );
        key(&mut input, K::Esc);
        key(&mut input, K::Esc);
        for c in "henkanm".chars() {
            key(&mut input, K::Char(c));
        }
        assert_eq!(input.preedit().as_deref(), Some("返還m"));
        key(&mut input, K::Backspace);
        assert!(
            matches!(key(&mut input, K::Enter), KeyOutcome::Handled(Some(s)) if s.text == "返還")
        );
    }

    #[test]
    fn confirmed_boundary_edits_record_local_context_only() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("session.sqlite");
        load_history(&path);
        let mut input = JapaneseInput::default();
        let key = |input: &mut JapaneseInput, key| input.key(key, KeyModifiers::NONE, 12);
        let start = |input: &mut JapaneseInput, reading: &str| {
            for c in reading.chars().chain([' ']) {
                key(input, K::Char(c));
            }
        };
        let full = "きょうはいしゃにいく";
        start(&mut input, full);
        assert_eq!(input.preedit().as_deref(), Some("強廃車に行く"));
        key(&mut input, K::Esc);
        key(&mut input, K::Esc);
        start(&mut input, "きょうはいしゃにい");
        key(&mut input, K::Right);
        key(&mut input, K::Left);
        key(&mut input, K::Enter);
        assert!(read(|h| h.boundaries(full).is_empty()));
        start(&mut input, "きょうはいしゃにい");
        key(&mut input, K::Right);
        key(&mut input, K::Enter);
        load_history(&path);
        for c in full.chars() {
            key(&mut input, K::Char(c));
        }
        assert_eq!(input.preedit().as_deref(), Some("今日は医者に行く"));
        key(&mut input, K::Char(' '));
        assert_eq!(input.preedit().as_deref(), Some("今日は医者に行く"));
        let preedit = input.preedit().unwrap();
        assert_eq!(&preedit[input.active_clause().unwrap()], "今日は");
    }

    #[test]
    fn today_candidates_use_japanese_weekday_and_iso_date() {
        let date = Date::new(2024, 2, 29).unwrap();
        assert_eq!(date_candidates(date), ["2/29(木)", "2024-02-29"]);
        let date = Date::new(2025, 1, 5).unwrap();
        assert_eq!(date_candidates(date), ["1/5(日)", "2025-01-05"]);
    }

    #[test]
    fn numeric_periods_and_commas_stay_ascii_without_starting_conversion() {
        for raw in ["1.2.3", "1,000"] {
            let mut input = JapaneseInput::default();
            for c in raw.chars() {
                assert!(matches!(
                    input.key(K::Char(c), KeyModifiers::NONE, 12),
                    KeyOutcome::Handled(None)
                ));
                assert!(input.menu_rows(12).is_empty());
            }
            assert_eq!(input.preedit().as_deref(), Some(raw));
            assert!(
                matches!(input.key(K::Enter, KeyModifiers::NONE, 12), KeyOutcome::Handled(Some(s)) if s.text == raw)
            );
        }
    }

    #[test]
    fn date_readings_resolve_across_month_and_year_boundaries() {
        let today = Date::new(2025, 12, 31).unwrap();
        for (reading, label, iso, last_week) in [
            ("明日", "明日", "2026-01-01", None),
            ("げつようび", "月曜日", "2026-01-05", Some("2025-12-22")),
            ("水曜", "水曜", "2025-12-31", Some("2025-12-24")),
            ("1/5", "1/5", "2025-01-05", None),
        ] {
            let (actual_label, date, previous_week) = date_reading(reading, today).unwrap();
            assert_eq!((actual_label, date.to_string().as_str()), (label, iso));
            assert_eq!(previous_week.map(|d| d.to_string()).as_deref(), last_week);
        }
        for invalid in ["2/29", "4/31", "12/7/2", "+1/5"] {
            assert!(date_reading(invalid, today).is_none(), "{invalid}");
        }
    }

    #[test]
    fn dates_are_pickable_without_changing_the_default_text() {
        let today = ZonedDateTime::now().date();
        for (raw, label, date) in [
            ("ashita", "明日", today.tomorrow().unwrap()),
            ("12/7", "12/7", Date::new(today.year(), 12, 7).unwrap()),
        ] {
            let mut input = JapaneseInput::default();
            for c in raw.chars().chain([' ']) {
                input.key(K::Char(c), KeyModifiers::NONE, 12);
            }
            assert_eq!(input.preedit().as_deref(), Some(label));
            let candidates = &input.conversion.as_ref().unwrap().active().candidates;
            assert_eq!(candidates[1..3], date_candidates(date));
            assert!(
                matches!(input.key(K::Char('3'), KeyModifiers::NONE, 12), KeyOutcome::Handled(Some(s)) if s.text == date.to_string())
            );
        }
        let mut input = JapaneseInput::default();
        for c in "getsuyou ".chars() {
            input.key(K::Char(c), KeyModifiers::NONE, 12);
        }
        let this_week_offset = -i64::from(today.weekday().to_monday_zero_offset());
        let last_monday = today.checked_add((this_week_offset - 7).days()).unwrap();
        let candidates = &input.conversion.as_ref().unwrap().active().candidates;
        assert_eq!(candidates[0], "月曜");
        assert_eq!(candidates[3..5], date_candidates(last_monday));
        assert!(
            matches!(input.key(K::Char('5'), KeyModifiers::NONE, 12), KeyOutcome::Handled(Some(s)) if s.text == last_monday.to_string())
        );
    }
}
