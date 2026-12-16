//! Command-line argument parsing and socket path resolution for `harn`.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::builder::NonEmptyStringValueParser;
use clap::error::ErrorKind;
use clap::{Args, Parser, Subcommand};
use harn_protocol::{
    ApprovalDecision, ApprovalId, DriverKind, EventSeq, HomeIsolation, ProjectId,
    ProviderInstanceId, RemoveMode, ThreadId, WorkspaceChildPolicy, WorkspaceCreateMode,
    WorkspaceId,
};

const ENV_HARN_HOME: &str = "HARN_HOME";
const ENV_HARN_SOCKET: &str = "HARN_SOCKET";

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
    Project(ProjectCommand),
    Workspace(WorkspaceCommand),
    Provider(ProviderCommand),
    Thread(ThreadCommand),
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
        child_policy: WorkspaceChildPolicy,
    },
    Register {
        project_id: ProjectId,
        path: String,
        name: Option<String>,
        branch_or_change: Option<String>,
        base_ref: Option<String>,
    },
}

/// Groups the parsed provider operations.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ProviderCommand {
    List,
    Add {
        driver_kind: DriverKind,
        label: String,
        isolation: HomeIsolation,
    },
    Probe {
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
    #[arg(long, help = "Output SystemStatusResult as JSON")]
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
    #[command(about = "Register a local repository as a project")]
    Add(ProjectAddArgs),
    #[command(visible_alias = "remove", about = "Remove a registered project")]
    Rm(ProjectRemoveArgs),
}

#[derive(Debug, Args)]
struct ProjectAddArgs {
    #[arg(
        value_name = "PATH",
        value_parser = parse_non_blank,
        help = "Path to the local repository root"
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

    #[arg(long, help = "Remove even when workspaces have uncommitted changes")]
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
    #[command(
        visible_alias = "new",
        about = "Create a Git worktree or register an existing-branch workspace"
    )]
    Create(WorkspaceCreateArgs),
    #[command(visible_alias = "remove", about = "Remove a workspace")]
    Rm(WorkspaceRemoveArgs),
    #[command(about = "Register an existing local directory as a workspace")]
    Register(WorkspaceRegisterArgs),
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
        help = "Branch name for the workspace"
    )]
    branch: String,

    #[arg(
        long,
        value_name = "REF",
        value_parser = NonEmptyStringValueParser::new(),
        help = "Base branch or commit ref (defaults to parent HEAD or project base ref)"
    )]
    base_ref: Option<String>,

    #[arg(
        long,
        value_name = "WORKSPACE_ID",
        conflicts_with = "no_worktree",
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
        conflicts_with = "parent",
        help = "Use an existing branch in place without creating a linked worktree"
    )]
    no_worktree: bool,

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

impl WorkspaceChildPolicyArgs {
    fn into_policy(self) -> WorkspaceChildPolicy {
        match (self.keep_children, self.remove_children) {
            (false, true) => WorkspaceChildPolicy::RemoveChildren,
            (true | false, false) => WorkspaceChildPolicy::KeepChildren,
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

    #[arg(long, help = "Remove even when uncommitted changes are present")]
    force: bool,

    #[command(flatten)]
    child_policy: WorkspaceChildPolicyArgs,

    #[command(flatten)]
    output: OutputArgs,
}

#[derive(Debug, Args)]
struct WorkspaceRegisterArgs {
    #[arg(value_name = "PROJECT_ID", help = "Owning project identifier")]
    project_id: ProjectId,

    #[arg(
        value_name = "PATH",
        value_parser = parse_non_blank,
        help = "Path to the local workspace directory"
    )]
    path: String,

    #[arg(
        long,
        value_name = "NAME",
        value_parser = NonEmptyStringValueParser::new(),
        help = "Optional display name for the workspace"
    )]
    name: Option<String>,

    #[arg(
        long,
        value_name = "REF",
        value_parser = NonEmptyStringValueParser::new(),
        help = "Optional branch or change identifier"
    )]
    branch: Option<String>,

    #[arg(
        long,
        value_name = "REF",
        value_parser = NonEmptyStringValueParser::new(),
        help = "Optional base ref"
    )]
    base_ref: Option<String>,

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
    #[command(visible_alias = "list", about = "List provider account instances")]
    Ls(OutputArgs),
    #[command(about = "Add a provider account instance")]
    Add(ProviderAddArgs),
    #[command(about = "Probe provider health, authentication, and model availability")]
    Probe(ProviderTargetArgs),
    #[command(about = "Refresh provider quota snapshots")]
    Quota(ProviderTargetArgs),
}

#[derive(Debug, Args)]
#[group(multiple = false)]
struct ProviderIsolationArgs {
    #[arg(long, help = "Use the host user's default provider credentials")]
    host_default: bool,

