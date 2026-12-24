#[cfg(all(test, unix))]
use std::io::Cursor;
#[cfg(unix)]
use std::os::unix::fs::symlink;

use ::image::DynamicImage;
#[cfg(all(test, unix))]
use fs::create_dir;
#[cfg(test)]
use fs::create_dir_all;
#[cfg(test)]
use fs::write;

use super::*;

#[test]
fn remote_image_paste_inserts_only_after_confirmation_in_the_original_selection() -> Result<()> {
    let dir = temp_project()?;
    let root = dir.path().join("book");
    let notes = root.join("notes");
    create_dir_all(&notes)?;
    write(notes.join("a.md"), "")?;
    let mut a = Session::open_locked(&dir.path().join("a.sqlite"), vec![], |_| {})?;
    let mut b = Session::open_locked(&dir.path().join("b.sqlite"), vec![root.clone()], |_| {})?;
    let mut net = Network::pair();
    a.network.enabled = Some(true);
    b.network.enabled = Some(true);
    exchange(&mut a, &mut b, &mut net);
    a.select_workspace(1)?;
    exchange(&mut a, &mut b, &mut net);
    a.workspace_picker_key(K::Enter);
    exchange(&mut a, &mut b, &mut net);
    let image = DynamicImage::new_rgba8(3, 2);
    a.paste_remote_image(image.clone())?;
    assert!(a.active().buffer.text().is_empty());
    exchange(&mut a, &mut b, &mut net);
    let editor = a.active();
    assert_eq!(editor.buffer.head, 2, "{}", editor.msg);
    let link = editor.buffer.text().to_string();
    let file = notes.join(link.strip_prefix("![](").unwrap().strip_suffix(')').unwrap());
    assert_eq!(::image::open(&file).unwrap(), image);
    assert!(!root.join("images").exists());
    let stamp = file.file_stem().unwrap().to_str().unwrap();
    let occupied = file.with_file_name(format!("{stamp}-港-灯.png"));
    write(&occupied, "untouched")?;
    for key in [K::Char('港'), K::Char('/'), K::Char('灯'), K::Enter] {
        editor.key(key);
    }
    let original = link.replace("[]", "[港/灯]");
    assert_eq!(editor.buffer.text(), original);
    exchange(&mut a, &mut b, &mut net);
    let editor = a.active();
    let expected = original.replace(".png", "-港-灯-2.png");
    assert_eq!(editor.buffer.text(), expected, "{}", editor.msg);
    assert_eq!(fs::read_to_string(occupied)?, "untouched");
    assert_eq!(::image::open(file.with_file_name(format!("{stamp}-港-灯-2.png"))).unwrap(), image);
    assert_eq!(editor.buffer.head, editor.buffer.text().len());
    editor.key(K::Esc);
    editor.key(K::Char('u'));
    assert!(editor.buffer.text().is_empty());
    assert!(file.is_file());
    editor.key(K::Char('U'));
    assert_eq!(editor.buffer.text(), expected);
    editor.key(K::Char('u'));

    a.paste_remote_image(image.clone())?;
    exchange(&mut a, &mut b, &mut net);
    a.active().key(K::Char('x'));
    a.active().key(K::Tab);
    let fallback = a.active().buffer.text().to_owned();
    a.poll_network(&mut net.0);
    a.active().key(K::Esc);
    a.active().key(K::Char('u'));
    exchange(&mut a, &mut b, &mut net);
    assert!(a.active().buffer.text().is_empty());
    a.active().key(K::Char('U'));
    assert_eq!(a.active().buffer.text(), fallback);
    a.active().key(K::Char('u'));

    for result in [Err(Error::other("Disconnected")), Ok(Response::ImageName("../bad.png".into()))]
    {
        a.paste_remote_image(image.clone())?;
        exchange(&mut a, &mut b, &mut net);
        a.active().key(K::Char('x'));
        a.active().key(K::Esc);
        let fallback = a.active().buffer.text().to_owned();
        a.send_image_label();
        let call = a.network.queue.pop_front().unwrap();
        let args = call.wire()?;
        assert_eq!(args["png"], "");
        assert!(args.get("local_id").is_none());
        let mut stale = Call::background_for(&call.peer, Op::PasteImage, call.args.clone());
        stale.source = call.source.clone();
        stale.target = call.target.clone();
        let Args::Image(image) = &mut stale.args else { unreachable!() };
        image.local_id = "older paste".into();
        assert!(!a.finish_call(
            stale,
            Ok(Response::ImageName(format!("{}.png", args["stem"].as_str().unwrap())))
        ));
        assert!(a.active().context.image_label.is_some());
        a.finish_call(call, result);
        assert!(a.active().context.image_label.is_none());
        assert_eq!(a.active().buffer.text(), fallback);
        assert!(
            notes
                .join(fallback.strip_prefix("![x](").unwrap().strip_suffix(')').unwrap())
                .is_file()
        );
        a.active().key(K::Char('u'));
        assert!(a.active().buffer.text().is_empty());
    }

    let before = fs::read_dir(notes.join("images"))?.count();
    a.paste_remote_image(image.clone())?;
    a.active().replace(0, 0, "edited");
    exchange(&mut a, &mut b, &mut net);
    assert_eq!(a.active().buffer.text(), "edited");
    assert_eq!(fs::read_dir(notes.join("images"))?.count(), before + 1);
    a.paste_remote_image(image.clone())?;
    a.active().set_external_selection(1..1);
    exchange(&mut a, &mut b, &mut net);
    assert_eq!(a.active().buffer.text(), "edited");
    assert_eq!(fs::read_dir(notes.join("images"))?.count(), before + 1);
    a.paste_remote_image(image.clone())?;
    a.tabs.push(Editor::default());
    a.panes.select(a.tabs.len() - 1);
    exchange(&mut a, &mut b, &mut net);
    assert!(a.active().buffer.text().is_empty());
    a.panes.select(0);
    assert_eq!(a.active().buffer.text(), "edited");
    a.paste_remote_image(image)?;
    let call = a.network.queue.pop_front().unwrap();
    a.finish_call(call, Ok(Response::ImageName("../bad.png".into())));
    assert_eq!(a.active().buffer.text(), "edited");
    assert_eq!(fs::read_to_string(notes.join("a.md"))?, "");
    Ok(())
}

