//! An editor operation retains its purpose even when several operations use
//! the same Workspace tool. Only dispatch translates it to a transport call.
use history::pages::call;
use untitled_sync::Pages;

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Op {
    Projects,
    Files,
    Relist,
    Complete,
    Search,
    CancelSearch,
    Read,
    Preview,
    Compare,
    Reload,
    ReloadFile,
    History,
    Create,
    Move,
    Save,
    Verify,
    PasteImage,
    Ed,
    Commit,
    AnswerCommit,
    CommitStatus,
    Scratch,
    Ime,
    ImeMerge,
    EdSettings,
    EdMerge,
    Notify,
}

impl Op {
    pub(super) fn refresh_tool(self) -> Self {
        match self {
            Self::ImeMerge => Self::Ime,
            Self::EdMerge => Self::EdSettings,
            other => other,
        }
    }

    // These names also appear in local operation receipts.
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Projects => "projects",
            Self::Files => "files",
            Self::Relist => "relist",
            Self::Complete => "complete",
            Self::Search => "search",
            Self::CancelSearch => "cancel-search",
            Self::Read => "read",
            Self::Preview => "preview",
            Self::Compare => "compare",
            Self::Reload => "reload",
            Self::ReloadFile => "reload-file",
            Self::History => "history",
            Self::Create => "create",
            Self::Move => "move",
            Self::Save => "save",
            Self::Verify => "verify",
            Self::PasteImage => "paste_image",
            Self::Ed => "ed",
            Self::Commit => "commit",
            Self::AnswerCommit => "answer-commit",
            Self::CommitStatus => "commit_status",
            Self::Scratch => "scratch",
            Self::Ime => "ime",
            Self::ImeMerge => "ime-merge",
            Self::EdSettings => "ed_settings",
            Self::EdMerge => "ed-merge",
            Self::Notify => "notify",
        }
    }

    pub(super) fn method(self) -> &'static str {
        match self {
            Self::CancelSearch => "search",
            Self::Compare | Self::ReloadFile | Self::Reload | Self::Preview | Self::Verify => {
                "read"
            }
            Self::Complete | Self::Relist => "files",
            _ => self.name(),
        }
    }
}

impl Call {
    pub(super) fn dispatch(&mut self, pages: &Pages, network: &mut Network) -> Result<u64> {
        match self.tool {
            Op::Read | Op::Reload | Op::Verify | Op::History | Op::Scratch | Op::Save => {
                return call(pages.clone(), network, self);
            }
            Op::Notify => return network.notify_changed(&self.peer),
            Op::ImeMerge | Op::EdMerge => return Err(Error::other("Merge is a local job")),
            _ => {}
        }
        match self.prepare.take() {
            Some(Prepare::Local(work)) => network.local_response(work),
            Some(Prepare::Payload(job)) => {
                network.call_prepared(&self.peer, self.tool.method(), job)
            }
            Some(Prepare::Upload(_)) => Err(ErrorKind::InvalidInput.into()),
            None => network.call(&self.peer, self.tool.method(), self.arguments()?),
        }
    }
}
