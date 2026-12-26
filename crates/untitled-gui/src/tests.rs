#[cfg(test)]
use std::fs::create_dir;
#[cfg(test)]
use std::fs::write;
#[cfg(test)]
use std::io::Error;
#[cfg(test)]
use std::time::{Duration, SystemTime};
use std::{
    path::{Path, PathBuf},
    thread::sleep,
    time::Instant,
};

#[cfg(test)]
use rune::PointerButton;
#[cfg(test)]
use rune::TextStyle;
#[cfg(test)]
use rune::WheelEvent;
use rune::{Env, Ime, Key, KeyEvent, PhysicalInput, PhysicalKeyCode, Runtime, Tx};
#[cfg(test)]
use rune_kit::Kit;
#[cfg(test)]
use untitled_app::editor::named::WorkspaceCommand;
use untitled_app::editor::{Pending, panes::Panes::Split};
#[cfg(test)]
use untitled_app::test_support::{temp_project, tempdir};
#[cfg(test)]
use untitled_network::Network;
#[cfg(test)]
use untitled_review::ChangeSet;
#[cfg(test)]
use untitled_workspace::RepositoryReply;

#[cfg(test)]
use crate::markdown::MarkdownView;
use crate::{
    GuiCommand, K, Mode, Mods, Panel, Session, SidebarFocus, Workspace, WorkspaceId, app, context,
    review,
    review::Review,
    view::{self, TITLE_HEIGHT},
};

#[test]
fn status_popups_match_the_zoomed_command_palette() {
    let mut rt = editor("notes");
    rt.update(|s, tx| {
        s.zoom(4);
        s.changed(tx);
    });
    for key in [Key::Escape, Key::Text(":show-net".into())] {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.2);
    }
    let style = |rt: &Runtime<Workspace>, key: &str, label: &str| {
        let elements = rt.elements();
        let panel = elements.iter().find(|e| e.key.as_deref() == Some(key)).unwrap();
        let item = elements.iter().find(|e| e.text.as_deref() == Some(label)).unwrap();
        (panel.fill, item.text_style.clone().unwrap(), item.text_color)
    };
    let palette = style(&rt, "command-palette-content", "show-network");
    for (trigger, panel, label) in [
        ("network-selector-trigger", "network-selector-content", "Network"),
        ("workspace-switcher-trigger", "workspace-switcher-menu", "Open Folder…"),
    ] {
        rt.key(KeyEvent { key: Key::Escape, mods: rune::Mods::NONE });
        rt.frame(0.2);
        let (x, y) = rt.find(trigger).unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.2);
        assert_eq!(style(&rt, panel, label), palette);
    }
}

#[test]
fn network_selector_opens_from_command_even_when_off() {
    let dir = temp_project().unwrap();
    let db = dir.path().join("client.sqlite");
    let client = Session::open_locked(&db, vec![], |_| {}).unwrap();
    let mut rt = app(client, db, None).headless_runtime((760., 420.), Env::new(false, 2.));
    rt.frame(0.2);
    rt.update(|_, tx| tx.focus("workspace", false));
    rt.frame(0.2);
    let trigger = "network-selector-trigger";
    let (x, y) = rt.find(trigger).unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.2);
    assert!(rt.find("network-login").is_some());
    assert!(rt.find("network-logout").is_none());
    rt.key(KeyEvent { key: Key::Escape, mods: rune::Mods::NONE });
    rt.frame(0.2);
    assert!(!rt.state.panels.network_menu);
    assert!(!rt.state.session.get_mut().network_enabled());
    for key in [Key::Escape, Key::Text(":show-network".into()), Key::Enter] {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.2);
    }
    rt.frame(0.2);
    assert!(rt.find("network-selector-content").unwrap().1 < rt.find(trigger).unwrap().1);
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Off")));
    rt.key(KeyEvent { key: Key::Escape, mods: rune::Mods::NONE });
    rt.frame(0.2);
    assert!(rt.find(trigger).is_some());
    assert_eq!(rt.presented_focus_key(), Some("workspace"));
}

#[test]
fn ed_sync_reloads_saved_guidance_on_the_receiving_editor() {
    untitled_app::editor::remote::register_ed_sync(untitled_assistant::definitions::sync::exchange);
    let dir = tempdir().unwrap();
    let db = dir.path().join("client.sqlite");
    let mut client = Session::open_locked(&db, vec![], |_| {}).unwrap();
    let mut owner = Session::open_locked(&dir.path().join("other.sqlite"), vec![], |_| {}).unwrap();
    let other = dir.path().join("other");
    create_dir(&other).unwrap();
    write(other.join("ED.md"), "Policy from another peer").unwrap();
    write(other.join("PREFERENCES.md"), "Use Japanese").unwrap();
    owner.set_skills_root(other.join("skills"));
    let (net, mut peer) = Network::pair();
    client.enable_test_peer();
    owner.enable_test_peer();
    let mut rt = app(client, db, None).headless_runtime((1120., 640.), Env::new(false, 1.));
    rt.state.network = net;
    rt.frame(0.);
    let before = rt.state.definitions.as_ref().unwrap().turn(None).unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while rt.state.definitions.as_ref().unwrap().turn(None).unwrap() == before {
        assert!(
            Instant::now() < deadline,
            "{:?}",
            rt.state.session.borrow().network_details(&rt.state.network)
        );
        owner.poll_network(&mut peer);
        rt.update(|s, tx| s.changed(tx));
        rt.frame(0.05);
        sleep(Duration::from_millis(2));
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join("ed/PREFERENCES.md")).unwrap(),
        "Use Japanese"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("ed/ED.md")).unwrap(),
        "Policy from another peer"
    );
}

#[test]
fn network_selector_updates_while_open_and_dismisses_on_outside_press() {
    let dir = temp_project().unwrap();
    let root = dir.path().join("Field notes");
    create_dir(&root).unwrap();
    let mut owner =
        Session::open_locked(&dir.path().join("owner.sqlite"), vec![root], |_| {}).unwrap();
    let db = dir.path().join("client.sqlite");
    let mut client = Session::open_locked(&db, vec![], |_| {}).unwrap();
    let (net, mut peer) = Network::pair();
    client.enable_test_peer();
    owner.enable_test_peer();
    let mut rt = app(client, db, None).headless_runtime((760., 420.), Env::new(true, 2.));
    rt.state.network = net;
    rt.frame(0.);
    rt.update(|s, tx| {
        s.changed(tx);
        tx.focus("workspace", false);
    });
    rt.frame(0.2);
    let click = |rt: &mut Runtime<Workspace>, (x, y)| {
        rt.pointer_down(x, y);
        rt.frame(0.02);
        rt.pointer_up(x, y);
        rt.frame(0.2);
    };
    let trigger = rt.find("network-selector-trigger").unwrap();
    let icon_ink = |rt: &mut Runtime<Workspace>, key: &str| {
        let pixels = rt.capture_subtree_pixels(key).unwrap().rgba();
        pixels.chunks_exact(4).find(|p| p[3] == 255).unwrap().to_vec()
    };
    assert_eq!(icon_ink(&mut rt, "network-selector-trigger"), icon_ink(&mut rt, "files"));
    assert!(rt.find("workspace-switcher-trigger").unwrap().0 < trigger.0);
    assert!(trigger.0 < rt.find("files").unwrap().0);
    click(&mut rt, trigger);
    assert!(rt.find("network-selector-content").is_some());
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Checking…")));
    let deadline = Instant::now() + Duration::from_secs(15);
    while !["Field notes", "Last checked"].iter().all(|term| {
        rt.elements()
            .iter()
            .any(|e| e.text.as_deref().is_some_and(|t| t.contains(term)))
    }) {
        assert!(Instant::now() < deadline);
        owner.poll_network(&mut peer);
        rt.update(|s, tx| s.changed(tx));
        rt.frame(0.05);
        sleep(Duration::from_millis(2));
    }
    click(&mut rt, (40., 80.));
    assert!(!rt.state.panels.network_menu);
    assert_eq!(rt.presented_focus_key(), Some("workspace"));
    click(&mut rt, trigger);
    assert!(rt.find("network-login").is_none());
    let logout = rt.find("network-logout").unwrap();
    click(&mut rt, logout);
    assert!(!rt.state.panels.network_menu);
    assert_eq!(rt.state.network.connection(), untitled_network::Connection::Off);
    assert!(!rt.state.session.get_mut().network_enabled());
}

#[test]
fn remote_ed_streams_into_the_sidebar_and_reviews_without_saving() {
    use crossterm::event::{KeyCode, KeyModifiers};
    use serde_json::json;
    use untitled_app::editor::remote::register_assistant;
    use untitled_network::Network;
    use untitled_workspace::{AssistantReply, EdReply, EdSuggestion, EdUpdate};
    register_assistant(|_, _, _, _, request| {
        let tool = request.name();
        let args = json!(request);
        let reply = match args["operation"].as_str() {
            None if tool == "review" => {
                assert_eq!(args["message"], "季節");
                return Ok(AssistantReply::Repository(RepositoryReply {
                    display: "Git · chapter.md\n-春\n+夏".into(),
                    token: Some("review-state".into()),
                }));
            }
            None if tool == "commit" => {
                assert_eq!(args["decision"], "cancel");
                return Ok(AssistantReply::Repository(RepositoryReply {
                    display: "Cancelled".into(),
                    token: None,
                }));
            }
            Some("skills") => EdReply::Skills(vec![("owner-only".into(), "Season".into(), None)]),
            Some("browse") => {
                assert!(args.get("text").is_none());
                if args["query"] != "" {
                    assert_eq!(args["query"], "春");
                    assert_eq!(args["thread"], 17);
                }
                EdReply::Page(vec![(17, 3, "春".into(), "夏".into())])
            }
            Some("suggest") => {
                assert_eq!(args["thread"], 17);
                assert_eq!(args["path"], "chapter.md");
                assert!(args.get("text").is_none() && args.get("title").is_none());
                EdReply::Title("季節の推敲".into())
            }
            Some("rename") => {
                assert_eq!(args["thread"], 17);
                assert_eq!(args["title"], "季節の推敲");
                EdReply::Page(vec![(17, 3, "季節の推敲".into(), "夏".into())])
            }
            Some("resume") => {
                assert_eq!(args["selected"], json!([17, 3]));
                EdReply::Update(Box::new(EdUpdate {
                    done: true,
                    thread: Some(17),
                    prompt: Some("春".into()),
                    delta: "夏".into(),
                    previous: Some(vec![]),
                    ..Default::default()
                }))
            }
            Some("start") => EdReply::Update(Box::new(EdUpdate {
                delta: "季節を".into(),
                ..Default::default()
            })),
            Some("read") => EdReply::Update(Box::new(EdUpdate {
                done: true,
                delta: "そろえます。".into(),
                changes: Some(vec![
                    EdSuggestion {
                        item: 0,
                        reason: "冒頭の季節を変更".into(),
                        edits: vec![(0..3, "初夏".into())],
                    },
                    EdSuggestion {
                        item: 0,
                        reason: "結びも同じ季節に".into(),
                        edits: vec![(17..20, "夏".into())],
                    },
                ]),
                ..Default::default()
            })),
            Some("decide") => EdReply::Empty,
            _ => return Err(Error::other("Unexpected request")),
        };
        Ok(AssistantReply::Ed(reply))
    });
    let dir = temp_project().unwrap();
    let root = dir.path().join("Book");
    create_dir(&root).unwrap();
    let file = root.join("chapter.md");
    let original = "春の朝だ。\n\n春の雲。\n";
    write(&file, original).unwrap();
    let db = dir.path().join("client.sqlite");
    let mut client = Session::open_locked(&db, vec![], |_| {}).unwrap();
    let mut owner =
        Session::open_locked(&dir.path().join("owner.sqlite"), vec![root], |_| {}).unwrap();
    let (mut net, mut peer) = Network::pair();
    client.enable_test_peer();
    owner.enable_test_peer();
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut wait = |client: &mut Session, ready: fn(&mut Session) -> bool| {
        while !ready(client) {
            assert!(Instant::now() < deadline, "{}", client.active().msg);
            owner.poll_network(&mut peer);
            client.poll_network(&mut net);
            sleep(Duration::from_millis(2));
        }
    };
    wait(&mut client, |s| s.workspace_choices().len() > 1);
    client.select_workspace(1).unwrap();
    wait(&mut client, |s| s.active().select_picker_row(0));
    client.workspace_key(KeyCode::Enter, KeyModifiers::NONE);
    wait(&mut client, |s| !s.active().buffer.text().is_empty());
    let mut rt = app(client, db, None).headless_runtime((980., 520.), Env::new(false, 1.));
    rt.state.network = net;
    rt.frame(0.);
    let mut wait_for = |rt: &mut Runtime<Workspace>, key: &str| {
        loop {
            assert!(
                Instant::now() < deadline,
                "{key}: {}",
                rt.state.session.get_mut().active().msg
            );
            owner.poll_network(&mut peer);
            rt.update(|s, tx| s.changed(tx));
            rt.frame(0.05);
            if rt.find(key).is_some() {
                break;
            }
            sleep(Duration::from_millis(2));
        }
    };
    rt.update(|s, tx| {
        s.show_ed(tx);
        s.gui(GuiCommand::ListChats, tx);
    });
    wait_for(&mut rt, "history");
    rt.update(|s, tx| {
        s.chat_key(KeyCode::Char('R'), KeyModifiers::SHIFT, tx);
    });
    wait_for(&mut rt, "history-edit");
    rt.key(KeyEvent { key: Key::Enter, mods: rune::Mods::NONE });
    loop {
        wait_for(&mut rt, "history");
        if rt.find("history-edit").is_none()
            && rt.elements().iter().any(|e| e.text.as_deref() == Some("季節の推敲"))
        {
            break;
        }
    }
    rt.update(|s, tx| {
        s.chat_key(KeyCode::Enter, KeyModifiers::NONE, tx);
    });
    while rt.state.session.get_mut().manuscript_running() {
        wait_for(&mut rt, "prompt");
    }
    assert_eq!(rt.state.session.get_mut().manuscript_messages().last(), Some(("春", "夏")));
    rt.update(|s, tx| {
        s.gui(GuiCommand::FindChat, tx);
        s.chat_paste("春");
    });
    wait_for(&mut rt, "hit-0");
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.text.as_deref() == Some("17:3  春 · 夏"))
    );
    for command in ["/commit", "/commit 季節"] {
        rt.update(|s, tx| {
            s.chat_key(KeyCode::Esc, KeyModifiers::NONE, tx);
            s.chat_paste(command);
            s.gui(GuiCommand::SendChat, tx);
            if command == "/commit" {
                s.chat_paste("季節");
                s.chat_key(KeyCode::Enter, KeyModifiers::NONE, tx);
            }
        });
        wait_for(&mut rt, "Commit");
    }
    rt.update(|s, tx| {
        s.chat_key(KeyCode::Esc, KeyModifiers::NONE, tx);
        s.chat_paste("$owner");
    });
    wait_for(&mut rt, "ed-completion");
    rt.update(|s, tx| {
        s.chat_key(KeyCode::Tab, KeyModifiers::NONE, tx);
        assert_eq!(s.chat.prompt().unwrap().buffer.text(), "$owner-only ");
        s.chat_paste("夏の風景に変えて");
        s.gui(GuiCommand::SendChat, tx);
    });
    assert!(rt.state.session.get_mut().manuscript_running());
    while rt.state.session.get_mut().manuscript_running() {
        assert!(Instant::now() < deadline);
        owner.poll_network(&mut peer);
        rt.update(|s, tx| s.changed(tx));
        rt.frame(0.05);
        sleep(Duration::from_millis(2));
    }
    assert_eq!(
        rt.state.session.get_mut().manuscript_messages().last().unwrap().1,
        "季節をそろえます。"
    );
    assert!(rt.find("accept").is_some(), "{}", rt.state.session.get_mut().active().msg);
    rt.state.decide_review(true);
    rt.state.review_command(GuiCommand::CancelReview);
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), "初夏の朝だ。\n\n春の雲。\n");
    assert_eq!(std::fs::read_to_string(file).unwrap(), original);
}

#[cfg(windows)]
#[test]
fn caption_symbols_follow_the_app_theme() {
    use untitled_app::theme::Appearance::{Dark, Light, System};

    for system_dark in [false, true] {
        let dir = tempdir().unwrap();
        let file = dir.path().join("session.sqlite");
        let mut session = Session::restore(&file).unwrap();
        add_file(&mut session, dir.path());
        let env = Env::new(system_dark, 1.);
        let mut rt = app(session, file, None).headless_runtime((900., 520.), env);
        for (theme, dark) in [(Dark, true), (Light, false), (System, system_dark)] {
            rt.update(|s, _| s.session.get_mut().appearance = theme);
            rt.frame(0.);
            let pixels = rt.capture_subtree_pixels("rune-caption-minimize").unwrap().rgba();
            let ink = if dark { 255 } else { 0 };
            assert!(
                pixels.chunks_exact(4).any(|p| p == [ink, ink, ink, 255]),
                "{theme:?}, system_dark={system_dark}"
            );
        }
    }
}

pub(super) fn panel_key(rt: &mut Runtime<Workspace>, key: char) {
    rt.key(KeyEvent {
        key: Key::Command(key),
        mods: rune::Mods { ctrl: true, shift: true, ..rune::Mods::NONE },
    });
    rt.frame(0.2);
}

fn add_file(session: &mut Session, dir: &Path) {
    let path = dir.join("draft.md");
    write(&path, "# Draft\n").unwrap();
    session.add(Some(path)).unwrap();
    session.open_folder(dir).unwrap();
}

pub(super) fn focus_explorer(rt: &mut Runtime<Workspace>, dir: &Path) {
    rt.update(|s, tx| {
        s.session.get_mut().open_folder(dir).unwrap();
        s.changed(tx);
    });
    panel_key(rt, 'b');
}

