//! Build a new conversation's first Ed message without changing the source thread.
use serde::Deserialize;
use serde_json::{Value, from_str, json};
use untitled_markdown::last_comparison;
use untitled_openai::{Message, Role, structured_chat};
use untitled_store::chat::Thread;

use crate::{ed, review::Review};

pub struct Handoff {
    messages: Vec<Message>,
}

impl Handoff {
    /// Snapshot on the UI thread after Ed has finished responding.
    pub fn prepare(thread: &Thread, review: Option<&Review>) -> Result<Self, String> {
        if thread.messages.iter().all(|m| m.content.trim().is_empty()) {
            return Err("There is no conversation to hand off.".into());
        }
        if review.is_some_and(|r| r.pending_for(thread.id)) {
            return Err("Finish Review before handing off this conversation.".into());
        }
        Ok(Self { messages: ed::messages(thread, review) })
    }

    /// Run on a worker. Cancellation discards the result of an in-flight request.
    pub fn generate(self, cancelled: impl Fn() -> bool) -> Result<String, String> {
        self.run(cancelled, structured_chat)
    }

    fn run(
        self,
        cancelled: impl Fn() -> bool,
        chat: impl FnOnce(&[Message], &str, Value) -> Result<String, String>,
    ) -> Result<String, String> {
        if cancelled() {
            return Err("Stopped".into());
        }
        let format = json!({
            "type": "json_schema", "name": "editorial_brief", "strict": true,
            "schema": {
                "type": "object", "additionalProperties": false,
                "properties": {"title": {"type": "string"}, "brief": {"type": "string"}},
                "required": ["title", "brief"]
            }
        });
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

fn render(text: &str, comparison: Option<&str>) -> Result<String, String> {
    const INVALID: &str = "OpenAI returned an invalid editorial brief.";
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Brief {
        title: String,
        brief: String,
    }
    let Brief { title, brief } = from_str(text).map_err(|_| INVALID)?;
    let title = title.trim();
    let brief = brief.trim();
    if title.is_empty()
        || title.chars().any(char::is_control)
        || brief.is_empty()
        || brief
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        || [title, brief].iter().any(|s| s.contains("```") || s.contains("~~~"))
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
    Ok(content)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use untitled_core::editor::session::Session;
    use untitled_markdown::{Section, reply_sections};
    use untitled_store::chat::{Message, Role};
    use untitled_tools::ChangeSet;

    use super::*;

    const RESPONSE: &str = r#"{"title":"雨の結び","brief":"雪に変える案は見送り。"}"#;

    fn source() -> Thread {
        Thread {
            id: 7,
            draft: "/handoff".into(),
            messages: vec![
                Message {
                    role: Role::User,
                    content: "結びを変えたい".into(),
                    created_at: None,
                },
                Message {
                    role: Role::Assistant,
                    content: "雪に変えますか？".into(),
                    created_at: None,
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
            content,
            format!("雨の結び\n\n**Editorial brief**\n\n雪に変える案は見送り。\n\n{latest}")
        );
        let sections = reply_sections(&content);
        let Some(Section::Compare(options)) = sections.last() else { panic!() };
        assert_eq!(options[1].1, "母の声: もう一度");
    }

    #[test]
    fn waits_for_own_review_and_sends_only_the_conversation_with_decisions() {
        let thread = source();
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
        review.decide(editor, false);
        let content = Handoff::prepare(&thread, Some(&review))
            .unwrap()
            .run(
                || false,
                |messages, _, format| {
                    assert_eq!(messages, ed::messages(&thread, Some(&review)));
                    assert_eq!(messages.len(), 2);
                    assert!(messages[1].content.contains(r#""decision":"declined""#));
                    assert!(!messages[1].content.contains("原稿の続き"));
                    assert_eq!(format["strict"], true);
                    Ok(RESPONSE.into())
                },
            )
            .unwrap();
        assert_eq!(content, "雨の結び\n\n**Editorial brief**\n\n雪に変える案は見送り。");
        assert_eq!(thread, source());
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
            r#"{"title":"a","brief":" "}"#,
            r#"{"title":"a\nb","brief":"c"}"#,
            r#"{"title":"a","brief":"```compare\na: 1\nb: 2\n```"}"#,
            r#"{"title":"a","brief":"b","extra":"c"}"#,
        ] {
            assert!(render(invalid, None).is_err());
        }
    }
}
