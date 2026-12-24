//! Build a new conversation's first Ed message without changing the source thread.
use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Serialize};
use serde_json::from_str;
use untitled_markdown::last_comparison;
use untitled_openai::{Message, Role, structured_chat};
use untitled_store::chat::Thread;

use crate::ed::{self, Review};

pub struct Handoff {
    messages: Vec<Message>,
}

#[derive(Debug)]
pub struct EditorialBrief {
    pub parent_title: String,
    pub content: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Brief {
    parent_title: String,
    title: String,
    brief: String,
}

#[derive(Serialize)]
struct BriefFormat {
    r#type: &'static str,
    name: &'static str,
    strict: bool,
    schema: Schema,
}

impl Handoff {
    /// Snapshot on the UI thread after Ed has finished responding.
    pub fn prepare(thread: &Thread, review: Option<&Review>) -> Result<Self, String> {
        if thread.messages.iter().all(|m| m.content.trim().is_empty()) {
            return Err("There is no conversation to hand off.".into());
        }
        if review.is_some_and(|r| r.context.is_some_and(|(id, _)| id == thread.id) && r.busy()) {
            return Err("Finish Review before handing off this conversation.".into());
        }
        Ok(Self { messages: ed::messages(thread) })
    }

    /// Run on a worker. Cancellation discards the result of an in-flight request.
    pub fn generate(self, cancelled: impl Fn() -> bool) -> Result<EditorialBrief, String> {
        self.run(cancelled, structured_chat)
    }

