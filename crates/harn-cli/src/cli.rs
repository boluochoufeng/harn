//! Command-line argument parsing for `harn`.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::builder::NonEmptyStringValueParser;
use clap::error::ErrorKind;
use clap::{Args, Parser, Subcommand};
use harn_protocol::{
    ApprovalDecision, ApprovalId, CancelTarget, DriverKind, EventSeq, HomeIsolation, ProjectId,
    ProviderInstanceId, RemoveMode, ThreadId, TurnId, WorkerBatchId, WorkerRunId, WorkerTaskSpec,
    WorkerTaskTarget, WorkerWakeMode, WorkerWorkspaceMode, WorkspaceCreateMode, WorkspaceId,
};

/// Output representation selected for CLI commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputFormat {
    Human,
    Json,
}

/// Follow mode for `harn thread send`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FollowMode {
    Immediate,
    Follow,
}

/// Parsed top-level CLI invocation.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Command {
    Help(String),
    Version,
    Run(RunCommand),
}

/// Carries the shared options for a daemon request.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RunCommand {
    /// Selects human-readable or JSON output.
    pub(crate) format: OutputFormat,
    /// Overrides the socket resolved from the environment.
    pub(crate) socket: Option<PathBuf>,
    /// Identifies the operation to dispatch.
    pub(crate) action: Action,
}

/// Selects the daemon domain for a parsed request.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Status,
    /// Stops the connected daemon if idle.
    DaemonStop,
    Project(ProjectCommand),
    Workspace(WorkspaceCommand),
    Provider(ProviderCommand),
    Thread(ThreadCommand),
    Worker(WorkerCommand),
}

/// Groups worker operations by their parent conversation.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WorkerCommand {
    List,
    Dispatch {
        parent_thread_id: ThreadId,
        wake_mode: WorkerWakeMode,
        idempotency_key: Option<String>,
        tasks: WorkerTasksSource,
    },
    Status {
        parent_thread_id: ThreadId,
        batch_id: Option<WorkerBatchId>,
    },
    Cancel {
        parent_thread_id: ThreadId,
        run_id: WorkerRunId,
    },
}

/// Defers reading a task array until command execution.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WorkerTasksSource {
    Inline(Box<WorkerTaskSpec>),
    File(PathBuf),
    Stdin,
}

/// Groups the parsed project operations.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ProjectCommand {
    List,
    Add {
        root_path: String,
        name: Option<String>,
        default_base_ref: Option<String>,
    },
    Remove {
        project_id: ProjectId,
        remove_mode: RemoveMode,
    },
}

/// Groups the parsed workspace operations.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WorkspaceCommand {
    List {
        project_id: Option<ProjectId>,
    },
    Create {
        project_id: ProjectId,
        name: Option<String>,
        mode: WorkspaceCreateMode,
    },
    Remove {
        workspace_id: WorkspaceId,
        remove_mode: RemoveMode,
        child_policy: CliChildPolicy,
    },
}

/// Groups the parsed provider operations.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ProviderCommand {
    Discover,
    Update {
        instance_id: ProviderInstanceId,
        revision: Option<u64>,
        label: Option<String>,
        system_prompt: Option<Option<String>>,
        worker_access: Option<harn_protocol::WorkerAccess>,
    },
    List,
    Add {
        driver_kind: DriverKind,
        label: String,
        isolation: HomeIsolation,
        system_prompt: Option<String>,
        worker_access: harn_protocol::WorkerAccess,
    },
    Remove {
        revision: Option<u64>,
        instance_id: ProviderInstanceId,
    },
    Probe {
        model: Option<String>,
        freshness: harn_protocol::ProbeFreshness,
        instance_id: Option<ProviderInstanceId>,
    },
    Quota {
        instance_id: Option<ProviderInstanceId>,
    },
}

/// Groups the parsed thread operations.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ThreadCommand {
    List {
        workspace_id: Option<WorkspaceId>,
    },
    New {
        workspace_id: WorkspaceId,
        provider_instance_id: ProviderInstanceId,
        model_id: Option<String>,
        permission_mode: Option<String>,
        title: Option<String>,
    },
    Send {
        thread_id: ThreadId,
        message: String,
        follow: FollowMode,
    },
    Read {
        thread_id: ThreadId,
        after_seq: Option<EventSeq>,
        limit: Option<u32>,
    },
    Approve {
        thread_id: ThreadId,
        approval_id: ApprovalId,
        decision: ApprovalDecision,
    },
    Answer {
        thread_id: ThreadId,
        approval_id: ApprovalId,
        answers: BTreeMap<String, Vec<String>>,
    },
    Cancel {
        thread_id: ThreadId,
        target: CancelTarget,
    },
    /// Deletes an idle conversation and its stored history.
    Delete {
        /// Identifies the conversation to remove.
        thread_id: ThreadId,
    },
    MarkRead {
        thread_id: ThreadId,
    },
}

#[derive(Debug, Parser)]
#[command(
    name = "harn",
    version,
    about = "Machine-readable CLI client for the Harn daemon (harnd)"
)]
struct Cli {
    #[arg(
        long,
        global = true,
        overrides_with = "socket",
        value_name = "PATH",
        help_heading = "Global Options",
        help = "Override Unix socket path (default: $HARN_SOCKET or ~/.harn/run/harnd.sock)"
    )]
    socket: Option<PathBuf>,

    #[command(subcommand)]
    command: TopSubcommand,
}

#[derive(Debug, Subcommand)]
enum TopSubcommand {
    #[command(about = "Show harnd status, Focus Bar counts, and host metrics")]
    Status(StatusArgs),
    #[command(subcommand, about = "Manage the local daemon")]
    Daemon(DaemonSubcommand),
    #[command(about = "List, register, or remove local projects")]
    Project(ProjectArgs),
    #[command(
        name = "ws",
        visible_alias = "workspace",
        about = "Manage local workspaces and Git worktrees"
    )]
    Ws(WorkspaceArgs),
    #[command(about = "Manage provider account instances, health probes, and quota")]
    Provider(ProviderArgs),
    #[command(about = "Create, inspect, message, approve, and cancel agent threads")]
    Thread(ThreadArgs),
    #[command(about = "List targets, dispatch workers, and inspect or cancel runs")]
    Worker(WorkerArgs),
}

#[derive(Debug, Subcommand)]
enum DaemonSubcommand {
    #[command(about = "Stop harnd if no turns or operations are active")]
    Stop(OutputArgs),
}

#[derive(Debug, Args)]
struct OutputArgs {
    #[arg(long, help = "Emit machine-readable JSON output")]
    json: bool,
}

impl OutputArgs {
    const fn format(self) -> OutputFormat {
        if self.json {
            OutputFormat::Json
        } else {
            OutputFormat::Human
        }
    }
}

#[derive(Debug, Args)]
struct StatusArgs {
    #[arg(
        long,
        help = "Output daemon identity, event cursor, and status as JSON"
    )]
    json: bool,
}

#[derive(Debug, Args)]
struct ProjectArgs {
    #[command(subcommand)]
    command: ProjectSubcommand,
}

#[derive(Debug, Subcommand)]
enum ProjectSubcommand {
    #[command(visible_alias = "list", about = "List registered projects")]
    Ls(OutputArgs),
    #[command(about = "Add an existing Git or plain folder and its root workspace")]
    Add(ProjectAddArgs),
    #[command(visible_alias = "remove", about = "Remove a registered project")]
    Rm(ProjectRemoveArgs),
}

#[derive(Debug, Args)]
struct ProjectAddArgs {
    #[arg(
        value_name = "PATH",
        value_parser = parse_non_blank,
        help = "Path to an existing Git or plain folder"
    )]
    path: String,

    #[arg(
        long,
        value_name = "NAME",
        value_parser = NonEmptyStringValueParser::new(),
        help = "Optional display name for the project"
    )]
    name: Option<String>,

    #[arg(
        long,
        value_name = "REF",
        value_parser = NonEmptyStringValueParser::new(),
        help = "Optional default base branch or Git ref"
    )]
    base_ref: Option<String>,

    #[command(flatten)]
    output: OutputArgs,
}

#[derive(Debug, Args)]
struct ProjectRemoveArgs {
    #[arg(value_name = "PROJECT_ID", help = "Project identifier to remove")]
    project_id: ProjectId,

    #[arg(
        long,
        help = "Override dirty files, locked worktrees and initialized submodules"
    )]
    force: bool,

    #[command(flatten)]
    output: OutputArgs,
}

#[derive(Debug, Args)]
struct WorkspaceArgs {
    #[command(subcommand)]
    command: WorkspaceSubcommand,
}

