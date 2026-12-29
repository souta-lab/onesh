//! P0 API verification against a local mock (no external API calls / billing).
//!
//! Exercises 100 consecutive bash tool calls through the provider adapter,
//! validating stream completion, unique tool-call IDs, tool result ID matching,
//! usage/cache statistics, protocol error detection, and retry behavior.

mod common;

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};

use common::{
    sse_delta, sse_done, sse_text_stream, sse_tool_call_stream, MockResponse, MockServer,
};
use onesh::config::ResolvedModel;
use onesh::provider::{ChatMessage, ProviderClient, StreamEvent, Usage};
use serde_json::{json, Value};

fn mock_model(base_url: String) -> ResolvedModel {
    ResolvedModel {
        provider: "mock".into(),
        model: "mock-model".into(),
        full_id: "mock/mock-model".into(),
        base_url,
        api: "openai".into(),
        context_limit: 128_000,
        max_output: Some(4096),
        input_cost: None,
        output_cost: None,
        cache_read_cost: None,
        native_compaction: false,
        verified: false,
        reasoning: None,
        api_key_env: None,
        auth: "none".into(),
        auth_command: None,
        headers: BTreeMap::new(),
        send_reasoning_content: false,
        reasoning_effort: None,
        thinking: None,
        max_tokens: None,
    }
}

#[tokio::test]
async fn configured_reasoning_request_parameters_are_forwarded() {
    let server = MockServer::start(|_, _| MockResponse::sse(sse_text_stream("ok", None))).await;
    let mut configured = mock_model(server.base_url.clone());
    configured.reasoning_effort = Some("high".into());
    configured.thinking = Some(true);
    configured.max_tokens = Some(384_000);
    let client = ProviderClient::new(configured, 0, None)
        .await
        .expect("client");
    let _ = client
        .chat_fixed(&[ChatMessage::user("hi")])
        .await
        .expect("configured response");
    let default_client = ProviderClient::new(mock_model(server.base_url.clone()), 0, None)
        .await
        .expect("default client");
    let _ = default_client
        .chat_fixed(&[ChatMessage::user("hi")])
        .await
        .expect("default response");
    let reqs = server.requests();
    assert_eq!(reqs.len(), 2);
    let configured_body = reqs[0].body_json.as_ref().expect("configured body");
    assert_eq!(configured_body["reasoning_effort"], "high");
    assert_eq!(configured_body["thinking"]["type"], "enabled");
    assert_eq!(configured_body["max_tokens"], 384_000);
    let default_body = reqs[1].body_json.as_ref().expect("default body");
    assert!(default_body.get("reasoning_effort").is_none());
    assert!(default_body.get("thinking").is_none());
    assert!(default_body.get("max_tokens").is_none());
    server.stop().await;
}

#[tokio::test]
async fn streaming_callback_reports_content_deltas() {
    let events = vec![
        sse_delta("Hel"),
        sse_delta("lo"),
        format!(
            "data: {}\n\n",
            json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]})
        ),
        sse_done(),
    ];
    let server = MockServer::start(move |_, _| MockResponse::sse(events.clone())).await;
    let client = ProviderClient::new(mock_model(server.base_url.clone()), 0, None)
        .await
        .expect("client");
    let seen = Arc::new(Mutex::new(Vec::<StreamEvent>::new()));
    let sink = seen.clone();
    let resp = client
        .chat_fixed_streaming(&[ChatMessage::user("hello")], &move |ev| {
            sink.lock().unwrap().push(ev);
        })
        .await
        .expect("streamed response");
    assert_eq!(
        resp.message.content.as_deref(),
        Some("Hello"),
        "full response content must still be collected"
    );
    let events = seen.lock().unwrap().clone();
    assert_eq!(events.first(), Some(&StreamEvent::Reset));
    assert!(
        events.contains(&StreamEvent::Delta("Hel".into()))
            && events.contains(&StreamEvent::Delta("lo".into())),
        "deltas must be forwarded live: {events:?}"
    );
    server.stop().await;
}

