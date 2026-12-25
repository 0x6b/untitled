use std::io::{Error, Result};

use serde_json::{from_str, to_string};

use super::{Limits, Phrase, Replica, Rows, validate, word_key};

const LIMITS: Limits = Limits { preferences: 3, phrases: 2 };

fn key(line: &str) -> Result<Option<String>> {
    if line.is_empty() || line.starts_with('#') {
        return Ok(None);
    }
    let (ruby, word) = line.split_once('\t').ok_or_else(|| Error::other("missing word"))?;
    word_key(&ruby.to_lowercase(), word, 1).map(Some)
}

fn confirmation(reading: &str, confirmations: i64) -> Rows {
    Rows {
        phrases: [Phrase {
            reading: reading.into(),
            text: "日本".into(),
            confirmations,
            last_confirmed: confirmations,
        }]
        .into(),
        ..Rows::default()
    }
}

#[test]
fn concurrent_confirmations_count_once_and_corrections_survive_replay() -> Result<()> {
    let mut a = Replica::new("a".into());
    let mut b = Replica::new("b".into());
    a.exchange(10, LIMITS, confirmation("にほん", 1), "", key, None)?;
    let first = a.state.clone();
    b.exchange(0, LIMITS, Rows::default(), "", key, Some(first.clone()))?;
    b.exchange(0, LIMITS, confirmation("にほん", 2), "", key, None)?;
    let edits = b.state.clone();
    let changes = a
        .exchange(0, LIMITS, confirmation("にほん", 3), "", key, Some(edits.clone()))?
        .unwrap();
    assert_eq!(changes.rows.phrases[0].confirmations, 4);
    assert_eq!(changes.rows.phrases[0].last_confirmed, 3);
    let combined = a.state.clone();
    b.exchange(0, LIMITS, Rows::default(), "", key, Some(combined.clone()))?;
    assert_eq!(b.state, combined);
    b.exchange(0, LIMITS, confirmation("にっぽん", 1), "", key, None)?;
    a.exchange(0, LIMITS, Rows::default(), "", key, Some(b.state.clone()))?;
    for stale in [first, edits, combined] {
        assert!(
            a.exchange(0, LIMITS, Rows::default(), "", key, Some(stale))?
                .is_none()
        );
    }
    assert_eq!(a.state, b.state);
    assert_eq!(a.state.phrases["日本"].1.total(), 1);
    Ok(())
}

#[test]
fn trimmed_learning_stays_bounded_after_stale_delivery() -> Result<()> {
    let mut a = Replica::new("a".into());
    let mut b = Replica::new("b".into());
    for i in 0..2 {
        let mut rows = confirmation("よみかた", 1);
        rows.phrases[0].text = format!("表記{i}");
        a.exchange(0, LIMITS, rows, "", key, None)?;
    }
    let old = a.state.clone();
    b.exchange(0, LIMITS, Rows::default(), "", key, Some(old.clone()))?;
    b.exchange(0, LIMITS, confirmation("にほん", 1), "", key, None)?;
    assert!(b.exchange(0, LIMITS, Rows::default(), "", key, Some(old))?.is_none());
    let changes = a
        .exchange(0, LIMITS, Rows::default(), "", key, Some(b.state.clone()))?
        .unwrap();
    assert_eq!(a.state, b.state);
    assert_eq!(a.state.phrases.len(), LIMITS.phrases);
    assert!(a.state.phrases.contains_key("表記1"));
    assert_eq!(changes.rows.phrases.len(), 1);
    assert_eq!(changes.rows.phrases[0].text, "日本");
    Ok(())
}

#[test]
fn preference_replay_starts_at_the_first_change_in_stamp_order() -> Result<()> {
    let mut a = Replica::new("a".into());
    let mut b = Replica::new("b".into());
    let choice = |s: &str| Rows {
        candidates: [(s.into(), s.into())].into(),
        boundaries: [(s.into(), "は".into(), true)].into(),
        ..Rows::default()
    };
    a.exchange(10, LIMITS, choice("first"), "", key, None)?;
    a.exchange(30, LIMITS, choice("last"), "", key, None)?;
    b.exchange(20, LIMITS, choice("middle"), "", key, None)?;
    let changes = a
        .exchange(0, LIMITS, Rows::default(), "", key, Some(b.state))?
        .unwrap();
    assert_eq!(changes.rows.candidates.len(), 2);
    assert_eq!(changes.rows.candidates[0].0, "middle");
    assert_eq!(changes.rows.candidates[1].0, "last");
    assert_eq!(changes.rows.boundaries[0], ("middle".into(), "は".into(), true));
    // Ignore an immediately evicted entry. A stamp tie replays only keys from
    // the first surviving change onward, even when the peer sends both.
    let mut peer = Replica::new("c".into());
    let stamp = a.state.candidates["middle"].0.clone();
    peer.state
        .candidates
        .insert("old".into(), ((1, "c".into()), "old".into()));
    peer.state.candidates.insert("new".into(), (stamp, "new".into()));
    let changes = a
        .exchange(0, LIMITS, Rows::default(), "", key, Some(peer.state.clone()))?
        .unwrap();
    assert_eq!(changes.rows.candidates.len(), 2);
    assert_eq!(changes.rows.candidates[0].0, "new");
    assert_eq!(changes.rows.candidates[1].0, "last");
    assert!(
        a.exchange(0, LIMITS, Rows::default(), "", key, Some(peer.state))?
            .is_none()
    );
    Ok(())
}

#[test]
fn dictionary_preserves_local_format_and_deletions_across_restart() -> Result<()> {
    let mut a = Replica::new("a".into());
    let mut b = Replica::new("b".into());
    let original = "# private\nfoo\tFoo\nbar\tBar\n";
    a.exchange(0, LIMITS, Rows::default(), original, key, None)?;
    let first = a.state.clone();
    assert!(!to_string(&first)?.contains("private"));
    validate(&first, LIMITS, key)?;
    let local = "\u{feff}# keep\r\nFOO\tFoo\r\n";
    let changes = b
        .exchange(0, LIMITS, Rows::default(), local, key, Some(first.clone()))?
        .unwrap();
    assert_eq!(changes.dictionary.unwrap(), format!("{local}bar\tBar\r\n"));
    let mut b: Replica = from_str(&to_string(&b)?)?;
    b.exchange(0, LIMITS, Rows::default(), local, key, None)?;
    assert!(!to_string(&b.state)?.contains("Bar"));
    let changes = a
        .exchange(0, LIMITS, Rows::default(), original, key, Some(b.state))?
        .unwrap();
    let output = changes.dictionary.unwrap();
    assert_eq!(output, "# private\nfoo\tFoo\n");
    assert!(
        a.exchange(0, LIMITS, Rows::default(), &output, key, Some(first))?
            .is_none()
    );
    Ok(())
}

#[test]
fn validation_rejects_injected_lines_mismatched_words_and_invalid_boundaries() -> Result<()> {
    let mut a = Replica::new("a".into());
    a.exchange(0, LIMITS, Rows::default(), "foo\tFoo", key, None)?;
    for line in ["foo\tFoo\n# injected", "foo\tBar", "broken"] {
        a.state.words.values_mut().next().unwrap().1 = Some(line.into());
        assert!(validate(&a.state, LIMITS, key).is_err());
    }
    a.state.words.clear();
    a.state
        .boundaries
        .insert("no separator".into(), ((1, "a".into()), true));
    assert!(validate(&a.state, LIMITS, key).is_err());
    Ok(())
}
