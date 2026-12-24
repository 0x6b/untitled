use std::thread::spawn;

pub(super) use untitled_assistant::prediction::Prediction;

use super::Workspace;

impl Workspace {
    pub(super) fn update_prediction(&mut self) {
        let Some(request) = self.prediction.update(self.session.get_mut()) else {
            return;
        };
        let handle = self.handle.clone();
        spawn(move || {
            if request.cancelled() {
                return;
            }
            let result = request.choose();
            handle.update_if(move |v, _| {
                v.prediction
                    .apply(&request, result, v.session.get_mut().ime_decisions)
            });
        });
    }
}
