//! `jjpr checkout <PR>`: fetch a PR/MR head through the forge and check it out
//! as a jj bookmark, including PRs from forks.

pub mod bookmark;
pub mod pr_ref;

use std::path::Path;

use anyhow::Result;

use crate::config;
use crate::connect::{ResolvedForge, find_remote_host, find_repo_root, resolve_forge};
use crate::forge::types::{PullRequest, RepoInfo};
use crate::forge::{Forge, ForgeKind, is_open};
use crate::jj::{Jj, JjRunner, revset};

use bookmark::{
    BookmarkAction, BookmarkChoice, CheckoutContext, choose_bookmark_name, commits_match,
};
use pr_ref::{
    PrOrigin, PrRef, classify_pr_origin, find_matching_remote, parse_pr_ref, pr_head_refspec,
    verify_url_matches_remote,
};

const TEMP_REMOTE: &str = "jjpr-checkout";

pub const LONG_ABOUT: &str = "\
Check out a pull request by number or URL, including PRs from forks.

Fetches the PR head directly through the forge (`refs/pull/<N>/head` on \
GitHub and Forgejo, `refs/merge-requests/<N>/head` on GitLab) and creates \
a jj bookmark for it, then moves your working copy onto a new change on \
that bookmark.

For open same-repo PRs, the bookmark tracks `<branch>@<remote>`. For fork \
PRs (`pr-<N>`) or closed/merged PRs, a local bookmark is created so subsequent \
`jj git fetch` runs do not prune it.

Examples:
    jjpr checkout 42
    jjpr checkout https://github.com/owner/repo/pull/42
    jjpr checkout 42 --bookmark review-42";

/// CLI options for `jjpr checkout`.
pub struct CliCheckoutOptions<'a> {
    pub pr_input: &'a str,
    pub bookmark_override: Option<&'a str>,
    pub preferred_remote: Option<&'a str>,
    pub dry_run: bool,
    pub no_fetch: bool,
}

/// Resolved remote target for [`run_with_forge`].
pub struct RemoteTarget<'a> {
    pub forge_kind: ForgeKind,
    pub remote_name: &'a str,
    pub remote_host: Option<&'a str>,
    pub repo_info: &'a RepoInfo,
}

/// Options for [`run_with_forge`], after remote and forge resolution.
pub struct CheckoutOptions<'a> {
    pub pr_input: &'a str,
    pub bookmark_override: Option<&'a str>,
    pub dry_run: bool,
}

/// Entry point called from `main`. Parses `<PR>` at the boundary before
/// touching the repository or network.
pub fn run(opts: CliCheckoutOptions<'_>) -> Result<()> {
    let pr_ref = parse_pr_ref(opts.pr_input)?;
    if opts.no_fetch {
        anyhow::bail!(
            "--no-fetch is not supported with `jjpr checkout` \
             (fetching the PR head from the remote is required)."
        );
    }

    let repo_path = find_repo_root()?;
    let jj = JjRunner::new(repo_path.clone())?;
    let cfg = config::load_config_with_repo(Some(&repo_path))?;
    let remotes = jj.get_git_remotes()?;

    let matched_remote = match (&pr_ref, opts.preferred_remote) {
        (PrRef::Url(url), None) => find_matching_remote(url, &remotes, cfg.forge)?,
        _ => None,
    };
    let preferred = opts.preferred_remote.or(matched_remote.as_deref());
    let ResolvedForge {
        forge,
        kind,
        remote_name,
        repo_info,
    } = resolve_forge(&remotes, &cfg, preferred)?;

    let remote_host = find_remote_host(&remotes, &remote_name);
    run_with_forge(
        &jj,
        forge.as_ref(),
        &RemoteTarget {
            forge_kind: kind,
            remote_name: &remote_name,
            remote_host,
            repo_info: &repo_info,
        },
        CheckoutOptions {
            pr_input: opts.pr_input,
            bookmark_override: opts.bookmark_override,
            dry_run: opts.dry_run,
        },
    )
}