#[derive(Debug, Subcommand)]
enum WorkspaceSubcommand {
    #[command(visible_alias = "list", about = "List registered workspaces")]
    Ls(WorkspaceListArgs),
    #[command(visible_alias = "new", about = "Create an isolated Git worktree")]
    Create(WorkspaceCreateArgs),
    #[command(visible_alias = "remove", about = "Remove a workspace")]
    Rm(WorkspaceRemoveArgs),
}

#[derive(Debug, Args)]
struct WorkspaceListArgs {
    #[arg(
        long,
        value_name = "PROJECT_ID",
        help = "Filter workspaces by project identifier"
    )]
    project: Option<ProjectId>,

    #[command(flatten)]
    output: OutputArgs,
}

#[derive(Debug, Args)]
struct WorkspaceCreateArgs {
    #[arg(value_name = "PROJECT_ID", help = "Owning project identifier")]
    project_id: ProjectId,

    #[arg(
        long,
        value_name = "BRANCH",
        value_parser = NonEmptyStringValueParser::new(),
        conflicts_with = "existing_branch",
        help = "New branch name (generated when omitted)"
    )]
    branch: Option<String>,

    #[arg(
        long,
        value_name = "REF",
        value_parser = NonEmptyStringValueParser::new(),
        help = "Base ref (defaults to parent HEAD or project base, diff only for --existing-branch)"
    )]
    base_ref: Option<String>,

    #[arg(
        long,
        value_name = "WORKSPACE_ID",
        conflicts_with = "existing_branch",
        help = "Parent workspace identifier for nested worktree lineage"
    )]
    parent: Option<WorkspaceId>,

    #[arg(
        long,
        value_name = "NAME",
        value_parser = NonEmptyStringValueParser::new(),
        help = "Optional display name for the workspace"
    )]
    name: Option<String>,

    #[arg(
        long,
        value_name = "BRANCH",
        value_parser = NonEmptyStringValueParser::new(),
        conflicts_with_all = ["branch", "parent"],
        help = "Check out an existing local branch in a new worktree"
    )]
    existing_branch: Option<String>,

    #[command(flatten)]
    output: OutputArgs,
}

#[derive(Debug, Args)]
#[group(multiple = false)]
struct WorkspaceChildPolicyArgs {
    #[arg(
        long,
        help = "Keep descendant workspaces and detach direct children (default)"
    )]
    keep_children: bool,

    #[arg(
        long,
        help = "Remove the target workspace together with its descendant subtree"
    )]
    remove_children: bool,
}

/// Selects whether removal needs a descendant snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CliChildPolicy {
    /// Detaches direct children.
    KeepChildren,
    /// Includes every descendant in the request.
    RemoveChildren,
}
impl WorkspaceChildPolicyArgs {
    fn into_policy(self) -> CliChildPolicy {
        match (self.keep_children, self.remove_children) {
            (false, true) => CliChildPolicy::RemoveChildren,
            (true | false, false) => CliChildPolicy::KeepChildren,
            (true, true) => unreachable!(
                "clap ArgGroup prevents combining --keep-children and --remove-children"
            ),
        }
    }
}

#[derive(Debug, Args)]
struct WorkspaceRemoveArgs {
    #[arg(value_name = "WORKSPACE_ID", help = "Workspace identifier to remove")]
    workspace_id: WorkspaceId,

    #[arg(
        long,
        help = "Override dirty files, locked worktrees and initialized submodules"
    )]
    force: bool,

    #[command(flatten)]
    child_policy: WorkspaceChildPolicyArgs,

    #[command(flatten)]
    output: OutputArgs,
}

#[derive(Debug, Args)]
struct ProviderArgs {
    #[command(subcommand)]
    command: ProviderSubcommand,
}

#[derive(Debug, Subcommand)]
enum ProviderSubcommand {
    /// Checks local driver installations.
    Discover(OutputArgs),
    /// Replaces selected settings, preserving omitted fields.
    Update(ProviderUpdateArgs),
    #[command(visible_alias = "list", about = "List provider account instances")]
    Ls(OutputArgs),
    #[command(about = "Add a provider account instance")]
    Add(ProviderAddArgs),
    #[command(
        visible_alias = "remove",
        about = "Remove an unused provider account instance"
    )]
    Rm(ProviderRemoveArgs),
    #[command(about = "Probe provider health, authentication, and model availability")]
    Probe(ProviderProbeArgs),
    #[command(about = "Refresh provider quota snapshots")]
    Quota(ProviderTargetArgs),
}

#[derive(Debug, Args)]
struct ProviderProbeArgs {
    #[command(flatten)]
    target: ProviderTargetArgs,
    #[arg(long)]
    model: Option<String>,
    #[arg(long)]
    fresh: bool,
}
#[derive(Debug, Args)]
struct ProviderUpdateArgs {
    instance_id: ProviderInstanceId,
    #[arg(long)]
    revision: Option<u64>,
    #[arg(long)]
    label: Option<String>,
    #[arg(long, conflicts_with = "clear_system_prompt")]
    system_prompt: Option<String>,
    #[arg(long)]
    clear_system_prompt: bool,
    #[arg(long,value_parser=["enabled","disabled"])]
    worker_access: Option<String>,
    #[command(flatten)]
    output: OutputArgs,
}
#[derive(Debug, Args)]
struct ProviderAddArgs {
    #[arg(
        long,
        conflicts_with = "host_default",
        help = "Allocate a private login directory (default)"
    )]
    managed: bool,
    #[arg(long)]
    system_prompt: Option<String>,
    #[arg(long)]
    disable_worker: bool,
    #[arg(value_name = "codex|agy|qwen|cursor", help = "Agent driver kind")]
    driver_kind: DriverKind,

    #[arg(
        long,
        value_name = "LABEL",
        value_parser = NonEmptyStringValueParser::new(),
        help = "Human-readable label for the provider instance"
    )]
    label: String,

    #[arg(long, help = "Use the host user's default provider credentials")]
    host_default: bool,

    #[command(flatten)]
    output: OutputArgs,
}

#[derive(Debug, Args)]
struct ProviderRemoveArgs {
    #[arg(long)]
    revision: Option<u64>,
    #[arg(
        value_name = "INSTANCE_ID",
        help = "Provider instance identifier to remove"
    )]
    instance_id: ProviderInstanceId,

    #[command(flatten)]
    output: OutputArgs,
}

#[derive(Debug, Args)]
struct ProviderTargetArgs {
    #[arg(
        value_name = "INSTANCE_ID",
        help = "Optional provider instance identifier (omitting targets all instances)"
    )]
    instance_id: Option<ProviderInstanceId>,

    #[command(flatten)]
    output: OutputArgs,
}

#[derive(Debug, Args)]
struct ThreadArgs {
    #[command(subcommand)]
    command: ThreadSubcommand,
}

#[derive(Debug, Subcommand)]
enum ThreadSubcommand {
    #[command(visible_alias = "list", about = "List conversation threads")]
    Ls(ThreadListArgs),
    #[command(visible_alias = "create", about = "Create a new conversation thread")]
    New(ThreadNewArgs),
    #[command(about = "Send a user message to a thread")]
    Send(ThreadSendArgs),
    #[command(about = "Read persisted thread events")]
    Read(ThreadReadArgs),
    #[command(about = "Resolve a pending tool or permission approval request")]
    Approve(ThreadApproveArgs),
    #[command(about = "Answer a pending structured question request")]
    Answer(ThreadAnswerArgs),
    #[command(about = "Request cancellation of an active turn")]
    Cancel(ThreadCancelArgs),
    #[command(
        visible_aliases = ["delete", "remove"],
        about = "Delete an idle conversation thread"
    )]
    Rm(ThreadTargetArgs),
    #[command(name = "mark-read", about = "Mark a thread's events as read")]
    MarkRead(ThreadTargetArgs),
}

#[derive(Debug, Args)]
struct ThreadListArgs {
    #[arg(
        long,
        value_name = "WORKSPACE_ID",
        help = "Filter threads by workspace identifier"
    )]
    workspace: Option<WorkspaceId>,

    #[command(flatten)]
    output: OutputArgs,
}

#[derive(Debug, Args)]
struct ThreadNewArgs {
    #[arg(long, value_name = "ID", help = "Workspace identifier")]
    workspace: WorkspaceId,

    #[arg(long, value_name = "ID", help = "Provider instance identifier")]
    provider: ProviderInstanceId,

