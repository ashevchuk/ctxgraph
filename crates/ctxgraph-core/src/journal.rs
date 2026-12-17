//! What an agent did in a session, for the journal it gets back after the
//! host compacted its conversation (design 5.12).

use std::path::{Path, PathBuf};

use crate::output::{RetrievalHint, StoredOutput};

/// The tool calls of one session, oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionLog {
    pub calls: Vec<SessionCall>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionCall {
    pub tool: String,
    pub work: CallWork,
    pub outcome: CallOutcome,
}

/// What a call did, as far as the journal cares. Paths are as the tool was
/// given them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallWork {
    Edited(PathBuf),
    Read(PathBuf),
    Ran {
        command: String,
        /// What the agent said the command was for.
        description: Option<String>,
    },
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallOutcome {
    Succeeded,
    Failed,
    /// Started in the background; how it ended is not known.
    Background,
    /// The log holds no result for the call.
    Unfinished,
}

/// Input to a [`crate::traits::Journal`].
#[derive(Debug, Clone, Copy)]
pub struct JournalInput<'a> {
    pub log: &'a SessionLog,
    /// The session's stored outputs, newest first.
    pub outputs: &'a [StoredOutput],
    pub project_root: &'a Path,
    /// How to get the whole journal.
    pub retrieval: &'a [RetrievalHint],
}
