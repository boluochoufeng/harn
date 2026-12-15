//! Diff scopes, hunk fingerprinting, snapshot facts, summary mode, and read-only index tests.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use harn_vcs::{
    DiffDetail, DiffFileStatus, DiffLineKind, GitVcs, MAX_FILE_DIFF_BYTES, VcsDiffScope, VcsError,
    VcsHeadRef, WorkspaceCreateSpec, WorkspaceVcs, WorktreeBranch, compute_hunk_fingerprint,
};

/// Runs an isolated `git` command in `dir`, immune to host global/system Git configuration.
use crate::common::{git_cmd, init_temp_repo};

/// Recursively collects every relative file path inside `root` for read-only invariance checks.
fn collect_dir_entries(root: &Path) -> Vec<PathBuf> {
    fn walk(base: &Path, cur: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(cur) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(base, &path, out);
            } else if let Ok(rel) = path.strip_prefix(base) {
                out.push(rel.to_path_buf());
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

#[tokio::test]
async fn diff_working_tree_and_against_base_use_merge_base_and_stay_read_only() {
    let (temp, repo) = init_temp_repo("main");
    let vcs: Arc<dyn WorkspaceVcs> = Arc::new(GitVcs::new());

    // Create feature worktree off `main`.
    let wt_dir = temp.path().join("wt-review");
    let wt = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: wt_dir,
                branch: WorktreeBranch::NewBranch {
                    branch_name: "feat/review".to_owned(),
                    base_ref: "main".to_owned(),
                },
            },
        )
        .await
        .unwrap();

    // Commit one feature file on `feat/review`.
    fs::write(
        wt.path.join("feature.rs"),
        "pub fn one() -> u32 {\n    1\n}\n",
    )
    .unwrap();
    git_cmd(&wt.path, &["add", "feature.rs"]);
    git_cmd(&wt.path, &["commit", "-m", "feat: add feature.rs"]);

    // Advance `main` independently so `main` is ahead of `merge-base(main, feat/review)`.
    fs::write(repo.join("teammate.rs"), "pub fn teammate() {}\n").unwrap();
    git_cmd(&repo, &["add", "teammate.rs"]);
    git_cmd(&repo, &["commit", "-m", "feat: teammate commit on main"]);

    // Add live uncommitted edit, untracked file, and gitignored file inside `feat/review`.
    fs::write(wt.path.join(".gitignore"), "ignored.log\n").unwrap();
    git_cmd(&wt.path, &["add", ".gitignore"]);
    fs::write(
        wt.path.join("feature.rs"),
        "pub fn one() -> u32 {\n    2\n}\n",
    )
    .unwrap();
    fs::write(wt.path.join("notes.md"), "line one\nline two\n").unwrap();
    fs::write(wt.path.join("ignored.log"), "secret build output\n").unwrap();

    // Capture `.git/objects` and index state to prove `diff()` is 100% read-only.
    let objects_dir = repo.join(".git").join("objects");
    let objects_before = collect_dir_entries(&objects_dir);
    let wt_index_path = PathBuf::from(git_cmd(&wt.path, &["rev-parse", "--git-path", "index"]));
    let wt_index_before = fs::read(&wt_index_path).unwrap();

    // 1. WorkingTree: only staged (.gitignore), unstaged edit on feature.rs, and untracked notes.md.
    let wt_diff = vcs
        .diff(&wt.path, VcsDiffScope::WorkingTree, DiffDetail::Full)
        .await
        .unwrap();
    assert!(!wt_diff.is_truncated);
    let wt_paths: Vec<&str> = wt_diff
        .files
        .iter()
        .map(harn_vcs::FileDiff::display_path)
        .collect();
    assert_eq!(wt_paths, vec![".gitignore", "feature.rs", "notes.md"]);

    let wt_feature = wt_diff
        .files
        .iter()
        .find(|f| f.display_path() == "feature.rs")
        .unwrap();
    assert_eq!(wt_feature.status, DiffFileStatus::Modified);
    assert_eq!(wt_feature.additions, 1);
    assert_eq!(wt_feature.deletions, 1);
    assert_eq!(wt_feature.hunks.len(), 1);
    assert_eq!(
        wt_feature.hunks[0].hunk_fingerprint,
        compute_hunk_fingerprint(&wt_feature.hunks[0].lines)
    );

    let wt_notes = wt_diff
        .files
        .iter()
        .find(|f| f.display_path() == "notes.md")
        .unwrap();
    assert_eq!(wt_notes.status, DiffFileStatus::Added);
    assert_eq!(wt_notes.old_path, None);
    assert_eq!(wt_notes.new_path.as_deref(), Some("notes.md"));
    assert_eq!(wt_notes.additions, 2);
    assert_eq!(wt_notes.deletions, 0);
    assert_eq!(wt_notes.hunks.len(), 1);
    assert_eq!(wt_notes.hunks[0].new_start, 1);
    assert_eq!(wt_notes.hunks[0].new_count, 2);

    // 2. AgainstBase: includes committed + live feature.rs (3 lines added total) + .gitignore +
    // notes.md, and MUST NOT include `teammate.rs` from `main` thanks to merge-base.
    let base_diff = vcs
        .diff(
            &wt.path,
            VcsDiffScope::AgainstBase {
                base_ref: "main".to_owned(),
            },
            DiffDetail::Full,
        )
        .await
        .unwrap();
    let base_paths: Vec<&str> = base_diff
        .files
        .iter()
        .map(harn_vcs::FileDiff::display_path)
        .collect();
    assert_eq!(base_paths, vec![".gitignore", "feature.rs", "notes.md"]);
    assert!(
        !base_paths.contains(&"teammate.rs"),
        "merge-base diff must exclude unrelated commits added on main after branching"
    );
    let base_feature = base_diff
        .files
        .iter()
        .find(|f| f.display_path() == "feature.rs")
        .unwrap();
    assert_eq!(base_feature.status, DiffFileStatus::Added);
    assert_eq!(base_feature.additions, 3);
    assert_eq!(base_feature.deletions, 0);

    // Prove zero objects written and real index untouched.
    assert_eq!(collect_dir_entries(&objects_dir), objects_before);
    assert_eq!(fs::read(&wt_index_path).unwrap(), wt_index_before);
}

