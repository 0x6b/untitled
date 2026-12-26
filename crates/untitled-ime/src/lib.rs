//! Built-in Japanese composition and kana-kanji conversion.
#![forbid(unsafe_code)]

mod composition;
mod engine;
mod history;
mod key;
mod shizuku;

pub use composition::{
    CandidateRow, Commit, JapaneseInput, KeyOutcome, RegistrationDraft, USER_DICTIONARY_TEMPLATE,
    dictionary_entry, validate_user_dictionary, with_registered_word,
};
pub use engine::{Engine, UserDictionary};
pub use history::History;
pub use key::{Key, Modifiers};
pub use shizuku::user_dictionary::DictionaryError;
