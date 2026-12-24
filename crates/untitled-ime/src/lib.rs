//! Built-in Japanese composition and kana-kanji conversion.
#![forbid(unsafe_code)]

mod composition;
mod history;
mod shizuku;
pub mod sync;

pub use composition::{
    CandidateRow, Commit, JapaneseInput, KeyOutcome, RegistrationDraft, USER_DICTIONARY_TEMPLATE,
    set_user_dictionary, validate_user_dictionary, with_registered_word,
};
pub use history::{load_history, predictions, remember_phrases};
