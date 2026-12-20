//! Local-model inline code suggestions for Redox.
//!
//! The model runs in a `llama-server` process, which Redox can start itself or
//! reach over localhost. This crate owns everything between the editor and that
//! server: model choices, the server's lifecycle, what context to send,
//! cancelling stale requests, and cleaning up what comes back. It has no UI;
//! the frontend decides when to ask and how to draw the answer.
//!
//! Start with [`Assist`].

pub mod backend;
pub mod cancel;
pub mod chunks;
pub mod config;
pub mod context;
pub mod engine;
pub mod error;
pub mod exclude;
pub mod fim;
pub mod fix;
pub mod http;
pub mod models;
pub mod postprocess;
pub mod server;
pub mod suggestion;
pub mod worker;

#[cfg(test)]
mod test_support;

pub use backend::{Api, Completion, CompletionBackend, CompletionRequest, HttpBackend, Timings};
pub use cancel::CancelToken;
pub use chunks::{ChunkRing, ExtraChunk};
pub use config::AssistConfig;
pub use context::{ContextLimits, CursorContext, LineMode, cache_key, cursor_context};
pub use engine::{Assist, AssistStatus, FixOutcome, RequestOutcome, SkipReason, Snapshot};
pub use error::AssistError;
pub use exclude::ExcludeList;
pub use fim::FimTemplate;
pub use fix::{Fix, FixKind, FixPlan, FixTarget, MAX_FIX_LINES, plan_fix};
pub use http::Endpoint;
pub use models::{DEFAULT_MODEL, MODELS, ModelSpec, ModelTier};
pub use postprocess::{
    clean_completion, finish_completion, finish_partial_completion, fit_to_spaces,
    without_unfinished_line,
};
pub use server::{ManagedServer, ModelSource, ServerLaunch, ServerState};
pub use suggestion::{Suggestion, SuggestionCache, TypeThrough};
pub use worker::{AssistWorker, Job, WorkerEvent};
