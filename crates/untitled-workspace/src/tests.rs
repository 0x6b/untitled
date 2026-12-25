use std::{
    io::{Error, ErrorKind, Result},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use rmcp::{
    ClientLifecycleMode,
    ClientLifecycleMode::Discover,
    ClientServiceExt, RoleServer,
    model::{CallToolRequestParams, CallToolResponse, ElicitationCapability},
    transport::Transport,
};
use serde::Deserialize;
use serde_json::{Value, from_str, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, duplex},
    join,
    sync::{
        mpsc,
        mpsc::{Receiver, Sender},
    },
    try_join,
};

use super::*;
use crate::{
    protocol::{VERSION, client_config},
    transport::{CHUNK, MAX_FRAME, MAX_MESSAGE, read_message, transport},
};

fn request(name: &str, args: Value) -> Result<CallToolRequestParams> {
    let Value::Object(args) = args else { return Err(ErrorKind::InvalidInput.into()) };
    super::request(name, args)
}

fn channel() -> (Sender<Event>, Receiver<Event>) {
    mpsc::channel(1)
}

async fn trusted() -> Result<()> {
    Ok(())
}

fn discover() -> ClientLifecycleMode {
    Discover { preferred_versions: vec![VERSION] }
}

#[test]
fn local_reads_validate_before_dispatch_and_preserve_large_responses() -> Result<()> {
    for (name, args) in [("files", json!({})), ("save", json!({})), ("ed", json!({}))] {
        assert!(local_read::<_, ()>(name, args, |_| panic!("unexpected dispatch")).is_err());
    }
    let args = json!({"project":"id", "query":"春"});
    let response = "春\n".repeat(32_768);
    let result = local_read("search", args.clone(), |received| {
        assert_eq!(json!(received), args);
        Ok(response.as_str())
    })?;
    assert!(std::ptr::eq(result, response.as_str()));
    Ok(())
}

#[test]
fn nested_local_calls_keep_their_own_replies() -> Result<()> {
    let ping = |n: u32| local_read("projects", json!({}), |_| Ok(n));
    assert_eq!(ping(1)?, 1);
    assert_eq!(local_read("projects", json!({}), |_| Ok(ping(7)? + 5))?, 12);
    assert_eq!(ping(4)?, 4);
    Ok(())
}

#[test]
fn local_document_calls_preserve_failures_without_replaying_writes() -> Result<()> {
    assert_eq!(local_read("projects", json!({}), |_| Ok(1))?, 1);
    let mut calls = 0;
    let args = json!({"project":"book","path":"draft.md","text":"春","base":null});
    let error = local_document::<_, ()>("save", args.clone(), |input| {
        calls += 1;
        assert_eq!(json!(input), args);
        Err(ErrorKind::AlreadyExists.into())
    })
    .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::AlreadyExists);
    assert_eq!(local_read("projects", json!({}), |_| Ok(2))?, 2);
    assert_eq!(calls, 1);
    for (name, args) in [
        ("save", json!({"project":"book","path":"draft.md","text":"春"})),
        ("history", json!({"project":"book","path":"draft.md","base":"v","history":{}})),
        ("commit", json!({})),
    ] {
        assert!(local_document::<_, ()>(name, args, |_| panic!("unexpected dispatch")).is_err());
    }
    Ok(())
}

#[tokio::test]
async fn first_frame_calls_the_tool_with_inline_metadata() -> Result<()> {
    let (a, b) = duplex(1024);
    let peer = async move {
        let mut stream = BufReader::new(b);
        let mut line = String::new();
        stream.read_line(&mut line).await?;
        let call: Value = from_str(&line)?;
        assert_eq!(call["method"], "tools/call");
        let meta = &call["params"]["_meta"];
        assert_eq!(meta["io.modelcontextprotocol/protocolVersion"], "2026-07-28");
        assert!(meta["io.modelcontextprotocol/clientCapabilities"].is_object());
        let reply = json!({"jsonrpc":"2.0", "id":call["id"], "result":{
            "resultType":"complete", "content":[{"type":"text", "text":"[]"}]
        }});
        stream.write_all(format!("{reply}\n").as_bytes()).await
    };
    let call = request("projects", json!({}))?;
    let (result, ()) = try_join!(client(a, call, trusted), peer)?;
    assert_eq!(result.json::<Value>()?, json!([]));
    Ok(())
}