#[test]
fn empty_project_accepts_keys_and_workspace_switches_before_opening_a_file() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("session.sqlite");
    let root = dir.path().join("Novel");
    create_dir(&root).unwrap();
    let path = root.join("chapter.md");
    write(&path, "chapter").unwrap();
    let session = Session::open_locked(&db, vec![root.clone()], |_| {}).unwrap();
    assert!(session.tabs.is_empty());
    assert_eq!(session.last_scratch_number, 0);
    session.persist(&db).unwrap();
    let session = Session::open_locked(&db, vec![], |_| {}).unwrap();
    assert_eq!(session.project_root(), Some(root.as_path()));
    let mut rt = app(session, db, None).headless_runtime((900., 520.), Env::new(true, 1.));
    rt.frame(0.);
    let press = |rt: &mut Runtime<Workspace>, key, mods| {
        rt.key(KeyEvent { key, mods });
        rt.frame(0.1);
    };
    let plain = rune::Mods::NONE;
    for key in [Key::Text("ia".into()), Key::Tab, Key::Escape, Key::Enter] {
        press(&mut rt, key, plain);
    }
    press(&mut rt, Key::Tab, rune::Mods::CTRL);
    press(&mut rt, Key::Command('9'), rune::Mods::CTRL);
    assert!(rt.find("files-tree").is_some());
    assert!(rt.state.session.get_mut().tabs.is_empty());
    press(&mut rt, Key::Text(" WScratch".into()), plain);
    press(&mut rt, Key::Enter, plain);
    assert_eq!(rt.state.current, WorkspaceId::Scratch);
    rt.update(|s, tx| s.open_files(&[root], tx));
    rt.frame(0.1);
    assert!(rt.state.session.get_mut().tabs.is_empty());
    press(&mut rt, Key::Text(" fchapter".into()), plain);
    press(&mut rt, Key::Enter, plain);
    let s = rt.state.session.get_mut();
    assert_eq!(s.tabs.len(), 1);
    assert_eq!(s.active().path, path);
    press(&mut rt, Key::Text(" N".into()), plain);
    let s = rt.state.session.get_mut();
    assert_eq!(s.tabs.len(), 2);
    assert_eq!(s.project_root(), path.parent());
    assert!(s.active().mode() == Mode::Insert);
    press(&mut rt, Key::Escape, plain);
    press(&mut rt, Key::Text(" n".into()), plain);
    assert_eq!(rt.state.current, WorkspaceId::Scratch);
    let s = rt.state.session.get_mut();
    assert_eq!(s.tabs.len(), 2);
    assert!(s.active().mode() == Mode::Insert);
}

#[test]
fn quit_commands_close_only_the_tab_and_preserve_project_scratch() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("session.sqlite");
    let mut session = Session::open_locked(&db, vec![dir.path().to_owned()], |_| {}).unwrap();
    session.new_scratch();
    let mut rt = app(session, db, None).headless_runtime((900., 520.), Env::new(true, 1.));
    rt.frame(0.);
    let command = |rt: &mut Runtime<Workspace>, text: &str| {
        for key in [Key::Escape, Key::Text(text.into()), Key::Enter] {
            rt.key(KeyEvent { key, mods: rune::Mods::NONE });
            rt.frame(0.1);
        }
    };
    rt.state.session.get_mut().active().replace(0, 0, "unsaved");
    command(&mut rt, ":q");
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), "unsaved");
    command(&mut rt, ":q!");
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), "");
    let path = dir.path().join("chapter.txt");
    rt.state.session.get_mut().active().replace(0, 0, "saved");
    command(&mut rt, &format!(":wq {}", path.display()));
    assert_eq!(std::fs::read_to_string(path).unwrap().trim(), "saved");
    command(&mut rt, ":q");
    let s = rt.state.session.get_mut();
    assert_eq!(s.tabs.len(), 1);
    assert!(s.active().path.as_os_str().is_empty());
    assert!(s.project_root().is_some());
    assert!(rt.find("files-tree").is_some());
}

#[test]
fn editor_paints_theme_background_across_panel_toggles() {
    use rune::{color::Color, render::Kind};

    for dark in [false, true] {
        let dir = tempdir().unwrap();
        let file = dir.path().join("session.sqlite");
        let mut session = Session::restore(&file).unwrap();
        add_file(&mut session, dir.path());
        let theme = session.appearance.theme(dark);
        let paper = Color::srgb(theme["ui.background"].bg.unwrap()).premul_srgb(1.);
        let kit = Kit::neutral(dark);
        let surface = kit.c.layer_01.premul_srgb(1.);
        assert_ne!(surface, paper);
        let mut rt = app(session, file, None).headless_runtime((1440., 900.), Env::new(dark, 1.));
        rt.frame(0.);
        panel_key(&mut rt, 'b'); // Focus the already visible Explorer.
        assert!(rt.find("files-tree").is_some());
        panel_key(&mut rt, 'b');
        assert!(rt.find("files-tree").is_none());
        for (key, panel) in [('b', "files-tree"), ('o', "outline"), ('e', "prompt")] {
            for open in [true, false] {
                panel_key(&mut rt, key);
                assert_eq!(rt.find(panel).is_some(), open);
                let side = if key == 'e' { "inspector-pane" } else { "sidebar-pane" };
                assert_eq!(rt.find(side).is_some(), open);
                let check =
                    |name: &str, color: [f32; 4]| {
                        let bounds = rt.presented(name).unwrap().0;
                        let bg =
                            rt.instances().iter().rev().find(|i| i.rect == bounds).unwrap_or_else(
                                || panic!("missing {name} background at {bounds:?}"),
                            );
                        assert_eq!(bg.fill, color, "{name}");
                        assert_eq!(bg.kind(), Some(Kind::Gradient), "{name}");
                        assert_eq!(bg.uv, color, "{name}");
                    };
                check("editor", paper);
                if open {
                    check(side, surface);
                    check("section-header", kit.c.layer_02.premul_srgb(1.));
                }
            }
        }
    }
}

#[test]
fn panels_collapse_left_first_and_only_the_manuscript_grows() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("session.sqlite");
    let mut session = Session::restore(&file).unwrap();
    add_file(&mut session, dir.path());
    let mut rt = app(session, file, None).headless_runtime((1440., 900.), Env::new(true, 1.));
    rt.frame(0.);
    for key in ['o', 'e'] {
        panel_key(&mut rt, key);
    }
    assert!(rt.state.panels.outline);
    assert!(
        rt.find("heading-0").is_some(),
        "{}",
        rt.state.session.get_mut().active().buffer.text()
    );
    for key in [Key::Escape, Key::Escape, Key::Text(" v".into())] {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.2);
    }
    for (width, left, manuscript, ed) in [
        (1440., 220., 740., true),
        (1600., 220., 900., true),
        (1520., 140., 900., true),
        (1600., 140., 980., true),
        (1400., 0., 980., true),
        (1480., 0., 1060., true),
        (900., 0., 900., false),
        (550., 0., 550., false),
        (1440., 0., 1440., false),
    ] {
        rt.set_viewport((width, 900.), 1.);
        rt.frame(0.2);
        let [x, _, w, _] = rt.presented("preview").unwrap().0;
        assert_eq!((x, w), (left, manuscript));
        assert_eq!(rt.find("files-tree").is_some(), left > 0.);
        assert_eq!(rt.find("outline").is_some(), left > 0.);
        assert!(rt.find("editor").is_none());
        assert_eq!(rt.find("prompt").is_some(), ed);
    }
    panel_key(&mut rt, 'e');
    assert!(rt.state.chat_focused && rt.find("prompt").is_some());
    panel_key(&mut rt, 'e');
    rt.frame(0.2);
    assert!(rt.find("prompt").is_none());
    assert!(rt.find("preview").is_some() && rt.find("files-tree").is_some());
    for width in [500., 1440.] {
        rt.set_viewport((width, 900.), 1.);
        rt.frame(0.2);
        assert!(rt.find("prompt").is_none());
    }
    panel_key(&mut rt, 'e');
    rt.frame(0.2);
    assert!(rt.state.chat_focused);
    rt.set_viewport((550., 900.), 1.);
    rt.frame(0.2);
    rt.frame(0.2);
    assert!(!rt.state.chat_focused);
}

#[test]
fn panel_shortcuts_move_focus_before_hiding_the_target() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("session.sqlite");
    let mut session = Session::restore(&db).unwrap();
    add_file(&mut session, dir.path());
    let mut rt = app(session, db, None).headless_runtime((1440., 900.), Env::new(true, 1.));
    rt.frame(0.);
    panel_key(&mut rt, 'e');
    for key in ['o', 'b', 'e', 'b', 'o', 'e'] {
        panel_key(&mut rt, key);
        assert_eq!(rt.state.chat_focused, key == 'e');
        assert_eq!(rt.state.sidebar_focus == Some(SidebarFocus::Files), key == 'b');
        assert_eq!(rt.state.sidebar_focus == Some(SidebarFocus::Outline(0)), key == 'o');
        for id in ["prompt", "files-tree", "outline"] {
            assert!(rt.find(id).is_some(), "{id} after {key}");
        }
    }
    rt.key(KeyEvent {
        key: Key::Text("draft".into()),
        mods: rune::Mods::NONE,
    });
    rt.key(KeyEvent { key: Key::Command('l'), mods: rune::Mods::CTRL });
    rt.frame(0.2);
    assert!(rt.find("prompt").is_none());
    panel_key(&mut rt, 'e');
    assert!(rt.state.chat_focused && rt.find("prompt").is_some());
    assert_eq!(rt.state.chat.prompt().unwrap().buffer.text(), "draft");
    for (key, id) in [('b', "files-tree"), ('o', "outline"), ('e', "prompt")] {
        panel_key(&mut rt, key);
        assert!(rt.find(id).is_some());
        panel_key(&mut rt, key);
        assert!(rt.find(id).is_none());
        assert!(!rt.state.chat_focused && rt.state.sidebar_focus.is_none());
        panel_key(&mut rt, key);
        assert!(rt.find(id).is_some());
    }
}

#[test]
fn current_file_and_heading_keep_their_background_without_the_focus_border() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("session.sqlite");
    let mut session = Session::restore(&db).unwrap();
    let draft = dir.path().join("a.md");
    write(&draft, "# First\n# Second\n").unwrap();
    write(dir.path().join("b.md"), "# Other\n").unwrap();
    session.add(Some(draft)).unwrap();
    session.open_folder(dir.path()).unwrap();
    let theme = session.appearance.theme(false);
    let bg = rune::Color::srgb(theme["ui.cursorline"].bg.unwrap()).premul_srgb(1.);
    let mut rt = app(session, db, None).headless_runtime((1200., 800.), Env::new(false, 1.));
    rt.frame(0.);
    for panel in ['o', 'b', 'e'] {
        panel_key(&mut rt, panel);
        if panel != 'e' {
            rt.key(KeyEvent { key: Key::Down, mods: rune::Mods::NONE });
            rt.frame(0.2);
        }
        for key in ["\"a.md\"", "heading-0"] {
            let bounds = rt.presented(key).unwrap().0.map(f32::round);
            let row = rt.instances().iter().find(|i| i.rect == bounds && i.fill == bg);
            let row = row.unwrap_or_else(|| panic!("missing {key} background after {panel}"));
            assert_eq!(row.kind(), Some(rune::render::Kind::Gradient));
            assert_eq!(row.uv, bg);
        }
    }
}

#[test]
fn outline_selection_only_moves_the_editor_when_opened() {
    let src = "# 一\n\n## 二\n\n# 三\n";
    let mut rt = editor(src);
    panel_key(&mut rt, 'o');
    for (key, index) in [
        (Key::Up, 0),
        (Key::Down, 1),
        (Key::Text("j".into()), 2),
        (Key::Down, 2),
        (Key::Text("k".into()), 1),
        (Key::Up, 0),
        (Key::Down, 1),
    ] {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.2);
        assert!(rt.state.sidebar_focus == Some(SidebarFocus::Outline(index)));
        assert_eq!(rt.find("active-heading").unwrap().1, rt.find("heading-0").unwrap().1);
        assert_eq!(rt.state.session.get_mut().active().buffer.head(), 0);
    }
    rt.key(KeyEvent { key: Key::Enter, mods: rune::Mods::NONE });
    rt.frame(0.2);
    assert!(rt.state.sidebar_focus.is_none() && rt.find("outline").is_some());
    let at = src.find("## 二").unwrap();
    let row = rt.find(&format!("heading-{at}")).unwrap();
    assert_eq!(rt.find("active-heading").unwrap().1, row.1);
    assert_eq!(rt.state.session.get_mut().active().buffer.head(), at);
    panel_key(&mut rt, 'o');
    assert!(rt.state.sidebar_focus == Some(SidebarFocus::Outline(1)));
}

#[test]
fn outline_left_selects_the_parent_and_right_opens_it() {
    let src = "# Book\n\n## Part\n\n#### First\n\n#### Second\n";
    for (left, right) in [(Key::Text("h".into()), Key::Text("l".into())), (Key::Left, Key::Right)] {
        let mut rt = editor(src);
        panel_key(&mut rt, 'o');
        let press = |rt: &mut Runtime<Workspace>, key| {
            rt.key(KeyEvent { key, mods: rune::Mods::NONE });
            rt.frame(0.2);
        };
        press(&mut rt, left.clone());
        assert!(rt.state.sidebar_focus == Some(SidebarFocus::Outline(0)));
        for _ in 0..3 {
            press(&mut rt, Key::Down);
        }
        press(&mut rt, left);
        assert!(rt.state.sidebar_focus == Some(SidebarFocus::Outline(1)));
        assert_eq!(rt.state.session.get_mut().active().buffer.head(), 0);
        press(&mut rt, right);
        assert!(rt.state.sidebar_focus.is_none() && rt.find("outline").is_some());
        assert_eq!(rt.state.session.get_mut().active().buffer.head(), src.find("## Part").unwrap());
    }
}

#[test]
fn outline_click_centers_wrapped_rows_and_stops_at_document_edges() {
    let body = "折り返す本文".repeat(200);
    let src = format!("# Start\n\n{body}\n\n## Middle\n\n{body}\n\n# End");
    let mut rt = editor(&src);
    panel_key(&mut rt, 'o');
    for heading in ["## Middle", "# End", "## Middle", "# Start"] {
        let at = src.find(heading).unwrap();
        let (x, y) = rt.find(&format!("heading-{at}")).unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.2);
        rt.frame(0.2);
        let ed = rt.state.session.get_mut().active();
        assert_eq!(ed.buffer.head(), at);
        let layout = ed.buffer.layout(ed.wrap_cols);
        match heading {
            "# Start" => assert_eq!(ed.top, 0),
            "# End" => assert_eq!(ed.top + ed.rows, layout.last_row() + 2),
            _ => {
                let row = layout.at(at).row - ed.top;
                assert!((2 * row + 1).abs_diff(ed.rows) <= 1, "{row} of {}", ed.rows);
            }
        }
    }
}

#[test]
fn outline_tracks_the_viewport_and_keeps_two_neighbours_in_view() {
    let src = (0..50).map(|n| format!("# {n:02}\n\n本文\n\n")).collect::<String>();
    let mut rt = editor(&src);
    panel_key(&mut rt, 'o');
    rt.key(KeyEvent { key: Key::Escape, mods: rune::Mods::NONE });
    let jump = |rt: &mut Runtime<Workspace>, n| {
        let at = src.find(&format!("# {n:02}")).unwrap();
        rt.update(|s, tx| {
            s.session.get_mut().active().set_external_selection(at..at);
            s.changed(tx);
        });
        rt.frame(0.2);
        rt.frame(0.2);
    };
    let row = |rt: &Runtime<Workspace>, n| {
        let at = src.find(&format!("# {n:02}")).unwrap();
        rt.find(&format!("heading-{at}")).unwrap()
    };
    jump(&mut rt, 30);
    let [_, top, _, height] = rt.presented("outline").unwrap().0;
    assert_eq!(row(&rt, 32).1, top + height - 11.);
    let y = row(&rt, 30).1;
    jump(&mut rt, 29);
    assert_eq!(row(&rt, 30).1, y);
    jump(&mut rt, 12);
    assert_eq!(row(&rt, 10).1, top + 11.);
    rt.wheel_event(WheelEvent::new(0., 110.).at(420., 120.));
    rt.frame(0.2);
    let ed = rt.state.session.get_mut().active();
    assert_eq!(ed.buffer.head(), src.find("# 12").unwrap());
    let first = ed.top / 4;
    assert!(first < 12);
    assert_eq!(rt.find("active-heading").unwrap().1, row(&rt, first).1);
    rt.update(|s, tx| s.toggle(Panel::Preview, tx));
    rt.frame(0.2);
    rt.frame(0.2);
    let (x, y) = row(&rt, 14);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    for _ in 0..5 {
        rt.frame(0.2);
    }
    assert!(rt.find("preview").is_some());
    assert_eq!(rt.state.session.get_mut().active().buffer.head(), src.find("# 14").unwrap());
    assert_eq!(rt.find("active-heading").unwrap().1, row(&rt, 14).1);
    rt.key(KeyEvent { key: Key::End, mods: rune::Mods::NONE });
    for _ in 0..5 {
        rt.frame(0.2);
    }
    assert!(rt.state.session.get_mut().active().top > 150);
    assert!(rt.find("active-heading").is_some());
}

#[test]
fn outline_jumps_to_unsaved_headings_and_skips_fenced_code() {
    let src = "# 原稿\n\n```\n# example\n```\n\n結論\n----\n";
    let mut rt = editor(src);
    panel_key(&mut rt, 'o');
    rt.frame(0.2);
    assert!(
        rt.find(&format!("heading-{}", src.find("# example").unwrap()))
            .is_none()
    );
    let at = src.find("結論").unwrap();
    let (x, y) = rt.find(&format!("heading-{at}")).unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.2);
    assert!(rt.state.sidebar_focus.is_none());
    let ed = rt.state.session.get_mut().active();
    assert_eq!(ed.buffer.head(), at);
    rt.update(|s, tx| {
        s.session.get_mut().active().replace(0, src.len(), "本文");
        s.changed(tx);
    });
    rt.frame(0.2);
    assert!(rt.find("outline").is_none());
}

pub(super) fn repeat_key(rt: &mut Runtime<Workspace>, code: PhysicalKeyCode, key: Key) {
    let mods = rune::Mods::NONE;
    rt.physical_with_fallback(
        PhysicalInput::Key {
            key: code,
            mods,
            pressed: true,
            repeat: true,
            text: None,
            consumed_mods: mods,
        },
        Some(KeyEvent { key, mods }),
    );
    rt.frame(0.02);
}

#[test]
fn releasing_ctrl_first_does_not_turn_a_chord_into_a_shift_tap() {
    let mut rt = editor("");
    let s = &mut rt.state;
    let mut tx = Tx::default();
    let session = s.session.get_mut();
    session.japanese_key(K::F(2), Mods::NONE);
    for c in "GitHub to".chars() {
        session.japanese_key(K::Char(c), Mods::NONE);
    }
    let shift = rune::Mods { shift: true, ..rune::Mods::NONE };
    for m in [shift, rune::Mods { ctrl: true, ..shift }, shift, rune::Mods::NONE] {
        s.modifiers(m, &mut tx);
    }
    assert_eq!(s.session.get_mut().active().japanese_preedit().as_deref(), Some("to"));
    s.modifiers(shift, &mut tx);
    s.modifiers(rune::Mods::NONE, &mut tx);
    assert_eq!(s.session.get_mut().active().buffer.text(), "GitHub to");
}

