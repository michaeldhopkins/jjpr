use std::collections::HashMap;

use anyhow::{Context, Result};

use super::http::{ForgeClient, HttpError, url_encode};
use super::types::{
    ChecksStatus, IssueComment, MergeMethod, PrMergeability, PrState, PrStatusBundle, PullRequest,
    ReviewSummary, Stack,
};
use super::{Forge, pr_ops};

/// GitHub implementation using direct HTTP via `ForgeClient`.
pub struct GitHubForge {
    client: ForgeClient,
}

impl GitHubForge {
    pub fn new(client: ForgeClient) -> Self {
        Self { client }
    }

    /// Classic branch-protection "dismiss stale reviews" via GraphQL.
    /// `Ok(Some(v))` when the branch has a classic protection rule (`v` is its
    /// setting); `Ok(None)` when `branchProtectionRule` is null (ruleset-only or
    /// unprotected — the caller then checks rulesets); `Err` on GraphQL/permission
    /// failure.
    fn classic_protection_dismisses_stale(
        &self,
        owner: &str,
        repo: &str,
        base: &str,
    ) -> Result<Option<bool>> {
        let query = "query($owner:String!,$repo:String!,$ref:String!){ \
             repository(owner:$owner,name:$repo){ ref(qualifiedName:$ref){ \
             branchProtectionRule{ dismissesStaleReviews } } } }";
        let vars = serde_json::json!({
            "owner": owner, "repo": repo, "ref": format!("refs/heads/{base}"),
        });
        let data = self.client.graphql("graphql", query, &vars)?;
        Ok(parse_classic_dismisses(&data))
    }

    /// Effective branch rules (`GET /repos/{o}/{r}/rules/branches/{branch}`),
    /// which include rulesets that the classic GraphQL field omits.
    /// `Ok(Some(true))` if any `pull_request` rule sets
    /// `dismiss_stale_reviews_on_push`; `Ok(Some(false))` if not; `Ok(None)` on a
    /// permission/other error (can't tell).
    fn rules_dismiss_stale(&self, owner: &str, repo: &str, base: &str) -> Result<Option<bool>> {
        let path = format!("repos/{owner}/{repo}/rules/branches/{}", url_encode(base));
        match self.client.get(&path) {
            Ok(value) => Ok(Some(rules_dismiss_stale_on_push(&value))),
            Err(_) => Ok(None),
        }
    }
}

/// Extract `branchProtectionRule.dismissesStaleReviews` from a GraphQL `ref`
/// response. `None` when there's no classic protection rule (the field is null),
/// which the caller treats as "check rulesets instead".
fn parse_classic_dismisses(data: &serde_json::Value) -> Option<bool> {
    data["repository"]["ref"]["branchProtectionRule"]["dismissesStaleReviews"].as_bool()
}

/// Whether the effective-rules array (`GET .../rules/branches/{b}`) contains a
/// `pull_request` rule that dismisses stale reviews on push. Covers rulesets and
/// classic protection alike (GitHub reports both here).
fn rules_dismiss_stale_on_push(rules: &serde_json::Value) -> bool {
    rules.as_array().is_some_and(|rules| {
        rules.iter().any(|r| {
            r["type"] == serde_json::json!("pull_request")
                && r["parameters"]["dismiss_stale_reviews_on_push"].as_bool() == Some(true)
        })
    })
}