#[tokio::test]
async fn diff_hunk_fingerprint_stays_stable_when_external_edits_shift_line_numbers() {
    let (_temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    let mut original_lines: Vec<String> = (1..=30).map(|i| format!("line_{i:02}")).collect();
    fs::write(
        repo.join("shift.txt"),
        format!("{}\n", original_lines.join("\n")),
    )
    .unwrap();
    git_cmd(&repo, &["add", "shift.txt"]);
    git_cmd(&repo, &["commit", "-m", "add shift.txt"]);

    // Modify line 20.
    original_lines[19] = "line_20_changed".to_owned();
    fs::write(
        repo.join("shift.txt"),
        format!("{}\n", original_lines.join("\n")),
    )
    .unwrap();

    let diff1 = vcs
        .diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Full)
        .await
        .unwrap();
    assert_eq!(diff1.files.len(), 1);
    assert_eq!(diff1.files[0].hunks.len(), 1);
    let fp_before = diff1.files[0].hunks[0].hunk_fingerprint.clone();
    let new_start_before = diff1.files[0].hunks[0].new_start;

    // Insert 10 new lines at the top of the file (outside line 20's 3-line context).
    let mut shifted = (1..=10)
        .map(|i| format!("header_{i:02}"))
        .collect::<Vec<_>>();
    shifted.extend(original_lines);
    fs::write(repo.join("shift.txt"), format!("{}\n", shifted.join("\n"))).unwrap();

    let diff2 = vcs
        .diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Full)
        .await
        .unwrap();
    assert_eq!(diff2.files.len(), 1);
    assert_eq!(diff2.files[0].hunks.len(), 2);
    let shifted_hunk = &diff2.files[0].hunks[1];
    assert_eq!(shifted_hunk.new_start, new_start_before + 10);
    assert_eq!(
        shifted_hunk.hunk_fingerprint, fp_before,
        "hunk_fingerprint must stay identical when external edits only shift line numbers"
    );
}

