//! Token counting, the context window and what a provider reported.

use std::ops::{Add, AddAssign};

use serde::Serialize;
use serde_json::{Map, Value};

use super::message::{ChatMessage, ChatRole, MessageContent};
use crate::python::repr_value;

/// Tokens a chat template adds per message, for the role tag and the
/// separators.
pub const DEFAULT_PER_MESSAGE_OVERHEAD: usize = 4;

/// A tokenizer: the model's own, since two models disagree on how many
/// tokens a text is. Any `Fn(&str) -> Vec<u32>` is one.
pub trait TokenEncoder {
    /// The tokens of `text`.
    fn encode(&self, text: &str) -> Vec<u32>;
}

impl<F: Fn(&str) -> Vec<u32>> TokenEncoder for F {
    fn encode(&self, text: &str) -> Vec<u32> {
        self(text)
    }
}

/// What one generation consumed, as the provider reported it.
///
/// `total_tokens` is the provider's number, not the sum of the other two: a
/// provider may bill something else.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct TokenUsage {
    /// Tokens in the prompt.
    pub input_tokens: u64,
    /// Tokens generated.
    pub output_tokens: u64,
    /// What the provider counts for the call.
    pub total_tokens: u64,
    /// The slice of `input_tokens` read from the provider's prompt cache;
    /// already counted in it.
    pub cache_hit_tokens: u64,
    /// The slice of `input_tokens` written to the prompt cache; already
    /// counted in it. `0` on the `OpenAI` wire, which reports none.
    pub cache_write_tokens: u64,
}

impl Add for TokenUsage {
    type Output = Self;

    /// The usage of a job made of several calls.
    fn add(self, other: Self) -> Self {
        Self {
            input_tokens: self.input_tokens.saturating_add(other.input_tokens),
            output_tokens: self.output_tokens.saturating_add(other.output_tokens),
            total_tokens: self.total_tokens.saturating_add(other.total_tokens),
            cache_hit_tokens: self.cache_hit_tokens.saturating_add(other.cache_hit_tokens),
            cache_write_tokens: self
                .cache_write_tokens
                .saturating_add(other.cache_write_tokens),
        }
    }
}

impl AddAssign for TokenUsage {
    fn add_assign(&mut self, other: Self) {
        *self = *self + other;
    }
}

/// Python's `int(value or 0)`, `0` for what is no count.
pub(super) fn token_count(value: Option<&Value>) -> u64 {
    match value {
        Some(Value::Number(number)) => number.as_u64().unwrap_or_else(|| {
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "a float count truncates and a negative one is 0"
            )]
            number.as_f64().map_or(0, |count| count as u64)
        }),
        Some(Value::String(text)) => text.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

impl TokenUsage {
    /// Read the `usage` object of the `OpenAI` wire (`OpenAI`, DeepSeek,
    /// vLLM), or `None` when the reply carries none: a zeroed usage would
    /// say the call was free.
    ///
    /// The cached tokens have two spellings, both read: DeepSeek's
    /// `prompt_cache_hit_tokens` and `OpenAI`'s
    /// `prompt_tokens_details.cached_tokens`.
    #[must_use]
    pub fn from_payload(payload: Option<&Value>) -> Option<Self> {
        let payload: &Map<String, Value> = payload?.as_object()?;
        let input_tokens: u64 = token_count(payload.get("prompt_tokens"));
        let output_tokens: u64 = token_count(payload.get("completion_tokens"));
        let total_tokens: u64 = match payload.get("total_tokens") {
            None | Some(Value::Null) => input_tokens.saturating_add(output_tokens),
            reported => token_count(reported),
        };
        let cache_hit_tokens: u64 = payload
            .get("prompt_cache_hit_tokens")
            .and_then(Value::as_u64)
            .or_else(|| {
                payload
                    .get("prompt_tokens_details")
                    .and_then(|details| details.get("cached_tokens"))
                    .and_then(Value::as_u64)
            })
            .unwrap_or(0);
        Some(Self {
            input_tokens,
            output_tokens,
            total_tokens,
            cache_hit_tokens,
            cache_write_tokens: 0,
        })
    }
}