/// Execute `checkout` using an already-resolved [`Jj`] and [`Forge`].
pub fn run_with_forge(
    jj: &dyn Jj,
    forge: &dyn Forge,
    target: &RemoteTarget<'_>,
    opts: CheckoutOptions<'_>,
) -> Result<()> {
    let RemoteTarget {
        forge_kind,
        remote_name,
        remote_host,
        repo_info,
    } = *target;
    let pr_ref = parse_pr_ref(opts.pr_input)?;
    if let PrRef::Url(url) = &pr_ref {
        verify_url_matches_remote(url, remote_name, forge_kind, remote_host, repo_info)?;
    }
    let number = pr_ref.number();
    let (pr, state) = forge.get_pr(&repo_info.owner, &repo_info.repo, number)?;
    let head_sha = require_pr_head_sha(&pr, forge_kind)?;
    let origin = classify_pr_origin(&pr);
    if origin == PrOrigin::Unknown {
        anyhow::bail!(
            "{} {} does not expose its target repository ID; \
             cannot verify whether it is a same-repo or fork {}",
            forge_kind.request_abbreviation(),
            forge_kind.format_ref(pr.number),
            forge_kind.request_noun(),
        );
    }

    let default_branch = jj.get_default_branch()?;
    let inventory = jj.checkout_bookmark_inventory()?;

    let src_ref = pr_head_refspec(forge_kind, pr.number);
    let pr_open = is_open(&state);
    let ctx = CheckoutContext {
        pr: &pr,
        origin,
        is_open: pr_open,
        remote_name,
        default_branch: &default_branch,
    };
    let choice = choose_bookmark_name(opts.bookmark_override, &ctx, &inventory, head_sha)?;
    let track_remote = choice.track_remote;

    if opts.dry_run {
        write_dry_run(
            &mut std::io::stdout(),
            forge_kind,
            &pr,
            remote_name,
            &src_ref,
            &choice,
            track_remote,
        )?;
        return Ok(());
    }

    let git_dir = jj.git_root()?;
    let target = VerifiedCheckoutTarget {
        git_dir: &git_dir,
        remote_name,
        src_ref: &src_ref,
        pr_number: pr.number,
        choice: &choice,
        track_remote,
        expected_sha: head_sha,
    };
    let final_name = checkout_via_verified_temp_ref(jj, target)?;

    jj.new_working_copy(&revset::symbol(&final_name))?;
    write_summary(
        &mut std::io::stdout(),
        forge_kind,
        &pr,
        &final_name,
        track_remote,
        remote_name,
    )?;
    Ok(())
}

fn require_pr_head_sha(pr: &PullRequest, kind: ForgeKind) -> Result<&str> {
    let sha = pr.head.sha.trim();
    if sha.len() < 7 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        anyhow::bail!(
            "{} {} has no usable head commit SHA; refusing to check out an unverified commit",
            kind.request_abbreviation(),
            kind.format_ref(pr.number)
        );
    }
    Ok(sha)
}

/// Verify that the imported commit at `target_revset` matches the forge's
/// `expected_sha`. Single check shared across all forges and both checkout paths.
fn verify_fetched_commit(
    jj: &dyn Jj,
    target_revset: &str,
    expected_sha: &str,
    remote_name: &str,
    src_ref: &str,
) -> Result<String> {
    let commit_id = jj.resolve_revision(target_revset)?.ok_or_else(|| {
        anyhow::anyhow!(
            "fetched {src_ref} from '{remote_name}', but jj could not resolve the imported commit"
        )
    })?;
    if !commits_match(&commit_id, expected_sha) {
        anyhow::bail!(
            "fetched commit '{commit_id}' for {src_ref} from '{remote_name}' does not match \
             forge head SHA '{expected_sha}'"
        );
    }
    Ok(commit_id)
}

struct TempRefGuard<'a> {
    jj: &'a dyn Jj,
    git_dir: &'a Path,
    ref_name: String,
    active: bool,
}

impl TempRefGuard<'_> {
    fn cleanup(mut self) -> Result<()> {
        self.active = false;
        self.jj.git_delete_ref(self.git_dir, &self.ref_name)?;
        self.jj.git_import()?;
        Ok(())
    }

    fn cleanup_for_bookmark(mut self, bookmark: &str) -> Result<()> {
        self.active = false;
        self.jj.git_delete_ref(self.git_dir, &self.ref_name)?;
        self.jj.git_import_for_bookmark(bookmark)?;
        Ok(())
    }
}

impl Drop for TempRefGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let _ = self.jj.git_delete_ref(self.git_dir, &self.ref_name);
            let _ = self.jj.git_import();
        }
    }
}

struct VerifiedCheckoutTarget<'a> {
    git_dir: &'a Path,
    remote_name: &'a str,
    src_ref: &'a str,
    pr_number: u64,
    choice: &'a BookmarkChoice,
    track_remote: bool,
    expected_sha: &'a str,
}

