//! Pure JSON parsing for GitLab merge request payloads.

use anyhow::Result;

use super::types::{PullRequest, PullRequestRef};

/// Parse a single GitLab MR JSON value into our `PullRequest` type.
pub(super) fn parse_mr(mr: &serde_json::Value) -> Result<PullRequest> {
    let iid = mr["iid"]
        .as_u64()
        .ok_or_else(|| anyhow::anyhow!("MR missing iid"))?;

    let source_project_id = mr["source_project_id"].as_u64().filter(|&id| id > 0);
    let target_project_id = mr["target_project_id"].as_u64().filter(|&id| id > 0);
    let source_branch = mr["source_branch"].as_str().unwrap_or("");

    // Normalize fork detection into the head.label format build_pr_map expects.
    // Same-project MRs (positively confirmed equal, non-zero project IDs) get
    // an empty label. Cross-project MRs or deleted forks (null source_project_id)
    // get "namespace:branch" (preferring full_path over leaf path) so they are
    // never misclassified as same-repo.
    let same_project = source_project_id.is_some() && source_project_id == target_project_id;
    let head_label = if same_project {
        String::new()
    } else {
        let source_ns = mr["source_namespace"]["full_path"]
            .as_str()
            .or_else(|| mr["source_namespace"]["path"].as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("fork");
        format!("{source_ns}:{source_branch}")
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
            repo_id: target_project_id,
        },
        head: PullRequestRef {
            ref_name: source_branch.to_string(),
            label: head_label,
            sha: mr["sha"].as_str().unwrap_or("").to_string(),
            repo_id: source_project_id,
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

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn parse_mr_treats_zero_project_ids_as_none() {
        let mr = serde_json::json!({
            "iid": 5,
            "source_project_id": 0,
            "target_project_id": 0,
            "source_branch": "feat",
            "target_branch": "main",
            "source_namespace": { "path": "forker" },
        });
        let pr = parse_mr(&mr).unwrap();
        assert_eq!(pr.head.repo_id, None);
        assert_eq!(pr.base.repo_id, None);
        assert_eq!(pr.head.label, "forker:feat");
    }

    proptest! {
        #[test]
        fn parse_mr_only_marks_same_project_when_positive_ids_match(
            iid in 1u64..10_000,
            source_id in prop::option::of(0u64..1_000),
            target_id in prop::option::of(0u64..1_000),
            branch in "[a-z0-9/_-]{1,20}",
            path in "[a-z0-9_-]{1,12}",
            full_path in prop::option::of("[a-z0-9_/-]{1,20}"),
        ) {
            let ns = match &full_path {
                Some(fp) => serde_json::json!({ "path": path, "full_path": fp }),
                None => serde_json::json!({ "path": path }),
            };
            let mr = serde_json::json!({
                "iid": iid,
                "source_project_id": source_id,
                "target_project_id": target_id,
                "source_branch": branch,
                "target_branch": "main",
                "source_namespace": ns,
            });
            let pr = parse_mr(&mr).unwrap();
            let valid_same = matches!((source_id, target_id), (Some(s), Some(t)) if s > 0 && s == t);
            if valid_same {
                prop_assert!(pr.head.label.is_empty());
                prop_assert_eq!(pr.head.repo_id, pr.base.repo_id);
            } else {
                prop_assert!(!pr.head.label.is_empty());
                if let Some(fp) = &full_path {
                    let prefix = format!("{fp}:");
                    prop_assert!(pr.head.label.starts_with(&prefix));
                }
            }
        }
    }
}
