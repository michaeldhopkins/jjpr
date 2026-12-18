mod common;

use std::path::Path;
use std::process::Command;

use anyhow::Result;
use tempfile::TempDir;

use jjpr::checkout::{CheckoutOptions, RemoteTarget, run_with_forge};
use jjpr::forge::types::{
    ChecksStatus, IssueComment, MergeMethod, PrMergeability, PrState, PullRequest, PullRequestRef,
    RepoInfo, ReviewSummary,
};
use jjpr::forge::{Forge, ForgeKind};
use jjpr::jj::{Jj, JjRunner};

struct StubForge {
    pr: PullRequest,
    state: PrState,
}

impl Forge for StubForge {
    fn list_open_prs(&self, _: &str, _: &str) -> Result<Vec<PullRequest>> {
        Ok(vec![])
    }
    fn create_pr(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: bool,
    ) -> Result<PullRequest> {
        anyhow::bail!("unused")
    }
    fn update_pr_base(&self, _: &str, _: &str, _: u64, _: &str) -> Result<()> {
        Ok(())
    }
    fn request_reviewers(&self, _: &str, _: &str, _: u64, _: &[String]) -> Result<()> {
        Ok(())
    }
    fn list_comments(&self, _: &str, _: &str, _: u64) -> Result<Vec<IssueComment>> {
        Ok(vec![])
    }
    fn create_comment(&self, _: &str, _: &str, _: u64, _: &str) -> Result<IssueComment> {
        anyhow::bail!("unused")
    }
    fn update_comment(&self, _: &str, _: &str, _: u64, _: &str) -> Result<()> {
        Ok(())
    }
    fn delete_comment(&self, _: &str, _: &str, _: u64) -> Result<()> {
        Ok(())
    }
    fn update_pr_body(&self, _: &str, _: &str, _: u64, _: &str) -> Result<()> {
        Ok(())
    }
    fn mark_pr_ready(&self, _: &str, _: &str, _: u64) -> Result<()> {
        Ok(())
    }
    fn get_authenticated_user(&self) -> Result<String> {
        Ok("me".to_string())
    }
    fn find_merged_pr(&self, _: &str, _: &str, _: &str) -> Result<Option<PullRequest>> {
        Ok(None)
    }
    fn merge_pr(&self, _: &str, _: &str, _: u64, _: MergeMethod) -> Result<()> {
        Ok(())
    }
    fn get_pr_checks_status(&self, _: &str, _: &str, _: &str) -> Result<ChecksStatus> {
        Ok(ChecksStatus::None)
    }
    fn get_pr_reviews(&self, _: &str, _: &str, _: u64) -> Result<ReviewSummary> {
        anyhow::bail!("unused")
    }
    fn get_pr_mergeability(&self, _: &str, _: &str, _: u64) -> Result<PrMergeability> {
        anyhow::bail!("unused")
    }
    fn get_pr_state(&self, _: &str, _: &str, _: u64) -> Result<PrState> {
        Ok(self.state.clone())
    }
    fn get_pr(&self, _: &str, _: &str, _: u64) -> Result<(PullRequest, PrState)> {
        Ok((self.pr.clone(), self.state.clone()))
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=Other",
            "-c",
            "user.email=other@example.com",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn seed_pr_ref_from_base(
    origin: &Path,
    base_branch: Option<&str>,
    branch_name: Option<&str>,
    forge_ref: &str,
    file_name: &str,
    content: &str,
) -> String {
    let tmp = TempDir::new().expect("create temp dir");
    let origin_str = origin.to_str().expect("utf-8 origin path");
    git(tmp.path(), &["clone", "-q", origin_str, "work"]);
    let work = tmp.path().join("work");
    if let Some(base) = base_branch {
        git(
            &work,
            &[
                "checkout",
                "-q",
                "-b",
                "pr-branch",
                &format!("origin/{base}"),
            ],
        );
    } else {
        git(&work, &["checkout", "-q", "-b", "pr-branch"]);
    }
    std::fs::write(work.join(file_name), content).expect("write seeded file");
    git(&work, &["add", file_name]);
    git(&work, &["commit", "-q", "-m", &format!("Add {file_name}")]);
    let sha = git(&work, &["rev-parse", "HEAD"]);
    git(
        &work,
        &["push", "-q", "-f", "origin", &format!("HEAD:{forge_ref}")],
    );
    if let Some(branch) = branch_name {
        git(
            &work,
            &[
                "push",
                "-q",
                "-f",
                "origin",
                &format!("HEAD:refs/heads/{branch}"),
            ],
        );
    }
    sha
}

fn seed_pr_ref(
    origin: &Path,
    branch_name: Option<&str>,
    forge_ref: &str,
    file_name: &str,
    content: &str,
) -> String {
    seed_pr_ref_from_base(origin, None, branch_name, forge_ref, file_name, content)
}

fn make_pr(number: u64, ref_name: &str, is_same: bool, sha: &str) -> PullRequest {
    PullRequest {
        number,
        html_url: format!("https://github.com/owner/repo/pull/{number}"),
        title: format!("PR {number}"),
        body: None,
        base: PullRequestRef {
            ref_name: "main".to_string(),
            label: "owner:main".to_string(),
            sha: String::new(),
            repo_id: Some(10),
        },
        head: PullRequestRef {
            ref_name: ref_name.to_string(),
            label: if is_same {
                format!("owner:{ref_name}")
            } else {
                format!("forker:{ref_name}")
            },
            sha: sha.to_string(),
            repo_id: Some(if is_same { 10 } else { 99 }),
        },
        draft: false,
        node_id: String::new(),
        merged_at: None,
        requested_reviewers: vec![],
        author: if is_same { "owner" } else { "forker" }.to_string(),
        stack: None,
    }
}

fn repo_info() -> RepoInfo {
    RepoInfo {
        owner: "owner".to_string(),
        repo: "repo".to_string(),
    }
}

fn open_state() -> PrState {
    PrState {
        merged: false,
        state: "open".to_string(),
    }
}

fn run_checkout(
    repo_path: &Path,
    forge: &dyn Forge,
    kind: ForgeKind,
    opts: CheckoutOptions<'_>,
) -> Result<()> {
    let jj = JjRunner::new(repo_path.to_path_buf())?;
    let info = repo_info();
    run_with_forge(
        &jj,
        forge,
        &RemoteTarget {
            forge_kind: kind,
            remote_name: "origin",
            remote_host: Some("github.com"),
            repo_info: &info,
        },
        opts,
    )
}

#[test]
fn checkout_open_same_repo_pr_creates_tracked_bookmark_and_switches_wc() {
    if !common::jj_available() {
        return;
    }
    let repo = common::JjTestRepo::new();
    let sha = seed_pr_ref(
        repo.origin_path(),
        Some("feat/auth"),
        "refs/pull/42/head",
        "auth.txt",
        "auth\n",
    );
    let forge = StubForge {
        pr: make_pr(42, "feat/auth", true, &sha),
        state: open_state(),
    };

    run_checkout(
        repo.path(),
        &forge,
        ForgeKind::GitHub,
        CheckoutOptions {
            pr_input: "42",
            bookmark_override: None,
            dry_run: false,
        },
    )
    .unwrap();

    let jj = repo.runner();
    let bookmarks = jj.list_all_local_bookmarks().unwrap();
    let auth = bookmarks.iter().find(|b| b.name == "feat/auth").unwrap();
    assert!(auth.has_remote && auth.is_synced);
    assert_eq!(auth.commit_id, &sha[..auth.commit_id.len()]);
    assert!(repo.path().join("auth.txt").exists());
}

#[test]
fn checkout_fast_forwards_synced_same_repo_bookmark() {
    if !common::jj_available() {
        return;
    }
    let repo = common::JjTestRepo::new();
    let sha1 = seed_pr_ref(
        repo.origin_path(),
        Some("feat/sync"),
        "refs/pull/44/head",
        "sync1.txt",
        "one\n",
    );
    let forge1 = StubForge {
        pr: make_pr(44, "feat/sync", true, &sha1),
        state: open_state(),
    };
    run_checkout(
        repo.path(),
        &forge1,
        ForgeKind::GitHub,
        CheckoutOptions {
            pr_input: "44",
            bookmark_override: None,
            dry_run: false,
        },
    )
    .unwrap();

    // Advance the PR head on the remote from the existing `feat/sync` tip.
    let sha2 = seed_pr_ref_from_base(
        repo.origin_path(),
        Some("feat/sync"),
        Some("feat/sync"),
        "refs/pull/44/head",
        "sync2.txt",
        "two\n",
    );
    let forge2 = StubForge {
        pr: make_pr(44, "feat/sync", true, &sha2),
        state: open_state(),
    };
    run_checkout(
        repo.path(),
        &forge2,
        ForgeKind::GitHub,
        CheckoutOptions {
            pr_input: "44",
            bookmark_override: None,
            dry_run: false,
        },
    )
    .unwrap();

    let commit_id = repo
        .run_jj(&[
            "log",
            "--no-graph",
            "-r",
            "bookmarks(exact:\"feat/sync\")",
            "-T",
            "commit_id",
        ])
        .trim()
        .to_string();
    assert_eq!(commit_id, sha2);
    assert!(repo.path().join("sync2.txt").exists());
}

#[test]
fn checkout_fork_pr_creates_pr_number_bookmark_and_survives_fetch_and_autotrack() {
    if !common::jj_available() {
        return;
    }
    let repo = common::JjTestRepo::new();
    // Simulate auto-tracking enabled by user config; temp ref name must not
    // collide with `pr-77`.
    repo.run_jj(&["config", "set", "--repo", "git.auto-local-bookmark", "true"]);

    // Fork PR: only in refs/pull/77/head (no branch in origin's refs/heads/*),
    // and fork's branch is named `main` (which would collide with trunk!).
    let sha = seed_pr_ref(
        repo.origin_path(),
        None,
        "refs/pull/77/head",
        "fork.txt",
        "fork change\n",
    );
    let forge = StubForge {
        pr: make_pr(77, "main", false, &sha),
        state: open_state(),
    };

    run_checkout(
        repo.path(),
        &forge,
        ForgeKind::GitHub,
        CheckoutOptions {
            pr_input: "77",
            bookmark_override: None,
            dry_run: false,
        },
    )
    .unwrap();

    let jj = repo.runner();
    let bookmarks = jj.list_all_local_bookmarks().unwrap();
    let pr_bm = bookmarks.iter().find(|b| b.name == "pr-77").unwrap();
    assert!(!pr_bm.has_remote, "fork bookmark must be purely local");
    assert_eq!(pr_bm.commit_id, &sha[..pr_bm.commit_id.len()]);
    assert!(repo.path().join("fork.txt").exists());

    // Temp ref must be cleaned up from git refs.
    let git_dir = jj.git_root().unwrap();
    let refs = git(
        repo.path(),
        &[
            "--git-dir",
            git_dir.to_str().unwrap(),
            "for-each-ref",
            "refs/remotes/jjpr-checkout",
        ],
    );
    assert!(refs.is_empty(), "temp ref left behind: {refs}");

    // Subsequent jj git fetch must not prune `pr-77`, and no temp bookmark leaked.
    repo.run_jj(&["git", "fetch"]);
    let listed = repo.run_jj(&["bookmark", "list", "exact:\"pr-77\""]);
    assert!(listed.contains("pr-77"), "pr-77 pruned on fetch: {listed}");
    let all_listed = repo.run_jj(&["bookmark", "list"]);
    let tmp_prefix = format!("tmp-77-{}", std::process::id());
    assert!(
        !all_listed.contains(&tmp_prefix),
        "temp bookmark leaked under auto-local-bookmark: {all_listed}"
    );
}

#[test]
fn checkout_closed_gitlab_mr_and_deleted_forgejo_ref_survive_fetch() {
    if !common::jj_available() {
        return;
    }
    let repo = common::JjTestRepo::new();
    let sha_gl = seed_pr_ref(
        repo.origin_path(),
        None,
        "refs/merge-requests/15/head",
        "mr15.txt",
        "mr 15\n",
    );
    let forge_gl = StubForge {
        pr: make_pr(15, "closed-feat", true, &sha_gl),
        state: PrState {
            merged: true,
            state: "merged".to_string(),
        },
    };
    run_checkout(
        repo.path(),
        &forge_gl,
        ForgeKind::GitLab,
        CheckoutOptions {
            pr_input: "15",
            bookmark_override: None,
            dry_run: false,
        },
    )
    .unwrap();
    repo.run_jj(&["git", "fetch"]);
    assert!(
        repo.run_jj(&["bookmark", "list", "exact:\"closed-feat\""])
            .contains("closed-feat")
    );

    let sha_fj = seed_pr_ref(
        repo.origin_path(),
        None,
        "refs/pull/18/head",
        "fj18.txt",
        "fj 18\n",
    );
    let forge_fj = StubForge {
        pr: make_pr(18, "refs/pull/18/head", true, &sha_fj),
        state: PrState {
            merged: true,
            state: "closed".to_string(),
        },
    };
    run_checkout(
        repo.path(),
        &forge_fj,
        ForgeKind::Forgejo,
        CheckoutOptions {
            pr_input: "18",
            bookmark_override: None,
            dry_run: false,
        },
    )
    .unwrap();
    assert!(
        repo.run_jj(&["bookmark", "list", "exact:\"pr-18\""])
            .contains("pr-18")
    );
}

#[test]
fn checkout_refuses_conflicted_and_existing_different_commit_bookmarks() {
    if !common::jj_available() {
        return;
    }
    let repo = common::JjTestRepo::new();
    let sha = seed_pr_ref(
        repo.origin_path(),
        Some("feat/collide"),
        "refs/pull/50/head",
        "collide.txt",
        "remote\n",
    );

    // 1. Conflicted local bookmark -> refused before fetch.
    repo.write_file("local.txt", "local\n");
    repo.commit("local commit");
    let c1 = repo
        .run_jj(&["log", "--no-graph", "-r", "@-", "-T", "commit_id"])
        .trim()
        .to_string();
    repo.run_jj(&["new", "main"]);
    repo.write_file("alt.txt", "alt\n");
    repo.commit("alt commit");
    let c2 = repo
        .run_jj(&["log", "--no-graph", "-r", "@-", "-T", "commit_id"])
        .trim()
        .to_string();
    assert_ne!(c1, c2);
    let op_before = repo.runner().current_operation_id().unwrap();
    repo.run_jj(&["bookmark", "create", "feat/collide", "-r", &c1]);
    repo.run_jj(&[
        "--at-operation",
        &op_before,
        "--ignore-working-copy",
        "bookmark",
        "create",
        "feat/collide",
        "-r",
        &c2,
    ]);
    repo.run_jj(&["status"]);

    let forge = StubForge {
        pr: make_pr(50, "feat/collide", true, &sha),
        state: open_state(),
    };
    let err = run_checkout(
        repo.path(),
        &forge,
        ForgeKind::GitHub,
        CheckoutOptions {
            pr_input: "50",
            bookmark_override: None,
            dry_run: false,
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("conflicted"), "{err}");

    // 2. Existing local bookmark at a different commit -> refused before fetch.
    repo.run_jj(&["bookmark", "forget", "feat/collide"]);
    repo.run_jj(&["bookmark", "create", "feat/collide", "-r", &c2]);
    let err = run_checkout(
        repo.path(),
        &forge,
        ForgeKind::GitHub,
        CheckoutOptions {
            pr_input: "50",
            bookmark_override: None,
            dry_run: false,
        },
    )
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("already exists at a different commit"),
        "{err}"
    );
}

#[test]
fn checkout_refuses_sha_mismatch_without_creating_bookmarks_or_refs() {
    if !common::jj_available() {
        return;
    }
    let repo = common::JjTestRepo::new();
    let _sha = seed_pr_ref(
        repo.origin_path(),
        Some("feat/collide"),
        "refs/pull/50/head",
        "collide.txt",
        "remote\n",
    );

    // SHA mismatch on open same-repo PR -> refused, temp ref cleaned, origin ref and wc unchanged.
    let wc_before = repo.runner().get_working_copy_commit_id().unwrap();
    let bad_sha = "000000000000000000000000000000000000dead";
    let mismatch_same_repo = StubForge {
        pr: make_pr(50, "feat/fresh-same", true, bad_sha),
        state: open_state(),
    };
    let err = run_checkout(
        repo.path(),
        &mismatch_same_repo,
        ForgeKind::GitHub,
        CheckoutOptions {
            pr_input: "50",
            bookmark_override: None,
            dry_run: false,
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains(bad_sha), "{err}");
    assert!(
        repo.run_jj(&["bookmark", "list", "--all", "exact:\"feat/fresh-same\""])
            .trim()
            .is_empty(),
        "remote ref must not be created or imported on SHA mismatch"
    );

    // SHA mismatch on fork PR -> refused, temp ref cleaned, no bookmark, wc unchanged.
    let mismatch_forge = StubForge {
        pr: make_pr(50, "feat/other", false, bad_sha),
        state: open_state(),
    };
    let err = run_checkout(
        repo.path(),
        &mismatch_forge,
        ForgeKind::GitHub,
        CheckoutOptions {
            pr_input: "50",
            bookmark_override: Some("safe-50"),
            dry_run: false,
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains(bad_sha), "{err}");
    assert!(
        repo.run_jj(&["bookmark", "list", "exact:\"safe-50\""])
            .trim()
            .is_empty()
    );
    let git_dir = repo.runner().git_root().unwrap();
    let refs = git(
        repo.path(),
        &[
            "--git-dir",
            git_dir.to_str().unwrap(),
            "for-each-ref",
            "refs/remotes/jjpr-checkout",
        ],
    );
    assert!(refs.is_empty(), "temp ref leaked after mismatch: {refs}");
    assert_eq!(
        repo.runner().get_working_copy_commit_id().unwrap(),
        wc_before
    );
}

#[test]
fn checkout_dry_run_records_no_jj_op_or_git_refs() {
    if !common::jj_available() {
        return;
    }
    let repo = common::JjTestRepo::new();
    let sha = seed_pr_ref(
        repo.origin_path(),
        Some("feat/dry-same"),
        "refs/pull/50/head",
        "dry.txt",
        "dry\n",
    );
    let git_dir = repo.runner().git_root().unwrap();
    let wc_before = repo.runner().get_working_copy_commit_id().unwrap();
    let op_before_dry = repo.runner().current_operation_id().unwrap();
    let refs_before_dry = git(
        repo.path(),
        &["--git-dir", git_dir.to_str().unwrap(), "for-each-ref"],
    );
    let ok_fork = StubForge {
        pr: make_pr(50, "feat/other", false, &sha),
        state: open_state(),
    };
    run_checkout(
        repo.path(),
        &ok_fork,
        ForgeKind::GitHub,
        CheckoutOptions {
            pr_input: "50",
            bookmark_override: Some("dry-50"),
            dry_run: true,
        },
    )
    .unwrap();
    let ok_same = StubForge {
        pr: make_pr(50, "feat/dry-same", true, &sha),
        state: open_state(),
    };
    run_checkout(
        repo.path(),
        &ok_same,
        ForgeKind::GitHub,
        CheckoutOptions {
            pr_input: "50",
            bookmark_override: None,
            dry_run: true,
        },
    )
    .unwrap();
    assert_eq!(
        repo.runner().current_operation_id().unwrap(),
        op_before_dry,
        "dry-run must not record any jj operation"
    );
    let refs_after_dry = git(
        repo.path(),
        &["--git-dir", git_dir.to_str().unwrap(), "for-each-ref"],
    );
    assert_eq!(
        refs_after_dry, refs_before_dry,
        "dry-run must not create or modify any git ref"
    );
    assert!(
        repo.run_jj(&["bookmark", "list", "--all", "exact:\"dry-50\""])
            .trim()
            .is_empty()
    );
    assert!(
        repo.run_jj(&["bookmark", "list", "--all", "exact:\"feat/dry-same\""])
            .trim()
            .is_empty()
    );
    assert_eq!(
        repo.runner().get_working_copy_commit_id().unwrap(),
        wc_before
    );
}

#[test]
fn checkout_works_from_secondary_workspace_and_preserves_uncommitted_edits() {
    if !common::jj_available() {
        return;
    }
    let repo = common::JjTestRepo::new();
    let sha = seed_pr_ref(
        repo.origin_path(),
        None,
        "refs/pull/88/head",
        "ws.txt",
        "from pr 88\n",
    );

    let ws_parent = TempDir::new().unwrap();
    let ws_dir = ws_parent.path().join("secondary");
    repo.run_jj(&["workspace", "add", ws_dir.to_str().unwrap()]);

    // Leave uncommitted edits in the secondary workspace's @.
    std::fs::write(ws_dir.join("wip.txt"), "unsaved edit\n").unwrap();

    let forge = StubForge {
        pr: make_pr(88, "feat/ws", false, &sha),
        state: open_state(),
    };
    run_checkout(
        &ws_dir,
        &forge,
        ForgeKind::GitHub,
        CheckoutOptions {
            pr_input: "88",
            bookmark_override: None,
            dry_run: false,
        },
    )
    .unwrap();

    assert!(ws_dir.join("ws.txt").exists());
    assert!(
        repo.run_jj(&["bookmark", "list", "exact:\"pr-88\""])
            .contains("pr-88")
    );
    // The uncommitted edit was snapshotted into a commit before switching, not lost.
    let has_wip = Command::new("jj")
        .args([
            "log",
            "--no-graph",
            "-r",
            "files(\"wip.txt\")",
            "-T",
            "commit_id",
        ])
        .current_dir(&ws_dir)
        .output()
        .unwrap();
    assert!(
        has_wip.status.success(),
        "jj log failed: {}",
        String::from_utf8_lossy(&has_wip.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&has_wip.stdout).trim().is_empty(),
        "wip.txt must be preserved in jj history"
    );
}

#[test]
fn checkout_refuses_untracked_local_bookmark_at_origin_commit_on_force_push() {
    if !common::jj_available() {
        return;
    }
    let repo = common::JjTestRepo::new();
    let sha1 = seed_pr_ref(
        repo.origin_path(),
        Some("feat/untracked"),
        "refs/pull/60/head",
        "v1.txt",
        "v1\n",
    );
    // Fetch so untracked `feat/untracked@origin` sits at `sha1`, then create an
    // untracked local bookmark `feat/untracked` at the same commit.
    repo.run_jj(&["git", "fetch"]);
    repo.run_jj(&["bookmark", "create", "feat/untracked", "-r", &sha1]);

    // Force-push `feat/untracked` on origin to an unrelated commit `sha2` off main.
    let sha2 = seed_pr_ref(
        repo.origin_path(),
        Some("feat/untracked"),
        "refs/pull/60/head",
        "v2.txt",
        "v2\n",
    );
    assert_ne!(sha1, sha2);

    let wc_before = repo.runner().get_working_copy_commit_id().unwrap();
    let op_before = repo.runner().current_operation_id().unwrap();
    let forge = StubForge {
        pr: make_pr(60, "feat/untracked", true, &sha2),
        state: open_state(),
    };
    let err = run_checkout(
        repo.path(),
        &forge,
        ForgeKind::GitHub,
        CheckoutOptions {
            pr_input: "60",
            bookmark_override: None,
            dry_run: false,
        },
    )
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("already exists at a different commit"),
        "untracked local bookmark at origin commit must refuse before fetch, not conflict: {err}"
    );
    assert_eq!(
        repo.runner().current_operation_id().unwrap(),
        op_before,
        "refused checkout must not mutate jj state"
    );
    assert_eq!(
        repo.runner().get_working_copy_commit_id().unwrap(),
        wc_before
    );
    let local_commit = repo
        .run_jj(&[
            "log",
            "--no-graph",
            "-r",
            "bookmarks(exact:\"feat/untracked\")",
            "-T",
            "commit_id",
        ])
        .trim()
        .to_string();
    assert_eq!(
        local_commit, sha1,
        "local bookmark must remain intact and unconflicted at sha1"
    );
}

#[test]
fn checkout_updates_tracked_synced_bookmark_cleanly_on_force_push() {
    if !common::jj_available() {
        return;
    }
    let repo = common::JjTestRepo::new();
    let tracked_sha1 = seed_pr_ref(
        repo.origin_path(),
        Some("feat/tracked-fp"),
        "refs/pull/61/head",
        "t1.txt",
        "t1\n",
    );
    let forge_t1 = StubForge {
        pr: make_pr(61, "feat/tracked-fp", true, &tracked_sha1),
        state: open_state(),
    };
    run_checkout(
        repo.path(),
        &forge_t1,
        ForgeKind::GitHub,
        CheckoutOptions {
            pr_input: "61",
            bookmark_override: None,
            dry_run: false,
        },
    )
    .unwrap();
    let tracked_sha2 = seed_pr_ref(
        repo.origin_path(),
        Some("feat/tracked-fp"),
        "refs/pull/61/head",
        "t2.txt",
        "t2\n",
    );
    let forge_t2 = StubForge {
        pr: make_pr(61, "feat/tracked-fp", true, &tracked_sha2),
        state: open_state(),
    };
    run_checkout(
        repo.path(),
        &forge_t2,
        ForgeKind::GitHub,
        CheckoutOptions {
            pr_input: "61",
            bookmark_override: None,
            dry_run: false,
        },
    )
    .unwrap();
    let tracked_commit = repo
        .run_jj(&[
            "log",
            "--no-graph",
            "-r",
            "bookmarks(exact:\"feat/tracked-fp\")",
            "-T",
            "commit_id",
        ])
        .trim()
        .to_string();
    assert_eq!(tracked_commit, tracked_sha2);
    assert!(repo.path().join("t2.txt").exists());
}

#[test]
fn git_root_uses_jj_git_root_without_parent_dir_traversal() {
    if !common::jj_available() {
        return;
    }
    let repo = common::JjTestRepo::new();
    let root = repo.runner().git_root().unwrap();
    assert!(
        !root
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir)),
        "expected clean path from `jj git root`, got {}",
        root.display()
    );
}