    #[arg(
        long,
        value_name = "MODEL",
        value_parser = NonEmptyStringValueParser::new(),
        help = "Optional model identifier"
    )]
    model: Option<String>,

    #[arg(
        long,
        value_name = "MODE",
        value_parser = NonEmptyStringValueParser::new(),
        help = "Optional permission mode"
    )]
    mode: Option<String>,

    #[arg(
        long,
        value_name = "TITLE",
        value_parser = NonEmptyStringValueParser::new(),
        help = "Optional thread title"
    )]
    title: Option<String>,

    #[command(flatten)]
    output: OutputArgs,
}

#[derive(Debug, Args)]
struct ThreadSendArgs {
    #[arg(value_name = "THREAD_ID", help = "Target thread identifier")]
    thread_id: ThreadId,

    #[arg(value_name = "MESSAGE", help = "User message text to send")]
    message: String,

    #[arg(
        short = 'f',
        long,
        help = "Stream turn events until completion, approval, or error"
    )]
    follow: bool,

    #[command(flatten)]
    output: OutputArgs,
}

#[derive(Debug, Args)]
struct ThreadReadArgs {
    #[arg(value_name = "THREAD_ID", help = "Target thread identifier")]
    thread_id: ThreadId,

    #[arg(
        long,
        value_name = "SEQ",
        help = "Return events with sequence greater than SEQ"
    )]
    after: Option<i64>,

    #[arg(long, value_name = "N", help = "Maximum number of events to return")]
    limit: Option<u32>,

    #[command(flatten)]
    output: OutputArgs,
}

#[derive(Debug, Args)]
#[group(required = true, multiple = false)]
struct ApprovalDecisionArgs {
    #[arg(long, help = "Approve this single pending action")]
    allow_once: bool,

    #[arg(
        long,
        help = "Approve this and subsequent matching actions for the session"
    )]
    allow_session: bool,

    #[arg(
        long,
        value_name = "REASON",
        num_args = 0..=1,
        default_missing_value = "",
        help = "Deny the pending action, optionally supplying a reason (place bare --deny after IDs or before --)"
    )]
    deny: Option<String>,

    #[arg(
        long,
        value_name = "ID",
        value_parser = NonEmptyStringValueParser::new(),
        help = "Select a provider-specific approval option identifier"
    )]
    option: Option<String>,
}

impl ApprovalDecisionArgs {
    fn into_decision(self) -> ApprovalDecision {
        if self.allow_once {
            ApprovalDecision::AllowOnce
        } else if self.allow_session {
            ApprovalDecision::AllowSession
        } else if let Some(reason) = self.deny {
            ApprovalDecision::Deny {
                reason: (!reason.is_empty()).then_some(reason),
            }
        } else if let Some(option_id) = self.option {
            ApprovalDecision::SelectOption { option_id }
        } else {
            unreachable!("clap ArgGroup guarantees one approval decision flag is present")
        }
    }
}

#[derive(Debug, Args)]
struct ThreadApproveArgs {
    #[arg(value_name = "THREAD_ID", help = "Target thread identifier")]
    thread_id: ThreadId,

    #[arg(value_name = "APPROVAL_ID", help = "Pending approval identifier")]
    approval_id: ApprovalId,

    #[command(flatten)]
    decision: ApprovalDecisionArgs,

    #[command(flatten)]
    output: OutputArgs,
}

#[derive(Debug, Clone)]
struct AnswerPair {
    question_id: String,
    value: String,
}

#[derive(Debug, Args)]
struct ThreadAnswerArgs {
    #[arg(value_name = "THREAD_ID", help = "Target thread identifier")]
    thread_id: ThreadId,

    #[arg(
        value_name = "APPROVAL_ID",
        help = "Pending question approval identifier"
    )]
    approval_id: ApprovalId,

    #[arg(
        long = "answer",
        value_name = "QUESTION_ID=VALUE",
        required = true,
        value_parser = parse_answer_pair,
        help = "Question response in `<question_id>=<value>` format (repeatable)"
    )]
    answers: Vec<AnswerPair>,

    #[command(flatten)]
    output: OutputArgs,
}

#[derive(Debug, Args)]
struct ThreadCancelArgs {
    #[command(flatten)]
    thread: ThreadTargetArgs,
    #[arg(long, help = "Cancel only this observed turn")]
    turn_id: Option<TurnId>,
}

#[derive(Debug, Args)]
struct ThreadTargetArgs {
    #[arg(value_name = "THREAD_ID", help = "Target thread identifier")]
    thread_id: ThreadId,

    #[command(flatten)]
    output: OutputArgs,
}

#[derive(Debug, Args)]
struct WorkerArgs {
    #[command(subcommand)]
    command: WorkerSubcommand,
}

#[derive(Debug, Subcommand)]
enum WorkerSubcommand {
    #[command(
        visible_alias = "ls",
        about = "List providers enabled for worker dispatch"
    )]
    List(OutputArgs),
    #[command(about = "Dispatch one task or a JSON array of tasks")]
    Dispatch(WorkerDispatchArgs),
    #[command(about = "Show worker batches for a parent thread")]
    Status(WorkerStatusArgs),
    #[command(about = "Request cancellation of a worker run")]
    Cancel(WorkerCancelArgs),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum CliWakeMode {
    Manual,
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum CliWorkspaceMode {
    Inherit,
    NewChild,
}

#[derive(Debug, Args)]
#[command(group(clap::ArgGroup::new("dispatch_source")
    .required(true).args(["tasks_file", "provider", "worker_thread"])))]
struct WorkerDispatchArgs {
    #[arg(long, value_name = "THREAD_ID", help = "Parent thread identifier")]
    parent: ThreadId,

    #[arg(
        long,
        value_enum,
        default_value_t = CliWakeMode::Manual,
        help = "When to wake the parent"
    )]
    wake_mode: CliWakeMode,

    #[arg(
        long,
        value_name = "KEY",
        help = "Replay a previous dispatch with the same key and tasks",
        value_parser = NonEmptyStringValueParser::new()
    )]
    idempotency_key: Option<String>,

    #[arg(
        long,
        value_name = "PATH|-",
        help = "Read a WorkerTaskSpec JSON array from a file or - for stdin"
    )]
    tasks_file: Option<PathBuf>,

    #[arg(
        long,
        value_name = "INSTANCE_ID",
        help = "Start a new worker with this provider"
    )]
    provider: Option<ProviderInstanceId>,

    #[arg(long, value_name = "THREAD_ID", help = "Reuse an existing worker")]
    worker_thread: Option<ThreadId>,

    #[arg(
        long,
        value_name = "TEXT",
        help = "Instructions for a single task (required without --tasks-file)",
        required_unless_present = "tasks_file",
        conflicts_with = "tasks_file",
        value_parser = parse_non_blank
    )]
    brief: Option<String>,

    #[arg(
        long,
        value_enum,
        conflicts_with_all = ["tasks_file", "worker_thread"],
        help = "Workspace for a new worker (default: inherit)"
    )]
    workspace_mode: Option<CliWorkspaceMode>,

    #[arg(
        long,
        conflicts_with_all = ["tasks_file", "worker_thread"],
        value_parser = parse_non_blank,
        help = "Branch for --workspace-mode new-child"
    )]
    branch: Option<String>,

    #[arg(
        long,
        conflicts_with_all = ["tasks_file", "worker_thread"],
        value_parser = NonEmptyStringValueParser::new(),
        help = "Model for the new worker"
    )]
    model: Option<String>,

    #[arg(
        long,
        conflicts_with = "tasks_file",
        value_parser = NonEmptyStringValueParser::new(),
        help = "Reasoning effort for this task"
    )]
    effort: Option<String>,

    #[arg(
        long = "path",
        value_name = "PATH",
        conflicts_with = "tasks_file",
        value_parser = parse_non_blank,
        help = "Workspace-relative path (repeatable)"
    )]
    paths: Vec<String>,

    #[command(flatten)]
    output: OutputArgs,
}

#[derive(Debug, Args)]
struct WorkerStatusArgs {
    #[arg(long, value_name = "THREAD_ID", help = "Parent thread identifier")]
    parent: ThreadId,
    #[arg(long, value_name = "BATCH_ID", help = "Show only this batch")]
    batch: Option<WorkerBatchId>,
    #[command(flatten)]
    output: OutputArgs,
}

#[derive(Debug, Args)]
struct WorkerCancelArgs {
    #[arg(long, value_name = "THREAD_ID", help = "Parent thread identifier")]
    parent: ThreadId,
    #[arg(long, value_name = "RUN_ID", help = "Worker run to cancel")]
    run: WorkerRunId,
    #[command(flatten)]
    output: OutputArgs,
}

