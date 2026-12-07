use anyhow::{Context, Result};

use super::http::ForgeClient;
use super::types::{
    ChecksStatus, IssueComment, MergeMethod, PrMergeability, PrState, PullRequest, ReviewSummary,
};
use super::{Forge, pr_ops};

/// Forgejo/Codeberg implementation using direct HTTP via `ForgeClient`.
pub struct ForgejoForge {
    client: ForgeClient,
}

impl ForgejoForge {
    pub fn new(client: ForgeClient) -> Self {
        Self { client }
    }
}

/// Parse the Forgejo combined commit status into a `ChecksStatus`.
fn parse_combined_status(combined: &serde_json::Value) -> ChecksStatus {
    let statuses = combined["statuses"]
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or_default();

    if statuses.is_empty() {
        return ChecksStatus::None;
    }

    let mut has_pending = false;
    let mut has_failure = false;

    for s in statuses {
        match s["status"].as_str() {
            Some("success") => {}
            Some("error") | Some("failure") => has_failure = true,
            Some("warning") => {}
            // Covers "pending" and any unknown status.
            _ => has_pending = true,
        }
    }

    if has_failure {
        ChecksStatus::Fail
    } else if has_pending {
        ChecksStatus::Pending
    } else {
        ChecksStatus::Pass
    }
}

/// Parse Forgejo review objects into a `ReviewSummary`.
fn parse_reviews(items: &[serde_json::Value]) -> ReviewSummary {
    let mut latest: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for review in items {
        let user = review["user"]["login"].as_str().unwrap_or_default();
        let state = review["state"].as_str().unwrap_or_default();
        if !user.is_empty() && matches!(state, "APPROVED" | "REQUEST_CHANGES" | "REJECTED") {
            latest.insert(user.to_string(), state.to_string());
        }
    }

    let approved_count = latest.values().filter(|s| *s == "APPROVED").count() as u32;
    let changes_requested = latest
        .values()
        .any(|s| s == "REQUEST_CHANGES" || s == "REJECTED");

    ReviewSummary {
        approved_count,
        changes_requested,
    }
}

/// Parse a Forgejo PR JSON object into a `PrMergeability`.
fn parse_mergeability(pr: &serde_json::Value) -> PrMergeability {
    let mergeable = pr["mergeable"].as_bool();

    PrMergeability {
        mergeable,
        mergeable_state: if mergeable == Some(true) {
            "clean".to_string()
        } else if mergeable == Some(false) {
            "dirty".to_string()
        } else {
            "unknown".to_string()
        },
    }
}

impl Forge for ForgejoForge {
    fn list_open_prs(&self, owner: &str, repo: &str) -> Result<Vec<PullRequest>> {
        let path = format!("repos/{owner}/{repo}/pulls?state=open");
        let items = self.client.get_paginated(&path)?;
        serde_json::from_value(serde_json::Value::Array(items))
            .context("failed to parse PR list response")
    }

    fn create_pr(
        &self,
        owner: &str,
        repo: &str,
        title: &str,
        body: &str,
        head: &str,
        base: &str,
        draft: bool,
    ) -> Result<PullRequest> {
        let path = format!("repos/{owner}/{repo}/pulls");
        let json_body = serde_json::json!({
            "title": title,
            "body": body,
            "head": head,
            "base": base,
            "draft": draft,
        });
        let output = self.client.post(&path, &json_body)?;
        serde_json::from_value(output).context("failed to parse created PR response")
    }

    fn update_pr_base(&self, owner: &str, repo: &str, number: u64, base: &str) -> Result<()> {
        let path = format!("repos/{owner}/{repo}/pulls/{number}");
        let json_body = serde_json::json!({ "base": base });
        self.client.patch(&path, &json_body)?;
        Ok(())
    }

    fn request_reviewers(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
        reviewers: &[String],
    ) -> Result<()> {
        if reviewers.is_empty() {
            return Ok(());
        }
        let path = format!("repos/{owner}/{repo}/pulls/{number}/requested_reviewers");
        let json_body = serde_json::json!({ "reviewers": reviewers });
        self.client.post(&path, &json_body)?;
        Ok(())
    }

    fn list_comments(&self, owner: &str, repo: &str, number: u64) -> Result<Vec<IssueComment>> {
        let path = format!("repos/{owner}/{repo}/issues/{number}/comments");
        let items = self.client.get_paginated(&path)?;
        serde_json::from_value(serde_json::Value::Array(items))
            .context("failed to parse comments response")
    }

