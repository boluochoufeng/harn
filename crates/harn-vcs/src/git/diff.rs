//! Git dirty inspection, read-only diff generation, and snapshot fact collection.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::path::Path;

use harn_protocol::{DiffDetail, VcsHeadRef, VcsSnapshotFacts};
use tokio::task::JoinSet;

use super::porcelain::parse_status_porcelain_v1_z;
use crate::diff::{
    DiffBudget, RawNumstatOutcome, UntrackedFilePayload, count_untracked_file_lines,
    format_diff_stat, load_untracked_file, parse_numstat_z, parse_raw_numstat_z,
    parse_unified_diff, summarize_untracked_payload, synthesize_untracked_payload,
};
use crate::error::VcsError;
use crate::vcs::{VcsDiffScope, WorkspaceDiff, WorkspaceDirtyStatus};

use super::{
    GitVcs, LOCAL_BRANCH_REF_PREFIX, MAX_CONCURRENT_UNTRACKED_SCANS, canonicalize_existing_dir,
    status_sort_rank, trim_stdout_utf8, validate_ref_syntax,
};

impl GitVcs {
    pub(super) async fn inspect_dirty_for_toplevel(
        &self,
        abs_ws: &Path,
    ) -> Result<WorkspaceDirtyStatus, VcsError> {
        let output = self
            .run_git_checked(
                abs_ws,
                [
                    "--no-optional-locks",
                    "status",
                    "--porcelain=v1",
                    "--untracked-files=all",
                    "--ignore-submodules=none",
                    "-z",
                ],
            )
            .await?;
        parse_status_porcelain_v1_z(&output.stdout)
    }

    pub(super) async fn inspect_dirty_impl(
        &self,
        workspace_path: &Path,
    ) -> Result<WorkspaceDirtyStatus, VcsError> {
        let abs_ws = self.resolve_toplevel(workspace_path).await?;
        self.inspect_dirty_for_toplevel(&abs_ws).await
    }

    async fn empty_tree_oid(&self, abs_ws: &Path) -> Result<String, VcsError> {
        // `hash-object -t tree --stdin` with null stdin is 100% read-only (no `-w`) and works for
        // both SHA-1 and SHA-256 repositories across Unix and Windows.
        let output = self
            .run_git_checked(abs_ws, ["hash-object", "-t", "tree", "--stdin"])
            .await?;
        trim_stdout_utf8(&output.stdout, "hash-object -t tree --stdin")
    }

    async fn run_full_unified_diff(
        &self,
        abs_ws: &Path,
        diff_base: &str,
    ) -> Result<std::process::Output, VcsError> {
        self.run_git_checked(
            abs_ws,
            [
                OsStr::new("--no-optional-locks"),
                OsStr::new("-c"),
                OsStr::new("core.quotePath=false"),
                OsStr::new("-c"),
                OsStr::new("diff.renames=true"),
                OsStr::new("-c"),
                OsStr::new("diff.autoRefreshIndex=false"),
                OsStr::new("diff"),
                OsStr::new("--no-ext-diff"),
                OsStr::new("--no-textconv"),
                OsStr::new("--no-color"),
                OsStr::new("--src-prefix=a/"),
                OsStr::new("--dst-prefix=b/"),
                OsStr::new("--ignore-submodules=none"),
                OsStr::new("--submodule=short"),
                OsStr::new("-M"),
                OsStr::new("-U3"),
                OsStr::new(diff_base),
                OsStr::new("--"),
            ],
        )
        .await
    }

