use std::fs;

use tempfile::tempdir;
use untitled_core::editor::{Editor, session::Session};

use super::*;

fn draft(text: &str) -> Document {
    Document::capture(&mut Editor::from_text(text.into()), PathBuf::new(), 1).1
}

#[test]
fn worker_forwards_nested_results_without_reformatting_numbers() {
    let mut doc = draft("test");
    let args = json!({"code":"return {items:[1e-7, null, '雨']}"});
    let reply =
        doc.run_tool("run_javascript", args.as_object().unwrap(), || true, |_| {}, |_| panic!());
    assert!(reply.get().contains(r#""result":{"items":[1e-7,null,"雨"]}"#), "{reply}");
}

#[test]
fn javascript_reference_examples_run_as_published() {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let text = "## 節\n\n🍣図12 雨 `雨` [雨](url) ひとり 一人[^old]\n\n> 雨\n\n- **雨**\n  - 雨\n\n[^old]: 注";
    fs::write(root.join("a.md"), text).unwrap();
    fs::write(root.join("b.md"), "一人").unwrap();
    let mut session = Session::default();
    session.open_folder(&root).unwrap();
    session.add(Some(root.join("a.md"))).unwrap();
    let (_, mut doc) = Document::capture_tabs(&mut session, PathBuf::new(), 1);
    for (topic, expected) in [
        ("ranges", json!([[[3, "12"]]])),
        ("markdown", json!([[[1, "## 節"]], 3])),
        ("project", json!([[{"path":"a.md", "kana":1, "kanji":1}]])),
        ("review", json!([2, 1])),
    ] {
        let api = doc.invoke("read_javascript_api", &json!({"topics":[topic]}), |_| panic!());
        let mut actual = Vec::new();
        for example in api[topic].as_str().unwrap().split("@example").skip(1) {
            let code = example
                .lines()
                .skip(1)
                .map_while(|line| line.trim_start().strip_prefix("* "))
                .collect::<Vec<_>>()
                .join("\n");
            let (_, mut doc) = Document::capture_tabs(&mut session, PathBuf::new(), 1);
            let targets = (topic == "review").then(|| json!([]));
            let out = doc.invoke("run_javascript", &json!({"code":code,"targets":targets}), |_| {
                Ok(Receipt::Proposed(1))
            });
            assert!(out.get("error").is_none(), "{code}: {out}");
            if topic == "review" {
                assert_eq!(out["proposed"]["change_sets"], 1);
                actual.push(out["proposed"]["edits"].clone());
            } else {
                actual.push(out["result"].clone());
            }
        }
        assert_eq!(json!(actual), expected, "{topic}");
    }
}

#[test]
fn javascript_reads_markdown_and_preserves_source_positions() {
    let mut doc = draft(
        "---\ntitle: 試験\n---\n# 章\n\n> 引用\n\n🍣雨と雨 `雨` [雨](url) [^1]\n\n[^1]: 注\n",
    );
    let code = r#"
        const blocks = current.blocks();
        const p = blocks.find(b => b.type === BlockType.Paragraph);
        const hit = p.spans()[0].findAll('雨')[1];
        return [blocks.map(b => b.type), blocks[1].level, blocks[2].children[0].type,
            p.spans().map(s => s.type), hit.start - p.start, hit.startLine, hit.text,
            current.line(4).text, project, typeof process, typeof std, typeof os,
            typeof fetch, typeof exchange];
    "#;
    let out = doc.invoke("run_javascript", &json!({"code":code}), |_| panic!());
    assert_eq!(
        out["result"],
        json!([
            ["FrontMatter", "Heading", "BlockQuote", "Paragraph", "FootnoteDefinition"],
            1,
            "Paragraph",
            ["Text", "Code", "Text", "Link", "Text", "FootnoteReference"],
            4,
            8,
            "雨",
            "# 章",
            null,
            "undefined",
            "undefined",
            "undefined",
            "undefined",
            "undefined"
        ]),
        "{out}"
    );
    assert!(!Document::is_read("run_javascript"));
    let api = doc.invoke(
        "read_javascript_api",
        &json!({"topics":["ranges","project","markdown","review"]}),
        |_| panic!(),
    );
    assert!(
        api["types"]["SpanType"]
            .as_array()
            .unwrap()
            .contains(&json!("FootnoteReference"))
    );
}

#[test]
fn javascript_maps_selected_ranges_to_one_linked_review_without_writing() {
    let mut session = Session::default();
    session.add(None).unwrap();
    let text = "雨🍣雨と雨";
    session.active().replace(0, 0, text);
    session.active().set_external_selection(7..16);
    let (target, mut doc) = Document::capture_tabs(&mut session, PathBuf::new(), 1);
    let outside = doc.invoke(
        "run_javascript",
        &json!({"targets":[],"code":"current.findAll('雨')[0].propose('雪',{reason:'外'})"}),
        |_| panic!(),
    );
    assert_eq!(outside["error"], "Outside selection");
    let code = "const group=review.group('対'); for(const hit of current.selections[0].findAll(/雨/)) hit.propose('雪',{group}); return current.text";
    let out = doc.invoke("run_javascript", &json!({"targets":[],"code":code}), |a| {
        a.apply(&target, &mut session, |_, sets| {
            assert_eq!(sets.len(), 1);
            assert_eq!(sets[0].edits, [(7..10, "雪".into()), (13..16, "雪".into())]);
            Ok(())
        })
    });
    assert_eq!(out["result"], text, "{out}");
    assert_eq!(out["proposed"], json!({"edits":2,"files":1,"change_sets":1}));
    assert_eq!(session.active().buffer.text(), text);
}

#[test]
fn javascript_project_review_uses_snapshots_and_checks_targets_and_prior_batches() {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("a.md"), "旧").unwrap();
    fs::write(root.join("b.md"), "雨\n中\n雨").unwrap();
    fs::write(root.join(".hidden.md"), "秘密").unwrap();
    let mut session = Session::default();
    session.open_folder(&root).unwrap();
    session.add(Some(root.join("a.md"))).unwrap();
    session.active().replace(3, 3, "雨");
    let (_, mut doc) = Document::capture_tabs(&mut session, PathBuf::new(), 1);
    let code = "for (const d of project.files('**/*.md')) d.propose(d.text.replaceAll('雨','雪'),{reason:'天気'});";
    for args in [
        json!({"code":"return project.file('../outside').text"}),
        json!({"code":"return project.file('.hidden.md').text"}),
        json!({"code":code,"targets":["a.md"]}),
    ] {
        assert!(doc.invoke("run_javascript", &args, |_| panic!())["error"].is_string());
    }
    fs::write(root.join("b.md"), "変更後").unwrap();
    let args = json!({"code":code,"targets":["**/*.md"]});
    let out = doc.invoke("run_javascript", &args, |a| {
        let Action::ProjectEdits(files) = a else { panic!() };
        assert_eq!(files.len(), 2);
        assert_eq!(*files[0].text, "旧雨");
        assert_eq!(*files[1].text, "雨\n中\n雨");
        assert_eq!(files[1].changes.len(), 2);
        Ok(Receipt::Proposed(3))
    });
    assert_eq!(out["proposed"]["edits"], 3, "{out}");
    assert_eq!(
        doc.invoke("run_javascript", &args, |_| panic!())["error"],
        "Overlapping changes across batches"
    );
    assert_eq!(fs::read_to_string(root.join("a.md")).unwrap(), "旧");
}

#[test]
fn javascript_rejects_entire_invalid_batches_and_stops_busy_workers() {
    let mut doc = draft(&format!("か\u{3099}{}", "雨".repeat(101)));
    for code in [
        "current.slice(0,1).propose('x',{reason:'分割'})",
        "for(const h of current.findAll('雨')) h.propose('雪',{reason:'数'})",
        "current.propose('x',{reason:'変更'}); throw Error('cancel')",
        "current.propose('x',{reason:'変更'}); return 'a'.repeat(32768)",
        "current.propose('x',{reason:'変更'}); current.propose('y',{reason:'変更'})",
    ] {
        let out = doc.invoke("run_javascript", &json!({"targets":[],"code":code}), |_| panic!());
        assert!(out["error"].is_string(), "{code}: {out}");
    }
    let out = doc.invoke(
        "run_javascript",
        &json!({"code":"current.propose('x',{reason:'変更'})","targets":null}),
        |_| panic!(),
    );
    assert_eq!(out["error"], "Read-only invocation");
    let start = Instant::now();
    let out = doc.run_tool(
        "run_javascript",
        json!({"targets":[],"code":"current.propose('x',{reason:'変更'}); while(true){}"})
            .as_object()
            .unwrap(),
        || start.elapsed() < Duration::from_millis(100),
        |_| panic!(),
        |_| panic!(),
    );
    assert_eq!(out.get(), r#"{"error":"Stopped or timed out"}"#);
    assert!(start.elapsed() < Duration::from_secs(5));
}
