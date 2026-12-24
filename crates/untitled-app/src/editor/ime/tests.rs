use std::{fs, io::Result, path::PathBuf};

use jiff::Timestamp;
use serde_json::{from_value, to_string, to_value};
use tempfile::{TempDir, tempdir};
use untitled_ime::History;
use untitled_store::ime::{PHRASE_LIMIT, Store};

use super::{Input, Session, Snapshot};

fn dictionary(device: &TempDir) -> PathBuf {
    device.path().join("ime-dictionary.tsv")
}

fn open(device: &TempDir) -> Session {
    let input = Input::open(&device.path().join("session.sqlite"), Some(dictionary(device)));
    Session { ime: Some(Box::new(input)), ..Session::default() }
}

fn snapshot(s: &Session) -> Result<Snapshot> {
    Ok(s.ime_exchange(None)?()?.0)
}

fn merge(s: &mut Session, incoming: Snapshot) -> Result<bool> {
    let (_, changed) = s.ime_exchange(Some(incoming))?()?;
    if changed {
        // The writer replies before queuing the reload. Wait for its next job.
        snapshot(s)?;
        s.ime.as_mut().unwrap().poll();
    }
    Ok(changed)
}

fn history(s: &Session) -> &History {
    &s.ime.as_ref().unwrap().engine.history
}

fn remember_phrases(s: &mut Session, phrases: impl IntoIterator<Item = (String, String)>) {
    let input = s.ime.as_mut().unwrap();
    input
        .engine
        .history
        .remember_phrases(phrases, Timestamp::now().as_second());
    input.persist();
}

fn learn(s: &mut Session, text: &str, split: bool) {
    let input = s.ime.as_mut().unwrap();
    input.engine.history.remember_candidate("へんかん", text);
    input
        .engine
        .history
        .remember_boundary("きょうは", "きょう".len(), split);
    input.persist();
}

#[test]
fn delayed_merge_cannot_replace_a_newer_confirmation() -> Result<()> {
    let (a, b) = (tempdir()?, tempdir()?);
    let mut source = open(&a);
    let mut target = open(&b);
    let confirm = |s: &mut Session| remember_phrases(s, [("にほん".into(), "日本".into())]);
    confirm(&mut source);
    learn(&mut source, "変換", false);
    assert!(target.ime_exchange(Some(snapshot(&source)?))?()?.1);
    // Local text was confirmed before the editor consumed the merge result.
    confirm(&mut target);
    learn(&mut target, "返還", true);
    assert_eq!(snapshot(&target)?.phrases["日本"].1.total(), 2);
    target.ime.as_mut().unwrap().poll();
    assert_eq!(history(&target).candidate("へんかん"), Some("返還"));
    snapshot(&target)?;
    target.ime.as_mut().unwrap().poll();
    assert_eq!(history(&target).candidate("へんかん"), Some("返還"));
    assert_eq!(history(&source).candidate("へんかん"), Some("変換"));
    Ok(())
}

#[test]
fn learning_survives_a_failed_open_and_flushes_on_close() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("ime.sqlite");
    fs::create_dir(&db)?;
    let mut s = open(&dir);
    learn(&mut s, "返還", true);
    assert!(snapshot(&s).is_err());
    assert_eq!(history(&s).candidate("へんかん"), Some("返還"));
    s.ime.as_mut().unwrap().poll();
    assert_eq!(s.ime.as_ref().unwrap().generation, 0);
    fs::remove_dir(&db)?;
    remember_phrases(&mut s, [("にほん".into(), "日本".into())]);
    drop(s);
    let restored = open(&dir);
    assert_eq!(history(&restored).candidate("へんかん"), Some("返還"));
    assert_eq!(restored.japanese_predictions("に"), [("にほん".into(), "日本".into())]);
    Ok(())
}

