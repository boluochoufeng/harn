//! Asynchronous embedded Turso storage layer and object-safe [`Store`] trait for Harn.

mod codec;
mod error;
mod models;
mod store;
mod turso_store;
mod writer;

pub use error::StoreError;
pub use harn_protocol::{
    AnnotationStatus, DiffSide, EventKind, EventPayload, ParseKindError, VcsKind,
};
pub use models::{
    AnnotationPatch, AnnotationRecord, EnvironmentKind, EnvironmentRecord, NewAnnotation, NewEvent,
    NewProject, NewProviderInstance, NewThread, NewWorkspace, ProjectRecord,
    ProviderInstanceRecord, ReconciledThread, StoredEvent, StoredWorkspaceEvent, ThreadRecord,
    ThreadTransitionCommit, WorkspaceRecord,
};
pub use store::{BoxFuture, Store};
pub use turso_store::TursoStore;