    async fn resolve_diff_base_oid(
        &self,
        abs_ws: &Path,
        scope: &VcsDiffScope,
    ) -> Result<String, VcsError> {
        match scope {
            VcsDiffScope::WorkingTree => {
                if let Some(head_oid) = self.resolve_commit_oid(abs_ws, "HEAD").await? {
                    Ok(head_oid)
                } else {
                    self.empty_tree_oid(abs_ws).await
                }
            }
            VcsDiffScope::AgainstBase { base_ref } => {
                validate_ref_syntax("base_ref", base_ref)?;
                let base_oid = if !base_ref.starts_with("refs/")
                    && self.local_branch_exists(abs_ws, base_ref).await?
                {
                    let qualified = format!("{LOCAL_BRANCH_REF_PREFIX}{base_ref}");
                    self.resolve_commit_oid(abs_ws, &qualified).await?
                } else {
                    self.resolve_commit_oid(abs_ws, base_ref).await?
                };

                let Some(base_oid) = base_oid else {
                    // On an unborn repository whose symbolic branch matches `base_ref` (whether
                    // short `"main"` or qualified `"refs/heads/main"`), diff against the empty tree.
                    let normalized_base = base_ref
                        .strip_prefix(LOCAL_BRANCH_REF_PREFIX)
                        .unwrap_or(base_ref);
                    if self.resolve_commit_oid(abs_ws, "HEAD").await?.is_none()
                        && self.current_branch_name(abs_ws).await?.as_deref()
                            == Some(normalized_base)
                    {
                        return self.empty_tree_oid(abs_ws).await;
                    }
                    return Err(VcsError::RefNotFound {
                        reference: base_ref.clone(),
                    });
                };

                let Some(head_oid) = self.resolve_commit_oid(abs_ws, "HEAD").await? else {
                    return Ok(base_oid);
                };

                let args = [
                    OsString::from("merge-base"),
                    OsString::from(&base_oid),
                    OsString::from(&head_oid),
                ];
                let output = self.run_git(abs_ws, &args).await?;
                if output.status.success() {
                    return trim_stdout_utf8(&output.stdout, "merge-base");
                }
                // Exit code 1 means `base_ref` and `HEAD` share no common ancestor (orphan branch /
                // unrelated histories); fall back to direct tree comparison against `base_oid`.
                if output.status.code() == Some(1) {
                    return Ok(base_oid);
                }
                Err(self.command_failed(&args, &output))
            }
        }
    }

    async fn list_untracked_raw_paths(&self, abs_ws: &Path) -> Result<Vec<Vec<u8>>, VcsError> {
        let output = self
            .run_git_checked(
                abs_ws,
                [
                    "--no-optional-locks",
                    "ls-files",
                    "--others",
                    "--exclude-standard",
                    "-z",
                ],
            )
            .await?;
        Ok(output
            .stdout
            .split(|&byte| byte == 0)
            .filter(|slice| !slice.is_empty())
            .map(<[u8]>::to_vec)
            .collect())
    }