    fn run(
        self,
        cancelled: impl Fn() -> bool,
        chat: impl FnOnce(&[Message], &str, BriefFormat) -> Result<String, String>,
    ) -> Result<EditorialBrief, String> {
        if cancelled() {
            return Err("Stopped".into());
        }
        let format = BriefFormat {
            r#type: "json_schema",
            name: "editorial_brief",
            strict: true,
            schema: Brief::json_schema(&mut SchemaGenerator::default()),
        };
        let result = chat(&self.messages, include_str!("handoff.md"), format);
        if cancelled() {
            return Err("Stopped".into());
        }
        let text = result?;
        let comparison = self
            .messages
            .iter()
            .rev()
            .filter(|m| m.role == Role::Assistant)
            .find_map(|m| last_comparison(&m.content));
        render(&text, comparison)
    }
}

fn render(text: &str, comparison: Option<&str>) -> Result<EditorialBrief, String> {
    const INVALID: &str = "OpenAI returned an invalid editorial brief.";
    let Brief { parent_title, title, brief } = from_str(text).map_err(|_| INVALID)?;
    let parent_title = parent_title.trim();
    let title = title.trim();
    let brief = brief.trim();
    if [parent_title, title]
        .iter()
        .any(|s| s.is_empty() || s.chars().any(char::is_control))
        || brief.is_empty()
        || brief
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        || [parent_title, title, brief]
            .iter()
            .any(|s| s.contains("```") || s.contains("~~~"))
    {
        return Err(INVALID.into());
    }
    let mut content = format!("{title}\n\n**Editorial brief**\n\n{brief}");
    if let Some(block) = comparison {
        content.push_str("\n\n");
        content.push_str(block);
        if last_comparison(&content) != Some(block) {
            return Err(INVALID.into());
        }
    }
    Ok(EditorialBrief { parent_title: parent_title.into(), content })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    #[cfg(test)]
    use tempfile::tempdir;
    use untitled_core::editor::session::Session;
    use untitled_markdown::{Section, reply_sections};
    use untitled_review::ChangeSet;
    use untitled_store::chat::{Message, Role};

    use super::*;

    const RESPONSE: &str =
        r#"{"parent_title":"季節の検討","title":"雨の結び","brief":"雪に変える案は見送り。"}"#;

    fn source() -> Thread {
        Thread {
            id: 7,
            draft: "/handoff".into(),
            messages: vec![
                Message {
                    role: Role::User,
                    content: "結びを変えたい".into(),
                    review: Vec::new(),
                    created_at: None,
                    skill: None,
                },
                Message {
                    role: Role::Assistant,
                    content: "雪に変えますか？".into(),
                    review: Vec::new(),
                    created_at: None,
                    skill: None,
                },
            ],
            ..Thread::default()
        }
    }

    #[test]
    fn only_the_last_rendered_ed_comparison_survives_verbatim() {
        let mut thread = source();
        let old = "```compare\na: 1\nb: 2\n```";
        let latest = "~~~~compare\n音: 雨\n声： 母の声: もう一度\n景色: 傘\n~~~~";
        thread.messages.extend([
            Message::new(Role::Assistant, format!("{old}\n\n{latest}\n\n以上です。")),
            Message::new(Role::User, old),
            Message::new(Role::Assistant, "```compare\n一つ: だけ\n```"),
        ]);
        let content = Handoff::prepare(&thread, None)
            .unwrap()
            .run(|| false, |_, _, _| Ok(RESPONSE.into()))
            .unwrap();
        assert_eq!(
            content.content,
            format!("雨の結び\n\n**Editorial brief**\n\n雪に変える案は見送り。\n\n{latest}")
        );
        let sections = reply_sections(&content.content);
        let Some(Section::Compare(options)) = sections.last() else { panic!() };
        assert_eq!(options[1].1, "母の声: もう一度");
    }

    #[test]
    fn waits_for_own_review_and_sends_only_the_conversation_with_decisions() {
        let mut thread = source();
        let mut session = Session::default();
        session.add(None).unwrap();
        let editor = session.active();
        editor.replace(0, 0, "雨。原稿の続き");
        editor.set_external_selection(0..3);
        let change = ChangeSet {
            reason: "季節".into(),
            edits: vec![(0..3, "雪".into())],
        };
        let mut review = Review::proposal(&mut editor.buffer, vec![change], (7, 1));
        assert!(Handoff::prepare(&thread, Some(&review)).is_err());
        let other = Thread { id: 8, ..source() };
        assert!(Handoff::prepare(&other, Some(&review)).is_ok());
        ed::decide_review(&mut review, editor, false);
        thread.messages[1].review = ed::review_snapshot(&review);
        let content = Handoff::prepare(&thread, Some(&review))
            .unwrap()
            .run(
                || false,
                |messages, _, format| {
                    assert_eq!(messages, ed::messages(&thread));
                    assert_eq!(messages.len(), 2);
                    assert!(messages[1].content.contains(r#""decision":"declined""#));
                    assert!(!messages[1].content.contains("原稿の続き"));
                    assert_eq!(
                        serde_json::to_value(format).unwrap(),
                        serde_json::json!({
                            "type": "json_schema", "name": "editorial_brief", "strict": true,
                            "schema": {
                                "type": "object", "additionalProperties": false,
                                "properties": {
                                    "parent_title": {"type": "string"},
                                    "title": {"type": "string"},
                                    "brief": {"type": "string"}
                                },
                                "required": ["parent_title", "title", "brief"]
                            }
                        })
                    );
                    Ok(RESPONSE.into())
                },
            )
            .unwrap();
        assert_eq!(content.parent_title, "季節の検討");
        assert_eq!(content.content, "雨の結び\n\n**Editorial brief**\n\n雪に変える案は見送り。");
        assert_eq!(thread.messages[1].content, source().messages[1].content);
    }

    #[test]
    fn only_decided_items_in_the_latest_decided_proposal_include_wording() {
        use untitled_store::chat::{Decision, Edit, ReviewItem, Store};
        let dir = tempdir().unwrap();
        let path = dir.path().join("chat.sqlite");
        let mut store = Store::open(&path).unwrap();
        let item = |word: &str| ReviewItem {
            path: None,
            edits: vec![Edit {
                original: format!("before-{word}"),
                replacement: format!("after-{word}"),
            }],
            accepted: None,
        };
        let mut thread = source();
        thread.messages[1].review = vec![item("early")];
        let mut later = Message::new(Role::Assistant, "次の提案");
        later.review = vec![item("unknown"), item("latest")];
        thread.messages.push(later);
        store.save(&mut thread).unwrap();
        let send = |store: &Store| {
            let loaded = store.load(thread.id).unwrap();
            let messages = ed::messages(&loaded);
            assert_eq!(messages, Handoff::prepare(&loaded, None).unwrap().messages);
            messages.into_iter().map(|m| m.content).collect::<String>()
        };
        assert!(!send(&store).contains("Review"));
        store
            .decide(Decision {
                thread: thread.id,
                position: 1,
                item: 0,
                accepted: true,
            })
            .unwrap();
        assert!(send(&store).contains("after-early"));
        assert!(!send(&store).contains("after-latest"));
        store
            .decide(Decision {
                thread: thread.id,
                position: 2,
                item: 1,
                accepted: false,
            })
            .unwrap();
        drop(store);
        let text = send(&Store::open(&path).unwrap());
        assert!(!text.contains("early") && !text.contains("unknown"));
        for expected in
            ["accepted", "declined", "before-latest", "after-latest", r#""review_item":2"#]
        {
            assert!(text.contains(expected), "{text}");
        }
    }

    #[test]
    fn failures_and_cancellation_leave_the_parent_intact() {
        assert!(Handoff::prepare(&Thread::default(), None).is_err());
        let thread = source();
        let request = || Handoff::prepare(&thread, None).unwrap();
        assert!(request().run(|| true, |_, _, _| panic!()).is_err());
        let stopped = Cell::new(false);
        assert!(
            request()
                .run(
                    || stopped.get(),
                    |_, _, _| {
                        stopped.set(true);
                        Ok(RESPONSE.into())
                    }
                )
                .is_err()
        );
        assert_eq!(
            request().run(|| false, |_, _, _| Err("timeout".into())).unwrap_err(),
            "timeout"
        );
        assert_eq!(thread, source());
    }

    #[test]
    fn rejects_partial_or_ambiguous_briefs() {
        for invalid in [
            "",
            "{}",
            r#"{"parent_title":" ","title":"a","brief":"b"}"#,
            r#"{"parent_title":"x","title":"a","brief":" "}"#,
            r#"{"parent_title":"x","title":"a\nb","brief":"c"}"#,
            r#"{"parent_title":"x","title":"a","brief":"```compare\na: 1\nb: 2\n```"}"#,
            r#"{"parent_title":"x","title":"a","brief":"b","extra":"c"}"#,
        ] {
            assert!(render(invalid, None).is_err());
        }
    }
}