#[test]
fn only_y_confirms_reload_and_other_keys_are_consumed() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("draft.md");
    write(&path, "disk").unwrap();
    let mut rt = editor("");
    let session = rt.state.session.get_mut();
    session.add(Some(path)).unwrap();
    session.active().set_external_selection(4..4);
    session.active().replace(4, 4, "!");
    session.active().set_mode(Mode::Normal);
    for answer in ["z", "i", "n", "y"] {
        for c in [" ", "l", answer] {
            rt.key(KeyEvent { key: Key::Text(c.into()), mods: rune::Mods::NONE });
            rt.frame(0.02);
            if c == "l" {
                assert!(rt.state.session.get_mut().active().pending() == Pending::Reload);
            }
        }
        let ed = rt.state.session.get_mut().active();
        assert!(ed.pending() == Pending::None);
        assert!(ed.mode() == Mode::Normal);
        assert_eq!(ed.buffer.text(), if answer == "y" { "disk" } else { "disk!" });
    }
}

#[test]
fn enter_backs_out_of_nested_lists_and_shift_enter_keeps_indent() {
    let mut rt = editor("");
    let mut press = |key, shift, expected: &str| {
        rt.key(KeyEvent {
            key,
            mods: rune::Mods { shift, ..rune::Mods::NONE },
        });
        rt.frame(0.02);
        let ed = rt.state.session.get_mut().active();
        assert_eq!(ed.buffer.text(), expected);
        assert_eq!(ed.buffer.head(), expected.len());
    };
    press(Key::Text("- bullet 1".into()), false, "- bullet 1");
    press(Key::Enter, false, "- bullet 1\n- ");
    press(Key::Tab, false, "- bullet 1\n  - ");
    press(Key::Text("bullet 2".into()), false, "- bullet 1\n  - bullet 2");
    let list = "- bullet 1\n  - bullet 2\n";
    press(Key::Enter, false, &format!("{list}  - "));
    press(Key::Tab, false, &format!("{list}    - "));
    press(Key::Text("子".into()), false, &format!("{list}    - 子"));
    let list = format!("{list}    - 子\n");
    for suffix in ["    - ", "    ", "  ", "", "\n"] {
        press(Key::Enter, false, &format!("{list}{suffix}"));
    }
    press(Key::Tab, false, &format!("{list}\n\t"));
    press(Key::Enter, true, &format!("{list}\n\t\n\t"));
    press(Key::Enter, false, &format!("{list}\n\t\n"));
}

#[test]
fn held_tab_moves_through_markdown_cells() {
    let text = "| 猫 | 色 | 数 |\n| --- | --- | --- |\n";
    let mut rt = editor(text);
    rt.state.session.get_mut().active().set_external_selection(2..2);
    rt.key(KeyEvent { key: Key::Tab, mods: rune::Mods::NONE });
    rt.frame(0.02);
    assert_eq!(rt.state.session.get_mut().active().buffer.head(), text.find('色').unwrap());
    repeat_key(&mut rt, PhysicalKeyCode::Tab, Key::Tab);
    assert_eq!(rt.state.session.get_mut().active().buffer.head(), text.find('数').unwrap());
    rt.key(KeyEvent {
        key: Key::Tab,
        mods: rune::Mods { shift: true, ..rune::Mods::NONE },
    });
    rt.frame(0.02);
    assert_eq!(rt.state.session.get_mut().active().buffer.head(), text.find('色').unwrap());
    let ed = rt.state.session.get_mut().active();
    ed.add_column_right(text.find('色').unwrap());
    assert_eq!(ed.buffer.text(), "| 猫 | 色 |  | 数 |\n| --- | --- | --- | --- |\n");
    for _ in 0..6 {
        rt.key(KeyEvent { key: Key::Tab, mods: rune::Mods::NONE });
        rt.frame(0.02);
    }
    let ed = rt.state.session.get_mut().active();
    assert!(ed.buffer.text().ends_with("|  |  |  |  |\n"));
    assert_eq!(&ed.buffer.text()[ed.buffer.head()..], " |  |  |  |\n");
}

#[test]
fn same_width_edits_refresh_text_and_keep_unchanged_rows_clickable() {
    let mut rt = editor("\n東京\nabc");
    let ed = rt.state.session.get_mut().active();
    ed.replace(1, 7, "大阪");
    ed.set_external_selection(0..0);
    rt.frame(0.02);
    let elements = rt.elements();
    assert!(elements.iter().any(|e| e.text.as_deref() == Some("大阪")));
    assert!(!elements.iter().any(|e| e.text.as_deref() == Some("東京")));
    let y = rt.find("tabs").unwrap().1 * 2. + 55.;
    rt.pointer_down(61., y);
    rt.pointer_up(61., y);
    rt.frame(0.02);
    assert_eq!(rt.state.session.get_mut().active().buffer.head(), "\n大阪\na".len());
}

#[test]
fn clicks_and_drags_below_text_keep_the_column_on_the_last_row() {
    let mut rt = editor("abc\ndefg");
    rt.pointer_down(61., 250.);
    rt.pointer_up(61., 250.);
    rt.frame(0.02);
    assert_eq!(rt.state.session.get_mut().active().buffer.head(), 5);
    rt.pointer_down(50., 39.);
    rt.pointer_move(70., 270.);
    rt.pointer_up(70., 270.);
    rt.frame(0.02);
    let ed = rt.state.session.get_mut().active();
    assert_eq!(&ed.buffer.text()[ed.external_selection()], "abc\ndef");
}

#[test]
fn mixed_text_stays_on_the_click_grid_after_zoom() {
    let prefix = "東京===京都".repeat(5);
    for (zoom, cw, line) in [(0, 9., 22.), (1, 10.125, 25.)] {
        for (col, offset) in [(4., 6), (5., 7), (6., 8), (7., 9), (55., prefix.len())] {
            let mut rt = editor(&format!("\n{prefix}駅\n"));
            if zoom == 1 {
                let mut wheel = WheelEvent::new(0., 22.).at(120., 110.).precise(true);
                wheel.mods.ctrl = true;
                rt.wheel_event(wheel);
                rt.frame(0.02);
                rt.frame(0.5);
            }
            for key in [Key::Escape, Key::Text(":toggle-font".into()), Key::Enter] {
                rt.key(KeyEvent { key, mods: rune::Mods::NONE });
                rt.frame(0.02);
            }
            assert!(rt.state.font.jetbrains);
            assert_eq!(rt.state.session.get_mut().zoom_steps, zoom);
            let x = 13. + (4. + col + 0.25) * cw;
            let y = rt.find("tabs").unwrap().1 * 2. + 1.5 * line;
            let hit = rt.text_at_in("pane-0", x, y, false).unwrap();
            assert_eq!(hit.offset(), offset, "zoom {zoom}, column {col}");
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.02);
            assert_eq!(rt.state.session.get_mut().active().buffer.head(), 1 + offset);
        }
    }
}

#[test]
fn select_caret_follows_the_rendered_prompt() {
    let mut rt = editor("");
    for key in [Key::Escape, Key::Text("s".into())] {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.02);
    }
    for (key, prefix) in [
        (Key::Text("^#".into()), "select: ^#"),
        (Key::Text("日本語".into()), "select: ^#日本語"),
        (Key::Left, "select: ^#日本"),
    ] {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.02);
        let [x, y, _, h] = rt.presented("field-caret").unwrap().0;
        let hit = rt.text_at_in("input-palette", x, y + h / 2., false).unwrap();
        assert_eq!(hit.offset(), prefix.len(), "{prefix}");
    }
}

#[test]
fn single_line_palettes_follow_long_input_and_close_on_escape() {
    for (mode, label) in [
        (Mode::Pattern, "select: "),
        (Mode::Keep, "keep: "),
        (Mode::Remove, "remove: "),
        (Mode::Shell(false), "pipe: "),
        (Mode::Shell(true), "insert output: "),
    ] {
        let mut rt = editor("notes");
        let pane = rt.presented("pane-0").unwrap().0;
        rt.update(|s, tx| {
            s.session.get_mut().active().set_mode(mode);
            s.changed(tx);
        });
        rt.frame(0.2);
        let [x, y, w, h] = rt.presented("input-palette").unwrap().0;
        assert!((x + w / 2. - 380.).abs() < 1. && y < 60. && h < 50.);
        assert!(
            rt.elements()
                .iter()
                .any(|e| { e.text.as_deref() == Some(label) && (y..y + h).contains(&e.rect[1]) })
        );
        assert_eq!(rt.presented("pane-0").unwrap().0, pane);
        let value = format!("{}END", "東京abc".repeat(20));
        rt.key(KeyEvent {
            key: Key::Text(value.clone()),
            mods: rune::Mods::NONE,
        });
        rt.frame(0.2);
        assert_eq!(rt.state.session.get_mut().active().cmd, value);
        let caret = rt.presented("field-caret").unwrap().0[0];
        assert!(caret > x + w / 2. && caret < x + w);
        assert!(rt.elements().iter().any(|e| {
            e.text
                .as_deref()
                .is_some_and(|s| s.ends_with("END") && s.len() < value.len())
        }));
        rt.key(KeyEvent { key: Key::Escape, mods: rune::Mods::NONE });
        rt.frame(0.2);
        assert!(rt.find("input-palette").is_none());
        assert!(rt.state.session.get_mut().active().mode().is_editing());
    }
}

#[test]
fn empty_select_palette_shows_and_reuses_the_last_search() {
    let mut rt = editor("Tokyo and Kyoto");
    for key in [Key::Escape, Key::Text("/Kyoto".into()), Key::Enter, Key::Text("%s".into())] {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.2);
    }
    let [x, y, _, h] = rt.presented("field-caret").unwrap().0;
    assert!(rt.elements().iter().any(|e| {
        e.text.as_deref() == Some("Kyoto") && e.rect[0] > x && (y..y + h).contains(&e.rect[1])
    }));
    assert!(rt.state.session.get_mut().active().cmd.is_empty());
    rt.key(KeyEvent { key: Key::Enter, mods: rune::Mods::NONE });
    rt.frame(0.2);
    assert!(rt.find("input-palette").is_none());
    assert_eq!(rt.state.session.get_mut().active().external_selection(), 10..15);
}

#[test]
fn ui_and_editor_prefer_bundled_faces() {
    let mut rt = editor("");
    let ui = TextStyle::new(16., 400.);
    let preview = MarkdownView::preview(&Kit::neutral(false), 640., 16.)
        .style
        .body_text_style();
    let sans: &[u8] = include_bytes!("../../../assets/fonts/WarpnineSans-VF.ttf");
    let mono: &[u8] = include_bytes!("../../../assets/fonts/WarpnineMono-Regular.ttf");
    let jetbrains: &[u8] = include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf");
    let emoji: &[u8] = include_bytes!("../../../assets/fonts/NotoColorEmoji.ttf");
    for (style, sample, expected) in [
        (ui, "Files", mono),
        (ui, "日本語", mono),
        (ui, "👻", emoji),
        (preview, "Preview", sans),
        (preview, "日本語", mono),
        (preview, "⌘", mono),
        (preview, "⊕", mono),
        (preview, "❤", emoji),
        (preview, "👩‍💻", emoji),
        (ui.mono(), "¶", mono),
        (ui.mono(), "Ω", jetbrains),
    ] {
        let layout = rt.core_mut().text.layout_rich(sample, &[], style, 1., None);
        let mut runs = layout.lines().flat_map(|line| line.glyph_runs()).peekable();
        assert!(runs.peek().is_some(), "missing glyph run for {sample}");
        for run in runs {
            assert!(run.font().blob.data() == expected, "unexpected face for {sample}");
            assert!(run.glyphs().all(|g| g.id != 0), "missing glyph for {sample}");
        }
    }
}

#[test]
fn isolated_kanji_use_japanese_glyphs_with_either_font() {
    use rune::text::{PositionedItem, RichLayoutOptions};

    let mut rt = editor("述係認");
    for jetbrains in [false, true] {
        if jetbrains {
            for key in [Key::Escape, Key::Text(":toggle-font".into()), Key::Enter] {
                rt.key(KeyEvent { key, mods: rune::Mods::NONE });
                rt.frame(0.02);
            }
        }
        assert_eq!(rt.state.font.jetbrains, jetbrains);
        for kanji in ["述", "係", "認"] {
            let mut glyph = |options| {
                let layout = rt.core_mut().text.layout_rich_with(
                    kanji,
                    &[],
                    TextStyle::new(16., 400.).mono(),
                    1.,
                    None,
                    options,
                );
                let PositionedItem::GlyphRun(run) =
                    layout.lines().next().unwrap().items().next().unwrap()
                else {
                    panic!("missing glyph run for {kanji}");
                };
                run.glyphs().next().unwrap().id
            };
            let ja = glyph(RichLayoutOptions::new().language("ja"));
            assert_ne!(ja, glyph(RichLayoutOptions::new().language("zh-CN")), "{kanji}");
            assert_eq!(glyph(RichLayoutOptions::new()), ja, "{kanji}, JetBrains: {jetbrains}");
        }
    }
}

#[test]
fn font_commands_restore_independent_choices_without_changing_the_document() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("session.sqlite");
    let open = || {
        let mut session = Session::default();
        session.new_scratch();
        session.active().replace(0, 0, "東京===京都");
        session.active().set_external_selection(7..7);
        let mut rt = app(session, file.clone(), None)
            .headless_runtime((760., 420.), Env { system_dark: false, scale: 1. });
        rt.frame(0.);
        rt.key(KeyEvent { key: Key::Escape, mods: rune::Mods::NONE });
        rt.frame(0.02);
        rt
    };
    let mut rt = open();
    assert!(!rt.state.font.jetbrains && rt.state.font.ligatures);
    for (prefix, jetbrains, ligatures) in
        [(":toggle-fo", true, true), (":toggle-lig", true, false), (":toggle-fo", false, false)]
    {
        let head = rt.state.session.get_mut().active().buffer.head();
        for key in [Key::Text(prefix.into()), Key::Tab, Key::Enter] {
            rt.key(KeyEvent { key, mods: rune::Mods::NONE });
            rt.frame(0.02);
        }
        assert_eq!((rt.state.font.jetbrains, rt.state.font.ligatures), (jetbrains, ligatures));
        let expected: &[u8] = if jetbrains {
            include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf")
        } else {
            include_bytes!("../../../assets/fonts/WarpnineMono-Regular.ttf")
        };
        let kit = Kit::neutral(true);
        let compact = MarkdownView::compact(&kit, 640., 16.).style.body_text_style();
        let preview = MarkdownView::preview(&kit, 640., 16.).style.body_text_style();
        for (style, sample, face) in [
            (TextStyle::new(16., 400.), "Files", expected),
            (compact, "Chat", expected),
            (preview, "Preview", include_bytes!("../../../assets/fonts/WarpnineSans-VF.ttf")),
            (preview, "日本語", include_bytes!("../../../assets/fonts/WarpnineMono-Regular.ttf")),
        ] {
            let layout = rt.core_mut().text.layout_rich(sample, &[], style, 1., None);
            let run = layout.lines().next().unwrap().glyph_runs().next().unwrap();
            assert!(run.font().blob.data() == face, "wrong face for {sample} after {prefix}");
        }
        let ed = rt.state.session.get_mut().active();
        assert_eq!(ed.buffer.text(), "東京===京都");
        assert_eq!(ed.buffer.head(), head);
        drop(rt);
        rt = open();
        assert_eq!((rt.state.font.jetbrains, rt.state.font.ligatures), (jetbrains, ligatures));
    }
}

#[test]
fn switching_tabs_restores_the_reading_mode_and_position() {
    let mut rt = editor(&"# 見出し\n\n本文\n\n".repeat(80));
    rt.state.session.get_mut().new_scratch();
    rt.state.session.get_mut().panes.select(0);
    rt.frame(0.2);
    rt.wheel_event(WheelEvent::new(0., -440.).at(120., 110.));
    rt.frame(0.2);
    let top = rt.state.session.get_mut().active().top;
    assert!(top > 0);
    rt.update(|s, tx| s.toggle(Panel::Preview, tx));
    rt.frame(0.2);
    for reading in [false, true] {
        rt.key(KeyEvent { key: Key::Tab, mods: rune::Mods::CTRL });
        rt.frame(0.2);
        assert_eq!(rt.find("preview").is_some(), reading);
        assert_eq!(rt.find("editor").is_some(), !reading);
    }
    rt.key(KeyEvent { key: Key::Escape, mods: rune::Mods::NONE });
    rt.frame(0.2);
    assert!(rt.find("editor").is_some());
    assert_eq!(rt.state.session.get_mut().active().top, top);
}

#[test]
fn preview_command_completes_and_toggles_the_same_pane_as_space_v() {
    let mut rt = editor("# Draft");
    for key in [Key::Escape, Key::Text(":toggle-pre".into()), Key::Tab] {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.2);
    }
    assert_eq!(rt.state.session.get_mut().active().cmd, "toggle-preview");
    assert!(rt.find("command-palette-option-toggle-preview").is_some());
    assert!(rt.find("preview").is_none());
    for (key, open) in [
        (Key::Enter, true),
        (Key::Text(" v".into()), false),
        (Key::Text(" v".into()), true),
        (Key::Text(":toggle-preview".into()), true),
        (Key::Enter, false),
    ] {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.2);
        assert_eq!(rt.find("preview").is_some(), open);
    }
    assert!(rt.state.session.get_mut().active().mode() == Mode::Normal);
}

#[test]
fn preview_navigation_scrolls_without_editing_until_escape() {
    let src = "Paragraph\n\n".repeat(100);
    let mut rt = editor(&src);
    let press = |rt: &mut Runtime<Workspace>, key, mods| {
        rt.key(KeyEvent { key, mods });
        for _ in 0..10 {
            rt.frame(0.05);
        }
    };
    let text = |rt: &mut Runtime<Workspace>, s: &str| {
        press(rt, Key::Text(s.into()), rune::Mods::NONE);
    };
    let offset = |rt: &Runtime<Workspace>| rt.scroll_offset_f64("preview").unwrap().1;
    press(&mut rt, Key::Escape, rune::Mods::NONE);
    text(&mut rt, " v");
    let elements = rt.elements();
    let preview = elements.iter().find(|e| e.key.as_deref() == Some("preview")).unwrap();
    let half = f64::from(preview.rect[3]) / 2.;
    text(&mut rt, "j");
    assert_eq!(offset(&rt), 48.);
    text(&mut rt, "k");
    assert_eq!(offset(&rt), 0.);
    press(&mut rt, Key::Command('d'), rune::Mods::CTRL);
    assert_eq!(offset(&rt), half);
    press(&mut rt, Key::Command('u'), rune::Mods::CTRL);
    assert_eq!(offset(&rt), 0.);
    press(&mut rt, Key::PageDown, rune::Mods::NONE);
    let page = offset(&rt);
    assert!(page > half);
    press(&mut rt, Key::Command('f'), rune::Mods::CTRL);
    assert_eq!(offset(&rt), 2. * page);
    press(&mut rt, Key::Command('b'), rune::Mods::CTRL);
    assert_eq!(offset(&rt), page);
    press(&mut rt, Key::PageUp, rune::Mods::NONE);
    assert_eq!(offset(&rt), 0.);
    text(&mut rt, "g");
    press(&mut rt, Key::Escape, rune::Mods::NONE);
    text(&mut rt, "e");
    assert_eq!(offset(&rt), 0.);
    text(&mut rt, "g");
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("g …")));
    text(&mut rt, "e");
    assert!(rt.find("section-99").is_some());
    assert!(rt.state.session.get_mut().active().top > 150);
    text(&mut rt, "gg");
    assert_eq!(offset(&rt), 0.);
    text(&mut rt, "ixdu");
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), src);
    press(&mut rt, Key::Escape, rune::Mods::NONE);
    assert!(rt.find("editor").is_some());
    text(&mut rt, "ggiX");
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), format!("X{src}"));
}

