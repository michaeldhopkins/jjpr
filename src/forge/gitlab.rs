use anyhow::{Context, Result};

use super::http::ForgeClient;
use super::types::{
    ChecksStatus, IssueComment, MergeMethod, PrMergeability, PrState, PullRequest, PullRequestRef,
    ReviewSummary,
};
use super::{Forge, pr_ops};

/// GitLab implementation using direct HTTP via `ForgeClient`.
pub struct GitLabForge {
    client: ForgeClient,
}

impl GitLabForge {
    pub fn new(client: ForgeClient) -> Self {
        Self { client }
    }

    /// URL-encode the project path for GitLab API endpoints.
    /// GitLab uses `projects/{encoded_path}/...` where the path is `owner/repo`
    /// (or `group/subgroup/repo` for nested namespaces).
    fn encode_project(owner: &str, repo: &str) -> String {
        format!("{owner}/{repo}").replace('/', "%2F")
    }

    /// Run `op` against the note path of whichever MR owns `comment_id`.
    ///
    /// GitLab's note endpoints need the MR iid in the path
    /// (`/projects/:id/merge_requests/:iid/notes/:note_id`), but the Forge
    /// trait only carries the note id. We try each MR (all states) until one
    /// accepts the request. In practice stacks are small (2-5 MRs).
    fn on_note_owner(
        &self,
        owner: &str,
        repo: &str,
        comment_id: u64,
        op: impl Fn(&str) -> Result<()>,
    ) -> Result<()> {
        let project = Self::encode_project(owner, repo);
        let mrs_path = format!("projects/{project}/merge_requests?state=all&per_page=100");
        let mrs = self.client.get_paginated(&mrs_path)?;

        for mr in &mrs {
            let iid = mr["iid"].as_u64().unwrap_or(0);
            if iid == 0 {
                continue;
            }
            let note_path = format!("projects/{project}/merge_requests/{iid}/notes/{comment_id}");
            if op(&note_path).is_ok() {
                return Ok(());
            }
        }

        anyhow::bail!("could not find note {comment_id} on any MR in project")
    }
}