/// How many tokens `text` is.
#[must_use]
pub fn count_tokens(text: &str, tokenizer: &(impl TokenEncoder + ?Sized)) -> usize {
    tokenizer.encode(text).len()
}

/// Estimate the tokens of a conversation, `per_message_overhead` added per
/// turn ([`DEFAULT_PER_MESSAGE_OVERHEAD`]).
///
/// Content made of parts is counted over its written form, as Python does.
#[must_use]
pub fn count_message_tokens(
    messages: &[ChatMessage],
    tokenizer: &(impl TokenEncoder + ?Sized),
    per_message_overhead: usize,
) -> usize {
    messages
        .iter()
        .map(|message| {
            let tokens: usize = match &message.content {
                None => 0,
                Some(MessageContent::Text(text)) => count_tokens(text, tokenizer),
                Some(MessageContent::Parts(parts)) => {
                    count_tokens(&repr_value(&Value::Array(parts.clone())), tokenizer)
                }
            };
            tokens + per_message_overhead
        })
        .sum()
}

/// The keyword arguments of [`truncate_messages`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TruncateMessagesOptions {
    /// Keep every `system` turn. Default `true`.
    pub keep_system: bool,
    /// Tokens added per turn. Default [`DEFAULT_PER_MESSAGE_OVERHEAD`].
    pub per_message_overhead: usize,
}

impl Default for TruncateMessagesOptions {
    fn default() -> Self {
        Self {
            keep_system: true,
            per_message_overhead: DEFAULT_PER_MESSAGE_OVERHEAD,
        }
    }
}

/// Drop the oldest turns until the conversation fits `max_tokens`.
///
/// `system` turns are kept, moved to the front, and the most recent turn is
/// kept even when it alone is over the budget. An `assistant` turn with
/// tool calls and the results that answer it go together: a provider
/// refuses one without the other.
///
/// ```
/// use tempest_rust_sdk::genai::{ChatMessage, TruncateMessagesOptions, truncate_messages};
///
/// let words = |text: &str| -> Vec<u32> { text.split(' ').map(|_| 0).collect() };
/// let history: Vec<ChatMessage> = vec![
///     ChatMessage::system("be brief"),
///     ChatMessage::user("one two three"),
///     ChatMessage::assistant("four"),
///     ChatMessage::user("five"),
/// ];
/// let kept: Vec<ChatMessage> =
///     truncate_messages(&history, 16, &words, TruncateMessagesOptions::default());
/// assert_eq!(kept.len(), 3);
/// ```
#[must_use]
pub fn truncate_messages(
    messages: &[ChatMessage],
    max_tokens: usize,
    tokenizer: &(impl TokenEncoder + ?Sized),
    options: TruncateMessagesOptions,
) -> Vec<ChatMessage> {
    let (system, rest): (Vec<ChatMessage>, Vec<ChatMessage>) = messages
        .iter()
        .cloned()
        .partition(|message| options.keep_system && message.role == ChatRole::System);
    let groups: Vec<Vec<ChatMessage>> = tool_call_groups(rest);
    let count = |turns: &[ChatMessage]| -> usize {
        count_message_tokens(turns, tokenizer, options.per_message_overhead)
    };
    let costs: Vec<usize> = groups.iter().map(|group| count(group)).collect();
    let mut remaining: usize = count(&system) + costs.iter().sum::<usize>();
    let mut first: usize = 0;
    while groups.len() - first > 1 && remaining > max_tokens {
        remaining -= costs[first];
        first += 1;
    }
    system
        .into_iter()
        .chain(groups.into_iter().skip(first).flatten())
        .collect()
}

/// The units [`truncate_messages`] may drop: a turn, or an `assistant` turn
/// with tool calls and the `tool` turns after it.
fn tool_call_groups(messages: Vec<ChatMessage>) -> Vec<Vec<ChatMessage>> {
    let mut groups: Vec<Vec<ChatMessage>> = Vec::new();
    for message in messages {
        if message.role == ChatRole::Tool
            && let Some(group) = groups.last_mut()
            && group
                .first()
                .is_some_and(|head| !head.tool_calls.is_empty() || head.role == ChatRole::Tool)
        {
            group.push(message);
            continue;
        }
        groups.push(vec![message]);
    }
    groups
}