#[test]
fn preview_diagram_captures_input_until_escape_or_click() {
    let src = "```mermaid\nflowchart TD\nA --> B\n```";
    let mut rt = editor(src);
    rt.update(|s, tx| s.toggle(Panel::Preview, tx));
    rt.frame(0.2);
    for escape in [true, false] {
        rt.pointer_down(380., 80.);
        rt.pointer_up(380., 80.);
        rt.frame(0.2);
        assert!(rt.find("lightbox").is_some());
        rt.key(KeyEvent { key: Key::Text("x".into()), mods: rune::Mods::NONE });
        if escape {
            rt.key(KeyEvent { key: Key::Escape, mods: rune::Mods::NONE });
        } else {
            rt.pointer_down(50., 40.);
            rt.pointer_up(50., 40.);
        }
        rt.frame(0.2);
        assert!(rt.find("lightbox").is_none());
        assert!(rt.find("preview").is_some());
        let ed = rt.state.session.get_mut().active();
        assert_eq!(ed.buffer.text(), src);
        assert_eq!(ed.buffer.head(), 0);
    }
}

#[test]
fn preview_paints_browser_paper_without_the_opaque_rect_fast_path() {
    use rune::{color::Color, render::Kind};

    for (dark, rgb) in [(false, 0xffffff), (true, 0x0d1117)] {
        let dir = tempdir().unwrap();
        let file = dir.path().join("session.sqlite");
        let mut session = Session::restore(&file).unwrap();
        add_file(&mut session, dir.path());
        let mut rt = app(session, file, None).headless_runtime((1440., 900.), Env::new(dark, 1.));
        rt.frame(0.);
        rt.update(|s, tx| s.toggle(Panel::Preview, tx));
        rt.frame(0.2);
        let bounds = rt.presented("preview").unwrap().0;
        let bg = rt.instances().iter().rev().find(|i| i.rect == bounds).unwrap();
        let paper = Color::srgb(rgb).premul_srgb(1.);
        assert_eq!(bg.fill, paper);
        assert_eq!(bg.kind(), Some(Kind::Gradient));
        assert_eq!(bg.uv, paper);
    }
}

#[test]
fn embedded_preview_tracks_editor_zoom() {
    let mut rt = editor("# Heading\n\n本文\n\n```\ncode\n```");
    let ctrl = |c| KeyEvent { key: Key::Command(c), mods: rune::Mods::CTRL };
    rt.key(ctrl('='));
    rt.frame(0.2);
    rt.update(|s, tx| s.toggle(Panel::Preview, tx));
    for (key, size) in [(None, 18.), (Some('='), 20.), (Some('-'), 18.), (Some('0'), 16.)] {
        if let Some(c) = key {
            rt.key(ctrl(c));
        }
        rt.frame(0.2);
        let elements = rt.elements();
        for (text, expected, family, weight) in [
            ("本文", size, "Warpnine Mono", 400.),
            ("Heading", size * 2., "Warpnine Sans", 700.),
            ("code", size * 13. / 16., "Warpnine Mono", 400.),
        ] {
            let el = elements.iter().find(|e| e.text.as_deref() == Some(text)).unwrap();
            let style = el.text_style.as_ref().unwrap();
            assert_eq!(style.size, expected);
            assert_eq!(style.weight, weight, "{text}");
            assert_eq!(style.family.as_deref(), Some(family), "{text}");
        }
    }
}

#[test]
fn embedded_preview_updates_alerts_when_the_marker_changes() {
    let mut rt = editor("> [!NOTE]\n> Save your work.");
    rt.update(|s, tx| s.toggle(Panel::Preview, tx));
    rt.frame(0.2);
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Note")));
    rt.update(|s, tx| {
        s.session.get_mut().active().replace(4, 8, "WARNING");
        s.changed(tx);
    });
    rt.frame(0.2);
    assert_eq!(
        rt.state.session.get_mut().active().buffer.text(),
        "> [!WARNING]\n> Save your work."
    );
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Warning")));
    assert!(!rt.elements().iter().any(|e| e.text.as_deref() == Some("Note")));
}

#[test]
fn preview_protects_the_source_and_double_click_returns_to_the_rendered_character() {
    let src = "# 題\n\n最初の段落。\n\nあ**いう**えお";
    let mut rt = editor(src);
    rt.update(|s, tx| s.toggle(Panel::Preview, tx));
    rt.frame(0.2);
    rt.key(KeyEvent {
        key: Key::Text("dd".into()),
        mods: rune::Mods::NONE,
    });
    rt.ime(Ime::Commit("入力".into()));
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), src);
    let [x, y, _, _] = rt.presented("section-2").unwrap().0;
    for _ in 0..2 {
        rt.pointer_down(x + 50., y + 10.);
        rt.pointer_up(x + 50., y + 10.);
        rt.frame(0.05);
    }
    rt.frame(0.2);
    assert!(rt.find("editor").is_some());
    assert_eq!(rt.state.session.get_mut().active().buffer.head(), src.find('え').unwrap());
}

#[test]
fn space_v_toggles_the_embedded_preview_from_the_editor() {
    let mut rt = editor("# 見出し");
    rt.state.session.get_mut().active().set_mode(Mode::Normal);
    for open in [true, false] {
        for c in [" ", "v"] {
            rt.key(KeyEvent { key: Key::Text(c.into()), mods: rune::Mods::NONE });
            rt.frame(0.02);
        }
        assert_eq!(rt.find("preview").is_some(), open);
        rt.frame(0.3);
        let y = rt.find("status-bar").unwrap().1;
        for key in ["files", "toggle-outline", "native-preview", "toggle-terminal", "ed"] {
            let (x, button_y) = rt.find(key).unwrap();
            assert!((760. - view::PANEL_BUTTONS..760.).contains(&x), "{key} x={x}, open={open}");
            assert!((button_y - y).abs() <= 1., "{key} y={button_y}");
        }
        assert_eq!(rt.state.session.get_mut().active().buffer.text(), "# 見出し");
    }
}

#[test]
fn ctrl_backspace_toggles_history_but_deletes_a_word_in_the_prompt() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("session.sqlite");
    let mut session = Session::restore(&db).unwrap();
    add_file(&mut session, dir.path());
    session.active().set_mode(Mode::Normal);
    let mut rt = app(session, db, None).headless_runtime((1440., 900.), Env::new(true, 1.));
    rt.frame(0.);
    let backspace = || KeyEvent { key: Key::Backspace, mods: rune::Mods::CTRL };
    rt.key(backspace());
    rt.frame(0.2);
    assert!(rt.find("history-panel").is_some());
    assert!(rt.state.sidebar_focus == Some(SidebarFocus::History));
    rt.key(backspace());
    rt.frame(0.2);
    assert!(rt.find("history-panel").is_none() && rt.state.sidebar_focus.is_none());

    rt.key(KeyEvent {
        key: Key::Text(":open draft".into()),
        mods: rune::Mods::NONE,
    });
    rt.frame(0.2);
    assert_eq!(rt.state.session.get_mut().active().cmd, "open draft");
    rt.key(backspace());
    rt.frame(0.2);
    assert_eq!(rt.state.session.get_mut().active().cmd, "open ");
    assert!(!rt.state.panels.history);
}

#[test]
fn panel_shortcuts_leave_page_up_and_prompt_movement_alone() {
    let mut rt = editor(&"line\n".repeat(100));
    let ed = rt.state.session.get_mut().active();
    ed.set_mode(Mode::Normal);
    ed.set_external_selection(350..350);
    rt.frame(0.2);
    let ctrl = |c| KeyEvent { key: Key::Command(c), mods: rune::Mods::CTRL };
    rt.key(ctrl('b'));
    rt.frame(0.2);
    assert!(rt.state.session.get_mut().active().buffer.head() < 350);
    assert!(!rt.state.panels.files);
    rt.key(KeyEvent {
        key: Key::Text(":open abc".into()),
        mods: rune::Mods::NONE,
    });
    rt.frame(0.2);
    rt.key(ctrl('b'));
    rt.frame(0.2);
    assert_eq!(rt.state.session.get_mut().active().prompt_pos(), 7);
    rt.key(ctrl('e'));
    rt.frame(0.2);
    assert_eq!(rt.state.session.get_mut().active().prompt_pos(), 8);
    assert!(!rt.state.panels.ed);
}

#[test]
fn compact_editor_routes_input_to_the_focused_pane_and_panel() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("session.sqlite");
    let mut session = Session::restore(&file).unwrap();
    let draft = dir.path().join("empty.md");
    write(&draft, "").unwrap();
    session.add(Some(draft)).unwrap();
    session.active().set_mode(Mode::Insert);
    let mut rt = app(session, file, None)
        .headless_runtime((760., 420.), Env { system_dark: false, scale: 1. });
    rt.frame(0.);
    assert!(rt.find("preview").is_none());
    let status = rt.find("status-bar").unwrap();
    assert_eq!(status.1, 409.);
    assert!(status.0 < 380.);
    let rows = rt.state.session.get_mut().active().rows;
    assert_eq!(rows, 16);
    rt.key(KeyEvent {
        key: Key::Text("本文".into()),
        mods: rune::Mods::NONE,
    });
    for key in [Key::Escape, Key::Text(":vsplit".into()), Key::Enter] {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.02);
    }
    panel_key(&mut rt, 'e');
    rt.key(KeyEvent {
        key: Key::Text("draft".into()),
        mods: rune::Mods::NONE,
    });
    rt.frame(0.2);
    rt.key(KeyEvent { key: Key::Command('b'), mods: rune::Mods::CTRL });
    rt.frame(0.2);
    assert_eq!(rt.state.chat.prompt().unwrap().buffer.head(), 4);
    rt.key(KeyEvent { key: Key::Command('e'), mods: rune::Mods::CTRL });
    rt.frame(0.2);
    assert_eq!(rt.state.chat.prompt().unwrap().buffer.head(), 5);
    assert!(rt.find("pane-1").is_some());
    assert!(rt.find("prompt").is_some());
    assert_eq!(rt.find("status-bar"), Some(status));
    panel_key(&mut rt, 'E');
    assert!(rt.find("prompt").is_none());
    panel_key(&mut rt, 'b');
    assert!(rt.state.sidebar_focus.is_none());
    assert_eq!(rt.state.session.get_mut().active().cmd, "open-folder ");
    rt.key(KeyEvent { key: Key::Escape, mods: rune::Mods::NONE });
    rt.ime(Ime::Commit("dd".into()));
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), "本文\n");
}

#[test]
fn wheel_down_moves_the_viewport_toward_the_end_of_the_document() {
    let mut rt = editor(&"行\n".repeat(40));
    rt.wheel_event(WheelEvent::new(0., -22.).at(120., 110.));
    rt.frame(0.02);
    assert_eq!(rt.state.session.get_mut().active().top, 1);
    rt.wheel_event(WheelEvent::new(0., 22.).at(120., 110.));
    rt.frame(0.02);
    assert_eq!(rt.state.session.get_mut().active().top, 0);
    let mut notch = WheelEvent::new(0., -100.).at(120., 110.);
    notch.ticks = Some(-1.);
    rt.wheel_event(notch);
    rt.frame(0.02);
    assert_eq!(rt.state.session.get_mut().active().top, 3);
}

#[test]
fn editor_thumb_tracks_wrapped_rows_across_resize_and_drag() {
    let mut rt = editor(&"あ".repeat(480));
    let thumb = "editor-thumb-0";
    assert!(rt.find(thumb).is_none());
    rt.set_viewport((400., 420.), 1.);
    rt.frame(0.02);
    let (x, y) = rt.find(thumb).unwrap();
    let (_, middle) = rt.find("editor-scroll-0").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_move(x, middle);
    rt.frame(0.02);
    let halfway = rt.state.session.get_mut().active().top;
    assert!(halfway > 0);
    rt.pointer_move(x, 420.);
    rt.pointer_up(x, 420.);
    rt.frame(0.02);
    let ed = rt.state.session.get_mut().active();
    let bottom = ed.buffer.layout(ed.wrap_cols).last_row() + 2 - ed.rows;
    assert_eq!(ed.top, bottom);
    assert!(bottom.abs_diff(2 * halfway) <= 1);
    assert!(rt.find(thumb).unwrap().1 > middle);
    rt.set_viewport((760., 420.), 1.);
    rt.frame(0.02);
    assert!(rt.find(thumb).is_none());
    assert_eq!(rt.state.session.get_mut().active().top, 0);
}

pub(super) fn editor(text: &str) -> Runtime<Workspace> {
    let mut session = Session::default();
    session.new_scratch();
    session.active().replace(0, 0, text);
    session.active().set_external_selection(0..0);
    let mut rt = app(session, PathBuf::new(), None)
        .headless_runtime((760., 420.), Env { system_dark: false, scale: 1. });
    rt.frame(0.);
    rt
}

#[test]
fn select_all_paints_long_runs_and_newlines_without_the_opaque_rect_fast_path() {
    let text = "## 優先して見直したい点\n\n短文\n終";
    let mut rt = editor(text);
    for key in [Key::Escape, Key::Text("%".into())] {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.1);
    }
    let session = rt.state.session.get_mut();
    assert_eq!(session.active().external_selection(), 0..text.len());
    let bg = rune::Color::srgb(session.appearance.theme(false)["ui.selection.primary"].bg.unwrap());
    let mut backgrounds = rt
        .instances()
        .iter()
        .filter(|i| i.fill == bg.premul(1.) || i.fill == bg.premul_srgb(1.));
    let heading = backgrounds.next().unwrap();
    let newline = backgrounds.next().unwrap();
    let blank = backgrounds.next().unwrap();
    assert_eq!(heading.rect[2], 23. * newline.rect[2]);
    assert_eq!(heading.rect[0] + heading.rect[2], newline.rect[0]);
    assert_eq!(blank.rect[1], heading.rect[1] + heading.rect[3]);
    for i in [heading, newline, blank] {
        assert_eq!(i.kind(), Some(rune::render::Kind::Gradient));
        assert_eq!(i.fill, i.uv);
    }
}

