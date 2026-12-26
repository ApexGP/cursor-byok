//! Compiles an AgentRunRequest into a PreparedRun.
use std::{collections::BTreeMap, path::PathBuf};

use uuid::Uuid;

use crate::{
    cursor::goal::{self, Continuation, GoalHandle},
    cursor::prompting::{Mode, PromptCompiler},
    cursor::{
        checkpoint::messages,
        checkpoint::CheckpointBuilder,
        protocol::proto::agent::v1 as pb,
        services::blob_sync::BlobSynchronizer,
        services::context_sync::RequestContextSynchronizer,
        tools::{
            runtime::{ExecContext, SubagentModel},
            subagent_models::{SubagentModelChoices, SubagentModelRegistry},
        },
    },
    model::{
        CanonicalMessage, CheckpointId, ContentPart, ConversationId, MessageContent, ModelLatency,
        ModelSpec, Origin, PreparedRun, PromptSpec, Role, RunAction, RunId, RunKind,
        ToolDefinition,
    },
    store::{BlobId, Store},
    Error, Result,
};

use super::{break_messages, context, insert_messages, model};

struct ActionProjection {
    mode: i32,
    turn_user: Option<pb::UserMessage>,
    action_context: String,
    event_id: Option<String>,
    input_id: Option<String>,
    starts_turn: bool,
    compacting: bool,
    background_completion: bool,
}

pub struct CursorRunContext {
    pub request_id: String,
    pub mode: i32,
    pub turn_user: Option<pb::UserMessage>,
    pub exec: ExecContext,
    pub dynamic_tools: BTreeMap<String, pb::McpToolDefinition>,
    pub checkpoint_prompt: PromptSpec,
    pub compacting: bool,
    pub background_completion: bool,
    pub skip_model: bool,
}

pub(crate) struct PrepareDependencies<'a> {
    pub compiler: &'a PromptCompiler,
    pub store: &'a Store,
    pub checkpoint: &'a CheckpointBuilder,
    pub blob_sync: &'a BlobSynchronizer,
    pub context_sync: &'a RequestContextSynchronizer,
    pub local_rules_dir: Option<&'a std::path::Path>,
    pub subagent_models: &'a SubagentModelRegistry,
    /// Parent-selected variant for this run, looked up by parent tool call id.
    pub subagent_model: Option<&'a ModelSpec>,
}

struct CompiledModelPrompt {
    model: ModelSpec,
    prompt: PromptSpec,
    checkpoint_prompt: PromptSpec,
    dynamic: BTreeMap<String, (pb::McpToolDefinition, ToolDefinition)>,
    subagent_model_overrides: Vec<(
        crate::model::SubagentKind,
        crate::model::SubagentModelOverride,
    )>,
    subagents_disabled: bool,
    subagent_model_choices: SubagentModelChoices,
}

struct CompileMessagesContext<'a> {
    conversation_id: &'a ConversationId,
    checkpoint_mode: Mode,
    base_checkpoint_id: CheckpointId,
    base_messages: &'a [CanonicalMessage],
    request_context: &'a pb::RequestContext,
    model: &'a ModelSpec,
    subagent_model_choices: &'a SubagentModelChoices,
}

struct ExecContextInput<'a> {
    request: &'a pb::AgentRunRequest,
    request_context: &'a pb::RequestContext,
    conversation_id: &'a ConversationId,
    model: &'a ModelSpec,
    subagent_models: SubagentModelRegistry,
    subagent_model_choices: SubagentModelChoices,
    subagents_disabled: bool,
    overrides: &'a [(
        crate::model::SubagentKind,
        crate::model::SubagentModelOverride,
    )],
    goal: GoalHandle,
}