/// Parse check-runs and commit status into a `ChecksStatus`.
fn parse_checks_status(
    check_runs: &serde_json::Value,
    commit_status: &serde_json::Value,
) -> ChecksStatus {
    let runs = check_runs["check_runs"]
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or_default();
    let statuses = commit_status["statuses"]
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or_default();

    if runs.is_empty() && statuses.is_empty() {
        return ChecksStatus::None;
    }

    let mut has_pending = false;
    let mut has_failure = false;

    for run in runs {
        match run["conclusion"].as_str() {
            Some("success") | Some("skipped") | Some("neutral") => {}
            None if run["status"].as_str() == Some("in_progress")
                || run["status"].as_str() == Some("queued") =>
            {
                has_pending = true;
            }
            _ => has_failure = true,
        }
    }

    for s in statuses {
        match s["state"].as_str() {
            Some("success") => {}
            Some("pending") => has_pending = true,
            _ => has_failure = true,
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

/// PRs per GraphQL batch query.
///
/// Each PR pulls up to ~200 nodes (100 reviews + 100 check contexts), well
/// under GitHub's 500,000-node ceiling, so this is a latency and
/// error-blast-radius tradeoff rather than a hard limit: one oversized query
/// that trips a node or point limit would strand the whole stack on the slow
/// path, while batches this size still collapse a typical stack to one request.
const GRAPHQL_BATCH_SIZE: usize = 20;

/// The connection page size GitHub allows; asking for more is `EXCESSIVE_PAGINATION`.
const GRAPHQL_PAGE_SIZE: usize = 100;

/// Fields the status view needs, for one PR.
///
/// This asks for the *raw* check and review records rather than GitHub's
/// pre-rolled `statusCheckRollup.state` / `reviewDecision` so the REST parsers
/// below stay the single source of truth for how those roll up. The rollup
/// enums are close to jjpr's own but not identical, and a silent disagreement
/// between the REST and GraphQL paths is worse than a slightly bigger query.
///
/// One deliberate difference from the per-PR path: `commits(last: 1)` resolves
/// the head as it is *now*, whereas the per-PR path pins to the sha carried by
/// the earlier PR-list response. If a PR's head moves between those two calls,
/// this reports the newer commit's checks and the per-PR path reports the older
/// one's. That makes the batch fresher rather than wrong, so it is left alone;
/// pinning would mean threading each PR's oid through a second query root.
const PR_STATUS_FRAGMENT: &str = r"
fragment PrStatus on PullRequest {
  number
  mergeable
  reviews(last: 100) {
    totalCount
    nodes { state author { login } }
  }
  commits(last: 1) {
    nodes {
      commit {
        statusCheckRollup {
          contexts(first: 100) {
            totalCount
            nodes {
              __typename
              ... on CheckRun { conclusion status }
              ... on StatusContext { state }
            }
          }
        }
      }
    }
  }
}
";

/// What a batched GraphQL answer could not fully cover for one PR.
///
/// GraphQL connections cap at 100 per page. Rather than paginate inside the
/// batch (which would serialize the very round trips the batch exists to
/// collapse), an over-100 connection is recorded here and refilled from REST,
/// which paginates without limit.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Truncation {
    reviews: bool,
    checks: bool,
}

/// Re-shape GraphQL check contexts into the REST payloads `parse_checks_status`
/// expects, so both paths share one set of precedence rules.
///
/// GraphQL spells its enums in SCREAMING_CASE (`IN_PROGRESS`) where REST uses
/// snake_case (`in_progress`); lowercasing is the whole translation, and it is
/// exact for every value of `CheckRun.conclusion`, `CheckRun.status`, and
/// `StatusContext.state`.
fn contexts_to_rest_shape(
    contexts: &[serde_json::Value],
) -> (serde_json::Value, serde_json::Value) {
    let mut check_runs = Vec::new();
    let mut statuses = Vec::new();

    for context in contexts {
        match context["__typename"].as_str() {
            Some("CheckRun") => check_runs.push(serde_json::json!({
                // A null conclusion is meaningful — it is how an in-flight run
                // is distinguished from a finished one — so it must stay null.
                "conclusion": context["conclusion"].as_str().map(str::to_lowercase),
                "status": context["status"].as_str().map(str::to_lowercase),
            })),
            Some("StatusContext") => statuses.push(serde_json::json!({
                "state": context["state"].as_str().map(str::to_lowercase),
            })),
            _ => {}
        }
    }

    (
        serde_json::json!({ "check_runs": check_runs }),
        serde_json::json!({ "statuses": statuses }),
    )
}

/// Re-shape GraphQL review nodes into the REST payload `parse_review_summary`
/// expects. GraphQL nests the author under `author`, REST under `user`; the
/// state enum spellings are already identical.
fn reviews_to_rest_shape(nodes: &[serde_json::Value]) -> Vec<serde_json::Value> {
    nodes
        .iter()
        .map(|review| {
            serde_json::json!({
                "user": { "login": review["author"]["login"].as_str().unwrap_or_default() },
                "state": review["state"].as_str().unwrap_or_default(),
            })
        })
        .collect()
}

/// Map GraphQL's `MergeableState` onto the REST-shaped tri-state.
///
/// `mergeable_state` has no GraphQL counterpart without a preview-only field,
/// and nothing branches on it, so it is synthesized here the same way the
/// Forgejo backend synthesizes its own.
fn parse_graphql_mergeability(node: &serde_json::Value) -> Option<PrMergeability> {
    let (mergeable, state) = match node["mergeable"].as_str()? {
        "MERGEABLE" => (Some(true), "clean"),
        "CONFLICTING" => (Some(false), "dirty"),
        // UNKNOWN means GitHub has not finished computing the merge commit yet.
        "UNKNOWN" => (None, "unknown"),
        _ => return None,
    };
    Some(PrMergeability {
        mergeable,
        mergeable_state: state.to_string(),
    })
}

/// Pull one PR's bundle out of a GraphQL node, noting anything truncated.
fn parse_graphql_pr(node: &serde_json::Value) -> (PrStatusBundle, Truncation) {
    let mut truncation = Truncation::default();

    let reviews = node["reviews"]["nodes"].as_array().map(|nodes| {
        if node["reviews"]["totalCount"].as_u64().unwrap_or(0) > GRAPHQL_PAGE_SIZE as u64 {
            truncation.reviews = true;
        }
        parse_review_summary(&reviews_to_rest_shape(nodes))
    });

    // A commit with no CI at all has a null rollup, which is not truncation —
    // it is a genuine "no checks", and parse_checks_status maps empty to None.
    let rollup = &node["commits"]["nodes"][0]["commit"]["statusCheckRollup"];
    let checks = if rollup.is_null() {
        Some(ChecksStatus::None)
    } else {
        rollup["contexts"]["nodes"].as_array().map(|contexts| {
            if rollup["contexts"]["totalCount"].as_u64().unwrap_or(0) > GRAPHQL_PAGE_SIZE as u64 {
                truncation.checks = true;
            }
            let (check_runs, status) = contexts_to_rest_shape(contexts);
            parse_checks_status(&check_runs, &status)
        })
    };

    (
        PrStatusBundle {
            mergeability: parse_graphql_mergeability(node),
            checks,
            reviews,
        },
        truncation,
    )
}

/// Build one aliased query covering every PR in the batch.
///
/// Owner and repo travel as variables so they cannot break out of the query;
/// PR numbers are `u64`, so interpolating them is safe by construction.
fn build_batch_query(numbers: &[u64]) -> String {
    let mut query = String::from(
        "query($owner: String!, $repo: String!) {\n  repository(owner: $owner, name: $repo) {\n",
    );
    for (i, number) in numbers.iter().enumerate() {
        query.push_str(&format!(
            "    pr{i}: pullRequest(number: {number}) {{ ...PrStatus }}\n"
        ));
    }
    query.push_str("  }\n}\n");
    query.push_str(PR_STATUS_FRAGMENT);
    query
}

/// Track each reviewer's latest meaningful review state.
/// COMMENTED and PENDING don't change approval status on GitHub,
/// so we skip them to avoid overwriting a valid APPROVED state.
fn parse_review_summary(reviews: &[serde_json::Value]) -> ReviewSummary {
    let mut latest: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for review in reviews {
        let user = review["user"]["login"].as_str().unwrap_or_default();
        let state = review["state"].as_str().unwrap_or_default();
        if !user.is_empty() && matches!(state, "APPROVED" | "CHANGES_REQUESTED" | "DISMISSED") {
            latest.insert(user.to_string(), state.to_string());
        }
    }

    let approved_count = latest.values().filter(|s| *s == "APPROVED").count() as u32;
    let changes_requested = latest.values().any(|s| s == "CHANGES_REQUESTED");

    ReviewSummary {
        approved_count,
        changes_requested,
    }
}

impl Forge for GitHubForge {
    fn list_open_prs(&self, owner: &str, repo: &str) -> Result<Vec<PullRequest>> {
        let path = format!("repos/{owner}/{repo}/pulls?state=open&per_page=100");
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
        let mut json_body = serde_json::json!({
            "title": title,
            "head": head,
            "base": base,
            "body": body,
        });
        if draft {
            json_body["draft"] = serde_json::json!(true);
        }
        let output = self.client.post(&path, &json_body)?;
        serde_json::from_value(output).context("failed to parse created PR response")
    }

    fn update_pr_base(&self, owner: &str, repo: &str, number: u64, base: &str) -> Result<()> {
        let path = format!("repos/{owner}/{repo}/pulls/{number}");
        self.client
            .patch(&path, &serde_json::json!({ "base": base }))?;
        Ok(())
    }

    fn request_reviewers(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
        reviewers: &[String],
    ) -> Result<()> {
        pr_ops::github::reviewers(&self.client, (owner, repo, number), reviewers, true)
    }

    fn list_comments(&self, owner: &str, repo: &str, number: u64) -> Result<Vec<IssueComment>> {
        let path = format!("repos/{owner}/{repo}/issues/{number}/comments?per_page=100");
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
        let output = self
            .client
            .post(&path, &serde_json::json!({ "body": body }))?;
        serde_json::from_value(output).context("failed to parse created comment response")
    }

    fn update_comment(&self, owner: &str, repo: &str, comment_id: u64, body: &str) -> Result<()> {
        let path = format!("repos/{owner}/{repo}/issues/comments/{comment_id}");
        self.client
            .patch(&path, &serde_json::json!({ "body": body }))?;
        Ok(())
    }

    fn delete_comment(&self, owner: &str, repo: &str, comment_id: u64) -> Result<()> {
        let path = format!("repos/{owner}/{repo}/issues/comments/{comment_id}");
        self.client.delete(&path)
    }

    fn update_pr_body(&self, owner: &str, repo: &str, number: u64, body: &str) -> Result<()> {
        let path = format!("repos/{owner}/{repo}/pulls/{number}");
        self.client
            .patch(&path, &serde_json::json!({ "body": body }))?;
        Ok(())
    }

    fn mark_pr_ready(&self, owner: &str, repo: &str, number: u64) -> Result<()> {
        pr_ops::github::set_draft(&self.client, owner, repo, number, false)
    }

    fn find_merged_pr(&self, owner: &str, repo: &str, head: &str) -> Result<Option<PullRequest>> {
        super::merged::github_by_head(&self.client, owner, repo, head)
    }
    fn list_recently_merged_prs(&self, owner: &str, repo: &str) -> Result<Vec<PullRequest>> {
        super::merged::github(&self.client, owner, repo)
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

    fn get_stack(&self, owner: &str, repo: &str, stack_number: u64) -> Result<Option<Stack>> {
        let path = format!("repos/{owner}/{repo}/stacks/{stack_number}");
        match self.client.get(&path) {
            Ok(value) => {
                let stack = serde_json::from_value(value)
                    .context("failed to parse native stack response")?;
                Ok(Some(stack))
            }
            // Treated as "not visible" rather than an error. Note this covers
            // two indistinguishable cases: the feature being unavailable, and
            // the token not being able to see the repo. Callers must not report
            // it as the former.
            Err(e) => match e.downcast_ref::<HttpError>() {
                Some(http) if http.status == 404 => Ok(None),
                _ => Err(e),
            },
        }
    }

    fn base_dismisses_stale_approvals(
        &self,
        owner: &str,
        repo: &str,
        base_branch: &str,
    ) -> Result<Option<bool>> {
        // Primary: classic branch protection via GraphQL (one cheap field).
        if let Ok(Some(v)) = self.classic_protection_dismisses_stale(owner, repo, base_branch) {
            return Ok(Some(v));
        }
        // Fallback (also covers the GraphQL-error and no-classic-rule cases):
        // effective branch rules, which include rulesets. Errors map to None.
        Ok(self
            .rules_dismiss_stale(owner, repo, base_branch)
            .unwrap_or(None))
    }

    fn merge_pr(&self, owner: &str, repo: &str, number: u64, method: MergeMethod) -> Result<()> {
        let path = format!("repos/{owner}/{repo}/pulls/{number}/merge");
        self.client.put(
            &path,
            &serde_json::json!({ "merge_method": method.to_string() }),
        )?;
        Ok(())
    }

    fn batch_pr_status(
        &self,
        owner: &str,
        repo: &str,
        prs: &[(u64, String)],
    ) -> Option<HashMap<u64, PrStatusBundle>> {
        if prs.is_empty() {
            return None;
        }

        let chunks: Vec<Vec<(u64, String)>> = prs
            .chunks(GRAPHQL_BATCH_SIZE)
            .map(<[(u64, String)]>::to_vec)
            .collect();

        // Chunks are independent queries, so overlap them; a stack big enough to
        // need several is exactly the case that hurts most serially.
        let results = crate::parallel::map_bounded(
            &chunks,
            crate::parallel::MAX_CONCURRENT_REQUESTS,
            |chunk| {
                let numbers: Vec<u64> = chunk.iter().map(|(n, _)| *n).collect();
                let query = build_batch_query(&numbers);
                let data = self.client.graphql(
                    "graphql",
                    &query,
                    &serde_json::json!({ "owner": owner, "repo": repo }),
                )?;

                let mut bundles = Vec::new();
                for (i, (number, head)) in chunk.iter().enumerate() {
                    let node = &data["repository"][format!("pr{i}")];
                    if node.is_null() {
                        anyhow::bail!("GraphQL response missing pr{i} (PR #{number})");
                    }
                    let (bundle, truncation) = parse_graphql_pr(node);
                    bundles.push((*number, head.clone(), bundle, truncation));
                }
                Ok::<_, anyhow::Error>(bundles)
            },
        );

        // Any failure — a rejected token, SAML, a rate limit, an undocumented
        // error type, a query bug — drops the whole stack to the per-PR REST
        // path. REST is the reference implementation and produces the better
        // diagnostics, so the cost of being wrong here is latency, not accuracy.
        let mut collected = Vec::new();
        for result in results {
            match result {
                Ok(bundles) => collected.extend(bundles),
                Err(e) => {
                    crate::verbose::graphql_fallback(&e);
                    return None;
                }
            }
        }

        // GraphQL connections stop at 100. Refill the few PRs that overflowed
        // from REST, in parallel, rather than paginating inside the batch.
        let needs_refill: Vec<(u64, String, Truncation)> = collected
            .iter()
            .filter(|(_, _, _, t)| t.reviews || t.checks)
            .map(|(n, head, _, t)| (*n, head.clone(), *t))
            .collect();
        crate::verbose::graphql_refill(needs_refill.len());

        let refilled: HashMap<u64, (Option<ReviewSummary>, Option<ChecksStatus>)> =
            if needs_refill.is_empty() {
                HashMap::new()
            } else {
                crate::parallel::map_bounded(
                    &needs_refill,
                    crate::parallel::MAX_CONCURRENT_REQUESTS,
                    |(number, head, truncation)| {
                        let reviews = truncation
                            .reviews
                            .then(|| self.get_pr_reviews(owner, repo, *number).ok())
                            .flatten();
                        let checks = truncation
                            .checks
                            .then(|| self.get_pr_checks_status(owner, repo, head).ok())
                            .flatten();
                        (*number, (reviews, checks))
                    },
                )
                .into_iter()
                .collect()
            };

        let mut map = HashMap::new();
        for (number, _, mut bundle, _) in collected {
            if let Some((reviews, checks)) = refilled.get(&number) {
                // Keep the batched value when the REST refill itself failed:
                // a truncated summary still beats no summary.
                if let Some(reviews) = reviews {
                    bundle.reviews = Some(reviews.clone());
                }
                if let Some(checks) = checks {
                    bundle.checks = Some(checks.clone());
                }
            }
            map.insert(number, bundle);
        }
        Some(map)
    }

    fn get_pr_checks_status(
        &self,
        owner: &str,
        repo: &str,
        head_ref: &str,
    ) -> Result<ChecksStatus> {
        let encoded_ref = super::http::url_encode(head_ref);

        // Both endpoints wrap their array in an envelope and default to 30 per
        // page. Reading only the first page let a failing check outside it pass
        // as green — and `jjpr merge` gates on this when CI is required — so ask
        // for the largest page and follow the Link header for the rest.
        let check_runs_path =
            format!("repos/{owner}/{repo}/commits/{encoded_ref}/check-runs?per_page=100");
        let check_runs = self
            .client
            .get_paginated_envelope(&check_runs_path, "check_runs")?;

        let status_path = format!("repos/{owner}/{repo}/commits/{encoded_ref}/status?per_page=100");
        let statuses = self
            .client
            .get_paginated_envelope(&status_path, "statuses")?;

        Ok(parse_checks_status(
            &serde_json::json!({ "check_runs": check_runs }),
            &serde_json::json!({ "statuses": statuses }),
        ))
    }

    fn get_pr_reviews(&self, owner: &str, repo: &str, number: u64) -> Result<ReviewSummary> {
        let path = format!("repos/{owner}/{repo}/pulls/{number}/reviews?per_page=100");
        let items = self.client.get_paginated(&path)?;
        Ok(parse_review_summary(&items))
    }

    fn get_pr_state(&self, owner: &str, repo: &str, number: u64) -> Result<PrState> {
        let path = format!("repos/{owner}/{repo}/pulls/{number}");
        Ok(pr_ops::github::state(&self.client.get(&path)?))
    }
    fn get_pr(&self, owner: &str, repo: &str, number: u64) -> Result<(PullRequest, PrState)> {
        pr_ops::github::get_pr(&self.client, owner, repo, number)
    }
    fn close_pr(&self, owner: &str, repo: &str, number: u64) -> Result<()> {
        pr_ops::github::set_state(&self.client, owner, repo, number, "closed")
    }
    fn reopen_pr(&self, owner: &str, repo: &str, number: u64) -> Result<()> {
        pr_ops::github::set_state(&self.client, owner, repo, number, "open")
    }
    fn convert_to_draft(&self, owner: &str, repo: &str, number: u64) -> Result<()> {
        pr_ops::github::set_draft(&self.client, owner, repo, number, true)
    }
    fn remove_reviewers(&self, owner: &str, repo: &str, number: u64, who: &[String]) -> Result<()> {
        pr_ops::github::reviewers(&self.client, (owner, repo, number), who, false)
    }
    fn get_branch_head(&self, owner: &str, repo: &str, branch: &str) -> Result<Option<String>> {
        pr_ops::github::branch_head(&self.client, owner, repo, branch)
    }

    fn get_pr_mergeability(&self, owner: &str, repo: &str, number: u64) -> Result<PrMergeability> {
        let path = format!("repos/{owner}/{repo}/pulls/{number}");
        let pr = self.client.get(&path)?;

        let mergeable = pr["mergeable"].as_bool();
        let mergeable_state = pr["mergeable_state"]
            .as_str()
            .unwrap_or("unknown")
            .to_string();

        Ok(PrMergeability {
            mergeable,
            mergeable_state,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge::test_server::{StubServer, route};
    use crate::forge::{AuthScheme, PaginationStyle};

    /// A real `GET /repos/{owner}/{repo}/stacks/{n}` payload (captured live,
    /// SHAs truncated) for a **partially merged** stack: PR 353 has landed and
    /// 354 is still open. That shape is the point. A merged member stays in the
    /// stack, so anything asking "what would merging land" has to tell a landed
    /// PR from a closed-unmerged one rather than treating "closed" as fatal.
    const STACK_JSON: &str = r#"{"id":94565,"number":355,"node_id":"PRS_kwDORPJ1DM4AAXFl","url":"https://api.github.com/repos/michaeldhopkins/forge-e2e-sandbox/stacks/355","base":{"ref":"main"},"open":true,"created_at":"2026-08-01T04:04:03Z","pull_requests":[{"number":353,"state":"closed","draft":false,"merged_at":"2026-08-01T04:06:41Z","title":"fix0731 a","html_url":"https://github.com/michaeldhopkins/forge-e2e-sandbox/pull/353","head":{"ref":"fix0731-a","sha":"f24f394275ab"},"base":{"ref":"main","sha":"6a412bc6bfea"},"user":{"login":"michaeldhopkins"}},{"number":354,"state":"open","draft":false,"merged_at":null,"title":"fix0731 b","html_url":"https://github.com/michaeldhopkins/forge-e2e-sandbox/pull/354","head":{"ref":"fix0731-b","sha":"8bf5f5f34cfe"},"base":{"ref":"main","sha":"8795b3b8df6d"},"user":{"login":"michaeldhopkins"}}]}"#;

    #[test]
    fn stack_payload_deserializes_with_members_bottom_to_top() {
        let stack: Stack = serde_json::from_str(STACK_JSON).unwrap();
        assert_eq!(stack.number, 355);
        assert!(stack.open, "still open while any member is unmerged");
        assert_eq!(stack.base.expect("base present").ref_name, "main");

        let numbers: Vec<u64> = stack.pull_requests.iter().map(|p| p.number).collect();
        assert_eq!(numbers, vec![353, 354], "bottom to top");

        // The distinction a merge pre-flight turns on.
        let landed = &stack.pull_requests[0];
        assert!(landed.is_merged());
        assert!(
            !landed.is_closed_unmerged(),
            "closed BUT merged is not a blocker"
        );
        assert!(!landed.would_block_merge());

        let open = &stack.pull_requests[1];
        assert!(!open.is_merged());
        assert!(!open.would_block_merge());
        // The single-stack GET carries per-member base; the list endpoint does not.
        assert_eq!(open.base.as_ref().expect("base present").ref_name, "main");
    }

    // A member closed without merging poisons the whole stack: GitHub fails the
    // merge at poll time without naming it, so jjpr has to find it.
    #[test]
    fn a_closed_unmerged_member_is_recognised_as_a_blocker() {
        let json = r#"{"number":9,"pull_requests":[
            {"number":1,"state":"closed","merged_at":"2026-08-01T00:00:00Z"},
            {"number":2,"state":"closed","merged_at":null},
            {"number":3,"state":"open","draft":true}
        ]}"#;
        let stack: Stack = serde_json::from_str(json).unwrap();
        // Scoped to what each merge would actually land. Verified live: with a
        // draft above the target, the merge succeeds — so checking every member
        // would report blockers that do not block.
        assert!(stack.blocker_for(1).is_none(), "nothing below #1 blocks it");
        assert_eq!(
            stack.blocker_for(2).map(|p| p.number),
            Some(2),
            "#2 is closed-unmerged, so it blocks its own merge"
        );
        assert_eq!(
            stack.blocker_for(3).map(|p| p.number),
            Some(2),
            "merging #3 lands #2 as well, so #2 blocks it and is named"
        );
        assert!(stack.blocker_for(999).is_none(), "not a member");

        // The merged member is never a blocker.
        assert!(!stack.pull_requests[0].would_block_merge());
    }

    // The range a merge lands, which is what any gate has to apply to.
    #[test]
    fn members_landed_by_is_bottom_up_and_inclusive() {
        let json = r#"{"number":9,"pull_requests":[
            {"number":1,"state":"open"},{"number":2,"state":"open"},{"number":3,"state":"open"}
        ]}"#;
        let stack: Stack = serde_json::from_str(json).unwrap();
        let nums = |t| {
            stack
                .members_landed_by(t)
                .map(|m| m.iter().map(|p| p.number).collect::<Vec<_>>())
        };
        assert_eq!(nums(1), Some(vec![1]));
        assert_eq!(nums(2), Some(vec![1, 2]));
        assert_eq!(nums(3), Some(vec![1, 2, 3]));
        assert_eq!(nums(4), None, "not a member");
    }

    // Preview-grade schema: a shrinking payload must not fail the parse.
    #[test]
    fn a_partial_stack_payload_still_parses() {
        let stack: Stack = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!(stack.number, 0);
        assert!(stack.base.is_none());
        assert!(stack.pull_requests.is_empty());
    }

    // A ref object that is PRESENT but has lost its `ref` key. `#[serde(default)]`
    // does not cover this: the field is there, so serde descends into it and hits a
    // required `ref_name`, which used to abandon the whole payload with
    // `missing field \`ref\``. The tests above all drop keys ENTIRELY, so none of
    // them produced this shape — the `forge_payload` fuzz target did, on its first
    // run, by pruning nested keys as well as top-level ones.
    #[test]
    fn a_ref_object_missing_its_ref_key_degrades_to_none() {
        let stack: Stack = serde_json::from_str(
            r#"{"number":7,"base":{},"pull_requests":[{"number":8,"base":{},"head":{"sha":"abc"}}]}"#,
        )
        .expect("a malformed nested ref must not fail the whole stack payload");

        assert_eq!(stack.number, 7, "the rest of the payload still parses");
        assert!(stack.base.is_none(), "the malformed base degrades to None");

        let member = &stack.pull_requests[0];
        assert_eq!(member.number, 8);
        assert!(member.base.is_none());
        assert!(
            member.head.is_none(),
            "present but missing `ref` is still None"
        );
    }

    // The strictness that stays. A pull request is served by a STABLE API, so a
    // payload with no usable base is a broken response, not a preview-grade one —
    // failing loudly beats silently retargeting a PR at "".
    #[test]
    fn a_pull_request_with_a_malformed_base_still_fails_loudly() {
        let result = serde_json::from_str::<PullRequest>(
            r#"{"number":1,"html_url":"u","title":"t","base":{},"head":{"ref":"h"}}"#,
        );
        assert!(
            result.is_err(),
            "PullRequest::base must stay strict; only the preview-grade types are lenient"
        );
    }

    /// The `stack` object GitHub embeds on a pull request payload (captured
    /// live from `GET /pulls/227` on stack 229). Deliberately the *lean* shape:
    /// it carries `position`/`size` that the `/stacks` resource does not, and
    /// carries no URL of any kind.
    const PR_WITH_STACK_JSON: &str = r#"{
        "number": 227,
        "html_url": "https://github.com/o/r/pull/227",
        "title": "us layer c",
        "body": null,
        "base": { "ref": "us0730-b" },
        "head": { "ref": "us0730-c" },
        "stack": {
            "base": { "ref": "main", "sha": "7a0f7401c5746b0a737b6eaedd9489e99b20a0aa" },
            "id": 67362,
            "number": 229,
            "position": 3,
            "size": 4
        }
    }"#;

    #[test]
    fn embedded_stack_object_deserializes_from_a_real_pr_payload() {
        let pr: PullRequest = serde_json::from_str(PR_WITH_STACK_JSON).unwrap();
        let stack = pr.stack.expect("stack should be present");
        assert_eq!(stack.number, 229);
        assert_eq!((stack.position, stack.size), (3, 4));
        // The stack's ultimate target, not this PR's immediate base.
        assert_eq!(
            stack
                .base
                .expect("base present in the real payload")
                .ref_name,
            "main"
        );
        assert_eq!(pr.base.ref_name, "us0730-b");
    }

    // Every other forge, and every unstacked GitHub PR, simply omits the field.
    #[test]
    fn a_pr_without_a_stack_field_parses_as_unstacked() {
        let json = r#"{
            "number": 1, "html_url": "u", "title": "t", "body": null,
            "base": { "ref": "main" }, "head": { "ref": "feat" }
        }"#;
        let pr: PullRequest = serde_json::from_str(json).unwrap();
        assert!(pr.stack.is_none());
    }

    // The schema is preview-grade and rides on the payload for every PR jjpr
    // reads. A field GitHub stops sending must degrade the message, not fail the
    // parse — a failed parse takes list_open_prs down and breaks the whole repo.
    // Critically, the stack must still be detected, so the merge block still fires.
    #[test]
    fn a_stack_object_missing_fields_still_parses_and_still_signals_a_stack() {
        let json = r#"{
            "number": 1, "html_url": "u", "title": "t", "body": null,
            "base": { "ref": "main" }, "head": { "ref": "feat" },
            "stack": { "number": 223 }
        }"#;
        let pr: PullRequest = serde_json::from_str(json).unwrap();
        let stack = pr
            .stack
            .expect("a partial stack object must still be detected");
        assert_eq!(stack.number, 223);
        assert!(stack.base.is_none());
        assert_eq!((stack.position, stack.size), (0, 0));
    }

    // The degenerate case: even an empty object means "this PR is stacked".
    #[test]
    fn an_empty_stack_object_still_signals_a_stack() {
        let json = r#"{
            "number": 1, "html_url": "u", "title": "t", "body": null,
            "base": { "ref": "main" }, "head": { "ref": "feat" }, "stack": {}
        }"#;
        let pr: PullRequest = serde_json::from_str(json).unwrap();
        assert!(
            pr.stack.is_some(),
            "an unparseable-but-present stack must not read as unstacked; \
             that would let jjpr attempt a merge GitHub will reject"
        );
    }

    // Unknown/extra fields are expected on a preview schema and must be ignored.
    #[test]
    fn unknown_fields_on_the_stack_object_are_tolerated() {
        let json = r#"{
            "number": 1, "html_url": "u", "title": "t", "body": null,
            "base": { "ref": "main" }, "head": { "ref": "feat" },
            "stack": { "number": 223, "position": 1, "size": 2, "future_field": {"a": 1} }
        }"#;
        let pr: PullRequest = serde_json::from_str(json).unwrap();
        assert_eq!(pr.stack.expect("present").number, 223);
    }

    // GitHub sends an explicit null for an unstacked PR, which must not error.
    #[test]
    fn an_explicit_null_stack_parses_as_unstacked() {
        let json = r#"{
            "number": 1, "html_url": "u", "title": "t", "body": null,
            "base": { "ref": "main" }, "head": { "ref": "feat" }, "stack": null
        }"#;
        let pr: PullRequest = serde_json::from_str(json).unwrap();
        assert!(pr.stack.is_none());
    }

    #[test]
    fn classic_dismisses_reads_branch_protection_rule() {
        // Protected + dismiss on.
        let on = serde_json::json!({"repository":{"ref":{"branchProtectionRule":{"dismissesStaleReviews":true}}}});
        assert_eq!(parse_classic_dismisses(&on), Some(true));
        // Protected + dismiss off.
        let off = serde_json::json!({"repository":{"ref":{"branchProtectionRule":{"dismissesStaleReviews":false}}}});
        assert_eq!(parse_classic_dismisses(&off), Some(false));
        // No classic rule (null under rulesets / unprotected) → None ⇒ check rulesets.
        let none = serde_json::json!({"repository":{"ref":{"branchProtectionRule":null}}});
        assert_eq!(parse_classic_dismisses(&none), None);
        // Missing branch (ref null) → None.
        let missing = serde_json::json!({"repository":{"ref":null}});
        assert_eq!(parse_classic_dismisses(&missing), None);
    }

    #[test]
    fn rules_dismiss_reads_pull_request_rule_param() {
        let with = serde_json::json!([
            {"type":"required_status_checks","parameters":{}},
            {"type":"pull_request","parameters":{"dismiss_stale_reviews_on_push":true,"required_approving_review_count":1}}
        ]);
        assert!(rules_dismiss_stale_on_push(&with));
        let without = serde_json::json!([
            {"type":"pull_request","parameters":{"dismiss_stale_reviews_on_push":false}}
        ]);
        assert!(!rules_dismiss_stale_on_push(&without));
        // No rules at all → false.
        assert!(!rules_dismiss_stale_on_push(&serde_json::json!([])));
    }

    /// Build a GraphQL CheckRun context node.
    fn check_run(conclusion: Option<&str>, status: &str) -> serde_json::Value {
        serde_json::json!({
            "__typename": "CheckRun",
            "conclusion": conclusion,
            "status": status,
        })
    }

    /// Build a GraphQL StatusContext node.
    fn status_context(state: &str) -> serde_json::Value {
        serde_json::json!({ "__typename": "StatusContext", "state": state })
    }

    fn graphql_pr(reviews: serde_json::Value, rollup: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "number": 1,
            "mergeable": "MERGEABLE",
            "reviews": reviews,
            "commits": { "nodes": [ { "commit": { "statusCheckRollup": rollup } } ] },
        })
    }

    fn rollup(nodes: Vec<serde_json::Value>, total: u64) -> serde_json::Value {
        serde_json::json!({ "contexts": { "totalCount": total, "nodes": nodes } })
    }

    // The batched and per-PR paths must agree exactly. These pin the GraphQL
    // enum spellings onto the REST vocabulary that parse_checks_status expects;
    // a drift here would show a green stack that REST calls red.
    #[test]
    fn graphql_check_enums_lower_into_rest_vocabulary() {
        let (check_runs, statuses) = contexts_to_rest_shape(&[
            check_run(Some("SUCCESS"), "COMPLETED"),
            check_run(None, "IN_PROGRESS"),
            check_run(None, "QUEUED"),
            status_context("PENDING"),
        ]);
        assert_eq!(
            check_runs["check_runs"],
            serde_json::json!([
                {"conclusion": "success", "status": "completed"},
                {"conclusion": null, "status": "in_progress"},
                {"conclusion": null, "status": "queued"},
            ])
        );
        assert_eq!(
            statuses["statuses"],
            serde_json::json!([{"state": "pending"}])
        );
    }

    #[test]
    fn graphql_and_rest_agree_on_every_checks_outcome() {
        // (GraphQL contexts, equivalent REST payloads, expected)
        let cases: Vec<(
            Vec<serde_json::Value>,
            serde_json::Value,
            serde_json::Value,
            ChecksStatus,
        )> = vec![
            (
                vec![
                    check_run(Some("SUCCESS"), "COMPLETED"),
                    check_run(Some("SKIPPED"), "COMPLETED"),
                    check_run(Some("NEUTRAL"), "COMPLETED"),
                ],
                serde_json::json!({"check_runs": [{"conclusion": "success", "status": "completed"}, {"conclusion": "skipped", "status": "completed"}, {"conclusion": "neutral", "status": "completed"}]}),
                serde_json::json!({"statuses": []}),
                ChecksStatus::Pass,
            ),
            (
                vec![
                    check_run(Some("SUCCESS"), "COMPLETED"),
                    check_run(None, "IN_PROGRESS"),
                ],
                serde_json::json!({"check_runs": [{"conclusion": "success", "status": "completed"}, {"conclusion": null, "status": "in_progress"}]}),
                serde_json::json!({"statuses": []}),
                ChecksStatus::Pending,
            ),
            (
                vec![check_run(Some("FAILURE"), "COMPLETED")],
                serde_json::json!({"check_runs": [{"conclusion": "failure", "status": "completed"}]}),
                serde_json::json!({"statuses": []}),
                ChecksStatus::Fail,
            ),
            // A failure outranks a pending run regardless of order.
            (
                vec![
                    check_run(None, "QUEUED"),
                    check_run(Some("TIMED_OUT"), "COMPLETED"),
                ],
                serde_json::json!({"check_runs": [{"conclusion": null, "status": "queued"}, {"conclusion": "timed_out", "status": "completed"}]}),
                serde_json::json!({"statuses": []}),
                ChecksStatus::Fail,
            ),
            // ACTION_REQUIRED is a failure to jjpr, not a pass.
            (
                vec![check_run(Some("ACTION_REQUIRED"), "COMPLETED")],
                serde_json::json!({"check_runs": [{"conclusion": "action_required", "status": "completed"}]}),
                serde_json::json!({"statuses": []}),
                ChecksStatus::Fail,
            ),
            (
                vec![status_context("SUCCESS"), status_context("ERROR")],
                serde_json::json!({"check_runs": []}),
                serde_json::json!({"statuses": [{"state": "success"}, {"state": "error"}]}),
                ChecksStatus::Fail,
            ),
            (
                vec![],
                serde_json::json!({"check_runs": []}),
                serde_json::json!({"statuses": []}),
                ChecksStatus::None,
            ),
        ];

        for (contexts, rest_runs, rest_statuses, expected) in cases {
            let (gql_runs, gql_statuses) = contexts_to_rest_shape(&contexts);
            let via_graphql = parse_checks_status(&gql_runs, &gql_statuses);
            let via_rest = parse_checks_status(&rest_runs, &rest_statuses);
            assert_eq!(via_graphql, expected, "graphql path wrong for {contexts:?}");
            assert_eq!(via_rest, expected, "rest path wrong for {contexts:?}");
            assert_eq!(via_graphql, via_rest, "paths disagree for {contexts:?}");
        }
    }

    #[test]
    fn graphql_reviews_reshape_to_rest_and_keep_last_state_per_user() {
        let nodes = vec![
            serde_json::json!({"state": "APPROVED", "author": {"login": "ana"}}),
            serde_json::json!({"state": "COMMENTED", "author": {"login": "ana"}}),
            serde_json::json!({"state": "CHANGES_REQUESTED", "author": {"login": "bo"}}),
        ];
        let summary = parse_review_summary(&reviews_to_rest_shape(&nodes));
        // COMMENTED must not clobber ana's approval.
        assert_eq!(summary.approved_count, 1);
        assert!(summary.changes_requested);
    }

    #[test]
    fn graphql_review_with_null_author_does_not_panic() {
        // A review from a deleted account has a null author.
        let nodes = vec![serde_json::json!({"state": "APPROVED", "author": null})];
        let summary = parse_review_summary(&reviews_to_rest_shape(&nodes));
        // An empty login is skipped by parse_review_summary, matching REST.
        assert_eq!(summary.approved_count, 0);
    }

    #[test]
    fn mergeable_enum_maps_to_the_rest_tristate() {
        for (input, expected) in [
            ("MERGEABLE", Some(true)),
            ("CONFLICTING", Some(false)),
            ("UNKNOWN", None),
        ] {
            let node = serde_json::json!({ "mergeable": input });
            let parsed = parse_graphql_mergeability(&node).expect("known enum parses");
            assert_eq!(parsed.mergeable, expected, "for {input}");
        }
        assert!(
            parse_graphql_mergeability(&serde_json::json!({"mergeable": "SOMETHING_NEW"}))
                .is_none()
        );
        assert!(parse_graphql_mergeability(&serde_json::json!({})).is_none());
    }

    #[test]
    fn null_rollup_means_no_checks_not_missing_data() {
        // A commit with no CI configured has a null rollup. REST reports the
        // same case as two empty arrays, which is ChecksStatus::None.
        let node = graphql_pr(
            serde_json::json!({"totalCount": 0, "nodes": []}),
            serde_json::Value::Null,
        );
        let (bundle, truncation) = parse_graphql_pr(&node);
        assert_eq!(bundle.checks, Some(ChecksStatus::None));
        assert_eq!(truncation, Truncation::default());
    }

    #[test]
    fn over_100_connections_are_flagged_for_rest_refill() {
        let node = graphql_pr(
            serde_json::json!({"totalCount": 150, "nodes": []}),
            rollup(vec![check_run(Some("SUCCESS"), "COMPLETED")], 136),
        );
        let (_, truncation) = parse_graphql_pr(&node);
        assert!(truncation.reviews, "150 reviews exceeds the 100-node page");
        assert!(truncation.checks, "136 contexts exceeds the 100-node page");
    }

    #[test]
    fn connections_at_exactly_the_page_size_are_not_truncated() {
        let node = graphql_pr(
            serde_json::json!({"totalCount": 100, "nodes": []}),
            rollup(vec![], 100),
        );
        let (_, truncation) = parse_graphql_pr(&node);
        assert_eq!(truncation, Truncation::default(), "100 fits in one page");
    }

    #[test]
    fn batch_query_aliases_each_pr_and_parameterizes_the_repo() {
        let query = build_batch_query(&[7, 42]);
        assert!(query.contains("pr0: pullRequest(number: 7)"));
        assert!(query.contains("pr1: pullRequest(number: 42)"));
        // Owner/repo must travel as variables, never interpolated.
        assert!(query.contains("query($owner: String!, $repo: String!)"));
        assert!(query.contains("fragment PrStatus on PullRequest"));
        // Page sizes must stay within GitHub's 1..=100 connection limit.
        assert!(query.contains("reviews(last: 100)"));
        assert!(query.contains("contexts(first: 100)"));
    }

    #[test]
    fn test_parse_checks_all_passing() {
        let check_runs = serde_json::json!({
            "check_runs": [
                {"conclusion": "success", "status": "completed"},
                {"conclusion": "skipped", "status": "completed"},
            ]
        });
        let status = serde_json::json!({
            "statuses": [
                {"state": "success"}
            ]
        });
        assert_eq!(
            parse_checks_status(&check_runs, &status),
            ChecksStatus::Pass
        );
    }

    #[test]
    fn test_parse_checks_pending() {
        let check_runs = serde_json::json!({
            "check_runs": [
                {"conclusion": null, "status": "in_progress"},
            ]
        });
        let status = serde_json::json!({"statuses": []});
        assert_eq!(
            parse_checks_status(&check_runs, &status),
            ChecksStatus::Pending
        );
    }

    #[test]
    fn test_parse_checks_failure() {
        let check_runs = serde_json::json!({
            "check_runs": [
                {"conclusion": "failure", "status": "completed"},
            ]
        });
        let status = serde_json::json!({"statuses": []});
        assert_eq!(
            parse_checks_status(&check_runs, &status),
            ChecksStatus::Fail
        );

        let completed_without_conclusion = serde_json::json!({
            "check_runs": [
                {"conclusion": null, "status": "completed"},
            ]
        });
        assert_eq!(
            parse_checks_status(&completed_without_conclusion, &status),
            ChecksStatus::Fail
        );
    }

    #[test]
    fn test_parse_checks_none() {
        let check_runs = serde_json::json!({"check_runs": []});
        let status = serde_json::json!({"statuses": []});
        assert_eq!(
            parse_checks_status(&check_runs, &status),
            ChecksStatus::None
        );
    }

    #[test]
    fn test_parse_checks_mixed_failure_wins() {
        let check_runs = serde_json::json!({
            "check_runs": [
                {"conclusion": "success", "status": "completed"},
                {"conclusion": "failure", "status": "completed"},
            ]
        });
        let status = serde_json::json!({
            "statuses": [{"state": "pending"}]
        });
        assert_eq!(
            parse_checks_status(&check_runs, &status),
            ChecksStatus::Fail
        );
    }

    #[test]
    fn test_parse_checks_queued_is_pending() {
        let check_runs = serde_json::json!({
            "check_runs": [
                {"conclusion": null, "status": "queued"},
            ]
        });
        let status = serde_json::json!({"statuses": []});
        assert_eq!(
            parse_checks_status(&check_runs, &status),
            ChecksStatus::Pending
        );
    }

    /// A pending commit status must not read as a failure; the only other
    /// pending case above comes from a check run.
    #[test]
    fn test_parse_checks_pending_commit_status_is_pending() {
        let check_runs = serde_json::json!({"check_runs": []});
        let status = serde_json::json!({
            "statuses": [{"state": "success"}, {"state": "pending"}]
        });
        assert_eq!(
            parse_checks_status(&check_runs, &status),
            ChecksStatus::Pending
        );
    }

    #[test]
    fn test_parse_checks_neutral_passes() {
        let check_runs = serde_json::json!({
            "check_runs": [
                {"conclusion": "neutral", "status": "completed"},
            ]
        });
        let status = serde_json::json!({"statuses": []});
        assert_eq!(
            parse_checks_status(&check_runs, &status),
            ChecksStatus::Pass
        );
    }

    #[test]
    fn test_review_latest_state_wins() {
        let reviews = vec![
            serde_json::json!({"user": {"login": "alice"}, "state": "APPROVED"}),
            serde_json::json!({"user": {"login": "alice"}, "state": "CHANGES_REQUESTED"}),
        ];
        let summary = parse_review_summary(&reviews);
        assert_eq!(summary.approved_count, 0);
        assert!(summary.changes_requested);
    }

    #[test]
    fn test_review_commented_does_not_override() {
        let reviews = vec![
            serde_json::json!({"user": {"login": "alice"}, "state": "APPROVED"}),
            serde_json::json!({"user": {"login": "alice"}, "state": "COMMENTED"}),
        ];
        let summary = parse_review_summary(&reviews);
        assert_eq!(summary.approved_count, 1);
        assert!(!summary.changes_requested);
    }

    #[test]
    fn test_review_pending_does_not_override() {
        let reviews = vec![
            serde_json::json!({"user": {"login": "alice"}, "state": "APPROVED"}),
            serde_json::json!({"user": {"login": "alice"}, "state": "PENDING"}),
        ];
        let summary = parse_review_summary(&reviews);
        assert_eq!(summary.approved_count, 1);
        assert!(!summary.changes_requested);
    }

    #[test]
    fn test_review_multiple_reviewers() {
        let reviews = vec![
            serde_json::json!({"user": {"login": "alice"}, "state": "APPROVED"}),
            serde_json::json!({"user": {"login": "bob"}, "state": "APPROVED"}),
            serde_json::json!({"user": {"login": "charlie"}, "state": "CHANGES_REQUESTED"}),
        ];
        let summary = parse_review_summary(&reviews);
        assert_eq!(summary.approved_count, 2);
        assert!(summary.changes_requested);
    }

    #[test]
    fn test_review_dismissed_clears_approval() {
        let reviews = vec![
            serde_json::json!({"user": {"login": "alice"}, "state": "APPROVED"}),
            serde_json::json!({"user": {"login": "alice"}, "state": "DISMISSED"}),
        ];
        let summary = parse_review_summary(&reviews);
        assert_eq!(summary.approved_count, 0);
        assert!(!summary.changes_requested);
    }

    #[test]
    fn test_parse_mergeability_clean() {
        let pr = serde_json::json!({"mergeable": true, "mergeable_state": "clean"});
        assert_eq!(pr["mergeable"].as_bool(), Some(true));
        assert_eq!(pr["mergeable_state"].as_str(), Some("clean"));
    }

    #[test]
    fn test_parse_mergeability_dirty() {
        let pr = serde_json::json!({"mergeable": false, "mergeable_state": "dirty"});
        assert_eq!(pr["mergeable"].as_bool(), Some(false));
        assert_eq!(pr["mergeable_state"].as_str(), Some("dirty"));
    }

    #[test]
    fn test_parse_pr_basic_fields() {
        let json = r#"{
            "number": 42,
            "html_url": "https://github.com/owner/repo/pull/42",
            "title": "Add auth",
            "body": "Auth implementation",
            "base": {"ref": "main", "label": "owner:main"},
            "head": {"ref": "auth", "label": "owner:auth"},
            "draft": false,
            "node_id": "PR_kwDOABC123",
            "merged_at": null
        }"#;
        let pr: PullRequest = serde_json::from_str(json).unwrap();
        assert_eq!(pr.number, 42);
        assert_eq!(pr.html_url, "https://github.com/owner/repo/pull/42");
        assert_eq!(pr.title, "Add auth");
        assert_eq!(pr.base.ref_name, "main");
        assert_eq!(pr.head.ref_name, "auth");
        assert!(!pr.draft);
        assert_eq!(pr.node_id, "PR_kwDOABC123");
        assert!(pr.merged_at.is_none());
    }

    #[test]
    fn test_parse_pr_draft() {
        let json = r#"{
            "number": 7,
            "html_url": "https://github.com/o/r/pull/7",
            "title": "WIP",
            "body": null,
            "base": {"ref": "main", "label": ""},
            "head": {"ref": "feat", "label": ""},
            "draft": true,
            "node_id": "PR_kwDOXYZ"
        }"#;
        let pr: PullRequest = serde_json::from_str(json).unwrap();
        assert!(pr.draft);
        assert!(pr.body.is_none());
    }

    #[test]
    fn test_parse_pr_merged() {
        let json = r#"{
            "number": 99,
            "html_url": "https://github.com/o/r/pull/99",
            "title": "Done",
            "body": "merged",
            "base": {"ref": "main", "label": ""},
            "head": {"ref": "feat", "label": ""},
            "draft": false,
            "node_id": "",
            "merged_at": "2024-06-15T10:30:00Z"
        }"#;
        let pr: PullRequest = serde_json::from_str(json).unwrap();
        assert_eq!(pr.merged_at.as_deref(), Some("2024-06-15T10:30:00Z"));
    }

    #[test]
    fn test_parse_pr_requested_reviewers() {
        let json = r#"{
            "number": 42,
            "html_url": "https://github.com/o/r/pull/42",
            "title": "Auth",
            "body": null,
            "base": {"ref": "main", "label": ""},
            "head": {"ref": "auth", "label": ""},
            "draft": false,
            "node_id": "",
            "requested_reviewers": [
                {"login": "alice", "id": 1},
                {"login": "bob", "id": 2}
            ]
        }"#;
        let pr: PullRequest = serde_json::from_str(json).unwrap();
        assert_eq!(pr.requested_reviewers, vec!["alice", "bob"]);
    }

    #[test]
    fn test_parse_pr_null_requested_reviewers() {
        let json = r#"{
            "number": 42,
            "html_url": "https://github.com/o/r/pull/42",
            "title": "Auth",
            "body": null,
            "base": {"ref": "main", "label": ""},
            "head": {"ref": "auth", "label": ""},
            "draft": false,
            "node_id": "",
            "requested_reviewers": null
        }"#;
        let pr: PullRequest = serde_json::from_str(json).unwrap();
        assert!(pr.requested_reviewers.is_empty());
    }

    #[test]
    fn test_parse_pr_no_requested_reviewers() {
        let json = r#"{
            "number": 42,
            "html_url": "https://github.com/o/r/pull/42",
            "title": "Auth",
            "body": null,
            "base": {"ref": "main", "label": ""},
            "head": {"ref": "auth", "label": ""},
            "draft": false,
            "node_id": ""
        }"#;
        let pr: PullRequest = serde_json::from_str(json).unwrap();
        assert!(pr.requested_reviewers.is_empty());
    }

    #[test]
    fn test_parse_pr_author_from_user_login() {
        let json = r#"{
            "number": 42,
            "html_url": "https://github.com/o/r/pull/42",
            "title": "Auth",
            "body": null,
            "base": {"ref": "main", "label": ""},
            "head": {"ref": "auth", "label": ""},
            "draft": false,
            "node_id": "",
            "user": {"login": "octocat", "id": 583231}
        }"#;
        let pr: PullRequest = serde_json::from_str(json).unwrap();
        assert_eq!(pr.author, "octocat");
    }

    #[test]
    fn test_parse_pr_author_missing_or_null() {
        // No `user` key at all.
        let json = r#"{
            "number": 42,
            "html_url": "https://github.com/o/r/pull/42",
            "title": "Auth",
            "body": null,
            "base": {"ref": "main", "label": ""},
            "head": {"ref": "auth", "label": ""}
        }"#;
        let pr: PullRequest = serde_json::from_str(json).unwrap();
        assert_eq!(pr.author, "");

        // `user` present but null (e.g. a deleted account).
        let json_null = r#"{
            "number": 42,
            "html_url": "https://github.com/o/r/pull/42",
            "title": "Auth",
            "body": null,
            "base": {"ref": "main", "label": ""},
            "head": {"ref": "auth", "label": ""},
            "user": null
        }"#;
        let pr: PullRequest = serde_json::from_str(json_null).unwrap();
        assert_eq!(pr.author, "");
    }

    fn stub_forge(server: &StubServer) -> GitHubForge {
        GitHubForge::new(ForgeClient::new(
            server.base_url(),
            "tok".to_string(),
            AuthScheme::Bearer,
            PaginationStyle::LinkHeader,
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

    #[test]
    fn get_stack_returns_the_parsed_stack() {
        let server =
            StubServer::start(vec![route("GET", "/repos/o/r/stacks/355", 200, STACK_JSON)]);

        let stack = stub_forge(&server)
            .get_stack("o", "r", 355)
            .expect("200 is success")
            .expect("a visible stack");
        assert_eq!(stack.number, 355);
    }

    #[test]
    fn get_stack_reads_a_404_as_not_visible() {
        let server = StubServer::start(vec![]);

        let stack = stub_forge(&server)
            .get_stack("o", "r", 355)
            .expect("a 404 is not an error");
        assert!(stack.is_none());
        assert_eq!(server.request_lines(), vec!["GET /repos/o/r/stacks/355"]);
    }

    #[test]
    fn get_stack_reports_any_other_failure_as_an_error() {
        let server = StubServer::start(vec![route(
            "GET",
            "/repos/o/r/stacks/355",
            403,
            r#"{"message":"forbidden"}"#,
        )]);

        let err = stub_forge(&server)
            .get_stack("o", "r", 355)
            .expect_err("a 403 must not read as an invisible stack");
        assert!(err.to_string().contains("HTTP 403"), "{err}");
    }

    // A PR whose reviews overflowed the GraphQL page but whose checks did not
    // still has to be refilled from REST: either truncation alone is enough.
    #[test]
    fn batch_pr_status_refills_a_pr_whose_reviews_alone_were_truncated() {
        let graphql = r#"{"data":{"repository":{"pr0":{
            "mergeable":"MERGEABLE",
            "reviews":{"totalCount":150,"nodes":[]},
            "commits":{"nodes":[{"commit":{"statusCheckRollup":null}}]}
        }}}}"#;
        let server = StubServer::start(vec![
            route("POST", "/graphql", 200, graphql),
            route("GET", "/repos/o/r/pulls/7/reviews?per_page=100", 200, "[]"),
        ]);

        let map = stub_forge(&server)
            .batch_pr_status("o", "r", &[(7, "feature".to_string())])
            .expect("the batch succeeded");

        assert!(map.contains_key(&7));
        assert_eq!(
            server.request_lines(),
            vec![
                "POST /graphql",
                "GET /repos/o/r/pulls/7/reviews?per_page=100"
            ]
        );
    }

    /// Issue #10: the merged PRs below a stack are found by head commit, so the
    /// list is the newest closed PRs, one page, keeping only the merged ones.
    #[test]
    fn list_recently_merged_prs_keeps_the_merged_closed_prs_with_their_heads() {
        let pr = |number: u64, sha: &str, merged: bool| {
            serde_json::json!({
                "number": number, "html_url": "", "title": "t", "body": null,
                "base": {"ref": "main", "label": "o:main", "sha": "b"},
                "head": {"ref": "feat", "label": "o:feat", "sha": sha},
                "merged_at": if merged { serde_json::json!("2026-10-05T00:00:00Z") } else { serde_json::Value::Null },
            })
        };
        let path = "/repos/o/r/pulls?state=closed&sort=updated&direction=desc&per_page=100";
        let body = serde_json::json!([pr(1, "aaa", false), pr(2, "bbb", true)]);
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

    fn only_request(server: &StubServer) -> (String, serde_json::Value) {
        let reqs = server.requests();
        assert_eq!(reqs.len(), 1, "{reqs:?}");
        let body = serde_json::from_str(&reqs[0].body).unwrap_or(serde_json::Value::Null);
        (format!("{} {}", reqs[0].method, reqs[0].target), body)
    }

    const GITHUB_PR_JSON: &str = r#"{
        "number": 42,
        "html_url": "https://github.com/o/r/pull/42",
        "title": "Add auth",
        "body": "Body",
        "base": {"ref": "main", "label": "o:main", "sha": "b1"},
        "head": {"ref": "auth", "label": "o:auth", "sha": "h1"},
        "draft": false,
        "node_id": "PR_42",
        "merged_at": null
    }"#;

    #[test]
    fn list_open_prs_fetches_paginated_open_pulls() {
        let path = "/repos/o/r/pulls?state=open&per_page=100";
        let body = format!("[{GITHUB_PR_JSON}]");
        let server = StubServer::start(vec![route("GET", path, 200, &body)]);

        let prs = stub_forge(&server)
            .list_open_prs("o", "r")
            .expect("open prs");
        assert_eq!(prs.len(), 1);
        assert_eq!(prs[0].number, 42);
        assert_eq!(server.request_lines(), vec![format!("GET {path}")]);
    }

    #[test]
    fn create_pr_posts_pull_payload_with_optional_draft() {
        let server =
            StubServer::start(vec![route("POST", "/repos/o/r/pulls", 201, GITHUB_PR_JSON)]);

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
                    "head": "auth",
                    "base": "main",
                    "body": "Body",
                    "draft": true,
                })
            )
        );
    }

    #[test]
    fn update_pr_base_and_body_patch_pull_request() {
        let server = StubServer::start(vec![route("PATCH", "/repos/o/r/pulls/7", 200, "{}")]);
        let forge = stub_forge(&server);

        forge.update_pr_base("o", "r", 7, "develop").unwrap();
        forge.update_pr_body("o", "r", 7, "updated body").unwrap();

        let reqs = server.requests();
        assert_eq!(reqs.len(), 2);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&reqs[0].body).unwrap(),
            serde_json::json!({ "base": "develop" })
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&reqs[1].body).unwrap(),
            serde_json::json!({ "body": "updated body" })
        );
    }

    #[test]
    fn request_reviewers_posts_when_nonempty_and_skips_when_empty() {
        let path = "/repos/o/r/pulls/7/requested_reviewers";
        let server = StubServer::start(vec![route("POST", path, 201, "{}")]);
        let forge = stub_forge(&server);

        forge.request_reviewers("o", "r", 7, &[]).unwrap();
        assert!(server.requests().is_empty());

        forge
            .request_reviewers("o", "r", 7, &["alice".to_string()])
            .unwrap();
        assert_eq!(
            only_request(&server),
            (
                format!("POST {path}"),
                serde_json::json!({ "reviewers": ["alice"] })
            )
        );
    }

    #[test]
    fn list_create_and_update_comments_hit_issue_comment_endpoints() {
        let list_path = "/repos/o/r/issues/7/comments?per_page=100";
        let create_path = "/repos/o/r/issues/7/comments";
        let update_path = "/repos/o/r/issues/comments/99";
        let server = StubServer::start(vec![
            route("GET", list_path, 200, r#"[{"id":99,"body":"hi"}]"#),
            route("POST", create_path, 201, r#"{"id":100,"body":"new"}"#),
            route("PATCH", update_path, 200, r#"{"id":99,"body":"edited"}"#),
        ]);
        let forge = stub_forge(&server);

        let list = forge.list_comments("o", "r", 7).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, 99);

        let created = forge.create_comment("o", "r", 7, "new").unwrap();
        assert_eq!(created.id, 100);

        forge.update_comment("o", "r", 99, "edited").unwrap();
        let reqs = server.requests();
        assert_eq!(reqs.len(), 3);
        assert_eq!(reqs[2].method, "PATCH");
        assert_eq!(reqs[2].target, update_path);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&reqs[2].body).unwrap(),
            serde_json::json!({ "body": "edited" })
        );
    }

    #[test]
    fn find_merged_pr_and_user_identity_endpoints() {
        let merged_path = "/repos/o/r/pulls?head=o:feat%2Fx&state=closed";
        let merged_body = serde_json::json!([{
            "number": 5, "html_url": "", "title": "t", "body": null,
            "base": {"ref": "main"}, "head": {"ref": "feat/x"},
            "merged_at": "2026-10-05T00:00:00Z"
        }]);
        let server = StubServer::start(vec![
            route("GET", merged_path, 200, &merged_body.to_string()),
            route("GET", "/user", 200, r#"{"login":"octocat"}"#),
            route(
                "GET",
                "/user/emails",
                200,
                r#"[{"email":"a@x.com","verified":true},{"email":"b@x.com","verified":false}]"#,
            ),
        ]);
        let forge = stub_forge(&server);

        let pr = forge.find_merged_pr("o", "r", "feat/x").unwrap().unwrap();
        assert_eq!(pr.number, 5);
        assert_eq!(forge.get_authenticated_user().unwrap(), "octocat");
        assert_eq!(forge.get_authenticated_emails().unwrap(), vec!["a@x.com"]);
    }

    #[test]
    fn base_dismisses_stale_approvals_prefers_classic_then_falls_back_to_rulesets() {
        let classic_true = r#"{"data":{"repository":{"ref":{"branchProtectionRule":{"dismissesStaleReviews":true}}}}}"#;
        let classic_none = r#"{"data":{"repository":{"ref":{"branchProtectionRule":null}}}}"#;
        let rules_path = "/repos/o/r/rules/branches/release%2F1";

        // 1. Classic rule returns Some(true) — stops without calling rules REST.
        let s1 = StubServer::start(vec![route("POST", "/graphql", 200, classic_true)]);
        assert_eq!(
            stub_forge(&s1)
                .base_dismisses_stale_approvals("o", "r", "release/1")
                .unwrap(),
            Some(true)
        );
        assert_eq!(s1.request_lines(), vec!["POST /graphql"]);

        // 2. Classic returns None — falls back to rules endpoint.
        let s2 = StubServer::start(vec![
            route("POST", "/graphql", 200, classic_none),
            route(
                "GET",
                rules_path,
                200,
                r#"[{"type":"pull_request","parameters":{"dismiss_stale_reviews_on_push":true}}]"#,
            ),
        ]);
        assert_eq!(
            stub_forge(&s2)
                .base_dismisses_stale_approvals("o", "r", "release/1")
                .unwrap(),
            Some(true)
        );

        // 3. GraphQL fails, rules returns false -> Some(false); both fail -> None.
        let s3 = StubServer::start(vec![
            route("POST", "/graphql", 500, "{}"),
            route("GET", rules_path, 200, "[]"),
        ]);
        assert_eq!(
            stub_forge(&s3)
                .base_dismisses_stale_approvals("o", "r", "release/1")
                .unwrap(),
            Some(false)
        );

        let s4 = StubServer::start(vec![
            route("POST", "/graphql", 500, "{}"),
            route("GET", rules_path, 403, "{}"),
        ]);
        assert_eq!(
            stub_forge(&s4)
                .base_dismisses_stale_approvals("o", "r", "release/1")
                .unwrap(),
            None
        );
    }

    #[test]
    fn merge_pr_puts_merge_method() {
        let server = StubServer::start(vec![route("PUT", "/repos/o/r/pulls/7/merge", 200, "{}")]);
        stub_forge(&server)
            .merge_pr("o", "r", 7, MergeMethod::Rebase)
            .unwrap();
        assert_eq!(
            only_request(&server),
            (
                "PUT /repos/o/r/pulls/7/merge".to_string(),
                serde_json::json!({ "merge_method": "rebase" })
            )
        );
    }

    #[test]
    fn batch_pr_status_handles_empty_errors_null_and_checks_refill() {
        // Empty input returns None without requests.
        let s0 = StubServer::start(vec![]);
        assert!(stub_forge(&s0).batch_pr_status("o", "r", &[]).is_none());
        assert!(s0.requests().is_empty());

        // Missing pr0 (null) drops to None.
        let s1 = StubServer::start(vec![route(
            "POST",
            "/graphql",
            200,
            r#"{"data":{"repository":{"pr0":null}}}"#,
        )]);
        assert!(
            stub_forge(&s1)
                .batch_pr_status("o", "r", &[(7, "feat".to_string())])
                .is_none()
        );

        // Checks truncated -> refills via REST checks endpoint.
        let graphql = r#"{"data":{"repository":{"pr0":{
            "mergeable":"MERGEABLE",
            "reviews":{"totalCount":1,"nodes":[{"state":"APPROVED","author":{"login":"a"}}]},
            "commits":{"nodes":[{"commit":{"statusCheckRollup":{"contexts":{"totalCount":150,"nodes":[{"__typename":"CheckRun","conclusion":"SUCCESS","status":"COMPLETED"}]}}}}]}
        }}}}"#;
        let s2 = StubServer::start(vec![
            route("POST", "/graphql", 200, graphql),
            route(
                "GET",
                "/repos/o/r/commits/feat%2Fx/check-runs?per_page=100",
                200,
                r#"{"check_runs":[{"conclusion":"failure","status":"completed"}]}"#,
            ),
            route(
                "GET",
                "/repos/o/r/commits/feat%2Fx/status?per_page=100",
                200,
                r#"{"statuses":[]}"#,
            ),
        ]);
        let map = stub_forge(&s2)
            .batch_pr_status("o", "r", &[(7, "feat/x".to_string())])
            .expect("batch");
        assert_eq!(map[&7].checks, Some(ChecksStatus::Fail));
        assert_eq!(map[&7].reviews.as_ref().unwrap().approved_count, 1);

        // Refill fails -> keeps the batched checks value rather than dropping it.
        let s3 = StubServer::start(vec![route("POST", "/graphql", 200, graphql)]);
        let map3 = stub_forge(&s3)
            .batch_pr_status("o", "r", &[(7, "feat/x".to_string())])
            .expect("batch");
        assert_eq!(map3[&7].checks, Some(ChecksStatus::Pass));
    }

    #[test]
    fn per_pr_status_state_and_mergeability_query_rest_endpoints() {
        let server = StubServer::start(vec![
            route(
                "GET",
                "/repos/o/r/pulls/7/reviews?per_page=100",
                200,
                r#"[{"user":{"login":"alice"},"state":"APPROVED"}]"#,
            ),
            route(
                "GET",
                "/repos/o/r/pulls/7",
                200,
                r#"{"state":"open","merged_at":null,"mergeable":false,"mergeable_state":"dirty"}"#,
            ),
        ]);
        let forge = stub_forge(&server);

        let reviews = forge.get_pr_reviews("o", "r", 7).unwrap();
        assert_eq!(reviews.approved_count, 1);
        let state = forge.get_pr_state("o", "r", 7).unwrap();
        assert_eq!(state.state, "open");
        assert!(!state.merged);
        let mergeability = forge.get_pr_mergeability("o", "r", 7).unwrap();
        assert_eq!(mergeability.mergeable, Some(false));
        assert_eq!(mergeability.mergeable_state, "dirty");
    }
}