#[tokio::test]
async fn diff_handles_renames_deletes_binaries_oversized_untracked_spaces_and_non_utf8() {
    let (_temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    // Seed repository with several files to rename, delete, and modify.
    let multi_line = "alpha\nbeta\ngamma\ndelta\nepsilon\n";
    fs::write(repo.join("old name.rs"), multi_line).unwrap();
    fs::write(repo.join("to_delete.txt"), "gone1\ngone2\n").unwrap();
    fs::write(repo.join("tracked.bin"), [0u8, 1, 2, 3, 4]).unwrap();
    fs::write(repo.join("latin1.txt"), b"hello \xff world\n").unwrap();
    git_cmd(&repo, &["add", "-A"]);
    git_cmd(&repo, &["commit", "-m", "seed fixtures"]);

    // 1. Rename with edit.
    git_cmd(&repo, &["mv", "old name.rs", "new name.rs"]);
    fs::write(repo.join("new name.rs"), format!("{multi_line}zeta\n")).unwrap();

    // 2. Delete file.
    fs::remove_file(repo.join("to_delete.txt")).unwrap();

    // 3. Modify tracked binary file + add untracked binary file.
    fs::write(repo.join("tracked.bin"), [0u8, 9, 8, 7, 6]).unwrap();
    fs::write(
        repo.join("untracked.bin"),
        [0x89, b'P', b'N', b'G', 0x00, 0x01],
    )
    .unwrap();

    // 4. Modify non-UTF-8 text file.
    fs::write(repo.join("latin1.txt"), b"hello \xfe world\n").unwrap();

    // 5. Add oversized untracked text file (> MAX_FILE_DIFF_BYTES) to verify O(1) truncation.
    let huge_text = vec![b'a'; MAX_FILE_DIFF_BYTES + 1024];
    fs::write(repo.join("huge_generated.txt"), huge_text).unwrap();

    // 6. Add untracked symlink (including a broken target so we prove we never follow it).
    #[cfg(unix)]
    std::os::unix::fs::symlink("nonexistent/target.rs", repo.join("link.rs")).unwrap();

    let diff = vcs
        .diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Full)
        .await
        .unwrap();
    assert!(diff.is_truncated);

    let renamed = diff
        .files
        .iter()
        .find(|f| f.display_path() == "new name.rs")
        .unwrap();
    assert_eq!(renamed.status, DiffFileStatus::Renamed);
    assert_eq!(renamed.old_path.as_deref(), Some("old name.rs"));
    assert_eq!(renamed.new_path.as_deref(), Some("new name.rs"));
    assert_eq!(renamed.additions, 1);
    assert_eq!(renamed.deletions, 0);

    let deleted = diff
        .files
        .iter()
        .find(|f| f.display_path() == "to_delete.txt")
        .unwrap();
    assert_eq!(deleted.status, DiffFileStatus::Deleted);
    assert_eq!(deleted.old_path.as_deref(), Some("to_delete.txt"));
    assert_eq!(deleted.new_path, None);
    assert_eq!(deleted.deletions, 2);
    assert_eq!(deleted.hunks[0].lines[0].kind, DiffLineKind::Deleted);
    assert_eq!(deleted.hunks[0].lines[0].old_line, Some(1));
    assert_eq!(deleted.hunks[0].lines[0].new_line, None);

    let tracked_bin = diff
        .files
        .iter()
        .find(|f| f.display_path() == "tracked.bin")
        .unwrap();
    assert!(tracked_bin.is_binary);
    assert!(tracked_bin.hunks.is_empty());

    let untracked_bin = diff
        .files
        .iter()
        .find(|f| f.display_path() == "untracked.bin")
        .unwrap();
    assert_eq!(untracked_bin.status, DiffFileStatus::Added);
    assert!(untracked_bin.is_binary);
    assert!(!untracked_bin.is_truncated);
    assert!(untracked_bin.hunks.is_empty());

    let latin1 = diff
        .files
        .iter()
        .find(|f| f.display_path() == "latin1.txt")
        .unwrap();
    assert_eq!(latin1.hunks[0].lines[0].content, "hello \u{fffd} world");
    assert_eq!(latin1.hunks[0].lines[1].content, "hello \u{fffd} world");

    let huge = diff
        .files
        .iter()
        .find(|f| f.display_path() == "huge_generated.txt")
        .unwrap();
    assert_eq!(huge.status, DiffFileStatus::Added);
    assert!(!huge.is_binary);
    assert!(huge.is_truncated);
    assert!(huge.hunks.is_empty());

    #[cfg(unix)]
    {
        let link = diff
            .files
            .iter()
            .find(|f| f.display_path() == "link.rs")
            .unwrap();
        assert_eq!(link.status, DiffFileStatus::Added);
        assert_eq!(link.additions, 1);
        assert_eq!(link.hunks[0].lines[0].content, "nonexistent/target.rs");
    }
}