#[test]
fn diagram_round_trips_labels_and_refuses_to_overwrite_manual_edits() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("diagram.md");
    write(&path, "# 図\r\n\r\n本文\r\n").unwrap();
    let db = dir.path().join("session.sqlite");
    let session = Session::open_locked(&db, vec![path], |_| {}).unwrap();
    let mut rt = app(session, db, None).headless_runtime((900., 520.), Env::new(false, 1.));
    rt.frame(0.);
    let key = |rt: &mut Runtime<Workspace>, key| {
        rt.key(KeyEvent {
            key,
            mods: rune::Mods::NONE,
        });
        rt.frame(0.1);
    };
    let open = |rt: &mut Runtime<Workspace>| {
        key(rt, Key::Escape);
        key(rt, Key::Text(":edit-diagram".into()));
        key(rt, Key::Enter);
    };
    let click = |rt: &mut Runtime<Workspace>, x, y| {
        rt.pointer_down(x, y);
        rt.frame(0.02);
        rt.pointer_up(x, y);
        rt.frame(0.1);
    };
    open(&mut rt);
    rt.set_chrome_insets(rune::ChromeInsets::new(76., 0., 34.));
    rt.frame(0.02);
    assert!(rt.find("Select").unwrap().0 >= 76.);
    #[cfg(target_os = "macos")]
    assert!(!crate::macos_ime::CAPTURE_JIS.get());
    click(&mut rt, 95., 120.);
    #[cfg(target_os = "macos")]
    assert!(crate::macos_ime::CAPTURE_JIS.get());
    assert_eq!(rt.window_ime_area(), None);
    rt.ime(Ime::Commit("ignored".into()));
    // The AppKit monitor sends Kana and Eisuu as F14 and F13.
    key(&mut rt, Key::Function(14));
    key(&mut rt, Key::Text("toukyou ".into()));
    assert!(rt.find("ime-candidates").is_some());
    key(&mut rt, Key::Escape);
    key(&mut rt, Key::Text(" ".into()));
    key(&mut rt, Key::Enter);
    key(&mut rt, Key::Function(13));
    key(&mut rt, Key::Enter);
    // Windows delivers physical mode keys to the focused text area.
    ime_key(&mut rt, PhysicalKeyCode::Lang1);
    key(&mut rt, Key::Text("a".into()));
    ime_key(&mut rt, PhysicalKeyCode::Lang2);
    key(&mut rt, Key::Text("a".into()));
    key(&mut rt, Key::Escape);
    choose(&mut rt, "Box");
    click(&mut rt, 410., 120.);
    key(&mut rt, Key::Text("DB".into()));
    key(&mut rt, Key::Escape);
    choose(&mut rt, "Connect");
    click(&mut rt, 120., 150.);
    click(&mut rt, 425., 150.);
    // Offset a straight connector, then move just the first vertical segment.
    let drag = |rt: &mut Runtime<Workspace>, handle, dx, dy| {
        let (x, y) = rt.find(handle).unwrap();
        rt.pointer_down(x, y);
        rt.frame(0.02);
        rt.pointer_move(x + dx, y + dy);
        rt.frame(0.02);
        rt.pointer_up(x + dx, y + dy);
        rt.frame(0.1);
    };
    drag(&mut rt, "bend-0", 0., 90.);
    choose(&mut rt, "Line style-trigger");
    choose(&mut rt, "Line style-Rounded");
    for corner in ["╭", "╮", "╰", "╯"] {
        assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some(corner)));
    }
    let (left, top) = rt.find("bend-1").unwrap();
    let right = rt.find("bend-3").unwrap();
    drag(&mut rt, "bend-1", 32., 10.);
    let moved = rt.find("bend-1").unwrap();
    assert!(moved.0 > left && moved.1 == top);
    assert_eq!(rt.find("bend-3"), Some(right));
    drag(&mut rt, "bend-1", 650., 0.);
    assert_eq!(rt.find("bend-1"), Some(moved));
    key(&mut rt, Key::Text("r".into()));
    assert!(rt.find("bend-0").is_some() && rt.find("bend-1").is_none());
    choose(&mut rt, "Start-trigger");
    choose(&mut rt, "Start-Diamond");
    choose(&mut rt, "End-trigger");
    key(&mut rt, Key::Escape);
    choose(&mut rt, "Edit text");
    key(&mut rt, Key::Text("SQL".into()));
    choose(&mut rt, "Apply");
    let source = rt
        .state
        .session
        .get_mut()
        .active()
        .buffer
        .text()
        .to_string();
    assert!(
        source.starts_with("# 図\r\n```text\r\n┌──────┐"),
        "{source:?}"
    );
    assert!(source.contains("│ 東京 │") && source.contains("│ あa  │"));
    assert!(source.contains("│◇") && source.contains("─ SQL ─") && source.contains("▶│ DB │"));
    assert!(source.ends_with("```\r\n\r\n本文\r\n"));
    key(&mut rt, Key::Text("u".into()));
    assert_eq!(
        rt.state.session.get_mut().active().buffer.text(),
        "# 図\r\n\r\n本文\r\n"
    );
    key(&mut rt, Key::Text("U".into()));
    let ed = rt.state.session.get_mut().active();
    let pos = source.find("SQL").unwrap();
    ed.set_external_selection(0..0);
    let mark = format!("diagram-mark-0-{}", source.find("```text").unwrap());
    let deadline = Instant::now() + Duration::from_secs(5);
    while rt.find(&mark).is_none() {
        assert!(Instant::now() < deadline);
        sleep(Duration::from_millis(5));
        rt.frame(0.05);
    }
    choose(&mut rt, &mark);
    // Move only the arrow from the left side of DB to its top, then undo.
    let [ax, ay, cw, ch] = rt.elements().iter().find(|e| e.text.as_deref() == Some("▶")).unwrap().rect;
    rt.pointer_down(ax + cw / 2., ay + ch / 2.);
    rt.frame(0.02);
    rt.pointer_move(ax + 3.5 * cw, ay - 1.5 * ch);
    rt.frame(0.02);
    rt.pointer_up(ax + 3.5 * cw, ay - 1.5 * ch);
    rt.frame(0.1);
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("▼")));
    choose(&mut rt, "Undo");
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("▶")));
    // Place an obstacle directly on the connector, then check the rerouted source.
    choose(&mut rt, "Box");
    click(&mut rt, 235., 120.);
    key(&mut rt, Key::Text("Cache".into()));
    choose(&mut rt, "Apply");
    let routed = rt.state.session.get_mut().active().buffer.text();
    assert!(routed.contains("│ Cache │") && routed.contains(" SQL "), "{routed}");
    assert!(routed.contains("│◇") && routed.contains("▶│ DB │"), "{routed}");
    key(&mut rt, Key::Text("u".into()));
    rt.state.session.get_mut().active().set_external_selection(pos..pos);
    open(&mut rt);
    click(&mut rt, 120., 150.);
    let corner = |rt: &Runtime<Workspace>| {
        rt.elements().iter().find(|e| e.text.as_deref() == Some("┘")).unwrap().rect
    };
    let [x, y, w, h] = corner(&rt);
    rt.pointer_down(x + w / 2., y + h / 2.);
    rt.frame(0.02);
    rt.pointer_move(x + 3.5 * w, y + 2.5 * h);
    rt.frame(0.02);
    rt.pointer_up(x + 3.5 * w, y + 2.5 * h);
    rt.frame(0.1);
    let resized = corner(&rt);
    assert_eq!(resized, [x + 3. * w, y + 2. * h, w, h]);
    choose(&mut rt, "Undo");
    assert_eq!(corner(&rt), [x, y, w, h]);
    choose(&mut rt, "Redo");
    // A second text can move from the border to the canvas without moving the body.
    key(&mut rt, Key::Text("t".into()));
    click(&mut rt, x - 4.5 * w, y - 2.5 * h);
    key(&mut rt, Key::Text("Web".into()));
    key(&mut rt, Key::Escape);
    choose(&mut rt, "Apply");
    let ed = rt.state.session.get_mut().active();
    let body = ed.buffer.text();
    assert!(body.contains("┌─ Web ───┐") && body.contains("│ 東京    │"), "{body}");
    let at = body.find("Web").unwrap();
    ed.set_external_selection(at..at);
    open(&mut rt);
    rt.pointer_down(x - 3.5 * w, y - 2.5 * h);
    rt.frame(0.02);
    rt.pointer_move(x - 3.5 * w, y + 5.5 * h);
    rt.frame(0.02);
    rt.pointer_up(x - 3.5 * w, y + 5.5 * h);
    rt.frame(0.1);
    choose(&mut rt, "Apply");
    let ed = rt.state.session.get_mut().active();
    let body = ed.buffer.text();
    assert!(body.contains("┌─────────┐") && body.contains("\r\n   Web\r\n"), "{body}");
    assert!(ed.buffer.text().contains("│ 東京    │"));
    let at = ed.buffer.text().find("東京").unwrap();
    ed.set_external_selection(at..at);
    open(&mut rt);
    assert_eq!(corner(&rt), resized);
    click(&mut rt, 120., 150.);
    choose(&mut rt, "Edit text");
    key(&mut rt, Key::Text("12345678".into()));
    assert!(corner(&rt)[0] > resized[0]);
    for _ in 0..8 {
        key(&mut rt, Key::Backspace);
    }
    assert_eq!(corner(&rt), resized);
    choose(&mut rt, "Cancel");
    key(&mut rt, Key::Text("u".into()));
    key(&mut rt, Key::Text("u".into()));
    let ed = rt.state.session.get_mut().active();
    assert_eq!(ed.buffer.text(), source);
    ed.apply_manuscript_edits(&[(pos..pos + 3, "API".into())]);
    open(&mut rt);
    assert!(rt.find("diagram-canvas").is_none());
    assert!(rt.find(&mark).is_none());
    assert_eq!(
        rt.state.session.get_mut().active().buffer.text(),
        source.replace("SQL", "API")
    );
}

#[test]
fn window_blur_keeps_unconfirmed_japanese_when_disk_changes() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("note.md");
    write(&path, "").unwrap();
    let db = dir.path().join("session.sqlite");
    let mut session = Session::open_locked(&db, vec![path.clone()], |_| {}).unwrap();
    session.active().set_mode(Mode::Insert);
    let mut rt = app(session, db, None).headless_runtime((900., 520.), Env::new(true, 1.));
    rt.frame(0.);
    rt.window_focus(true);
    let session = rt.state.session.get_mut();
    for key in [K::F(2), K::Char('t'), K::Char('o')] {
        session.japanese_key(key, Mods::NONE);
    }
    assert!(session.active().has_japanese_preedit());
    write(&path, "external").unwrap();
    rt.window_focus(false);
    rt.window_focus(true);
    assert!(rt.state.session.get_mut().active().has_japanese_preedit());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "external");
}

#[test]
fn leaving_a_document_saves_only_that_file_and_respects_external_edits() {
    use std::fs::read_to_string;

    let dir = tempdir().unwrap();
    let first = dir.path().join("first.txt");
    let second = dir.path().join("second.txt");
    let mut session = Session::default();
    for path in [&first, &second] {
        write(path, "original").unwrap();
        session.add(Some(path.clone())).unwrap();
        session.active().apply_format("edited");
        session.active().set_mode(Mode::Normal);
    }
    let mut rt = app(session, dir.path().join("session.sqlite"), None)
        .headless_runtime((1100., 720.), Env::new(false, 1.));
    rt.frame(0.1);
    assert!(rt.state.session.get_mut().active().buffer.is_dirty());
    for key in [Key::Text(":select-tab 1".into()), Key::Enter] {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.1);
    }
    assert_eq!(rt.state.session.borrow().panes.active(), 0);
    assert_eq!(read_to_string(&second).unwrap(), "edited\n");
    assert_eq!(read_to_string(&first).unwrap(), "original");
    panel_key(&mut rt, 'e');
    assert!(rt.state.chat_focused);
    assert_eq!(read_to_string(&first).unwrap(), "edited\n");
    panel_key(&mut rt, 'e');
    rt.state.session.get_mut().active().apply_format("local");
    write(&first, "external").unwrap();
    panel_key(&mut rt, 'e');
    assert_eq!(read_to_string(&first).unwrap(), "external");
    assert!(rt.state.session.get_mut().active().buffer.is_dirty());
}

#[test]
fn moving_tabs_preserves_panes_and_changes_the_cycle_order() {
    let mut rt = editor("one");
    let session = rt.state.session.get_mut();
    session.active().set_mode(Mode::Normal);
    for text in ["two", "three"] {
        session.new_scratch();
        session.active().replace(0, 0, text);
        session.active().set_mode(Mode::Normal);
    }
    session.run_workspace(WorkspaceCommand::Vsplit);
    session.panes.select(1);
    rt.frame(0.2);
    for arg in ["1", "0", "4"] {
        for key in [Key::Text(format!(":move-tab {arg}")), Key::Enter] {
            rt.key(KeyEvent { key, mods: rune::Mods::NONE });
            rt.frame(0.2);
        }
        let session = rt.state.session.borrow();
        assert_eq!(rt.state.tab_order.displayed(&session), [1, 0, 2]);
        assert_eq!(session.panes.tabs(), &[2, 1]);
        assert_eq!(session.panes.active(), 1);
        assert_eq!(
            session.tabs.iter().map(|e| e.buffer.text()).collect::<Vec<_>>(),
            ["one", "two", "three"]
        );
    }
    assert!(rt.find("t-1").unwrap().0 < rt.find("t-0").unwrap().0);
    let (x, y) = rt.find("t-1").unwrap();
    for (dy, tab) in [(-22., 0), (22., 1), (22., 2), (-22., 1)] {
        rt.wheel_event(WheelEvent::new(0., dy).at(x, y));
        rt.frame(0.2);
        assert_eq!(rt.state.session.borrow().panes.tabs(), &[2, tab]);
    }
    for (keys, tab) in [
        ("gn", 0),
        ("gp", 1),
        ("gp", 2),
        ("gn", 1),
        ("3gn", 1),
        ("2gn", 2),
        ("2gp", 1),
        ("4gn", 0),
        (":goto-previous-buffer", 1),
        (":goto-next-buffer", 0),
        ("gp", 1),
    ] {
        rt.key(KeyEvent {
            key: Key::Text(keys.into()),
            mods: rune::Mods::NONE,
        });
        if keys.starts_with(':') {
            rt.key(KeyEvent { key: Key::Enter, mods: rune::Mods::NONE });
        }
        rt.frame(0.2);
        assert_eq!(rt.state.session.borrow().panes.tabs(), &[2, tab], "{keys}");
    }
    let (x, y) = rt.find("t-0").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.2);
    assert_eq!(rt.state.session.borrow().panes.tabs(), &[2, 0]);
    let mut mods = rune::Mods::NONE;
    mods.logo = cfg!(target_os = "macos");
    mods.ctrl = !mods.logo;
    rt.key(KeyEvent { key: Key::Command('1'), mods });
    rt.frame(0.2);
    assert_eq!(rt.state.session.borrow().panes.tabs(), &[2, 1]);
    let (x, y) = rt.find("t-2").unwrap();
    let (dest, _) = rt.find("t-0").unwrap();
    rt.pointer_down(x, y);
    rt.frame(0.02);
    rt.pointer_move(dest, y);
    rt.frame(0.02);
    rt.pointer_up(dest, y);
    rt.frame(0.2);
    let session = rt.state.session.borrow();
    assert_eq!(rt.state.tab_order.displayed(&session), [1, 2, 0]);
    assert_eq!(session.panes.tabs(), &[2, 1]);
    assert_eq!(session.panes.active(), 1);
}

#[test]
fn window_prefix_takes_priority_over_paste_and_zoom() {
    use untitled_app::editor::panes::{Axis, Panes};

    let mut rt = editor("draft");
    rt.key(KeyEvent { key: Key::Escape, mods: rune::Mods::NONE });
    rt.frame(0.2);
    for c in ['w', 'v', 'w', '+'] {
        rt.key(KeyEvent {
            key: Key::Command(c),
            mods: rune::Mods {
                ctrl: true,
                cmd: !cfg!(target_os = "macos"),
                ..rune::Mods::NONE
            },
        });
        rt.frame(0.2);
        if c == 'w' {
            assert!(rt.state.session.get_mut().active().pending() == Pending::Window);
        }
    }
    let session = rt.state.session.get_mut();
    assert!(matches!(session.panes, Panes::Split { axis: Axis::Vertical, .. }));
    assert_eq!(session.panes.ratio(), 0.45);
    assert_eq!(session.zoom_steps, 0);
    assert!(session.active().pending() == Pending::None);
}

#[test]
fn file_picker_shortcuts_take_priority_over_save_and_paste() {
    use untitled_app::editor::panes::{Axis, Panes};

    let dir = temp_project().unwrap();
    write(dir.path().join("paper.md"), "preview text").unwrap();
    let ctrl = |key| KeyEvent {
        key: Key::Command(key),
        mods: rune::Mods {
            ctrl: true,
            cmd: !cfg!(target_os = "macos"),
            ..rune::Mods::NONE
        },
    };
    for (key, axis) in [('s', Axis::Horizontal), ('v', Axis::Vertical)] {
        let source = dir.path().join(format!("source-{key}.md"));
        let mut rt = editor("unsaved");
        let ed = rt.state.session.get_mut().active();
        ed.path = source.clone();
        ed.start_picker(false).unwrap();
        rt.frame(0.);
        rt.key(KeyEvent { key: Key::Text("p".into()), mods: rune::Mods::NONE });
        rt.frame(0.);
        assert_eq!(rt.state.session.get_mut().active().cmd, "p");
        rt.key(ctrl('p'));
        rt.frame(0.);
        assert_eq!(
            rt.state.session.get_mut().active().picker_page().unwrap().preview,
            ["preview text"]
        );
        rt.key(ctrl('t'));
        rt.frame(0.);
        assert!(
            rt.state
                .session
                .get_mut()
                .active()
                .picker_page()
                .unwrap()
                .preview
                .is_empty()
        );
        assert!(!source.exists());
        rt.key(ctrl(key));
        rt.frame(0.);
        let session = rt.state.session.get_mut();
        assert!(matches!(session.panes, Panes::Split { axis: a, .. } if a == axis));
        assert_eq!(session.active().buffer.text(), "preview text");
        assert_eq!(std::fs::read_to_string(&source).unwrap(), "unsaved\n");
    }
}

#[test]
fn explorer_file_keys_edit_the_selected_file_path() {
    let dir = temp_project().unwrap();
    create_dir(dir.path().join("chapters")).unwrap();
    let draft = dir.path().join("draft.md");
    write(&draft, "Chapter one\n").unwrap();
    let mut rt = editor("");
    focus_explorer(&mut rt, dir.path());
    let press = |rt: &mut Runtime<Workspace>, key| {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.1);
    };
    press(&mut rt, Key::Up);
    press(&mut rt, Key::Text("r".into()));
    assert!(rt.state.sidebar_focus == Some(SidebarFocus::Files));
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Text("r".into()));
    press(&mut rt, Key::Text("-2".into()));
    assert_eq!(rt.state.session.get_mut().active().cmd, "rename-file draft-2.md");
    press(&mut rt, Key::Escape);
    panel_key(&mut rt, 'b');
    press(&mut rt, Key::Text("m".into()));
    press(&mut rt, Key::Text("chapters/".into()));
    assert_eq!(rt.state.session.get_mut().active().cmd, "move-file chapters/draft.md");
    assert!(draft.exists());
    press(&mut rt, Key::Enter);
    assert!(!draft.exists());
    assert!(dir.path().join("chapters/draft.md").is_file());
}

#[test]
fn explorer_file_menu_targets_clicked_entry_and_waits_for_enter() {
    let dir = temp_project().unwrap();
    let folder = dir.path().join("chapters");
    create_dir(&folder).unwrap();
    let draft = dir.path().join("draft.md");
    write(&draft, "Chapter one\n").unwrap();
    let mut rt = editor("");
    focus_explorer(&mut rt, dir.path());
    rt.update(|s, tx| {
        s.session.get_mut().new_scratch();
        s.session.get_mut().active().replace(0, 0, "Notes\n");
        s.changed(tx);
    });
    rt.frame(0.2);
    let press = |rt: &mut Runtime<Workspace>, key| {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.2);
    };
    let (_, y) = rt.find("\"chapters\"").unwrap();
    right_click(&mut rt, 88., y);
    assert!(rt.find("Rename…").is_none());
    assert!(rt.find("Copy Relative Path").is_some());
    assert!(rt.find("Reveal in File Manager").is_some());
    choose(&mut rt, "Save Scratch As…");
    assert_eq!(rt.state.session.get_mut().active().cmd, "w chapters/");
    press(&mut rt, Key::Text("notes.md".into()));
    press(&mut rt, Key::Enter);
    assert_eq!(std::fs::read_to_string(folder.join("notes.md")).unwrap(), "Notes\n");

    let (_, y) = rt.find("\"draft.md\"").unwrap();
    right_click(&mut rt, 88., y);
    for label in
        ["New File…", "Rename…", "Copy Link", "Copy Absolute Path", "Reveal in File Manager"]
    {
        assert!(rt.find(label).is_some(), "{label}");
    }
    assert!(rt.find("Save Scratch As…").is_none());
    choose(&mut rt, "Copy Relative Path");
    assert_eq!(rt.state.session.get_mut().active().path, folder.join("notes.md"));
    right_click(&mut rt, 88., y);
    choose(&mut rt, "Move…");
    assert_eq!(rt.state.session.get_mut().active().cmd, "move-file draft.md");
    press(&mut rt, Key::Text("chapters/".into()));
    assert!(draft.exists());
    press(&mut rt, Key::Enter);
    assert!(!draft.exists());
    assert_eq!(rt.state.session.get_mut().active().path, folder.join("draft.md"));
    assert!(rt.find("\"draft.md\"").is_none());
    let (_, y) = rt.find("\"chapters\"/\"draft.md\"").unwrap();
    right_click(&mut rt, 88., y);
    choose(&mut rt, "Rename…");
    press(&mut rt, Key::Text("-2".into()));
    assert_eq!(rt.state.session.get_mut().active().cmd, "rename-file chapters/draft-2.md");
    press(&mut rt, Key::Escape);
    assert!(folder.join("draft.md").exists());
    right_click(&mut rt, 90., 260.);
    assert!(rt.find("Copy Relative Path").is_none());
    choose(&mut rt, "New File…");
    assert_eq!(rt.state.session.get_mut().active().cmd, "new-file ");
    press(&mut rt, Key::Text("intro.md".into()));
    press(&mut rt, Key::Enter);
    assert!(dir.path().join("intro.md").is_file());
}

