//! Shared temporary database directories and seed fixtures for `harn-store` tests.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use harn_protocol::{
    ApprovalId, DriverKind, EnvironmentId, FocusCounts, ProjectId, ProviderInstanceId, ThreadId,
    ThreadStatus, TurnId, WorkspaceId,
};
use harn_store::{NewProject, NewProviderInstance, NewThread, NewWorkspace, Store, VcsKind};

static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(crate) struct TempDbDir {
    root: PathBuf,
}

impl TempDbDir {
    pub(crate) fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let seq = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let root = std::env::temp_dir().join(format!("harn-store-{label}-{pid}-{nanos}-{seq}"));
        std::fs::create_dir_all(&root).expect("temp test directory should be created");
        Self { root }
    }

    pub(crate) fn db_path(&self) -> PathBuf {
        self.root.join("nested").join("state.db")
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }
}

impl Drop for TempDbDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

pub(crate) struct SeedFixture {
    pub(crate) project: ProjectId,
    pub(crate) workspace: WorkspaceId,
    pub(crate) provider: ProviderInstanceId,
    pub(crate) thread: ThreadId,
}

pub(crate) async fn seed_minimal_chain(store: &dyn Store) -> SeedFixture {
    let project = ProjectId::try_new("prj_1").expect("static fixture project id is valid");
    let workspace = WorkspaceId::try_new("ws_1").expect("static fixture workspace id is valid");
    let provider =
        ProviderInstanceId::try_new("prv_1").expect("static fixture provider id is valid");
    let thread = ThreadId::try_new("thr_1").expect("static fixture thread id is valid");

    store
        .create_project_with_root_workspace(
            NewProject {
                id: project.clone(),
                environment_id: EnvironmentId::local(),
                name: "harn".to_owned(),
                root_path: "/repos/harn".to_owned(),
                default_base_ref: "master".to_owned(),
                shared_config_json: "{}".to_owned(),
                created_at_ms: 1_000,
            },
            harn_store::NewRootWorkspace {
                id: WorkspaceId::try_new("ws_root").expect("static root workspace id is valid"),
                kind: harn_store::RootWorkspaceKind::GitRepository,
                branch_or_change: "main".into(),
            },
        )
        .await
        .expect("fixture project should insert");

    store
        .create_workspace(NewWorkspace {
            id: workspace.clone(),
            project_id: project.clone(),
            parent_workspace_id: None,
            name: "main".to_owned(),
            vcs_kind: VcsKind::GitWorktree,
            path: "/repos/harn/.worktrees/main".to_owned(),
            branch_or_change: "feat/store".to_owned(),
            base_ref: "master".to_owned(),
            preview_port: Some(5173),
            memory_limit_mb: Some(2048),
            sort_order: 0,
            created_at_ms: 1_100,
        })
        .await
        .expect("fixture workspace should insert");

    store
        .create_provider_instance(NewProviderInstance {
            id: provider.clone(),
            driver_kind: DriverKind::Codex,
            label: "Codex Primary".to_owned(),
            system_prompt: None,
            worker_access: Default::default(),
            isolation: harn_protocol::HomeIsolation::Managed,
            created_at_ms: 1_200,
        })
        .await
        .expect("fixture provider instance should insert");

    store
        .create_thread(
            None,
            NewThread {
                role: harn_protocol::ThreadRole::User,
                id: thread.clone(),
                workspace_id: workspace.clone(),
                parent_thread_id: None,
                provider_instance_id: provider.clone(),
                model_id: Some("gpt-5-codex".to_owned()),
                permission_mode: Some("auto".to_owned()),
                provider_session_id: None,
                title: "Implement harn-store".to_owned(),
                created_at_ms: 1_300,
            },
        )
        .await
        .expect("fixture thread should insert");

    SeedFixture {
        project,
        workspace,
        provider,
        thread,
    }
}

pub(crate) async fn seed_focus_buckets(store: &dyn Store, seed: &SeedFixture) -> FocusCounts {
    let thr_ready = ThreadId::try_new("thr_ready").expect("static fixture id is valid");
    let thr_error = ThreadId::try_new("thr_error").expect("static fixture id is valid");
    for (tid, title) in [(&thr_ready, "Ready thread"), (&thr_error, "Error thread")] {
        store
            .create_thread(
                None,
                NewThread {
                    role: harn_protocol::ThreadRole::User,
                    id: tid.clone(),
                    workspace_id: seed.workspace.clone(),
                    parent_thread_id: None,
                    provider_instance_id: seed.provider.clone(),
                    model_id: Some("gpt-5-codex".to_owned()),
                    permission_mode: Some("auto".to_owned()),
                    provider_session_id: None,
                    title: title.to_owned(),
                    created_at_ms: 1_350,
                },
            )
            .await
            .expect("focus bucket thread should insert");
    }

    let turn_needs_decision = TurnId::try_new("trn_nd").expect("static fixture id is valid");
    store
        .transition_thread_status(
            None,
            &seed.thread,
            &ThreadStatus::Idle,
            ThreadStatus::Running {
                turn_id: turn_needs_decision.clone(),
            },
        )
        .await
        .expect("idle -> running should succeed");
    store
        .transition_thread_status(
            None,
            &seed.thread,
            &ThreadStatus::Running {
                turn_id: turn_needs_decision.clone(),
            },
            ThreadStatus::NeedsDecision {
                turn_id: turn_needs_decision,
                approval_id: ApprovalId::try_new("apr_nd").expect("static fixture id is valid"),
            },
        )
        .await
        .expect("running -> needs_decision should succeed");

    let turn_ready = TurnId::try_new("trn_rd").expect("static fixture id is valid");
    store
        .transition_thread_status(
            None,
            &thr_ready,
            &ThreadStatus::Idle,
            ThreadStatus::Running {
                turn_id: turn_ready.clone(),
            },
        )
        .await
        .expect("idle -> running should succeed");
    store
        .transition_thread_status(
            None,
            &thr_ready,
            &ThreadStatus::Running {
                turn_id: turn_ready,
            },
            ThreadStatus::Ready,
        )
        .await
        .expect("running -> ready should succeed");

    let turn_error = TurnId::try_new("trn_err").expect("static fixture id is valid");
    store
        .transition_thread_status(
            None,
            &thr_error,
            &ThreadStatus::Idle,
            ThreadStatus::Running {
                turn_id: turn_error.clone(),
            },
        )
        .await
        .expect("idle -> running should succeed");
    store
        .transition_thread_status(
            None,
            &thr_error,
            &ThreadStatus::Running {
                turn_id: turn_error,
            },
            ThreadStatus::Error {
                code: "cgroup_oom".to_owned(),
                message: "memory limit exceeded".to_owned(),
            },
        )
        .await
        .expect("running -> error should succeed");

    FocusCounts {
        needs_decision: 1,
        ready: 1,
        error: 1,
    }
}

pub(crate) async fn open_raw_turso(db_path: &Path) -> (turso::Database, turso::Connection) {
    let path_str = db_path
        .to_str()
        .expect("temp database path should be valid UTF-8");
    let db = turso::Builder::new_local(path_str)
        .build()
        .await
        .expect("raw turso database should open");
    let conn = db.connect().expect("raw turso connection should open");
    conn.pragma_update("foreign_keys", "ON")
        .await
        .expect("foreign_keys pragma should succeed");
    conn.pragma_update("busy_timeout", 5_000_u64)
        .await
        .expect("busy_timeout pragma should succeed");
    (db, conn)
}