#[tokio::test]
async fn commit_continuation_preserves_arguments_but_changes_rpc_id() -> Result<()> {
    let args = json!({"project":"book","path":"春.md","message":"春"});
    let mut next = request("commit", args.clone())?;
    let mut first_id = Value::Null;
    for resume in [false, true] {
        let (a, incoming) = duplex(4096);
        let (outgoing, b) = duplex(4096);
        let (tx, mut rx) = channel();
        let relay = async {
            let mut reader = BufReader::new(incoming);
            let mut writer = BufReader::new(outgoing);
            loop {
                let mut line = String::new();
                assert_ne!(reader.read_line(&mut line).await?, 0);
                let frame: Value = from_str(&line)?;
                writer.write_all(line.as_bytes()).await?;
                line.clear();
                assert_ne!(writer.read_line(&mut line).await?, 0);
                reader.write_all(line.as_bytes()).await?;
                if frame["method"] == "tools/call" {
                    let reply: Value = from_str(&line)?;
                    assert_eq!(frame["params"]["name"], "commit");
                    assert_eq!(frame["params"]["arguments"], args);
                    if resume {
                        assert_ne!(frame["id"], first_id);
                        assert_eq!(frame["params"]["requestState"], "opaque\nstate");
                        assert_eq!(
                            frame["params"]["inputResponses"]["commit"],
                            json!({"action":"cancel"})
                        );
                    } else {
                        first_id = frame["id"].clone();
                        assert_eq!(reply["result"]["resultType"], "input_required");
                    }
                    return Ok::<_, Error>(());
                }
            }
        };
        let editor = async {
            let Some(Event::Request { reply, .. }) = rx.recv().await else { panic!() };
            reply
                .send(Ok(Output::Repository(RepositoryReply {
                    display: "diff".into(),
                    token: Some("opaque\nstate".into()),
                })))
                .unwrap();
        };
        let (result, served, relayed, ()) =
            join!(client(a, next, trusted), server(b, "node-a", &tx, trusted), relay, editor);
        served?;
        relayed?;
        let review = result?.review()?;
        if resume {
            assert!(review.state.is_none());
            break;
        }
        let mut answer = args.clone();
        answer["state"] = json!(review.state.unwrap());
        answer["decision"] = json!("cancel");
        next = request("answer-commit", answer)?;
    }
    Ok(())
}

#[test]
fn commit_decisions_require_exact_action_and_content_shapes() -> Result<()> {
    use rmcp::model::ElicitationAction::{Accept, Cancel, Decline};

    let decide = |answer| approval::decision(&[("commit".into(), answer)].into());
    for (answer, expected) in [
        (json!({"action":"accept","content":{"approve":true}}), Accept),
        (json!({"action":"accept","content":{"approve":false}}), Decline),
        (json!({"action":"decline"}), Decline),
        (json!({"action":"cancel"}), Cancel),
    ] {
        assert_eq!(decide(answer).unwrap(), expected);
    }
    for answer in [
        json!({"action":"accept"}),
        json!({"action":"accept","content":[true]}),
        json!({"action":"accept","content":{"approve":"true"}}),
        json!({"action":"accept","content":{"approve":true,"other":false}}),
        json!({"action":"decline","content":null}),
        json!({"action":"cancel","content":{}}),
        json!({"action":{"cancel":null}}),
        json!({"action":"approve"}),
    ] {
        assert!(decide(answer).is_err());
    }
    for decision in [json!(false), json!("yes"), json!({"accept":null})] {
        assert!(request("answer-commit", json!({"state":"s", "decision":decision})).is_err());
    }
    let call = request("answer-commit", json!({"state":"s", "decision":"accept"}))?;
    assert_eq!(
        call.input_responses.unwrap()["commit"],
        json!({"action":"accept","content":{"approve":true}})
    );
    Ok(())
}