    fn create_comment(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
        body: &str,
    ) -> Result<IssueComment> {
        let path = format!("repos/{owner}/{repo}/issues/{number}/comments");
        let json_body = serde_json::json!({ "body": body });
        let output = self.client.post(&path, &json_body)?;
        serde_json::from_value(output).context("failed to parse created comment response")
    }

    fn update_comment(&self, owner: &str, repo: &str, comment_id: u64, body: &str) -> Result<()> {
        let path = format!("repos/{owner}/{repo}/issues/comments/{comment_id}");
        let json_body = serde_json::json!({ "body": body });
        self.client.patch(&path, &json_body)?;
        Ok(())
    }

    fn delete_comment(&self, owner: &str, repo: &str, comment_id: u64) -> Result<()> {
        let path = format!("repos/{owner}/{repo}/issues/comments/{comment_id}");
        self.client.delete(&path)
    }

    fn update_pr_body(&self, owner: &str, repo: &str, number: u64, body: &str) -> Result<()> {
        let path = format!("repos/{owner}/{repo}/pulls/{number}");
        let json_body = serde_json::json!({ "body": body });
        self.client.patch(&path, &json_body)?;
        Ok(())
    }

    fn mark_pr_ready(&self, owner: &str, repo: &str, number: u64) -> Result<()> {
        pr_ops::forgejo::set_draft(&self.client, owner, repo, number, false)
    }

    fn get_authenticated_user(&self) -> Result<String> {
        let output = self.client.get("user")?;
        output["login"]
            .as_str()
            .map(|s| s.to_string())
            .ok_or_else(|| anyhow::anyhow!("user response missing login field"))
    }

    fn get_authenticated_emails(&self) -> Result<Vec<String>> {
        Ok(crate::forge::parse_verified_emails(
            &self.client.get("user/emails")?,
        ))
    }

    fn base_dismisses_stale_approvals(
        &self,
        owner: &str,
        repo: &str,
        base_branch: &str,
    ) -> Result<Option<bool>> {
        // Forgejo/Gitea branch protection is per-branch; `dismiss_stale_approvals`
        // clears approvals when new commits are pushed. A 404 means the branch has
        // no protection rule ⇒ Some(false); other errors ⇒ None (can't tell).
        let path = format!(
            "repos/{owner}/{repo}/branch_protections/{}",
            super::http::url_encode(base_branch)
        );
        match self.client.get(&path) {
            Ok(v) => Ok(Some(parse_forgejo_dismiss(&v))),
            Err(e) => match e.downcast_ref::<super::http::HttpError>() {
                Some(http) if http.status == 404 => Ok(Some(false)),
                _ => Ok(None),
            },
        }
    }

    fn find_merged_pr(&self, owner: &str, repo: &str, head: &str) -> Result<Option<PullRequest>> {
        // Forgejo doesn't support filtering closed PRs by head branch, so we
        // paginate and scan. Cap at 5 pages (250 PRs) to avoid runaway requests
        // on repos with many closed PRs.
        let base_path = format!("repos/{owner}/{repo}/pulls?state=closed");
        for page in 1..=5u32 {
            let paged = format!("{base_path}&page={page}&limit=50");
            let body = self.client.get(&paged)?;
            let prs: Vec<PullRequest> =
                serde_json::from_value(body).context("failed to parse closed PR list response")?;
            if prs.is_empty() {
                return Ok(None);
            }
            if let Some(pr) = prs
                .into_iter()
                .find(|pr| pr.head.ref_name == head && pr.merged_at.is_some())
            {
                return Ok(Some(pr));
            }
        }
        // Only reached when every page was full: the scan stopped at the cap,
        // not at the end of the list.
        eprintln!(
            "warning: scanned 250 closed PRs without finding a merged PR for '{head}'; \
             result may be incomplete on repos with many closed PRs"
        );
        Ok(None)
    }

    fn list_recently_merged_prs(&self, owner: &str, repo: &str) -> Result<Vec<PullRequest>> {
        super::merged::forgejo(&self.client, owner, repo)
    }

    fn merge_pr(&self, owner: &str, repo: &str, number: u64, method: MergeMethod) -> Result<()> {
        let path = format!("repos/{owner}/{repo}/pulls/{number}/merge");
        let do_value = match method {
            MergeMethod::Squash => "squash",
            MergeMethod::Merge => "merge",
            MergeMethod::Rebase => "rebase",
        };
        let json_body = serde_json::json!({ "Do": do_value });
        self.client.post(&path, &json_body)?;
        Ok(())
    }

