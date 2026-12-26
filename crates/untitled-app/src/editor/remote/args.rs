use untitled_workspace::Ed;
use uuid::Uuid;

use super::*;

#[derive(Clone)]
pub(super) enum Open {
    Line(usize),
    Lines(usize, usize),
    Fragment(Option<String>),
    Move { rename: bool },
}

#[derive(Clone, Serialize)]
pub(super) struct Search {
    pub project: String,
    pub query: String,
    pub offset: usize,
    pub picker: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancel: Option<bool>,
}

#[derive(Clone, Serialize)]
pub(super) struct Image {
    pub path: String,
    pub reuse: Option<String>,
    pub png: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stem: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    #[serde(skip)]
    pub local_id: String,
}

#[derive(Clone, Serialize)]
#[serde(untagged)]
pub(super) enum Args {
    Empty {},
    Known {
        known: Option<String>,
    },
    Files {},
    Relist {
        folders: bool,
        metadata: bool,
    },
    Complete {
        #[serde(skip)]
        prompt: String,
        #[serde(skip)]
        backward: bool,
    },
    Search(Search),
    Read {
        path: String,
        #[serde(skip)]
        open: Open,
        #[serde(skip_serializing_if = "Option::is_none")]
        heads: Option<Vec<Uuid>>,
    },
    Preview {
        path: String,
        preview: bool,
    },
    Compare {
        path: String,
        #[serde(skip)]
        base: String,
        #[serde(skip)]
        digest: Option<String>,
    },
    Reload {
        path: String,
        known: String,
        heads: Vec<Uuid>,
    },
    History {
        path: String,
        base: String,
    },
    Image(Image),
    Ed(Ed),
    Commit {
        path: String,
        message: String,
    },
    AnswerCommit {
        path: String,
        message: String,
        state: String,
        decision: ElicitationAction,
    },
    Create {
        path: String,
    },
    Move {
        path: String,
        base: String,
        destination: String,
    },
    Save {
        path: String,
        base: Option<String>,
        #[serde(skip)]
        close: bool,
    },
    // Once a write is queued, retain only what is needed for read-back.
    #[serde(skip)]
    Pending {
        recovery: Recovery,
        close: bool,
    },
}

#[derive(Serialize)]
pub(super) struct ProjectInput<'a, T> {
    pub project: &'a str,
    #[serde(flatten)]
    pub input: T,
}

impl Args {
    pub(super) fn read(path: &str, open: Open) -> Self {
        Self::Read { path: path.into(), open, heads: None }
    }

    pub(super) fn ed(&self) -> Option<&Ed> {
        if let Self::Ed(ed) = self { Some(ed) } else { None }
    }

    pub(super) fn path(&self) -> &str {
        match self {
            Self::Read { path, .. }
            | Self::Preview { path, .. }
            | Self::Compare { path, .. }
            | Self::Reload { path, .. }
            | Self::History { path, .. }
            | Self::Commit { path, .. }
            | Self::AnswerCommit { path, .. }
            | Self::Create { path }
            | Self::Move { path, .. }
            | Self::Save { path, .. } => path,
            Self::Pending { recovery, .. } => &recovery.path,
            Self::Image(image) => &image.path,
            Self::Ed(ed) => &ed.file.path,
            _ => unreachable!("not a document request"),
        }
    }

    pub(super) fn approved(&self) -> bool {
        matches!(self, Self::AnswerCommit { decision: ElicitationAction::Accept, .. })
    }

    pub(super) fn recovery(&self) -> &Recovery {
        let Self::Pending { recovery, .. } = self else { unreachable!() };
        recovery
    }
}

impl Call {
    #[cfg(test)]
    pub(super) fn wire(&self) -> Result<Value> {
        self.arguments().map(Value::Object)
    }

    pub(super) fn arguments(&self) -> Result<Arguments> {
        #[derive(Serialize)]
        struct Read<'a> {
            path: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            text_only: Option<bool>,
        }
        #[derive(Serialize)]
        struct Status<'a> {
            path: &'a str,
            receipt: &'a str,
        }
        let project = match &self.target {
            Remote { project, .. } => project.as_str(),
            _ => "local",
        };
        match &self.args {
            Args::Search(_) | Args::Empty {} | Args::Known { .. } | Args::Ed(_) => {
                arguments(&self.args)
            }
            Args::Complete { .. } => {
                #[derive(Serialize)]
                struct Folders {
                    folders: bool,
                }
                arguments(ProjectInput { project, input: Folders { folders: true } })
            }
            Args::Compare { path, .. } => arguments(ProjectInput {
                project,
                input: Read { path, text_only: Some(true) },
            }),
            Args::Pending { recovery, .. } => match &recovery.write {
                WriteKind::AnswerCommit => arguments(ProjectInput {
                    project,
                    input: Status { path: &recovery.path, receipt: &recovery.receipt },
                }),
                _ => arguments(ProjectInput {
                    project,
                    input: Read { path: recovery.destination(), text_only: None },
                }),
            },
            input => arguments(ProjectInput { project, input }),
        }
    }
}

impl Recovery {
    pub(super) fn destination(&self) -> &str {
        match &self.write {
            WriteKind::Move { destination, .. } => destination,
            _ => &self.path,
        }
    }
}
