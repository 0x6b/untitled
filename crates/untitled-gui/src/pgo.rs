use std::{
    fs,
    fs::{read_to_string, write},
    io,
};

use rune::{Env, Key, KeyEvent, Mods, Runtime, WheelEvent};
use tempfile::tempdir;
use tokio::runtime::Builder;

use super::{Session, Workspace, app, textlint::lint};

// Exercise the distribution binary's key and frame paths without starting desktop services.
pub(super) fn train() -> io::Result<()> {
    let dir = tempdir()?;
    let mut session = Session::default();
    for (name, section, count) in [
        ("memo.md", include_str!("pgo/memo.md"), 7),
        ("guide.md", include_str!("pgo/guide.md"), 200),
        ("draft.md", include_str!("pgo/draft.md"), 42),
    ] {
        let path = dir.path().join(name);
        let mut text = String::new();
        for index in 1..=count {
            text.push_str(&format!("# 第{index}章\n\n{section}\n"));
        }
        write(&path, text)?;
        session.add(Some(path))?;
    }
    let mut rt = app(session, dir.path().join("session.sqlite"), None)
        .headless_runtime((960., 600.), Env::new(false, 1.));
    rt.frame(0.);
    press(&mut rt, Key::Escape);
    scroll(&mut rt);
    write_draft(&mut rt);
    revise(&mut rt);

    for name in ["memo.md", "guide.md", "draft.md"] {
        rt.key(KeyEvent { key: Key::Tab, mods: Mods::CTRL });
        rt.frame(0.1);
        assert!(rt.state.session.get_mut().active().path.ends_with(name));
        if name == "guide.md" {
            scroll(&mut rt);
        }
    }
    let saved = read_to_string(dir.path().join("draft.md"))?;
    assert!(saved.contains("古い案内図"));
    assert!(saved.contains("東京"));

    press(&mut rt, Key::Text(" v".into()));
    assert!(rt.find("preview").is_some());
    let top = rt.scroll_offset_f64("preview").unwrap().1;
    press(&mut rt, Key::PageDown);
    rt.frame(0.2);
    assert!(rt.scroll_offset_f64("preview").unwrap().1 > top);
    press(&mut rt, Key::Escape);
    assert!(rt.find("editor").is_some());

    let runtime = Builder::new_current_thread().build()?;
    let (text, findings) =
        runtime.block_on(lint("三回試します。\n\n次に四回試します。\n".repeat(8).into()));
    assert!(!findings.map_err(io::Error::other)?.is_empty());
    let (_, findings) = runtime.block_on(lint(text.replace('三', "3").replace('四', "4").into()));
    assert!(findings.map_err(io::Error::other)?.is_empty());
    Ok(())
}

fn press(rt: &mut Runtime<Workspace>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::NONE });
    rt.frame(0.02);
}

fn scroll(rt: &mut Runtime<Workspace>) {
    for width in [580., 960.] {
        rt.set_viewport((width, 600.), 1.);
        rt.frame(0.02);
        for delta in [-440., -440., 220.] {
            rt.wheel_event(WheelEvent::new(0., delta).at(300., 200.));
            rt.frame(0.1);
        }
        assert!(rt.state.session.get_mut().active().top > 0);
    }
}

fn write_draft(rt: &mut Runtime<Workspace>) {
    press(rt, Key::Text("i".into()));
    for _ in 0..6 {
        for key in
            [Key::Text("下書き".into()), Key::Backspace, Key::Left, Key::Right, Key::PageDown]
        {
            press(rt, key);
        }
    }
    press(rt, Key::Text("\n\n2026 年の記録\n\n".into()));
    press(rt, Key::Function(2));
    for reading in [
        "toukyou",
        "nihongo",
        "kyouhaiitenkidesune",
        "kanjihenkan",
        "hashi",
        "kawa",
        "sanpo",
        "ekimae",
        "furuitizu",
        "syasin",
        "kouen",
        "mizuumi",
        "yuugata",
        "tosyokan",
        "kousaten",
        "michikusa",
        "densya",
        "honwoyomu",
        "ashita",
        "kaerimichi",
    ] {
        for ch in reading.chars() {
            press(rt, Key::Text(ch.to_string()));
        }
        match reading {
            "nihongo" => (), // Commit the live conversion.
            "hashi" => {
                press(rt, Key::Text(" ".into()));
                assert!(rt.state.session.get_mut().active().japanese_active_clause().is_some());
                press(rt, Key::Text(" ".into()));
                press(rt, Key::Escape);
                assert!(rt.state.session.get_mut().active().japanese_active_clause().is_none());
                press(rt, Key::Text(" ".into()));
            }
            "kyouhaiitenkidesune" => {
                press(rt, Key::Text(" ".into()));
                press(rt, Key::Tab);
                let clause = rt.state.session.get_mut().active().japanese_active_clause().unwrap();
                assert!(clause.start > 0);
            }
            _ => press(rt, Key::Text(" ".into())),
        }
        press(rt, Key::Enter);
    }
    press(rt, Key::Escape);
    let text = rt.state.session.get_mut().active().buffer.text();
    assert_eq!(text.matches("下書").count(), 6);
    assert!(text.contains("2026 年の記録"));
    assert!(text.contains("東京日本語"));
}

fn revise(rt: &mut Runtime<Workspace>) {
    press(rt, Key::Text("/古い地図".into()));
    press(rt, Key::Enter);
    let first = rt.state.session.get_mut().active().external_selection();
    press(rt, Key::Text("n".into()));
    let editor = rt.state.session.get_mut().active();
    let next = editor.external_selection();
    assert_ne!(first, next);
    assert_eq!(&editor.buffer.text()[next], "古い地図");
    press(rt, Key::Text("c".into()));
    press(rt, Key::Text("古い案内図".into()));
    press(rt, Key::Escape);
    for (key, replaced) in [("u", false), ("U", true)] {
        press(rt, Key::Text(key.into()));
        let text = rt.state.session.get_mut().active().buffer.text();
        assert_eq!(text.contains("古い案内図"), replaced);
    }
}