    fn get_pr_checks_status(
        &self,
        owner: &str,
        repo: &str,
        head_ref: &str,
    ) -> Result<ChecksStatus> {
        let encoded_ref = super::http::url_encode(head_ref);
        let path = format!("repos/{owner}/{repo}/commits/{encoded_ref}/status");
        let output = self.client.get(&path)?;
        Ok(parse_combined_status(&output))
    }

    fn get_pr_reviews(&self, owner: &str, repo: &str, number: u64) -> Result<ReviewSummary> {
        let path = format!("repos/{owner}/{repo}/pulls/{number}/reviews");
        let items = self.client.get_paginated(&path)?;
        Ok(parse_reviews(&items))
    }

    fn get_pr_state(&self, owner: &str, repo: &str, number: u64) -> Result<PrState> {
        let path = format!("repos/{owner}/{repo}/pulls/{number}");
        let pr = self.client.get(&path)?;
        Ok(PrState {
            merged: pr["merged"].as_bool().unwrap_or(false),
            state: pr["state"].as_str().unwrap_or("unknown").to_string(),
        })
    }

    fn get_pr(&self, owner: &str, repo: &str, number: u64) -> Result<(PullRequest, PrState)> {
        pr_ops::forgejo::get_pr(&self.client, owner, repo, number)
    }

    fn close_pr(&self, owner: &str, repo: &str, number: u64) -> Result<()> {
        pr_ops::github::set_state(&self.client, owner, repo, number, "closed")
    }

    fn reopen_pr(&self, owner: &str, repo: &str, number: u64) -> Result<()> {
        pr_ops::github::set_state(&self.client, owner, repo, number, "open")
    }

    fn convert_to_draft(&self, owner: &str, repo: &str, number: u64) -> Result<()> {
        pr_ops::forgejo::set_draft(&self.client, owner, repo, number, true)
    }

    fn remove_reviewers(&self, owner: &str, repo: &str, number: u64, who: &[String]) -> Result<()> {
        pr_ops::github::reviewers(&self.client, (owner, repo, number), who, false)
    }

    fn get_branch_head(&self, owner: &str, repo: &str, branch: &str) -> Result<Option<String>> {
        pr_ops::forgejo::branch_head(&self.client, owner, repo, branch)
    }

    fn get_pr_mergeability(&self, owner: &str, repo: &str, number: u64) -> Result<PrMergeability> {
        let path = format!("repos/{owner}/{repo}/pulls/{number}");
        let output = self.client.get(&path)?;
        Ok(parse_mergeability(&output))
    }
}

