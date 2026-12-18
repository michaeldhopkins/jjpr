pub mod backoff;
pub mod comment;
pub mod forgejo;
pub mod github;
pub mod gitlab;
mod gitlab_parse;
pub mod http;
pub mod merged;
mod pr_ops;
pub mod remote;
pub mod stack;
pub mod status;
#[cfg(test)]
pub(crate) mod test_server;
pub mod token;
pub mod types;

pub use forgejo::ForgejoForge;
pub use github::GitHubForge;
pub use gitlab::GitLabForge;
pub use http::{AuthScheme, ForgeClient, PaginationStyle};
pub use types::*;

use std::collections::HashMap;

use anyhow::Result;
use serde::Deserialize;

/// Which forge a remote points to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ForgeKind {
    GitHub,
    GitLab,
    Forgejo,
}

impl std::fmt::Display for ForgeKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::GitHub => write!(f, "GitHub"),
            Self::GitLab => write!(f, "GitLab"),
            Self::Forgejo => write!(f, "Forgejo"),
        }
    }
}

impl ForgeKind {
    /// "pull request" or "merge request"
    pub fn request_noun(&self) -> &'static str {
        match self {
            Self::GitHub | Self::Forgejo => "pull request",
            Self::GitLab => "merge request",
        }
    }

    /// "PR" or "MR"
    pub fn request_abbreviation(&self) -> &'static str {
        match self {
            Self::GitHub | Self::Forgejo => "PR",
            Self::GitLab => "MR",
        }
    }

    /// "#5" or "!5"
    pub fn format_ref(&self, number: u64) -> String {
        match self {
            Self::GitHub | Self::Forgejo => format!("#{number}"),
            Self::GitLab => format!("!{number}"),
        }
    }

    /// CLI name for help messages
    pub fn cli_name(&self) -> &'static str {
        match self {
            Self::GitHub => "gh",
            Self::GitLab => "glab",
            Self::Forgejo => "tea",
        }
    }

    /// Token environment variable name
    pub fn token_env_var(&self) -> &'static str {
        match self {
            Self::GitHub => "GITHUB_TOKEN",
            Self::GitLab => "GITLAB_TOKEN",
            Self::Forgejo => "FORGEJO_TOKEN",
        }
    }
}

/// Build a map of branch name → PR, filtering out PRs from forks.
///
/// Fork detection: GitHub/Forgejo use "owner:branch" labels for fork PRs.
/// Same-repo PRs have either "owner:branch" (matching our owner), just the branch
/// name (Codeberg), or an empty label (GitLab). We filter out only PRs whose label
/// contains ":" with a *different* owner prefix.
pub fn build_pr_map(prs: Vec<PullRequest>, owner: &str) -> HashMap<String, PullRequest> {
    let owner_prefix = format!("{owner}:");
    prs.into_iter()
        .filter(|pr| match (pr.head.repo_id, pr.base.repo_id) {
            (Some(h), Some(b)) => h > 0 && h == b,
            _ => {
                pr.head.label.is_empty()
                    || !pr.head.label.contains(':')
                    || pr.head.label.starts_with(&owner_prefix)
            }
        })
        .map(|pr| (pr.head.ref_name.clone(), pr))
        .collect()
}

/// How many standing approvals a head-advancing push would dismiss.
///
/// `Some(n)` when a PR targeting `base_branch` resets approvals on push (the
/// forge's dismiss-stale rule) AND PR `pr_number` currently has `n > 0`
/// approvals; `None` when the base doesn't dismiss, can't be determined, or
/// there is no approval to lose. A tool force-push lands a fresh SHA with no
/// re-association, so the approval goes stale and is dismissed — see
/// `notes/forges/github-native-stacks.md`.
///
/// Read the answer *before* pushing: the push itself is what dismisses the
/// approvals, so a read afterward would already show them gone. `base_cache`
/// dedupes the per-base lookup across a stack, and the reviews call is skipped
/// entirely when the base won't dismiss — so the common (no-dismiss) case costs
/// at most one detection call per distinct base.
pub fn approvals_dismissed_by_push(
    forge: &dyn Forge,
    owner: &str,
    repo: &str,
    base_branch: &str,
    pr_number: u64,
    base_cache: &mut HashMap<String, Option<bool>>,
) -> Option<u32> {
    let dismisses = base_cache
        .entry(base_branch.to_string())
        .or_insert_with(|| {
            forge
                .base_dismisses_stale_approvals(owner, repo, base_branch)
                .ok()
                .flatten()
        });
    if *dismisses != Some(true) {
        return None;
    }
    let approved = forge
        .get_pr_reviews(owner, repo, pr_number)
        .ok()?
        .approved_count;
    (approved > 0).then_some(approved)
}

