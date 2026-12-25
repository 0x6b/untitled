#[cfg(test)]
use std::process::Command;
#[cfg(test)]
use std::thread::spawn;
use std::{
    fs,
    sync::Arc,
    thread::sleep,
    time::{Duration, Instant},
};

#[cfg(test)]
use jiff::Timestamp;
#[cfg(test)]
use jiff::ZonedDateTime;
use rune::{Env, Key, KeyEvent, Mods, Runtime};
#[cfg(test)]
use tokio::runtime::Builder;
use untitled_app::test_support::tempdir;

#[cfg(test)]
use super::ProjectHistory;
#[cfg(test)]
use super::stats::Counts;
use super::{FileVersion, History, HistoryFile, HistoryRow, Version, timeline::day_label};
use crate::{Session, Workspace, app, tests::panel_key};

#[test]
fn recent_calendar_days_cross_years_and_stop_at_six() {
    use jiff::civil::date;
    let today = date(2026, 1, 3);
    assert_eq!(day_label(today, today), "Today");
    assert_eq!(day_label(today, date(2026, 1, 2)), "Yesterday");
    assert_eq!(day_label(today, date(2026, 1, 1)), "2 days ago");
    assert_eq!(day_label(today, date(2025, 12, 28)), "6 days ago");
    assert_eq!(day_label(today, date(2025, 12, 27)), "2025-12-27");
    assert_eq!(day_label(date(2026, 12, 22), date(2026, 12, 15)), "12-15");
}

#[test]
fn repeated_minutes_keep_the_title_and_restart_on_a_new_day() {
    let mut h = History::default();
    for (i, time) in [
        "2001-02-04T12:30:54Z",
        "2001-02-04T12:30:01Z",
        "2001-02-04T12:29:00Z",
        "2001-02-03T12:29:00Z",
    ]
    .iter()
    .enumerate()
    {
        h.commits.push((
            "a".into(),
            FileVersion {
                id: format!("git:{i}"),
                label: i.to_string(),
                summary: "title".into(),
                time: time.parse::<Timestamp>().unwrap().as_millisecond(),
                blob: None,
            },
        ));
    }
    h.rebuild();
    let row = |i| h.tree.row(i).unwrap().0.row_label();
    assert!(row(0).starts_with("2001-02-"));
    assert_eq!(row(2).trim(), "title · a");
    assert_eq!(row(3).len(), "12:29 title · a".len());
    assert!(row(4).starts_with("2001-02-"));
    assert_eq!(row(5).len(), row(3).len());
}

fn file(name: &str) -> Arc<HistoryFile> {
    HistoryFile {
        document: name.into(),
        path: name.into(),
        title: name.into(),
    }
    .into()
}

#[test]
fn interleaved_edits_use_each_files_own_endpoints_and_split_at_ten_minutes() {
    let mut h = History::default();
    let start = ZonedDateTime::now()
        .with()
        .hour(12)
        .minute(0)
        .build()
        .unwrap()
        .timestamp()
        .as_millisecond();
    for (name, revision, offset) in
        [("a", 3, 1_200_000), ("b", 1, 1_199_999), ("a", 2, 600_000), ("a", 1, 0)]
    {
        h.local.push((
            file(name),
            HistoryRow {
                revision,
                parent: revision - 1,
                time: start + offset,
                blob: None,
            },
        ));
    }
    h.rebuild();
    assert_eq!(h.tree.visible_len(), 3);
    let session = h.tree.visible_id(1).unwrap();
    assert_eq!(h.tree.children(Some(session)).count(), 2);
    let a = h.tree.get("group-a:r3:1").unwrap();
    assert_eq!(a.parent, 1);
    assert!(matches!(a.version, Some(Version::Local(3))));
    assert_eq!(h.tree.get("b:r1").unwrap().parent, 0);
    h.document = Some("a".into());
    h.path = "a".into();
    h.filtered = true;
    h.rebuild();
    assert!(!h.tree.contains("b:r1"));
    assert!(!h.tree.contains("group-a:r3:1"));
}