pub(crate) async fn prepare(
    request_id: &str,
    request: &pb::AgentRunRequest,
    dependencies: PrepareDependencies<'_>,
) -> Result<(PreparedRun, CursorRunContext)> {
    dependencies
        .checkpoint
        .import_prefetched(&request.pre_fetched_blobs)
        .await?;
    let conversation_id = ConversationId::new(
        request
            .conversation_id
            .clone()
            .unwrap_or_else(|| request_id.into()),
    );
    let run_id = execution_run_id(request_id);
    let mut base_messages = if request.conversation_state.is_some() {
        Some(
            dependencies
                .checkpoint
                .hydrate_messages(request.conversation_state.as_ref())
                .await?,
        )
    } else {
        None
    };
    record_history_projection(request, base_messages.as_deref(), dependencies.blob_sync)?;
    let mut request_context = context::hydrate(request, dependencies.context_sync).await?;
    if let Some(rules_dir) = dependencies.local_rules_dir {
        context::merge_local_rules(&mut request_context, rules_dir);
    }
    let request_context = request_context;
    let mut projection = action(request)?;
    let checkpoint_mode = if request.subagent_type_name.is_some() {
        Mode::Subagent
    } else {
        mode_from_proto(projection.mode)?
    };
    let compiled = configure_model_and_prompt(
        request,
        &request_context,
        checkpoint_mode,
        projection.compacting,
        &dependencies,
    )
    .await?;
    let skip_model = apply_goal_continuation(
        request,
        &conversation_id,
        dependencies.checkpoint,
        &compiled.checkpoint_prompt,
        &mut projection,
    );
    let base_checkpoint_id = anchor_checkpoint_root(
        dependencies.store,
        &conversation_id,
        &mut base_messages,
        projection.input_id.as_deref(),
    )
    .await?;
    let (base_checkpoint_id, initial_messages) = compile_initial_messages(
        CompileMessagesContext {
            conversation_id: &conversation_id,
            checkpoint_mode,
            base_checkpoint_id,
            base_messages: base_messages.as_deref().unwrap_or_default(),
            request_context: &request_context,
            model: &compiled.model,
            subagent_model_choices: &compiled.subagent_model_choices,
        },
        &mut projection,
        &dependencies,
    )
    .await?;
    let run_action = determine_run_action(request, &projection)?;
    let exec = exec_context(ExecContextInput {
        request,
        request_context: &request_context,
        conversation_id: &conversation_id,
        model: &compiled.model,
        subagent_models: dependencies.subagent_models.clone(),
        subagent_model_choices: compiled.subagent_model_choices,
        subagents_disabled: compiled.subagents_disabled,
        overrides: &compiled.subagent_model_overrides,
        goal: dependencies.checkpoint.goal().clone(),
    })?;
    Ok((
        PreparedRun {
            run_id,
            cursor_request_id: Some(request_id.into()),
            conversation_id,
            kind: RunKind::Root,
            model: compiled.model,
            prompt: compiled.prompt,
            initial_messages,
            action: run_action,
            base_checkpoint_id,
        },
        CursorRunContext {
            request_id: request_id.into(),
            mode: projection.mode,
            turn_user: projection.turn_user,
            exec,
            dynamic_tools: compiled
                .dynamic
                .into_iter()
                .map(|(name, (wire, _))| (name, wire))
                .collect(),
            checkpoint_prompt: compiled.checkpoint_prompt,
            compacting: projection.compacting,
            background_completion: projection.background_completion,
            skip_model,
        },
    ))
}

