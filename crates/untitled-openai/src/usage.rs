use serde_json::Value;
use tiktoken::{
    CoreBpe, TextMemo, encoding_for_model,
    pricing::{Provider, get_model},
};

use crate::{
    Message,
    responses::{chat_instructions, chat_model},
};

/// Local estimate for the first request of a turn. The API's tool formatting
/// and framing are private; use the strict schemas and approximate message
/// framing. For GPT-6, tiktoken's o200k_base mapping is an empirical proxy.
pub struct ChatUsage {
    encoding: &'static CoreBpe,
    history: TextMemo<'static>,
    window: u32,
    fixed: usize,
}

impl ChatUsage {
    pub fn new(tools: &Value, local: &str) -> Option<Self> {
        Self::for_model(&chat_model(), tools, local)
    }

    fn for_model(id: &str, tools: &Value, local: &str) -> Option<Self> {
        // Encoding lookup accepts prefixes. Never infer a limit from one.
        let model = get_model(id)?;
        if model.id != id || model.provider != Provider::OpenAI || model.context_window == 0 {
            return None;
        }
        let encoding = encoding_for_model(id)?;
        let fixed = encoding.count(&chat_instructions(local)) + encoding.count(&tools.to_string());
        Some(Self {
            encoding,
            history: encoding.memo(8 << 20),
            window: model.context_window,
            fixed,
        })
    }

    pub fn fraction(&mut self, messages: &[Message], draft: &str) -> f32 {
        // A role token plus three separators per message (OpenAI cookbook,
        // “How to count tokens with tiktoken”). Keep the raw text unescaped.
        let mut tokens = self.fixed;
        for message in messages {
            tokens += self.history.count(&message.content) + 4;
        }
        if !draft.trim().is_empty() {
            tokens += self.encoding.count(draft) + 4;
        }
        tokens as f32 / self.window as f32
    }
}

#[cfg(test)]
mod tests {
    #[cfg(test)]
    use std::slice::from_ref;

    use serde_json::json;

    use super::*;
    use crate::{Role, responses::DEFAULT_MODEL};

    #[test]
    fn require_both_a_known_window_and_local_encoding() {
        for id in ["other", "gpt-6.1-terra-custom", "gpt-4o-unknown", "gpt-4"] {
            assert!(ChatUsage::for_model(id, &json!([]), "").is_none(), "{id}");
        }
    }

    #[test]
    fn counts_the_next_request_once_and_preserves_overflow() {
        let tools = json!([{"name":"find"}]);
        let mut usage = ChatUsage::for_model(DEFAULT_MODEL, &tools, "").unwrap();
        assert_eq!(usage.window, 1_050_000);
        let base = usage.fraction(&[], "");
        assert!(
            base > ChatUsage::for_model(DEFAULT_MODEL, &json!([]), "")
                .unwrap()
                .fraction(&[], "")
        );
        let mut skill =
            ChatUsage::for_model(DEFAULT_MODEL, &tools, &"港の物語".repeat(100)).unwrap();
        assert!(skill.fraction(&[], "") > base);
        assert_eq!(usage.fraction(&[], " \n"), base);
        let message = Message { role: Role::User, content: "雨と雪".into() };
        let sent = usage.fraction(from_ref(&message), "");
        assert!(sent > base);
        assert_eq!(usage.fraction(&[], &message.content), sent);
        assert!(usage.fraction(&[message], "別の案") > sent);
        let mut small = ChatUsage::for_model("gpt-4o", &json!([]), "").unwrap();
        assert_eq!(small.window, 128_000);
        assert!(small.fraction(&[], &" hello".repeat(128_000)) > 1.);
    }
}
