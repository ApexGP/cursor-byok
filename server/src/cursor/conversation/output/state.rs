//! Holds per-run mutable projection state for ConversationOutput.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use crate::{
    cursor::{
        checkpoint::{worker::FinalCheckpoints, StepBuffer},
        protocol::proto::agent::v1 as pb,
        tools::{stream::ToolCallStream, tool_call_result::ToolCompletion},
    },
    model::{ToolCall, ToolRoundId, Usage},
};

#[derive(Default)]
pub(super) struct OutputState {
    pub(super) calls: BTreeMap<usize, ToolCall>,
    pub(super) streams: BTreeMap<usize, ToolCallStream>,
    pub(super) completions: HashMap<String, ToolCompletion>,
    pub(super) completed: HashSet<String>,
    pub(super) completed_round: Option<ToolRoundId>,
    pub(super) response_text: String,
    pub(super) response_thinking: String,
    pub(super) active_round: Option<ToolRoundId>,
    pub(super) active_tool_calls: HashSet<String>,
    pub(super) interrupted_rounds: HashSet<ToolRoundId>,
    pub(super) interrupted_tool_calls: HashSet<String>,
    pub(super) final_checkpoint: Option<FinalCheckpoints>,
    pub(super) compaction_checkpoint: Option<pb::ConversationStateStructure>,
    pub(super) turn_usage: Option<Usage>,
    pub(super) context_tokens: Option<u64>,
    pub(super) ready: VecDeque<ToolCompletion>,
    pub(super) presentation: StepBuffer,
}

impl OutputState {
    pub(super) fn clear_model_attempt(&mut self) {
        self.response_text.clear();
        self.response_thinking.clear();
        self.calls.clear();
        self.streams.clear();
    }

    pub(super) fn begin_tool_round(&mut self, round_id: &ToolRoundId, calls: &[ToolCall]) {
        // `completed` exists so that replaying ExecuteToolRound for a round
        // does not dispatch a call this round already committed. Tool call ids
        // are only unique *within* a round -- the schema says as much with
        // `UNIQUE (round_id, call_id)` -- so an id retained from an earlier
        // round would make start_batch skip a fresh call, and tool_round wait
        // forever for a result nothing will ever produce.
        if self.completed_round.as_ref() != Some(round_id) {
            self.completed.clear();
            self.completed_round = Some(round_id.clone());
        }
        self.active_round = Some(round_id.clone());
        self.active_tool_calls = calls.iter().map(|call| call.call_id.clone()).collect();
    }

    pub(super) fn detach_active_round(&mut self, round_id: &ToolRoundId) {
        self.interrupted_rounds.insert(round_id.clone());
        self.interrupted_tool_calls
            .extend(self.active_tool_calls.iter().cloned());
    }

    pub(super) fn mark_active_round_interrupted(&mut self) {
        self.interrupted_tool_calls.extend(
            self.active_tool_calls
                .iter()
                .filter(|call_id| !self.completions.contains_key(*call_id))
                .cloned(),
        );
        if let Some(round_id) = &self.active_round {
            self.interrupted_rounds.insert(round_id.clone());
        }
    }

    pub(super) fn settle_active_round(&mut self) {
        if let Some(round_id) = self.active_round.take() {
            self.interrupted_rounds.remove(&round_id);
        }
        self.active_tool_calls.clear();
    }

    pub(super) fn record_usage(&mut self, usage: Usage, compacting: bool) {
        if !compacting {
            self.context_tokens = usage.context_input_tokens;
        }
        match &mut self.turn_usage {
            Some(total) => *total += usage,
            None => self.turn_usage = Some(usage),
        }
    }
}
