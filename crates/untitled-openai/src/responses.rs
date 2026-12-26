use std::{
    borrow::Cow,
    env::var,
    io,
    io::{BufRead, BufReader},
    sync::{
        Arc, LazyLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures::TryStreamExt;
use reqwest::{Client, Error, Response, redirect::Policy};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, from_str, value::RawValue};
use tiktoken::pricing::{Provider, get_model};
use tokio_util::io::{StreamReader, SyncIoBridge};

pub(super) const RESPONSES: &str = "https://api.openai.com/v1/responses";
pub(super) const DEFAULT_MODEL: &str = "gpt-6.1-terra";
pub(super) const INSTRUCTIONS: &str = include_str!("ed.md");

pub(super) fn chat_model() -> String {
    model("OPENAI_CHAT_MODEL", DEFAULT_MODEL)
}

#[derive(Deserialize)]
pub(super) struct Reply {
    status: Option<String>,
    pub output: Option<Vec<Output>>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum Output {
    Message {
        role: Option<String>,
        #[serde(default)]
        content: Vec<Part>,
    },
    WebSearchCall {
        status: Option<String>,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum Part {
    OutputText {
        text: Option<String>,
        #[serde(default)]
        annotations: Vec<Annotation>,
    },
    Refusal,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum Annotation {
    UrlCitation {
        url: Option<String>,
        title: Option<String>,
    },
    #[serde(other)]
    Other,
}

pub(super) fn output_text(response: &Reply) -> Result<String, &'static str> {
    if response.status.as_deref() != Some("completed") {
        return Err("OpenAI did not complete the request.");
    }
    let mut text = String::new();
    for item in response.output.iter().flatten() {
        let Output::Message { role: Some(role), content } = item else {
            continue;
        };
        if role != "assistant" {
            continue;
        }
        for part in content {
            match part {
                Part::Refusal => return Err("OpenAI declined the request."),
                Part::OutputText { text: Some(value), .. } => text.push_str(value),
                _ => (),
            }
        }
    }
    Ok(text)
}

pub(super) fn model(variable: &str, default: &str) -> String {
    var(variable)
        .ok()
        .filter(|model| !model.trim().is_empty())
        .unwrap_or_else(|| default.into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolDefinition {
    Function {
        name: String,
        description: Option<String>,
        strict: bool,
        parameters: Arc<Map<String, Value>>,
    },
    Namespace {
        name: String,
        description: String,
        tools: Vec<ToolDefinition>,
    },
}

// Strict function calls require even nullable properties, including nested edits.
pub fn strict(object: &mut Map<String, Value>) {
    if let Some(Value::Object(items)) = object.get_mut("items") {
        strict(items);
    }
    object.remove("format");
    object.remove("title");
    // Schemars omits properties for tools without arguments.
    if object.get("type").and_then(Value::as_str) == Some("object") {
        object
            .entry("properties")
            .or_insert_with(|| Value::Object(Default::default()));
    }
    if let Some(properties) = object.get_mut("properties").and_then(Value::as_object_mut) {
        for child in properties.values_mut().filter_map(Value::as_object_mut) {
            strict(child);
        }
        let required = Value::Array(properties.keys().cloned().map(Value::String).collect());
        object.insert("required".into(), required);
        object.insert("additionalProperties".into(), Value::Bool(false));
    }
}

/// Return the fraction of the context window used by the final response only.
/// Earlier tool calls are already included in that request's input.
pub fn chat(
    messages: &[Message],
    instructions: &str,
    tools: Vec<ToolDefinition>,
    remaining: &AtomicUsize,
    mut call: impl FnMut(Option<&str>, &str, &str) -> Box<RawValue>,
    mut delta: impl FnMut(&str) -> bool,
) -> Result<Option<f32>, String> {
    let key = api_key("Ed")?;
    let model = chat_model();
    let mut request = chat_request(&model, messages, instructions, tools);
    while remaining
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1))
        .is_ok()
    {
        if !delta("") {
            return Err("Stopped".into());
        }
        let runtime = untitled_runtime::network().map_err(|e| e.to_string())?;
        let response =
            runtime.block_on(post(RESPONSES, key.trim(), &request, Duration::from_secs(60)))?;
        // Keep Ed's callbacks and tools outside Tokio. Only reads enter the runtime.
        let stream = StreamReader::new(response.bytes_stream().map_err(io::Error::other));
        let reader = SyncIoBridge::new_with_handle(stream, runtime);
        let (output, tokens) = read_chat(BufReader::new(reader), &mut delta)?;
        if !delta("") {
            return Err("Stopped".into());
        }
        if !continue_chat(&mut request, output, &mut call)? {
            return Ok(tokens.and_then(|total| context_fraction(&model, total)));
        }
    }
    Err("Ed reached the tool limit. Try a narrower request.".into())
}

fn context_fraction(id: &str, total: u64) -> Option<f32> {
    let model = get_model(id)?;
    if model.id != id || model.provider != Provider::OpenAI || model.context_window == 0 {
        return None;
    }
    Some(total as f32 / model.context_window as f32)
}

#[derive(Deserialize)]
struct FunctionCall {
    call_id: String,
    name: String,
    namespace: Option<String>,
    arguments: String,
}

fn is_call(item: &RawValue) -> bool {
    #[derive(Deserialize)]
    struct Header<'a> {
        #[serde(borrow)]
        r#type: Cow<'a, str>,
    }
    from_str::<Header>(item.get()).is_ok_and(|header| header.r#type == "function_call")
}

fn continue_chat(
    request: &mut ChatRequest<'_, Streaming>,
    output: Vec<Box<RawValue>>,
    call: &mut impl FnMut(Option<&str>, &str, &str) -> Box<RawValue>,
) -> Result<bool, String> {
    let mut results = Vec::new();
    for item in output.iter().filter(|item| is_call(item)) {
        let tool: FunctionCall = from_str(item.get()).map_err(|_| "Invalid tool call.")?;
        let reply = call(tool.namespace.as_deref(), &tool.name, &tool.arguments);
        results.push(Input::Result {
            r#type: "function_call_output",
            call_id: tool.call_id,
            output: Box::<str>::from(reply).into_string(),
        });
    }
    if results.is_empty() {
        return Ok(false);
    }
    request.input.extend(output.into_iter().map(Input::Replay));
    request.input.extend(results);
    Ok(true)
}

#[derive(Serialize)]
#[serde(untagged)]
enum Input<'a> {
    Message(&'a Message),
    // Replay all server fields verbatim, including encrypted reasoning and unknown items.
    Replay(Box<RawValue>),
    Result { r#type: &'static str, call_id: String, output: String },
}

#[derive(Serialize)]
pub(super) struct Reasoning {
    pub effort: &'static str,
}

#[derive(Serialize)]
pub(super) struct Text<F> {
    pub format: F,
}

#[derive(Serialize)]
struct ChatRequest<'a, T> {
    model: String,
    input: Vec<Input<'a>>,
    store: bool,
    instructions: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning: Option<Reasoning>,
    #[serde(flatten)]
    options: T,
}

#[derive(Serialize)]
struct Streaming {
    stream: bool,
    include: [&'static str; 1],
    parallel_tool_calls: bool,
    tools: Vec<ToolDefinition>,
}

#[derive(Serialize)]
struct Structured<F> {
    text: Text<F>,
}

fn chat_body<'a, T>(
    model: String,
    messages: &'a [Message],
    instructions: &'a str,
    options: T,
) -> ChatRequest<'a, T> {
    ChatRequest {
        reasoning: (model == DEFAULT_MODEL).then_some(Reasoning { effort: "low" }),
        model,
        input: messages.iter().map(Input::Message).collect(),
        store: false,
        instructions,
        options,
    }
}

pub fn chat_instructions(local: &str) -> String {
    format!("{INSTRUCTIONS}\n## Local writing guidance\n\n{local}")
}

fn chat_request<'a>(
    model: &str,
    messages: &'a [Message],
    instructions: &'a str,
    tools: Vec<ToolDefinition>,
) -> ChatRequest<'a, Streaming> {
    chat_body(
        model.into(),
        messages,
        instructions,
        Streaming {
            stream: true,
            include: ["reasoning.encrypted_content"],
            parallel_tool_calls: false,
            tools,
        },
    )
}

fn structured_request<'a, F>(
    messages: &'a [Message],
    instructions: &'a str,
    format: F,
) -> ChatRequest<'a, Structured<F>> {
    chat_body(chat_model(), messages, instructions, Structured { text: Text { format } })
}