#[tokio::test]
async fn p0_100_consecutive_bash_tool_calls_mock() {
    const N: usize = 100;
    let server = MockServer::start(|idx, _req| {
        if idx < N {
            let command = format!("echo step-{idx}");
            let args = json!({"command": command}).to_string();
            // Alternate cache reporting styles to exercise both DeepSeek and
            // OpenAI-compatible usage fields.
            let usage = if idx % 2 == 0 {
                json!({
                    "prompt_tokens": 1000 + idx,
                    "completion_tokens": 20,
                    "total_tokens": 1020 + idx,
                    "prompt_cache_hit_tokens": 800,
                    "prompt_cache_miss_tokens": 200 + idx
                })
            } else {
                json!({
                    "prompt_tokens": 1000 + idx,
                    "completion_tokens": 20,
                    "total_tokens": 1020 + idx,
                    "prompt_tokens_details": {"cached_tokens": 900}
                })
            };
            let events = sse_tool_call_stream(
                &format!("call-{idx}"),
                "bash",
                &args,
                idx % 3 == 0,
                Some(&format!("thinking about step {idx}")),
                Some(usage),
            );
            MockResponse::Sse {
                events,
                delay_ms: 0,
            }
        } else {
            let events = sse_text_stream(
                "All 100 steps completed.",
                Some(json!({
                    "prompt_tokens": 2000,
                    "completion_tokens": 5,
                    "total_tokens": 2005,
                    "prompt_cache_hit_tokens": 1900,
                    "prompt_cache_miss_tokens": 100
                })),
            );
            MockResponse::Sse {
                events,
                delay_ms: 0,
            }
        }
    })
    .await;

    let client = ProviderClient::new(mock_model(server.base_url.clone()), 1, None)
        .await
        .expect("client");

    let mut messages = vec![ChatMessage::user("Run 100 deterministic commands.")];
    let mut ids = HashSet::new();
    let mut total_usage = Usage::default();
    let mut last_assistant_ids: Vec<String> = Vec::new();
    let mut total_chunks = 0usize;

    for i in 0..N {
        let resp = client
            .chat_fixed(&messages)
            .await
            .unwrap_or_else(|e| panic!("round {i} failed: {e}"));
        assert!(
            resp.streamed_chunks >= 3,
            "stream chunks: {}",
            resp.streamed_chunks
        );
        total_chunks += resp.streamed_chunks;
        assert_eq!(resp.finish_reason.as_deref(), Some("tool_calls"));
        let calls = resp
            .message
            .tool_calls
            .clone()
            .unwrap_or_else(|| panic!("round {i}: missing tool calls"));
        assert_eq!(calls.len(), 1);
        let call = &calls[0];
        assert_eq!(call.id, format!("call-{i}"), "round {i}: id mismatch");
        assert!(
            ids.insert(call.id.clone()),
            "round {i}: duplicate id {}",
            call.id
        );
        assert_eq!(call.function.name, "bash");
        let parsed: Value = serde_json::from_str(&call.function.arguments).unwrap();
        assert_eq!(parsed["command"], format!("echo step-{i}"));
        assert_eq!(
            resp.message.reasoning_content.as_deref(),
            Some(format!("thinking about step {i}").as_str())
        );
        let usage = resp
            .usage
            .unwrap_or_else(|| panic!("round {i}: missing usage"));
        assert_eq!(usage.input_tokens, Some(1000 + i as u64));
        assert_eq!(usage.output_tokens, Some(20));
        assert!(usage.cache_hit_tokens.is_some() && usage.cache_miss_tokens.is_some());
        let hit = usage.cache_hit_tokens.unwrap();
        let miss = usage.cache_miss_tokens.unwrap();
        assert_eq!(
            hit + miss,
            usage.input_tokens.unwrap(),
            "round {i}: cache hit+miss must equal input when both reported"
        );
        total_usage.accumulate(&usage);

        let assistant = resp.message.clone();
        last_assistant_ids = calls.iter().map(|c| c.id.clone()).collect();

        // Simulate executing the deterministic command via shell semantics (echo).
        let output = format!("step-{i}\n");
        messages.push(assistant);
        for c in &calls {
            messages.push(ChatMessage::tool(c.id.clone(), output.clone()));
        }
    }
    assert_eq!(ids.len(), N, "expected {N} unique tool-call ids");

    // Final response after 100 tool calls.
    let final_resp = client.chat_fixed(&messages).await.expect("final response");
    assert_eq!(final_resp.finish_reason.as_deref(), Some("stop"));
    assert!(final_resp.message.tool_calls.is_none());
    assert_eq!(
        final_resp.message.content.as_deref(),
        Some("All 100 steps completed.")
    );
    let final_usage = final_resp.usage.unwrap();
    total_usage.accumulate(&final_usage);
    assert_eq!(total_usage.input_tokens, Some(100 * 1000 + 4950 + 2000));
    assert_eq!(total_usage.output_tokens, Some(100 * 20 + 5));

    // Verify the mock saw every request with unique tool-call IDs and that each
    // tool result referenced the immediately preceding assistant call ID.
    let reqs = server.requests();
    assert_eq!(reqs.len(), N + 1);
    for (i, req) in reqs.iter().enumerate() {
        let body = req.body_json.as_ref().expect("json body");
        assert_eq!(body["model"], "mock-model");
        assert_eq!(body["tools"][0]["function"]["name"], "bash");
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs[0]["role"], "system");
        // Fixed system prompt must not contain dynamic state.
        let sys = msgs[0]["content"].as_str().unwrap();
        assert!(sys.starts_with("You are an agent in a minimal loop:"));
        if i > 0 {
            let last = msgs.last().unwrap();
            assert_eq!(last["role"], "tool", "request {i}");
            assert_eq!(
                last["tool_call_id"].as_str().unwrap(),
                format!("call-{}", i - 1),
                "request {i}: tool result id mismatch"
            );
            assert_eq!(last["content"], format!("step-{}\n", i - 1));
            // Re-sent assistant message must carry both the call ID and name.
            let asst = &msgs[msgs.len() - 2];
            assert_eq!(asst["role"], "assistant");
            assert_eq!(asst["tool_calls"][0]["id"], format!("call-{}", i - 1));
            assert_eq!(asst["tool_calls"][0]["function"]["name"], "bash");
        }
    }
    let hit_total = total_usage.cache_hit_tokens.unwrap();
    let miss_total = total_usage.cache_miss_tokens.unwrap();
    assert_eq!(hit_total + miss_total, total_usage.input_tokens.unwrap());
    let hit_rate = total_usage.cache_hit_rate().unwrap();
    assert!(hit_rate > 0.5 && hit_rate < 1.0);
    assert!(total_chunks >= N * 3);
    assert_eq!(last_assistant_ids.len(), 1);
    eprintln!(
        "P0 mock API: {} tool calls, input={:?}, output={:?}, cache_hit={:?}, cache_miss={:?}, hit_rate={:.4}, chunks={}",
        N,
        total_usage.input_tokens,
        total_usage.output_tokens,
        total_usage.cache_hit_tokens,
        total_usage.cache_miss_tokens,
        hit_rate,
        total_chunks
    );
    server.stop().await;
}