#[test]
fn remote_image_label_requires_original_visible_png_and_matching_digest() -> Result<()> {
    let dir = temp_project()?;
    let root = dir.path().join("book");
    let images = root.join("images");
    create_dir_all(&images)?;
    write(root.join("a.md"), "")?;
    let mut owner = Session::open_locked(&dir.path().join("owner.sqlite"), vec![root], |_| {})?;
    let project = owner.serve_project("projects", &json!({}))?[0]["id"].clone();
    let stamp = "2026-12-13_14-32-05-2";
    let file = images.join(format!("{stamp}.png"));
    DynamicImage::new_rgba8(1, 1).save(&file).unwrap();
    let digest = blake3::hash(&fs::read(&file)?).to_string();
    let mut args = json!({"project":project, "path":"a.md", "png":"", "digest":digest,
        "reuse":format!("{stamp}.png")});
    for suffix in ["../x", "a\\b", "a)", ""] {
        args["stem"] = json!(format!("{stamp}-{suffix}"));
        assert!(owner.serve_project("paste_image", &args).is_err());
    }
    args["stem"] = json!(format!("{stamp}-x"));
    DynamicImage::new_rgba8(2, 2).save(&file).unwrap();
    assert!(owner.serve_project("paste_image", &args).is_err());
    assert_eq!(fs::read_dir(&images)?.count(), 1);
    args["digest"] = json!(blake3::hash(&fs::read(&file)?).to_string());
    assert_eq!(owner.serve_project("paste_image", &args)?, format!("{stamp}-x.png"));
    assert_eq!(fs::read(file)?, fs::read(images.join(format!("{stamp}-x.png")))?);
    Ok(())
}

#[cfg(unix)]
#[test]
fn remote_image_paste_rejects_invalid_data_and_unsafe_paths() -> Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};

    let dir = temp_project()?;
    let root = dir.path().join("book");
    create_dir(&root)?;
    write(root.join("a.md"), "")?;
    write(dir.path().join("outside.md"), "")?;
    symlink(dir.path().join("outside.md"), root.join("alias.md"))?;
    let mut b = Session::open_locked(&dir.path().join("b.sqlite"), vec![root.clone()], |_| {})?;
    let project = b.serve_project("projects", &json!({}))?[0]["id"].clone();
    let mut bytes = Cursor::new(Vec::new());
    DynamicImage::new_rgba8(1, 1)
        .write_to(&mut bytes, ::image::ImageFormat::Png)
        .unwrap();
    let png = STANDARD.encode(bytes.into_inner());
    let mut reject = |path: &str, data: &str| {
        let args = json!({"project":project, "path":path, "png":data});
        assert!(b.serve_project("paste_image", &args).is_err(), "{path}");
    };
    for path in ["../outside.md", "alias.md", "missing.md", "a.md/../a.md"] {
        reject(path, &png);
    }
    reject("a.md", "!");
    reject("a.md", &STANDARD.encode(b"\x89PNG\r\n\x1a\n"));
    assert!(!root.join("images").exists());
    let outside = dir.path().join("outside");
    create_dir(&outside)?;
    symlink(&outside, root.join("images"))?;
    reject("a.md", &png);
    assert_eq!(fs::read_dir(&outside)?.count(), 0);
    Ok(())
}
