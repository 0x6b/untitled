use untitled_core::editor::Editor;

use super::*;

fn draft(text: &str) -> Document {
    Document::capture(&mut Editor::from_text(text.into()), PathBuf::new(), 1).1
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
    let out = doc.javascript(&json!({"code":code}), || true);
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
}
