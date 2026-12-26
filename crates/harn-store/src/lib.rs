//! Asynchronous embedded Turso storage layer and object-safe [`Store`] trait for Harn.

mod error;
mod models;
mod store;
mod turso_store;

pub use error::StoreError;
pub use harn_protocol::{
    AnnotationStatus, DiffSide, EventKind, EventPayload, ParseKindError, VcsKind,
};
pub use models::{
    AnnotationBatchClaim, AnnotationPatch, AnnotationRecord, AnnotationSnapshot, DeletedThread,
    EnvironmentKind, EnvironmentRecord, LaunchReceipt, NewAnnotation, NewEvent, NewProject,
    NewProviderInstance, NewRootWorkspace, NewThread, NewWorkerBatch, NewWorkerRun, NewWorkspace,
    ProjectRecord, ProviderInstanceRecord, ProviderQuotaRecord, ReconciledBoot, ReconciledThread,
    RootWorkspaceKind, SettledBatch, StoredEvent, StoredWorkspaceEvent, ThreadRecord,
    ThreadTransitionCommit, UpdateProviderInstance, WakeClaimMode, WorkerCommitEffect,
    WorkerDispatch, WorkerThreadTarget, WorkspaceRecord,
};
pub use store::{BoxFuture, Store};
pub use turso_store::TursoStore;