/// One tool-free response from Ed's configured chat model.
pub fn structured_chat(
    messages: &[Message],
    instructions: &str,
    format: impl Serialize,
) -> Result<String, String> {
    let key = api_key("Ed")?;
    let body = structured_request(messages, instructions, format);
    let response = post_json(RESPONSES, key.trim(), &body, Duration::from_secs(60))?;
    output_text(&response).map_err(String::from)
}

#[derive(Default, Deserialize)]
struct Completion {
    #[serde(default)]
    output: Vec<Box<RawValue>>,
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Usage {
    total_tokens: Option<u64>,
}

// Internally tagged enums buffer their contents before decoding the variant,
// losing the original JSON needed to replay unknown provider fields.
#[derive(Deserialize)]
struct ChatEvent<'a> {
    #[serde(borrow)]
    r#type: Cow<'a, str>,
    #[serde(borrow)]
    delta: Option<&'a RawValue>,
    #[serde(borrow)]
    response: Option<&'a RawValue>,
}

fn read_event(reader: &mut impl BufRead, line: &mut String, data: &mut String) -> io::Result<bool> {
    data.clear();
    loop {
        line.clear();
        if reader.read_line(line)? == 0 {
            return Ok(false);
        }
        let line = line
            .strip_suffix("\r\n")
            .or_else(|| line.strip_suffix('\n'))
            .unwrap_or(line);
        // SSE joins the data fields of an event with newlines, ignoring other fields.
        if let Some(value) = line.strip_prefix("data:") {
            data.push_str(value);
            data.push('\n');
        } else if line.is_empty() && !data.is_empty() {
            return Ok(true);
        }
    }
}