fn record_history_projection(
    request: &pb::AgentRunRequest,
    base_messages: Option<&[CanonicalMessage]>,
    blob_sync: &BlobSynchronizer,
) -> Result<()> {
    let Some(trace) = blob_sync.trace() else {
        return Ok(());
    };
    let hydrated_messages = base_messages.unwrap_or_default();
    let hydrated_images = hydrated_messages
        .iter()
        .map(|message| match &message.content {
            MessageContent::Parts { parts } => parts
                .iter()
                .filter(|part| matches!(part, ContentPart::Image { .. }))
                .count(),
            _ => 0,
        })
        .sum::<usize>();
    let history = request
        .action
        .as_ref()
        .and_then(|action| action.action.as_ref())
        .and_then(|action| match action {
            pb::conversation_action::Action::UserMessageAction(action) => {
                action.conversation_history.as_ref()
            }
            _ => None,
        });
    let summary = serde_json::json!({
        "checkpoint_root_count": request.conversation_state.as_ref().map_or(0, |state| state.root_prompt_messages_json.len()),
        "checkpoint_turn_count": request.conversation_state.as_ref().map_or(0, |state| state.turns.len()),
        "conversation_history_message_count": history.map_or(0, |history| history.messages.len()),
        "hydrated_message_count": hydrated_messages.len(),
        "hydrated_image_count": hydrated_images,
        "selected_source": "root_prompt_messages_json",
    });
    let encoded = serde_json::to_vec(&summary)?;
    trace.artifact("history_projection", "byok_server", &encoded, summary);
    Ok(())
}

async fn configure_model_and_prompt(
    request: &pb::AgentRunRequest,
    request_context: &pb::RequestContext,
    checkpoint_mode: Mode,
    compacting: bool,
    dependencies: &PrepareDependencies<'_>,
) -> Result<CompiledModelPrompt> {
    let mut model = model::requested_model(request)?;
    if let Some(configured_model) = dependencies.store.model(&model.model_id).await? {
        configured_model.configure(&mut model);
    }
    if let Some(selection) = dependencies.subagent_model {
        // `configure` filled saved defaults; the parent's Task selection is
        // more specific and must win for the child run.
        apply_subagent_model(&mut model, selection);
    }
    let dynamic = context::dynamic_mcp(request, request_context)?;
    let subagent_model_overrides = model::overrides(request)?;
    let subagents_disabled = !subagent_model_overrides.is_empty()
        && subagent_model_overrides.iter().all(|(_, selection)| {
            matches!(selection, crate::model::SubagentModelOverride::Disabled)
        });
    let subagent_model_choices =
        if !compacting && request.subagent_type_name.is_none() && !subagents_disabled {
            SubagentModelChoices::from_models(&dependencies.store.models().await?)
        } else {
            SubagentModelChoices::default()
        };
    let mut checkpoint_prompt = dependencies.compiler.prompt_spec(
        checkpoint_mode,
        &model,
        &dynamic
            .values()
            .map(|(_, definition)| definition.clone())
            .collect::<Vec<_>>(),
        request.suppress_subagent_progress_update_tool == Some(true),
    )?;
    if checkpoint_mode != Mode::Compaction && context::meta_tools_enabled(request_context) {
        dependencies
            .compiler
            .ensure_mcp_discovery_tool(&mut checkpoint_prompt);
    }
    if subagents_disabled {
        checkpoint_prompt.tools.retain(|tool| tool.name != "Task");
    }
    let prompt = if compacting {
        dependencies
            .compiler
            .prompt_spec(Mode::Compaction, &model, &[], false)?
    } else {
        checkpoint_prompt.clone()
    };
    Ok(CompiledModelPrompt {
        model,
        prompt,
        checkpoint_prompt,
        dynamic,
        subagent_model_overrides,
        subagents_disabled,
        subagent_model_choices,
    })
}

