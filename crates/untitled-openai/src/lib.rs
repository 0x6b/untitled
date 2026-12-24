//! Ed, input predictions and suggestions via the OpenAI Responses API.

mod decisions;
mod nes;
mod responses;
mod title;
pub mod web;

pub use decisions::choose_phrase;
pub use nes::{Suggestion, suggest, suggestion_request};
pub use responses::{
    Message, Role, ToolDefinition, chat, chat_instructions, strict, structured_chat,
};
pub use title::suggest_title;
