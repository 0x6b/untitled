//! Structured prose review and streaming chat via the OpenAI Responses API.

mod decisions;
mod nes;
mod responses;

pub use decisions::choose_phrase;
pub use nes::{Suggestion, suggest, suggestion_request};
pub use responses::{Finding, Message, Role, chat, function, review};