fn apply_goal_continuation(
    request: &pb::AgentRunRequest,
    conversation_id: &ConversationId,
    checkpoint: &CheckpointBuilder,
    checkpoint_prompt: &PromptSpec,
    projection: &mut ActionProjection,
) -> bool {
    if !is_goal_continuation(request) {
        return false;
    }
    let todo_tool = checkpoint_prompt
        .tools
        .iter()
        .find(|tool| tool.name == "TodoWrite")
        .map(|tool| tool.name.as_str());
    let update_tool = checkpoint_prompt
        .tools
        .iter()
        .find(|tool| tool.name == "UpdateGoal")
        .map(|tool| tool.name.as_str());
    match checkpoint.goal().begin_continuation(
        conversation_id.as_str(),
        request.agent_session_id.as_deref(),
        crate::cursor::tools::runtime::now_ms(),
    ) {
        Continuation::Continue(state) => {
            let message_id = Uuid::new_v4().to_string();
            let text = goal::continuation::prompt(&state, todo_tool, update_tool);
            projection.turn_user = Some(pb::UserMessage {
                text,
                message_id: message_id.clone(),
                mode: projection.mode,
                is_simulated_msg: Some(true),
                simulated_msg_reason: Some(pb::SimulatedMsgReason::GoalContinuation as i32),
                ..Default::default()
            });
            projection.event_id = Some(message_id);
            projection.starts_turn = true;
            false
        }
        Continuation::Paused | Continuation::Unavailable => true,
    }
}

async fn anchor_checkpoint_root(
    store: &Store,
    conversation_id: &ConversationId,
    base_messages: &mut Option<Vec<CanonicalMessage>>,
    input_id: Option<&str>,
) -> Result<CheckpointId> {
    let proposed_base_checkpoint_id = match base_messages.as_mut() {
        Some(messages) if !messages.is_empty() => {
            validate_prompt_root(messages)?;
            messages.retain(|message| {
                !(message.role == Role::System && message.origin == Origin::Prompt)
            });
            store.import_checkpoint(conversation_id, messages).await?
        }
        Some(_) | None => store.ensure_conversation(conversation_id).await?,
    };
    match input_id {
        Some(input_id) => {
            store
                .anchor_input(conversation_id, input_id, proposed_base_checkpoint_id)
                .await
        }
        None => Ok(proposed_base_checkpoint_id),
    }
}

async fn compile_initial_messages(
    ctx: CompileMessagesContext<'_>,
    projection: &mut ActionProjection,
    dependencies: &PrepareDependencies<'_>,
) -> Result<(CheckpointId, Vec<CanonicalMessage>)> {
    let mut projected_user_context = if projection.input_id.is_some()
        && !projection.compacting
        && !projection.background_completion
    {
        break_messages::compile_request_context(
            "identity",
            ctx.request_context,
            ctx.base_messages,
            ctx.model.context_window_tokens,
            ctx.subagent_model_choices,
        )?
    } else {
        None
    };
    if projection.event_id.is_none() {
        if let (Some(input_id), Some(user)) = (
            projection.input_id.as_deref(),
            projection.turn_user.as_ref(),
        ) {
            projection.event_id = Some(
                break_messages::user_event_id(
                    input_id,
                    ctx.checkpoint_mode,
                    user,
                    ctx.request_context,
                    &projection.action_context,
                    projected_user_context
                        .as_ref()
                        .map(|message| &message.content),
                    dependencies.compiler,
                    dependencies.blob_sync,
                )
                .await?,
            );
        }
    }
    let existing_runtime = match projection.event_id.as_deref() {
        Some(event_id) => {
            dependencies
                .store
                .message(ctx.conversation_id, &format!("runtime:{event_id}"))
                .await?
        }
        None => None,
    };
    let request_context_message = match projection.event_id.as_deref() {
        Some(event_id) if !projection.compacting && !projection.background_completion => {
            let message_id = format!("request-context:{event_id}");
            match dependencies
                .store
                .message(ctx.conversation_id, &message_id)
                .await?
            {
                Some(message) => Some(message),
                None if projection.input_id.is_some() => {
                    projected_user_context.take().map(|mut message| {
                        message.message_id = message_id;
                        message
                    })
                }
                None => break_messages::compile_request_context(
                    event_id,
                    ctx.request_context,
                    ctx.base_messages,
                    ctx.model.context_window_tokens,
                    ctx.subagent_model_choices,
                )?,
            }
        }
        _ => None,
    };
    let mut initial_messages = if projection.compacting {
        Vec::new()
    } else {
        match (projection.turn_user.clone(), projection.event_id.take()) {
            (Some(mut user), Some(event_id)) if projection.background_completion => {
                let (message, text) = match existing_runtime {
                    Some(message) => {
                        let text = runtime_message_text(&message)?;
                        (message, text)
                    }
                    None => {
                        break_messages::compile_background(
                            event_id,
                            &user,
                            ctx.request_context,
                            &projection.action_context,
                            dependencies.blob_sync,
                        )
                        .await?
                    }
                };
                user.text = text;
                projection.turn_user = Some(user);
                vec![message]
            }
            (Some(user), Some(event_id)) => {
                let runtime = match existing_runtime {
                    Some(message) => message,
                    None => {
                        break_messages::compile(
                            event_id,
                            ctx.checkpoint_mode,
                            &user,
                            ctx.request_context,
                            &projection.action_context,
                            dependencies.compiler,
                            dependencies.blob_sync,
                        )
                        .await?
                    }
                };
                request_context_message
                    .into_iter()
                    .chain(std::iter::once(runtime))
                    .collect()
            }
            (None, None) => Vec::new(),
            _ => {
                return Err(Error::Protocol(
                    "Cursor action has an incomplete runtime event".into(),
                ))
            }
        }
    };
    let (base_checkpoint_id, reused) = dependencies
        .store
        .match_checkpoint_prefix(
            ctx.conversation_id,
            ctx.base_checkpoint_id,
            &initial_messages,
        )
        .await?;
    initial_messages.drain(..reused);
    Ok((base_checkpoint_id, initial_messages))
}