#[test]
fn matches_every_equal_save_and_never_the_closest_timestamp() {
    let mut h = History::default();
    for (revision, byte) in [(1, 1), (2, 2), (3, 1)] {
        h.local.push((
            file("a"),
            HistoryRow {
                revision,
                parent: revision - 1,
                time: revision * 100,
                blob: Some(vec![byte; 20]),
            },
        ));
    }
    h.commits.push((
        "a".into(),
        FileVersion {
            id: "git:12345678".into(),
            label: "12345678".into(),
            summary: "draft".into(),
            time: 201,
            blob: Some(vec![1; 20]),
        },
    ));
    h.rebuild();
    assert_eq!(h.tree.visible_len(), 4);
    for id in ["git:12345678:\"a\"", "a:r3"] {
        assert!(h.tree.get(id).unwrap().label.contains("draft"));
        assert_eq!(h.commit_hash(id), Some("12345678"));
    }
    assert_eq!(h.commit_hash("a:r2"), None);
    assert!(!h.tree.get("a:r2").unwrap().label.contains("r2"));
    h.commits.push(("b".into(), h.commits[0].1.clone()));
    h.rebuild();
    assert_eq!(h.tree.children(Some("git:12345678")).count(), 2);
    assert!(matches!(h.version("git:12345678:\"b\""), Some(Version::Commit(_))));
}

#[test]
fn late_local_match_keeps_the_selected_and_pinned_content() {
    let mut h = History::default();
    h.commits.push((
        "a".into(),
        FileVersion {
            id: "jj:12345678".into(),
            label: "zypqrstu".into(),
            summary: "draft".into(),
            time: 201,
            blob: Some(vec![1; 20]),
        },
    ));
    h.rebuild();
    let id = h.tree.visible_id(1).unwrap().to_owned();
    h.tree.select(&id);
    h.pinned = Some(id.clone());
    h.local.push((
        file("a"),
        HistoryRow {
            revision: 105,
            parent: 104,
            time: 100,
            blob: Some(vec![1; 20]),
        },
    ));
    h.rebuild();
    assert_eq!(h.tree.cursor(), Some(id.as_str()));
    assert_eq!(h.pinned.as_ref(), Some(&id));
    assert!(matches!(h.version(&id), Some(Version::Local(105))));
    assert_eq!(h.commit_hash(&id), Some("12345678"));
}

#[test]
fn saved_revisions_between_commits_stay_unbuilt_until_expanded() {
    let mut h = History::default();
    for revision in (1..=10_002).rev() {
        let byte = match revision {
            1 => 1,
            10_002 => 2,
            _ => 3,
        };
        h.local.push((
            file("a"),
            HistoryRow {
                revision,
                parent: revision - 1,
                time: revision,
                blob: Some(vec![byte; 20]),
            },
        ));
    }
    for byte in [1, 2] {
        h.commits.push((
            "a".into(),
            FileVersion {
                id: format!("git:{byte}"),
                label: byte.to_string(),
                summary: "edit".into(),
                time: if byte == 1 { 1 } else { 20_000 },
                blob: Some(vec![byte; 20]),
            },
        ));
    }
    h.rebuild();
    assert_eq!(h.tree.visible_len(), 4);
    assert_eq!(h.commit_hash(h.tree.visible_id(1).unwrap()), Some("2"));
    assert_eq!(h.commit_hash(h.tree.visible_id(3).unwrap()), Some("1"));
    let group = h.tree.visible_id(2).unwrap().to_owned();
    assert_eq!(h.groups[&group].len(), 10000);
    assert!(!h.tree.contains("a:r5000"));
    h.tree.toggle(&group);
    h.populate_group(&group);
    assert_eq!(h.tree.visible_len(), 10_004);
    assert_eq!(h.tree.visible_id(3), Some("a:r10001"));
    assert_eq!(h.tree.visible_id(10_002), Some("a:r2"));
}