#[tokio::test]
async fn protocol_errors_detected() {
    // Missing tool-call id.
    let server = MockServer::start(|_, _| {
        let events = vec![
            format!(
                "data: {}\n\n",
                json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"type":"function","function":{"name":"bash","arguments":"{}"}}]}}]})
            ),
            format!("data: {}\n\n", json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]})),
            sse_done(),
        ];
        MockResponse::sse(events)
    })
    .await;
    let client = ProviderClient::new(mock_model(server.base_url.clone()), 0, None)
        .await
        .unwrap();
    let err = client
        .chat_fixed(&[ChatMessage::user("hi")])
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("missing an id"), "{err}");
    server.stop().await;

    // Duplicate tool-call IDs.
    let server = MockServer::start(|_, _| {
        let events = vec![
            format!(
                "data: {}\n\n",
                json!({"choices":[{"index":0,"delta":{"tool_calls":[
                    {"index":0,"id":"dup","type":"function","function":{"name":"bash","arguments":"{}"}}
                ]}}]})
            ),
            format!(
                "data: {}\n\n",
                json!({"choices":[{"index":0,"delta":{"tool_calls":[
                    {"index":1,"id":"dup","type":"function","function":{"name":"bash","arguments":"{}"}}
                ]}}]})
            ),
            format!("data: {}\n\n", json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]})),
            sse_done(),
        ];
        MockResponse::sse(events)
    })
    .await;
    let client = ProviderClient::new(mock_model(server.base_url.clone()), 0, None)
        .await
        .unwrap();
    let err = client
        .chat_fixed(&[ChatMessage::user("hi")])
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("duplicate tool_call id"), "{err}");
    server.stop().await;

    // Stream ends without [DONE].
    let server = MockServer::start(|_, _| {
        MockResponse::sse(vec![format!(
            "data: {}\n\n",
            json!({"choices":[{"index":0,"delta":{"content":"partial"},"finish_reason":"stop"}]})
        )])
    })
    .await;
    let client = ProviderClient::new(mock_model(server.base_url.clone()), 0, None)
        .await
        .unwrap();
    let err = client
        .chat_fixed(&[ChatMessage::user("hi")])
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("before [DONE]"), "{err}");
    server.stop().await;

    // Changed tool-call ID mid-stream.
    let server = MockServer::start(|_, _| {
        let events = vec![
            format!(
                "data: {}\n\n",
                json!({"choices":[{"index":0,"delta":{"tool_calls":[
                    {"index":0,"id":"a","type":"function","function":{"name":"bash","arguments":""}}
                ]}}]})
            ),
            format!(
                "data: {}\n\n",
                json!({"choices":[{"index":0,"delta":{"tool_calls":[
                    {"index":0,"id":"b","function":{"arguments":"{}"}}
                ]}}]})
            ),
            sse_done(),
        ];
        MockResponse::sse(events)
    })
    .await;
    let client = ProviderClient::new(mock_model(server.base_url.clone()), 0, None)
        .await
        .unwrap();
    let err = client
        .chat_fixed(&[ChatMessage::user("hi")])
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("id changed"), "{err}");
    server.stop().await;
}

