use std::{
    io::{ErrorKind, Result},
    result,
};

use rmcp::{
    ErrorData,
    model::{
        CallToolRequestParams, ElicitRequest, ElicitRequestParams,
        ElicitRequestParams::FormElicitationParams, ElicitationAction, ElicitationSchema,
        InputRequest, InputRequiredResult, InputResponses,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, from_value, to_value};

use crate::protocol::Answer;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    approve: bool,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Display {
    display: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct CommitReview {
    pub display: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
}

impl Display {
    pub(super) fn complete(self) -> CommitReview {
        CommitReview { display: self.display, state: None }
    }
}

fn schema() -> ElicitationSchema {
    ElicitationSchema::builder()
        .required_bool_property("approve", |field| {
            field.title("Commit this change").with_default(false)
        })
        .build()
        .expect("static commit form")
}

pub(super) fn offer(state: String, message: &str) -> InputRequiredResult {
    let form = FormElicitationParams {
        meta: None,
        message: message.into(),
        requested_schema: schema(),
    };
    let request = InputRequest::Elicitation(ElicitRequest::new(form));
    InputRequiredResult::new(Some([("commit".into(), request)].into()), Some(state))
}

pub(super) fn preview(input: InputRequiredResult) -> Result<CommitReview> {
    let (Some(mut requests), Some(state)) = (input.input_requests, input.request_state) else {
        return Err(ErrorKind::InvalidData.into());
    };
    if requests.len() == 1
        && !state.is_empty()
        && let Some(InputRequest::Elicitation(request)) = requests.remove("commit")
        && let ElicitRequestParams::FormElicitationParams { message, requested_schema, .. } =
            request.params
        && requested_schema == schema()
        && !message.trim().is_empty()
    {
        return Ok(CommitReview { display: message, state: Some(state) });
    }
    Err(ErrorKind::Unsupported.into())
}

pub(super) fn resume(mut call: CallToolRequestParams) -> Result<CallToolRequestParams> {
    let arguments = call.arguments.as_mut().ok_or(ErrorKind::InvalidInput)?;
    let (Some(Value::String(state)), Some(decision @ Value::String(_))) =
        (arguments.remove("state"), arguments.remove("decision"))
    else {
        return Err(ErrorKind::InvalidInput.into());
    };
    let answer = match from_value(decision) {
        Ok(ElicitationAction::Accept) => Answer::Accept(Approval { approve: true }),
        Ok(ElicitationAction::Decline) => Answer::Decline,
        Ok(ElicitationAction::Cancel) => Answer::Cancel,
        _ => return Err(ErrorKind::InvalidInput.into()),
    };
    Ok(call
        .with_request_state(state)
        .with_input_responses([("commit".into(), to_value(answer)?)].into()))
}

pub(super) fn decision(responses: &InputResponses) -> result::Result<ElicitationAction, ErrorData> {
    if responses.len() != 1 {
        return Err(ErrorData::invalid_params("Expected one commit decision", None));
    }
    match Answer::parse(responses, "commit") {
        Some(Answer::Accept(Approval { approve: true })) => Ok(ElicitationAction::Accept),
        Some(Answer::Accept(Approval { approve: false }) | Answer::Decline) => {
            Ok(ElicitationAction::Decline)
        }
        Some(Answer::Cancel) => Ok(ElicitationAction::Cancel),
        None => Err(ErrorData::invalid_params("Expected a commit decision", None)),
    }
}