    pub(super) async fn diff_impl(
        &self,
        workspace_path: &Path,
        scope: VcsDiffScope,
        detail: DiffDetail,
    ) -> Result<WorkspaceDiff, VcsError> {
        let (abs_ws, diff_base) = match &scope {
            VcsDiffScope::WorkingTree => {
                let abs_dir = canonicalize_existing_dir(workspace_path).await?;
                // Run toplevel and `HEAD` resolution together; check `toplevel_res` first so
                // non-repo / bare-repo errors stay deterministic instead of racing with `HEAD`.
                let (toplevel_res, head_res) = tokio::join!(
                    self.resolve_toplevel_for_abs_dir(workspace_path, &abs_dir),
                    self.resolve_commit_oid(&abs_dir, "HEAD"),
                );
                let abs_ws = toplevel_res?;
                let diff_base = match head_res? {
                    Some(head_oid) => head_oid,
                    None => self.empty_tree_oid(&abs_ws).await?,
                };
                (abs_ws, diff_base)
            }
            VcsDiffScope::AgainstBase { .. } => {
                let abs_ws = self.resolve_toplevel(workspace_path).await?;
                let diff_base = self.resolve_diff_base_oid(&abs_ws, &scope).await?;
                (abs_ws, diff_base)
            }
        };

        let budget = DiffBudget::default();
        let is_summary = matches!(detail, DiffDetail::Summary);

        let diff_fut = async {
            if is_summary {
                self.run_git_checked(
                    &abs_ws,
                    [
                        OsStr::new("--no-optional-locks"),
                        OsStr::new("-c"),
                        OsStr::new("core.quotePath=false"),
                        OsStr::new("-c"),
                        OsStr::new("diff.renames=true"),
                        OsStr::new("-c"),
                        OsStr::new("diff.autoRefreshIndex=false"),
                        OsStr::new("diff"),
                        OsStr::new("--no-ext-diff"),
                        OsStr::new("--no-textconv"),
                        OsStr::new("--ignore-submodules=none"),
                        OsStr::new("--submodule=short"),
                        OsStr::new("--raw"),
                        OsStr::new("--numstat"),
                        OsStr::new("-z"),
                        OsStr::new("-M"),
                        OsStr::new(&diff_base),
                        OsStr::new("--"),
                    ],
                )
                .await
            } else {
                self.run_full_unified_diff(&abs_ws, &diff_base).await
            }
        };

        let (diff_output, untracked) =
            tokio::try_join!(diff_fut, self.list_untracked_raw_paths(&abs_ws))?;

        let mut parsed = if is_summary {
            match parse_raw_numstat_z(&diff_output.stdout, budget)? {
                RawNumstatOutcome::Summary(parsed) => parsed,
                RawNumstatOutcome::NeedsFullFallback => {
                    let full_output = self.run_full_unified_diff(&abs_ws, &diff_base).await?;
                    let mut parsed = parse_unified_diff(&full_output.stdout, budget)?;
                    for file in &mut parsed.files {
                        file.hunks.clear();
                        file.is_truncated = false;
                    }
                    parsed.total_hunk_bytes = 0;
                    parsed
                }
            }
        } else {
            parse_unified_diff(&diff_output.stdout, budget)?
        };

        let candidates: Vec<Vec<u8>> = untracked
            .into_iter()
            .filter(|raw_path| !parsed.seen_new_raw_paths.contains(raw_path))
            .collect();

        let mut cursor = 0usize;
        while cursor < candidates.len() {
            let remaining_slots = budget.files.saturating_sub(parsed.files.len());
            if remaining_slots == 0 {
                parsed.is_truncated = true;
                break;
            }

            let batch_len = remaining_slots.min(MAX_CONCURRENT_UNTRACKED_SCANS);
            let end = (cursor + batch_len).min(candidates.len());
            let batch = &candidates[cursor..end];
            cursor = end;

            let mut tasks = JoinSet::new();
            for (idx, raw_path) in batch.iter().enumerate() {
                let ws = abs_ws.clone();
                let path = raw_path.clone();
                tasks.spawn(async move {
                    let res = load_untracked_file(&ws, &path, budget.file_bytes).await;
                    (idx, res)
                });
            }

            let mut ordered: Vec<Option<UntrackedFilePayload>> =
                std::iter::repeat_with(|| None).take(batch.len()).collect();
            while let Some(joined) = tasks.join_next().await {
                let (idx, res) = joined.map_err(|err| VcsError::ProcessIo {
                    program: "untracked_scan_task".to_owned(),
                    source: std::io::Error::other(err),
                })?;
                ordered[idx] = res?;
            }

            for payload in ordered.into_iter().flatten() {
                if is_summary {
                    let file = summarize_untracked_payload(payload);
                    parsed.total_additions = parsed.total_additions.saturating_add(file.additions);
                    if file.is_truncated {
                        parsed.is_truncated = true;
                    }
                    parsed.files.push(file);
                } else {
                    let remaining_bytes =
                        budget.total_bytes.saturating_sub(parsed.total_hunk_bytes);
                    let synth = synthesize_untracked_payload(payload, remaining_bytes, budget);
                    parsed.total_additions =
                        parsed.total_additions.saturating_add(synth.file.additions);
                    parsed.total_hunk_bytes =
                        parsed.total_hunk_bytes.saturating_add(synth.hunk_bytes);
                    if synth.file.is_truncated {
                        parsed.is_truncated = true;
                    }
                    parsed.files.push(synth.file);
                }
            }
        }

        parsed.files.sort_by(|a, b| {
            a.display_path()
                .cmp(b.display_path())
                .then_with(|| status_sort_rank(a.status).cmp(&status_sort_rank(b.status)))
        });

        Ok(WorkspaceDiff {
            files: parsed.files,
            total_additions: parsed.total_additions,
            total_deletions: parsed.total_deletions,
            is_truncated: parsed.is_truncated,
        })
    }