/// Parses raw CLI arguments (excluding `argv[0]`) into a typed [`Command`].
pub(crate) fn parse_args<I>(args: I) -> Result<Command>
where
    I: IntoIterator<Item = OsString>,
{
    match Cli::try_parse_from(std::iter::once(OsString::from("harn")).chain(args)) {
        Ok(parsed) => parsed.into_command(),
        Err(err) => match err.kind() {
            ErrorKind::DisplayHelp => Ok(Command::Help(err.to_string().trim_end().to_owned())),
            ErrorKind::DisplayVersion => Ok(Command::Version),
            _ => Err(anyhow::Error::new(err)),
        },
    }
}

impl Cli {
    fn into_command(self) -> Result<Command> {
        let (format, action) = match self.command {
            TopSubcommand::Daemon(DaemonSubcommand::Stop(args)) => {
                (args.format(), Action::DaemonStop)
            }
            TopSubcommand::Status(args) => (
                if args.json {
                    OutputFormat::Json
                } else {
                    OutputFormat::Human
                },
                Action::Status,
            ),
            TopSubcommand::Project(cmd) => {
                let (format, command) = into_project_command(cmd.command);
                (format, Action::Project(command))
            }
            TopSubcommand::Ws(cmd) => {
                let (format, command) = into_workspace_command(cmd.command);
                (format, Action::Workspace(command))
            }
            TopSubcommand::Provider(cmd) => {
                let (format, command) = into_provider_command(cmd.command);
                (format, Action::Provider(command))
            }
            TopSubcommand::Worker(cmd) => {
                let (format, command) = into_worker_command(cmd.command)?;
                (format, Action::Worker(command))
            }
            TopSubcommand::Thread(cmd) => {
                let (format, command) = into_thread_command(cmd.command);
                (format, Action::Thread(command))
            }
        };
        Ok(Command::Run(RunCommand {
            format,
            socket: self.socket,
            action,
        }))
    }
}

fn into_worker_command(command: WorkerSubcommand) -> Result<(OutputFormat, WorkerCommand)> {
    Ok(match command {
        WorkerSubcommand::List(output) => (output.format(), WorkerCommand::List),
        WorkerSubcommand::Status(args) => (
            args.output.format(),
            WorkerCommand::Status {
                parent_thread_id: args.parent,
                batch_id: args.batch,
            },
        ),
        WorkerSubcommand::Cancel(args) => (
            args.output.format(),
            WorkerCommand::Cancel {
                parent_thread_id: args.parent,
                run_id: args.run,
            },
        ),
        WorkerSubcommand::Dispatch(args) => {
            let tasks = if let Some(path) = args.tasks_file {
                if path.as_os_str() == "-" {
                    WorkerTasksSource::Stdin
                } else {
                    WorkerTasksSource::File(path)
                }
            } else {
                let target = if let Some(worker_thread_id) = args.worker_thread {
                    WorkerTaskTarget::ExistingWorker { worker_thread_id }
                } else {
                    let workspace = match args.workspace_mode {
                        Some(CliWorkspaceMode::NewChild) => WorkerWorkspaceMode::NewChild {
                            branch_name: args.branch,
                        },
                        _ if args.branch.is_some() => {
                            bail!("--branch requires --workspace-mode new-child")
                        }
                        _ => WorkerWorkspaceMode::Inherit {},
                    };
                    WorkerTaskTarget::NewThread {
                        provider_instance_id: args
                            .provider
                            .expect("clap requires exactly one dispatch source"),
                        model_id: args.model,
                        workspace,
                    }
                };
                WorkerTasksSource::Inline(Box::new(WorkerTaskSpec {
                    target,
                    brief: args.brief.expect("clap requires a brief for inline tasks"),
                    paths: args.paths,
                    reasoning_effort: args.effort,
                }))
            };
            (
                args.output.format(),
                WorkerCommand::Dispatch {
                    parent_thread_id: args.parent,
                    wake_mode: match args.wake_mode {
                        CliWakeMode::Manual => WorkerWakeMode::Manual,
                        CliWakeMode::Auto => WorkerWakeMode::Auto,
                    },
                    idempotency_key: args.idempotency_key,
                    tasks,
                },
            )
        }
    })
}

fn into_project_command(command: ProjectSubcommand) -> (OutputFormat, ProjectCommand) {
    match command {
        ProjectSubcommand::Ls(output) => (output.format(), ProjectCommand::List),
        ProjectSubcommand::Add(args) => (
            args.output.format(),
            ProjectCommand::Add {
                root_path: args.path,
                name: args.name,
                default_base_ref: args.base_ref,
            },
        ),
        ProjectSubcommand::Rm(args) => (
            args.output.format(),
            ProjectCommand::Remove {
                project_id: args.project_id,
                remove_mode: if args.force {
                    RemoveMode::Force
                } else {
                    RemoveMode::Safe
                },
            },
        ),
    }
}

fn into_workspace_command(command: WorkspaceSubcommand) -> (OutputFormat, WorkspaceCommand) {
    match command {
        WorkspaceSubcommand::Ls(args) => (
            args.output.format(),
            WorkspaceCommand::List {
                project_id: args.project,
            },
        ),
        WorkspaceSubcommand::Create(args) => {
            let mode = match args.existing_branch {
                Some(branch_name) => WorkspaceCreateMode::ExistingBranchWorktree {
                    branch_name,
                    base_ref: args.base_ref,
                },
                None => WorkspaceCreateMode::NewWorktree {
                    branch_name: args.branch,
                    base_ref: args.base_ref,
                    parent_workspace_id: args.parent,
                },
            };
            (
                args.output.format(),
                WorkspaceCommand::Create {
                    project_id: args.project_id,
                    name: args.name,
                    mode,
                },
            )
        }
        WorkspaceSubcommand::Rm(args) => (
            args.output.format(),
            WorkspaceCommand::Remove {
                workspace_id: args.workspace_id,
                remove_mode: if args.force {
                    RemoveMode::Force
                } else {
                    RemoveMode::Safe
                },
                child_policy: args.child_policy.into_policy(),
            },
        ),
    }
}

fn into_provider_command(command: ProviderSubcommand) -> (OutputFormat, ProviderCommand) {
    match command {
        ProviderSubcommand::Discover(o) => (o.format(), ProviderCommand::Discover),
        ProviderSubcommand::Update(a) => (
            a.output.format(),
            ProviderCommand::Update {
                instance_id: a.instance_id,
                revision: a.revision,
                label: a.label,
                system_prompt: if a.clear_system_prompt {
                    Some(None)
                } else {
                    a.system_prompt.map(Some)
                },
                worker_access: a.worker_access.map(|s| {
                    if s == "enabled" {
                        harn_protocol::WorkerAccess::Enabled
                    } else {
                        harn_protocol::WorkerAccess::Disabled
                    }
                }),
            },
        ),
        ProviderSubcommand::Ls(output) => (output.format(), ProviderCommand::List),
        ProviderSubcommand::Add(args) => (
            args.output.format(),
            ProviderCommand::Add {
                system_prompt: args.system_prompt,
                worker_access: if args.disable_worker {
                    harn_protocol::WorkerAccess::Disabled
                } else {
                    harn_protocol::WorkerAccess::Enabled
                },
                driver_kind: args.driver_kind,
                label: args.label,
                isolation: if args.host_default {
                    HomeIsolation::HostDefault
                } else {
                    HomeIsolation::Managed
                },
            },
        ),
        ProviderSubcommand::Rm(args) => (
            args.output.format(),
            ProviderCommand::Remove {
                revision: args.revision,
                instance_id: args.instance_id,
            },
        ),
        ProviderSubcommand::Probe(args) => (
            args.target.output.format(),
            ProviderCommand::Probe {
                instance_id: args.target.instance_id,
                model: args.model,
                freshness: if args.fresh {
                    harn_protocol::ProbeFreshness::ForceRefresh
                } else {
                    harn_protocol::ProbeFreshness::CachedOrProbe
                },
            },
        ),
        ProviderSubcommand::Quota(args) => (
            args.output.format(),
            ProviderCommand::Quota {
                instance_id: args.instance_id,
            },
        ),
    }
}