#[tokio::test]
async fn commit_requires_form_support_and_an_explicit_boolean() -> Result<()> {
    let args = json!({"project":"book","path":"春.md","message":"春"});
    for capable in [false, true] {
        let (a, b) = duplex(2048);
        let (tx, mut rx) = channel();
        let caller = async {
            let mut config = client_config();
            if capable {
                config.capabilities.elicitation =
                    Some(ElicitationCapability::new().with_form(Default::default()));
            }
            let client = config.serve_with_lifecycle(a, discover()).await.unwrap();
            let call = request("commit", args.clone()).unwrap();
            let response = client.call_tool_once(call.clone()).await.unwrap();
            if capable {
                let CallToolResponse::InputRequired(input) = response else { panic!() };
                assert_eq!(
                    json!(approval::preview(input).unwrap()),
                    json!({"state":"opaque", "display":"diff"})
                );
            } else {
                let CallToolResponse::Complete(result) = response else { panic!() };
                assert_eq!(result.content[0].as_text().unwrap().text, r#"{"display":"diff"}"#);
            }
            let answer = if capable {
                json!({"action":"accept","content":{}})
            } else {
                json!({"action":"accept","content":{"approve":true}})
            };
            let invalid = call
                .with_request_state("opaque".to_owned())
                .with_input_responses([("commit".into(), answer)].into());
            assert!(matches!(
                client.call_tool_once(invalid).await,
                Err(rmcp::ServiceError::McpError(_))
            ));
        };
        let editor = async {
            let Some(Event::Request { request, reply, .. }) = rx.recv().await else { panic!() };
            let Request::Review(review) = *request else { panic!() };
            assert_eq!(json!(review)["preview_only"], !capable);
            reply
                .send(Ok(Output::Repository(RepositoryReply {
                    display: "diff".into(),
                    token: Some("opaque".into()),
                })))
                .unwrap();
            drop(rx);
        };
        let ((), served, ()) = join!(caller, server(b, "node-a", &tx, trusted), editor);
        served?;
    }
    Ok(())
}

#[tokio::test]
async fn acknowledged_change_identifies_the_authenticated_sender_without_a_tool_call() -> Result<()>
{
    let (a, b) = duplex(128);
    let (tx, mut rx) = channel();
    let (sent, served) =
        join!(client(a, Outbound::Changed, trusted), server(b, "node-a", &tx, trusted));
    assert!(matches!(sent?, Reply::Changed));
    served?;
    assert!(matches!(rx.try_recv(), Ok(Event::Changed(peer)) if peer == "node-a"));
    Ok(())
}

#[tokio::test]
async fn duplex_tool_calls_return_json_and_errors() -> Result<()> {
    for fail in [false, true] {
        let (a, b) = duplex(7);
        let (tx, mut rx) = channel();
        let args = json!({"project":"book","path":"春.md"});
        let call = request("read", args.clone())?;
        let editor = async {
            let Some(Event::Request { peer, request, reply }) = rx.recv().await else { panic!() };
            let Request::Read(read) = *request else { panic!() };
            assert_eq!(peer, "node-a");
            assert_eq!(json!(read), args);
            reply
                .send(if fail {
                    Err(Error::other("read failed"))
                } else {
                    Output::json(json!([42, "a\nb"]))
                })
                .unwrap();
        };
        let (result, served, ()) =
            join!(client(a, call, trusted), server(b, "node-a", &tx, trusted), editor);
        served?;
        if fail {
            assert_eq!(result.unwrap_err().to_string(), "read failed");
        } else {
            assert_eq!(result?.json::<Value>()?, json!([42, "a\nb"]));
        }
    }
    Ok(())
}

#[tokio::test]
async fn remote_catalog_advertises_only_peer_tools_and_checks_arguments() -> Result<()> {
    let (a, b) = duplex(128);
    let (tx, mut rx) = channel();
    let caller = async move {
        let client = client_config()
            .serve_with_lifecycle(a, discover())
            .await
            .map_err(Error::other)?;
        assert_eq!(client.peer_info().unwrap().protocol_version, VERSION);
        assert!(client.peer_info().unwrap().capabilities.tools.is_some());
        let mut tools = client.list_all_tools().await.map_err(Error::other)?;
        tools.sort_by(|a, b| a.name.cmp(&b.name));
        let names: Vec<_> = tools.iter().map(|tool| tool.name.as_ref()).collect();
        assert_eq!(
            names,
            [
                "commit",
                "commit_status",
                "create",
                "ed",
                "ed_settings",
                "files",
                "history",
                "history_page",
                "image",
                "ime",
                "move",
                "paste_image",
                "projects",
                "read",
                "revision",
                "save",
                "scratch",
                "search",
                "versions"
            ]
        );
        for tool in &tools {
            assert!(!tool.description.as_deref().unwrap().is_empty());
            assert_eq!(tool.input_schema["type"], "object");
        }
        let save = tools.iter().find(|tool| tool.name == "save").unwrap();
        assert_eq!(
            save.description.as_deref().unwrap().trim(),
            include_str!("tools/save.md").trim()
        );
        let schema = &save.input_schema;
        for key in ["project", "path", "base", "text"] {
            assert!(schema["required"].as_array().unwrap().contains(&json!(key)), "{schema:?}");
        }
        assert_eq!(schema["properties"]["base"]["type"], json!(["string", "null"]));
        for (name, args) in [
            ("read_document", json!({})),
            ("history", json!({"operation":"checkpoint", "ticket":1})),
            ("save", json!({"project":"book","path":"new.md","base":null,"ticket":1})),
            ("save", json!({"project":"book","path":"new.md","text":"x"})),
        ] {
            let call =
                CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone());
            match client.call_tool_once(call).await {
                Err(rmcp::ServiceError::McpError(_)) => (),
                Ok(CallToolResponse::Complete(result)) => assert_eq!(result.is_error, Some(true)),
                other => panic!("Unexpected {name} result: {other:?}"),
            }
        }
        Ok::<_, Error>(())
    };
    try_join!(caller, server(b, "a", &tx, trusted))?;
    assert!(rx.try_recv().is_err());
    Ok(())
}