#[test]
fn interrupted_merge_retries_after_restart_without_recounting_learning() -> Result<()> {
    let (a, b) = (tempdir()?, tempdir()?);
    let confirm = |s: &mut Session| remember_phrases(s, [("にほん".into(), "日本".into())]);
    let mut source = open(&a);
    fs::write(dictionary(&a), "にほん\t日本\n")?;
    confirm(&mut source);
    learn(&mut source, "変換", true);
    let incoming = snapshot(&source)?;

    let dictionary = dictionary(&b);
    let mut target = open(&b);
    confirm(&mut target);
    let job = target.ime_exchange(Some(incoming.clone()))?;
    // The dictionary becomes unreadable after scheduling, before the transaction commits.
    fs::create_dir(&dictionary)?;
    assert!(job().is_err());
    fs::remove_dir(&dictionary)?;
    drop(target);
    let target = open(&b);
    assert_eq!(history(&target).candidate("へんかん"), None);
    assert_eq!(Store::open(&b.path().join("session.sqlite"))?.1.phrases[0].confirmations, 1);

    // Lose the completion notification after commit, before refreshing composition state.
    assert!(target.ime_exchange(Some(incoming.clone()))?()?.1);
    drop(target);
    let mut target = open(&b);
    assert_eq!(history(&target).candidate("へんかん"), Some("変換"));
    assert!(!merge(&mut target, incoming)?);
    assert_eq!(fs::read_to_string(dictionary)?, "にほん\t日本\n");
    assert_eq!(Store::open(&b.path().join("session.sqlite"))?.1.phrases[0].confirmations, 2);
    Ok(())
}

#[test]
fn learning_and_deletions_cross_a_restarted_relay_without_replaying_stale_entries() -> Result<()> {
    let (a, b, c) = (tempdir()?, tempdir()?, tempdir()?);
    let word = "はるのうみ\t春の海\n";
    let mut source = open(&a);
    fs::write(dictionary(&a), word)?;
    let confirm = |s: &mut Session| remember_phrases(s, [("はるのうみ".into(), "春の海".into())]);
    confirm(&mut source);
    let stale = snapshot(&source)?;
    drop(source);
    let mut relay = open(&b);
    assert!(merge(&mut relay, stale.clone())?);
    drop(relay);
    let mut relay = open(&b);
    let relayed = snapshot(&relay)?;
    let mut target = open(&c);
    assert!(merge(&mut target, relayed)?);
    assert_eq!(fs::read_to_string(dictionary(&c))?, word);
    confirm(&mut target);
    fs::write(dictionary(&c), "")?;
    let correction = snapshot(&target)?;
    drop(target);
    assert!(merge(&mut relay, correction.clone())?);
    let latest = snapshot(&relay)?;
    drop(relay);
    for device in [&a, &b, &c] {
        let mut s = open(device);
        merge(&mut s, latest.clone())?;
        assert!(!merge(&mut s, stale.clone())?);
        assert!(!merge(&mut s, correction.clone())?);
        assert_eq!(fs::read_to_string(dictionary(device))?, "");
        let (_, rows) = Store::open(&device.path().join("session.sqlite"))?;
        assert_eq!(rows.phrases.len(), 1);
        assert_eq!(rows.phrases[0].confirmations, 2);
    }
    Ok(())
}

#[test]
fn concurrent_confirmations_count_once_and_corrections_survive_replay() -> Result<()> {
    let (a, b) = (tempdir()?, tempdir()?);
    let (mut left, mut right) = (open(&a), open(&b));
    learn(&mut left, "返還", false);
    let confirm = |s: &mut Session| remember_phrases(s, [("にほん".into(), "日本".into())]);
    confirm(&mut left);
    let first = snapshot(&left)?;
    assert_eq!(snapshot(&left)?, first);
    assert!(merge(&mut right, first.clone())?);
    assert!(!merge(&mut right, first.clone())?);
    assert_eq!(history(&right).predictions("に"), [("にほん".into(), "日本".into())]);
    confirm(&mut right);
    learn(&mut right, "変換", true);
    let b_edits = snapshot(&right)?;
    confirm(&mut left);
    confirm(&mut left);
    assert!(merge(&mut left, b_edits.clone())?);
    assert!(!merge(&mut left, first)?);
    assert_eq!(history(&left).candidate("へんかん"), Some("変換"));
    assert_eq!(history(&left).boundaries("きょうは").get(&"きょう".len()), Some(&true));
    let combined = snapshot(&left)?;
    assert!(merge(&mut right, combined.clone())?);
    assert_eq!(snapshot(&right)?, combined);
    let (_, rows) = Store::open(&b.path().join("session.sqlite"))?;
    assert_eq!(rows.phrases[0].confirmations, 4);
    remember_phrases(&mut right, [("にっぽん".into(), "日本".into())]);
    let corrected = snapshot(&right)?;
    assert!(merge(&mut left, corrected.clone())?);
    assert!(!merge(&mut left, b_edits)?);
    assert!(!merge(&mut left, combined)?);
    assert_eq!(snapshot(&left)?, corrected);
    let (_, rows) = Store::open(&a.path().join("session.sqlite"))?;
    assert_eq!(rows.phrases[0].reading, "にっぽん");
    assert_eq!(rows.phrases[0].confirmations, 1);
    assert!(!a.path().join("session.sqlite").exists());
    Ok(())
}

