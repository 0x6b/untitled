use std::{fs, io::Result, path::PathBuf};

use serde_json::{from_value, to_string, to_value};
use tempfile::{TempDir, tempdir};
use untitled_store::ime::{PHRASE_LIMIT, Store};

use super::{Snapshot, prepare_merge, prepare_snapshot, refresh};
#[cfg(test)]
use crate::history::read;
use crate::{history, load_history, predictions, remember_phrases, set_user_dictionary};

fn snapshot() -> Result<Snapshot> {
    prepare_snapshot()?()
}

fn merge(snapshot: Snapshot) -> Result<bool> {
    let changed = prepare_merge(snapshot)?()?;
    if changed {
        refresh()?;
    }
    Ok(changed)
}

fn select(device: &TempDir) -> PathBuf {
    let dictionary = device.path().join("ime-dictionary.tsv");
    load_history(&device.path().join("session.sqlite"));
    set_user_dictionary(dictionary.clone());
    dictionary
}

fn learn(text: &str, split: bool) {
    history::learn(|h| {
        h.remember_candidate("へんかん", text);
        h.remember_boundary("きょうは", "きょう".len(), split);
        true
    });
}

#[test]
fn interrupted_merge_retries_after_restart_without_recounting_learning() -> Result<()> {
    let (a, b) = (tempdir()?, tempdir()?);
    let confirm = || remember_phrases([("にほん".into(), "日本".into())]);
    fs::write(select(&a), "にほん\t日本\n")?;
    confirm();
    learn("変換", true);
    let incoming = snapshot()?;

    let dictionary = select(&b);
    confirm();
    let job = prepare_merge(incoming.clone())?;
    // The dictionary becomes unreadable after scheduling, before the transaction commits.
    fs::create_dir(&dictionary)?;
    assert!(job().is_err());
    fs::remove_dir(&dictionary)?;
    select(&b);
    read(|h| assert_eq!(h.candidate("へんかん"), None));
    assert_eq!(Store::open(&b.path().join("session.sqlite"))?.1.phrases[0].confirmations, 1);

    // Lose the completion notification after commit, before refreshing composition state.
    assert!(prepare_merge(incoming.clone())?()?);
    select(&b);
    read(|h| assert_eq!(h.candidate("へんかん"), Some("変換")));
    assert!(!merge(incoming)?);
    assert_eq!(fs::read_to_string(dictionary)?, "にほん\t日本\n");
    assert_eq!(Store::open(&b.path().join("session.sqlite"))?.1.phrases[0].confirmations, 2);
    Ok(())
}

#[test]
fn learning_and_deletions_cross_a_restarted_relay_without_replaying_stale_entries() -> Result<()> {
    let (a, b, c) = (tempdir()?, tempdir()?, tempdir()?);
    let word = "はるのうみ\t春の海\n";
    fs::write(select(&a), word)?;
    let confirm = || remember_phrases([("はるのうみ".into(), "春の海".into())]);
    confirm();
    let stale = snapshot()?;
    select(&b);
    assert!(merge(stale.clone())?);
    select(&b);
    let relayed = snapshot()?;
    let dictionary = select(&c);
    assert!(merge(relayed)?);
    assert_eq!(fs::read_to_string(&dictionary)?, word);
    confirm();
    fs::write(&dictionary, "")?;
    let correction = snapshot()?;
    select(&b);
    assert!(merge(correction.clone())?);
    let latest = snapshot()?;
    for device in [&a, &b, &c] {
        let path = select(device);
        merge(latest.clone())?;
        assert!(!merge(stale.clone())?);
        assert!(!merge(correction.clone())?);
        assert_eq!(fs::read_to_string(path)?, "");
        let (_, rows) = Store::open(&device.path().join("session.sqlite"))?;
        assert_eq!(rows.phrases.len(), 1);
        assert_eq!(rows.phrases[0].confirmations, 2);
    }
    Ok(())
}

