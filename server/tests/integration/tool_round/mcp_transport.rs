//! End-to-end MCP routing, authentication, validation, and error handling over Cursor transport.

use cursor_server::{cursor::protocol::proto::agent::v1 as pb, provider::ModelEvent};
use serde_json::json;

use crate::support::{
    text_response, tool_call_response, RunRequestBuilder, ServerFrame, TestHarness,
};

use super::exec_stream_close;

fn mcp_descriptor(identifier: &str, tool: &str) -> pb::McpDescriptor {
    pb::McpDescriptor {
        server_identifier: identifier.into(),
        server_name: "Fixture".into(),
        tools: vec![pb::McpToolDescriptor {
            tool_name: tool.into(),
            description: Some("fixture tool".into()),
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn mcp_meta_context(descriptors: Vec<pb::McpDescriptor>) -> pb::RequestContext {
    pb::RequestContext {
        mcp_meta_tool_options: Some(pb::McpMetaToolOptions {
            enabled: true,
            mcp_descriptors: descriptors,
        }),
        ..Default::default()
    }
}

fn mcp_run_request(descriptors: Vec<pb::McpDescriptor>) -> pb::AgentClientMessage {
    RunRequestBuilder::user("tool-conversation", "tool-request", "user", "read it")
        .request_context(mcp_meta_context(descriptors))
        .build_client_message()
}

fn mcp_tool_call_arguments(
    server: &str,
    tool: &str,
    arguments: serde_json::Value,
) -> Vec<ModelEvent> {
    tool_call_response(
        "call-mcp",
        "CallMcpTool",
        &json!({
            "server": server,
            "toolName": tool,
            "arguments": arguments
        })
        .to_string(),
    )
}

#[tokio::test]
async fn mcp_meta_descriptors_route_a_call_through_the_transport() {
    let harness = TestHarness::new().await;
    harness.provider.push(mcp_tool_call_arguments(
        "fixture",
        "run",
        json!({"value": 1}),
    ));
    harness.provider.push(text_response("done"));

    let mut driver = harness
        .start_run(
            "mcp-transport",
            mcp_run_request(vec![mcp_descriptor("fixture", "run")]),
        )
        .await;

    let mut saw_args = false;
    let mut saw_completion = false;
    loop {
        match driver
            .next_frame()
            .await
            .expect("RunSSE closed before EndStream")
        {
            ServerFrame::EndStream(payload) => {
                assert_eq!(
                    serde_json::from_slice::<serde_json::Value>(&payload).unwrap(),
                    json!({})
                );
                break;
            }
            ServerFrame::Message(server) => match server.message {
                Some(pb::agent_server_message::Message::KvServerMessage(kv)) => {
                    driver.ack_kv(kv.id).await;
                }
                Some(pb::agent_server_message::Message::ExecServerMessage(exec)) => {
                    let Some(pb::exec_server_message::Message::McpArgs(args)) = exec.message else {
                        panic!("expected MCP args")
                    };
                    assert_eq!(args.name, "fixture-run");
                    assert_eq!(args.provider_identifier, "Fixture");
                    assert_eq!(args.server_identifier, "fixture");
                    assert_eq!(args.tool_name, "run");
                    saw_args = true;
                    driver
                        .send(pb::AgentClientMessage {
                            message: Some(pb::agent_client_message::Message::ExecClientMessage(
                                pb::ExecClientMessage {
                                    id: exec.id,
                                    message: Some(pb::exec_client_message::Message::McpResult(
                                        pb::McpResult {
                                            result: Some(pb::mcp_result::Result::Success(
                                                pb::McpSuccess {
                                                    content: vec![pb::McpToolResultContentItem {
                                                        content: Some(
                                                            pb::mcp_tool_result_content_item::Content::Text(
                                                                pb::McpTextContent {
                                                                    text: "ok".into(),
                                                                    ..Default::default()
                                                                },
                                                            ),
                                                        ),
                                                    }],
                                                    is_error: false,
                                                    structured_content: None,
                                                },
                                            )),
                                        },
                                    )),
                                    ..Default::default()
                                },
                            )),
                        })
                        .await;
                    driver.send(exec_stream_close(exec.id)).await;
                }
                Some(pb::agent_server_message::Message::InteractionUpdate(update)) => {
                    if let Some(pb::interaction_update::Message::ToolCallCompleted(completed)) =
                        update.message
                    {
                        let Some(pb::tool_call::Tool::McpToolCall(call)) =
                            completed.tool_call.expect("completed ToolCall").tool
                        else {
                            panic!("expected McpToolCall")
                        };
                        let result = call.result.expect("MCP result");
                        assert!(matches!(
                            result.result,
                            Some(pb::mcp_tool_result::Result::Success(_))
                        ));
                        saw_completion = true;
                    }
                }
                _ => {}
            },
        }
    }

    assert!(saw_args);
    assert!(saw_completion);
    assert_eq!(harness.provider.requests().len(), 2);
}

#[tokio::test]
async fn mcp_auth_reaches_the_client_in_a_transport_run() {
    let harness = TestHarness::new().await;
    harness
        .provider
        .push(mcp_tool_call_arguments("fixture", "mcp_auth", json!({})));
    harness.provider.push(text_response("done"));

    let mut driver = harness
        .start_run(
            "mcp-auth",
            mcp_run_request(vec![mcp_descriptor("fixture", "run")]),
        )
        .await;

    let mut saw_auth = false;
    loop {
        match driver
            .next_frame()
            .await
            .expect("RunSSE closed before EndStream")
        {
            ServerFrame::EndStream(_) => break,
            ServerFrame::Message(server) => match server.message {
                Some(pb::agent_server_message::Message::KvServerMessage(kv)) => {
                    driver.ack_kv(kv.id).await;
                }
                Some(pb::agent_server_message::Message::InteractionQuery(query)) => {
                    let Some(pb::interaction_query::Query::McpAuthRequestQuery(auth)) =
                        query.query.as_ref()
                    else {
                        panic!("expected MCP auth query")
                    };
                    assert_eq!(auth.args.as_ref().unwrap().server_identifier, "fixture");
                    saw_auth = true;
                    driver
                        .send(pb::AgentClientMessage {
                            message: Some(pb::agent_client_message::Message::InteractionResponse(
                                pb::InteractionResponse {
                                    id: query.id,
                                    result: Some(
                                        pb::interaction_response::Result::McpAuthRequestResponse(
                                            pb::McpAuthRequestResponse {
                                                result: Some(
                                                    pb::mcp_auth_request_response::Result::Approved(
                                                        pb::mcp_auth_request_response::Approved {},
                                                    ),
                                                ),
                                            },
                                        ),
                                    ),
                                },
                            )),
                        })
                        .await;
                }
                _ => {}
            },
        }
    }

    assert!(saw_auth);
    assert_eq!(harness.provider.requests().len(), 2);
}

#[tokio::test]
async fn duplicate_mcp_descriptors_fail_the_run_before_the_model_call() {
    let harness = TestHarness::new().await;
    let mut driver = harness
        .start_run(
            "mcp-duplicate",
            mcp_run_request(vec![
                mcp_descriptor("fixture", "run"),
                mcp_descriptor("fixture", "run"),
            ]),
        )
        .await;

    let collected = driver.collect_until_end().await;
    let error = String::from_utf8(collected.end_payload.to_vec()).unwrap();
    assert!(error.contains("duplicate MCP tool route"), "{error}");
    assert_eq!(harness.provider.requests().len(), 0);
}

#[tokio::test]
async fn malformed_mcp_arguments_become_tool_errors_in_a_transport_run() {
    let harness = TestHarness::new().await;
    harness.provider.push(tool_call_response(
        "call-mcp",
        "CallMcpTool",
        &json!({"server": "fixture", "arguments": {}}).to_string(),
    ));
    harness.provider.push(text_response("done"));

    let mut driver = harness
        .start_run(
            "mcp-malformed",
            mcp_run_request(vec![mcp_descriptor("fixture", "run")]),
        )
        .await;

    let collected = driver.collect_until_end().await;
    let mut error = None;
    for interaction in collected.interactions {
        if let pb::interaction_update::Message::ToolCallCompleted(completed) = interaction {
            let Some(pb::tool_call::Tool::McpToolCall(call)) =
                completed.tool_call.expect("completed ToolCall").tool
            else {
                panic!("expected McpToolCall")
            };
            let result = call.result.expect("MCP result");
            let Some(pb::mcp_tool_result::Result::Error(result)) = result.result else {
                panic!("expected MCP error result")
            };
            error = Some(result.error);
        }
    }

    let error = error.expect("completed MCP tool error");
    assert!(error.contains("missing toolName"), "{error}");
    assert_eq!(harness.provider.requests().len(), 2);
}