#[tokio::test]
async fn rejects_calls_without_inline_metadata() -> Result<()> {
    let (mut a, b) = duplex(1024);
    let (tx, mut rx) = channel();
    a.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"projects\"}}\n").await?;
    a.shutdown().await?;
    let _ = server(b, "a", &tx, trusted).await;
    assert!(rx.try_recv().is_err());
    Ok(())
}

#[tokio::test]
async fn changed_identity_blocks_dispatch_and_reply() -> Result<()> {
    for revoke_before_call in [true, false] {
        let (a, b) = duplex(1024);
        let (tx, mut rx) = channel();
        let allowed = Arc::new(AtomicBool::new(true));
        let identity = allowed.clone();
        let check = move || {
            let valid = identity.load(Ordering::SeqCst);
            async move { if valid { Ok(()) } else { Err(ErrorKind::PermissionDenied.into()) } }
        };
        let caller = async {
            let client = client_config()
                .serve_with_lifecycle(a, discover())
                .await
                .map_err(Error::other)?;
            if revoke_before_call {
                allowed.store(false, Ordering::SeqCst);
            }
            let call = client.call_tool_once(request("projects", json!({}))?);
            let editor = async {
                if !revoke_before_call {
                    let Some(Event::Request { reply, .. }) = rx.recv().await else { panic!() };
                    allowed.store(false, Ordering::SeqCst);
                    reply.send(Output::json("private")).unwrap();
                }
            };
            let (result, ()) = join!(call, editor);
            assert!(result.is_err());
            Ok::<_, Error>(())
        };
        let (result, _) = join!(caller, server(b, "a", &tx, check));
        result?;
        assert!(rx.try_recv().is_err());
    }
    Ok(())
}

