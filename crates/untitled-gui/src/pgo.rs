use std::{fs, fs::write, io, path::PathBuf};

use rune::{Env, Key, KeyEvent, Mods};
use tempfile::tempdir;
use tokio::runtime::Builder;
use untitled_core::editor::session::Session;

use super::{app, textlint, textlint::lint};

// Exercise the distribution binary's key and frame paths without starting desktop services.
pub(super) fn train() -> io::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("draft.md");
    let paragraph = "## 編集の練習\n\n日本語と **Markdown** を混ぜて書きます。\n\n";
    write(&path, paragraph.repeat(120))?;
    let mut session = Session::default();
    session.add(Some(path))?;
    let mut rt =
        app(session, PathBuf::new(), None).headless_runtime((960., 600.), Env::new(false, 1.));
    rt.frame(0.);
    let mut press = |key| {
        rt.key(KeyEvent { key, mods: Mods::NONE });
        rt.frame(0.02);
    };
    press(Key::Escape);
    press(Key::Text("i".into()));
    for _ in 0..12 {
        for key in
            [Key::Text("下書き".into()), Key::Backspace, Key::Left, Key::Right, Key::PageDown]
        {
            press(key);
        }
    }
    press(Key::Function(2));
    for reading in ["toukyou", "nihongo", "kyouhaiitenkidesu", "kanjihenkan"]
        .into_iter()
        .cycle()
        .take(24)
    {
        for ch in reading.chars() {
            press(Key::Text(ch.to_string()));
        }
        press(Key::Text(" ".into()));
        press(Key::Enter);
    }
    let session = rt.state.session.get_mut();
    let text = session.active().buffer.text();
    assert_eq!(text.matches("下書").count(), 12);
    assert_eq!(text.matches("東京").count(), 6);

    let runtime = Builder::new_current_thread().build()?;
    let (_, findings) = runtime.block_on(lint("三回試します。\n\n次に四回試します。".repeat(8)));
    assert!(!findings.map_err(io::Error::other)?.is_empty());
    Ok(())
}