/// Fetch `src_ref` into an isolated temporary ref and verify its SHA before
/// touching any tracked remote ref or local bookmark.
fn checkout_via_verified_temp_ref(
    jj: &dyn Jj,
    target: VerifiedCheckoutTarget<'_>,
) -> Result<String> {
    let VerifiedCheckoutTarget {
        git_dir,
        remote_name,
        src_ref,
        pr_number,
        choice,
        track_remote,
        expected_sha,
    } = target;
    // Unique per-process temp ref avoids colliding with a user's `pr-<N>`
    // bookmark even when auto-local-bookmark / auto-track-bookmarks is enabled.
    let temp_name = format!("tmp-{pr_number}-{}", std::process::id());
    let temp_ref = format!("refs/remotes/{TEMP_REMOTE}/{temp_name}");
    jj.git_fetch_ref(git_dir, remote_name, src_ref, &temp_ref)?;
    let guard = TempRefGuard {
        jj,
        git_dir,
        ref_name: temp_ref,
        active: true,
    };

    jj.git_import()?;
    let target_revset = revset::remote_bookmark_target(&temp_name, TEMP_REMOTE);
    let commit_id = verify_fetched_commit(jj, &target_revset, expected_sha, remote_name, src_ref)?;

    if track_remote {
        let dst_ref = format!("refs/remotes/{remote_name}/{}", choice.name);
        jj.git_update_ref(git_dir, &dst_ref, &commit_id)?;
        // Delete temp ref and import once so `dst_ref` becomes tracked without a
        // redundant `git import`. Update WC if `@` sits on this bookmark so a
        // force-pushed remote update does not leave `@` stale before `jj new`.
        guard.cleanup_for_bookmark(&choice.name)?;
        jj.track_bookmark(&choice.name, remote_name)?;
    } else {
        if choice.action == BookmarkAction::Create {
            jj.create_bookmark(&choice.name, &revset::symbol(&commit_id))?;
        }
        guard.cleanup()?;
    }
    Ok(choice.name.clone())
}