#[tokio::test]
async fn diff_and_snapshot_facts_handle_unborn_orphan_detached_and_errors() {
    let (temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    // 1. Unborn repo: both WorkingTree and AgainstBase("main") diff against empty tree.
    let unborn = temp.path().join("unborn-diff");
    fs::create_dir_all(&unborn).unwrap();
    git_cmd(&unborn, &["init"]);
    git_cmd(&unborn, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    fs::write(unborn.join("staged.rs"), "pub fn staged() {}\n").unwrap();
    git_cmd(&unborn, &["add", "staged.rs"]);
    fs::write(unborn.join("untracked.rs"), "pub fn fresh() {}\n").unwrap();

    let unborn_wt = vcs
        .diff(&unborn, VcsDiffScope::WorkingTree, DiffDetail::Full)
        .await
        .unwrap();
    let unborn_paths: Vec<&str> = unborn_wt
        .files
        .iter()
        .map(harn_vcs::FileDiff::display_path)
        .collect();
    assert_eq!(unborn_paths, vec!["staged.rs", "untracked.rs"]);

    let unborn_base = vcs
        .diff(
            &unborn,
            VcsDiffScope::AgainstBase {
                base_ref: "main".to_owned(),
            },
            DiffDetail::Full,
        )
        .await
        .unwrap();
    assert_eq!(unborn_base.files.len(), 2);

    let unborn_qualified_base = vcs
        .diff(
            &unborn,
            VcsDiffScope::AgainstBase {
                base_ref: "refs/heads/main".to_owned(),
            },
            DiffDetail::Full,
        )
        .await
        .unwrap();
    assert_eq!(unborn_qualified_base.files.len(), 2);

    let unborn_facts = vcs.snapshot_facts(&unborn, "main").await.unwrap();
    assert_eq!(
        unborn_facts.head,
        VcsHeadRef::Branch {
            name: "main".to_owned(),
            commit: None,
        }
    );
    assert_eq!(unborn_facts.dirty_files, 2);
    assert_eq!(
        unborn_facts.modified_files,
        vec!["staged.rs", "untracked.rs"]
    );
    assert_eq!(unborn_facts.diff_stat, "2 files changed, 2 insertions(+)");

    let missing_ref = vcs
        .diff(
            &unborn,
            VcsDiffScope::AgainstBase {
                base_ref: "nonexistent".to_owned(),
            },
            DiffDetail::Full,
        )
        .await
        .unwrap_err();
    assert!(matches!(missing_ref, VcsError::RefNotFound { .. }));

    // 2. Orphan branch (no common ancestor with `main`): AgainstBase falls back to direct diff.
    git_cmd(&repo, &["checkout", "--orphan", "orphan-branch"]);
    git_cmd(&repo, &["rm", "-rf", "."]);
    fs::write(repo.join("orphan.txt"), "independent history\n").unwrap();
    git_cmd(&repo, &["add", "orphan.txt"]);
    git_cmd(&repo, &["commit", "-m", "orphan root"]);

    let orphan_diff = vcs
        .diff(
            &repo,
            VcsDiffScope::AgainstBase {
                base_ref: "main".to_owned(),
            },
            DiffDetail::Full,
        )
        .await
        .unwrap();
    let orphan_paths: Vec<&str> = orphan_diff
        .files
        .iter()
        .map(harn_vcs::FileDiff::display_path)
        .collect();
    assert_eq!(orphan_paths, vec!["README.md", "orphan.txt"]);

    // 3. Detached HEAD snapshot_facts reports `VcsHeadRef::Detached`.
    let orphan_head = git_cmd(&repo, &["rev-parse", "HEAD"]);
    git_cmd(&repo, &["checkout", "--detach", "HEAD"]);
    fs::write(repo.join("extra.txt"), "uncommitted\n").unwrap();
    let detached_facts = vcs.snapshot_facts(&repo, "main").await.unwrap();
    assert_eq!(
        detached_facts.head,
        VcsHeadRef::Detached {
            commit: orphan_head,
        }
    );
    assert_eq!(detached_facts.base_ref, "main");
    assert_eq!(detached_facts.dirty_files, 1);
    assert_eq!(
        detached_facts.modified_files,
        vec!["README.md", "extra.txt", "orphan.txt"]
    );
    assert_eq!(
        detached_facts.diff_stat,
        "3 files changed, 2 insertions(+), 1 deletion(-)"
    );

    // 4. Invalid ref syntax and non-repository paths fail with structured errors.
    let bad_flag = vcs
        .diff(
            &repo,
            VcsDiffScope::AgainstBase {
                base_ref: "--evil".to_owned(),
            },
            DiffDetail::Full,
        )
        .await
        .unwrap_err();
    assert!(matches!(bad_flag, VcsError::InvalidInput { .. }));

    let plain_dir = temp.path().join("not-a-repo");
    fs::create_dir_all(&plain_dir).unwrap();
    assert!(matches!(
        vcs.diff(&plain_dir, VcsDiffScope::WorkingTree, DiffDetail::Full)
            .await,
        Err(VcsError::NotARepository { .. })
    ));
    assert!(matches!(
        vcs.snapshot_facts(&plain_dir, "main").await,
        Err(VcsError::NotARepository { .. })
    ));
}

#[tokio::test]
async fn read_queries_never_mutate_index_on_stat_change_and_ignore_textconv() {
    use std::time::SystemTime;

    let (_temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    // Configure a `textconv` driver with `cachetextconv = true` to verify `--no-textconv`
    // prevents synthetic converted lines and avoids writing textconv note objects.
    fs::write(repo.join(".gitattributes"), "*.conv diff=faketext\n").unwrap();
    fs::write(repo.join("sample.conv"), "raw_v1\n").unwrap();
    git_cmd(&repo, &["add", ".gitattributes", "sample.conv"]);
    git_cmd(&repo, &["commit", "-m", "add textconv fixture"]);
    git_cmd(
        &repo,
        &["config", "diff.faketext.textconv", "printf 'CONVERTED\\n'"],
    );
    git_cmd(&repo, &["config", "diff.faketext.cachetextconv", "true"]);

    // 1. Touch `README.md` (mtime-only change with identical bytes) and confirm `inspect_dirty`,
    // `diff`, and `snapshot_facts` leave `.git/index` and `.git/objects` bit-for-bit untouched.
    let index_path = repo.join(".git").join("index");
    let objects_dir = repo.join(".git").join("objects");
    let index_before = fs::read(&index_path).unwrap();
    let objects_before = collect_dir_entries(&objects_dir);

    let future = SystemTime::now() + Duration::from_secs(120);
    fs::File::options()
        .write(true)
        .open(repo.join("README.md"))
        .unwrap()
        .set_modified(future)
        .unwrap();

    assert!(!vcs.inspect_dirty(&repo).await.unwrap().is_dirty());
    assert!(
        vcs.diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Full)
            .await
            .unwrap()
            .files
            .is_empty()
    );
    assert_eq!(
        vcs.snapshot_facts(&repo, "main").await.unwrap().dirty_files,
        0
    );

    assert_eq!(
        fs::read(&index_path).unwrap(),
        index_before,
        "read-only VCS queries must not refresh or rewrite .git/index on stat-only changes"
    );
    assert_eq!(collect_dir_entries(&objects_dir), objects_before);

    // 2. Edit `sample.conv` and confirm raw lines are diffed (never `CONVERTED`) with zero new objects.
    fs::write(repo.join("sample.conv"), "raw_v2\n").unwrap();
    let conv_diff = vcs
        .diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Full)
        .await
        .unwrap();
    assert_eq!(conv_diff.files.len(), 1);
    assert_eq!(conv_diff.files[0].hunks[0].lines[0].content, "raw_v1");
    assert_eq!(conv_diff.files[0].hunks[0].lines[1].content, "raw_v2");

    let conv_facts = vcs.snapshot_facts(&repo, "main").await.unwrap();
    assert_eq!(conv_facts.modified_files, vec!["sample.conv"]);
    assert_eq!(collect_dir_entries(&objects_dir), objects_before);
    assert_eq!(fs::read(&index_path).unwrap(), index_before);
}

#[tokio::test]
async fn diff_and_snapshot_facts_handle_staged_delete_recreate_and_special_paths() {
    let (_temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    // 1. Staged delete + recreated untracked file at the same path.
    git_cmd(&repo, &["rm", "-q", "README.md"]);
    fs::write(repo.join("README.md"), "# fresh\nsecond line\n").unwrap();

    // 2. Real C-quoted filename (tab + quote) and multiline symlink target on Unix.
    #[cfg(unix)]
    {
        fs::write(repo.join("tab\tquote\".txt"), "initial\n").unwrap();
        git_cmd(&repo, &["add", "tab\tquote\".txt"]);
        fs::write(repo.join("tab\tquote\".txt"), "edited\n").unwrap();
        std::os::unix::fs::symlink("line1\nline2", repo.join("multi_link")).unwrap();
    }

    let diff = vcs
        .diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Full)
        .await
        .unwrap();
    let readme_entries: Vec<DiffFileStatus> = diff
        .files
        .iter()
        .filter(|f| f.display_path() == "README.md")
        .map(|f| f.status)
        .collect();
    assert_eq!(
        readme_entries,
        vec![DiffFileStatus::Deleted, DiffFileStatus::Added],
        "staged deletion plus untracked recreation must surface both removed and recreated contents"
    );

    let facts = vcs.snapshot_facts(&repo, "main").await.unwrap();
    assert_eq!(
        facts
            .modified_files
            .iter()
            .filter(|p| p.as_str() == "README.md")
            .count(),
        1,
        "snapshot_facts must deduplicate README.md in modified_files"
    );

    #[cfg(unix)]
    {
        let quoted = diff
            .files
            .iter()
            .find(|f| f.display_path() == "tab\tquote\".txt")
            .expect("C-quoted path must decode accurately");
        assert_eq!(quoted.status, DiffFileStatus::Added);
        assert_eq!(quoted.hunks[0].lines[0].content, "edited");

        let link = diff
            .files
            .iter()
            .find(|f| f.display_path() == "multi_link")
            .expect("multiline symlink must synthesize cleanly");
        assert_eq!(link.additions, 2);
        assert_eq!(link.hunks[0].lines.len(), 2);
        assert_eq!(link.hunks[0].lines[0].content, "line1");
        assert_eq!(link.hunks[0].lines[1].content, "line2");
    }
}

#[tokio::test]
async fn diff_summary_matches_full_metadata_with_empty_hunks_and_preserves_readonly_and_errors() {
    let (temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    // Seed tracked files covering modify, rename, delete, staged-delete+recreate, and binary.
    let multi = "a\nb\nc\nd\ne\n";
    fs::write(repo.join("mod.rs"), "old1\nold2\n").unwrap();
    fs::write(repo.join("old name.rs"), multi).unwrap();
    fs::write(repo.join("gone.txt"), "x\ny\n").unwrap();
    fs::write(repo.join("reborn.txt"), "prior\n").unwrap();
    fs::write(repo.join("blob.bin"), [0u8, 1, 2, 3]).unwrap();
    git_cmd(&repo, &["add", "-A"]);
    git_cmd(&repo, &["commit", "-m", "seed"]);

    fs::write(repo.join("mod.rs"), "new1\nold2\nnew3\n").unwrap();
    git_cmd(&repo, &["mv", "old name.rs", "new name.rs"]);
    fs::write(repo.join("new name.rs"), format!("{multi}f\n")).unwrap();
    fs::remove_file(repo.join("gone.txt")).unwrap();
    git_cmd(&repo, &["rm", "-q", "reborn.txt"]);
    fs::write(repo.join("reborn.txt"), "reborn1\nreborn2\n").unwrap();
    fs::write(repo.join("blob.bin"), [0u8, 9, 8, 7, 6]).unwrap();

    // Add >16 untracked files (plus binary and oversized) to exercise chunked concurrent scans.
    let untracked_dir = repo.join("extra");
    fs::create_dir_all(&untracked_dir).unwrap();
    for i in 0..20 {
        fs::write(
            untracked_dir.join(format!("u_{i:02}.txt")),
            format!("line1\nline2\nfile {i}\n"),
        )
        .unwrap();
    }
    fs::write(
        untracked_dir.join("untracked.bin"),
        [0x89, b'P', 0x00, 0x01],
    )
    .unwrap();
    fs::write(
        untracked_dir.join("oversized.txt"),
        vec![b'z'; MAX_FILE_DIFF_BYTES + 256],
    )
    .unwrap();

    let index_path = repo.join(".git").join("index");
    let objects_dir = repo.join(".git").join("objects");
    let index_before = fs::read(&index_path).unwrap();
    let objects_before = collect_dir_entries(&objects_dir);

    let full = vcs
        .diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Full)
        .await
        .unwrap();
    let summary = vcs
        .diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Summary)
        .await
        .unwrap();

    assert_eq!(summary.total_additions, full.total_additions);
    assert_eq!(summary.total_deletions, full.total_deletions);
    assert_eq!(summary.is_truncated, full.is_truncated);
    assert_eq!(summary.files.len(), full.files.len());

    for (sum_f, full_f) in summary.files.iter().zip(full.files.iter()) {
        assert_eq!(sum_f.status, full_f.status);
        assert_eq!(sum_f.old_path, full_f.old_path);
        assert_eq!(sum_f.new_path, full_f.new_path);
        assert_eq!(sum_f.additions, full_f.additions);
        assert_eq!(sum_f.deletions, full_f.deletions);
        assert_eq!(sum_f.is_binary, full_f.is_binary);
        assert_eq!(sum_f.is_truncated, full_f.is_truncated);
        assert!(
            sum_f.hunks.is_empty(),
            "DiffDetail::Summary must never populate hunks for {}",
            sum_f.display_path()
        );
    }

    // Calling diff from a subdirectory resolves to the exact same toplevel summary.
    let subdir_summary = vcs
        .diff(
            &untracked_dir,
            VcsDiffScope::WorkingTree,
            DiffDetail::Summary,
        )
        .await
        .unwrap();
    assert_eq!(subdir_summary, summary);

    // Strictly read-only: index and objects untouched.
    assert_eq!(fs::read(&index_path).unwrap(), index_before);
    assert_eq!(collect_dir_entries(&objects_dir), objects_before);

    // Bare repository and plain directory errors remain cleanly distinguished under optimized toplevel lookup.
    let bare_repo = temp.path().join("bare.git");
    fs::create_dir_all(&bare_repo).unwrap();
    git_cmd(&bare_repo, &["init", "--bare"]);
    assert!(matches!(
        vcs.diff(&bare_repo, VcsDiffScope::WorkingTree, DiffDetail::Summary)
            .await,
        Err(VcsError::BareRepository { .. })
    ));

    let plain_dir = temp.path().join("plain-summary-dir");
    fs::create_dir_all(&plain_dir).unwrap();
    assert!(matches!(
        vcs.diff(&plain_dir, VcsDiffScope::WorkingTree, DiffDetail::Summary)
            .await,
        Err(VcsError::NotARepository { .. })
    ));
}