#[test]
fn concurrent_confirmations_count_once_and_corrections_survive_replay() -> Result<()> {
    let (a, b) = (tempdir()?, tempdir()?);
    select(&a);
    learn("返還", false);
    let confirm = || remember_phrases([("にほん".into(), "日本".into())]);
    confirm();
    let first = snapshot()?;
    assert_eq!(snapshot()?, first);
    select(&b);
    assert!(merge(first.clone())?);
    assert!(!merge(first.clone())?);
    assert_eq!(predictions("に"), [("にほん".into(), "日本".into())]);
    confirm();
    learn("変換", true);
    let b_edits = snapshot()?;
    select(&a);
    confirm();
    confirm();
    assert!(merge(b_edits.clone())?);
    assert!(!merge(first)?);
    read(|h| {
        assert_eq!(h.candidate("へんかん"), Some("変換"));
        assert_eq!(h.boundaries("きょうは").get(&"きょう".len()), Some(&true));
    });
    let combined = snapshot()?;
    select(&b);
    assert!(merge(combined.clone())?);
    assert_eq!(snapshot()?, combined);
    let (_, rows) = Store::open(&b.path().join("session.sqlite"))?;
    assert_eq!(rows.phrases[0].confirmations, 4);
    remember_phrases([("にっぽん".into(), "日本".into())]);
    let corrected = snapshot()?;
    select(&a);
    assert!(merge(corrected.clone())?);
    assert!(!merge(b_edits)?);
    assert!(!merge(combined)?);
    assert_eq!(snapshot()?, corrected);
    let (_, rows) = Store::open(&a.path().join("session.sqlite"))?;
    assert_eq!(rows.phrases[0].reading, "にっぽん");
    assert_eq!(rows.phrases[0].confirmations, 1);
    assert!(!a.path().join("session.sqlite").exists());
    Ok(())
}

#[test]
fn dictionary_merges_by_normalized_entry_preserving_comments_and_deletions() -> Result<()> {
    let (a, b) = (tempdir()?, tempdir()?);
    let left = select(&a);
    fs::write(&left, "# private note\nさいとう\t齋藤\tsurname\nふぉーく\tfork\n")?;
    let first = snapshot()?;
    assert!(!to_string(&first)?.contains("private note"));
    let right = select(&b);
    let local = "\u{feff}# keep\r\nフォーク\tfork\tnoun\r\nさいとう\t斎藤\tsurname\r\n";
    fs::write(&right, local)?;
    assert!(merge(first.clone())?);
    assert_eq!(fs::read_to_string(&right)?, format!("{local}さいとう\t齋藤\tsurname\r\n"));
    let both = snapshot()?;
    select(&a);
    assert!(merge(both.clone())?);
    fs::write(&left, "さいとう\t齋藤\tproper-noun\nさいとう\t斎藤\tsurname\n")?;
    let changed = snapshot()?;
    assert!(!to_string(&changed)?.contains("fork"));
    select(&b);
    assert!(merge(changed)?);
    assert!(!merge(both)?);
    assert!(!merge(first)?);
    assert_eq!(
        fs::read_to_string(&right)?,
        "\u{feff}# keep\r\nさいとう\t斎藤\tsurname\r\nさいとう\t齋藤\tproper-noun\r\n"
    );
    fs::remove_file(&right)?;
    let removed = snapshot()?;
    select(&a);
    assert!(merge(removed.clone())?);
    assert_eq!(fs::read_to_string(&left)?, "");
    fs::write(&left, "ふぉーく\tfork\n")?;
    assert!(!merge(removed)?);
    let readded = snapshot()?;
    select(&b);
    assert!(merge(readded)?);
    assert_eq!(fs::read_to_string(right)?, "ふぉーく\tfork\n");
    Ok(())
}

#[test]
fn invalid_data_cannot_delete_local_words_or_partially_import_learning() -> Result<()> {
    let (a, b) = (tempdir()?, tempdir()?);
    fs::write(select(&a), "にほん\t日本\n")?;
    learn("変換", true);
    let mut invalid = to_value(snapshot()?)?;
    let right = select(&b);
    fs::write(&right, "とうきょう\t東京\n")?;
    let original = snapshot()?;
    invalid["words"].as_object_mut().unwrap().values_mut().next().unwrap()[1] =
        "にほん\t日本\n# injected".into();
    let job = prepare_merge(from_value(invalid)?)?;
    assert!(job().is_err());
    fs::write(&right, "broken")?;
    assert!(snapshot().is_err());
    fs::write(right, "とうきょう\t東京\n")?;
    assert_eq!(snapshot()?, original);
    Ok(())
}

#[test]
fn trimmed_learning_stays_bounded_after_stale_delivery() -> Result<()> {
    let (a, b) = (tempdir()?, tempdir()?);
    select(&a);
    remember_phrases((0..PHRASE_LIMIT).map(|i| (format!("よみかた{i}"), format!("表記{i}"))));
    let old = snapshot()?;
    select(&b);
    assert!(merge(old.clone())?);
    remember_phrases([("よみかた".into(), "新規".into())]);
    let current = snapshot()?;
    assert!(!merge(old)?);
    select(&a);
    assert!(merge(current.clone())?);
    assert_eq!(snapshot()?, current);
    let (_, rows) = Store::open(&a.path().join("session.sqlite"))?;
    assert_eq!(rows.phrases.len(), PHRASE_LIMIT);
    assert_eq!(rows.phrases[0].text, "表記1");
    assert_eq!(rows.phrases.back().unwrap().text, "新規");
    Ok(())
}
