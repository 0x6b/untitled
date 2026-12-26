use crate::{
    DictionaryError,
    history::History,
    shizuku::{
        KkcCore,
        user_dictionary::{Entries, parse},
    },
};

/// Parsed off the input thread, then installed between key events.
pub struct UserDictionary(Entries);

impl UserDictionary {
    pub fn parse(text: &str) -> Result<Self, DictionaryError> {
        parse(text).map(Self)
    }
}

/// Conversion state shared by the composition fields of one editor.
#[derive(Default)]
pub struct Engine {
    pub history: History,
    pub(crate) core: KkcCore,
}

impl Engine {
    /// Replace all user entries, keeping the current dictionary if parsing fails.
    pub fn replace_dictionary(&mut self, text: &str) -> Result<(), DictionaryError> {
        self.install_dictionary(UserDictionary::parse(text)?);
        Ok(())
    }

    pub fn install_dictionary(&mut self, dictionary: UserDictionary) {
        self.core.entries = dictionary.0;
    }
}

#[test]
fn engine_can_move_between_threads() {
    fn assert_send<T: Send>() {}
    assert_send::<Engine>();
}