#[tokio::test]
async fn enforces_frame_limits_in_both_directions() {
    let (mut a, b) = duplex(65536);
    let mut wire = transport::<RoleServer, _>(b, trusted);
    let send = async {
        let _ = a.write_all(&vec![b' '; MAX_FRAME]).await;
    };
    let ((), received) = join!(send, wire.receive());
    assert!(received.is_none());
    for malformed in [format!("!{}\n", MAX_MESSAGE + 1), format!("!{MAX_FRAME}\n{{}}\n")] {
        assert!(
            read_message(&mut malformed.as_bytes(), &mut Vec::new())
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn interrupted_chunked_request_never_reaches_the_editor() {
    let (mut a, b) = duplex(65536);
    let (tx, mut rx) = channel();
    let send = async move {
        a.write_all(format!("!{MAX_FRAME}\n").as_bytes()).await.unwrap();
        a.write_all(&vec![b' '; CHUNK]).await.unwrap();
        a.write_all(b"\n{\"jsonrpc\":").await.unwrap();
    };
    let _ = join!(send, server(b, "a", &tx, trusted));
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn losing_authorization_during_upload_stops_before_the_next_chunk() -> Result<()> {
    let (a, b) = duplex(65536);
    let allowed = Arc::new(AtomicBool::new(true));
    let flag = allowed.clone();
    let check = move || {
        let valid = flag.load(Ordering::SeqCst);
        async move { if valid { Ok(()) } else { Err(ErrorKind::PermissionDenied.into()) } }
    };
    let call = request(
        "history",
        json!({"project":"book","path":"a.md","base":"base","history":{"nodes":["x".repeat(MAX_FRAME)]}}),
    )?;
    let reader = async move {
        let mut wire = BufReader::new(b);
        let mut header = String::new();
        wire.read_line(&mut header).await?;
        assert!(header.starts_with('!'));
        // Force a blocked write, then revoke access before draining chunk one.
        let mut first = [0; 1];
        wire.read_exact(&mut first).await?;
        allowed.store(false, Ordering::SeqCst);
        let mut rest = Vec::new();
        wire.take(CHUNK as u64 + 1).read_to_end(&mut rest).await?;
        assert_eq!(rest.len(), CHUNK); // remaining bytes plus LF
        assert_eq!(rest.last(), Some(&b'\n'));
        Ok::<_, Error>(())
    };
    let (result, received) = join!(client(a, call, check), reader);
    assert!(result.is_err());
    received
}

#[test]
fn history_uploads_never_treat_a_broken_manifest_as_an_inline_graph() {
    let mut args = json!({"project":"book","path":"a.md","base":"v",
        "history":{"undo_len":0,"nodes":[],"transfer":"digest"}});
    assert!(History::deserialize(&args).is_err());
    args["history"] = json!({"transfer":"digest","total":1024});
    let request = History::deserialize(&args).unwrap();
    assert!(matches!(request.history, untitled_sync::Snapshot::Paged(_)));
    assert!(request.history.inline().is_err());
}

#[tokio::test]
async fn large_history_round_trips_as_one_call_even_across_utf8_boundaries() -> Result<()> {
    let (a, b) = duplex(65536);
    let (tx, mut rx) = channel();
    let text = "春".repeat(MAX_FRAME / 3 + 1);
    let call = request(
        "history",
        json!({"project":"book","path":"a.md","base":"base","draft_text":text,
            "history":{"undo_len":0,"nodes":[]}}),
    )?;
    let editor = async {
        let Some(Event::Request { request, reply, .. }) = rx.recv().await else { panic!() };
        let Request::History(history) = *request else { panic!() };
        assert_eq!(history.draft_text.as_deref(), Some(text.as_str()));
        assert_eq!(history.history.inline().unwrap().node_ids().len(), 0);
        reply.send(Output::json(history.draft_text)).unwrap();
    };
    let (result, served, ()) =
        join!(client(a, call, trusted), server(b, "node-a", &tx, trusted), editor);
    served?;
    assert_eq!(result?.json::<String>()?, text);
    assert!(rx.try_recv().is_err());
    Ok(())
}