/// Verified emails from a GitHub/Forgejo `/user/emails` array
/// (`[{"email": …, "verified": true}, …]`). Unverified entries are dropped —
/// an unverified email isn't a trustworthy identity signal.
pub(crate) fn parse_verified_emails(value: &serde_json::Value) -> Vec<String> {
    value
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter(|e| e["verified"].as_bool().unwrap_or(false))
                .filter_map(|e| e["email"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Trait abstracting forge operations (GitHub, GitLab, Forgejo) for testability.
pub trait Forge: Send + Sync {
    fn list_open_prs(&self, owner: &str, repo: &str) -> Result<Vec<PullRequest>>;

    fn create_pr(
        &self,
        owner: &str,
        repo: &str,
        title: &str,
        body: &str,
        head: &str,
        base: &str,
        draft: bool,
    ) -> Result<PullRequest>;

    fn update_pr_base(&self, owner: &str, repo: &str, number: u64, base: &str) -> Result<()>;

    fn request_reviewers(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
        reviewers: &[String],
    ) -> Result<()>;

    fn list_comments(&self, owner: &str, repo: &str, number: u64) -> Result<Vec<IssueComment>>;

    fn create_comment(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
        body: &str,
    ) -> Result<IssueComment>;

    fn update_comment(&self, owner: &str, repo: &str, comment_id: u64, body: &str) -> Result<()>;

    /// Remove a comment jjpr wrote. Used when a PR leaves its stack and the
    /// navigation comment would otherwise describe a stack of one.
    fn delete_comment(&self, owner: &str, repo: &str, comment_id: u64) -> Result<()>;

    fn update_pr_body(&self, owner: &str, repo: &str, number: u64, body: &str) -> Result<()>;

    fn mark_pr_ready(&self, owner: &str, repo: &str, number: u64) -> Result<()>;

    fn get_authenticated_user(&self) -> Result<String>;

    /// The authenticated account's verified email addresses. Best-effort: a
    /// token without the email scope, or a forge that doesn't expose this,
    /// returns an empty list rather than failing a command. Used to recognize
    /// your own commits authored under a different email (another machine).
    /// Defaults to empty so stubs and unsupported forges need no override.
    fn get_authenticated_emails(&self) -> Result<Vec<String>> {
        Ok(vec![])
    }

    fn find_merged_pr(&self, owner: &str, repo: &str, head: &str) -> Result<Option<PullRequest>>;

    /// The most recently updated merged PRs, one page of them, newest first.
    /// Submit matches their head commits against the commits below a stack to
    /// find a merged base whose bookmark is already gone (see [`merged`]).
    /// Defaults to none, so stubs need no override.
    fn list_recently_merged_prs(&self, _owner: &str, _repo: &str) -> Result<Vec<PullRequest>> {
        Ok(vec![])
    }

    fn merge_pr(&self, owner: &str, repo: &str, number: u64, method: MergeMethod) -> Result<()>;

    fn get_pr_checks_status(&self, owner: &str, repo: &str, head_ref: &str)
    -> Result<ChecksStatus>;

    fn get_pr_reviews(&self, owner: &str, repo: &str, number: u64) -> Result<ReviewSummary>;

    fn get_pr_mergeability(&self, owner: &str, repo: &str, number: u64) -> Result<PrMergeability>;

    fn get_pr_state(&self, owner: &str, repo: &str, number: u64) -> Result<PrState>;

    /// Read one native pull-request stack by number, if the forge has them.
    ///
    /// Take the number from `PullRequest::stack`, which every PR payload
    /// already carries, so this is a single targeted request rather than a
    /// listing. Read-only: it never creates or mutates a stack. Defaults to
    /// `None` so GitLab, Forgejo and all stubs need no override.
    ///
    /// This exists because per-PR data cannot answer "what would merging this
    /// land". `PullRequest::stack` gives position and size but not the
    /// members, and a native stack can contain PRs jjpr does not track, so the
    /// authoritative member list has to come from the stack itself.
    ///
    /// `Ok(None)` means the stack is not visible. A `404` is **not** proof the
    /// feature is disabled: it is equally what a token that cannot see the repo
    /// gets, and the two are indistinguishable. That cost real time while
    /// establishing PAT support, where a `404` from a repo the token simply
    /// lacked access to read as "preview not enabled". Since public preview the
    /// endpoint answers on every repository, so a `404` now points at access
    /// far more often than at availability.
    fn get_stack(&self, _owner: &str, _repo: &str, _stack_number: u64) -> Result<Option<Stack>> {
        Ok(None)
    }

    /// Whether pushing new commits to a PR targeting `base_branch` dismisses that
    /// PR's standing approvals (GitHub "dismiss stale reviews", GitLab "reset
    /// approvals on push", Forgejo "dismiss stale approvals").
    ///
    /// `Ok(None)` means "couldn't determine" — the token lacks permission to read
    /// the setting, the forge doesn't expose it, or there's no such concept.
    /// Callers treat `None` as "don't warn". Best-effort: it must never fail a
    /// command, so a permission error (403/404) maps to `Ok(None)`, not `Err`.
    /// A separate on-demand call, not part of the hot status path — invoke it
    /// only when there's an approval actually at risk. Defaults to `None`.
    fn base_dismisses_stale_approvals(
        &self,
        _owner: &str,
        _repo: &str,
        _base_branch: &str,
    ) -> Result<Option<bool>> {
        Ok(None)
    }

    /// Fetch mergeability, checks, and reviews for many PRs at once.
    ///
    /// Answering a stack one PR at a time costs four serial round trips each,
    /// so a forge that can batch should. `prs` pairs each PR number with the
    /// head ref its checks hang off, since not every forge keys checks by number.
    ///
    /// Returning `None` means "no batch path here, ask per-PR instead" — it is
    /// the default, and it is also what a backend should return when its batch
    /// call fails for any reason. The per-PR path stays the reference
    /// implementation; batching is only ever an optimization over it, so a
    /// backend that cannot batch a given PR should omit it from the map rather
    /// than guess, and the caller will fill the gap.
    fn batch_pr_status(
        &self,
        _owner: &str,
        _repo: &str,
        _prs: &[(u64, String)],
    ) -> Option<HashMap<u64, PrStatusBundle>> {
        None
    }

    // --- For `jjpr undo`, which compares what jjpr wrote with what is there
    // now and puts back what it replaced. Stubs that never undo need none. ---

    /// One PR and whether it is open, closed or merged.
    fn get_pr(&self, _owner: &str, _repo: &str, _number: u64) -> Result<(PullRequest, PrState)> {
        anyhow::bail!("get_pr is not implemented here")
    }

    fn close_pr(&self, _owner: &str, _repo: &str, _number: u64) -> Result<()> {
        anyhow::bail!("close_pr is not implemented here")
    }

    fn reopen_pr(&self, _owner: &str, _repo: &str, _number: u64) -> Result<()> {
        anyhow::bail!("reopen_pr is not implemented here")
    }

    fn convert_to_draft(&self, _owner: &str, _repo: &str, _number: u64) -> Result<()> {
        anyhow::bail!("convert_to_draft is not implemented here")
    }

    /// Withdraw review requests. A reviewer no longer requested is not an error.
    fn remove_reviewers(&self, _o: &str, _r: &str, _number: u64, _who: &[String]) -> Result<()> {
        anyhow::bail!("remove_reviewers is not implemented here")
    }

    /// The commit a branch points at on the forge, `None` when there is no
    /// such branch.
    fn get_branch_head(&self, _owner: &str, _repo: &str, _branch: &str) -> Result<Option<String>> {
        anyhow::bail!("get_branch_head is not implemented here")
    }
}

/// Whether a PR state reads as open: `open` (GitHub, Forgejo) or `opened` (GitLab).
pub fn is_open(state: &PrState) -> bool {
    !state.merged && matches!(state.state.as_str(), "open" | "opened")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_verified_emails_keeps_only_verified() {
        let json = serde_json::json!([
            {"email": "primary@x.com", "verified": true, "primary": true},
            {"email": "unverified@x.com", "verified": false},
            {"email": "work@x.com", "verified": true}
        ]);
        assert_eq!(
            parse_verified_emails(&json),
            vec!["primary@x.com", "work@x.com"]
        );
    }

    #[test]
    fn parse_verified_emails_tolerates_non_array_and_missing_fields() {
        assert!(parse_verified_emails(&serde_json::json!(null)).is_empty());
        assert!(parse_verified_emails(&serde_json::json!({})).is_empty());
        // An entry missing `verified` is treated as unverified.
        let json = serde_json::json!([{"email": "x@x.com"}]);
        assert!(parse_verified_emails(&json).is_empty());
    }

    fn make_pr(ref_name: &str, label: &str) -> PullRequest {
        PullRequest {
            number: 1,
            html_url: String::new(),
            title: String::new(),
            body: None,
            base: PullRequestRef {
                ref_name: "main".to_string(),
                label: String::new(),
                sha: String::new(),
                repo_id: None,
            },
            head: PullRequestRef {
                ref_name: ref_name.to_string(),
                label: label.to_string(),
                sha: String::new(),
                repo_id: None,
            },
            draft: false,
            node_id: String::new(),
            merged_at: None,
            requested_reviewers: vec![],
            author: String::new(),
            stack: None,
        }
    }

    #[test]
    fn test_build_pr_map_filters_forks() {
        let prs = vec![
            make_pr("feature", "owner:feature"),
            make_pr("other", "someone-else:other"),
        ];
        let map = build_pr_map(prs, "owner");
        assert_eq!(map.len(), 1);
        assert!(map.contains_key("feature"));
    }

    #[test]
    fn test_build_pr_map_accepts_empty_label() {
        let prs = vec![make_pr("feature", "")];
        let map = build_pr_map(prs, "owner");
        assert_eq!(map.len(), 1);
    }

    #[test]
    fn test_build_pr_map_accepts_label_without_owner_prefix() {
        // Codeberg/Forgejo returns just the branch name as label
        let prs = vec![make_pr("feature", "feature")];
        let map = build_pr_map(prs, "owner");
        assert_eq!(map.len(), 1);
    }

    #[test]
    fn test_build_pr_map_empty_input() {
        let map = build_pr_map(vec![], "owner");
        assert!(map.is_empty());
    }

    #[test]
    fn test_forge_kind_vocabulary() {
        assert_eq!(ForgeKind::GitHub.request_abbreviation(), "PR");
        assert_eq!(ForgeKind::GitLab.request_abbreviation(), "MR");
        assert_eq!(ForgeKind::Forgejo.request_abbreviation(), "PR");

        assert_eq!(ForgeKind::GitHub.format_ref(5), "#5");
        assert_eq!(ForgeKind::GitLab.format_ref(5), "!5");
        assert_eq!(ForgeKind::Forgejo.format_ref(5), "#5");

        assert_eq!(ForgeKind::GitHub.request_noun(), "pull request");
        assert_eq!(ForgeKind::GitLab.request_noun(), "merge request");

        assert_eq!(ForgeKind::GitHub.to_string(), "GitHub");
        assert_eq!(ForgeKind::GitLab.to_string(), "GitLab");
        assert_eq!(ForgeKind::Forgejo.to_string(), "Forgejo");
        assert_eq!(ForgeKind::GitHub.cli_name(), "gh");
        assert_eq!(ForgeKind::GitLab.cli_name(), "glab");
        assert_eq!(ForgeKind::Forgejo.cli_name(), "tea");
        assert_eq!(ForgeKind::GitHub.token_env_var(), "GITHUB_TOKEN");
        assert_eq!(ForgeKind::GitLab.token_env_var(), "GITLAB_TOKEN");
        assert_eq!(ForgeKind::Forgejo.token_env_var(), "FORGEJO_TOKEN");
    }

    #[test]
    fn is_open_requires_unmerged_open_or_opened_state() {
        assert!(is_open(&PrState {
            merged: false,
            state: "open".to_string()
        }));
        assert!(is_open(&PrState {
            merged: false,
            state: "opened".to_string()
        }));
        assert!(!is_open(&PrState {
            merged: true,
            state: "open".to_string()
        }));
        assert!(!is_open(&PrState {
            merged: false,
            state: "closed".to_string()
        }));
    }

    struct StubMinimalForge {
        dismisses: Option<bool>,
        approved: u32,
        dismiss_calls: std::sync::Mutex<u32>,
    }

    impl Forge for StubMinimalForge {
        fn list_open_prs(&self, _o: &str, _r: &str) -> Result<Vec<PullRequest>> {
            Ok(vec![])
        }
        fn create_pr(
            &self,
            _o: &str,
            _r: &str,
            _t: &str,
            _b: &str,
            _h: &str,
            _ba: &str,
            _d: bool,
        ) -> Result<PullRequest> {
            anyhow::bail!("unimplemented")
        }
        fn update_pr_base(&self, _o: &str, _r: &str, _n: u64, _b: &str) -> Result<()> {
            Ok(())
        }
        fn request_reviewers(&self, _o: &str, _r: &str, _n: u64, _v: &[String]) -> Result<()> {
            Ok(())
        }
        fn list_comments(&self, _o: &str, _r: &str, _n: u64) -> Result<Vec<IssueComment>> {
            Ok(vec![])
        }
        fn create_comment(&self, _o: &str, _r: &str, _n: u64, _b: &str) -> Result<IssueComment> {
            anyhow::bail!("unimplemented")
        }
        fn update_comment(&self, _o: &str, _r: &str, _c: u64, _b: &str) -> Result<()> {
            Ok(())
        }
        fn delete_comment(&self, _o: &str, _r: &str, _c: u64) -> Result<()> {
            Ok(())
        }
        fn update_pr_body(&self, _o: &str, _r: &str, _n: u64, _b: &str) -> Result<()> {
            Ok(())
        }
        fn mark_pr_ready(&self, _o: &str, _r: &str, _n: u64) -> Result<()> {
            Ok(())
        }
        fn get_authenticated_user(&self) -> Result<String> {
            Ok(String::new())
        }
        fn find_merged_pr(&self, _o: &str, _r: &str, _h: &str) -> Result<Option<PullRequest>> {
            Ok(None)
        }
        fn merge_pr(&self, _o: &str, _r: &str, _n: u64, _m: MergeMethod) -> Result<()> {
            Ok(())
        }
        fn get_pr_checks_status(&self, _o: &str, _r: &str, _h: &str) -> Result<ChecksStatus> {
            Ok(ChecksStatus::None)
        }
        fn get_pr_reviews(&self, _o: &str, _r: &str, _n: u64) -> Result<ReviewSummary> {
            Ok(ReviewSummary {
                approved_count: self.approved,
                changes_requested: false,
            })
        }
        fn get_pr_mergeability(&self, _o: &str, _r: &str, _n: u64) -> Result<PrMergeability> {
            anyhow::bail!("unimplemented")
        }
        fn get_pr_state(&self, _o: &str, _r: &str, _n: u64) -> Result<PrState> {
            anyhow::bail!("unimplemented")
        }
        fn base_dismisses_stale_approvals(
            &self,
            _o: &str,
            _r: &str,
            _b: &str,
        ) -> Result<Option<bool>> {
            *self.dismiss_calls.lock().unwrap() += 1;
            Ok(self.dismisses)
        }
    }

    struct BareForge;

    impl Forge for BareForge {
        fn list_open_prs(&self, _o: &str, _r: &str) -> Result<Vec<PullRequest>> {
            Ok(vec![])
        }
        fn create_pr(
            &self,
            _o: &str,
            _r: &str,
            _t: &str,
            _b: &str,
            _h: &str,
            _ba: &str,
            _d: bool,
        ) -> Result<PullRequest> {
            anyhow::bail!("unimplemented")
        }
        fn update_pr_base(&self, _o: &str, _r: &str, _n: u64, _b: &str) -> Result<()> {
            Ok(())
        }
        fn request_reviewers(&self, _o: &str, _r: &str, _n: u64, _v: &[String]) -> Result<()> {
            Ok(())
        }
        fn list_comments(&self, _o: &str, _r: &str, _n: u64) -> Result<Vec<IssueComment>> {
            Ok(vec![])
        }
        fn create_comment(&self, _o: &str, _r: &str, _n: u64, _b: &str) -> Result<IssueComment> {
            anyhow::bail!("unimplemented")
        }
        fn update_comment(&self, _o: &str, _r: &str, _c: u64, _b: &str) -> Result<()> {
            Ok(())
        }
        fn delete_comment(&self, _o: &str, _r: &str, _c: u64) -> Result<()> {
            Ok(())
        }
        fn update_pr_body(&self, _o: &str, _r: &str, _n: u64, _b: &str) -> Result<()> {
            Ok(())
        }
        fn mark_pr_ready(&self, _o: &str, _r: &str, _n: u64) -> Result<()> {
            Ok(())
        }
        fn get_authenticated_user(&self) -> Result<String> {
            Ok(String::new())
        }
        fn find_merged_pr(&self, _o: &str, _r: &str, _h: &str) -> Result<Option<PullRequest>> {
            Ok(None)
        }
        fn merge_pr(&self, _o: &str, _r: &str, _n: u64, _m: MergeMethod) -> Result<()> {
            Ok(())
        }
        fn get_pr_checks_status(&self, _o: &str, _r: &str, _h: &str) -> Result<ChecksStatus> {
            Ok(ChecksStatus::None)
        }
        fn get_pr_reviews(&self, _o: &str, _r: &str, _n: u64) -> Result<ReviewSummary> {
            anyhow::bail!("unimplemented")
        }
        fn get_pr_mergeability(&self, _o: &str, _r: &str, _n: u64) -> Result<PrMergeability> {
            anyhow::bail!("unimplemented")
        }
        fn get_pr_state(&self, _o: &str, _r: &str, _n: u64) -> Result<PrState> {
            anyhow::bail!("unimplemented")
        }
    }

    #[test]
    fn approvals_dismissed_by_push_checks_base_and_approval_count() {
        let mut cache = HashMap::new();
        let f_yes_two = StubMinimalForge {
            dismisses: Some(true),
            approved: 2,
            dismiss_calls: std::sync::Mutex::new(0),
        };
        assert_eq!(
            approvals_dismissed_by_push(&f_yes_two, "o", "r", "main", 1, &mut cache),
            Some(2)
        );
        assert_eq!(
            approvals_dismissed_by_push(&f_yes_two, "o", "r", "main", 2, &mut cache),
            Some(2)
        );
        assert_eq!(*f_yes_two.dismiss_calls.lock().unwrap(), 1);

        let f_yes_zero = StubMinimalForge {
            dismisses: Some(true),
            approved: 0,
            dismiss_calls: std::sync::Mutex::new(0),
        };
        assert_eq!(
            approvals_dismissed_by_push(&f_yes_zero, "o", "r", "other", 1, &mut cache),
            None
        );

        let f_no = StubMinimalForge {
            dismisses: Some(false),
            approved: 3,
            dismiss_calls: std::sync::Mutex::new(0),
        };
        assert_eq!(
            approvals_dismissed_by_push(&f_no, "o", "r", "dev", 1, &mut cache),
            None
        );
    }

    #[test]
    fn forge_trait_defaults_return_empty_none_or_err() {
        let f = BareForge;
        assert!(f.get_authenticated_emails().unwrap().is_empty());
        assert!(f.list_recently_merged_prs("o", "r").unwrap().is_empty());
        assert!(f.get_stack("o", "r", 1).unwrap().is_none());
        assert_eq!(
            f.base_dismisses_stale_approvals("o", "r", "m").unwrap(),
            None
        );
        assert!(f.batch_pr_status("o", "r", &[]).is_none());
        assert!(f.get_pr("o", "r", 1).is_err());
        assert!(f.close_pr("o", "r", 1).is_err());
        assert!(f.reopen_pr("o", "r", 1).is_err());
        assert!(f.convert_to_draft("o", "r", 1).is_err());
        assert!(f.remove_reviewers("o", "r", 1, &[]).is_err());
        assert!(f.get_branch_head("o", "r", "b").is_err());
    }

    #[test]
    fn build_pr_map_filters_by_positive_matching_repo_ids() {
        let make =
            |branch: &str, head_id: Option<u64>, base_id: Option<u64>, label: &str| PullRequest {
                number: 1,
                html_url: String::new(),
                title: String::new(),
                body: None,
                base: PullRequestRef {
                    ref_name: "main".to_string(),
                    label: "o:main".to_string(),
                    sha: String::new(),
                    repo_id: base_id,
                },
                head: PullRequestRef {
                    ref_name: branch.to_string(),
                    label: label.to_string(),
                    sha: String::new(),
                    repo_id: head_id,
                },
                draft: false,
                node_id: String::new(),
                merged_at: None,
                requested_reviewers: vec![],
                author: String::new(),
                stack: None,
            };
        let prs = vec![
            // Same positive repo_id: included even with mismatched label.
            make("same", Some(10), Some(10), "other:same"),
            // Different positive repo_ids: excluded even with empty label.
            make("fork", Some(99), Some(10), ""),
            // Zero repo_ids: excluded even when equal and empty label.
            make("zero", Some(0), Some(0), ""),
        ];
        let map = build_pr_map(prs, "o");
        assert!(map.contains_key("same"));
        assert!(!map.contains_key("fork"));
        assert!(!map.contains_key("zero"));
    }
}
