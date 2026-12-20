//! Ed, input predictions and suggestions via the OpenAI Responses API.

mod decisions;
mod nes;
mod responses;
mod title;
mod usage;
pub mod web;

pub use decisions::choose_phrase;
pub use nes::{Suggestion, suggest, suggestion_request};
pub use responses::{Message, Role, chat, chat_instructions, function, structured_chat};
pub use title::suggest_title;
pub use usage::ChatUsage;