#[track_caller]
fn wait(rt: &mut Runtime<Workspace>, ready: impl Fn(&mut Workspace) -> bool) {
    let start = Instant::now();
    while !ready(&mut rt.state) {
        assert!(start.elapsed() < Duration::from_secs(5));
        sleep(Duration::from_millis(10));
        rt.drain_headless_handle_updates();
    }
    rt.frame(0.1);
}

#[test]
fn peer_history_previews_only_visible_owner_versions() {
    use crossterm::event::{KeyCode, KeyModifiers};
    use untitled_network::Network;

    let dir = tempdir().unwrap();
    let root = dir.path().join("Spring Book");
    fs::create_dir(&root).unwrap();
    let git = |args: &[&str]| {
        let result = Command::new("git")
            .current_dir(&root)
            .args([
                "-c",
                "user.name=Writer",
                "-c",
                "user.email=writer@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        String::from_utf8(result.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-b", "main", "--template="]);
    let path = root.join("chapter.md");
    let first = "# Spring\n\nThe river is quiet.\n";
    let second = "# Spring\n\nThe river is quiet at dawn.\n";
    fs::write(&path, first).unwrap();
    for name in [".private.md", "ignored.md", "notes.txt"] {
        fs::write(root.join(name), "not shared").unwrap();
    }
    git(&["add", "-f", "."]);
    git(&["commit", "-m", "First draft"]);
    fs::write(root.join(".gitignore"), "ignored.md\n").unwrap();
    fs::write(&path, second).unwrap();
    git(&["commit", "-am", "At dawn"]);
    let head = git(&["rev-parse", "HEAD"]);
    fs::write(&path, "# Spring\n\nThe river is bright at dawn.\n").unwrap();
    let db = dir.path().join("client.sqlite");
    let mut client = Session::open_locked(&db, vec![], |_| {}).unwrap();
    let mut owner =
        Session::open_locked(&dir.path().join("owner.sqlite"), vec![root.clone()], |_| {}).unwrap();
    let (mut net, mut peer) = Network::pair();
    client.enable_test_peer();
    owner.enable_test_peer();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut poll = |client: &mut Session, ready: fn(&mut Session) -> bool| {
        while !ready(client) {
            assert!(Instant::now() < deadline, "{}", client.active().msg);
            owner.poll_network(&mut peer);
            client.poll_network(&mut net);
            sleep(Duration::from_millis(2));
        }
    };
    poll(&mut client, |s| s.workspace_choices().len() > 1);
    client.select_workspace(1).unwrap();
    poll(&mut client, |s| s.active().select_picker_row(0));
    client.workspace_key(KeyCode::Enter, KeyModifiers::NONE);
    poll(&mut client, |s| s.active().title() == "chapter.md");
    client.display.files_width = Some(390.);
    let mut rt = app(client, db, None).headless_runtime((1100., 640.), Env::new(true, 1.));
    rt.state.network = net;
    rt.frame(0.1);
    panel_key(&mut rt, 'h');
    let mut pump = |rt: &mut Runtime<Workspace>, ready: fn(&History) -> bool| {
        while !ready(&rt.state.history) {
            assert!(Instant::now() < deadline);
            owner.poll_network(&mut peer);
            rt.drain_headless_handle_updates();
            sleep(Duration::from_millis(2));
        }
        rt.frame(0.1);
    };
    pump(&mut rt, |h| !h.scanning && !h.local.is_empty());
    let h = &mut rt.state.history;
    assert_eq!(h.commits.len(), 2, "{:?}", h.vcs_error);
    assert!(h.commits.iter().all(|(p, _)| p == std::path::Path::new("chapter.md")));
    let id = format!("git:{head}:\"chapter.md\"");
    h.tree.select(&id);
    for (key, expected) in [
        ("p", second),
        ("D", "+The river is bright at dawn."),
        ("d", "-The river is quiet.\n+The river is quiet at dawn."),
    ] {
        rt.key(KeyEvent { key: Key::Text(key.into()), mods: Mods::NONE });
        rt.frame(0.1);
        pump(&mut rt, |h| h.content.is_some());
        let text = rt.state.history.content.as_ref().unwrap().as_ref().unwrap();
        assert!(text.contains(expected), "{text}");
    }
    // Even an existing commit containing this path isn't a version if unreachable.
    let other = git(&["commit-tree", "HEAD^{tree}", "-m", "Unrelated history"]);
    let Some(ProjectHistory::Remote(_, Some(reader))) = rt.state.history.project.clone() else {
        panic!("expected connected history");
    };
    let version = format!("git:{head}");
    let denied = spawn(move || {
        let runtime = Builder::new_current_thread().build().unwrap();
        for (path, id) in [
            ("chapter.md", format!("git:{other}")),
            ("ignored.md", version.clone()),
            ("../chapter.md", version),
        ] {
            assert!(runtime.block_on(reader.revision(path, &id, false)).is_err());
        }
    });
    while !denied.is_finished() {
        assert!(Instant::now() < deadline);
        owner.poll_network(&mut peer);
        sleep(Duration::from_millis(2));
    }
    denied.join().unwrap();
    assert_eq!(git(&["rev-parse", "HEAD"]), head);
}

#[test]
fn peer_history_restores_a_cached_revision_without_writing_the_owner() {
    use crossterm::event::{KeyCode, KeyModifiers};
    use untitled_network::Network;

    let dir = tempdir().unwrap();
    let root = dir.path().join("Spring Book");
    fs::create_dir(&root).unwrap();
    let path = root.join("chapter.md");
    let first = "# Spring\n\nThe river is quiet.\n";
    let second = "# Spring\n\nThe river is quiet at dawn.\n";
    fs::write(&path, first).unwrap();
    let db = dir.path().join("client.sqlite");
    let mut client = Session::open_locked(&db, vec![], |_| {}).unwrap();
    let mut owner =
        Session::open_locked(&dir.path().join("owner.sqlite"), vec![root, path.clone()], |_| {})
            .unwrap();
    let (mut net, mut peer) = Network::pair();
    client.enable_test_peer();
    owner.enable_test_peer();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut poll = |client: &mut Session, ready: fn(&mut Session) -> bool| {
        while !ready(client) {
            assert!(Instant::now() < deadline, "{}", client.active().msg);
            owner.poll_network(&mut peer);
            client.poll_network(&mut net);
            sleep(Duration::from_millis(2));
        }
    };
    poll(&mut client, |s| s.workspace_choices().len() > 1);
    client.select_workspace(1).unwrap();
    poll(&mut client, |s| s.active().select_picker_row(0));
    client.workspace_key(KeyCode::Enter, KeyModifiers::NONE);
    poll(&mut client, |s| s.active().title() == "chapter.md");
    drop((net, peer, owner));
    fs::write(&path, "Owner changed independently").unwrap();
    client.active().apply_format(second);
    client.persist(&db).unwrap();
    let mut rt = app(client, db, None).headless_runtime((1000., 650.), Env::new(true, 1.));
    rt.frame(0.1);
    panel_key(&mut rt, 'h');
    wait(&mut rt, |s| s.history.local.len() == 2);
    assert!(rt.find("history-panel").is_some());
    assert!(rt.state.history.commits.is_empty());
    for key in ["j", "j", "l", "j", "j", "D"] {
        rt.key(KeyEvent { key: Key::Text(key.into()), mods: Mods::NONE });
        rt.frame(0.1);
    }
    wait(&mut rt, |s| s.history.content.is_some());
    assert!(
        rt.state
            .history
            .content
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap()
            .contains("+The river is quiet at dawn.")
    );
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods { shift: true, ..Mods::NONE },
    });
    rt.frame(0.1);
    wait(&mut rt, |s| s.session.get_mut().active().buffer.text() == first);
    assert_eq!(fs::read_to_string(path).unwrap(), "Owner changed independently");
    rt.key(KeyEvent { key: Key::Text("u".into()), mods: Mods::NONE });
    rt.frame(0.1);
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), second);
}

