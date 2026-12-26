use std::{
    array::from_fn,
    borrow::Cow,
    cmp::Reverse,
    iter::once,
    mem::take,
    ops::Range,
    sync::LazyLock,
};

use jiff::{ToSpan, civil::Date};
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    DictionaryError, Engine, Key as K, Modifiers,
    history::History,
    shizuku::{KkcCore, MAX_LENGTH, halfwidth, to_katakana, user_dictionary::for_each_entry},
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

pub fn validate_user_dictionary(text: &str) -> Result<(), DictionaryError> {
    for_each_entry(text, |_, _, _| {})
}

/// Normalized reading, spelling and part-of-speech ID for one dictionary line.
pub fn dictionary_entry(line: &str) -> Result<Option<(String, String, usize)>, DictionaryError> {
    let mut entry = None;
    for_each_entry(line, |ruby, word, cid| {
        entry.get_or_insert_with(|| (ruby, word.to_owned(), cid));
    })?;
    Ok(entry)
}

pub fn with_registered_word(
    text: &str,
    reading: &str,
    word: &str,
) -> Result<Option<String>, DictionaryError> {
    if !is_kana_reading(reading) || word.trim().is_empty() || word.chars().any(char::is_control) {
        return Err(DictionaryError::InvalidWord);
    }
    let word = word.trim();
    let line = format!("{reading}\t{word}\n");
    validate_user_dictionary(&line)?;
    let reading = to_katakana(reading);
    let mut duplicate = false;
    for_each_entry(text, |ruby, spelling, _| {
        duplicate |= ruby == reading && spelling == word;
    })?;
    if duplicate {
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
    form: Option<String>,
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

impl Form {
    fn apply(self, reading: String) -> String {
        match self {
            Self::Hiragana => reading,
            Self::Katakana => to_katakana(&reading),
        }
    }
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
            field.text.push_str(&field.input.preview());
            field.input = Self::default();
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

    pub fn key(
        &mut self,
        key: K,
        mods: Modifiers,
        rows: usize,
        engine: &mut Engine,
        today: Date,
    ) -> KeyOutcome {
        use KeyOutcome::{Handled, Ignored, Pass};

        if let Some(field) = &mut self.registration {
            if mods == Modifiers::None && !field.input.has_preedit() {
                match key {
                    K::Esc => self.registration = None,
                    K::Backspace => {
                        if let Some((at, _)) = field.text.grapheme_indices(true).next_back() {
                            field.text.truncate(at);
                        }
                    }
                    K::Char(' ') if !field.text.is_empty() => field.text.push(' '),
                    K::Enter => return Ignored,
                    _ => return field.key(key, mods, rows, engine, today),
                }
                return Handled(None);
            }
            // Let the GUI's explicit clipboard shortcut reach clipboard_paste.
            if mods == Modifiers::ControlShift && matches!(key, K::Char('v' | 'V')) {
                return Pass(None);
            }
            return field.key(key, mods, rows, engine, today);
        }
        if key == K::Shift {
            return if self.literal && self.conversion.is_none() {
                Handled(Some(self.commit(engine, today)).filter(|commit| !commit.text.is_empty()))
            } else {
                Ignored
            };
        }
        // Legacy terminals report no modifier releases; infer release from an unshifted key.
        if !matches!(mods, Modifiers::Shift | Modifiers::ControlShift | Modifiers::OtherShift) {
            self.shift_released();
        }
        let shifted_letter =
            mods == Modifiers::Shift && matches!(key, K::Char(c) if c.is_ascii_alphabetic());
        let starts_literal = shifted_letter
            || (mods == Modifiers::None && matches!(key, K::Char(c) if c.is_ascii_uppercase()));

        // A literal ideographic space is text, unlike the Space key used for conversion.
        if key == K::Char('　') && matches!(mods, Modifiers::None | Modifiers::Shift) {
            let mut commit = self.commit(engine, today);
            commit.text.push(' ');
            return Handled(Some(commit));
        }
        if self.has_preedit() && mods == Modifiers::Control {
            let form = match key {
                K::Char('j') => Some(Form::Hiragana),
                K::Char('k') => Some(Form::Katakana),
                K::Char('i') if self.conversion.is_some() => Some(Form::Katakana),
                _ => None,
            };
            if let Some(form) = form {
                if let Some(conversion) = &mut self.conversion {
                    let clause = conversion.active_mut();
                    let text = form.apply(clause.reading.clone());
                    clause.selected =
                        clause.candidates.iter().position(|c| *c == text).unwrap_or_else(|| {
                            clause.candidates.push(text);
                            clause.candidates.len() - 1
                        });
                    clause.picked = false;
                } else {
                    for run in &mut self.prefix {
                        if !run.literal {
                            run.form = Some(
                                form.apply(kana(&run.raw.to_ascii_lowercase(), &mut engine.core)),
                            );
                        }
                    }
                    if !self.raw.is_empty() && (self.prefix.is_empty() || !self.literal) {
                        self.form = Some(
                            form.apply(kana(&self.raw.to_ascii_lowercase(), &mut engine.core)),
                        );
                    }
                }
                return Handled(None);
            }
        }
        let (key, mods) = if self.has_preedit() {
            match (key, mods) {
                (K::Char('h'), Modifiers::Control) => (K::Backspace, Modifiers::None),
                (K::Char('m'), Modifiers::Control) => (K::Enter, Modifiers::None),
                (K::Tab | K::BackTab, Modifiers::None | Modifiers::Shift) => {
                    if self.conversion.is_none() {
                        if self.reverted
                            || self.form.is_some()
                            || (self.prefix.is_empty() && self.live_clauses.is_empty())
                        {
                            return Ignored;
                        }
                        // Explicit conversion can respell a live preview (e.g. an unfinished
                        // syllable).
                        let conversion = self.build_conversion(engine, today);
                        if conversion.readings().nth(1).is_none()
                            || conversion.text() != self.preview()
                        {
                            return Ignored;
                        }
                        self.conversion = Some(conversion);
                    }
                    let backwards = key == K::BackTab || mods == Modifiers::Shift;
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
                (K::Char(d @ '1'..='9'), Modifiers::None) => {
                    let clause = conversion.active_mut();
                    let (start, limit) = clause.page(rows);
                    let row = (d as usize) - ('1' as usize);
                    if row < limit && start + row < clause.candidates.len() {
                        clause.selected = start + row;
                        clause.picked = true;
                        return Handled(Some(self.commit(engine, today)));
                    }
                }
                (K::Enter, Modifiers::None) => return Handled(Some(self.commit(engine, today))),
                (K::Esc | K::Backspace, Modifiers::None) => {
                    self.conversion = None;
                    self.revert_reading();
                }
                (K::Up, Modifiers::None) => {
                    if let Some(i) = conversion.clauses[..conversion.active]
                        .iter()
                        .rposition(Clause::is_convertible)
                    {
                        conversion.active = i;
                    }
                }
                (K::Down, Modifiers::None) => {
                    if let Some(i) = conversion.clauses[conversion.active + 1..]
                        .iter()
                        .position(Clause::is_convertible)
                    {
                        conversion.active += 1 + i;
                    }
                }
                (K::Left | K::Right, Modifiers::None) => conversion.resize(key == K::Right, engine),
                (K::Char(' '), Modifiers::None | Modifiers::Shift) => {
                    let clause = conversion.active_mut();
                    let len = clause.candidates.len();
                    let step = if mods == Modifiers::Shift { len - 1 } else { 1 };
                    clause.selected = (clause.selected + step) % len;
                    clause.picked = clause.selected != 0;
                }
                (K::Char(c), Modifiers::None | Modifiers::Shift) if input_char(halfwidth(c)) => {
                    let text = self.commit(engine, today);
                    self.push(halfwidth(c), engine, today);
                    return Handled(Some(text));
                }
                _ => return Ignored,
            }
            return Handled(None);
        }
        if matches!(mods, Modifiers::None | Modifiers::Shift)
            && let K::Char(c) = key
            && input_char(halfwidth(c))
        {
            let literal = self.literal || starts_literal;
            let text = (self.form.is_some()
                || self.raw.chars().count()
                    + self.prefix.iter().map(|run| run.raw.chars().count()).sum::<usize>()
                    == 128)
                .then(|| self.commit(engine, today));
            self.literal = literal;
            self.shift_literal |= shifted_letter;
            self.push(halfwidth(c), engine, today);
            return Handled(text);
        } else if !self.has_preedit() {
            return Pass(None);
        } else if matches!(key, K::Up | K::Down | K::Left | K::Right) {
            return Ignored;
        } else if matches!(mods, Modifiers::None | Modifiers::Shift) {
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
                    run.update_reading(engine);
                    if self.prefix.last().is_some_and(|run| run.raw.is_empty()) {
                        self.prefix.pop();
                    }
                }
                K::Char(' ') => {
                    if mods == Modifiers::None
                        && (self.raw.is_empty() || self.form.is_none() && self.english)
                        && self.prefix.iter().all(|run| run.literal)
                    {
                        let literal = self.literal;
                        let mut commit = self.commit(engine, today);
                        commit.text.push(' ');
                        self.literal = literal;
                        return Handled(Some(commit));
                    } else {
                        self.start_conversion(engine, today);
                    }
                }
                K::Enter => return Handled(Some(self.commit(engine, today))),
                K::Char(_) => return Pass(Some(self.commit(engine, today))),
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

    fn push(&mut self, c: char, engine: &mut Engine, today: Date) {
        self.raw.push(c);
        self.reverted = false;
        self.update_reading(engine);
        if !self.english && self.reading.ends_with(CONVERSION_PUNCTUATION) {
            self.start_conversion(engine, today);
        }
    }

    fn revert_reading(&mut self) {
        self.form = None;
        self.reverted = true;
        for run in &mut self.prefix {
            run.revert_reading();
        }
    }

    pub fn commit(&mut self, engine: &mut Engine, today: Date) -> Commit {
        let mut input = take(self);
        if ((!input.raw.is_empty() && !input.english) || input.prefix.iter().any(|r| !r.english))
            && let Some(conversion) = &input.conversion
        {
            conversion.learn(&mut engine.history, today);
        }
        let text = if input.conversion.is_some() || !input.prefix.is_empty() || input.reverted {
            input.preview().into_owned()
        } else if let Some(form) = &mut input.form {
            take(form)
        } else {
            take(&mut input.live)
        };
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
    fn start_conversion(&mut self, engine: &mut Engine, today: Date) {
        self.conversion = Some(self.build_conversion(engine, today));
        self.form = None;
    }

    fn build_conversion(&self, engine: &mut Engine, today: Date) -> Conversion {
        if self.prefix.is_empty() {
            self.convert_run(engine, today)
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
                    let conversion = run.convert_run(engine, today);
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
                run.update_reading(engine);
                run.convert_run(engine, today)
            }
        }
    }

    fn convert_run(&self, engine: &mut Engine, today: Date) -> Conversion {
        let lowercase;
        let reading = if self.literal || self.raw.bytes().any(|c| c.is_ascii_uppercase()) {
            lowercase = kana(&self.raw.to_ascii_lowercase(), &mut engine.core);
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
            && let Some((label, date, previous_week)) = date_reading(stem, today)
        {
            let mut candidates = engine.core.convert(stem);
            let formats: Vec<_> =
                once(date).chain(previous_week).flat_map(date_candidates).collect();
            candidates.retain(|text| text != label && !formats.contains(text));
            candidates.splice(..0, once(label.to_owned()).chain(formats));
            vec![Clause::Convertible(Candidates::new(
                stem.into(),
                candidates,
                None,
                &engine.history,
            ))]
        } else {
            let preferences = engine.history.boundaries(stem);
            let (candidates, parts) = engine.core.convert_with_clauses(stem, &preferences);
            if !self.english && parts.len() > 1 {
                parts
                    .into_iter()
                    .map(|(reading, text)| Clause::new(reading, Some(text), engine))
                    .collect()
            } else {
                let mut clause = Candidates::new(stem.into(), candidates, None, &engine.history);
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

    fn update_reading(&mut self, engine: &mut Engine) {
        self.live_clauses.clear();
        if self.literal {
            self.reading.clone_from(&self.raw);
            self.live.clone_from(&self.raw);
            self.english = true;
            return;
        }
        self.reading = kana(&self.raw, &mut engine.core);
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
                let preferences = engine.history.boundaries(reading);
                let (mut candidates, mut parts) =
                    engine.core.convert_with_clauses(reading, &preferences);
                if parts.len() > 1 {
                    for (reading, text) in &mut parts {
                        // Only look up alternatives if there is a learned spelling to check.
                        if engine.history.candidate(reading).is_some_and(|pick| pick != text) {
                            Clause::new(reading.clone(), Some(take(text)), engine)
                                .text()
                                .clone_into(text);
                        }
                    }
                    self.live_clauses = parts;
                    self.live_clauses.iter().map(|(_, text)| text.as_str()).collect()
                } else if !promote_learned_candidate(reading, &mut candidates, &engine.history)
                    && reading == "きょう"
                    && !engine.core.entries.contains_key("キョウ")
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
        let current = match self.form.as_deref() {
            Some(text) => Cow::Borrowed(text),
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
    fn key(
        &mut self,
        key: K,
        mods: Modifiers,
        rows: usize,
        engine: &mut Engine,
        today: Date,
    ) -> KeyOutcome {
        // Modified editor shortcuts must not cancel this field's own preedit.
        if !matches!(mods, Modifiers::None | Modifiers::Shift)
            && !(mods == Modifiers::Control
                && (matches!(key, K::Char('h' | 'j' | 'k' | 'm'))
                    || (key == K::Char('i') && self.input.conversion.is_some())))
        {
            return KeyOutcome::Ignored;
        }
        match self.input.key(key, mods, rows.saturating_sub(1), engine, today) {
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
    fn new(reading: String, preferred: Option<String>, engine: &mut Engine) -> Self {
        let candidates = engine.core.convert(&reading);
        Self::Convertible(Candidates::new(reading, candidates, preferred, &engine.history))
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
    fn new(
        reading: String,
        mut candidates: Vec<String>,
        preferred: Option<String>,
        history: &History,
    ) -> Self {
        if let Some(preferred) = preferred {
            candidates.retain(|candidate| candidate != &preferred);
            candidates.insert(0, preferred);
        }
        promote_learned_candidate(&reading, &mut candidates, history);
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

fn promote_learned_candidate(reading: &str, candidates: &mut [String], history: &History) -> bool {
    if let Some(text) = history.candidate(reading)
        && let Some(at) = candidates.iter().position(|c| c == text)
    {
        candidates[..=at].rotate_right(1);
        true
    } else {
        false
    }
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

    fn learn(&self, history: &mut History, today: Date) {
        for clause in &self.clauses {
            let Clause::Convertible(clause) = clause else { continue };
            if clause.picked && is_kana_reading(&clause.reading)
                // Generated dates are not stable preferences.
                && !(clause.text().starts_with(|c: char| c.is_ascii_digit())
                    && date_reading(&clause.reading, today).is_some())
            {
                history.remember_candidate(&clause.reading, clause.text());
            }
        }
        if !self.clauses.iter().all(Clause::is_convertible) {
            return;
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
            }
        }
    }

    fn resize(&mut self, grow: bool, engine: &mut Engine) {
        let i = self.active;
        let boundary = if grow {
            let Some(Clause::Convertible(c)) = self.clauses.get(i + 1) else {
                return;
            };
            let Some(first) = c.reading.graphemes(true).next() else {
                return;
            };
            first.len()
        } else {
            let Some((at, _)) = self
                .active()
                .reading
                .grapheme_indices(true)
                .next_back()
                .filter(|(at, _)| *at > 0)
            else {
                return;
            };
            at
        };
        let mut left = take(&mut self.active_mut().reading);
        let (has_next, mut right) = match self.clauses.get_mut(i + 1) {
            Some(Clause::Convertible(c)) => (true, take(&mut c.reading)),
            _ => (false, String::new()),
        };
        if grow {
            left.push_str(&right[..boundary]);
            right.drain(..boundary);
        } else {
            right.insert_str(0, &left[boundary..]);
            left.truncate(boundary);
        }
        self.clauses[i] = Clause::new(left, None, engine);
        if right.is_empty() {
            self.clauses.remove(i + 1);
        } else if has_next {
            self.clauses[i + 1] = Clause::new(right, None, engine);
        } else {
            self.clauses.insert(i + 1, Clause::new(right, None, engine));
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

fn kana(raw: &str, core: &mut KkcCore) -> String {
    let (reading, boundaries) = roman_to_kana(raw, false);
    if !boundaries.is_empty() {
        let (shared, shared_boundaries) = roman_to_kana(raw, true);
        let pending = |c: char| c.is_ascii_alphabetic() || is_symbol(c);
        let stem = reading.trim_end_matches(pending);
        let shared_stem = shared.trim_end_matches(pending);
        // Compare the completed kana, even while the user is typing the next syllable.
        if is_kana_reading(stem)
            && is_kana_reading(shared_stem)
            && core.reading_score(shared_stem, &shared_boundaries)
                > core.reading_score(stem, &boundaries)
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
    use jiff::civil;

    use super::*;

    const TODAY: Date = civil::date(2025, 12, 31);

    fn press(input: &mut JapaneseInput, engine: &mut Engine, key: K) -> KeyOutcome {
        input.key(key, Modifiers::None, 12, engine, TODAY)
    }

    #[test]
    fn double_n_and_reading_edits_keep_the_same_live_candidate() {
        let mut engine = Engine::default();
        let mut input = JapaneseInput::default();
        // Select a dictionary candidate with the unambiguous spelling first.
        for c in "joutaisen'i ".chars() {
            press(&mut input, &mut engine, K::Char(c));
        }
        press(&mut input, &mut engine, K::Down);
        let row = input
            .menu_rows(12)
            .into_iter()
            .find(|row| row.text == "遷移")
            .map(|row| row.digit)
            .expect("遷移 is a candidate for せんい");
        let KeyOutcome::Handled(Some(selected)) = press(&mut input, &mut engine, K::Char(row))
        else {
            panic!()
        };
        assert_eq!(selected.text, "状態遷移");
        assert_eq!(selected.clauses[1], ("せんい".into(), "遷移".into()));

        for c in "joutaisenn".chars() {
            press(&mut input, &mut engine, K::Char(c));
        }
        let before_vowel = input.preedit().unwrap().into_owned();
        press(&mut input, &mut engine, K::Char('i'));
        assert_eq!(input.preedit().as_deref(), Some("状態遷移"));
        press(&mut input, &mut engine, K::Backspace);
        assert_eq!(input.preedit().unwrap(), before_vowel);
        press(&mut input, &mut engine, K::Char('i'));
        assert_eq!(input.preedit().as_deref(), Some("状態遷移"));
        let KeyOutcome::Handled(Some(committed)) = press(&mut input, &mut engine, K::Enter) else {
            panic!()
        };
        assert_eq!(committed.text, "状態遷移");
        assert_eq!(committed.clauses, selected.clauses);
    }

    #[test]
    fn specified_symbols_and_digits_stay_halfwidth() {
        let mut engine = Engine::default();
        let ascii = "0123456789()'\":;#$%&@\\^_`|*+/<=>";
        let wide = "０１２３４５６７８９（）＇＂：；＃＄％＆＠＼＾＿｀｜＊＋／＜＝＞";
        for (narrow, wide) in ascii.chars().zip(wide.chars()) {
            for symbol in [narrow, wide] {
                let mut input = JapaneseInput::default();
                for c in "henkan".chars() {
                    press(&mut input, &mut engine, K::Char(c));
                }
                // The extra kana avoids interpreting the apostrophe as part of n'.
                press(&mut input, &mut engine, K::Char('a'));
                press(&mut input, &mut engine, K::Char(symbol));
                assert!(input.preedit().unwrap().ends_with(narrow), "{symbol}");
                assert!(
                    matches!(press(&mut input, &mut engine, K::Enter), KeyOutcome::Handled(Some(s)) if s.text.ends_with(narrow)),
                    "{symbol}"
                );
            }
        }
        let mut input = JapaneseInput::default();
        assert!(
            matches!(press(&mut input, &mut engine, K::Char('　')), KeyOutcome::Handled(Some(s)) if s.text == " ")
        );
        assert_eq!(engine.core.convert(&format!("{wide}　")).last().unwrap(), &format!("{ascii} "));
        for c in "henkan(+1/)".chars().chain([' ']) {
            press(&mut input, &mut engine, K::Char(c));
        }
        let rows = input.menu_rows(12);
        assert!(!rows.is_empty());
        assert!(
            rows.iter()
                .all(|row| !row.text.contains(|c| c == '　' || wide.contains(c)))
        );
        assert!(
            matches!(press(&mut input, &mut engine, K::Enter), KeyOutcome::Handled(Some(s)) if s.text.ends_with("(+1/)"))
        );
    }

    #[test]
    fn hyphen_types_a_long_vowel_in_japanese_but_stays_ascii_in_english() {
        let mut engine = Engine::default();
        for (raw, expected) in [("ra-men", "ラーメン"), ("Git-Hub", "Git-Hub")] {
            let mut input = JapaneseInput::default();
            for c in raw.chars() {
                press(&mut input, &mut engine, K::Char(c));
            }
            assert_eq!(input.preedit().as_deref(), Some(expected), "{raw}");
            assert!(
                matches!(press(&mut input, &mut engine, K::Enter), KeyOutcome::Handled(Some(s)) if s.text == expected),
                "{raw}"
            );
        }
    }

    #[test]
    fn dictionary_identity_uses_normalized_reading_and_part_of_speech() -> Result<(), DictionaryError> {
        assert_eq!(dictionary_entry("# comment")?, None);
        let noun = dictionary_entry("か\u{3099}く\t学")?;
        assert_eq!(noun, dictionary_entry("ガク\t学\tnoun")?);
        assert_ne!(noun, dictionary_entry("がく\t学\tgiven-name")?);
        assert!(dictionary_entry("invalid").is_err());
        let text = "\u{feff}# words\r\nか\u{3099}く\t学\tgiven-name\r\n";
        assert_eq!(with_registered_word(text, "がく", "学")?, None);
        let invalid = format!("{text}\ninvalid");
        let error = with_registered_word(&invalid, "がく", "学").unwrap_err();
        assert!(matches!(error, DictionaryError::InvalidLine { line: 4, .. }));
        Ok(())
    }

    #[test]
    fn user_dictionary_reloads_words_used_inside_sentences() -> Result<(), DictionaryError> {
        let mut engine = Engine::default();
        let sentence = "このふぉーくをつかう";
        let live = |engine: &mut Engine, reading: &str| {
            let mut input = JapaneseInput::default();
            for c in reading.chars() {
                press(&mut input, engine, K::Char(c));
            }
            input.preedit().unwrap().into_owned()
        };
        let original = engine.core.convert(sentence);
        assert!(!original.iter().any(|text| text.contains("ForkKit")));

        engine.replace_dictionary(
            "# Example\nふぉーく\tForkKit\nフォーク\tFork Pro\tproper-noun\nへんかん\t偏換\n",
        )?;
        assert_eq!(live(&mut engine, "henkan"), "偏換");
        assert_eq!(live(&mut engine, sentence), "このForkKitを使う");
        assert_eq!(Engine::default().core.convert(sentence), original);
        let isolated = engine.core.convert("ふぉーく");
        assert!(isolated.contains(&"ForkKit".to_owned()), "{isolated:?}");
        assert!(isolated.contains(&"Fork Pro".to_owned()), "{isolated:?}");
        let in_sentence = engine.core.convert(sentence);
        assert!(in_sentence.contains(&"このForkKitを使う".to_owned()), "{in_sentence:?}");

        let invalid = "# Example\nふぉーく\tWrong\tverb\n";
        assert!(
            validate_user_dictionary(invalid)
                .unwrap_err()
                .to_string()
                .contains("line 2")
        );
        assert!(engine.replace_dictionary(invalid).is_err());
        assert_eq!(engine.core.convert(sentence), in_sentence);

        engine.replace_dictionary("ふぉーく\tNewFork\n")?;
        let updated = engine.core.convert(sentence);
        assert!(updated.contains(&"このNewForkを使う".to_owned()), "{updated:?}");
        assert!(!updated.iter().any(|text| text.contains("ForkKit")));
        assert_eq!(live(&mut engine, sentence), "このNewForkを使う");

        engine.replace_dictionary("")?;
        assert_eq!(engine.core.convert(sentence), original);
        Ok(())
    }

    #[test]
    fn registering_targets_only_the_focused_clause_without_its_punctuation() {
        let mut engine = Engine::default();
        let mut input = JapaneseInput::default();
        for c in "henkan.".chars() {
            press(&mut input, &mut engine, K::Char(c));
        }
        press(&mut input, &mut engine, K::Left);
        press(&mut input, &mut engine, K::Down);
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
            matches!(press(&mut input, &mut engine, K::Enter), KeyOutcome::Handled(Some(s)) if s.text == expected)
        );
    }

    #[test]
    fn pasting_registration_keeps_the_preview_without_learning_it() {
        let mut engine = Engine::default();
        let mut input = JapaneseInput::default();
        for c in "henkan ".chars() {
            press(&mut input, &mut engine, K::Char(c));
        }
        assert!(input.start_registration());
        for c in "henkan  ".chars() {
            press(&mut input, &mut engine, K::Char(c));
        }
        assert_eq!(input.paste_registration("先"), Some(true));
        assert_eq!(input.registration_entry(), Some(("へんかん", "返還先")));
        assert_eq!(engine.history.candidate("へんかん"), None);
    }

    #[test]
    fn user_dictionary_connects_prefixes_and_suffixes_to_words() -> Result<(), DictionaryError> {
        let mut engine = Engine::default();
        engine.replace_dictionary("み\t未了-\tprefix\nたち\t組々\tsuffix\n")?;
        for (reading, expected) in [("みしょり", "未了-処理"), ("かいしゃたち", "会社組々")]
        {
            let candidates = engine.core.convert(reading);
            assert!(candidates.iter().any(|text| text == expected), "{candidates:?}");
        }
        Ok(())
    }

    #[test]
    fn double_n_can_end_before_a_vowel_or_y() {
        let mut engine = Engine::default();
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
                press(&mut input, &mut engine, K::Char(c));
            }
            assert_eq!(input.preedit().as_deref(), Some(text), "{raw}");
            if !raw.ends_with('.') {
                press(&mut input, &mut engine, K::Char(' '));
            }
            assert!(
                matches!(press(&mut input, &mut engine, K::Enter), KeyOutcome::Handled(Some(s)) if s.text == text),
                "{raw}"
            );
        }
    }

    #[test]
    fn unfinished_y_after_double_n_does_not_add_another_mora() {
        let mut engine = Engine::default();
        let mut input = JapaneseInput::default();
        for c in "inny".chars() {
            press(&mut input, &mut engine, K::Char(c));
        }
        input.key(K::Char('j'), Modifiers::Control, 12, &mut engine, TODAY);
        assert_eq!(input.preedit().as_deref(), Some("いんy"));
    }

    #[test]
    fn trailing_symbols_do_not_change_the_japanese_conversion() {
        let mut engine = Engine::default();
        for raw in ["syokiunnyou", "shokiunnyou"] {
            let mut input = JapaneseInput::default();
            for c in raw.chars() {
                press(&mut input, &mut engine, K::Char(c));
            }
            assert_eq!(input.preedit().as_deref(), Some("初期運用"), "{raw}");
            press(&mut input, &mut engine, K::Char(']'));
            assert_eq!(input.preedit().as_deref(), Some("初期運用」"), "{raw}]");
            assert!(input.menu_rows(12).is_empty());
            press(&mut input, &mut engine, K::Backspace);
            assert_eq!(input.preedit().as_deref(), Some("初期運用"));
            for c in [']', '+', ' '] {
                press(&mut input, &mut engine, K::Char(c));
            }
            assert_eq!(input.preedit().as_deref(), Some("初期運用」+"));
            press(&mut input, &mut engine, K::Down); // The suffix belongs to the last clause.
            let rows = input.menu_rows(12);
            assert!(!rows.is_empty() && rows.iter().all(|row| row.text.ends_with("」+")));
            assert!(
                matches!(press(&mut input, &mut engine, K::Enter), KeyOutcome::Handled(Some(s)) if s.text == "初期運用」+")
            );
        }
        for (raw, expected) in [("kyou]", "今日」"), ("nihongok]", "日本語k」"), ("test]", "test]")]
        {
            let mut input = JapaneseInput::default();
            for c in raw.chars() {
                press(&mut input, &mut engine, K::Char(c));
            }
            assert_eq!(input.preedit().as_deref(), Some(expected), "{raw}");
            assert!(
                matches!(press(&mut input, &mut engine, K::Enter), KeyOutcome::Handled(Some(s)) if s.text == expected),
                "{raw}"
            );
        }
    }

    #[test]
    fn backspace_reconverts_after_deleting_one_reading_character() {
        let mut engine = Engine::default();
        let mut input = JapaneseInput::default();
        for c in "shizennnikanji".chars() {
            press(&mut input, &mut engine, K::Char(c));
        }
        assert_eq!(input.preedit().as_deref(), Some("自然に感じ"));
        assert!(matches!(press(&mut input, &mut engine, K::Backspace), KeyOutcome::Handled(None)));
        let mut shortened = JapaneseInput::default();
        for c in "しぜんにかん".chars() {
            press(&mut shortened, &mut engine, K::Char(c));
        }
        assert_eq!(input.preedit(), shortened.preedit());
        for c in "ji ".chars() {
            press(&mut input, &mut engine, K::Char(c));
        }
        assert_eq!(input.preedit().as_deref(), Some("自然に感じ"));
        assert!(!input.menu_rows(12).is_empty());
        press(&mut input, &mut engine, K::Backspace);
        assert_eq!(input.preedit().as_deref(), Some("しぜんにかんじ"));
        input.key(K::Char('h'), Modifiers::Control, 12, &mut engine, TODAY);
        assert_eq!(input.preedit().as_deref(), Some("しぜんにかん"));
    }

    #[test]
    fn backspace_keeps_the_first_kana_of_a_two_kana_romaji_token() {
        let mut engine = Engine::default();
        let mut input = JapaneseInput::default();
        for c in "kya".chars() {
            press(&mut input, &mut engine, K::Char(c));
        }
        press(&mut input, &mut engine, K::Backspace);
        input.key(K::Char('j'), Modifiers::Control, 12, &mut engine, TODAY);
        assert_eq!(input.preedit().as_deref(), Some("き"));
    }

    #[test]
    fn committing_a_kana_shortcut_does_not_learn_the_live_conversion() {
        let mut engine = Engine::default();
        let mut input = JapaneseInput::default();
        for c in "syokiunnyou".chars() {
            press(&mut input, &mut engine, K::Char(c));
        }
        input.key(K::Char('k'), Modifiers::Control, 12, &mut engine, TODAY);
        let commit = input.commit(&mut engine, TODAY);
        assert_eq!(commit.text, "ショキウンヨウ");
        assert_eq!(commit.reading.as_deref(), Some("しょきうんよう"));
        assert!(commit.clauses.is_empty());
        assert!(!input.has_preedit());
    }

    #[test]
    fn kana_shortcuts_keep_other_clauses_after_resizing_and_moving_focus() {
        let mut engine = Engine::default();
        for (shortcut, first, last) in
            [('j', "しょ", "きうんよう"), ('i', "ショ", "キウンヨウ"), ('k', "ショ", "キウンヨウ")]
        {
            let mut input = JapaneseInput::default();
            for c in "syokiunnyou.".chars() {
                press(&mut input, &mut engine, K::Char(c));
            }
            let initial = input.preedit().unwrap();
            assert_eq!(&initial[input.active_clause().unwrap()], "初期");
            press(&mut input, &mut engine, K::Left);
            let resized = input.preedit().unwrap().into_owned();
            let tail = &resized[input.active_clause().unwrap().end..];
            assert_eq!(input.focused_reading(), Some("しょ"));

            assert!(matches!(
                input.key(K::Char(shortcut), Modifiers::Control, 12, &mut engine, TODAY),
                KeyOutcome::Handled(None)
            ));
            assert_eq!(input.preedit().unwrap(), format!("{first}{tail}"));
            assert_eq!(input.focused_reading(), Some("しょ"));
            assert_eq!(input.active_clause(), Some(0..first.len()));

            press(&mut input, &mut engine, K::Down);
            assert_eq!(input.focused_reading(), Some("きうんよう"));
            input.key(K::Char(shortcut), Modifiers::Control, 12, &mut engine, TODAY);
            let expected = format!("{first}{last}。");
            let actual = input.preedit().unwrap();
            assert_eq!(actual, expected);
            assert_eq!(input.focused_reading(), Some("きうんよう"));
            assert_eq!(&actual[input.active_clause().unwrap()], format!("{last}。"));
            assert!(
                matches!(press(&mut input, &mut engine, K::Enter), KeyOutcome::Handled(Some(s)) if s.text == expected)
            );
        }
    }

    #[test]
    fn confirmed_candidate_is_shared_after_reload_and_used_for_live_preedit() {
        let mut engine = Engine::default();
        let mut input = JapaneseInput::default();
        let start = |input: &mut JapaneseInput, engine: &mut Engine, expected| {
            for c in "henkan".chars() {
                press(input, engine, K::Char(c));
            }
            assert_eq!(input.preedit().as_deref(), Some(expected));
            press(input, engine, K::Char(' '));
        };
        start(&mut input, &mut engine, "変換");
        press(&mut input, &mut engine, K::Char(' '));
        press(&mut input, &mut engine, K::Esc);
        press(&mut input, &mut engine, K::Esc);
        assert!(engine.history.candidate("へんかん").is_none());
        start(&mut input, &mut engine, "変換");
        assert!(
            matches!(press(&mut input, &mut engine, K::Enter), KeyOutcome::Handled(Some(s)) if s.text == "変換")
        );
        assert!(engine.history.candidate("へんかん").is_none());
        start(&mut input, &mut engine, "変換");
        assert!(
            matches!(press(&mut input, &mut engine, K::Char('2')), KeyOutcome::Handled(Some(s)) if s.text == "返還")
        );
        engine.history = History::new(engine.history.take_changes());
        start(&mut input, &mut engine, "返還");
        assert_eq!(
            input.menu_rows(12)[0],
            CandidateRow { digit: '1', text: "返還".into(), selected: true }
        );
        press(&mut input, &mut engine, K::Esc);
        press(&mut input, &mut engine, K::Esc);
        for c in "henkanm".chars() {
            press(&mut input, &mut engine, K::Char(c));
        }
        assert_eq!(input.preedit().as_deref(), Some("返還m"));
        press(&mut input, &mut engine, K::Backspace);
        assert!(
            matches!(press(&mut input, &mut engine, K::Enter), KeyOutcome::Handled(Some(s)) if s.text == "返還")
        );
    }

    #[test]
    fn confirmed_boundary_edits_record_local_context_only() {
        let mut engine = Engine::default();
        let mut input = JapaneseInput::default();
        let start = |input: &mut JapaneseInput, engine: &mut Engine, reading: &str| {
            for c in reading.chars().chain([' ']) {
                press(input, engine, K::Char(c));
            }
        };
        let full = "きょうはいしゃにいく";
        start(&mut input, &mut engine, full);
        assert_eq!(input.preedit().as_deref(), Some("強廃車に行く"));
        press(&mut input, &mut engine, K::Esc);
        press(&mut input, &mut engine, K::Esc);
        start(&mut input, &mut engine, "きょうはいしゃにい");
        press(&mut input, &mut engine, K::Right);
        press(&mut input, &mut engine, K::Left);
        press(&mut input, &mut engine, K::Enter);
        assert!(engine.history.boundaries(full).is_empty());
        start(&mut input, &mut engine, "きょうはいしゃにい");
        press(&mut input, &mut engine, K::Right);
        press(&mut input, &mut engine, K::Enter);
        engine.history = History::new(engine.history.take_changes());
        for c in full.chars() {
            press(&mut input, &mut engine, K::Char(c));
        }
        assert_eq!(input.preedit().as_deref(), Some("今日は医者に行く"));
        press(&mut input, &mut engine, K::Char(' '));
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
        let mut engine = Engine::default();
        for raw in ["1.2.3", "1,000"] {
            let mut input = JapaneseInput::default();
            for c in raw.chars() {
                assert!(matches!(
                    press(&mut input, &mut engine, K::Char(c)),
                    KeyOutcome::Handled(None)
                ));
                assert!(input.menu_rows(12).is_empty());
            }
            assert_eq!(input.preedit().as_deref(), Some(raw));
            assert!(
                matches!(press(&mut input, &mut engine, K::Enter), KeyOutcome::Handled(Some(s)) if s.text == raw)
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
        let mut engine = Engine::default();
        let today = TODAY;
        for (raw, label, date) in [
            ("ashita", "明日", today.tomorrow().unwrap()),
            ("12/7", "12/7", Date::new(today.year(), 12, 7).unwrap()),
        ] {
            let mut input = JapaneseInput::default();
            for c in raw.chars().chain([' ']) {
                press(&mut input, &mut engine, K::Char(c));
            }
            assert_eq!(input.preedit().as_deref(), Some(label));
            let candidates = &input.conversion.as_ref().unwrap().active().candidates;
            assert_eq!(candidates[1..3], date_candidates(date));
            assert!(
                matches!(press(&mut input, &mut engine, K::Char('3')), KeyOutcome::Handled(Some(s)) if s.text == date.to_string())
            );
        }
        let mut input = JapaneseInput::default();
        for c in "getsuyou ".chars() {
            press(&mut input, &mut engine, K::Char(c));
        }
        let this_week_offset = -i64::from(today.weekday().to_monday_zero_offset());
        let last_monday = today.checked_add((this_week_offset - 7).days()).unwrap();
        let candidates = &input.conversion.as_ref().unwrap().active().candidates;
        assert_eq!(candidates[0], "月曜");
        assert_eq!(candidates[3..5], date_candidates(last_monday));
        assert!(
            matches!(press(&mut input, &mut engine, K::Char('5')), KeyOutcome::Handled(Some(s)) if s.text == last_monday.to_string())
        );
    }
}
