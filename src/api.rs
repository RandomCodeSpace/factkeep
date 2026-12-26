//! The requests that agents, hooks and the import send to the server.

use rmcp::schemars;
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Find {
    /// `owner/repo` from the Git remote, or `global`.
    pub project: String,
    /// A few key words.
    pub query: String,
    /// Default 3, maximum 20.
    pub limit: Option<u32>,
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct List {
    /// `owner/repo` from the Git remote, or `global`.
    pub project: String,
    /// Put the facts with the oldest check date first, to review them.
    pub oldest: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Get {
    pub project: String,
    pub name: String,
    /// An old revision. Omit it for the current one.
    pub rev: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Put {
    /// `owner/repo` from the Git remote, or `global` for user preferences.
    pub project: String,
    /// One topic, for example `release/signing`.
    pub name: String,
    /// One short fact with its reason, 2000 bytes or less.
    pub text: String,
    /// Other words that an agent could search for, for example `publish go-live`.
    /// If you omit this in an update, the old terms stay.
    pub terms: Option<String>,
    /// The revision that you read. Use 0 for a new fact.
    pub rev: i64,
    /// Set this only to start a project that the server does not know.
    pub new_project: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Retire {
    pub project: String,
    pub name: String,
    /// The revision that you read.
    pub rev: i64,
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct History {
    /// A few key words.
    pub query: Option<String>,
    /// Read one message from a search result, with the messages around it.
    pub id: Option<i64>,
    /// With `id`: start at this byte of a long message.
    pub from: Option<usize>,
    /// Omit it to search all projects.
    pub project: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Hook {
    pub project: String,
    pub session: String,
    /// The user prompt, or nothing at the start of a session.
    pub prompt: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Import {
    pub messages: Vec<Message>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub project: String,
    pub harness: String,
    pub session: String,
    pub role: String,
    pub at: String,
    pub text: String,
}