#[test]
fn project_history_compares_both_directions_and_opens_a_copy() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("book");
    fs::create_dir(&root).unwrap();
    let path = root.join("draft.txt");
    fs::write(&path, "first\n").unwrap();
    let db = dir.path().join("session.sqlite");
    let mut session = Session::open_locked(&db, vec![root.clone(), path.clone()], |_| {}).unwrap();
    for value in ["second\n", "third\n"] {
        let ed = session.active();
        let original = ed.buffer.text().to_owned();
        assert!(ed.apply_review_edits(&[(0..original.len(), &original, value)]));
        ed.sync_with_disk(true).unwrap();
    }
    session.persist(&db).unwrap();
    let mut rt = app(session, db, None).headless_runtime((1000., 650.), Env::new(true, 1.));
    rt.frame(0.1);
    panel_key(&mut rt, 'h');
    wait(&mut rt, |s| s.history.local.len() == 3);
    assert!(rt.find("history-panel").is_some());
    assert_eq!(rt.state.history.tree.visible_len(), 3);
    let doc = rt.state.history.document.clone().unwrap();
    assert!(!rt.state.history.tree.contains(&format!("{doc}:r2")));
    let press = |rt: &mut Runtime<Workspace>, key| {
        rt.key(KeyEvent { key, mods: Mods::NONE });
        rt.frame(0.1);
    };
    for key in ["j", "j", "d"] {
        press(&mut rt, Key::Text(key.into()));
    }
    wait(&mut rt, |s| s.history.content.is_some());
    assert!(
        rt.state
            .history
            .content
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap()
            .contains("+third")
    );
    for key in ["l", "j", "j", "p"] {
        press(&mut rt, Key::Text(key.into()));
    }
    assert_eq!(rt.state.history.tree.cursor().unwrap(), format!("{doc}:r2"));
    wait(&mut rt, |s| {
        let h = &s.history;
        let counts = |r| {
            h.stats
                .get(&format!("{doc}:r{r}"), &h.local[0].0, &Version::Local(r), r - 1)
        };
        counts(2) == Counts::Ready(1, 1) && counts(1) == Counts::Ready(1, 0)
    });
    wait(&mut rt, |s| s.history.content.is_some());
    let content = |rt: &Runtime<Workspace>| rt.state.history.content.clone().unwrap().unwrap();
    assert_eq!(content(&rt), "second\n");
    press(&mut rt, Key::Text("d".into()));
    wait(&mut rt, |s| s.history.content.is_some());
    assert!(content(&rt).contains("-first\n+second"));
    press(&mut rt, Key::Text("D".into()));
    wait(&mut rt, |s| s.history.content.is_some());
    assert!(content(&rt).contains("-second\n+third"));
    rt.update(|s, tx| {
        s.history_key(super::K::Enter, super::Mods::NONE, tx);
        // A checkpoint can refresh the rows before the open worker delivers its reply.
        s.refresh_history_rows();
    });
    rt.frame(0.1);
    wait(&mut rt, |s| s.session.get_mut().active().path.as_os_str().is_empty());
    let session = rt.state.session.get_mut();
    assert_eq!(session.project_root(), Some(root.as_path()));
    assert_eq!(session.active().buffer.text(), "second\n");
    assert_eq!(fs::read_to_string(path).unwrap(), "third\n");
    assert!(rt.state.history.preview.is_none());
    assert!(rt.state.panels.files);
}