    pub(super) async fn snapshot_facts_impl(
        &self,
        workspace_path: &Path,
        base_ref: &str,
    ) -> Result<VcsSnapshotFacts, VcsError> {
        let abs_ws = self.resolve_toplevel(workspace_path).await?;
        let diff_base = self
            .resolve_diff_base_oid(
                &abs_ws,
                &VcsDiffScope::AgainstBase {
                    base_ref: base_ref.to_owned(),
                },
            )
            .await?;

        let head_oid = self.resolve_commit_oid(&abs_ws, "HEAD").await?;
        let head = if let Some(name) = self.current_branch_name(&abs_ws).await? {
            VcsHeadRef::Branch {
                name,
                commit: head_oid,
            }
        } else {
            let commit = head_oid.ok_or_else(|| VcsError::RefNotFound {
                reference: "HEAD".to_owned(),
            })?;
            VcsHeadRef::Detached { commit }
        };

        let dirty_files = self.inspect_dirty_for_toplevel(&abs_ws).await?.dirty_files;

        let numstat_output = self
            .run_git_checked(
                &abs_ws,
                [
                    OsStr::new("--no-optional-locks"),
                    OsStr::new("-c"),
                    OsStr::new("core.quotePath=false"),
                    OsStr::new("-c"),
                    OsStr::new("diff.renames=true"),
                    OsStr::new("-c"),
                    OsStr::new("diff.autoRefreshIndex=false"),
                    OsStr::new("diff"),
                    OsStr::new("--no-ext-diff"),
                    OsStr::new("--no-textconv"),
                    OsStr::new("--ignore-submodules=none"),
                    OsStr::new("--submodule=short"),
                    OsStr::new("--numstat"),
                    OsStr::new("-z"),
                    OsStr::new("-M"),
                    OsStr::new(&diff_base),
                    OsStr::new("--"),
                ],
            )
            .await?;
        let numstat_entries = parse_numstat_z(&numstat_output.stdout)?;

        let mut seen_raw_paths: HashSet<Vec<u8>> = HashSet::new();
        let mut modified_files = Vec::with_capacity(numstat_entries.len());
        let mut total_additions: u32 = 0;
        let mut total_deletions: u32 = 0;

        for entry in numstat_entries {
            total_additions = total_additions.saturating_add(entry.additions);
            total_deletions = total_deletions.saturating_add(entry.deletions);
            if seen_raw_paths.insert(entry.raw_path) {
                modified_files.push(entry.display_path);
            }
        }

        let untracked = self.list_untracked_raw_paths(&abs_ws).await?;
        for raw_path in untracked {
            let Some(lines) = count_untracked_file_lines(&abs_ws, &raw_path).await? else {
                continue;
            };
            total_additions = total_additions.saturating_add(lines);
            if seen_raw_paths.insert(raw_path.clone()) {
                modified_files.push(String::from_utf8_lossy(&raw_path).into_owned());
            }
        }

        modified_files.sort();
        let diff_stat = format_diff_stat(modified_files.len(), total_additions, total_deletions);

        Ok(VcsSnapshotFacts {
            head,
            base_ref: base_ref.to_owned(),
            dirty_files,
            diff_stat,
            modified_files,
        })
    }
}