#[tokio::test]
async fn diff_summary_skips_mtime_only_preserves_chmod_and_matches_full_on_binary_to_symlink() {
    let (_temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    fs::write(repo.join("untouched.txt"), "same content\n").unwrap();
    fs::write(
        repo.join("untouched.bin"),
        [0x89, b'P', b'N', b'G', 0x00, 0x02],
    )
    .unwrap();
    fs::write(repo.join("moved_old.bin"), [0x00, 0x01, 0x02, 0x03, 0x04]).unwrap();
    fs::write(repo.join("script.sh"), "#!/bin/sh\necho ok\n").unwrap();
    fs::write(repo.join("edited.txt"), "line1\n").unwrap();
    fs::write(repo.join("icon.png"), [0x89, b'P', b'N', b'G', 0x00, 0x01]).unwrap();
    git_cmd(&repo, &["add", "-A"]);
    git_cmd(&repo, &["commit", "-m", "seed"]);

    // 1. Touch mtime of both text and binary tracked files without changing content, rename a
    //    binary file with 100% similarity, chmod `script.sh`, and edit `edited.txt`.
    let future = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
    for unchanged in ["untouched.txt", "untouched.bin"] {
        fs::File::options()
            .write(true)
            .open(repo.join(unchanged))
            .unwrap()
            .set_modified(future)
            .unwrap();
    }
    git_cmd(&repo, &["mv", "moved_old.bin", "moved_new.bin"]);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = fs::metadata(repo.join("script.sh")).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(repo.join("script.sh"), perms).unwrap();
    }
    fs::write(repo.join("edited.txt"), "line1\nline2\n").unwrap();

    let full = vcs
        .diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Full)
        .await
        .unwrap();
    let summary = vcs
        .diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Summary)
        .await
        .unwrap();

    assert_eq!(summary.files.len(), full.files.len());
    assert_eq!(summary.total_additions, full.total_additions);
    assert_eq!(summary.total_deletions, full.total_deletions);
    for (sum_f, full_f) in summary.files.iter().zip(full.files.iter()) {
        assert_eq!(sum_f.status, full_f.status);
        assert_eq!(sum_f.old_path, full_f.old_path);
        assert_eq!(sum_f.new_path, full_f.new_path);
        assert_eq!(sum_f.additions, full_f.additions);
        assert_eq!(sum_f.deletions, full_f.deletions);
        assert_eq!(sum_f.is_binary, full_f.is_binary);
        assert!(sum_f.hunks.is_empty());
    }
    assert!(
        !summary
            .files
            .iter()
            .any(|f| f.display_path() == "untouched.txt" || f.display_path() == "untouched.bin"),
        "mtime-only touched text and binary files must not appear as phantom changes in summary diff"
    );
    #[cfg(unix)]
    assert!(
        summary
            .files
            .iter()
            .any(|f| f.display_path() == "script.sh" && f.additions == 0 && f.deletions == 0),
        "chmod-only file must be preserved in summary diff"
    );

    // 2. Replace tracked binary `icon.png` with a symlink (`T` typechange): summary must fall back
    //    to full unified parsing (with empty hunks) so totals and entries match `DiffDetail::Full`.
    #[cfg(unix)]
    {
        fs::remove_file(repo.join("icon.png")).unwrap();
        std::os::unix::fs::symlink("icons/active.png", repo.join("icon.png")).unwrap();

        let full_tc = vcs
            .diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Full)
            .await
            .unwrap();
        let summary_tc = vcs
            .diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Summary)
            .await
            .unwrap();

        assert_eq!(summary_tc.files.len(), full_tc.files.len());
        assert_eq!(summary_tc.total_additions, full_tc.total_additions);
        assert_eq!(summary_tc.total_deletions, full_tc.total_deletions);
        assert_eq!(summary_tc.is_truncated, full_tc.is_truncated);
        for (sum_f, full_f) in summary_tc.files.iter().zip(full_tc.files.iter()) {
            assert_eq!(sum_f.status, full_f.status);
            assert_eq!(sum_f.old_path, full_f.old_path);
            assert_eq!(sum_f.new_path, full_f.new_path);
            assert_eq!(sum_f.additions, full_f.additions);
            assert_eq!(sum_f.deletions, full_f.deletions);
            assert_eq!(sum_f.is_binary, full_f.is_binary);
            assert!(sum_f.hunks.is_empty());
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn diff_caps_untracked_scan_batches_to_remaining_file_budget() {
    use std::os::unix::fs::PermissionsExt as _;

    // Restore permissions unconditionally on cleanup (even if assertions fail).
    struct RestorePerms(PathBuf);
    impl Drop for RestorePerms {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o644));
        }
    }

    let (_temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    // Seed 999 normal untracked files + 1 normal file (#1000) + 1 unreadable file (#1001).
    let dir = repo.join("many");
    fs::create_dir_all(&dir).unwrap();
    for idx in 0..1_000usize {
        fs::write(dir.join(format!("a_{idx:04}.txt")), "x\n").unwrap();
    }
    let beyond_budget = dir.join("z_1000_unreadable.txt");
    fs::write(&beyond_budget, "secret\n").unwrap();
    fs::set_permissions(&beyond_budget, fs::Permissions::from_mode(0o000)).unwrap();

    let _restore = RestorePerms(beyond_budget.clone());

    // Only assert unreadable-file avoidance when the OS enforces mode 000 (non-root).
    let enforces_000 = fs::read(&beyond_budget).is_err();

    let summary = vcs
        .diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Summary)
        .await
        .expect("summary diff must cap untracked scan batches to remaining file budget");
    assert_eq!(summary.files.len(), 1_000);
    assert!(summary.is_truncated);

    let full = vcs
        .diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Full)
        .await
        .expect("full diff must cap untracked scan batches to remaining file budget");
    assert_eq!(full.files.len(), 1_000);
    assert!(full.is_truncated);

    if enforces_000 {
        assert!(
            !summary
                .files
                .iter()
                .any(|f| f.display_path().ends_with("z_1000_unreadable.txt"))
        );
    }
}