#[test]
fn explorer_requires_a_project_and_stays_visible_for_project_scratch() {
    let dir = tempdir().unwrap();
    let mut rt = editor("# 新規\n");
    panel_key(&mut rt, 'o');
    assert!(rt.find("files-tree").is_none() && rt.find("outline").is_some());
    rt.key(KeyEvent { key: Key::Escape, mods: rune::Mods::NONE });
    for i in 0..40 {
        write(dir.path().join(format!("{i:02}.md")), "note").unwrap();
    }
    let path = dir.path().join("z.md");
    for key in [Key::Escape, Key::Text(format!(":w {}", path.display())), Key::Enter] {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.2);
    }
    assert!(path.is_file(), "{}", rt.state.session.get_mut().active().msg);
    rt.frame(0.2);
    assert!(rt.find("files-tree").is_none());
    rt.update(|s, tx| {
        s.session.get_mut().open_folder(dir.path()).unwrap();
        s.changed(tx);
    });
    rt.frame(0.2);
    assert!(rt.find("files-outline").is_some());
    let (_, y) = rt.find("\"z.md\"").unwrap();
    assert!((50.0..240.0).contains(&y), "active file at {y}");
    rt.update(|s, tx| {
        s.session.get_mut().new_scratch();
        s.changed(tx);
    });
    rt.frame(0.2);
    assert!(rt.find("files-tree").is_some());
    rt.key(KeyEvent { key: Key::Tab, mods: rune::Mods::CTRL });
    rt.frame(0.2);
    rt.frame(0.2);
    assert!(rt.find("\"z.md\"").is_some() && rt.find("outline").is_some());
}

#[test]
fn files_returns_from_a_leaf_to_its_folder() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join("drafts");
    create_dir(&folder).unwrap();
    write(folder.join("note.md"), "draft").unwrap();
    let root = dir.path().join("root.md");
    write(&root, "root").unwrap();
    let mut rt = editor("");
    rt.state.session.get_mut().add(Some(root)).unwrap();
    focus_explorer(&mut rt, dir.path());
    let mut press = |key| {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.1);
        rt.elements().iter().any(|e| e.text.as_deref() == Some("note.md"))
    };
    press(Key::Up);
    assert!(press(Key::Text("l".into())));
    press(Key::Text("j".into()));
    assert!(!press(Key::Text("h".into())));
    assert!(press(Key::Enter));
    press(Key::Down);
    assert!(!press(Key::Left));
    assert!(rt.state.sidebar_focus == Some(SidebarFocus::Files));
}

#[test]
fn files_reveals_keyboard_selection_and_previews_the_same_virtual_row() {
    let dir = tempdir().unwrap();
    write(dir.path().join("00.bin"), b"\0").unwrap();
    for i in 1..=80 {
        write(dir.path().join(format!("{i:02}.md")), format!("note {i}")).unwrap();
    }
    let mut rt = editor("");
    rt.state
        .session
        .get_mut()
        .add(Some(dir.path().join("01.md")))
        .unwrap();
    focus_explorer(&mut rt, dir.path());
    rt.frame(0.1);
    assert!(rt.find("files-tree").is_some());
    assert!(rt.find("\"30.md\"").is_none_or(|(_, y)| y > 420.));
    assert!(rt.find("\"01.md\"").is_some());
    for _ in 1..30 {
        rt.key(KeyEvent { key: Key::Down, mods: rune::Mods::NONE });
        rt.frame(0.02);
    }
    rt.frame(0.3);
    let (_, y) = rt.find("\"30.md\"").unwrap();
    assert!((51.0..398.0).contains(&y));
    rt.key(KeyEvent { key: Key::Text("p".into()), mods: rune::Mods::NONE });
    rt.frame(0.1);
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("note 30")));
}

#[test]
fn palette_filters_before_tab_and_waits_for_enter_to_run() {
    let mut rt = editor("one two");
    let dir = tempdir().unwrap();
    add_file(rt.state.session.get_mut(), dir.path());
    rt.update(|s, tx| s.changed(tx));
    panel_key(&mut rt, 'b');
    for key in [Key::Escape, Key::Text(":toggle".into())] {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.2);
    }
    assert_eq!(rt.state.session.get_mut().active().cmd, "toggle");
    let option = "command-palette-option-toggle-file-browser";
    let height = rt.presented(option).unwrap().0[3];
    rt.update(|s, tx| {
        s.zoom(2);
        s.changed(tx);
    });
    rt.frame(0.2);
    assert!(rt.presented(option).unwrap().0[3] > height);
    rt.key(KeyEvent { key: Key::Down, mods: rune::Mods::NONE });
    rt.frame(0.2);
    assert_eq!(rt.state.session.get_mut().active().cmd, "toggle-file-browser");
    assert!(rt.find("files-tree").is_none());
    rt.key(KeyEvent { key: Key::Enter, mods: rune::Mods::NONE });
    rt.frame(0.2);
    assert!(rt.find("files-tree").is_some());
}

pub(super) fn finish_search(rt: &mut Runtime<Workspace>) {
    rt.frame(0.1);
    let deadline = Instant::now() + Duration::from_secs(5);
    let session = rt.state.session.get_mut();
    while session.project_search_running() {
        assert!(Instant::now() < deadline, "search did not finish");
        session.poll_project_search();
        sleep(Duration::from_millis(10));
    }
    rt.update(|s, tx| s.changed(tx));
    rt.frame(0.1);
}

#[test]
fn global_search_replaces_explorer_and_navigates_without_opening_on_single_click() {
    let dir = tempdir().unwrap();
    let mut rt = editor("");
    rt.update(|s, tx| {
        add_file(s.session.get_mut(), dir.path());
        s.panels.files = true;
        s.panels.reset();
        s.changed(tx);
    });
    write(dir.path().join("notes.md"), "# 猫\nother\n**猫**").unwrap();
    rt.frame(0.2);
    assert!(rt.find("files-tree").is_some());
    for key in [Key::Escape, Key::Text(" /".into())] {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
    }
    rt.frame(0.1);
    assert!(rt.find("files-tree").is_none());
    assert!(rt.find("picker").is_none());
    assert!(rt.find("search-input").unwrap().0 < rt.find("editor").unwrap().0);
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.text.as_deref() == Some("Type text to search"))
    );
    let (x, y) = rt.find("search-filter").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.1);
    assert_eq!(
        untitled_presentation::search_filter(rt.state.session.get_mut().active().search_filter()),
        "Files"
    );
    rt.key(KeyEvent {
        key: Key::Text("猫".into()),
        mods: rune::Mods::NONE,
    });
    finish_search(&mut rt);
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("2 matches")));
    let (x, y) = rt.find("search-hit-1").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    finish_search(&mut rt);
    assert_eq!(rt.state.session.get_mut().active().search_preview().unwrap().2, 3);
    let width = |key: &str| {
        rt.elements()
            .iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap()
            .rect[2]
    };
    assert!((width("file-overlay") - width("editor") * 0.7).abs() <= 1.);
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.text.as_deref() == Some("# 猫\nother\n**猫**"))
    );
    for visible in [false, true] {
        rt.key(KeyEvent { key: Key::Text("p".into()), mods: rune::Mods::NONE });
        rt.frame(0.1);
        assert_eq!(rt.find("file-overlay").is_some(), visible);
        assert_eq!(rt.state.session.get_mut().active().cmd, "猫");
    }
    rt.key(KeyEvent {
        key: Key::Command('t'),
        mods: rune::Mods { ctrl: true, ..rune::Mods::NONE },
    });
    rt.frame(0.1);
    assert!(rt.find("file-overlay").is_none());
    rt.key(KeyEvent { key: Key::Up, mods: rune::Mods::NONE });
    rt.frame(0.1);
    assert_eq!(rt.state.session.get_mut().active().picker_page().unwrap().selected, 0);
    rt.key(KeyEvent { key: Key::Enter, mods: rune::Mods::NONE });
    rt.frame(0.1);
    assert!(rt.state.session.get_mut().active().path.ends_with("notes.md"));
    assert!(rt.find("files-tree").is_some());
    rt.key(KeyEvent {
        key: Key::Text(" /".into()),
        mods: rune::Mods::NONE,
    });
    finish_search(&mut rt);
    let ed = rt.state.session.get_mut().active();
    assert_eq!(untitled_presentation::search_filter(ed.search_filter()), "Files");
    assert_eq!(ed.cmd, "猫");
    assert_eq!(ed.picker_page().unwrap().count, 2);
    for key in [Key::Right, Key::Text("p".into())] {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
    }
    rt.frame(0.1);
    assert_eq!(rt.state.session.get_mut().active().cmd, "猫p");
    rt.key(KeyEvent { key: Key::Escape, mods: rune::Mods::NONE });
    rt.frame(0.1);
    assert!(rt.find("global-search").is_none());
}

#[test]
fn picker_click_uses_the_filtered_page_instead_of_the_visible_row_number() {
    let mut rt = editor("# Skip\n");
    let session = rt.state.session.get_mut();
    for i in 0..10 {
        session.new_scratch();
        session.active().replace(0, 0, &format!("# Note {i}"));
    }
    for key in [Key::Escape, Key::Text(" b".into()), Key::Home, Key::PageDown] {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.2);
    }
    let (x, y) = rt.find("picker-option-9").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.2);
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), "# Note 8");
    assert!(rt.find("picker-option-9").is_none());
}

#[test]
fn key_help_waits_once_and_leaves_the_editor_in_control() {
    let mut rt = editor("one two");
    let start = SystemTime::now();
    rt.set_wall_time(start);
    let press = |rt: &mut Runtime<Workspace>, key| {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.02);
    };
    press(&mut rt, Key::Escape);
    press(&mut rt, Key::Text("m".into()));
    assert!(rt.find("key-hints").is_none());
    rt.set_wall_time(start + Duration::from_millis(200));
    rt.frame(0.2);
    let (x, y) = rt.find("key-hints").unwrap();
    let (cx, cy) = rt.find("hint-caret").unwrap();
    assert!(x > cx && x < cx + 150. && y > cy && y < cy + 120.);
    press(&mut rt, Key::Text("i".into()));
    for key in ["w", "W", "Closest surround"] {
        assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some(key)));
    }
    press(&mut rt, Key::Text("w".into()));
    assert_eq!(rt.state.session.get_mut().active().external_selection(), 0..3);
    assert!(rt.find("key-hints").is_none());
    press(&mut rt, Key::Text(" ".into()));
    press(&mut rt, Key::Escape);
    rt.set_wall_time(start + Duration::from_secs(1));
    rt.frame(0.8);
    assert!(rt.find("key-hints").is_none());
}

#[test]
fn pointer_selects_word_line_and_backwards_through_wide_characters() {
    let mut rt = editor("one two\nあいうえ\n");
    let y = rt.find("tabs").unwrap().1 * 2. + 11.;
    for expected in [5..5, 4..7, 0..8] {
        rt.pointer_down(98., y);
        rt.pointer_up(98., y);
        rt.frame(0.02);
        assert_eq!(rt.state.session.get_mut().active().external_selection(), expected);
    }
    rt.pointer_down(94., y + 22.);
    rt.pointer_move(51., y + 22.);
    rt.pointer_up(51., y + 22.);
    rt.frame(0.02);
    assert_eq!(rt.state.session.get_mut().active().external_selection(), 8..17);
}

#[test]
fn releasing_outside_the_document_does_not_toggle_a_task() {
    let mut rt = editor("- [ ] task\n");
    let y = rt.find("tabs").unwrap().1 * 2. + 11.;
    rt.pointer_down(80., y);
    rt.pointer_up(80., 415.);
    rt.frame(0.02);
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), "- [ ] task\n");
    rt.pointer_down(77., y + 6.);
    rt.pointer_up(77., y + 6.);
    rt.frame(0.02);
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), "- [x] task\n");
}

#[test]
fn system_ime_cannot_replace_the_selection() {
    let mut rt = editor("abcd");
    rt.state.session.get_mut().active().set_external_selection(1..3);
    assert_eq!(rt.window_ime_area(), None);
    rt.ime(Ime::Preedit("東京".into(), Some((0, 6)), Default::default()));
    rt.frame(0.02);
    rt.ime(Ime::Commit("東京".into()));
    rt.frame(0.02);
    let ed = rt.state.session.get_mut().active();
    assert_eq!(ed.buffer.text(), "abcd");
    assert_eq!(ed.external_selection(), 1..3);
}

#[cfg(test)]
pub(crate) fn right_click(rt: &mut Runtime<Workspace>, x: f32, y: f32) {
    rt.button_down(x, y, PointerButton::Secondary);
    rt.frame(0.02);
    rt.button_up(x, y, PointerButton::Secondary);
    rt.frame(0.2);
}

#[cfg(test)]
pub(crate) fn choose(rt: &mut Runtime<Workspace>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing {key}"));
    rt.pointer_down(x, y);
    rt.frame(0.02);
    rt.pointer_up(x, y);
    rt.frame(0.2);
}

#[test]
fn space_r_quotes_into_ed_without_sending_or_changing_the_selection() {
    let dir = tempdir().unwrap();
    let mut rt = editor("前\n京都の朝\n雨の夜\n後");
    rt.state.file = dir.path().join("session.sqlite");
    let selection = "前\n".len().."前\n京都の朝\n雨の夜".len();
    let ed = rt.state.session.get_mut().active();
    ed.set_mode(Mode::Normal);
    ed.set_external_selection(selection.clone());
    for key in [" ", "r"] {
        rt.key(KeyEvent { key: Key::Text(key.into()), mods: rune::Mods::NONE });
        rt.frame(0.2);
    }
    assert!(rt.state.chat_focused);
    assert_eq!(rt.state.chat.prompt().unwrap().buffer.text(), "> 京都の朝\n> 雨の夜\n");
    assert_eq!(rt.state.session.get_mut().active().external_selection(), selection);
    assert!(rt.state.reviews.get_mut().is_empty());
    assert!(GuiCommand::lookup("review").is_none());
    rt.key(KeyEvent { key: Key::Escape, mods: rune::Mods::NONE });
    rt.frame(0.2);
    for key in [Key::Escape, Key::Text(":quote".into()), Key::Enter] {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.2);
    }
    assert_eq!(rt.state.chat.prompt().unwrap().buffer.text(), "> 京都の朝\n> 雨の夜\n".repeat(2));
}

#[test]
fn context_menu_quotes_the_selection_and_targets_the_clicked_task() {
    let dir = tempdir().unwrap();
    let mut rt = editor("京都の朝\n\n- [ ] Walk");
    rt.state.file = dir.path().join("session.sqlite");
    rt.state.session.get_mut().active().set_external_selection(0..12);
    rt.frame(0.02);
    right_click(&mut rt, 72., TITLE_HEIGHT + 11.);
    assert!(rt.find("Review Selection").is_none());
    choose(&mut rt, "Quote in Ed");
    assert_eq!(rt.state.chat.prompt().unwrap().buffer.text(), "> 京都の朝\n");
    right_click(&mut rt, 79., TITLE_HEIGHT + 55.);
    assert!(rt.find("Quote in Ed").is_none());
    choose(&mut rt, "Toggle Task");
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), "京都の朝\n\n- [x] Walk");
    let y = TITLE_HEIGHT + 55.;
    rt.pointer_down(79., y);
    rt.pointer_up(79., y);
    rt.frame(0.2);
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), "京都の朝\n\n- [ ] Walk");
    rt.pointer_down(79., y);
    rt.pointer_move(125., y);
    rt.pointer_up(125., y);
    rt.frame(0.2);
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), "京都の朝\n\n- [ ] Walk");
}

#[test]
fn tab_context_menu_targets_the_clicked_project_file_or_scratch() {
    let dir = temp_project().unwrap();
    let draft = dir.path().join("draft.md");
    write(&draft, "Draft").unwrap();
    let mut rt = editor("");
    rt.update(|s, tx| {
        let session = s.session.get_mut();
        session.open_folder(dir.path()).unwrap();
        session.add(Some(draft.clone())).unwrap();
        session.new_scratch();
        s.changed(tx);
    });
    rt.frame(0.2);
    let (x, y) = rt.find("t-0").unwrap();
    right_click(&mut rt, x, y);
    assert!(rt.find("New File…").is_none());
    assert!(rt.find("Copy Absolute Path").is_some());
    assert!(rt.find("Copy Relative Path").is_some());
    assert!(rt.find("Move…").is_some());
    choose(&mut rt, "Rename…");
    assert_eq!(rt.state.session.get_mut().active().path, draft);
    assert_eq!(rt.state.session.get_mut().active().cmd, "rename-file draft.md");
    rt.key(KeyEvent { key: Key::Escape, mods: rune::Mods::NONE });
    rt.frame(0.2);
    let (x, y) = rt.find("t-1").unwrap();
    right_click(&mut rt, x, y);
    assert!(rt.find("Rename…").is_none());
    choose(&mut rt, "Save Scratch As…");
    assert_eq!(rt.state.session.get_mut().active().cmd, "w ");
    assert!(rt.state.session.get_mut().active().path.as_os_str().is_empty());
}

#[test]
fn tab_titles_ignore_editor_font_and_zoom() {
    let mut rt = editor("");
    let check = |rt: &Runtime<Workspace>| {
        let elements = rt.elements();
        for label in ["label", "label-rest"] {
            let el = elements.iter().find(|e| e.key.as_deref() == Some(label)).unwrap();
            let style = el.text_style.as_ref().unwrap();
            assert_eq!(style.size, 11.);
            assert_eq!(style.family.as_deref(), Some("Warpnine Sans"));
        }
        elements
            .iter()
            .find(|e| e.key.as_deref() == Some("t-0"))
            .unwrap()
            .rect
    };
    let initial = check(&rt);
    rt.key(KeyEvent { key: Key::Command('='), mods: rune::Mods::CTRL });
    rt.frame(0.2);
    assert_eq!(rt.state.session.get_mut().zoom_steps, 1);
    assert_eq!(check(&rt), initial);
    for key in [Key::Escape, Key::Text(":toggle-font".into()), Key::Enter] {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.02);
    }
    assert!(rt.state.font.jetbrains);
    assert_eq!(check(&rt), initial);
}