fn sanitize_terminal_text(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

fn write_dry_run(
    out: &mut impl std::io::Write,
    kind: ForgeKind,
    pr: &PullRequest,
    remote_name: &str,
    src_ref: &str,
    choice: &BookmarkChoice,
    track_remote: bool,
) -> std::io::Result<()> {
    let label = kind.format_ref(pr.number);
    let title = sanitize_terminal_text(&pr.title);
    writeln!(
        out,
        "Would check out {} ({label}): {title}",
        kind.request_abbreviation()
    )?;
    writeln!(out, "  Would fetch {src_ref} from '{remote_name}'")?;
    if track_remote {
        writeln!(
            out,
            "  Would set bookmark '{}' tracking branch '{}' on remote '{remote_name}'",
            choice.name, choice.name
        )?;
    } else {
        writeln!(out, "  Would set local bookmark '{}'", choice.name)?;
    }
    writeln!(
        out,
        "  Would switch working copy to a new change on '{}'",
        choice.name
    )
}

fn write_summary(
    out: &mut impl std::io::Write,
    kind: ForgeKind,
    pr: &PullRequest,
    bookmark: &str,
    track_remote: bool,
    remote_name: &str,
) -> std::io::Result<()> {
    let label = format!(
        "{} {}",
        kind.request_abbreviation(),
        kind.format_ref(pr.number)
    );
    if track_remote {
        writeln!(
            out,
            "Checked out {label} at bookmark '{bookmark}' (tracking on '{remote_name}')"
        )?;
    } else {
        writeln!(out, "Checked out {label} at bookmark '{bookmark}'")?;
    }
    if !pr.html_url.is_empty() {
        writeln!(out, "  {}", sanitize_terminal_text(&pr.html_url))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex;

    use super::*;
    use crate::forge::test_server::{StubServer, route};
    use crate::forge::{
        AuthScheme, ForgeClient, ForgejoForge, GitHubForge, GitLabForge, PaginationStyle,
    };
    use crate::jj::types::{Bookmark, GitRemote, LogEntry};

    struct RecordingStubJj {
        calls: Mutex<Vec<String>>,
        local_bookmarks: Vec<Bookmark>,
        imported_commit: String,
        fail_delete_ref: bool,
    }

    impl RecordingStubJj {
        fn new(imported_commit: &str) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                local_bookmarks: Vec::new(),
                imported_commit: imported_commit.to_string(),
                fail_delete_ref: false,
            }
        }

        fn log(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl Jj for RecordingStubJj {
        fn git_fetch(&self) -> Result<()> {
            Ok(())
        }
        fn get_my_bookmarks(&self) -> Result<Vec<Bookmark>> {
            Ok(self.local_bookmarks.clone())
        }
        fn list_all_local_bookmarks(&self) -> Result<Vec<Bookmark>> {
            Ok(self.local_bookmarks.clone())
        }
        fn get_changes_to_commit(&self, _: &str) -> Result<Vec<LogEntry>> {
            Ok(vec![])
        }
        fn get_git_remotes(&self) -> Result<Vec<GitRemote>> {
            Ok(vec![])
        }
        fn get_default_branch(&self) -> Result<String> {
            Ok("main".to_string())
        }
        fn push_bookmark(&self, _: &str, _: &str) -> Result<()> {
            Ok(())
        }
        fn get_working_copy_commit_id(&self) -> Result<String> {
            Ok("wc".to_string())
        }
        fn rebase_onto(&self, _: &str, _: &str) -> Result<()> {
            Ok(())
        }
        fn merge_into(&self, _: &str, _: &str) -> Result<()> {
            Ok(())
        }
        fn resolve_change_id(&self, _: &str) -> Result<Vec<String>> {
            Ok(vec![])
        }
        fn is_conflicted(&self, _: &str) -> Result<bool> {
            Ok(false)
        }
        fn git_root(&self) -> Result<PathBuf> {
            Ok(PathBuf::from("/tmp/repo/.git"))
        }
        fn git_fetch_ref(
            &self,
            _: &Path,
            remote: &str,
            src_ref: &str,
            dst_ref: &str,
        ) -> Result<()> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("git_fetch_ref:{remote}:{src_ref}:{dst_ref}"));
            Ok(())
        }
        fn git_delete_ref(&self, _: &Path, ref_name: &str) -> Result<()> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("git_delete_ref:{ref_name}"));
            if self.fail_delete_ref {
                anyhow::bail!("simulated delete failure");
            }
            Ok(())
        }
        fn git_update_ref(&self, _: &Path, ref_name: &str, commit_id: &str) -> Result<()> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("git_update_ref:{ref_name}:{commit_id}"));
            Ok(())
        }
        fn git_import(&self) -> Result<()> {
            self.calls.lock().unwrap().push("git_import".to_string());
            Ok(())
        }
        fn resolve_revision(&self, revset: &str) -> Result<Option<String>> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("resolve_revision:{revset}"));
            Ok(Some(self.imported_commit.clone()))
        }
        fn create_bookmark(&self, name: &str, revset: &str) -> Result<()> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("create_bookmark:{name}:{revset}"));
            Ok(())
        }
        fn track_bookmark(&self, name: &str, remote: &str) -> Result<()> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("track_bookmark:{name}:{remote}"));
            Ok(())
        }
        fn new_working_copy(&self, revset: &str) -> Result<()> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("new_working_copy:{revset}"));
            Ok(())
        }
    }

    fn run_github_stub_with_opts(
        path: &str,
        body: &str,
        opts: CheckoutOptions<'_>,
        imported_commit: &str,
    ) -> (Result<()>, Vec<String>) {
        let server = StubServer::start(vec![route("GET", path, 200, body)]);
        let forge = GitHubForge::new(ForgeClient::new(
            server.base_url(),
            "tok".to_string(),
            AuthScheme::Bearer,
            PaginationStyle::LinkHeader,
        ));
        let jj = RecordingStubJj::new(imported_commit);
        let repo_info = RepoInfo {
            owner: "o".to_string(),
            repo: "r".to_string(),
        };
        let res = run_with_forge(
            &jj,
            &forge,
            &RemoteTarget {
                forge_kind: ForgeKind::GitHub,
                remote_name: "origin",
                remote_host: Some("github.com"),
                repo_info: &repo_info,
            },
            opts,
        );
        (res, jj.log())
    }

    fn run_github_stub(
        path: &str,
        body: &str,
        pr_input: &str,
        imported_commit: &str,
    ) -> (Result<()>, Vec<String>) {
        run_github_stub_with_opts(
            path,
            body,
            CheckoutOptions {
                pr_input,
                bookmark_override: None,
                dry_run: false,
            },
            imported_commit,
        )
    }

    #[test]
    fn open_same_repo_override_and_fallback_stay_local_without_remote_tracking() {
        // 1. Open same-repo PR with --bookmark override creates local bookmark without touching
        //    refs/remotes/origin/review or calling track_bookmark.
        let same_body = r#"{"number":42,"html_url":"https://github.com/o/r/pull/42","title":"Feat",
            "state":"open","merged_at":null,"node_id":"PR_42",
            "base":{"ref":"main","repo":{"id":10}},"head":{"ref":"feat","label":"o:feat","sha":"abc1234567","repo":{"id":10}}}"#;
        let (res, log) = run_github_stub_with_opts(
            "/repos/o/r/pulls/42",
            same_body,
            CheckoutOptions {
                pr_input: "42",
                bookmark_override: Some("review"),
                dry_run: false,
            },
            "abc1234567",
        );
        res.unwrap();
        assert!(
            log.contains(&r#"create_bookmark:review:"abc1234567""#.to_string())
                && !log
                    .iter()
                    .any(|c| c.starts_with("git_update_ref") || c.starts_with("track_bookmark")),
            "override on open same-repo PR must stay local: {log:?}"
        );

        // 2. Open same-repo PR whose head branch equals default_branch ("main") falls back to
        //    local pr-46 without touching refs/remotes/origin/main or tracking.
        let same_main = r#"{"number":46,"html_url":"https://github.com/o/r/pull/46","title":"Main",
            "state":"open","merged_at":null,"node_id":"PR_46",
            "base":{"ref":"main","repo":{"id":10}},"head":{"ref":"main","label":"o:main","sha":"abc1234567","repo":{"id":10}}}"#;
        let (res, log) = run_github_stub("/repos/o/r/pulls/46", same_main, "46", "abc1234567");
        res.unwrap();
        assert!(
            log.contains(&r#"create_bookmark:pr-46:"abc1234567""#.to_string())
                && !log
                    .iter()
                    .any(|c| c.starts_with("git_update_ref") || c.starts_with("track_bookmark")),
            "open same-repo PR named main must fall back to local pr-46: {log:?}"
        );

        // 3. Open same-repo PR with invalid head branch name falls back to local pr-47 without
        //    remote tracking.
        let same_invalid = r#"{"number":47,"html_url":"https://github.com/o/r/pull/47","title":"Invalid ref",
            "state":"open","merged_at":null,"node_id":"PR_47",
            "base":{"ref":"main","repo":{"id":10}},"head":{"ref":"refs/pull/47/head","label":"o:refs/pull/47/head","sha":"abc1234567","repo":{"id":10}}}"#;
        let (res, log) = run_github_stub("/repos/o/r/pulls/47", same_invalid, "47", "abc1234567");
        res.unwrap();
        assert!(
            log.contains(&r#"create_bookmark:pr-47:"abc1234567""#.to_string())
                && !log
                    .iter()
                    .any(|c| c.starts_with("git_update_ref") || c.starts_with("track_bookmark")),
            "open same-repo PR with invalid head ref must fall back to local pr-47: {log:?}"
        );
    }

    #[test]
    fn github_same_repo_and_fork_follow_expected_git_and_jj_steps() {
        let same_body = r#"{"number":42,"html_url":"https://github.com/o/r/pull/42","title":"Feat",
            "state":"open","merged_at":null,"node_id":"PR_42",
            "base":{"ref":"main","repo":{"id":10}},"head":{"ref":"feat","label":"o:feat","sha":"abc1234567","repo":{"id":10}}}"#;
        let (res, log) = run_github_stub("/repos/o/r/pulls/42", same_body, "42", "abc1234567");
        res.unwrap();
        let pid = std::process::id();
        assert_eq!(
            log,
            vec![
                format!(
                    "git_fetch_ref:origin:refs/pull/42/head:refs/remotes/jjpr-checkout/tmp-42-{pid}"
                ),
                "git_import".to_string(),
                format!(
                    r#"resolve_revision:remote_bookmarks(exact:"tmp-42-{pid}", exact:"jjpr-checkout")"#
                ),
                "git_update_ref:refs/remotes/origin/feat:abc1234567".to_string(),
                format!("git_delete_ref:refs/remotes/jjpr-checkout/tmp-42-{pid}"),
                "git_import".to_string(),
                "track_bookmark:feat:origin".to_string(),
                r#"new_working_copy:"feat""#.to_string(),
            ]
        );

        let fork_body = r#"{"number":43,"html_url":"https://github.com/o/r/pull/43","title":"Fork",
            "state":"open","merged_at":null,"node_id":"PR_43",
            "base":{"ref":"main","repo":{"id":10}},"head":{"ref":"patch","label":"forker:patch","sha":"def5678901","repo":{"id":99}}}"#;
        let (res, log) = run_github_stub("/repos/o/r/pulls/43", fork_body, "43", "def5678901");
        res.unwrap();
        let temp_name = format!("tmp-43-{pid}");
        assert_eq!(
            log,
            vec![
                format!(
                    "git_fetch_ref:origin:refs/pull/43/head:refs/remotes/jjpr-checkout/{temp_name}"
                ),
                "git_import".to_string(),
                format!(
                    r#"resolve_revision:remote_bookmarks(exact:"{temp_name}", exact:"jjpr-checkout")"#
                ),
                r#"create_bookmark:pr-43:"def5678901""#.to_string(),
                format!("git_delete_ref:refs/remotes/jjpr-checkout/{temp_name}"),
                "git_import".to_string(),
                r#"new_working_copy:"pr-43""#.to_string(),
            ]
        );
    }

    #[test]
    fn missing_and_mismatched_head_sha_are_refused_before_bookmark_or_wc_changes() {
        for bad_sha in ["", "abcdef", "abc123g", "abc1234;rm"] {
            let body = format!(
                r#"{{"number":42,"html_url":"https://github.com/o/r/pull/42","title":"Bad SHA",
                "state":"open","merged_at":null,"node_id":"PR_42",
                "base":{{"ref":"main","repo":{{"id":10}}}},"head":{{"ref":"feat","label":"o:feat","sha":"{bad_sha}","repo":{{"id":10}}}}}}"#
            );
            let (res, log) = run_github_stub("/repos/o/r/pulls/42", &body, "42", "abc1234567");
            let err = res.unwrap_err();
            assert!(
                err.to_string().contains("head commit SHA"),
                "bad sha {bad_sha:?}: {err}"
            );
            assert!(
                log.is_empty(),
                "must refuse bad sha {bad_sha:?} before fetch: {log:?}"
            );
        }

        // Exact 7-char hex boundary is accepted.
        let min_valid_sha = r#"{"number":42,"html_url":"https://github.com/o/r/pull/42","title":"7-char SHA",
            "state":"open","merged_at":null,"node_id":"PR_42",
            "base":{"ref":"main","repo":{"id":10}},"head":{"ref":"feat","label":"o:feat","sha":"abcdef0","repo":{"id":10}}}"#;
        let (res, _log) =
            run_github_stub("/repos/o/r/pulls/42", min_valid_sha, "42", "abcdef012345");
        res.unwrap();

        let same_body = r#"{"number":42,"html_url":"https://github.com/o/r/pull/42","title":"Mismatch",
            "state":"open","merged_at":null,"node_id":"PR_42",
            "base":{"ref":"main","repo":{"id":10}},"head":{"ref":"feat","label":"o:feat","sha":"abc1234567","repo":{"id":10}}}"#;
        let (res, log) = run_github_stub("/repos/o/r/pulls/42", same_body, "42", "deadbeef1234");
        let err = res.unwrap_err();
        assert!(err.to_string().contains("abc1234567"), "{err}");
        assert!(
            !log.iter().any(|c| c.starts_with("git_update_ref")
                || c.starts_with("track_bookmark")
                || c.starts_with("new_working_copy")),
            "must not update remote ref, track, or move wc on SHA mismatch: {log:?}"
        );
        assert!(
            log.iter().any(|c| c.starts_with("git_delete_ref")),
            "must clean up temp ref on SHA mismatch: {log:?}"
        );

        let fork_body = r#"{"number":43,"html_url":"https://github.com/o/r/pull/43","title":"Fork mismatch",
            "state":"open","merged_at":null,"node_id":"PR_43",
            "base":{"ref":"main","repo":{"id":10}},"head":{"ref":"patch","label":"forker:patch","sha":"abc1234567","repo":{"id":99}}}"#;
        let (res, log) = run_github_stub("/repos/o/r/pulls/43", fork_body, "43", "deadbeef1234");
        let err = res.unwrap_err();
        assert!(err.to_string().contains("abc1234567"), "{err}");
        assert!(
            !log.iter()
                .any(|c| c.starts_with("create_bookmark") || c.starts_with("new_working_copy")),
            "must not create bookmark or move wc on SHA mismatch: {log:?}"
        );
        assert!(
            log.iter().any(|c| c.starts_with("git_delete_ref")),
            "must clean up temp ref on SHA mismatch: {log:?}"
        );
    }

    #[test]
    fn deleted_forks_on_github_check_out_as_pr_number_while_missing_target_id_refuses() {
        let gh_deleted_fork = r#"{"number":44,"html_url":"https://github.com/o/r/pull/44","title":"Deleted fork",
            "state":"closed","merged_at":"2026-01-01T00:00:00Z","node_id":"PR_44",
            "base":{"ref":"main","repo":{"id":10}},"head":{"ref":"feat","label":"forker:feat","sha":"abc1234567","repo":null}}"#;
        let (res, log) =
            run_github_stub("/repos/o/r/pulls/44", gh_deleted_fork, "44", "abc1234567");
        res.unwrap();
        assert!(
            log.contains(&r#"create_bookmark:pr-44:"abc1234567""#.to_string())
                && !log.iter().any(|c| c.starts_with("track_bookmark")),
            "deleted fork must use local pr-44 without remote tracking: {log:?}"
        );

        let gh_empty_label = r#"{"number":45,"html_url":"https://github.com/o/r/pull/45","title":"Empty label",
            "state":"open","merged_at":null,"node_id":"PR_45",
            "base":{"ref":"main"},"head":{"ref":"feat","label":"","sha":"abc1234567"}}"#;
        let (res, log) = run_github_stub("/repos/o/r/pulls/45", gh_empty_label, "45", "abc1234567");
        let err = res.unwrap_err();
        assert!(
            log.is_empty(),
            "missing base repo ID must refuse before fetch ({err}): {log:?}"
        );
    }

    #[test]
    fn gitlab_and_forgejo_deleted_forks_check_out_safely_as_pr_number() {
        let pid = std::process::id();
        let gl_null_source = r#"{"iid":16,"web_url":"https://gitlab.com/o/r/-/merge_requests/16",
            "title":"Deleted fork MR","state":"merged","target_branch":"main","source_branch":"patch",
            "sha":"deadbeef1234","source_project_id":null,"target_project_id":10}"#;
        let server = StubServer::start(vec![route(
            "GET",
            "/projects/o%2Fr/merge_requests/16",
            200,
            gl_null_source,
        )]);
        let forge = GitLabForge::new(ForgeClient::new(
            server.base_url(),
            "tok".to_string(),
            AuthScheme::Bearer,
            PaginationStyle::LinkHeader,
        ));
        let jj = RecordingStubJj::new("deadbeef1234");
        let repo_info = RepoInfo {
            owner: "o".to_string(),
            repo: "r".to_string(),
        };
        run_with_forge(
            &jj,
            &forge,
            &RemoteTarget {
                forge_kind: ForgeKind::GitLab,
                remote_name: "origin",
                remote_host: Some("gitlab.com"),
                repo_info: &repo_info,
            },
            CheckoutOptions {
                pr_input: "16",
                bookmark_override: None,
                dry_run: false,
            },
        )
        .unwrap();
        assert!(
            jj.log()
                .contains(&r#"create_bookmark:pr-16:"deadbeef1234""#.to_string())
                && !jj.log().iter().any(|c| c.starts_with("track_bookmark")),
            "GitLab deleted fork must use local pr-16: {:?}",
            jj.log()
        );

        let fj_deleted_fork = r#"{"number":17,"html_url":"https://codeberg.org/o/r/pulls/17",
            "title":"Deleted Forgejo fork","state":"closed","merged":true,
            "base":{"ref":"main","repo_id":10,"repo":{"id":10}},
            "head":{"ref":"feat","label":"feat","sha":"cafebabe1234","repo_id":99,"repo":null}}"#;
        let server = StubServer::start(vec![route(
            "GET",
            "/repos/o/r/pulls/17",
            200,
            fj_deleted_fork,
        )]);
        let forge = ForgejoForge::new(ForgeClient::new(
            server.base_url(),
            "tok".to_string(),
            AuthScheme::Token,
            PaginationStyle::PageNumber { limit: 50 },
        ));
        let jj = RecordingStubJj::new("cafebabe1234");
        let repo_info = RepoInfo {
            owner: "o".to_string(),
            repo: "r".to_string(),
        };
        run_with_forge(
            &jj,
            &forge,
            &RemoteTarget {
                forge_kind: ForgeKind::Forgejo,
                remote_name: "origin",
                remote_host: Some("codeberg.org"),
                repo_info: &repo_info,
            },
            CheckoutOptions {
                pr_input: "17",
                bookmark_override: None,
                dry_run: false,
            },
        )
        .unwrap();
        assert!(
            jj.log().contains(&format!(
                "git_fetch_ref:origin:refs/pull/17/head:refs/remotes/jjpr-checkout/tmp-17-{pid}"
            )) && jj
                .log()
                .contains(&r#"create_bookmark:pr-17:"cafebabe1234""#.to_string()),
            "Forgejo deleted fork must use local pr-17: {:?}",
            jj.log()
        );
    }

    #[test]
    fn sanitize_terminal_text_strips_control_chars_and_preserves_normal_text() {
        assert_eq!(sanitize_terminal_text("Fix #42: auth"), "Fix #42: auth");
        assert_eq!(
            sanitize_terminal_text("bad\x1b[31mtitle\r\n\x07"),
            "bad[31mtitle"
        );
    }

    #[test]
    fn write_dry_run_and_summary_format_tracked_local_and_url_lines() {
        use crate::forge::types::PullRequestRef;
        let mut pr = PullRequest {
            number: 42,
            html_url: "https://github.com/o/r/pull/42".to_string(),
            title: "Fix\x1b[31m auth".to_string(),
            body: None,
            base: PullRequestRef {
                ref_name: "main".to_string(),
                label: "o:main".to_string(),
                sha: String::new(),
                repo_id: Some(10),
            },
            head: PullRequestRef {
                ref_name: "feat".to_string(),
                label: "o:feat".to_string(),
                sha: "abc1234567".to_string(),
                repo_id: Some(10),
            },
            draft: false,
            node_id: String::new(),
            merged_at: None,
            requested_reviewers: vec![],
            author: String::new(),
            stack: None,
        };
        let choice = BookmarkChoice {
            name: "feat".to_string(),
            action: BookmarkAction::Create,
            track_remote: true,
        };

        let mut buf = Vec::new();
        write_dry_run(
            &mut buf,
            ForgeKind::GitHub,
            &pr,
            "origin",
            "refs/pull/42/head",
            &choice,
            true,
        )
        .unwrap();
        let out = String::from_utf8(buf).unwrap();
        assert!(
            out.contains("Would check out PR (#42): Fix[31m auth"),
            "{out}"
        );
        assert!(
            out.contains("Would fetch refs/pull/42/head from 'origin'"),
            "{out}"
        );
        assert!(
            out.contains("Would set bookmark 'feat' tracking branch 'feat' on remote 'origin'"),
            "{out}"
        );
        assert!(
            out.contains("Would switch working copy to a new change on 'feat'"),
            "{out}"
        );

        let mut buf = Vec::new();
        write_dry_run(
            &mut buf,
            ForgeKind::GitHub,
            &pr,
            "origin",
            "refs/pull/42/head",
            &choice,
            false,
        )
        .unwrap();
        let out = String::from_utf8(buf).unwrap();
        assert!(out.contains("Would set local bookmark 'feat'"), "{out}");

        let mut buf = Vec::new();
        write_summary(&mut buf, ForgeKind::GitHub, &pr, "feat", true, "origin").unwrap();
        let out = String::from_utf8(buf).unwrap();
        assert!(
            out.contains("Checked out PR #42 at bookmark 'feat' (tracking on 'origin')"),
            "{out}"
        );
        assert!(out.contains("https://github.com/o/r/pull/42"), "{out}");

        pr.html_url.clear();
        let mut buf = Vec::new();
        write_summary(&mut buf, ForgeKind::GitHub, &pr, "pr-42", false, "origin").unwrap();
        let out = String::from_utf8(buf).unwrap();
        assert_eq!(out, "Checked out PR #42 at bookmark 'pr-42'\n");
    }

    #[test]
    fn cleanup_error_is_propagated_not_swallowed_by_drop() {
        let fork_body = r#"{"number":43,"html_url":"https://github.com/o/r/pull/43","title":"Fork",
            "state":"open","merged_at":null,"node_id":"PR_43",
            "base":{"ref":"main","repo":{"id":10}},"head":{"ref":"patch","label":"forker:patch","sha":"def5678901","repo":{"id":99}}}"#;
        let server = StubServer::start(vec![route("GET", "/repos/o/r/pulls/43", 200, fork_body)]);
        let forge = GitHubForge::new(ForgeClient::new(
            server.base_url(),
            "tok".to_string(),
            AuthScheme::Bearer,
            PaginationStyle::LinkHeader,
        ));
        let mut jj = RecordingStubJj::new("def5678901");
        jj.fail_delete_ref = true;
        let repo_info = RepoInfo {
            owner: "o".to_string(),
            repo: "r".to_string(),
        };
        let err = run_with_forge(
            &jj,
            &forge,
            &RemoteTarget {
                forge_kind: ForgeKind::GitHub,
                remote_name: "origin",
                remote_host: Some("github.com"),
                repo_info: &repo_info,
            },
            CheckoutOptions {
                pr_input: "43",
                bookmark_override: None,
                dry_run: false,
            },
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("simulated delete failure"),
            "{err}"
        );
    }
}