#[tokio::test]
async fn retry_transient_status_and_context_length_classification() {
    let server = MockServer::start(|idx, _| {
        if idx == 0 {
            MockResponse::status(503, "temporary overload")
        } else {
            MockResponse::sse(sse_text_stream(
                "recovered",
                Some(json!({"prompt_tokens": 10, "completion_tokens": 2})),
            ))
        }
    })
    .await;
    let client = ProviderClient::new(mock_model(server.base_url.clone()), 2, None)
        .await
        .unwrap();
    let resp = client.chat_fixed(&[ChatMessage::user("hi")]).await.unwrap();
    assert_eq!(resp.message.content.as_deref(), Some("recovered"));
    assert_eq!(server.count(), 2);
    server.stop().await;

    let server = MockServer::start(|_, _| {
        MockResponse::status(400, "This model's maximum context length is 8192 tokens")
    })
    .await;
    let client = ProviderClient::new(mock_model(server.base_url.clone()), 0, None)
        .await
        .unwrap();
    let err = client
        .chat_fixed(&[ChatMessage::user("hi")])
        .await
        .unwrap_err();
    assert!(err.is_context_length(), "{err}");
    // Context-length errors are not retried.
    assert_eq!(server.count(), 1);
    server.stop().await;
}

#[tokio::test]
async fn unknown_cache_is_unknown_not_zero() {
    let server = MockServer::start(|_, _| {
        MockResponse::sse(sse_text_stream(
            "ok",
            Some(json!({"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12})),
        ))
    })
    .await;
    let client = ProviderClient::new(mock_model(server.base_url.clone()), 0, None)
        .await
        .unwrap();
    let resp = client.chat_fixed(&[ChatMessage::user("hi")]).await.unwrap();
    let usage = resp.usage.unwrap();
    assert_eq!(usage.input_tokens, Some(10));
    assert_eq!(usage.cache_hit_tokens, None);
    assert_eq!(usage.cache_miss_tokens, None);
    assert_eq!(usage.cache_hit_rate(), None);
    server.stop().await;
}