#[test]
fn tab_context_menu_splits_a_background_tab_and_confirms_dirty_closes() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("session.sqlite");
    let mut session = Session::restore(&file).unwrap();
    session.new_scratch();
    session.new_scratch();
    session.active().replace(0, 0, "unsaved");
    let mut rt = app(session, file, None)
        .headless_runtime((760., 420.), Env { system_dark: false, scale: 1. });
    rt.frame(0.02);
    let (x, y) = rt.find("t-0").unwrap();
    right_click(&mut rt, x, y);
    assert!(rt.find("Copy Absolute Path").is_none());
    choose(&mut rt, "Split Right");
    assert_eq!(rt.state.session.get_mut().panes.tabs(), &[1, 0]);
    right_click(&mut rt, x, y);
    choose(&mut rt, "Close Others");
    assert!(matches!(rt.state.editor_menu, Some(context::Menu::ConfirmClose(_))));
    rt.key(KeyEvent { key: Key::Escape, mods: rune::Mods::NONE });
    rt.frame(0.2);
    assert!(rt.state.editor_menu.is_none());
    assert_eq!(rt.state.session.get_mut().tabs[1].buffer.text(), "unsaved");
    for (name, count) in [("close-other-tabs", 1), ("close-all-tabs", 2)] {
        for key in [Key::Escape, Key::Text(format!(":{name}")), Key::Enter] {
            rt.key(KeyEvent { key, mods: rune::Mods::NONE });
            rt.frame(0.2);
        }
        let Some(context::Menu::ConfirmClose(ids)) = &rt.state.editor_menu else { panic!() };
        assert_eq!(ids.len(), count);
        rt.key(KeyEvent { key: Key::Escape, mods: rune::Mods::NONE });
        rt.frame(0.2);
        assert_eq!(rt.state.session.get_mut().tabs[1].buffer.text(), "unsaved");
    }
}

#[test]
fn precise_wheels_accumulate_separately_for_tabs_and_zoom() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("session.sqlite");
    let mut session = Session::restore(&file).unwrap();
    session.new_scratch();
    session.active().replace(0, 0, "abc");
    session.new_scratch();
    let mut rt = app(session, file, None)
        .headless_runtime((760., 420.), Env { system_dark: false, scale: 1. });
    rt.frame(0.02);
    let (x, y) = rt.find("t-0").unwrap();
    for step in [0, 1] {
        rt.wheel_event(WheelEvent::new(0., 11.).at(x, y).precise(true));
        rt.frame(0.02);
        assert_eq!(rt.state.session.get_mut().panes.active(), 1 - step);
        let mut zoom = WheelEvent::new(0., 11.).at(120., 110.).precise(true);
        zoom.mods.ctrl = true;
        rt.wheel_event(zoom);
        rt.frame(0.02);
        assert_eq!(rt.state.session.get_mut().zoom_steps, step as i8);
    }
    let (x, y) = rt.find("t-0").unwrap();
    rt.button_down(x, y, PointerButton::Middle);
    rt.frame(0.02);
    rt.button_up(x, y, PointerButton::Middle);
    rt.frame(0.02);
    assert_eq!(
        rt.state.session.get_mut().tabs.len(),
        1,
        "{}",
        rt.state.session.get_mut().active().msg
    );
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), "");
}

#[test]
fn linked_replacements_follow_their_own_lines_but_share_one_decision() {
    let original = "雨\n山\n雪\n海";
    for action in ["accept", "decline"] {
        let mut rt = editor(original);
        rt.update(|s, tx| {
            let ed = s.session.get_mut().active();
            ed.set_mode(Mode::Normal);
            let change = ChangeSet {
                reason: "予報を更新".into(),
                edits: vec![(0..3, "晴れ".into()), (8..11, "曇り".into())],
            };
            let review = Review::proposal(&mut ed.buffer, vec![change], (1, 0));
            s.reviews.get_mut().insert(ed.buffer.document_id().clone(), review);
            s.changed(tx);
        });
        rt.frame(0.2);
        for (row, after) in [(0, "晴れ"), (2, "曇り")] {
            let [_, y, _, line] = rt.presented(&format!("text-0-{row}")).unwrap().0;
            let next = rt.presented(&format!("text-0-{}", row + 1)).unwrap().0[1];
            let elements = rt.elements();
            let diff = elements.iter().find(|e| e.text.as_deref() == Some(after)).unwrap();
            assert!(y + line <= diff.rect[1] && diff.rect[1] + diff.rect[3] <= next);
        }
        let (x, y) = rt.find(action).unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.2);
        let expected = if action == "accept" { "晴れ\n山\n曇り\n海" } else { original };
        assert_eq!(rt.state.session.get_mut().active().buffer.text(), expected);
        assert!(rt.find("floating-review").is_none());
    }
}

#[test]
fn linked_diffs_stay_with_their_paragraphs_across_viewports() {
    let middle = "会場は市立図書館です。\n\n".repeat(20);
    let original = format!("雨\n\n{middle}雪\n\n以上");
    let last = original.find('雪').unwrap();
    let mut rt = editor(&original);
    rt.update(|s, tx| {
        let ed = s.session.get_mut().active();
        ed.set_mode(Mode::Normal);
        let change = ChangeSet {
            reason: "予報を更新".into(),
            edits: vec![(0..3, "晴れ".into()), (last..last + 3, "曇り".into())],
        };
        let review = Review::proposal(&mut ed.buffer, vec![change], (1, 0));
        s.reviews.get_mut().insert(ed.buffer.document_id().clone(), review);
        s.changed(tx);
    });
    for (row, expected) in [(0, Some("晴れ")), (22, None), (42, Some("曇り")), (0, Some("晴れ"))]
    {
        let at = original.split_inclusive('\n').take(row).map(str::len).sum::<usize>();
        rt.update(|s, tx| {
            s.session.get_mut().active().set_external_selection(at..at);
            s.changed(tx);
        });
        rt.frame(0.3);
        let [_, y, _, line] = rt.presented(&format!("text-0-{row}")).unwrap().0;
        let elements = rt.elements();
        for after in ["晴れ", "曇り"] {
            let diff = elements.iter().find(|e| e.text.as_deref() == Some(after));
            assert_eq!(diff.is_some(), expected == Some(after), "row {row}");
            if let Some(diff) = diff {
                assert!((y + line..y + 2. * line).contains(&diff.rect[1]));
            }
        }
        assert_eq!(rt.find("floating-review").is_some(), row == 0);
    }
    let (x, y) = rt.find("accept").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.2);
    assert_eq!(
        rt.state.session.get_mut().active().buffer.text(),
        format!("晴れ\n\n{middle}曇り\n\n以上")
    );
}

#[test]
fn editor_expands_wrapped_diffs_and_scrolls_overflow_without_moving_the_draft() {
    let diff = "ed-diff-Some(0)-0";
    for repeats in [1, 8] {
        let mut rt = editor("メールが届きます。\n次の行\n");
        rt.update(|s, tx| {
            let ed = s.session.get_mut().active();
            ed.set_mode(Mode::Normal);
            let end = ed.buffer.text().find('\n').unwrap();
            let after = "登録したメールアドレスに確認用のリンクが届きます。リンクを開いて登録を完了してください。\nメールが届かない場合は迷惑メールフォルダーを確認してください。";
            let change = ChangeSet {
                reason: "確認用のリンクを開く目的を補いました。\n受信できない場合の手順も追記しました。".repeat(repeats),
                edits: vec![(0..end, after.repeat(repeats))],
            };
            let review = Review::proposal(&mut ed.buffer, vec![change], (1, 0));
            s.reviews.get_mut().insert(ed.buffer.document_id().clone(), review);
            s.changed(tx);
        });
        rt.frame(0.3);
        let content = rt.presented("source-changes").unwrap().0[3];
        let viewport = rt.presented(diff).unwrap().0[3];
        if repeats == 1 {
            assert!(content <= viewport);
            continue;
        }
        assert!(content > viewport);
        let card = rt.presented("floating-review").unwrap().0;
        for key in [diff, "proposal-reason"] {
            let (x, y) = rt.find(key).unwrap();
            rt.pointer_move(x, y);
            rt.wheel_event(WheelEvent::new(0., -2000.).at(x, y));
            rt.frame(0.3);
            assert!(rt.scroll_offset_f64(key).unwrap().1 > 0.);
            assert_eq!(rt.presented("floating-review").unwrap().0, card);
        }
        assert_eq!(rt.scroll_offset_f64(diff).unwrap().1, f64::from(content - viewport));
    }
}

#[test]
fn editor_reason_scrolls_only_beyond_five_visual_lines() {
    let mut heights = Vec::new();
    for (reason, scrolls) in [
        ("一\n二\n三\n四".to_owned(), false),
        ("一\n二\n三\n四\n五".to_owned(), false),
        ("一\n二\n三\n四\n五\n六".to_owned(), true),
        ("折り返し".repeat(60), true),
    ] {
        let mut rt = editor("雨");
        rt.update(|s, tx| {
            let ed = s.session.get_mut().active();
            ed.set_mode(Mode::Normal);
            let change = ChangeSet { reason, edits: vec![(0..3, "晴れ".into())] };
            let review = Review::proposal(&mut ed.buffer, vec![change], (1, 0));
            s.reviews.get_mut().insert(ed.buffer.document_id().clone(), review);
            s.changed(tx);
        });
        rt.frame(0.2);
        heights.push(rt.presented("floating-review").unwrap().0[3]);
        let (x, y) = rt.find("proposal-reason").unwrap();
        rt.pointer_move(x, y);
        rt.wheel_event(WheelEvent::new(0., -500.).at(x, y));
        rt.frame(0.2);
        let offset = rt.scroll_offset_f64("proposal-reason").unwrap_or_default().1;
        assert_eq!(offset > 0., scrolls);
    }
    assert!(heights[0] < heights[1]);
    assert_eq!(heights[1], heights[2]);
    assert_eq!(heights[1], heights[3]);
}

#[test]
fn proposal_text_matches_the_manuscript_across_zoom_changes() {
    let before = "答えが無い項目は、一覧で返す。";
    let after = "答えがない項目は、一覧で返す。";
    let mut rt = editor(&format!("\n回答の形式\n{before}"));
    rt.update(|s, tx| {
        let ed = s.session.get_mut().active();
        ed.set_mode(Mode::Normal);
        let end = ed.buffer.text().len();
        let change = ChangeSet {
            reason: "表記を統一".into(),
            edits: vec![(end - before.len()..end, after.into())],
        };
        let review = Review::proposal(&mut ed.buffer, vec![change], (1, 0));
        s.reviews.get_mut().insert(ed.buffer.document_id().clone(), review);
        s.changed(tx);
    });
    for (key, size) in [('0', 16.), ('=', 18.), ('-', 16.), ('-', 14.), ('0', 16.)] {
        rt.key(KeyEvent { key: Key::Command(key), mods: rune::Mods::CTRL });
        rt.frame(0.2);
        let elements = rt.elements();
        let label = |value: &str| {
            elements
                .iter()
                .rev()
                .find(|e| e.text.as_deref() == Some(value))
                .unwrap()
        };
        let body = label("回答の形式");
        assert_eq!(body.text_style.as_ref().unwrap().size, size);
        let diff = label(after);
        let [_, y, _, line] = rt.presented("text-0-2").unwrap().0;
        let mut expected = body.text_style.clone().unwrap();
        expected.line_height = line;
        assert_eq!(diff.text_style, Some(expected));
        assert_eq!(diff.text_color, body.text_color);
        assert_eq!(diff.rect[0], body.rect[0]);
        let [left, top, _, height] = rt.presented("source-changes").unwrap().0;
        assert_eq!((top, height), (y + line, line));
        assert!(
            !elements
                .iter()
                .any(|e| e.rect[1] >= top && e.text.as_deref() == Some(before))
        );
        assert!(
            elements
                .iter()
                .any(|e| e.rect == [left, y, review::DIFF_BORDER, line])
        );
        let [card_left, card, _, height] = rt.presented("floating-review").unwrap().0;
        assert_eq!(card_left, left);
        assert!(body.rect[1] + body.rect[3] <= card);
        assert!(card + height <= y && y + line <= top);
    }
}

#[test]
fn editor_shows_a_multiline_deletion_only_in_the_manuscript() {
    let original = "前文\n削除\n対象\n後文";
    let mut rt = editor(original);
    rt.update(|s, tx| {
        let ed = s.session.get_mut().active();
        ed.set_mode(Mode::Normal);
        let start = original.find('削').unwrap();
        ed.set_external_selection(start..start);
        let change = ChangeSet {
            reason: "重複を削除".into(),
            edits: vec![(start..original.find('後').unwrap(), String::new())],
        };
        let review = Review::proposal(&mut ed.buffer, vec![change], (1, 0));
        s.reviews.get_mut().insert(ed.buffer.document_id().clone(), review);
        s.changed(tx);
    });
    rt.frame(0.2);
    assert!(rt.find("source-changes").is_none());
    let (_, first) = rt.find("text-0-1").unwrap();
    let (_, last) = rt.find("text-0-2").unwrap();
    let (_, card) = rt.find("floating-review").unwrap();
    let (_, next) = rt.find("text-0-3").unwrap();
    assert!(card < first && first < last && last < next);
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), original);
    let (x, y) = rt.find("accept").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.2);
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), "前文\n後文");
}

#[test]
fn proposal_shortcuts_navigate_and_decide_in_both_central_modes() {
    for (reading, named) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut rt = editor("雨\n\n雪");
        rt.update(|s, tx| {
            let ed = s.session.get_mut().active();
            ed.set_mode(Mode::Normal);
            ed.reading = reading;
            let changes = [0..3, 5..8].map(|range| ChangeSet {
                reason: "予報".into(),
                edits: vec![(range, "晴れ".into())],
            });
            let review = Review::proposal(&mut ed.buffer, changes.into(), (1, 0));
            s.reviews.get_mut().insert(ed.buffer.document_id().clone(), review);
            s.changed(tx);
        });
        rt.frame(0.2);
        for (key, name, physical, text) in [
            ('n', "goto-next-finding", PhysicalKeyCode::KeyN, "n"),
            ('p', "goto-previous-finding", PhysicalKeyCode::KeyP, "π"),
            ('a', "accept-finding", PhysicalKeyCode::KeyA, "å"),
            ('d', "decline-finding", PhysicalKeyCode::KeyD, "∂"),
        ] {
            if named {
                for key in [Key::Text(format!(":{name}")), Key::Enter] {
                    rt.key(KeyEvent { key, mods: rune::Mods::NONE });
                }
            } else if cfg!(target_os = "macos") {
                rt.key_with(
                    KeyEvent { key: Key::Text(text.into()), mods: rune::Mods::ALT },
                    physical,
                    Some(key),
                );
            } else {
                rt.key(KeyEvent { key: Key::Command(key), mods: rune::Mods::ALT });
            }
            rt.frame(0.2);
            assert_eq!(rt.find("preview").is_some(), reading);
        }
        assert_eq!(rt.state.session.get_mut().active().buffer.text(), "晴れ\n\n雪");
        assert!(rt.find("accept").is_none());
    }
}

#[test]
fn preview_reveals_offscreen_proposals_when_navigating() {
    let src = format!("冒頭\n\n{}末尾", "段落\n\n".repeat(150));
    let mut rt = editor(&src);
    rt.update(|s, tx| {
        s.toggle(Panel::Preview, tx);
        let ed = s.session.get_mut().active();
        let changes = [src.len() - 6..src.len(), 0..6].map(|range| ChangeSet {
            reason: "修正".into(),
            edits: vec![(range, "更新".into())],
        });
        let review = Review::proposal(&mut ed.buffer, changes.into(), (1, 0));
        s.reviews.get_mut().insert(ed.buffer.document_id().clone(), review);
        s.changed(tx);
    });
    for expected in ["末尾更新", "冒頭更新"] {
        for _ in 0..4 {
            rt.frame(0.2);
        }
        assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some(expected)), "{expected}");
        let (x, y) = rt.find("next").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
    }
}

#[test]
fn preview_uses_rendered_blocks_but_never_hides_a_link_target_edit() {
    let src = "| 状態 |\n| --- |\n| 完了 |\n\n```mermaid\nflowchart TD\nA --> B\n```\n\n詳細は[こちら](old.md)";
    let mut rt = editor(src);
    rt.update(|s, tx| {
        s.toggle(Panel::Preview, tx);
        let ed = s.session.get_mut().active();
        let edit = |word: &str, after: &str| {
            let at = src.find(word).unwrap();
            (at..at + word.len(), after.to_owned())
        };
        let changes = vec![
            ChangeSet {
                reason: "表".into(),
                edits: vec![edit("完了", "未完了")],
            },
            ChangeSet {
                reason: "図".into(),
                edits: vec![edit("A --> B", "A --> C")],
            },
            ChangeSet {
                reason: "参照".into(),
                edits: vec![edit("詳細", "仕様"), edit("old.md", "new.md")],
            },
        ];
        let review = Review::proposal(&mut ed.buffer, changes, (1, 0));
        s.reviews.get_mut().insert(ed.buffer.document_id().clone(), review);
        s.changed(tx);
    });
    for (name, rich) in [("table", true), ("diagram", true), ("link", false)] {
        rt.frame(0.2);
        assert!(rt.find("bottom-resize").is_none(), "{name}");
        assert_eq!(rt.presented("source-changes").is_some(), !rich, "{name}");
        assert_eq!(rt.presented("after-change").is_some(), rich, "{name}");
        rt.key(KeyEvent { key: Key::Text("d".into()), mods: rune::Mods::ALT });
    }
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), src);
}

#[test]
fn preview_reviews_linked_changes_without_editing_until_accepted() {
    let src = "# 天気\n\n朝は雨、夜は雪。\n\n```txt\n雨\n```\n\n末尾";
    let mut rt = editor(src);
    let edit = |word: &str, after: &str| {
        let at = src.find(word).unwrap();
        (at..at + word.len(), after.to_owned())
    };
    rt.update(|s, tx| {
        s.toggle(Panel::Preview, tx);
        let ed = s.session.get_mut().active();
        let review = Review::proposal(
            &mut ed.buffer,
            vec![
                ChangeSet {
                    reason: "予報".into(),
                    edits: vec![edit("雨", "晴れ"), edit("雪", "曇り")],
                },
                ChangeSet {
                    reason: "例".into(),
                    edits: vec![edit("txt\n雨", "txt\n晴れ")],
                },
                ChangeSet {
                    reason: "強調".into(),
                    edits: vec![edit("末尾", "**末尾**")],
                },
            ],
            (1, 0),
        );
        s.reviews.get_mut().insert(ed.buffer.document_id().clone(), review);
        s.changed(tx);
    });
    rt.frame(0.2);
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.text.as_deref() == Some("朝は雨晴れ、夜は雪曇り。"))
    );
    assert!(rt.find("proposal-reason").is_some());
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), src);
    let click = |rt: &mut Runtime<Workspace>, key| {
        let (x, y) = rt.find(key).unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.2);
    };
    click(&mut rt, "accept");
    let expected = src.replace("朝は雨、夜は雪", "朝は晴れ、夜は曇り");
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), expected);
    assert!(rt.find("before-change").is_some() && rt.find("after-change").is_some());
    click(&mut rt, "decline");
    assert!(rt.find("source-changes").is_some());
    assert!(rt.find("proposal-reason").is_some());
    click(&mut rt, "decline");
    assert!(rt.find("preview").is_some() && rt.find("accept").is_none());
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), expected);
}