fn determine_run_action(
    request: &pb::AgentRunRequest,
    projection: &ActionProjection,
) -> Result<RunAction> {
    if projection.compacting {
        return Ok(RunAction::Compact);
    }
    if projection.starts_turn {
        return Ok(RunAction::Start);
    }
    let pending_tool_round = match request
        .conversation_state
        .as_ref()
        .map(|state| state.pending_tool_calls.as_slice())
        .unwrap_or_default()
    {
        [] => None,
        [pending] => Some(messages::decode_pending(pending)?),
        pending => {
            return Err(Error::Protocol(format!(
                "Cursor resume contains {} pending assistant messages",
                pending.len()
            )))
        }
    };
    Ok(RunAction::Resume { pending_tool_round })
}

fn runtime_message_text(message: &CanonicalMessage) -> Result<String> {
    let MessageContent::Parts { parts } = &message.content else {
        return Err(Error::Protocol(
            "stored runtime message does not contain parts".into(),
        ));
    };
    let Some(ContentPart::Text { text }) = parts.first() else {
        return Err(Error::Protocol(
            "stored runtime message does not start with text".into(),
        ));
    };
    Ok(text.clone())
}

fn validate_prompt_root(messages: &[CanonicalMessage]) -> Result<()> {
    let prompts = messages
        .iter()
        .filter(|message| message.role == Role::System && message.origin == Origin::Prompt)
        .collect::<Vec<_>>();
    let [prompt] = prompts.as_slice() else {
        return Err(Error::Protocol(format!(
            "Cursor history contains {} system prompt roots",
            prompts.len()
        )));
    };
    let MessageContent::Parts { parts } = &prompt.content else {
        return Err(Error::Protocol(
            "Cursor system prompt root is not textual content".into(),
        ));
    };
    let [ContentPart::Text { .. }] = parts.as_slice() else {
        return Err(Error::Protocol(
            "Cursor system prompt root is not one text part".into(),
        ));
    };
    Ok(())
}

fn execution_run_id(request_id: &str) -> RunId {
    let execution_id = Uuid::new_v4().simple().to_string();
    RunId::new(format!("{request_id}:{}", &execution_id[..8]))
}