fn read_chat(
    mut reader: impl BufRead,
    mut delta: impl FnMut(&str) -> bool,
) -> Result<(Vec<Box<RawValue>>, Option<u64>), String> {
    const INVALID: &str = "OpenAI returned an invalid chat response.";
    const INCOMPLETE: &str = "OpenAI did not complete the reply.";
    let mut line = String::new();
    let mut data = String::new();
    let mut received_text = false;
    while read_event(&mut reader, &mut line, &mut data)
        .map_err(|_| "The OpenAI connection was interrupted.")?
    {
        if data.trim() == "[DONE]" {
            return Err(INCOMPLETE.into());
        }
        let event: ChatEvent = from_str(&data).map_err(|_| INVALID)?;
        match event.r#type.as_ref() {
            "response.output_text.delta" => {
                #[derive(Deserialize)]
                struct Delta<'a>(#[serde(borrow)] Cow<'a, str>);
                let Delta(text) =
                    from_str(event.delta.ok_or(INVALID)?.get()).map_err(|_| INVALID)?;
                received_text |= !text.is_empty();
                if !delta(&text) {
                    return Ok((Vec::new(), None));
                }
            }
            "response.completed" => {
                let Completion { output, usage } = match event.response {
                    Some(raw) => from_str(raw.get()).map_err(|_| INVALID)?,
                    None => Completion::default(),
                };
                if !received_text && !output.iter().any(|item| is_call(item)) {
                    return Err("OpenAI returned no text.".into());
                }
                return Ok((output, usage.and_then(|usage| usage.total_tokens)));
            }
            "response.incomplete" => return Err(INCOMPLETE.into()),
            "response.failed" | "error" => return Err("OpenAI could not generate a reply.".into()),
            "response.refusal.delta" | "response.refusal.done" => {
                return Err("OpenAI declined to answer.".into());
            }
            _ => (),
        }
    }
    Err(INCOMPLETE.into())
}

pub(super) fn api_key(feature: &str) -> Result<String, String> {
    var("OPENAI_API_KEY")
        .ok()
        .filter(|key| !key.trim().is_empty())
        .ok_or_else(|| format!("Set OPENAI_API_KEY before launching Untitled to use {feature}."))
}

pub(super) fn post_json<T: DeserializeOwned>(
    url: &str,
    key: &str,
    body: &impl Serialize,
    timeout: Duration,
) -> Result<T, String> {
    let runtime = untitled_runtime::network().map_err(|e| e.to_string())?;
    runtime.block_on(async {
        post(url, key, body, timeout)
            .await?
            .json()
            .await
            .map_err(|_| "OpenAI returned an invalid response.".into())
    })
}