#[test]
fn dictionary_merges_by_normalized_entry_preserving_comments_and_deletions() -> Result<()> {
    let (a, b) = (tempdir()?, tempdir()?);
    let (left, right) = (dictionary(&a), dictionary(&b));
    let (mut a, mut b) = (open(&a), open(&b));
    fs::write(&left, "# private note\nさいとう\t齋藤\tsurname\nふぉーく\tfork\n")?;
    let first = snapshot(&a)?;
    assert!(!to_string(&first)?.contains("private note"));
    let local = "\u{feff}# keep\r\nフォーク\tfork\tnoun\r\nさいとう\t斎藤\tsurname\r\n";
    fs::write(&right, local)?;
    assert!(merge(&mut b, first.clone())?);
    assert_eq!(fs::read_to_string(&right)?, format!("{local}さいとう\t齋藤\tsurname\r\n"));
    let both = snapshot(&b)?;
    assert!(merge(&mut a, both.clone())?);
    fs::write(&left, "さいとう\t齋藤\tproper-noun\nさいとう\t斎藤\tsurname\n")?;
    let changed = snapshot(&a)?;
    assert!(!to_string(&changed)?.contains("fork"));
    assert!(merge(&mut b, changed)?);
    assert!(!merge(&mut b, both)?);
    assert!(!merge(&mut b, first)?);
    assert_eq!(
        fs::read_to_string(&right)?,
        "\u{feff}# keep\r\nさいとう\t斎藤\tsurname\r\nさいとう\t齋藤\tproper-noun\r\n"
    );
    fs::remove_file(&right)?;
    let removed = snapshot(&b)?;
    assert!(merge(&mut a, removed.clone())?);
    assert_eq!(fs::read_to_string(&left)?, "");
    fs::write(&left, "ふぉーく\tfork\n")?;
    assert!(!merge(&mut a, removed)?);
    let readded = snapshot(&a)?;
    assert!(merge(&mut b, readded)?);
    assert_eq!(fs::read_to_string(right)?, "ふぉーく\tfork\n");
    Ok(())
}

#[test]
fn invalid_data_cannot_delete_local_words_or_partially_import_learning() -> Result<()> {
    let (a, b) = (tempdir()?, tempdir()?);
    let (mut source, target) = (open(&a), open(&b));
    fs::write(dictionary(&a), "にほん\t日本\n")?;
    learn(&mut source, "変換", true);
    let mut invalid = to_value(snapshot(&source)?)?;
    let right = dictionary(&b);
    fs::write(&right, "とうきょう\t東京\n")?;
    let original = snapshot(&target)?;
    invalid["words"].as_object_mut().unwrap().values_mut().next().unwrap()[1] =
        "にほん\t日本\n# injected".into();
    let job = target.ime_exchange(Some(from_value(invalid)?))?;
    assert!(job().is_err());
    fs::write(&right, "broken")?;
    assert!(snapshot(&target).is_err());
    fs::write(right, "とうきょう\t東京\n")?;
    assert_eq!(snapshot(&target)?, original);
    Ok(())
}

#[test]
fn trimmed_learning_stays_bounded_after_stale_delivery() -> Result<()> {
    let (a, b) = (tempdir()?, tempdir()?);
    let (mut left, mut right) = (open(&a), open(&b));
    remember_phrases(
        &mut left,
        (0..PHRASE_LIMIT).map(|i| (format!("よみかた{i}"), format!("表記{i}"))),
    );
    let old = snapshot(&left)?;
    assert!(merge(&mut right, old.clone())?);
    remember_phrases(&mut right, [("よみかた".into(), "新規".into())]);
    let current = snapshot(&right)?;
    assert!(!merge(&mut right, old)?);
    assert!(merge(&mut left, current.clone())?);
    assert_eq!(snapshot(&left)?, current);
    let (_, rows) = Store::open(&a.path().join("session.sqlite"))?;
    assert_eq!(rows.phrases.len(), PHRASE_LIMIT);
    assert_eq!(rows.phrases[0].text, "表記1");
    assert_eq!(rows.phrases.back().unwrap().text, "新規");
    Ok(())
}
