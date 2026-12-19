//! Ed, input predictions and suggestions via the OpenAI Responses API.

mod decisions;
mod nes;
mod responses;

pub use decisions::choose_phrase;
pub use nes::{Suggestion, suggest, suggestion_request};
pub use responses::{Message, Role, chat, function, structured_chat};