fn action(request: &pb::AgentRunRequest) -> Result<ActionProjection> {
    let conversation_mode = request
        .conversation_state
        .as_ref()
        .and_then(|state| state.mode);
    let mode = conversation_mode.unwrap_or(pb::AgentMode::Agent as i32);
    let Some(action) = request
        .action
        .as_ref()
        .and_then(|action| action.action.as_ref())
    else {
        return Ok(ActionProjection {
            mode,
            turn_user: None,
            action_context: String::new(),
            event_id: None,
            input_id: None,
            starts_turn: false,
            compacting: false,
            background_completion: false,
        });
    };
    match action {
        pb::conversation_action::Action::UserMessageAction(action) => {
            let user = action.user_message.as_ref().ok_or_else(|| {
                Error::Protocol("Cursor user message action has no UserMessage".into())
            })?;
            let mode = if user.mode == pb::AgentMode::Unspecified as i32 {
                conversation_mode.unwrap_or(user.mode)
            } else {
                user.mode
            };
            if user.message_id.is_empty() {
                return Err(Error::Protocol(
                    "Cursor user message action has no message_id".into(),
                ));
            }
            if user.text.trim() == "/summarize" {
                return Ok(ActionProjection {
                    mode,
                    turn_user: Some(user.clone()),
                    action_context: String::new(),
                    event_id: None,
                    input_id: None,
                    starts_turn: false,
                    compacting: true,
                    background_completion: false,
                });
            }
            let action_context = break_messages::extract_user_action_context(action, user);
            let input_id = format!("cursor:user:{}", user.message_id);
            Ok(ActionProjection {
                mode,
                turn_user: Some(user.clone()),
                action_context,
                event_id: None,
                input_id: Some(input_id),
                starts_turn: true,
                compacting: false,
                background_completion: false,
            })
        }
        pb::conversation_action::Action::BackgroundTaskCompletionAction(action) => {
            let projection = insert_messages::project(action, mode)?;
            let event_id = projection.turn_user.message_id.clone();
            Ok(ActionProjection {
                mode,
                action_context: projection.context,
                event_id: Some(event_id),
                input_id: None,
                turn_user: Some(projection.turn_user),
                starts_turn: true,
                compacting: false,
                background_completion: true,
            })
        }
        pb::conversation_action::Action::ExecutePlanAction(action) => execute_plan(action),
        pb::conversation_action::Action::SummarizeAction(_) => Ok(ActionProjection {
            mode,
            turn_user: None,
            action_context: String::new(),
            event_id: None,
            input_id: None,
            starts_turn: false,
            compacting: true,
            background_completion: false,
        }),
        _ => Ok(ActionProjection {
            mode,
            turn_user: None,
            action_context: String::new(),
            event_id: None,
            input_id: None,
            starts_turn: false,
            compacting: false,
            background_completion: false,
        }),
    }
}

fn execute_plan(action: &pb::ExecutePlanAction) -> Result<ActionProjection> {
    let plan = action
        .plan_file_content
        .as_deref()
        .or_else(|| action.plan.as_ref().map(|plan| plan.plan.as_str()))
        .filter(|plan| !plan.trim().is_empty())
        .ok_or_else(|| Error::Protocol("ExecutePlan is missing plan content".into()))?;
    let source = action
        .plan_file_uri
        .as_deref()
        .or(action.plan_file_path.as_deref())
        .filter(|source| !source.is_empty());
    let action_context = match source {
        Some(source) => {
            format!("<approved_plan>\n<plan_file>{source}</plan_file>\n{plan}\n</approved_plan>")
        }
        None => format!("<approved_plan>\n{plan}\n</approved_plan>"),
    };
    let identity = BlobId::digest(
        format!(
            "{}\0{}\0{}\0{}\0{}",
            action.execution_mode,
            action.plan_id.as_deref().unwrap_or_default(),
            action.kickoff_message_id.as_deref().unwrap_or_default(),
            source.unwrap_or_default(),
            plan,
        )
        .as_bytes(),
    )
    .to_base64();
    let event_id = format!("execute-plan:{identity}");
    Ok(ActionProjection {
        mode: action.execution_mode,
        turn_user: Some(pb::UserMessage {
            text: "Execute the approved plan.".into(),
            message_id: event_id.clone(),
            mode: action.execution_mode,
            ..Default::default()
        }),
        action_context,
        event_id: Some(event_id),
        input_id: None,
        starts_turn: true,
        compacting: false,
        background_completion: false,
    })
}