    #[arg(
        long,
        value_name = "DIR",
        value_parser = NonEmptyStringValueParser::new(),
        help = "Use a custom isolated home directory for this provider instance"
    )]
    home: Option<String>,
}

impl ProviderIsolationArgs {
    fn into_isolation(self) -> HomeIsolation {
        match (self.host_default, self.home) {
            (false, None) => HomeIsolation::Managed,
            (true, None) => HomeIsolation::HostDefault,
            (false, Some(path)) => HomeIsolation::Custom { path },
            (true, Some(_)) => {
                unreachable!("clap ArgGroup prevents combining --host-default and --home")
            }
        }
    }
}

#[derive(Debug, Args)]
struct ProviderAddArgs {
    #[arg(value_name = "codex|agy|qwen|cursor", help = "Agent driver kind")]
    driver_kind: DriverKind,

    #[arg(
        long,
        value_name = "LABEL",
        value_parser = NonEmptyStringValueParser::new(),
        help = "Human-readable label for the provider instance"
    )]
    label: String,

    #[command(flatten)]
    isolation: ProviderIsolationArgs,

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
    Cancel(ThreadTargetArgs),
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
struct ThreadTargetArgs {
    #[arg(value_name = "THREAD_ID", help = "Target thread identifier")]
    thread_id: ThreadId,

    #[command(flatten)]
    output: OutputArgs,
}

/// Parses raw CLI arguments (excluding `argv[0]`) into a typed [`Command`].
pub(crate) fn parse_args<I>(args: I) -> Result<Command>
where
    I: IntoIterator<Item = OsString>,
{
    match Cli::try_parse_from(std::iter::once(OsString::from("harn")).chain(args)) {
        Ok(parsed) => Ok(parsed.into_command()),
        Err(err) => match err.kind() {
            ErrorKind::DisplayHelp => Ok(Command::Help(err.to_string().trim_end().to_owned())),
            ErrorKind::DisplayVersion => Ok(Command::Version),
            _ => Err(anyhow::Error::new(err)),
        },
    }
}

impl Cli {
    fn into_command(self) -> Command {
        let (format, action) = match self.command {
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
            TopSubcommand::Thread(cmd) => {
                let (format, command) = into_thread_command(cmd.command);
                (format, Action::Thread(command))
            }
        };
        Command::Run(RunCommand {
            format,
            socket: self.socket,
            action,
        })
    }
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
            let mode = match (args.no_worktree, args.parent) {
                (false, parent_workspace_id) => WorkspaceCreateMode::NewWorktree {
                    branch_name: args.branch,
                    base_ref: args.base_ref,
                    parent_workspace_id,
                },
                (true, None) => WorkspaceCreateMode::ExistingBranch {
                    branch_name: args.branch,
                    base_ref: args.base_ref,
                },
                (true, Some(_)) => {
                    unreachable!(
                        "clap conflicts_with prevents combining --no-worktree and --parent"
                    )
                }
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
        WorkspaceSubcommand::Register(args) => (
            args.output.format(),
            WorkspaceCommand::Register {
                project_id: args.project_id,
                path: args.path,
                name: args.name,
                branch_or_change: args.branch,
                base_ref: args.base_ref,
            },
        ),
    }
}