/// Parse a single GitLab MR JSON value into our `PullRequest` type.
pub(super) fn parse_mr(mr: &serde_json::Value) -> Result<PullRequest> {
    let iid = mr["iid"]
        .as_u64()
        .ok_or_else(|| anyhow::anyhow!("MR missing iid"))?;

    let source_project_id = mr["source_project_id"].as_u64().unwrap_or(0);
    let target_project_id = mr["target_project_id"].as_u64().unwrap_or(0);

    // Normalize fork detection into the head.label format build_pr_map expects.
    // Same-project MRs get an empty label (passes filter).
    // Cross-project MRs get "namespace:branch" to be filtered out.
    let head_label = if source_project_id != target_project_id && source_project_id != 0 {
        let source_ns = mr["source_namespace"]["path"]
            .as_str()
            .or_else(|| mr["source_namespace"]["full_path"].as_str())
            .unwrap_or("fork");
        let source_branch = mr["source_branch"].as_str().unwrap_or("");
        format!("{source_ns}:{source_branch}")
    } else {
        String::new()
    };

    Ok(PullRequest {
        number: iid,
        html_url: mr["web_url"].as_str().unwrap_or("").to_string(),
        title: mr["title"].as_str().unwrap_or("").to_string(),
        body: mr["description"].as_str().map(|s| s.to_string()),
        base: PullRequestRef {
            ref_name: mr["target_branch"].as_str().unwrap_or("").to_string(),
            label: String::new(),
            sha: mr["diff_refs"]["base_sha"]
                .as_str()
                .unwrap_or("")
                .to_string(),
        },
        head: PullRequestRef {
            ref_name: mr["source_branch"].as_str().unwrap_or("").to_string(),
            label: head_label,
            sha: mr["sha"].as_str().unwrap_or("").to_string(),
        },
        draft: mr["draft"].as_bool().unwrap_or(false),
        node_id: String::new(),
        merged_at: mr["merged_at"].as_str().map(|s| s.to_string()),
        requested_reviewers: mr["reviewers"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|r| r["username"].as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default(),
        author: mr["author"]["username"].as_str().unwrap_or("").to_string(),
        stack: None,
    })
}

/// Parse a GitLab note JSON value into our `IssueComment` type.
fn parse_note(note: &serde_json::Value) -> Option<IssueComment> {
    // Skip system-generated notes (status change messages, etc.)
    if note["system"].as_bool().unwrap_or(false) {
        return None;
    }
    let id = note["id"].as_u64()?;
    let body = note["body"].as_str().map(|s| s.to_string());
    Some(IssueComment { id, body })
}

/// Confirmed emails from a GitLab `/user/emails` array
/// (`[{"email": …, "confirmed_at": "…"}, …]`). Unconfirmed entries (a null
/// `confirmed_at`) are dropped — GitLab's equivalent of "verified".
fn parse_gitlab_emails(value: &serde_json::Value) -> Vec<String> {
    value
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter(|e| e["confirmed_at"].as_str().is_some())
                .filter_map(|e| e["email"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Map a GitLab pipeline status string to `ChecksStatus`.
fn parse_pipeline_status(pipeline: Option<&serde_json::Value>) -> ChecksStatus {
    let Some(latest) = pipeline else {
        return ChecksStatus::None;
    };
    match latest["status"].as_str().unwrap_or("unknown") {
        "success" => ChecksStatus::Pass,
        "failed" | "canceled" => ChecksStatus::Fail,
        // Covers created, waiting_for_resource, preparing, pending, running, manual, scheduled, and unknown.
        _ => ChecksStatus::Pending,
    }
}

/// Parse a GitLab MR's `detailed_merge_status` into `PrMergeability`.
fn parse_mergeability(mr: &serde_json::Value) -> PrMergeability {
    let detailed_status = mr["detailed_merge_status"].as_str().unwrap_or("unknown");

    let mergeable = match detailed_status {
        "mergeable" => Some(true),
        "checking" | "unchecked" | "preparing" => None,
        _ => Some(false),
    };

    PrMergeability {
        mergeable,
        mergeable_state: detailed_status.to_string(),
    }
}

impl Forge for GitLabForge {
    fn list_open_prs(&self, owner: &str, repo: &str) -> Result<Vec<PullRequest>> {
        let project = Self::encode_project(owner, repo);
        let path = format!("projects/{project}/merge_requests?state=opened&per_page=100");
        let items = self.client.get_paginated(&path)?;
        items.iter().map(parse_mr).collect()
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
        let project = Self::encode_project(owner, repo);
        let path = format!("projects/{project}/merge_requests");
        let mut json_body = serde_json::json!({
            "title": title,
            "source_branch": head,
            "target_branch": base,
            "description": body,
        });
        if draft {
            json_body["draft"] = serde_json::json!(true);
        }
        let output = self.client.post(&path, &json_body)?;
        parse_mr(&output)
    }

    fn update_pr_base(&self, owner: &str, repo: &str, number: u64, base: &str) -> Result<()> {
        let project = Self::encode_project(owner, repo);
        let path = format!("projects/{project}/merge_requests/{number}");
        self.client
            .put(&path, &serde_json::json!({ "target_branch": base }))?;
        Ok(())
    }

    fn request_reviewers(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
        reviewers: &[String],
    ) -> Result<()> {
        pr_ops::gitlab::request_reviewers(&self.client, (owner, repo, number), reviewers)
    }

    fn list_comments(&self, owner: &str, repo: &str, number: u64) -> Result<Vec<IssueComment>> {
        let project = Self::encode_project(owner, repo);
        let path = format!("projects/{project}/merge_requests/{number}/notes?per_page=100");
        let items = self.client.get_paginated(&path)?;
        Ok(items.iter().filter_map(parse_note).collect())
    }

    fn create_comment(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
        body: &str,
    ) -> Result<IssueComment> {
        let project = Self::encode_project(owner, repo);
        let path = format!("projects/{project}/merge_requests/{number}/notes");
        let output = self
            .client
            .post(&path, &serde_json::json!({ "body": body }))?;
        let id = output["id"]
            .as_u64()
            .ok_or_else(|| anyhow::anyhow!("created note missing id"))?;
        Ok(IssueComment {
            id,
            body: output["body"].as_str().map(|s| s.to_string()),
        })
    }

    fn update_comment(&self, owner: &str, repo: &str, comment_id: u64, body: &str) -> Result<()> {
        self.on_note_owner(owner, repo, comment_id, |note_path| {
            self.client
                .put(note_path, &serde_json::json!({ "body": body }))
                .map(|_| ())
        })
    }

    fn delete_comment(&self, owner: &str, repo: &str, comment_id: u64) -> Result<()> {
        self.on_note_owner(owner, repo, comment_id, |note_path| {
            self.client.delete(note_path)
        })
    }

    fn update_pr_body(&self, owner: &str, repo: &str, number: u64, body: &str) -> Result<()> {
        let project = Self::encode_project(owner, repo);
        let path = format!("projects/{project}/merge_requests/{number}");
        self.client
            .put(&path, &serde_json::json!({ "description": body }))?;
        Ok(())
    }

    fn mark_pr_ready(&self, owner: &str, repo: &str, number: u64) -> Result<()> {
        pr_ops::gitlab::set_draft(&self.client, (owner, repo, number), false)
    }

    fn get_authenticated_user(&self) -> Result<String> {
        let output = self.client.get("user")?;
        output["username"]
            .as_str()
            .map(|s| s.to_string())
            .ok_or_else(|| anyhow::anyhow!("user response missing username field"))
    }

    fn get_authenticated_emails(&self) -> Result<Vec<String>> {
        Ok(parse_gitlab_emails(&self.client.get("user/emails")?))
    }

    fn base_dismisses_stale_approvals(
        &self,
        owner: &str,
        repo: &str,
        _base_branch: &str,
    ) -> Result<Option<bool>> {
        // GitLab's "reset approvals on push" is a project-level setting, not
        // per-branch, so the base branch is irrelevant. `reset_approvals_on_push`
        // clears all approvals on a new push; `selective_code_owner_removals`
        // clears only code-owner approvals — treat either as "will dismiss".
        let path = format!("projects/{}/approvals", Self::encode_project(owner, repo));
        match self.client.get(&path) {
            Ok(v) => Ok(Some(parse_gitlab_reset_on_push(&v))),
            Err(_) => Ok(None),
        }
    }

    fn find_merged_pr(&self, owner: &str, repo: &str, head: &str) -> Result<Option<PullRequest>> {
        super::merged::gitlab_by_head(&self.client, &Self::encode_project(owner, repo), head)
    }
    fn list_recently_merged_prs(&self, owner: &str, repo: &str) -> Result<Vec<PullRequest>> {
        super::merged::gitlab(&self.client, &Self::encode_project(owner, repo))
    }

    fn merge_pr(&self, owner: &str, repo: &str, number: u64, method: MergeMethod) -> Result<()> {
        let project = Self::encode_project(owner, repo);
        let merge_path = format!("projects/{project}/merge_requests/{number}/merge");
        match method {
            MergeMethod::Squash => {
                self.client
                    .put(&merge_path, &serde_json::json!({ "squash": true }))?;
            }
            MergeMethod::Merge => {
                self.client
                    .put(&merge_path, &serde_json::json!({ "squash": false }))?;
            }
            MergeMethod::Rebase => {
                // Rebase the MR onto the target branch first, then merge (fast-forward).
                let rebase_path = format!("projects/{project}/merge_requests/{number}/rebase");
                self.client.put(&rebase_path, &serde_json::json!({}))?;
                self.client
                    .put(&merge_path, &serde_json::json!({ "squash": false }))?;
            }
        }
        Ok(())
    }

    fn get_pr_checks_status(
        &self,
        owner: &str,
        repo: &str,
        head_ref: &str,
    ) -> Result<ChecksStatus> {
        let project = Self::encode_project(owner, repo);
        let path =
            format!("projects/{project}/pipelines?ref={head_ref}&per_page=1&order_by=id&sort=desc");
        let output = self.client.get(&path)?;
        let pipelines: Vec<serde_json::Value> =
            serde_json::from_value(output).context("failed to parse pipelines response")?;

        Ok(parse_pipeline_status(pipelines.first()))
    }

    fn get_pr_reviews(&self, owner: &str, repo: &str, number: u64) -> Result<ReviewSummary> {
        let project = Self::encode_project(owner, repo);

        // 1. Approval count from the approvals endpoint
        let approvals_path = format!("projects/{project}/merge_requests/{number}/approvals");
        let approvals = self.client.get(&approvals_path)?;
        let approved_count = approvals["approved_by"]
            .as_array()
            .map(|a| a.len() as u32)
            .unwrap_or(0);

        // 2. Check detailed_merge_status on the MR itself
        let mr_path = format!("projects/{project}/merge_requests/{number}");
        let mr = self.client.get(&mr_path)?;
        let merge_status_blocked = mr["detailed_merge_status"]
            .as_str()
            .is_some_and(|s| s == "requested_changes");

        // 3. Check individual reviewer states (GitLab 16.3+).
        //    Degrades gracefully on older instances that lack this endpoint.
        let reviewer_changes_requested = self
            .client
            .get(&format!(
                "projects/{project}/merge_requests/{number}/reviewers"
            ))
            .ok()
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .any(|r| {
                r["state"]
                    .as_str()
                    .is_some_and(|s| s == "requested_changes")
            });

        Ok(ReviewSummary {
            approved_count,
            changes_requested: merge_status_blocked || reviewer_changes_requested,
        })
    }

    fn get_pr_state(&self, owner: &str, repo: &str, number: u64) -> Result<PrState> {
        Ok(self.get_pr(owner, repo, number)?.1)
    }
    fn get_pr(&self, owner: &str, repo: &str, number: u64) -> Result<(PullRequest, PrState)> {
        pr_ops::gitlab::get_pr(&self.client, (owner, repo, number))
    }
    fn close_pr(&self, owner: &str, repo: &str, number: u64) -> Result<()> {
        pr_ops::gitlab::state_event(&self.client, (owner, repo, number), "close")
    }
    fn reopen_pr(&self, owner: &str, repo: &str, number: u64) -> Result<()> {
        pr_ops::gitlab::state_event(&self.client, (owner, repo, number), "reopen")
    }
    fn convert_to_draft(&self, owner: &str, repo: &str, number: u64) -> Result<()> {
        pr_ops::gitlab::set_draft(&self.client, (owner, repo, number), true)
    }
    fn remove_reviewers(&self, owner: &str, repo: &str, number: u64, who: &[String]) -> Result<()> {
        pr_ops::gitlab::remove_reviewers(&self.client, (owner, repo, number), who)
    }
    fn get_branch_head(&self, owner: &str, repo: &str, branch: &str) -> Result<Option<String>> {
        pr_ops::gitlab::branch_head(&self.client, owner, repo, branch)
    }

    fn get_pr_mergeability(&self, owner: &str, repo: &str, number: u64) -> Result<PrMergeability> {
        let project = Self::encode_project(owner, repo);
        let path = format!("projects/{project}/merge_requests/{number}");
        let mr = self.client.get(&path)?;

        Ok(parse_mergeability(&mr))
    }
}

/// Whether a GitLab project-approvals response clears approvals on push.
/// `reset_approvals_on_push` clears all approvals; `selective_code_owner_removals`
/// clears only code-owner approvals — either counts as "will dismiss".
fn parse_gitlab_reset_on_push(v: &serde_json::Value) -> bool {
    v["reset_approvals_on_push"].as_bool().unwrap_or(false)
        || v["selective_code_owner_removals"]
            .as_bool()
            .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge::test_server::{StubServer, route};
    use crate::forge::{AuthScheme, PaginationStyle};

    #[test]
    fn gitlab_reset_on_push_reads_project_approval_settings() {
        assert!(parse_gitlab_reset_on_push(
            &serde_json::json!({"reset_approvals_on_push": true})
        ));
        assert!(parse_gitlab_reset_on_push(
            &serde_json::json!({"reset_approvals_on_push": false, "selective_code_owner_removals": true})
        ));
        assert!(!parse_gitlab_reset_on_push(
            &serde_json::json!({"reset_approvals_on_push": false})
        ));
        // Missing keys → false (don't warn on unknown).
        assert!(!parse_gitlab_reset_on_push(&serde_json::json!({})));
    }

    #[test]
    fn parse_gitlab_emails_keeps_only_confirmed() {
        let json = serde_json::json!([
            {"id": 1, "email": "primary@x.com", "confirmed_at": "2021-01-01T00:00:00Z"},
            {"id": 2, "email": "pending@x.com", "confirmed_at": null},
            {"id": 3, "email": "work@x.com", "confirmed_at": "2022-02-02T00:00:00Z"}
        ]);
        assert_eq!(
            parse_gitlab_emails(&json),
            vec!["primary@x.com", "work@x.com"]
        );
    }

    // --- JSON fixture tests: verify parsing without any HTTP ---

    const GITLAB_MR_RESPONSE: &str = r#"{
        "iid": 42,
        "web_url": "https://gitlab.com/mygroup/myproject/-/merge_requests/42",
        "title": "Add authentication",
        "description": "Implements basic auth flow",
        "target_branch": "main",
        "source_branch": "auth",
        "draft": false,
        "merged_at": null,
        "source_project_id": 123,
        "target_project_id": 123
    }"#;

    const GITLAB_DRAFT_MR: &str = r#"{
        "iid": 7,
        "web_url": "https://gitlab.com/o/r/-/merge_requests/7",
        "title": "WIP: Draft feature",
        "description": null,
        "target_branch": "develop",
        "source_branch": "draft-feature",
        "draft": true,
        "merged_at": null,
        "source_project_id": 10,
        "target_project_id": 10
    }"#;

    const GITLAB_MERGED_MR: &str = r#"{
        "iid": 99,
        "web_url": "https://gitlab.com/o/r/-/merge_requests/99",
        "title": "Already merged",
        "description": "This was merged",
        "target_branch": "main",
        "source_branch": "old-feature",
        "draft": false,
        "merged_at": "2024-06-15T10:30:00Z",
        "source_project_id": 5,
        "target_project_id": 5
    }"#;

    const GITLAB_FORK_MR: &str = r#"{
        "iid": 15,
        "web_url": "https://gitlab.com/o/r/-/merge_requests/15",
        "title": "Fork contribution",
        "description": "From a fork",
        "target_branch": "main",
        "source_branch": "feature",
        "draft": false,
        "merged_at": null,
        "source_project_id": 999,
        "target_project_id": 123,
        "source_namespace": {"path": "fork-owner"}
    }"#;

    #[test]
    fn test_parse_mr_basic_fields() {
        let mr: serde_json::Value = serde_json::from_str(GITLAB_MR_RESPONSE).unwrap();
        let pr = parse_mr(&mr).unwrap();

        assert_eq!(pr.number, 42);
        assert_eq!(
            pr.html_url,
            "https://gitlab.com/mygroup/myproject/-/merge_requests/42"
        );
        assert_eq!(pr.title, "Add authentication");
        assert_eq!(pr.body.as_deref(), Some("Implements basic auth flow"));
        assert_eq!(pr.base.ref_name, "main");
        assert_eq!(pr.head.ref_name, "auth");
        assert!(!pr.draft);
        assert!(pr.merged_at.is_none());
        assert!(pr.node_id.is_empty());
    }

    #[test]
    fn test_parse_mr_draft() {
        let mr: serde_json::Value = serde_json::from_str(GITLAB_DRAFT_MR).unwrap();
        let pr = parse_mr(&mr).unwrap();

        assert_eq!(pr.number, 7);
        assert!(pr.draft);
        assert!(pr.body.is_none());
        assert_eq!(pr.base.ref_name, "develop");
    }

    #[test]
    fn test_parse_mr_merged() {
        let mr: serde_json::Value = serde_json::from_str(GITLAB_MERGED_MR).unwrap();
        let pr = parse_mr(&mr).unwrap();

        assert_eq!(pr.number, 99);
        assert_eq!(pr.merged_at.as_deref(), Some("2024-06-15T10:30:00Z"));
    }

    #[test]
    fn test_parse_mr_same_project_empty_label() {
        let mr: serde_json::Value = serde_json::from_str(GITLAB_MR_RESPONSE).unwrap();
        let pr = parse_mr(&mr).unwrap();

        // Same-project MRs should have empty head.label (passes build_pr_map filter)
        assert!(pr.head.label.is_empty());
    }

    #[test]
    fn test_parse_mr_fork_gets_label() {
        let mr: serde_json::Value = serde_json::from_str(GITLAB_FORK_MR).unwrap();
        let pr = parse_mr(&mr).unwrap();

        // Fork MRs should get a label so build_pr_map filters them out
        assert_eq!(pr.head.label, "fork-owner:feature");
    }

    #[test]
    fn test_parse_note_user_comment() {
        let note: serde_json::Value = serde_json::from_str(
            r#"{
                "id": 301,
                "body": "Looks good to me!",
                "system": false,
                "author": {"username": "reviewer"}
            }"#,
        )
        .unwrap();
        let comment = parse_note(&note).unwrap();
        assert_eq!(comment.id, 301);
        assert_eq!(comment.body.as_deref(), Some("Looks good to me!"));
    }

    #[test]
    fn test_parse_note_system_note_filtered() {
        let note: serde_json::Value = serde_json::from_str(
            r#"{
                "id": 302,
                "body": "marked as draft",
                "system": true
            }"#,
        )
        .unwrap();
        assert!(parse_note(&note).is_none());
    }

    #[test]
    fn test_parse_note_stack_comment() {
        let note: serde_json::Value = serde_json::from_str(
            r#"{
                "id": 500,
                "body": "<!-- jjpr:stack-info -->\nStack comment content",
                "system": false
            }"#,
        )
        .unwrap();
        let comment = parse_note(&note).unwrap();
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
    fn test_parse_mr_list() {
        let json = format!("[{GITLAB_MR_RESPONSE}, {GITLAB_DRAFT_MR}]");
        let mrs: Vec<serde_json::Value> = serde_json::from_str(&json).unwrap();
        let prs: Vec<PullRequest> = mrs.iter().map(|m| parse_mr(m).unwrap()).collect();

        assert_eq!(prs.len(), 2);
        assert_eq!(prs[0].number, 42);
        assert_eq!(prs[1].number, 7);
    }

    #[test]
    fn test_encode_project_simple() {
        assert_eq!(GitLabForge::encode_project("owner", "repo"), "owner%2Frepo");
    }

    #[test]
    fn test_encode_project_nested_groups() {
        assert_eq!(
            GitLabForge::encode_project("group/subgroup", "repo"),
            "group%2Fsubgroup%2Frepo"
        );
    }

    #[test]
    fn test_pipeline_status_mapping() {
        let cases = vec![
            ("success", ChecksStatus::Pass),
            ("failed", ChecksStatus::Fail),
            ("canceled", ChecksStatus::Fail),
            ("running", ChecksStatus::Pending),
            ("pending", ChecksStatus::Pending),
            ("created", ChecksStatus::Pending),
            ("manual", ChecksStatus::Pending),
        ];

        for (status, expected) in cases {
            let pipeline = serde_json::json!({"status": status});
            let result = parse_pipeline_status(Some(&pipeline));
            assert_eq!(result, expected, "status '{status}' should map correctly");
        }
    }

    #[test]
    fn test_pipeline_status_none_when_empty() {
        assert_eq!(parse_pipeline_status(None), ChecksStatus::None);
    }

    #[test]
    fn test_mergeability_status_mapping() {
        let cases: Vec<(&str, Option<bool>)> = vec![
            ("mergeable", Some(true)),
            ("checking", None),
            ("unchecked", None),
            ("preparing", None),
            ("conflict", Some(false)),
            ("ci_must_pass", Some(false)),
            ("not_approved", Some(false)),
            ("draft_status", Some(false)),
        ];

        for (status, expected) in cases {
            let mr = serde_json::json!({"detailed_merge_status": status});
            let result = parse_mergeability(&mr);
            assert_eq!(
                result.mergeable, expected,
                "detailed_merge_status '{status}' should map correctly"
            );
            assert_eq!(result.mergeable_state, status);
        }
    }

    #[test]
    fn test_mergeability_missing_field() {
        let mr = serde_json::json!({});
        let result = parse_mergeability(&mr);
        assert_eq!(result.mergeable, Some(false));
        assert_eq!(result.mergeable_state, "unknown");
    }

    #[test]
    fn test_approvals_parsing() {
        let approvals_json = r#"{
            "approved_by": [
                {"user": {"id": 1, "username": "alice"}},
                {"user": {"id": 2, "username": "bob"}}
            ]
        }"#;
        let approvals: serde_json::Value = serde_json::from_str(approvals_json).unwrap();
        let count = approvals["approved_by"]
            .as_array()
            .map(|a| a.len() as u32)
            .unwrap_or(0);
        assert_eq!(count, 2);
    }

    #[test]
    fn test_approvals_parsing_empty() {
        let approvals_json = r#"{"approved_by": []}"#;
        let approvals: serde_json::Value = serde_json::from_str(approvals_json).unwrap();
        let count = approvals["approved_by"]
            .as_array()
            .map(|a| a.len() as u32)
            .unwrap_or(0);
        assert_eq!(count, 0);
    }

    #[test]
    fn test_reviewer_state_requested_changes() {
        let reviewers = serde_json::json!([
            {"username": "alice", "state": "approved"},
            {"username": "bob", "state": "requested_changes"}
        ]);
        let has_changes = reviewers.as_array().unwrap().iter().any(|r| {
            r["state"]
                .as_str()
                .is_some_and(|s| s == "requested_changes")
        });
        assert!(has_changes);
    }

    #[test]
    fn test_reviewer_state_all_approved() {
        let reviewers = serde_json::json!([
            {"username": "alice", "state": "approved"},
            {"username": "bob", "state": "approved"}
        ]);
        let has_changes = reviewers.as_array().unwrap().iter().any(|r| {
            r["state"]
                .as_str()
                .is_some_and(|s| s == "requested_changes")
        });
        assert!(!has_changes);
    }

    #[test]
    fn test_parse_mr_extracts_reviewers() {
        let mr: serde_json::Value = serde_json::from_str(
            r#"{
                "iid": 42,
                "web_url": "https://gitlab.com/o/r/-/merge_requests/42",
                "title": "Auth",
                "description": null,
                "target_branch": "main",
                "source_branch": "auth",
                "draft": false,
                "merged_at": null,
                "source_project_id": 1,
                "target_project_id": 1,
                "reviewers": [
                    {"username": "alice", "id": 10},
                    {"username": "bob", "id": 20}
                ]
            }"#,
        )
        .unwrap();
        let pr = parse_mr(&mr).unwrap();
        assert_eq!(pr.requested_reviewers, vec!["alice", "bob"]);
    }

    #[test]
    fn test_parse_mr_no_reviewers() {
        let mr: serde_json::Value = serde_json::from_str(GITLAB_MR_RESPONSE).unwrap();
        let pr = parse_mr(&mr).unwrap();
        assert!(pr.requested_reviewers.is_empty());
    }

    #[test]
    fn test_parse_mr_author_from_username() {
        let mr: serde_json::Value = serde_json::from_str(
            r#"{
                "iid": 42,
                "web_url": "https://gitlab.com/o/r/-/merge_requests/42",
                "title": "Auth",
                "description": null,
                "target_branch": "main",
                "source_branch": "auth",
                "draft": false,
                "merged_at": null,
                "source_project_id": 1,
                "target_project_id": 1,
                "author": {"username": "dana", "id": 7}
            }"#,
        )
        .unwrap();
        assert_eq!(parse_mr(&mr).unwrap().author, "dana");
    }

    #[test]
    fn test_parse_mr_author_missing_degrades_to_empty() {
        let mr: serde_json::Value = serde_json::from_str(GITLAB_MR_RESPONSE).unwrap();
        // GITLAB_MR_RESPONSE has no author field.
        assert_eq!(parse_mr(&mr).unwrap().author, "");
    }

    #[test]
    fn test_reviewer_state_empty_degrades() {
        let reviewers: Vec<serde_json::Value> = vec![];
        let has_changes = reviewers.iter().any(|r| {
            r["state"]
                .as_str()
                .is_some_and(|s| s == "requested_changes")
        });
        assert!(!has_changes);
    }

    fn stub_forge(server: &StubServer) -> GitLabForge {
        GitLabForge::new(ForgeClient::new(
            server.base_url(),
            "tok".to_string(),
            AuthScheme::PrivateToken,
            PaginationStyle::LinkHeader,
        ))
    }

    const MR_LIST: &str = "/projects/o%2Fr/merge_requests?state=all&per_page=100";

    /// The note id alone does not say which MR owns it, so the backend
    /// tries each MR in turn. An MR without an iid is skipped rather than
    /// tried as MR 0, and the first MR that accepts the request ends the
    /// scan.
    #[test]
    fn delete_comment_tries_each_mr_until_one_owns_the_note() {
        let server = StubServer::start(vec![
            route(
                "GET",
                MR_LIST,
                200,
                r#"[{"id":1},{"iid":7},{"iid":8},{"iid":9}]"#,
            ),
            route(
                "DELETE",
                "/projects/o%2Fr/merge_requests/8/notes/5",
                204,
                "",
            ),
        ]);

        stub_forge(&server)
            .delete_comment("o", "r", 5)
            .expect("MR 8 owns the note");

        assert_eq!(
            server.request_lines(),
            vec![
                format!("GET {MR_LIST}"),
                "DELETE /projects/o%2Fr/merge_requests/7/notes/5".to_string(),
                "DELETE /projects/o%2Fr/merge_requests/8/notes/5".to_string(),
            ]
        );
    }

    #[test]
    fn delete_comment_fails_when_no_mr_owns_the_note() {
        let server =
            StubServer::start(vec![route("GET", MR_LIST, 200, r#"[{"iid":7},{"iid":8}]"#)]);

        let err = stub_forge(&server)
            .delete_comment("o", "r", 5)
            .expect_err("every MR answered 404");
        assert!(err.to_string().contains("could not find note 5"), "{err}");
    }

    #[test]
    fn update_comment_puts_the_body_to_the_owning_mr() {
        let server = StubServer::start(vec![
            route("GET", MR_LIST, 200, r#"[{"iid":7}]"#),
            route(
                "PUT",
                "/projects/o%2Fr/merge_requests/7/notes/5",
                200,
                r#"{"id":5}"#,
            ),
        ]);

        stub_forge(&server)
            .update_comment("o", "r", 5, "new text")
            .expect("MR 7 owns the note");

        let put = server
            .requests()
            .into_iter()
            .find(|r| r.method == "PUT")
            .expect("one PUT");
        assert_eq!(put.target, "/projects/o%2Fr/merge_requests/7/notes/5");
        let sent: serde_json::Value = serde_json::from_str(&put.body).expect("JSON body");
        assert_eq!(sent, serde_json::json!({ "body": "new text" }));
    }

    #[test]
    fn get_authenticated_emails_returns_the_confirmed_addresses() {
        let server = StubServer::start(vec![route(
            "GET",
            "/user/emails",
            200,
            r#"[{"email":"a@x.com","confirmed_at":"2021-01-01T00:00:00Z"},
                {"email":"pending@x.com","confirmed_at":null},
                {"email":"b@x.com","confirmed_at":"2022-02-02T00:00:00Z"}]"#,
        )]);

        let emails = stub_forge(&server)
            .get_authenticated_emails()
            .expect("emails");
        assert_eq!(emails, vec!["a@x.com", "b@x.com"]);
        assert_eq!(server.request_lines(), vec!["GET /user/emails"]);
    }

    const MR_7: &str = "/projects/o%2Fr/merge_requests/7";

    /// Serves `get_pr_reviews`' three endpoints. `reviewers: None` leaves
    /// the reviewers endpoint unrouted (404), as on GitLab before 16.3.
    fn reviews_server(merge_status: &str, reviewers: Option<&str>) -> StubServer {
        let mut routes = vec![
            route(
                "GET",
                &format!("{MR_7}/approvals"),
                200,
                r#"{"approved_by":[{"user":{"username":"a"}},{"user":{"username":"b"}}]}"#,
            ),
            route(
                "GET",
                MR_7,
                200,
                &format!(r#"{{"iid":7,"detailed_merge_status":"{merge_status}"}}"#),
            ),
        ];
        if let Some(body) = reviewers {
            routes.push(route("GET", &format!("{MR_7}/reviewers"), 200, body));
        }
        StubServer::start(routes)
    }

    fn reviews(server: &StubServer) -> ReviewSummary {
        stub_forge(server)
            .get_pr_reviews("o", "r", 7)
            .expect("reviews")
    }

    #[test]
    fn get_pr_reviews_mergeable_with_approving_reviewers_requests_no_changes() {
        let server = reviews_server("mergeable", Some(r#"[{"state":"approved"}]"#));
        let summary = reviews(&server);
        assert_eq!(summary.approved_count, 2);
        assert!(!summary.changes_requested);
    }

    /// Before GitLab 16.3 there is no reviewers endpoint; the merge status
    /// alone must still report requested changes.
    #[test]
    fn get_pr_reviews_merge_status_alone_reports_requested_changes() {
        let server = reviews_server("requested_changes", None);
        assert!(reviews(&server).changes_requested);
    }

    #[test]
    fn get_pr_reviews_one_reviewer_requesting_changes_is_enough() {
        let server = reviews_server(
            "mergeable",
            Some(r#"[{"state":"approved"},{"state":"requested_changes"}]"#),
        );
        assert!(reviews(&server).changes_requested);
    }

    #[test]
    fn get_pr_state_reports_merged_only_for_a_merged_mr() {
        for (state, merged) in [("merged", true), ("opened", false), ("closed", false)] {
            let server = StubServer::start(vec![route(
                "GET",
                MR_7,
                200,
                &format!(r#"{{"iid":7,"state":"{state}"}}"#),
            )]);
            let got = stub_forge(&server)
                .get_pr_state("o", "r", 7)
                .expect("state");
            assert_eq!(got.merged, merged, "state {state}");
            assert_eq!(got.state, state);
        }
    }

    /// Issue #10: GitLab filters merged MRs on the server; the head commit is
    /// the MR's `sha`, which survives the source branch's deletion.
    #[test]
    fn list_recently_merged_prs_reads_each_merged_mr_head() {
        let path = "/projects/o%2Fr/merge_requests?state=merged&order_by=updated_at&sort=desc&per_page=100";
        let body = serde_json::json!([
            {"iid": 4, "source_branch": "feat", "target_branch": "main", "sha": "bbb",
             "merged_at": "2026-10-05T00:00:00Z"},
            {"note": "no iid, skipped"}
        ]);
        let server = StubServer::start(vec![route("GET", path, 200, &body.to_string())]);

        let prs = stub_forge(&server)
            .list_recently_merged_prs("o", "r")
            .expect("list");

        assert_eq!(prs.len(), 1);
        assert_eq!((prs[0].number, prs[0].head.sha.as_str()), (4, "bbb"));
        assert_eq!(prs[0].base.ref_name, "main");
        assert_eq!(server.request_lines(), vec![format!("GET {path}")]);
    }

    fn only_request(server: &StubServer) -> (String, serde_json::Value) {
        let reqs = server.requests();
        assert_eq!(reqs.len(), 1, "{reqs:?}");
        let body = serde_json::from_str(&reqs[0].body).unwrap_or(serde_json::Value::Null);
        (format!("{} {}", reqs[0].method, reqs[0].target), body)
    }

    #[test]
    fn list_open_prs_fetches_opened_merge_requests() {
        let path = "/projects/o%2Fr/merge_requests?state=opened&per_page=100";
        let body = format!("[{GITLAB_MR_RESPONSE}]");
        let server = StubServer::start(vec![route("GET", path, 200, &body)]);

        let prs = stub_forge(&server)
            .list_open_prs("o", "r")
            .expect("open mrs");
        assert_eq!(prs.len(), 1);
        assert_eq!(prs[0].number, 42);
        assert_eq!(prs[0].head.ref_name, "auth");
        assert_eq!(server.request_lines(), vec![format!("GET {path}")]);
    }

    #[test]
    fn create_pr_posts_merge_request_with_optional_draft() {
        let path = "/projects/o%2Fr/merge_requests";
        let server = StubServer::start(vec![route("POST", path, 201, GITLAB_MR_RESPONSE)]);

        let pr = stub_forge(&server)
            .create_pr("o", "r", "Title", "Body", "auth", "main", true)
            .expect("created");
        assert_eq!(pr.number, 42);
        assert_eq!(
            only_request(&server),
            (
                format!("POST {path}"),
                serde_json::json!({
                    "title": "Title",
                    "source_branch": "auth",
                    "target_branch": "main",
                    "description": "Body",
                    "draft": true,
                })
            )
        );
    }

    #[test]
    fn update_pr_base_and_body_put_to_merge_request() {
        let server = StubServer::start(vec![route("PUT", MR_7, 200, "{}")]);
        let forge = stub_forge(&server);

        forge
            .update_pr_base("o", "r", 7, "develop")
            .expect("base updated");
        forge
            .update_pr_body("o", "r", 7, "new description")
            .expect("body updated");

        let reqs = server.requests();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].method, "PUT");
        assert_eq!(reqs[0].target, MR_7);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&reqs[0].body).unwrap(),
            serde_json::json!({ "target_branch": "develop" })
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&reqs[1].body).unwrap(),
            serde_json::json!({ "description": "new description" })
        );
    }

    #[test]
    fn request_reviewers_resolves_members_and_external_users() {
        let members_path = "/projects/o%2Fr/members/all?per_page=100";
        let server = StubServer::start(vec![
            route(
                "GET",
                members_path,
                200,
                r#"[{"id":11,"username":"alice"}]"#,
            ),
            route(
                "GET",
                "/users?username=bob",
                200,
                r#"[{"id":12,"username":"bob"}]"#,
            ),
            route("GET", "/users?username=missing", 200, "[]"),
            route("PUT", MR_7, 200, "{}"),
        ]);
        let forge = stub_forge(&server);

        forge
            .request_reviewers("o", "r", 7, &[])
            .expect("empty is a no-op");
        assert!(server.requests().is_empty());

        forge
            .request_reviewers("o", "r", 7, &["alice".to_string(), "bob".to_string()])
            .expect("assigned");
        let put = server.requests().into_iter().last().expect("put");
        assert_eq!(put.method, "PUT");
        assert_eq!(put.target, MR_7);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&put.body).unwrap(),
            serde_json::json!({ "reviewer_ids": [11, 12] })
        );

        let err = forge
            .request_reviewers("o", "r", 7, &["missing".to_string()])
            .expect_err("unknown user fails");
        assert!(err.to_string().contains("not found on GitLab"), "{err}");
    }

    #[test]
    fn list_and_create_comments_use_mr_notes_endpoint() {
        let notes_path = "/projects/o%2Fr/merge_requests/7/notes?per_page=100";
        let create_path = "/projects/o%2Fr/merge_requests/7/notes";
        let server = StubServer::start(vec![
            route(
                "GET",
                notes_path,
                200,
                r#"[{"id":1,"body":"sys","system":true},{"id":2,"body":"real","system":false}]"#,
            ),
            route("POST", create_path, 201, r#"{"id":9,"body":"new note"}"#),
        ]);
        let forge = stub_forge(&server);

        let notes = forge.list_comments("o", "r", 7).expect("notes");
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].id, 2);
        assert_eq!(notes[0].body.as_deref(), Some("real"));

        let created = forge
            .create_comment("o", "r", 7, "new note")
            .expect("created");
        assert_eq!(created.id, 9);
        assert_eq!(created.body.as_deref(), Some("new note"));
    }

    #[test]
    fn get_authenticated_user_reads_username() {
        let server = StubServer::start(vec![route("GET", "/user", 200, r#"{"username":"dana"}"#)]);
        assert_eq!(
            stub_forge(&server).get_authenticated_user().unwrap(),
            "dana"
        );
        assert_eq!(server.request_lines(), vec!["GET /user"]);
    }

    #[test]
    fn base_dismisses_stale_approvals_reads_project_approvals() {
        let path = "/projects/o%2Fr/approvals";
        let server = StubServer::start(vec![
            route("GET", path, 200, r#"{"reset_approvals_on_push":true}"#),
            route("GET", path, 200, r#"{"reset_approvals_on_push":false}"#),
            route("GET", path, 403, "{}"),
        ]);
        let forge = stub_forge(&server);

        assert_eq!(
            forge
                .base_dismisses_stale_approvals("o", "r", "main")
                .unwrap(),
            Some(true)
        );
        assert_eq!(
            forge
                .base_dismisses_stale_approvals("o", "r", "main")
                .unwrap(),
            Some(false)
        );
        assert_eq!(
            forge
                .base_dismisses_stale_approvals("o", "r", "main")
                .unwrap(),
            None
        );
    }

    #[test]
    fn find_merged_pr_queries_merged_mrs_for_branch() {
        let path = "/projects/o%2Fr/merge_requests?source_branch=feat%2Fx&state=merged";
        let server = StubServer::start(vec![
            route(
                "GET",
                path,
                200,
                r#"[{"iid":12,"source_branch":"feat/x","target_branch":"main"}]"#,
            ),
            route("GET", path, 200, "[]"),
        ]);
        let forge = stub_forge(&server);

        let found = forge.find_merged_pr("o", "r", "feat/x").unwrap().unwrap();
        assert_eq!(found.number, 12);
        assert!(forge.find_merged_pr("o", "r", "feat/x").unwrap().is_none());
    }

    #[test]
    fn merge_pr_sends_method_specific_requests() {
        let merge_path = format!("{MR_7}/merge");
        let rebase_path = format!("{MR_7}/rebase");
        let server = StubServer::start(vec![
            route("PUT", &merge_path, 200, "{}"),
            route("PUT", &rebase_path, 200, "{}"),
        ]);
        let forge = stub_forge(&server);

        forge.merge_pr("o", "r", 7, MergeMethod::Squash).unwrap();
        forge.merge_pr("o", "r", 7, MergeMethod::Merge).unwrap();
        forge.merge_pr("o", "r", 7, MergeMethod::Rebase).unwrap();

        let reqs: Vec<(String, serde_json::Value)> = server
            .requests()
            .into_iter()
            .map(|r| {
                (
                    format!("{} {}", r.method, r.target),
                    serde_json::from_str(&r.body).unwrap(),
                )
            })
            .collect();
        assert_eq!(
            reqs,
            vec![
                (
                    format!("PUT {merge_path}"),
                    serde_json::json!({ "squash": true })
                ),
                (
                    format!("PUT {merge_path}"),
                    serde_json::json!({ "squash": false })
                ),
                (format!("PUT {rebase_path}"), serde_json::json!({})),
                (
                    format!("PUT {merge_path}"),
                    serde_json::json!({ "squash": false })
                ),
            ]
        );
    }

    #[test]
    fn get_pr_checks_status_and_mergeability_query_gitlab_endpoints() {
        let pipe_path = "/projects/o%2Fr/pipelines?ref=feat&per_page=1&order_by=id&sort=desc";
        let server = StubServer::start(vec![
            route("GET", pipe_path, 200, r#"[{"status":"success"}]"#),
            route(
                "GET",
                MR_7,
                200,
                r#"{"iid":7,"detailed_merge_status":"mergeable"}"#,
            ),
        ]);
        let forge = stub_forge(&server);

        assert_eq!(
            forge.get_pr_checks_status("o", "r", "feat").unwrap(),
            ChecksStatus::Pass
        );
        let mergeability = forge.get_pr_mergeability("o", "r", 7).unwrap();
        assert_eq!(mergeability.mergeable, Some(true));
        assert_eq!(mergeability.mergeable_state, "mergeable");
    }
}