pub(super) fn mode_from_proto(mode: i32) -> Result<Mode> {
    let mode = pb::AgentMode::try_from(mode)
        .map_err(|_| Error::Protocol(format!("unknown Cursor agent mode: {mode}")))?;
    match mode {
        pb::AgentMode::Agent => Ok(Mode::Agent),
        pb::AgentMode::Ask => Ok(Mode::Ask),
        pb::AgentMode::Plan => Ok(Mode::Plan),
        pb::AgentMode::Debug => Ok(Mode::Debug),
        pb::AgentMode::Multitask => Ok(Mode::Multitask),
        mode => Err(Error::Protocol(format!(
            "unsupported Cursor agent mode: {}",
            mode.as_str_name()
        ))),
    }
}

fn exec_context(input: ExecContextInput<'_>) -> Result<ExecContext> {
    let ExecContextInput {
        request,
        request_context,
        conversation_id,
        model,
        subagent_models,
        subagent_model_choices,
        subagents_disabled,
        overrides,
        goal,
    } = input;
    let subagent_overrides = overrides
        .iter()
        .map(|(kind, value)| {
            let selection = match value {
                crate::model::SubagentModelOverride::Explicit(model) => {
                    SubagentModel::Model(model.clone())
                }
                crate::model::SubagentModelOverride::Inherit => SubagentModel::Model(model.clone()),
                crate::model::SubagentModelOverride::Disabled => SubagentModel::Disabled,
            };
            (kind.clone(), selection)
        })
        .collect();
    Ok(ExecContext {
        conversation_id: conversation_id.to_string(),
        root_conversation_id: request
            .conversation_group_id
            .clone()
            .unwrap_or_else(|| conversation_id.to_string()),
        default_subagent_model: model.model_id.clone(),
        subagent_overrides,
        subagent_models,
        subagent_model_choices,
        allow_subagents: request.subagent_type_name.is_none() && !subagents_disabled,
        subagents_disabled,
        terminals_folder: request_context
            .env
            .as_ref()
            .map(|env| env.terminals_folder.clone())
            .unwrap_or_default(),
        workspace_paths: request_context
            .env
            .as_ref()
            .map(|env| {
                env.workspace_paths
                    .iter()
                    .map(|path| path.trim())
                    .filter(|path| !path.is_empty())
                    .map(PathBuf::from)
                    .collect()
            })
            .unwrap_or_default(),
        admin_command_denylist: request_context.admin_command_denylist.clone(),
        mcp_routes: context::meta_mcp_routes(request_context)?,
        agent_session_id: request.agent_session_id.clone(),
        goal,
    })
}