fn into_provider_command(command: ProviderSubcommand) -> (OutputFormat, ProviderCommand) {
    match command {
        ProviderSubcommand::Ls(output) => (output.format(), ProviderCommand::List),
        ProviderSubcommand::Add(args) => (
            args.output.format(),
            ProviderCommand::Add {
                driver_kind: args.driver_kind,
                label: args.label,
                isolation: args.isolation.into_isolation(),
            },
        ),
        ProviderSubcommand::Probe(args) => (
            args.output.format(),
            ProviderCommand::Probe {
                instance_id: args.instance_id,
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
            args.output.format(),
            ThreadCommand::Cancel {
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

pub(crate) fn resolve_socket_path(socket_override: Option<PathBuf>) -> Result<PathBuf> {
    resolve_socket_path_with_env(socket_override, |key| std::env::var_os(key))
}

fn resolve_socket_path_with_env(
    socket_override: Option<PathBuf>,
    get_env: impl Fn(&str) -> Option<OsString>,
) -> Result<PathBuf> {
    if let Some(socket) = socket_override {
        return Ok(socket);
    }

    if let Some(env_socket) = non_empty_env(&get_env, ENV_HARN_SOCKET) {
        return Ok(PathBuf::from(env_socket));
    }

    let harn_home = if let Some(dir) = non_empty_env(&get_env, ENV_HARN_HOME) {
        PathBuf::from(dir)
    } else if let Some(home) = non_empty_env(&get_env, "HOME") {
        PathBuf::from(home).join(".harn")
    } else {
        bail!(
            "cannot determine default harnd socket path: neither HARN_SOCKET, HARN_HOME, nor HOME is set"
        );
    };

    Ok(harn_home.join("run").join("harnd.sock"))
}

fn non_empty_env(get_env: &impl Fn(&str) -> Option<OsString>, key: &str) -> Option<OsString> {
    get_env(key).filter(|val| !val.is_empty())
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

        assert_eq!(
            parse_args(os_args(&["ws", "register", "prj_1", "/tmp/repo", "--json"])).unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Json,
                socket: None,
                action: Action::Workspace(WorkspaceCommand::Register {
                    project_id: ProjectId::try_new("prj_1").unwrap(),
                    path: "/tmp/repo".to_owned(),
                    name: None,
                    branch_or_change: None,
                    base_ref: None,
                }),
            })
        );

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
                    "--home",
                    "/tmp/home",
                ]))
                .unwrap(),
                Command::Run(RunCommand {
                    format: OutputFormat::Human,
                    socket: None,
                    action: Action::Provider(ProviderCommand::Add {
                        driver_kind,
                        label: "Work".to_owned(),
                        isolation: HomeIsolation::Custom {
                            path: "/tmp/home".to_owned()
                        },
                    }),
                })
            );
        }

        assert_eq!(
            parse_args(os_args(&["provider", "probe"])).unwrap(),
            Command::Run(RunCommand {
                format: OutputFormat::Human,
                socket: None,
                action: Action::Provider(ProviderCommand::Probe { instance_id: None }),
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
    fn rejects_invalid_invocations() {
        for invalid in [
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
                "--host-default",
                "--home",
                "/tmp/home",
            ][..],
            &[
                "provider",
                "add",
                "codex",
                "--label",
                "Work",
                "--home",
                "/tmp/home",
                "--host-default",
            ][..],
            &["provider", "add", "codex", "--label="][..],
            &["provider", "add", "acp", "--label", "Work"][..],
            &[
                "provider", "add", "qwen", "--label", "Work", "--acp-id", "qwen",
            ][..],
            &["provider", "add", "codex", "--label", "Work", "--home="][..],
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
                        branch_name: "feat/auth".to_owned(),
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
                "--branch=fix/token",
                "--base-ref=develop",
                "--name=Token",
                "--no-worktree",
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
                    mode: WorkspaceCreateMode::ExistingBranch {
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
                    child_policy: WorkspaceChildPolicy::KeepChildren,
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
                    child_policy: WorkspaceChildPolicy::RemoveChildren,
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
                    child_policy: WorkspaceChildPolicy::KeepChildren,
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
        let no_wt_parent = parse_args(os_args(&[
            "ws",
            "create",
            "prj_1",
            "--branch",
            "feat/a",
            "--no-worktree",
            "--parent",
            "ws_0",
        ]))
        .unwrap_err();
        assert!(no_wt_parent.to_string().contains("--no-worktree"));

        let parent_no_wt = parse_args(os_args(&[
            "ws",
            "create",
            "prj_1",
            "--parent=ws_0",
            "--no-worktree",
            "--branch=feat/a",
        ]))
        .unwrap_err();
        assert!(parent_no_wt.to_string().contains("--parent"));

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
                "--no-worktree",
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
                        branch_name: "feat/dash".to_owned(),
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
            &["ws", "create", "prj_1"][..],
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

    #[test]
    fn resolves_socket_path_precedence() {
        let from_home = resolve_socket_path_with_env(None, |key| match key {
            "HOME" => Some(OsString::from("/home/alice")),
            _ => None,
        })
        .unwrap();
        assert_eq!(from_home, PathBuf::from("/home/alice/.harn/run/harnd.sock"));

        let from_harn_home = resolve_socket_path_with_env(None, |key| match key {
            "HOME" => Some(OsString::from("/home/alice")),
            ENV_HARN_HOME => Some(OsString::from("/var/harn")),
            _ => None,
        })
        .unwrap();
        assert_eq!(from_harn_home, PathBuf::from("/var/harn/run/harnd.sock"));

        let from_env_socket = resolve_socket_path_with_env(None, |key| match key {
            ENV_HARN_HOME => Some(OsString::from("/var/harn")),
            ENV_HARN_SOCKET => Some(OsString::from("/run/custom.sock")),
            _ => None,
        })
        .unwrap();
        assert_eq!(from_env_socket, PathBuf::from("/run/custom.sock"));

        let from_cli = resolve_socket_path_with_env(
            Some(PathBuf::from("/cli/override.sock")),
            |key| match key {
                ENV_HARN_SOCKET => Some(OsString::from("/run/custom.sock")),
                _ => None,
            },
        )
        .unwrap();
        assert_eq!(from_cli, PathBuf::from("/cli/override.sock"));
    }
}