async fn post(
    url: &str,
    key: &str,
    body: &impl Serialize,
    timeout: Duration,
) -> Result<Response, String> {
    static CLIENT: LazyLock<Result<Client, Error>> =
        LazyLock::new(|| Client::builder().redirect(Policy::none()).build());
    let response = CLIENT
        .as_ref()
        .map_err(|_| "Could not initialize the OpenAI connection.")?
        .post(url)
        .timeout(timeout)
        .bearer_auth(key)
        .json(body)
        .send()
        .await
        .map_err(|error| {
            if error.is_timeout() {
                "The OpenAI request timed out."
            } else {
                "Could not connect to OpenAI."
            }
        })?;
    if !response.status().is_success() {
        return Err(format!("OpenAI returned HTTP {}.", response.status().as_u16()));
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use serde_json::{from_value, json, to_value};

    use super::*;

    #[test]
    fn structured_chat_uses_only_the_supplied_instructions_without_tools_or_storage() {
        let messages = [Message { role: Role::Assistant, content: "雨".into() }];
        let format = json!({"type": "json_schema"});
        let body = to_value(structured_request(&messages, "summarize", format.clone())).unwrap();
        assert_eq!(body["input"], json!(messages));
        assert_eq!(body["instructions"], "summarize");
        assert_eq!(body["text"]["format"], format);
        assert_eq!(body["store"], false);
        assert!(body.get("tools").is_none());
        assert!(body.get("stream").is_none());
    }

    #[test]
    fn only_terra_uses_low_reasoning_for_chat() {
        for model in ["gpt-6.1-terra", "other-model"] {
            let body = to_value(chat_request(model, &[], "", vec![])).unwrap();
            assert_eq!(body["model"], model);
            if model == "gpt-6.1-terra" {
                assert_eq!(body["reasoning"]["effort"], "low");
            } else {
                assert!(body.get("reasoning").is_none());
            }
        }
    }

    #[test]
    fn chat_streams_only_the_supplied_conversation_without_storage() {
        let messages = [
            Message { role: Role::User, content: "Hello".into() },
            Message { role: Role::Assistant, content: "Hi!".into() },
            Message { role: Role::User, content: "日本語で".into() },
        ];
        let body = to_value(chat_request(
            "test-model",
            &messages,
            &chat_instructions("local preference"),
            vec![],
        ))
        .unwrap();
        let instructions = body["instructions"].as_str().unwrap();
        assert!(instructions.contains("propose_edits"));
        assert!(instructions.ends_with("local preference"));
        assert_eq!(body["store"], false);
        assert_eq!(body["stream"], true);
        assert_eq!(
            body["input"],
            json!([
                {"role": "user", "content": "Hello"},
                {"role": "assistant", "content": "Hi!"},
                {"role": "user", "content": "日本語で"}
            ])
        );
    }

    #[test]
    fn replay_preserves_unknown_json_and_decodes_escaped_tool_arguments() {
        let unknown = r#"{"type":"future", "data":[1.200e+3,"\u96e8"]}"#;
        let tool = r#"{"type":"function_call","call_id":"1","name":"search","arguments":"{\"query\":\"雨\"}"}"#;
        let stream = format!(
            "data: {{\"response\":{{\"output\":[{unknown},{tool}]}},\"type\":\"response.completed\"}}\n\n"
        );
        let (items, _) = read_chat(stream.as_bytes(), |_| panic!()).unwrap();
        let mut request = chat_request("test", &[], "", vec![]);
        assert!(
            continue_chat(&mut request, items, &mut |_, name, args| {
                assert_eq!(name, "search");
                assert_eq!(args, r#"{"query":"雨"}"#);
                RawValue::NULL.to_owned()
            })
            .unwrap()
        );
        assert!(serde_json::to_string(&request).unwrap().contains(unknown));
    }

    #[test]
    fn tool_only_turn_replays_reasoning_and_matches_call_id() {
        let output = json!([{"type":"reasoning","encrypted_content":"opaque"},
            {"type":"function_call","name":"read_selection","call_id":"c1","arguments":"{}"}]);
        let event = json!({"type":"response.completed","response":{"output":output}});
        let stream = format!("data: {event}\n\n");
        let (items, usage) = read_chat(stream.as_bytes(), |_| panic!()).unwrap();
        assert_eq!(usage, None);
        let mut request = chat_request("test", &[], "", vec![]);
        assert!(
            continue_chat(&mut request, items, &mut |namespace, name, _| {
                assert_eq!(namespace, None);
                assert_eq!(name, "read_selection");
                serde_json::value::to_raw_value("雨").unwrap()
            })
            .unwrap()
        );
        let request = to_value(request).unwrap();
        assert_eq!(request["input"][0], output[0]);
        assert_eq!(request["input"][1], output[1]);
        assert_eq!(
            request["input"][2],
            json!({"type":"function_call_output","call_id":"c1","output":"\"雨\""})
        );
    }

    const DELTA: &str =
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"こんにちは\"}\n\n";

    #[test]
    fn context_uses_reported_total_and_only_known_windows() {
        let event = json!({"type":"response.completed", "response":{"usage":{
            "input_tokens": 100000, "output_tokens": 2400, "total_tokens": 102400
        }}});
        let stream = format!("{DELTA}data: {event}\n\n");
        let (_, tokens) = read_chat(stream.as_bytes(), |_| true).unwrap();
        assert_eq!(tokens, Some(102400));
        assert_eq!(context_fraction("gpt-4o", tokens.unwrap()), Some(0.8));
        assert_eq!(context_fraction(DEFAULT_MODEL, 525000), Some(0.5));
        assert_eq!(context_fraction("gpt-6.1-terra-custom", 525000), None);
    }

    #[test]
    fn chat_delivers_only_text_deltas_until_completed() {
        let stream = format!(
            ": heartbeat\n\ndata: {{\"type\":\"response.created\"}}\n\n{DELTA}\
             data: {{\"type\":\"other\",\"delta\":{{}}}}\n\n\
             data: {{\"delta\":\"猫\\n\\u2603\",\"type\":\"response.output_text.delta\"}}\n\n\
             event: response.output_text.delta\r\ndata: {{\"type\":\"response.output_text.delta\",\r\n\
             data: \"delta\":\"！\"}}\r\n\r\ndata: {{\"type\":\"response.completed\"}}\n\n{DELTA}"
        );
        let mut parts = Vec::new();
        read_chat(BufReader::with_capacity(1, stream.as_bytes()), |part| {
            parts.push(part.to_owned());
            true
        })
        .unwrap();
        assert_eq!(parts, ["こんにちは", "猫\n☃", "！"]);
    }

    #[test]
    fn chat_stops_immediately_when_cancelled() {
        let mut calls = 0;
        read_chat(DELTA.repeat(2).as_bytes(), |_| {
            calls += 1;
            false
        })
        .unwrap();
        assert_eq!(calls, 1);
    }

    #[test]
    fn partial_replies_report_errors_without_echoing_server_content() {
        assert!(read_chat(DELTA.as_bytes(), |_| true).is_err());
        for ending in [
            "[DONE]",
            "private malformed data",
            r#"{"type":1}"#,
            r#"{"type":"response.output_text.delta","delta":null}"#,
            r#"{"type":"response.output_text.delta"}"#,
            r#"{"type":"response.refusal.done"}"#,
            r#"{"type":"response.incomplete"}"#,
            r#"{"type":"response.failed","response":{"error":"private"}}"#,
            r#"{"type":"error","message":"private"}"#,
            r#"{"type":"response.refusal.delta","delta":"private"}"#,
        ] {
            let stream =
                format!("{DELTA}data: {ending}\n\ndata: {{\"type\":\"response.completed\"}}\n\n");
            let mut partial = String::new();
            let error = read_chat(stream.as_bytes(), |text| {
                partial.push_str(text);
                true
            })
            .unwrap_err();
            assert_eq!(partial, "こんにちは");
            assert!(!error.contains("private"));
        }
    }

    #[test]
    fn output_text_rejects_refusals_and_incomplete_responses() {
        let completed = |kind, text| {
            from_value(json!({"status": "completed", "output": [{"type": "message", "role": "assistant", "content": [{"type": kind, "text": text}]}]})).unwrap()
        };
        assert_eq!(output_text(&completed("output_text", "本文")).unwrap(), "本文");
        assert!(output_text(&completed("refusal", "")).is_err());
        assert!(output_text(&from_value(json!({"status": "incomplete"})).unwrap()).is_err());
    }
}