fn is_goal_continuation(request: &pb::AgentRunRequest) -> bool {
    matches!(
        request
            .action
            .as_ref()
            .and_then(|action| action.action.as_ref()),
        Some(pb::conversation_action::Action::GoalContinuationAction(_))
    )
}
fn apply_subagent_model(model: &mut ModelSpec, selection: &ModelSpec) {
    if selection.model_id != model.model_id {
        tracing::debug!(
            child_model = %model.model_id,
            parent_model = %selection.model_id,
            "subagent variant targets a different model; not applying it"
        );
        return;
    }
    tracing::info!(
        model_id = %model.model_id,
        context_window_tokens = ?selection.context_window_tokens,
        reasoning_effort = ?selection.reasoning.effort,
        fast = selection.latency == ModelLatency::Fast,
        "applied parent subagent model variant"
    );
    if selection.context_window_tokens.is_some() {
        model.context_window_tokens = selection.context_window_tokens;
    }
    if selection.reasoning.effort.is_some() {
        model.reasoning.effort = selection.reasoning.effort.clone();
        model.reasoning.enabled = true;
    } else if selection.reasoning.enabled {
        model.reasoning.enabled = true;
    }
    if selection.latency == ModelLatency::Fast {
        model.latency = ModelLatency::Fast;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ReasoningSpec;

    fn selection(
        model_id: &str,
        context_window_tokens: Option<u64>,
        effort: Option<&str>,
        latency: ModelLatency,
    ) -> ModelSpec {
        ModelSpec {
            model_id: model_id.into(),
            display_name: None,
            reasoning: ReasoningSpec {
                enabled: effort.is_some(),
                effort: effort.map(str::to_string),
            },
            latency,
            max_output_tokens: None,
            context_window_tokens,
            extra_params: serde_json::json!({}),
        }
    }

    #[test]
    fn parent_selection_overrides_configured_child_defaults() {
        let mut child = selection(
            "model-hash",
            Some(256_000),
            Some("high"),
            ModelLatency::Standard,
        );
        let parent = selection(
            "model-hash",
            Some(1_000_000),
            Some("max"),
            ModelLatency::Fast,
        );

        apply_subagent_model(&mut child, &parent);

        assert_eq!(child.context_window_tokens, Some(1_000_000));
        assert_eq!(child.reasoning.effort.as_deref(), Some("max"));
        assert!(child.reasoning.enabled);
        assert_eq!(child.latency, ModelLatency::Fast);
    }

    #[test]
    fn selection_for_a_different_model_is_ignored() {
        let mut child = selection(
            "model-a",
            Some(256_000),
            Some("high"),
            ModelLatency::Standard,
        );
        let parent = selection("model-b", Some(1_000_000), Some("max"), ModelLatency::Fast);

        apply_subagent_model(&mut child, &parent);

        assert_eq!(child.model_id, "model-a");
        assert_eq!(child.context_window_tokens, Some(256_000));
        assert_eq!(child.reasoning.effort.as_deref(), Some("high"));
        assert_eq!(child.latency, ModelLatency::Standard);
    }

    #[test]
    fn unspecified_parent_fields_do_not_clear_child_defaults() {
        let mut child = selection(
            "model-hash",
            Some(256_000),
            Some("high"),
            ModelLatency::Standard,
        );
        let parent = selection("model-hash", None, None, ModelLatency::Standard);

        apply_subagent_model(&mut child, &parent);

        assert_eq!(child.context_window_tokens, Some(256_000));
        assert_eq!(child.reasoning.effort.as_deref(), Some("high"));
    }

    #[test]
    fn exec_context_populates_trimmed_workspace_paths_from_request_context() {
        let request = pb::AgentRunRequest::default();
        let request_context = pb::RequestContext {
            env: Some(pb::RequestContextEnv {
                workspace_paths: vec![
                    "  /workspace/primary  ".into(),
                    "   ".into(),
                    "".into(),
                    "/workspace/secondary".into(),
                ],
                ..Default::default()
            }),
            ..Default::default()
        };
        let model = ModelSpec::new("test-model");
        let conversation_id = ConversationId::new("conv-1");
        let exec = exec_context(ExecContextInput {
            request: &request,
            request_context: &request_context,
            conversation_id: &conversation_id,
            model: &model,
            subagent_models: SubagentModelRegistry::default(),
            subagent_model_choices: SubagentModelChoices::default(),
            subagents_disabled: false,
            overrides: &[],
            goal: GoalHandle::default(),
        })
        .unwrap();

        assert_eq!(
            exec.workspace_paths(),
            &[
                PathBuf::from("/workspace/primary"),
                PathBuf::from("/workspace/secondary"),
            ]
        );
    }
}