fn into_thread_command(command: ThreadSubcommand) -> (OutputFormat, ThreadCommand) {
    match command {
        ThreadSubcommand::Ls(args) => (
            args.output.format(),
            ThreadCommand::List {
                workspace_id: args.workspace,
            },
        ),
        ThreadSubcommand::New(args) => (
            args.output.format(),
            ThreadCommand::New {
                workspace_id: args.workspace,
                provider_instance_id: args.provider,
                model_id: args.model,
                permission_mode: args.mode,
                title: args.title,
            },
        ),
        ThreadSubcommand::Send(args) => (
            args.output.format(),
            ThreadCommand::Send {
                thread_id: args.thread_id,
                message: args.message,
                follow: if args.follow {
                    FollowMode::Follow
                } else {
                    FollowMode::Immediate
                },
            },
        ),
        ThreadSubcommand::Read(args) => (
            args.output.format(),
            ThreadCommand::Read {
                thread_id: args.thread_id,
                after_seq: args.after.map(EventSeq::new),
                limit: args.limit,
            },
        ),
        ThreadSubcommand::Approve(args) => (
            args.output.format(),
            ThreadCommand::Approve {
                thread_id: args.thread_id,
                approval_id: args.approval_id,
                decision: args.decision.into_decision(),
            },
        ),
        ThreadSubcommand::Answer(args) => {
            let mut answers: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for pair in args.answers {
                answers
                    .entry(pair.question_id)
                    .or_default()
                    .push(pair.value);
            }
            (
                args.output.format(),
                ThreadCommand::Answer {
                    thread_id: args.thread_id,
                    approval_id: args.approval_id,
                    answers,
                },
            )
        }
        ThreadSubcommand::Cancel(args) => (
            args.thread.output.format(),
            ThreadCommand::Cancel {
                thread_id: args.thread.thread_id,
                target: args.turn_id.map_or(CancelTarget::ActiveTurn, |turn_id| {
                    CancelTarget::Turn { turn_id }
                }),
            },
        ),
        ThreadSubcommand::Rm(args) => (
            args.output.format(),
            ThreadCommand::Delete {
                thread_id: args.thread_id,
            },
        ),
        ThreadSubcommand::MarkRead(args) => (
            args.output.format(),
            ThreadCommand::MarkRead {
                thread_id: args.thread_id,
            },
        ),
    }
}

fn parse_non_blank(raw: &str) -> std::result::Result<String, &'static str> {
    if raw.trim().is_empty() {
        return Err("value must not be empty");
    }
    Ok(raw.to_owned())
}

