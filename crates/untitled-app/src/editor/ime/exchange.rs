//! Keep local cursors and the replica checkpoint in the same transaction.
use std::{
    fs::{create_dir_all, read_to_string},
    io::{Error, ErrorKind, Result, Write},
    path::Path,
};

use jiff::Timestamp;
use serde_json::{from_str, to_string};
use tempfile::NamedTempFile;
use untitled_ime::{dictionary_entry, validate_user_dictionary};
use untitled_store::ime::{LIMIT, PHRASE_LIMIT, Store};
use untitled_sync::ime::{self, Limits, Replica, Snapshot, validate};
use uuid::Uuid;

const LIMITS: Limits = Limits { preferences: LIMIT, phrases: PHRASE_LIMIT };

pub(super) fn exchange(
    session: &Path,
    path: &Path,
    remote: Option<Snapshot>,
) -> Result<(Snapshot, bool)> {
    if let Some(incoming) = &remote {
        validate(incoming, LIMITS, word_key)?;
    }
    Store::replicate(session, |previous, pending| {
        let mut replica: Replica = match previous {
            Some(json) => from_str(json)?,
            None => Replica::new(Uuid::new_v4().to_string()),
        };
        let original = read_dictionary(path)?;
        let changes = replica.exchange(
            Timestamp::now().as_microsecond(),
            LIMITS,
            pending,
            original.as_deref().unwrap_or_default(),
            word_key,
            remote,
        )?;
        if let Some(output) = changes.as_ref().and_then(|c| c.dictionary.as_deref()) {
            validate_user_dictionary(output).map_err(super::dictionary_error)?;
            create_dir_all(path.parent().unwrap())?;
            let mut temp = NamedTempFile::new_in(path.parent().unwrap())?;
            temp.write_all(output.as_bytes())?;
            temp.as_file().sync_all()?;
            if read_dictionary(path)? != original {
                return Err(Error::other("IME dictionary changed during merge"));
            }
            temp.persist(path)?;
        }
        let changed = changes.is_some();
        Ok((to_string(&replica)?, changes.map(|c| c.rows), (replica.state, changed)))
    })
}

fn word_key(line: &str) -> Result<Option<String>> {
    let Some((ruby, word, cid)) = dictionary_entry(line).map_err(super::dictionary_error)? else {
        return Ok(None);
    };
    ime::word_key(&ruby, &word, cid).map(Some)
}

pub(super) fn read_dictionary(path: &Path) -> Result<Option<String>> {
    match read_to_string(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        result => result.map(Some),
    }
}