/// Whether a Forgejo/Gitea branch-protection response dismisses stale approvals
/// when new commits are pushed.
fn parse_forgejo_dismiss(v: &serde_json::Value) -> bool {
    v["dismiss_stale_approvals"].as_bool().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge::test_server::{StubServer, route};
    use crate::forge::{AuthScheme, PaginationStyle};

    #[test]
    fn forgejo_dismiss_reads_branch_protection() {
        assert!(parse_forgejo_dismiss(
            &serde_json::json!({"dismiss_stale_approvals": true})
        ));
        assert!(!parse_forgejo_dismiss(
            &serde_json::json!({"dismiss_stale_approvals": false})
        ));
        assert!(!parse_forgejo_dismiss(&serde_json::json!({})));
    }

    // --- JSON fixture tests: verify parsing without any HTTP ---

    const FORGEJO_PR_RESPONSE: &str = r#"{
        "number": 42,
        "html_url": "https://codeberg.org/owner/repo/pulls/42",
        "title": "Add authentication",
        "body": "Implements basic auth flow",
        "base": {
            "ref": "main",
            "label": "owner:main"
        },
        "head": {
            "ref": "auth",
            "label": "owner:auth"
        },
        "draft": false,
        "merged_at": null
    }"#;

    const FORGEJO_DRAFT_PR: &str = r#"{
        "number": 7,
        "html_url": "https://codeberg.org/owner/repo/pulls/7",
        "title": "Draft feature",
        "body": null,
        "base": {
            "ref": "develop",
            "label": "owner:develop"
        },
        "head": {
            "ref": "draft-feature",
            "label": "owner:draft-feature"
        },
        "draft": true,
        "merged_at": null
    }"#;

    const FORGEJO_MERGED_PR: &str = r#"{
        "number": 99,
        "html_url": "https://codeberg.org/owner/repo/pulls/99",
        "title": "Already merged",
        "body": "This was merged",
        "base": {
            "ref": "main",
            "label": "owner:main"
        },
        "head": {
            "ref": "old-feature",
            "label": "owner:old-feature"
        },
        "draft": false,
        "merged_at": "2024-06-15T10:30:00Z"
    }"#;

    const FORGEJO_FORK_PR: &str = r#"{
        "number": 15,
        "html_url": "https://codeberg.org/owner/repo/pulls/15",
        "title": "Fork contribution",
        "body": "From a fork",
        "base": {
            "ref": "main",
            "label": "owner:main"
        },
        "head": {
            "ref": "feature",
            "label": "fork-owner:feature"
        },
        "draft": false,
        "merged_at": null
    }"#;

    #[test]
    fn test_parse_pr_basic_fields() {
        let pr: PullRequest = serde_json::from_str(FORGEJO_PR_RESPONSE).unwrap();

        assert_eq!(pr.number, 42);
        assert_eq!(pr.html_url, "https://codeberg.org/owner/repo/pulls/42");
        assert_eq!(pr.title, "Add authentication");
        assert_eq!(pr.body.as_deref(), Some("Implements basic auth flow"));
        assert_eq!(pr.base.ref_name, "main");
        assert_eq!(pr.head.ref_name, "auth");
        assert!(!pr.draft);
        assert!(pr.merged_at.is_none());
        assert!(pr.node_id.is_empty());
    }

    #[test]
    fn test_parse_pr_draft() {
        let pr: PullRequest = serde_json::from_str(FORGEJO_DRAFT_PR).unwrap();

        assert_eq!(pr.number, 7);
        assert!(pr.draft);
        assert!(pr.body.is_none());
        assert_eq!(pr.base.ref_name, "develop");
    }

    #[test]
    fn test_parse_pr_merged() {
        let pr: PullRequest = serde_json::from_str(FORGEJO_MERGED_PR).unwrap();

        assert_eq!(pr.number, 99);
        assert_eq!(pr.merged_at.as_deref(), Some("2024-06-15T10:30:00Z"));
    }

    #[test]
    fn test_parse_pr_fork_label() {
        let pr: PullRequest = serde_json::from_str(FORGEJO_FORK_PR).unwrap();

        assert_eq!(pr.head.label, "fork-owner:feature");
    }

    #[test]
    fn test_parse_pr_same_repo_label() {
        let pr: PullRequest = serde_json::from_str(FORGEJO_PR_RESPONSE).unwrap();

        assert_eq!(pr.head.label, "owner:auth");
    }

    #[test]
    fn test_fork_filtered_by_build_pr_map() {
        let same_repo: PullRequest = serde_json::from_str(FORGEJO_PR_RESPONSE).unwrap();
        let fork: PullRequest = serde_json::from_str(FORGEJO_FORK_PR).unwrap();

        let map = crate::forge::build_pr_map(vec![same_repo, fork], "owner");
        assert_eq!(map.len(), 1);
        assert!(map.contains_key("auth"));
    }

    #[test]
    fn test_parse_pr_list() {
        let json = format!("[{FORGEJO_PR_RESPONSE}, {FORGEJO_DRAFT_PR}]");
        let prs: Vec<PullRequest> = serde_json::from_str(&json).unwrap();

        assert_eq!(prs.len(), 2);
        assert_eq!(prs[0].number, 42);
        assert_eq!(prs[1].number, 7);
    }

    #[test]
    fn test_parse_comment() {
        let json = r#"{"id": 301, "body": "Looks good to me!"}"#;
        let comment: IssueComment = serde_json::from_str(json).unwrap();
        assert_eq!(comment.id, 301);
        assert_eq!(comment.body.as_deref(), Some("Looks good to me!"));
    }

    #[test]
    fn test_parse_comment_stack_marker() {
        let json = r#"{"id": 500, "body": "<!-- jjpr:stack-info -->\nStack content"}"#;
        let comment: IssueComment = serde_json::from_str(json).unwrap();
        assert_eq!(comment.id, 500);
        assert!(
            comment
                .body
                .as_deref()
                .unwrap()
                .contains("<!-- jjpr:stack-info -->")
        );
    }

    #[test]
    fn test_ci_status_mapping() {
        let cases = vec![
            (vec!["success"], ChecksStatus::Pass),
            (vec!["pending"], ChecksStatus::Pending),
            (vec!["failure"], ChecksStatus::Fail),
            (vec!["error"], ChecksStatus::Fail),
            (vec!["warning"], ChecksStatus::Pass),
            (vec!["success", "pending"], ChecksStatus::Pending),
            (vec!["success", "failure"], ChecksStatus::Fail),
        ];

        for (statuses, expected) in cases {
            let items: Vec<serde_json::Value> = statuses
                .iter()
                .map(|s| serde_json::json!({"status": s}))
                .collect();
            let combined = serde_json::json!({"statuses": items});
            let result = parse_combined_status(&combined);
            assert_eq!(
                result, expected,
                "statuses {statuses:?} should map correctly"
            );
        }
    }

    #[test]
    fn test_ci_status_empty() {
        let combined = serde_json::json!({"statuses": []});
        assert_eq!(parse_combined_status(&combined), ChecksStatus::None);
    }

    #[test]
    fn test_review_counting() {
        let reviews = vec![
            serde_json::json!({"user": {"login": "alice"}, "state": "APPROVED"}),
            serde_json::json!({"user": {"login": "bob"}, "state": "REQUEST_CHANGES"}),
            serde_json::json!({"user": {"login": "charlie"}, "state": "APPROVED"}),
            serde_json::json!({"user": {"login": "alice"}, "state": "REQUEST_CHANGES"}),
        ];

        let summary = parse_reviews(&reviews);
        assert_eq!(summary.approved_count, 1); // only charlie
        assert!(summary.changes_requested); // alice and bob
    }

    #[test]
    fn test_review_skips_comment_state() {
        let reviews = vec![
            serde_json::json!({"user": {"login": "alice"}, "state": "APPROVED"}),
            serde_json::json!({"user": {"login": "alice"}, "state": "COMMENTED"}),
        ];

        let summary = parse_reviews(&reviews);
        assert_eq!(summary.approved_count, 1);
        assert!(!summary.changes_requested);
    }

    #[test]
    fn test_mergeability_mapping() {
        let mergeable = serde_json::json!({"mergeable": true});
        let result = parse_mergeability(&mergeable);
        assert_eq!(result.mergeable, Some(true));
        assert_eq!(result.mergeable_state, "clean");

        let not_mergeable = serde_json::json!({"mergeable": false});
        let result = parse_mergeability(&not_mergeable);
        assert_eq!(result.mergeable, Some(false));
        assert_eq!(result.mergeable_state, "dirty");

        let unknown = serde_json::json!({});
        let result = parse_mergeability(&unknown);
        assert_eq!(result.mergeable, None);
        assert_eq!(result.mergeable_state, "unknown");
    }

    fn stub_forge(server: &StubServer) -> ForgejoForge {
        ForgejoForge::new(ForgeClient::new(
            server.base_url(),
            "tok".to_string(),
            AuthScheme::Token,
            PaginationStyle::PageNumber { limit: 50 },
        ))
    }

    #[test]
    fn delete_comment_deletes_the_issue_comment() {
        let server = StubServer::start(vec![route(
            "DELETE",
            "/repos/o/r/issues/comments/99",
            204,
            "",
        )]);

        stub_forge(&server)
            .delete_comment("o", "r", 99)
            .expect("204 is success");

        assert_eq!(
            server.request_lines(),
            vec!["DELETE /repos/o/r/issues/comments/99"]
        );
    }

    #[test]
    fn delete_comment_fails_when_the_forge_refuses() {
        let server = StubServer::start(vec![]);

        let err = stub_forge(&server)
            .delete_comment("o", "r", 99)
            .expect_err("a 404 must not read as deleted");
        assert!(err.to_string().contains("HTTP 404"), "{err}");
    }

    /// The one request the server saw, with its JSON body parsed.
    fn only_request(server: &StubServer) -> (String, serde_json::Value) {
        let requests = server.requests();
        assert_eq!(requests.len(), 1, "{requests:?}");
        let r = &requests[0];
        let body = serde_json::from_str(&r.body).expect("JSON body");
        (format!("{} {}", r.method, r.target), body)
    }

    #[test]
    fn update_pr_body_patches_the_pull_body() {
        let server = StubServer::start(vec![route("PATCH", "/repos/o/r/pulls/7", 200, "{}")]);

        stub_forge(&server)
            .update_pr_body("o", "r", 7, "new body")
            .expect("200 is success");

        assert_eq!(
            only_request(&server),
            (
                "PATCH /repos/o/r/pulls/7".to_string(),
                serde_json::json!({ "body": "new body" })
            )
        );
    }

    /// Forgejo ignores a `draft` field; a PR stops being a draft when its
    /// title loses the `WIP:` marker.
    #[test]
    fn mark_pr_ready_drops_the_title_marker() {
        let server = StubServer::start(vec![
            route(
                "GET",
                "/repos/o/r/pulls/7",
                200,
                r#"{"title":"WIP: Add x"}"#,
            ),
            route("PATCH", "/repos/o/r/pulls/7", 200, "{}"),
        ]);

        stub_forge(&server)
            .mark_pr_ready("o", "r", 7)
            .expect("200 is success");

        let patch = &server.requests()[1];
        assert_eq!(patch.method, "PATCH");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&patch.body).unwrap(),
            serde_json::json!({ "title": "Add x" })
        );
    }

    #[test]
    fn get_authenticated_user_reads_the_login() {
        let server = StubServer::start(vec![route(
            "GET",
            "/user",
            200,
            r#"{"login":"alice","id":3}"#,
        )]);

        let login = stub_forge(&server).get_authenticated_user().expect("login");

        assert_eq!(login, "alice");
        assert_eq!(server.request_lines(), vec!["GET /user"]);
    }

    #[test]
    fn get_authenticated_emails_returns_the_verified_ones() {
        let server = StubServer::start(vec![route(
            "GET",
            "/user/emails",
            200,
            r#"[{"email":"a@x.org","verified":true},
                {"email":"b@x.org","verified":false},
                {"email":"c@x.org","verified":true}]"#,
        )]);

        let emails = stub_forge(&server)
            .get_authenticated_emails()
            .expect("emails");

        assert_eq!(emails, vec!["a@x.org", "c@x.org"]);
        assert_eq!(server.request_lines(), vec!["GET /user/emails"]);
    }

    fn dismisses(status: u16, body: &str) -> (Option<bool>, Vec<String>) {
        let server = StubServer::start(vec![route(
            "GET",
            "/repos/o/r/branch_protections/release%2F1",
            status,
            body,
        )]);
        let answer = stub_forge(&server)
            .base_dismisses_stale_approvals("o", "r", "release/1")
            .expect("never an error");
        (answer, server.request_lines())
    }

    #[test]
    fn base_dismisses_stale_approvals_reads_the_branch_rule() {
        let (on, lines) = dismisses(200, r#"{"dismiss_stale_approvals":true}"#);
        assert_eq!(on, Some(true));
        assert_eq!(
            lines,
            vec!["GET /repos/o/r/branch_protections/release%2F1"],
            "the branch name is percent-encoded into one path segment"
        );

        let (off, _) = dismisses(200, r#"{"dismiss_stale_approvals":false}"#);
        assert_eq!(off, Some(false));
    }

    #[test]
    fn base_dismisses_stale_approvals_reads_404_as_unprotected() {
        assert_eq!(dismisses(404, r#"{"message":"Not Found"}"#).0, Some(false));
    }

    #[test]
    fn base_dismisses_stale_approvals_cannot_tell_on_other_errors() {
        assert_eq!(dismisses(403, r#"{"message":"Forbidden"}"#).0, None);
    }

    fn closed_pr(number: u64, head: &str, merged: bool) -> serde_json::Value {
        serde_json::json!({
            "number": number,
            "html_url": format!("https://codeberg.org/o/r/pulls/{number}"),
            "title": "t",
            "body": null,
            "base": { "ref": "main", "label": "o:main" },
            "head": { "ref": head, "label": format!("o:{head}") },
            "draft": false,
            "merged_at": if merged { serde_json::json!("2024-06-15T10:30:00Z") } else { serde_json::Value::Null },
        })
    }

    fn closed_page(page: u32) -> String {
        format!("/repos/o/r/pulls?state=closed&page={page}&limit=50")
    }

    #[test]
    fn find_merged_pr_needs_both_the_head_and_a_merge() {
        // Page 1 holds a closed-unmerged PR for the head and a merged PR for
        // another head; neither is the answer. The merged one is on page 2.
        let page1 = serde_json::json!([closed_pr(1, "feat", false), closed_pr(2, "other", true)]);
        let page2 = serde_json::json!([closed_pr(3, "feat", true)]);
        let server = StubServer::start(vec![
            route("GET", &closed_page(1), 200, &page1.to_string()),
            route("GET", &closed_page(2), 200, &page2.to_string()),
        ]);

        let pr = stub_forge(&server)
            .find_merged_pr("o", "r", "feat")
            .expect("scan")
            .expect("PR 3 was merged from feat");

        assert_eq!(pr.number, 3);
        assert_eq!(
            server.request_lines(),
            vec![
                format!("GET {}", closed_page(1)),
                format!("GET {}", closed_page(2))
            ]
        );
    }

    #[test]
    fn find_merged_pr_stops_at_the_first_empty_page() {
        let page1 = serde_json::json!([closed_pr(1, "other", true)]);
        let server = StubServer::start(vec![
            route("GET", &closed_page(1), 200, &page1.to_string()),
            route("GET", &closed_page(2), 200, "[]"),
        ]);

        let found = stub_forge(&server)
            .find_merged_pr("o", "r", "feat")
            .expect("scan");

        assert!(found.is_none());
        assert_eq!(server.request_lines().len(), 2);
    }

    #[test]
    fn find_merged_pr_gives_up_after_five_full_pages() {
        let page = serde_json::json!([closed_pr(1, "other", true)]).to_string();
        let routes = (1..=6)
            .map(|p| route("GET", &closed_page(p), 200, &page))
            .collect();
        let server = StubServer::start(routes);

        let found = stub_forge(&server)
            .find_merged_pr("o", "r", "feat")
            .expect("scan");

        assert!(found.is_none());
        assert_eq!(server.request_lines().len(), 5);
    }

    #[test]
    fn merge_pr_posts_the_forgejo_merge_style() {
        for (method, expected) in [
            (MergeMethod::Squash, "squash"),
            (MergeMethod::Merge, "merge"),
            (MergeMethod::Rebase, "rebase"),
        ] {
            let server =
                StubServer::start(vec![route("POST", "/repos/o/r/pulls/7/merge", 200, "{}")]);

            stub_forge(&server)
                .merge_pr("o", "r", 7, method)
                .expect("200 is success");

            assert_eq!(
                only_request(&server),
                (
                    "POST /repos/o/r/pulls/7/merge".to_string(),
                    serde_json::json!({ "Do": expected })
                ),
                "{method:?}"
            );
        }
    }

    /// Issue #10, as on GitHub: one page of closed PRs, newest update first,
    /// keeping the merged ones with their head commits.
    #[test]
    fn list_recently_merged_prs_keeps_the_merged_closed_prs_with_their_heads() {
        let mut merged = closed_pr(2, "feat", true);
        merged["head"]["sha"] = serde_json::json!("bbb");
        let body = serde_json::json!([closed_pr(1, "feat", false), merged]);
        let path = "/repos/o/r/pulls?state=closed&sort=recentupdate&page=1&limit=50";
        let server = StubServer::start(vec![route("GET", path, 200, &body.to_string())]);

        let prs = stub_forge(&server)
            .list_recently_merged_prs("o", "r")
            .expect("list");

        let heads: Vec<(u64, &str)> = prs
            .iter()
            .map(|p| (p.number, p.head.sha.as_str()))
            .collect();
        assert_eq!(heads, vec![(2, "bbb")]);
        assert_eq!(server.request_lines(), vec![format!("GET {path}")]);
    }

    #[test]
    fn list_open_prs_fetches_paginated_open_pulls() {
        let path = "/repos/o/r/pulls?state=open&page=1&limit=50";
        let body = format!("[{FORGEJO_PR_RESPONSE}]");
        let server = StubServer::start(vec![route("GET", path, 200, &body)]);

        let prs = stub_forge(&server)
            .list_open_prs("o", "r")
            .expect("open prs");
        assert_eq!(prs.len(), 1);
        assert_eq!(prs[0].number, 42);
        assert_eq!(prs[0].head.ref_name, "auth");
        assert_eq!(server.request_lines(), vec![format!("GET {path}")]);
    }

    #[test]
    fn create_pr_posts_pr_payload() {
        let server = StubServer::start(vec![route(
            "POST",
            "/repos/o/r/pulls",
            201,
            FORGEJO_PR_RESPONSE,
        )]);

        let pr = stub_forge(&server)
            .create_pr("o", "r", "Add auth", "Body", "auth", "main", true)
            .expect("created");
        assert_eq!(pr.number, 42);
        assert_eq!(
            only_request(&server),
            (
                "POST /repos/o/r/pulls".to_string(),
                serde_json::json!({
                    "title": "Add auth",
                    "body": "Body",
                    "head": "auth",
                    "base": "main",
                    "draft": true,
                })
            )
        );
    }

    #[test]
    fn update_pr_base_patches_base_branch() {
        let server = StubServer::start(vec![route("PATCH", "/repos/o/r/pulls/7", 200, "{}")]);

        stub_forge(&server)
            .update_pr_base("o", "r", 7, "develop")
            .expect("200 is success");
        assert_eq!(
            only_request(&server),
            (
                "PATCH /repos/o/r/pulls/7".to_string(),
                serde_json::json!({ "base": "develop" })
            )
        );
    }

    #[test]
    fn request_reviewers_posts_when_nonempty_and_skips_when_empty() {
        let path = "/repos/o/r/pulls/7/requested_reviewers";
        let server = StubServer::start(vec![route("POST", path, 201, "{}")]);
        let forge = stub_forge(&server);

        forge
            .request_reviewers("o", "r", 7, &[])
            .expect("empty is a no-op");
        assert!(server.requests().is_empty());

        forge
            .request_reviewers("o", "r", 7, &["alice".to_string(), "bob".to_string()])
            .expect("201 is success");
        assert_eq!(
            only_request(&server),
            (
                format!("POST {path}"),
                serde_json::json!({ "reviewers": ["alice", "bob"] })
            )
        );
    }

    #[test]
    fn list_comments_fetches_paginated_issue_comments() {
        let path = "/repos/o/r/issues/7/comments?page=1&limit=50";
        let server = StubServer::start(vec![route(
            "GET",
            path,
            200,
            r#"[{"id":10,"body":"first"},{"id":11,"body":null}]"#,
        )]);

        let comments = stub_forge(&server)
            .list_comments("o", "r", 7)
            .expect("comments");
        assert_eq!(comments.len(), 2);
        assert_eq!(comments[0].id, 10);
        assert_eq!(comments[0].body.as_deref(), Some("first"));
        assert_eq!(comments[1].id, 11);
        assert_eq!(comments[1].body, None);
        assert_eq!(server.request_lines(), vec![format!("GET {path}")]);
    }

    #[test]
    fn create_and_update_comment_write_issue_comments() {
        let server = StubServer::start(vec![
            route(
                "POST",
                "/repos/o/r/issues/7/comments",
                201,
                r#"{"id":99,"body":"created"}"#,
            ),
            route(
                "PATCH",
                "/repos/o/r/issues/comments/99",
                200,
                r#"{"id":99,"body":"updated"}"#,
            ),
        ]);
        let forge = stub_forge(&server);

        let created = forge
            .create_comment("o", "r", 7, "created")
            .expect("created");
        assert_eq!(created.id, 99);
        assert_eq!(created.body.as_deref(), Some("created"));

        forge
            .update_comment("o", "r", 99, "updated")
            .expect("updated");

        let reqs = server.requests();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].method, "POST");
        assert_eq!(reqs[0].target, "/repos/o/r/issues/7/comments");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&reqs[0].body).unwrap(),
            serde_json::json!({ "body": "created" })
        );
        assert_eq!(reqs[1].method, "PATCH");
        assert_eq!(reqs[1].target, "/repos/o/r/issues/comments/99");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&reqs[1].body).unwrap(),
            serde_json::json!({ "body": "updated" })
        );
    }

    #[test]
    fn get_pr_status_endpoints_query_expected_paths() {
        let server = StubServer::start(vec![
            route(
                "GET",
                "/repos/o/r/commits/feat%2Fx/status",
                200,
                r#"{"statuses":[{"status":"success"}]}"#,
            ),
            route(
                "GET",
                "/repos/o/r/pulls/7/reviews?page=1&limit=50",
                200,
                r#"[{"user":{"login":"alice"},"state":"APPROVED"}]"#,
            ),
            route(
                "GET",
                "/repos/o/r/pulls/7",
                200,
                r#"{"merged":false,"state":"open","mergeable":true}"#,
            ),
        ]);
        let forge = stub_forge(&server);

        assert_eq!(
            forge.get_pr_checks_status("o", "r", "feat/x").unwrap(),
            ChecksStatus::Pass
        );
        let reviews = forge.get_pr_reviews("o", "r", 7).unwrap();
        assert_eq!(reviews.approved_count, 1);
        assert!(!reviews.changes_requested);

        let state = forge.get_pr_state("o", "r", 7).unwrap();
        assert!(!state.merged);
        assert_eq!(state.state, "open");

        let mergeability = forge.get_pr_mergeability("o", "r", 7).unwrap();
        assert_eq!(mergeability.mergeable, Some(true));
        assert_eq!(mergeability.mergeable_state, "clean");
    }
}