fn parse_answer_pair(raw: &str) -> std::result::Result<AnswerPair, String> {
    let Some((key, value)) = raw.split_once('=') else {
        return Err(format!(
            "must use `<question_id>=<value>` format, got `{raw}`"
        ));
    };
    let key = key.trim();
    if key.is_empty() {
        return Err("question_id must not be empty".to_owned());
    }
    Ok(AnswerPair {
        question_id: key.to_owned(),
        value: value.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory as _;

    use super::*;

    fn os_args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn clap_command_definition_is_valid() {
        Cli::command().debug_assert();
    }

    fn parse_worker(args: &[&str]) -> Result<(OutputFormat, WorkerCommand)> {
        let cmd = parse_args(std::iter::once(OsString::from("worker")).chain(os_args(args)))?;
        let Command::Run(RunCommand {
            format,
            action: Action::Worker(worker),
            ..
        }) = cmd
        else {
            panic!("expected worker command for {args:?}");
        };
        Ok((format, worker))
    }

    #[test]
    fn parses_worker_list_status_and_cancel() {
        for name in ["list", "ls"] {
            assert_eq!(
                parse_worker(&[name]).unwrap(),
                (OutputFormat::Human, WorkerCommand::List)
            );
            assert_eq!(
                parse_worker(&[name, "--json"]).unwrap(),
                (OutputFormat::Json, WorkerCommand::List)
            );
        }
        assert_eq!(
            parse_worker(&["status", "--parent", "p", "--batch", "b", "--json"]).unwrap(),
            (
                OutputFormat::Json,
                WorkerCommand::Status {
                    parent_thread_id: "p".parse().unwrap(),
                    batch_id: Some("b".parse().unwrap())
                }
            )
        );
        assert_eq!(
            parse_worker(&["cancel", "--parent", "p", "--run", "r"]).unwrap(),
            (
                OutputFormat::Human,
                WorkerCommand::Cancel {
                    parent_thread_id: "p".parse().unwrap(),
                    run_id: "r".parse().unwrap()
                }
            )
        );
        for args in [
            &["status"][..],
            &["cancel", "--run", "r"],
            &["cancel", "--parent", "p"],
            &["dispatch", "--tasks-file", "-"],
        ] {
            assert!(parse_worker(args).is_err(), "{args:?}");
        }
    }

    fn dispatch(args: &[&str]) -> Result<(OutputFormat, WorkerCommand)> {
        parse_worker(&[&["dispatch", "--parent", "p"][..], args].concat())
    }

    #[test]
    fn parses_worker_dispatch_sources_and_defaults() {
        let defaults = |tasks| {
            (
                OutputFormat::Human,
                WorkerCommand::Dispatch {
                    parent_thread_id: "p".parse().unwrap(),
                    wake_mode: WorkerWakeMode::Manual,
                    idempotency_key: None,
                    tasks,
                },
            )
        };
        assert_eq!(
            dispatch(&["--tasks-file", "tasks.json"]).unwrap(),
            defaults(WorkerTasksSource::File("tasks.json".into()))
        );
        assert_eq!(
            dispatch(&["--tasks-file", "-"]).unwrap(),
            defaults(WorkerTasksSource::Stdin)
        );
        for (extra, workspace) in [
            (&[][..], WorkerWorkspaceMode::Inherit {}),
            (
                &["--workspace-mode", "inherit"],
                WorkerWorkspaceMode::Inherit {},
            ),
            (
                &["--workspace-mode", "new-child"],
                WorkerWorkspaceMode::NewChild { branch_name: None },
            ),
        ] {
            let args = [&["--provider", "a", "--brief", "review"][..], extra].concat();
            assert_eq!(
                dispatch(&args).unwrap(),
                defaults(WorkerTasksSource::Inline(Box::new(WorkerTaskSpec {
                    target: WorkerTaskTarget::NewThread {
                        provider_instance_id: "a".parse().unwrap(),
                        model_id: None,
                        workspace
                    },
                    brief: "review".into(),
                    paths: vec![],
                    reasoning_effort: None,
                })))
            );
        }
    }

    #[test]
    fn parses_worker_dispatch_options_for_new_and_reused_threads() {
        for (flags, target) in [
            (
                &[
                    "--provider",
                    "a",
                    "--workspace-mode",
                    "new-child",
                    "--branch",
                    "topic",
                    "--model",
                    "m",
                ][..],
                WorkerTaskTarget::NewThread {
                    provider_instance_id: "a".parse().unwrap(),
                    model_id: Some("m".into()),
                    workspace: WorkerWorkspaceMode::NewChild {
                        branch_name: Some("topic".into()),
                    },
                },
            ),
            (
                &["--worker-thread", "w"],
                WorkerTaskTarget::ExistingWorker {
                    worker_thread_id: "w".parse().unwrap(),
                },
            ),
        ] {
            let args = [
                flags,
                &[
                    "--brief",
                    "fix",
                    "--effort",
                    "high",
                    "--path",
                    "a",
                    "--path",
                    "b",
                    "--wake-mode",
                    "auto",
                    "--idempotency-key",
                    "key",
                    "--json",
                ],
            ]
            .concat();
            assert_eq!(
                dispatch(&args).unwrap(),
                (
                    OutputFormat::Json,
                    WorkerCommand::Dispatch {
                        parent_thread_id: "p".parse().unwrap(),
                        wake_mode: WorkerWakeMode::Auto,
                        idempotency_key: Some("key".into()),
                        tasks: WorkerTasksSource::Inline(Box::new(WorkerTaskSpec {
                            target,
                            brief: "fix".into(),
                            paths: vec!["a".into(), "b".into()],
                            reasoning_effort: Some("high".into()),
                        })),
                    }
                )
            );
        }
    }

    #[test]
    fn rejects_invalid_worker_dispatch_options() {
        for args in [
            &["--brief", "review"][..],
            &["--provider", "a"],
            &["--worker-thread", "w"],
            &[
                "--provider",
                "a",
                "--worker-thread",
                "w",
                "--brief",
                "review",
            ],
            &["--provider", "a", "--brief", " "],
            &["--provider", "a", "--brief", "x", "--path", " "],
            &[
                "--provider",
                "a",
                "--brief",
                "x",
                "--workspace-mode",
                "new-child",
                "--branch",
                " ",
            ],
            &["--tasks-file", ""],
            &["--tasks-file", "--json"],
        ] {
            assert!(dispatch(args).is_err(), "{args:?}");
        }
        for flag in [
            "--provider",
            "--worker-thread",
            "--brief",
            "--workspace-mode",
            "--branch",
            "--model",
            "--effort",
            "--path",
        ] {
            assert!(
                dispatch(&["--tasks-file", "-", flag, "new-child"]).is_err(),
                "{flag}"
            );
        }
        for flag in ["--model", "--workspace-mode", "--branch"] {
            assert!(
                dispatch(&["--worker-thread", "w", "--brief", "x", flag, "new-child"]).is_err(),
                "{flag}"
            );
        }
        for mode in [&[][..], &["--workspace-mode", "inherit"]] {
            let args = [
                &["--provider", "a", "--brief", "x", "--branch", "topic"][..],
                mode,
            ]
            .concat();
            assert!(
                dispatch(&args)
                    .unwrap_err()
                    .to_string()
                    .contains("--branch requires --workspace-mode new-child")
            );
        }
    }

    #[test]
    fn parses_daemon_stop() {
        for (args, socket, format) in [
            (&["daemon", "stop"][..], None, OutputFormat::Human),
            (
                &["--socket", "/tmp/a.sock", "daemon", "stop", "--json"],
                Some("/tmp/a.sock"),
                OutputFormat::Json,
            ),
            (
                &["daemon", "stop", "--socket=/tmp/b.sock"],
                Some("/tmp/b.sock"),
                OutputFormat::Human,
            ),
        ] {
            assert_eq!(
                parse_args(os_args(args)).unwrap(),
                Command::Run(RunCommand {
                    action: Action::DaemonStop,
                    socket: socket.map(PathBuf::from),
                    format
                })
            );
        }
        assert!(parse_args(os_args(&["daemon", "stop", "--force"])).is_err());
    }

    #[test]
    fn parses_status_options_before_and_after_subcommand() {
        assert_eq!(
            parse_args(os_args(&["status"])).unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Human,
                socket: None,
                action: Action::Status,
            })
        );
        assert_eq!(
            parse_args(os_args(&["status", "--json", "--socket", "/tmp/a.sock"])).unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Json,
                socket: Some(PathBuf::from("/tmp/a.sock")),
                action: Action::Status,
            })
        );
        assert_eq!(
            parse_args(os_args(&["--socket=/tmp/b.sock", "status", "--json"])).unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Json,
                socket: Some(PathBuf::from("/tmp/b.sock")),
                action: Action::Status,
            })
        );
        assert_eq!(
            parse_args(os_args(&[
                "--socket=/tmp/a.sock",
                "status",
                "--socket=/tmp/b.sock",
            ]))
            .unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Human,
                socket: Some(PathBuf::from("/tmp/b.sock")),
                action: Action::Status,
            })
        );
        assert_eq!(
            parse_args(os_args(&[
                "status",
                "--socket",
                "/tmp/a.sock",
                "--socket=/tmp/b.sock",
            ]))
            .unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Human,
                socket: Some(PathBuf::from("/tmp/b.sock")),
                action: Action::Status,
            })
        );
        assert_eq!(
            parse_args(os_args(&[
                "ws",
                "--socket",
                "/tmp/a.sock",
                "ls",
                "--socket",
                "/tmp/b.sock",
            ]))
            .unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Human,
                socket: Some(PathBuf::from("/tmp/b.sock")),
                action: Action::Workspace(WorkspaceCommand::List { project_id: None }),
            })
        );
    }

    #[test]
    fn parses_help_and_version_flags() {
        let Command::Help(top_help) = parse_args(os_args(&["--help"])).unwrap() else {
            panic!("expected top-level help");
        };
        assert!(top_help.contains("Usage: harn"));

        assert_eq!(parse_args(os_args(&["-V"])).unwrap(), Command::Version);

        let Command::Help(status_help) = parse_args(os_args(&["status", "--help"])).unwrap() else {
            panic!("expected status help");
        };
        assert!(status_help.contains("Usage: harn status"));

        let Command::Help(thread_help) = parse_args(os_args(&["thread", "--help"])).unwrap() else {
            panic!("expected thread help");
        };
        assert!(thread_help.contains("Usage: harn thread"));
    }

    #[test]
    fn parses_project_ws_and_provider_commands() {
        assert_eq!(
            parse_args(os_args(&["project", "list", "--json"])).unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Json,
                socket: None,
                action: Action::Project(ProjectCommand::List),
            })
        );

        assert_eq!(
            parse_args(os_args(&[
                "project",
                "add",
                "/tmp/repo",
                "--name",
                "demo",
                "--base-ref",
                "main",
                "--json"
            ]))
            .unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Json,
                socket: None,
                action: Action::Project(ProjectCommand::Add {
                    root_path: "/tmp/repo".to_owned(),
                    name: Some("demo".to_owned()),
                    default_base_ref: Some("main".to_owned()),
                }),
            })
        );

        assert_eq!(
            parse_args(os_args(&[
                "workspace",
                "list",
                "--project",
                "prj_1",
                "--json"
            ]))
            .unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Json,
                socket: None,
                action: Action::Workspace(WorkspaceCommand::List {
                    project_id: Some(ProjectId::try_new("prj_1").unwrap()),
                }),
            })
        );

        assert!(parse_args(os_args(&["ws", "register", "prj_1", "/tmp/repo"])).is_err());
        assert_eq!(
            parse_args(os_args(&[
                "provider",
                "add",
                "codex",
                "--label",
                "Work",
                "--host-default",
                "--json"
            ]))
            .unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Json,
                socket: None,
                action: Action::Provider(ProviderCommand::Add {
                    system_prompt: None,
                    worker_access: Default::default(),
                    driver_kind: DriverKind::Codex,
                    label: "Work".to_owned(),
                    isolation: HomeIsolation::HostDefault,
                }),
            })
        );

        for driver_kind in [DriverKind::Agy, DriverKind::Qwen, DriverKind::Cursor] {
            assert_eq!(
                parse_args(os_args(&[
                    "provider",
                    "add",
                    driver_kind.as_str(),
                    "--label",
                    "Work",
                ]))
                .unwrap(),
                Command::Run(RunCommand {
                    format: OutputFormat::Human,
                    socket: None,
                    action: Action::Provider(ProviderCommand::Add {
                        system_prompt: None,
                        worker_access: Default::default(),
                        driver_kind,
                        label: "Work".to_owned(),
                        isolation: HomeIsolation::Managed,
                    }),
                })
            );
        }

        assert_eq!(
            parse_args(os_args(&["provider", "probe"])).unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Human,
                socket: None,
                action: Action::Provider(ProviderCommand::Probe {
                    instance_id: None,
                    model: None,
                    freshness: Default::default()
                }),
            })
        );
        assert_eq!(
            parse_args(os_args(&["provider", "quota", "prv_1", "--json"])).unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Json,
                socket: None,
                action: Action::Provider(ProviderCommand::Quota {
                    instance_id: Some(ProviderInstanceId::try_new("prv_1").unwrap()),
                }),
            })
        );
    }

    #[test]
    fn parses_thread_lifecycle_commands() {
        assert_eq!(
            parse_args(os_args(&[
                "thread",
                "create",
                "--workspace",
                "ws_1",
                "--provider",
                "prv_1",
                "--model",
                "gpt-5-codex",
                "--mode",
                "read-only",
                "--title",
                "Fix bug",
                "--json"
            ]))
            .unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Json,
                socket: None,
                action: Action::Thread(ThreadCommand::New {
                    workspace_id: WorkspaceId::try_new("ws_1").unwrap(),
                    provider_instance_id: ProviderInstanceId::try_new("prv_1").unwrap(),
                    model_id: Some("gpt-5-codex".to_owned()),
                    permission_mode: Some("read-only".to_owned()),
                    title: Some("Fix bug".to_owned()),
                }),
            })
        );

        assert_eq!(
            parse_args(os_args(&["thread", "send", "thr_1", "hello", "-f"])).unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Human,
                socket: None,
                action: Action::Thread(ThreadCommand::Send {
                    thread_id: ThreadId::try_new("thr_1").unwrap(),
                    message: "hello".to_owned(),
                    follow: FollowMode::Follow,
                }),
            })
        );

        assert_eq!(
            parse_args(os_args(&["thread", "send", "thr_1", "--", "- fix lint"])).unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Human,
                socket: None,
                action: Action::Thread(ThreadCommand::Send {
                    thread_id: ThreadId::try_new("thr_1").unwrap(),
                    message: "- fix lint".to_owned(),
                    follow: FollowMode::Immediate,
                }),
            })
        );

        assert_eq!(
            parse_args(os_args(&[
                "thread", "read", "thr_1", "--after", "42", "--limit", "10", "--json"
            ]))
            .unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Json,
                socket: None,
                action: Action::Thread(ThreadCommand::Read {
                    thread_id: ThreadId::try_new("thr_1").unwrap(),
                    after_seq: Some(EventSeq::new(42)),
                    limit: Some(10),
                }),
            })
        );

        assert_eq!(
            parse_args(os_args(&["thread", "cancel", "thr_1"])).unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Human,
                socket: None,
                action: Action::Thread(ThreadCommand::Cancel {
                    target: CancelTarget::ActiveTurn,
                    thread_id: ThreadId::try_new("thr_1").unwrap(),
                }),
            })
        );
        assert_eq!(
            parse_args(os_args(&["thread", "mark-read", "thr_1", "--json"])).unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Json,
                socket: None,
                action: Action::Thread(ThreadCommand::MarkRead {
                    thread_id: ThreadId::try_new("thr_1").unwrap(),
                }),
            })
        );
    }

    #[test]
    fn thread_cancel_alone_accepts_a_turn_guard() {
        let command =
            parse_args(os_args(&["thread", "cancel", "thr", "--turn-id", "turn"])).unwrap();
        assert!(
            matches!(command,Command::Run(RunCommand{action:Action::Thread(ThreadCommand::Cancel{thread_id,target:CancelTarget::Turn{turn_id}}),..}) if thread_id.as_str()=="thr" && turn_id.as_str()=="turn")
        );
        for action in ["rm", "mark-read"] {
            assert!(parse_args(os_args(&["thread", action, "thr", "--turn-id", "turn"])).is_err());
        }
    }

    #[test]
    fn parses_thread_deletion_and_aliases() {
        for name in ["rm", "delete", "remove"] {
            assert_eq!(
                parse_args(os_args(&["thread", name, "thr_1", "--json"])).unwrap(),
                Command::Run(RunCommand {
                    format: OutputFormat::Json,
                    socket: None,
                    action: Action::Thread(ThreadCommand::Delete {
                        thread_id: ThreadId::try_new("thr_1").unwrap()
                    }),
                })
            );
            assert!(parse_args(os_args(&["thread", name])).is_err());
        }
    }

    #[test]
    fn parses_thread_decision_commands() {
        assert_eq!(
            parse_args(os_args(&[
                "thread",
                "approve",
                "thr_1",
                "apr_1",
                "--allow-once"
            ]))
            .unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Human,
                socket: None,
                action: Action::Thread(ThreadCommand::Approve {
                    thread_id: ThreadId::try_new("thr_1").unwrap(),
                    approval_id: ApprovalId::try_new("apr_1").unwrap(),
                    decision: ApprovalDecision::AllowOnce,
                }),
            })
        );

        assert_eq!(
            parse_args(os_args(&[
                "thread",
                "approve",
                "thr_1",
                "apr_1",
                "--allow-session",
                "--json"
            ]))
            .unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Json,
                socket: None,
                action: Action::Thread(ThreadCommand::Approve {
                    thread_id: ThreadId::try_new("thr_1").unwrap(),
                    approval_id: ApprovalId::try_new("apr_1").unwrap(),
                    decision: ApprovalDecision::AllowSession,
                }),
            })
        );

        assert_eq!(
            parse_args(os_args(&[
                "thread",
                "approve",
                "thr_1",
                "apr_1",
                "--deny",
                "too risky",
                "--json"
            ]))
            .unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Json,
                socket: None,
                action: Action::Thread(ThreadCommand::Approve {
                    thread_id: ThreadId::try_new("thr_1").unwrap(),
                    approval_id: ApprovalId::try_new("apr_1").unwrap(),
                    decision: ApprovalDecision::Deny {
                        reason: Some("too risky".to_owned()),
                    },
                }),
            })
        );

        assert_eq!(
            parse_args(os_args(&[
                "thread",
                "approve",
                "thr_1",
                "apr_1",
                "--deny=too risky",
                "--json"
            ]))
            .unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Json,
                socket: None,
                action: Action::Thread(ThreadCommand::Approve {
                    thread_id: ThreadId::try_new("thr_1").unwrap(),
                    approval_id: ApprovalId::try_new("apr_1").unwrap(),
                    decision: ApprovalDecision::Deny {
                        reason: Some("too risky".to_owned()),
                    },
                }),
            })
        );

        assert_eq!(
            parse_args(os_args(&[
                "thread", "approve", "thr_1", "apr_1", "--deny", "--json"
            ]))
            .unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Json,
                socket: None,
                action: Action::Thread(ThreadCommand::Approve {
                    thread_id: ThreadId::try_new("thr_1").unwrap(),
                    approval_id: ApprovalId::try_new("apr_1").unwrap(),
                    decision: ApprovalDecision::Deny { reason: None },
                }),
            })
        );

        assert_eq!(
            parse_args(os_args(&["thread", "approve", "thr_1", "apr_1", "--deny"])).unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Human,
                socket: None,
                action: Action::Thread(ThreadCommand::Approve {
                    thread_id: ThreadId::try_new("thr_1").unwrap(),
                    approval_id: ApprovalId::try_new("apr_1").unwrap(),
                    decision: ApprovalDecision::Deny { reason: None },
                }),
            })
        );

        assert_eq!(
            parse_args(os_args(&[
                "thread", "approve", "--deny", "--", "thr_1", "apr_1",
            ]))
            .unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Human,
                socket: None,
                action: Action::Thread(ThreadCommand::Approve {
                    thread_id: ThreadId::try_new("thr_1").unwrap(),
                    approval_id: ApprovalId::try_new("apr_1").unwrap(),
                    decision: ApprovalDecision::Deny { reason: None },
                }),
            })
        );

        assert!(
            parse_args(os_args(&["thread", "approve", "--deny", "thr_1", "apr_1"])).is_err(),
            "bare --deny before positional IDs consumes the first ID as reason"
        );

        assert_eq!(
            parse_args(os_args(&[
                "thread",
                "approve",
                "thr_1",
                "apr_1",
                "--option",
                "acceptForSession"
            ]))
            .unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Human,
                socket: None,
                action: Action::Thread(ThreadCommand::Approve {
                    thread_id: ThreadId::try_new("thr_1").unwrap(),
                    approval_id: ApprovalId::try_new("apr_1").unwrap(),
                    decision: ApprovalDecision::SelectOption {
                        option_id: "acceptForSession".to_owned(),
                    },
                }),
            })
        );

        assert_eq!(
            parse_args(os_args(&[
                "thread",
                "answer",
                "thr_1",
                "apr_q",
                "--answer",
                "env=staging",
                "--answer=env=prod",
                "--answer",
                "region=us-west",
                "--json"
            ]))
            .unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Json,
                socket: None,
                action: Action::Thread(ThreadCommand::Answer {
                    thread_id: ThreadId::try_new("thr_1").unwrap(),
                    approval_id: ApprovalId::try_new("apr_q").unwrap(),
                    answers: BTreeMap::from([
                        (
                            "env".to_owned(),
                            vec!["staging".to_owned(), "prod".to_owned()],
                        ),
                        ("region".to_owned(), vec!["us-west".to_owned()]),
                    ]),
                }),
            })
        );
    }

    #[test]
    fn parses_provider_remove_and_alias() {
        for sub in ["rm", "remove"] {
            assert_eq!(
                parse_args(["provider", sub, "prv_1", "--json"].map(OsString::from)).unwrap(),
                Command::Run(RunCommand {
                    format: OutputFormat::Json,
                    socket: None,
                    action: Action::Provider(ProviderCommand::Remove {
                        revision: None,
                        instance_id: ProviderInstanceId::try_new("prv_1").unwrap(),
                    }),
                })
            );
        }
    }

    #[test]
    fn rejects_invalid_invocations() {
        for invalid in [
            &["provider", "rm"][..],
            &["provider", "rm", ""][..],
            &[][..],
            &["unknown"][..],
            &["project"][..],
            &["ws"][..],
            &["provider"][..],
            &["thread"][..],
            &["status", "--bogus"][..],
            &["status", "--socket"][..],
            &["status", "--socket="][..],
            &["status", "--socket", ""][..],
            &["project", "add", ""][..],
            &["project", "add", "/tmp/repo", "--name="][..],
            &["ws", "register", "prj_1", "   "][..],
            &[
                "provider",
                "add",
                "codex",
                "--label",
                "Work",
                "--home",
                "/tmp/home",
            ][..],
            &["provider", "add", "codex", "--label="][..],
            &["provider", "add", "acp", "--label", "Work"][..],
            &[
                "provider", "add", "qwen", "--label", "Work", "--acp-id", "qwen",
            ][..],
            &[
                "thread",
                "new",
                "--workspace",
                "ws_1",
                "--provider",
                "prv_1",
                "--model=",
            ][..],
            &[
                "thread",
                "new",
                "--workspace",
                "ws_1",
                "--provider",
                "prv_1",
                "--mode=",
            ][..],
            &[
                "thread",
                "new",
                "--workspace",
                "ws_1",
                "--provider",
                "prv_1",
                "--title=",
            ][..],
            &[
                "thread",
                "approve",
                "thr_1",
                "apr_1",
                "--allow-once",
                "--deny",
            ][..],
            &["thread", "approve", "thr_1", "apr_1"][..],
            &["thread", "approve", "thr_1", "apr_1", "--option="][..],
            &["thread", "answer", "thr_1", "apr_q"][..],
            &["thread", "answer", "thr_1", "apr_q", "--answer", "noequals"][..],
            &["thread", "answer", "thr_1", "apr_q", "--answer", "=value"][..],
        ] {
            assert!(
                parse_args(os_args(invalid)).is_err(),
                "expected invalid args to fail: {invalid:?}"
            );
        }
    }

    #[test]
    fn parses_project_rm_and_ws_create_rm_commands() {
        assert_eq!(
            parse_args(os_args(&["project", "rm", "prj_1"])).unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Human,
                socket: None,
                action: Action::Project(ProjectCommand::Remove {
                    project_id: ProjectId::try_new("prj_1").unwrap(),
                    remove_mode: RemoveMode::Safe,
                }),
            })
        );
        assert_eq!(
            parse_args(os_args(&[
                "project",
                "remove",
                "--force",
                "--json",
                "--socket=/tmp/p.sock",
                "--",
                "prj_2",
            ]))
            .unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Json,
                socket: Some(PathBuf::from("/tmp/p.sock")),
                action: Action::Project(ProjectCommand::Remove {
                    project_id: ProjectId::try_new("prj_2").unwrap(),
                    remove_mode: RemoveMode::Force,
                }),
            })
        );

        assert_eq!(
            parse_args(os_args(&[
                "ws",
                "create",
                "prj_1",
                "--branch",
                "feat/auth",
                "--base-ref",
                "main",
                "--parent",
                "ws_parent",
                "--name",
                "Auth",
                "--json",
            ]))
            .unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Json,
                socket: None,
                action: Action::Workspace(WorkspaceCommand::Create {
                    project_id: ProjectId::try_new("prj_1").unwrap(),
                    name: Some("Auth".to_owned()),
                    mode: WorkspaceCreateMode::NewWorktree {
                        branch_name: Some("feat/auth".to_owned()),
                        base_ref: Some("main".to_owned()),
                        parent_workspace_id: Some(WorkspaceId::try_new("ws_parent").unwrap()),
                    },
                }),
            })
        );

        assert_eq!(
            parse_args(os_args(&[
                "workspace",
                "new",
                "--existing-branch=fix/token",
                "--base-ref=develop",
                "--name=Token",
                "--socket=/tmp/w.sock",
                "--",
                "prj_1",
            ]))
            .unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Human,
                socket: Some(PathBuf::from("/tmp/w.sock")),
                action: Action::Workspace(WorkspaceCommand::Create {
                    project_id: ProjectId::try_new("prj_1").unwrap(),
                    name: Some("Token".to_owned()),
                    mode: WorkspaceCreateMode::ExistingBranchWorktree {
                        branch_name: "fix/token".to_owned(),
                        base_ref: Some("develop".to_owned()),
                    },
                }),
            })
        );

        assert_eq!(
            parse_args(os_args(&["ws", "rm", "ws_1"])).unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Human,
                socket: None,
                action: Action::Workspace(WorkspaceCommand::Remove {
                    workspace_id: WorkspaceId::try_new("ws_1").unwrap(),
                    remove_mode: RemoveMode::Safe,
                    child_policy: CliChildPolicy::KeepChildren,
                }),
            })
        );
        assert_eq!(
            parse_args(os_args(&[
                "ws",
                "remove",
                "ws_1",
                "--force",
                "--remove-children",
                "--json",
            ]))
            .unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Json,
                socket: None,
                action: Action::Workspace(WorkspaceCommand::Remove {
                    workspace_id: WorkspaceId::try_new("ws_1").unwrap(),
                    remove_mode: RemoveMode::Force,
                    child_policy: CliChildPolicy::RemoveChildren,
                }),
            })
        );
        assert_eq!(
            parse_args(os_args(&["ws", "rm", "--keep-children", "--", "ws_2"])).unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Human,
                socket: None,
                action: Action::Workspace(WorkspaceCommand::Remove {
                    workspace_id: WorkspaceId::try_new("ws_2").unwrap(),
                    remove_mode: RemoveMode::Safe,
                    child_policy: CliChildPolicy::KeepChildren,
                }),
            })
        );

        let Command::Help(project_rm_help) =
            parse_args(os_args(&["project", "rm", "--help"])).unwrap()
        else {
            panic!("expected project rm help");
        };
        assert!(project_rm_help.contains("Usage: harn project rm"));

        let Command::Help(ws_create_help) =
            parse_args(os_args(&["ws", "create", "--help"])).unwrap()
        else {
            panic!("expected ws create help");
        };
        assert!(ws_create_help.contains("Usage: harn ws create"));

        let Command::Help(ws_rm_help) = parse_args(os_args(&["ws", "rm", "--help"])).unwrap()
        else {
            panic!("expected ws rm help");
        };
        assert!(ws_rm_help.contains("Usage: harn ws rm"));
    }

    #[test]
    fn rejects_invalid_project_and_ws_flag_combinations_and_missing_args() {
        for flags in [
            ["--existing-branch=alt", "--parent=ws_0"],
            ["--existing-branch=alt", "--branch=new"],
            ["--no-worktree", "--branch=alt"],
        ] {
            assert!(parse_args(os_args(&["ws", "create", "prj_1", flags[0], flags[1]])).is_err());
        }
        let conflicting_children = parse_args(os_args(&[
            "ws",
            "rm",
            "ws_1",
            "--keep-children",
            "--remove-children",
        ]))
        .unwrap_err();
        assert!(
            conflicting_children
                .to_string()
                .contains("--remove-children")
        );

        let conflicting_children_rev = parse_args(os_args(&[
            "ws",
            "rm",
            "ws_1",
            "--remove-children",
            "--keep-children",
        ]))
        .unwrap_err();
        assert!(
            conflicting_children_rev
                .to_string()
                .contains("--keep-children")
        );

        assert!(
            parse_args(os_args(&[
                "ws",
                "create",
                "prj_1",
                "--branch",
                "feat/typo",
                "--name",
                "--json",
            ]))
            .unwrap_err()
            .to_string()
            .contains("--name")
        );
        assert!(
            parse_args(os_args(&[
                "ws",
                "create",
                "prj_1",
                "--branch",
                "feat/typo",
                "--name",
            ]))
            .unwrap_err()
            .to_string()
            .contains("--name")
        );
        assert!(
            parse_args(os_args(&["ws", "create", "prj_1", "--branch", "--json"]))
                .unwrap_err()
                .to_string()
                .contains("--branch")
        );
        assert!(parse_args(os_args(&["--socket", "--json", "status"])).is_err());
        assert!(
            parse_args(os_args(&["status", "--socket", "--json"]))
                .unwrap_err()
                .to_string()
                .contains("--socket")
        );
        assert_eq!(
            parse_args(os_args(&["--socket=--json", "status"])).unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Human,
                socket: Some(PathBuf::from("--json")),
                action: Action::Status,
            })
        );
        assert_eq!(
            parse_args(os_args(&[
                "ws",
                "create",
                "prj_1",
                "--branch",
                "feat/dash",
                "--name=--json",
                "--json",
            ]))
            .unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Json,
                socket: None,
                action: Action::Workspace(WorkspaceCommand::Create {
                    project_id: ProjectId::try_new("prj_1").unwrap(),
                    name: Some("--json".to_owned()),
                    mode: WorkspaceCreateMode::NewWorktree {
                        branch_name: Some("feat/dash".to_owned()),
                        base_ref: None,
                        parent_workspace_id: None,
                    },
                }),
            })
        );

        for invalid in [
            &["project", "rm"][..],
            &["project", "rm", "prj_1", "extra"][..],
            &["project", "rm", "prj_1", "--remove-children"][..],
            &["ws", "create"][..],
            &["ws", "create", "--branch", "feat/a"][..],
            &["ws", "create", "prj_1", "--branch="][..],
            &["ws", "create", "prj_1", "--branch", "feat/a", "extra"][..],
            &["ws", "rm"][..],
            &["ws", "rm", "ws_1", "extra"][..],
            &["ws", "rm", "ws_1", "--bogus"][..],
        ] {
            assert!(
                parse_args(os_args(invalid)).is_err(),
                "expected invalid args to fail: {invalid:?}"
            );
        }
    }
}
