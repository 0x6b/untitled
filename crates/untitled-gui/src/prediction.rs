use std::thread::spawn;

pub(super) use untitled_assistant::prediction::Prediction;
use untitled_openai::choose_phrase;

use super::Workspace;

impl Workspace {
    pub(super) fn update_prediction(&mut self) {
        let session = self.session.get_mut();
        let e = &session.tabs[session.panes.active()];
        let Some(request) = self.prediction.update(e, session.ime_decisions) else {
            return;
        };
        let handle = self.handle.clone();
        spawn(move || {
            if request.cancelled() {
                return;
            }
            let result = choose_phrase(&request.line, &request.prefix, &request.texts());
            handle.update_if(move |v, _| {
                v.prediction
                    .apply(&request, result, v.session.get_mut().ime_decisions)
            });
        });
    }
}