#[test]
fn editor_keeps_proposal_below_wrapped_text_and_maps_clicks_past_the_card() {
    let src = format!("{}雪\n次の行", "朝は雨".repeat(18));
    let mut rt = editor(&src);
    rt.update(|s, tx| {
        let ed = s.session.get_mut().active();
        ed.set_mode(Mode::Normal);
        let changes = [6..9, src.find('雪').unwrap()..src.find('雪').unwrap() + 3].map(|range| {
            let reason = if range.start == 6 {
                "朝の予報が更新されました。\n雨が降る時間帯は夜に変わりました。".repeat(3)
            } else {
                "予報".into()
            };
            ChangeSet { reason, edits: vec![(range, "晴れ".into())] }
        });
        let review = Review::proposal(&mut ed.buffer, changes.into(), (1, 0));
        s.reviews.get_mut().insert(ed.buffer.document_id().clone(), review);
        s.changed(tx);
    });
    rt.frame(0.2);
    assert!(rt.find("bottom-resize").is_none());
    let [_, first, _, _] = rt.presented("text-0-0").unwrap().0;
    let (_, wrapped) = rt.find("text-0-1").unwrap();
    let (_, change) = rt.find("source-changes").unwrap();
    let [_, card, _, height] = rt.presented("floating-review").unwrap().0;
    let (_, next) = rt.find("text-0-2").unwrap();
    assert!(card + height <= first && first < wrapped && wrapped < change && change < next);
    rt.pointer_down(15., next);
    rt.pointer_up(15., next);
    rt.frame(0.2);
    assert_eq!(rt.state.session.get_mut().active().buffer.head(), src.find('次').unwrap());
    rt.key(KeyEvent { key: Key::Text("a".into()), mods: rune::Mods::ALT });
    rt.frame(0.2);
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), src);
    let (x, y) = rt.find("next").unwrap();
    rt.pointer_move(x, y);
    rt.frame(0.2);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.2);
    assert_eq!(rt.state.session.get_mut().active().buffer.head(), src.find('雪').unwrap());
    assert!(rt.presented("floating-review").unwrap().0[3] < height);
    assert!(rt.state.session.get_mut().active().mode() == Mode::Normal);
    rt.key(KeyEvent { key: Key::Text("a".into()), mods: rune::Mods::ALT });
    rt.frame(0.2);
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), src.replace('雪', "晴れ"));
    rt.key(KeyEvent { key: Key::Text("d".into()), mods: rune::Mods::ALT });
    rt.frame(0.2);
    assert!(rt.find("floating-review").is_none());
}

#[test]
fn review_buttons_navigate_and_apply_only_the_selected_edit() {
    use untitled_review::{Finding, Graphemes};
    let mut rt = editor("朝は雨、夜は雪");
    let ed = rt.state.session.get_mut().active();
    let src = ed.buffer.text().to_owned();
    let boundaries = Graphemes::new(&src);
    let changes = [6..9, 18..21].map(|range| {
        let range = boundaries.exact(range).unwrap();
        Finding {
            range: range.clone(),
            reason: "天気".into(),
            fix: Some((range, "晴れ".into())),
        }
    });
    let mut review = Review::start(&mut ed.buffer);
    review.finish(&mut ed.buffer, &src, Ok(changes.into()));
    let id = ed.buffer.document_id().clone();
    rt.state.reviews.get_mut().insert(id, review);
    rt.state.changed(&mut Tx::default());
    rt.frame(0.02);
    assert!(rt.find("bottom-resize").is_none());
    assert!(rt.find("floating-review").is_some());
    for key in ["next", "accept", "prev", "decline"] {
        let (x, y) = rt.find(key).unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.02);
    }
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), "朝は雨、夜は晴れ");
    assert!(rt.find("floating-review").is_none());
}

#[test]
fn lint_marks_both_paragraphs_but_only_offers_a_fix_for_the_second() {
    use untitled_review::{Finding, Graphemes};
    let src = "雪\n\n雨";
    let mut rt = editor(src);
    let ed = rt.state.session.get_mut().active();
    ed.set_mode(Mode::Normal);
    let mut review = Review::start(&mut ed.buffer);
    let boundaries = Graphemes::new(src);
    let findings = [0..3, 5..8].map(|bytes| {
        let range = boundaries.exact(bytes.clone()).unwrap();
        Finding {
            fix: (bytes.start == 5).then(|| (range.clone(), "晴れ".into())),
            range,
            reason: "天気".into(),
        }
    });
    review.finish(&mut ed.buffer, src, Ok(findings.into()));
    rt.state
        .reviews
        .get_mut()
        .insert(ed.buffer.document_id().clone(), review);
    rt.state.changed(&mut Tx::default());
    rt.frame(0.2);
    assert!(rt.find("accept").is_none());
    assert!(rt.find("source-changes").is_none());
    rt.update(|s, tx| s.toggle(Panel::Preview, tx));
    rt.frame(0.2);
    assert!(rt.find("review-mark-0").is_some());
    assert!(rt.find("review-mark-1").is_some());
    assert_eq!(
        rt.elements()
            .iter()
            .filter(|e| e.text.as_deref() == Some("天気"))
            .count(),
        1
    );
    for (key, can_accept) in [("a", false), ("d", true), ("a", false)] {
        rt.key(KeyEvent { key: Key::Text(key.into()), mods: rune::Mods::ALT });
        rt.frame(0.2);
        assert_eq!(rt.find("accept").is_some(), can_accept);
    }
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), "雪\n\n晴れ");
    assert!(rt.find("floating-review").is_none());
}

#[test]
fn lint_without_findings_can_be_closed_in_place() {
    for (result, message) in
        [(Ok(vec![]), "No lint findings in this buffer."), (Err("Offline".into()), "Offline")]
    {
        let mut rt = editor("雪");
        let ed = rt.state.session.get_mut().active();
        let mut review = Review::start(&mut ed.buffer);
        review.finish(&mut ed.buffer, "雪", result);
        rt.state
            .reviews
            .get_mut()
            .insert(ed.buffer.document_id().clone(), review);
        rt.update(super::Workspace::changed);
        rt.frame(0.2);
        assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some(message)));
        let (x, y) = rt.find("close-review").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.2);
        assert!(rt.find("floating-review").is_none());
    }
}

#[test]
fn resizing_editor_panes_keeps_the_second_pane_hit_target() {
    use untitled_app::editor::named::WorkspaceCommand::{Hsplit, Vsplit};
    for command in [Vsplit, Hsplit] {
        let mut rt = editor("- [ ] Walk\n");
        rt.state.session.get_mut().run_workspace(command);
        rt.frame(0.02);
        let (x, y) = rt.find("editor-resize").unwrap();
        let (dx, dy) = if command == Vsplit { (100., 0.) } else { (0., 50.) };
        rt.pointer_down(x, y);
        rt.pointer_move(x + dx, y + dy);
        rt.pointer_up(x + dx, y + dy);
        rt.frame(0.02);
        let (new_x, new_y) = rt.find("editor-resize").unwrap();
        assert!((new_x - x - dx).abs() < 1. && (new_y - y - dy).abs() < 1.);
        let (left, top) = if command == Vsplit { (new_x, TITLE_HEIGHT) } else { (0., new_y) };
        right_click(&mut rt, left + 79., top + 11.);
        choose(&mut rt, "Toggle Task");
        assert_eq!(rt.state.session.get_mut().active().buffer.text(), "- [x] Walk\n");
    }
}

#[test]
fn file_splitter_tracks_window_distance_across_redraws() {
    let mut rt = editor("abc");
    let dir = tempdir().unwrap();
    add_file(rt.state.session.get_mut(), dir.path());
    rt.update(|s, tx| s.changed(tx));
    rt.frame(0.02);
    let (x, y) = rt.find("sidebar-resize").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_move(x - 30., y);
    rt.frame(0.02);
    rt.pointer_move(x - 80., y);
    rt.pointer_up(x - 80., y);
    rt.frame(0.02);
    assert!((rt.find("sidebar-resize").unwrap().0 - (x - 80.)).abs() < 1.);
    rt.set_viewport((1040., 420.), 1.);
    rt.frame(0.02);
    assert_eq!(rt.find("sidebar-resize").unwrap().0, x - 80.);

    let select = |rt: &mut Runtime<Workspace>, key: &str| {
        let (x, y) = rt.find(key).unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.02);
    };
    select(&mut rt, "native-preview");
    let preview = rt.presented("preview").unwrap().0;
    select(&mut rt, "files");
    assert!(rt.find("sidebar-resize").is_none());
    assert!(rt.find("preview").is_some());
    select(&mut rt, "files");
    assert_eq!(rt.find("sidebar-resize").unwrap().0, x - 80.);
    assert_eq!(rt.presented("preview").unwrap().0, preview);
}

#[cfg(test)]
fn ime_key(rt: &mut Runtime<Workspace>, key: PhysicalKeyCode) {
    rt.physical_input(PhysicalInput::Key {
        key,
        mods: rune::Mods::NONE,
        pressed: true,
        repeat: false,
        text: None,
        consumed_mods: rune::Mods::NONE,
    });
    rt.frame(0.02);
}

#[test]
fn physical_kana_starts_japanese_insert_from_normal_but_eisuu_does_not() {
    for kana in [PhysicalKeyCode::Lang1, PhysicalKeyCode::KanaMode, PhysicalKeyCode::Hiragana] {
        let mut rt = editor("xy");
        let press = |rt: &mut Runtime<Workspace>, key| {
            rt.key(KeyEvent { key, mods: rune::Mods::NONE });
            rt.frame(0.02);
        };
        press(&mut rt, Key::Escape);
        ime_key(&mut rt, PhysicalKeyCode::Lang2);
        assert!(rt.state.session.get_mut().active().mode() == Mode::Normal);
        press(&mut rt, Key::Text("l".into()));
        ime_key(&mut rt, kana);
        assert!(rt.state.session.get_mut().active().mode() == Mode::Insert);
        press(&mut rt, Key::Text("nihongo".into()));
        let ed = rt.state.session.get_mut().active();
        assert_eq!(ed.japanese_preedit().as_deref(), Some("日本語"));
        assert_eq!(ed.buffer.text(), "xy");
        press(&mut rt, Key::Enter);
        assert_eq!(rt.state.session.get_mut().active().buffer.text(), "x日本語y");
    }
}

#[test]
fn kana_and_eisuu_route_to_the_active_prompt_and_click_confirms_only_conversion() {
    use Key::{Escape, Function, Text};
    for (name, keys) in [
        ("document", vec![Escape]),
        ("search", vec![Escape, Text("/".into())]),
        ("palette", vec![Escape, Text(":".into())]),
        ("command", vec![Escape, Text(":open ".into())]),
        ("picker", vec![Escape, Text(" b".into())]),
        ("filter", vec![Text("/".into())]),
        ("chat", vec![]),
        ("select", vec![Escape, Text("s".into())]),
    ] {
        let dir = tempdir().unwrap();
        let file = dir.path().join("session.sqlite");
        let mut session = Session::restore(&file).unwrap();
        session.new_scratch();
        let mut rt = app(session, file, None)
            .headless_runtime((760., 420.), Env { system_dark: false, scale: 1. });
        rt.frame(0.);
        let press = |rt: &mut Runtime<Workspace>, key| {
            rt.key(KeyEvent { key, mods: rune::Mods::NONE });
            rt.frame(0.02);
        };
        if name == "filter" {
            add_file(rt.state.session.get_mut(), dir.path());
            focus_explorer(&mut rt, dir.path());
        } else if name == "chat" {
            panel_key(&mut rt, 'e');
        }
        for key in keys.into_iter().chain([Function(14), Text("neko ".into())]) {
            press(&mut rt, key);
            assert_eq!(rt.window_ime_area(), None, "{name}");
        }
        let mode =
            |rt: &Runtime<Workspace>, expected: &str| {
                assert!(
                    rt.elements().iter().any(|e| e.key.as_deref() == Some("ime-mode")
                        && e.text.as_deref() == Some(expected)),
                    "{name}: {expected}"
                );
            };
        mode(&rt, "あ");
        let (x, y) = rt.find("ime-option-2").unwrap_or_else(|| panic!("{name}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.02);
        assert!(rt.find("ime-option-2").is_none(), "{name}");
        mode(&rt, "あ");
        press(&mut rt, Function(13));
        mode(&rt, "A");
        assert_eq!(rt.window_ime_area(), None, "{name}");
        if name == "palette" {
            assert!(rt.state.session.get_mut().active().buffer.text().is_empty());
            press(&mut rt, Function(2));
            mode(&rt, "あ");
            press(&mut rt, Function(2));
            mode(&rt, "A");
        }
        for (key, expected) in [(PhysicalKeyCode::Lang1, "あ"), (PhysicalKeyCode::Lang2, "A")] {
            ime_key(&mut rt, key);
            mode(&rt, expected);
        }
        let ed = match name {
            "chat" => rt.state.chat.prompt().unwrap(),
            "filter" => rt.state.browser.editing_filter.as_deref().unwrap(),
            _ => rt.state.session.get_mut().active(),
        };
        let value = if ed.mode().is_editing() { ed.buffer.text() } else { &ed.cmd };
        assert!(!value.is_ascii(), "{name}: {value}");
    }
}

#[test]
fn conversion_survives_tab_and_pane_round_trips() {
    use untitled_app::editor::panes::{Axis, Side};

    for split in [false, true] {
        let mut rt = editor("other");
        let session = rt.state.session.get_mut();
        session.new_scratch();
        if split {
            session.panes = Split {
                tabs: [0, 1],
                focus: Side::Second,
                axis: Axis::Vertical,
                ratio: 0.5,
            };
        }
        for key in [Key::Function(2), Key::Text("toukyou  ".into())] {
            rt.key(KeyEvent { key, mods: rune::Mods::NONE });
            rt.frame(0.02);
        }
        let expected = rt
            .state
            .session
            .get_mut()
            .active()
            .japanese_preedit()
            .unwrap()
            .into_owned();
        for i in [0, 1] {
            if split {
                let (x, y) = rt.find(&format!("pane-{i}")).unwrap();
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
            } else {
                let (x, y) = rt.find("t-0").unwrap();
                rt.wheel_event(WheelEvent::new(0., 22.).at(x, y).precise(true));
            }
            rt.frame(0.02);
            assert_eq!(rt.state.session.get_mut().panes.active(), i);
            assert_eq!(
                rt.elements()
                    .iter()
                    .any(|e| e.key.as_deref() == Some("ime-option-2") && e.item_selected),
                i == 1
            );
        }
        let session = rt.state.session.get_mut();
        session.new_scratch();
        session.panes.select(1);
        rt.state.tab_order.reorder(session, 1, 0);
        for (shift, tab) in [(false, 0), (true, 1)] {
            rt.key(KeyEvent {
                key: Key::Tab,
                mods: rune::Mods { shift, ..rune::Mods::CTRL },
            });
            rt.frame(0.02);
            assert_eq!(rt.state.session.get_mut().panes.active(), tab);
        }
        rt.key(KeyEvent { key: Key::Enter, mods: rune::Mods::NONE });
        rt.frame(0.02);
        let tabs = &rt.state.session.get_mut().tabs;
        assert_eq!(tabs[0].buffer.text(), "other");
        assert_eq!(tabs[1].buffer.text(), expected);
    }
}

#[test]
fn same_width_preedit_lands_a_moving_caret_in_both_editors() {
    for chat in [false, true] {
        let dir = tempdir().unwrap();
        let mut rt = editor("");
        if chat {
            rt.update(|s, tx| {
                s.file = dir.path().join("session.sqlite");
                s.toggle(Panel::Ed, tx);
            });
        }
        for key in [Key::Function(14), Key::Text("k".into())] {
            rt.key(KeyEvent { key, mods: rune::Mods::NONE });
            rt.frame(0.02);
        }
        // Start a layout animation from the half-width k to the full-width ko candidate.
        rt.update(|s, tx| {
            let session = s.session.get_mut();
            if chat {
                let prompt = s.chat.prompt_mut().unwrap();
                assert!(session.japanese_prompt_key(prompt, K::Char('o'), Mods::NONE));
            } else {
                assert!(session.japanese_key(K::Char('o'), Mods::NONE));
            }
            tx.animated();
        });
        rt.frame(0.012);
        let caret = |rt: &Runtime<Workspace>| {
            let elements = rt.elements();
            let bar = elements
                .iter()
                .find(|e| {
                    if chat {
                        e.key.as_deref() == Some("prompt-caret")
                    } else {
                        e.target[2..] == [2., 22.]
                    }
                })
                .unwrap();
            (bar.rect[0], bar.target[0])
        };
        let (x, target) = caret(&rt);
        assert!(x < target - 1.);
        rt.key(KeyEvent { key: Key::Text("n".into()), mods: rune::Mods::NONE });
        rt.frame(0.012);
        assert!((caret(&rt).0 - target).abs() < 0.01);
    }
}

#[test]
fn conversion_menu_follows_the_clause_and_keeps_terminal_closed() {
    let mut rt = editor("abc");
    rt.state.session.get_mut().active().set_external_selection(3..3);
    for key in [Key::Function(2), Key::Text("toukyou".into()), Key::Text(" ".into())] {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.02);
    }
    let (x, y) = rt.find("ime-option-1").unwrap();
    assert!(x > 76. && x < 220. && y < 80.);
    assert_eq!(rt.find("ime-option-2").unwrap().1 - y, 22.);
    rt.key(KeyEvent { key: Key::Function(12), mods: rune::Mods::NONE });
    rt.frame(0.02);
    assert!(!rt.state.terminal.get_mut().visible());
    rt.key(KeyEvent { key: Key::Text(" ".into()), mods: rune::Mods::NONE });
    rt.frame(0.02);
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("ime-option-2") && e.item_selected)
    );
    rt.key(KeyEvent { key: Key::Escape, mods: rune::Mods::NONE });
    rt.frame(0.02);
    assert!(rt.find("ime-option-1").is_none());
    let ed = rt.state.session.get_mut().active();
    assert_eq!(ed.buffer.text(), "abc");
    assert_eq!(ed.japanese_preedit().as_deref(), Some("とうきょう"));
}

#[test]
fn clicking_a_clipped_candidate_page_commits_the_displayed_number() {
    let prefix = "\n".repeat(8);
    let mut rt = editor(&prefix);
    rt.state.session.get_mut().active().set_external_selection(8..8);
    for key in [Key::Function(2), Key::Text(format!("hashi{}", " ".repeat(9)))] {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.02);
    }
    assert!(rt.find("ime-option-1").is_none());
    let (x, y) = rt.find("ime-option-2").unwrap();
    assert!(y < rt.find("ime-option-9").unwrap().1);
    let expected = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("ime-option-2"))
        .unwrap()
        .accessible_name
        .unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.02);
    assert!(rt.find("ime-option-2").is_none());
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), format!("{prefix}{expected}"));
}
