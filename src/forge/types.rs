use serde::de::{self, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

pub use super::stack::{PrStackRef, Stack, StackPr};

/// Repository owner and name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoInfo {
    pub owner: String,
    pub repo: String,
}

/// A pull request / merge request from any supported forge.
#[derive(Debug, Clone, Deserialize)]
pub struct PullRequest {
    pub number: u64,
    pub html_url: String,
    pub title: String,
    pub body: Option<String>,
    pub base: PullRequestRef,
    pub head: PullRequestRef,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub node_id: String,
    #[serde(default)]
    pub merged_at: Option<String>,
    #[serde(default, deserialize_with = "deserialize_reviewer_logins")]
    pub requested_reviewers: Vec<String>,
    /// PR author's login (GitHub/Forgejo `user.login`, GitLab `author.username`).
    /// Empty when the forge omits it (e.g. a deleted account).
    #[serde(default, rename = "user", deserialize_with = "deserialize_user_login")]
    pub author: String,
    /// Membership in a GitHub native pull-request stack, `None` when the PR is
    /// unstacked or the forge has no such concept. GitHub embeds this in every
    /// PR payload, so reading it costs nothing beyond the request jjpr already
    /// makes — which is the point: merge must know before it tries.
    #[serde(default)]
    pub stack: Option<PrStackRef>,
}

/// Extract a single author login from a nested user object. GitHub/Forgejo
/// expose the PR author at `user.login` (the field is renamed from `user`);
/// a null or missing user yields an empty string.
fn deserialize_user_login<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value
        .get("login")
        .or_else(|| value.get("username"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string())
}

/// Deserialize an array of user objects into a Vec of login/username strings.
/// Handles GitHub/Forgejo format (`[{"login": "alice"}, ...]`) and
/// GitLab format (`[{"username": "alice"}, ...]`).
fn deserialize_reviewer_logins<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    struct ReviewerVisitor;

    impl<'de> Visitor<'de> for ReviewerVisitor {
        type Value = Vec<String>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("an array of user objects with login or username fields, or null")
        }

        fn visit_seq<A>(self, mut seq: A) -> Result<Vec<String>, A::Error>
        where
            A: SeqAccess<'de>,
        {
            let mut logins = Vec::new();
            while let Some(obj) = seq.next_element::<serde_json::Value>()? {
                if let Some(login) = obj
                    .get("login")
                    .or_else(|| obj.get("username"))
                    .and_then(|v| v.as_str())
                {
                    logins.push(login.to_string());
                }
            }
            Ok(logins)
        }

        fn visit_none<E>(self) -> Result<Vec<String>, E>
        where
            E: de::Error,
        {
            Ok(vec![])
        }

        fn visit_unit<E>(self) -> Result<Vec<String>, E>
        where
            E: de::Error,
        {
            Ok(vec![])
        }
    }

    deserializer.deserialize_any(ReviewerVisitor)
}

fn present_value<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<serde_json::Value>, D::Error>
where
    D: Deserializer<'de>,
{
    serde_json::Value::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
struct RawPullRequestRef {
    #[serde(rename = "ref")]
    ref_name: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    sha: String,
    #[serde(default, deserialize_with = "present_value")]
    repo: Option<serde_json::Value>,
    #[serde(default)]
    repo_id: Option<u64>,
}

impl From<RawPullRequestRef> for PullRequestRef {
    fn from(raw: RawPullRequestRef) -> Self {
        let repo_id = match raw.repo {
            Some(v) => v["id"].as_u64().filter(|&id| id > 0),
            None => raw.repo_id.filter(|&id| id > 0),
        };
        Self {
            ref_name: raw.ref_name,
            label: raw.label,
            sha: raw.sha,
            repo_id,
        }
    }
}

/// A ref (base or head) on a pull request.
#[derive(Debug, Clone, Deserialize)]
#[serde(from = "RawPullRequestRef")]
pub struct PullRequestRef {
    pub ref_name: String,
    pub label: String,
    pub sha: String,
    /// Stable repository ID from the forge (`repo.id` on GitHub/Forgejo,
    /// `source_project_id` / `target_project_id` on GitLab), `None` if absent
    /// or deleted (e.g. a deleted fork).
    pub repo_id: Option<u64>,
}

/// A comment on an issue or pull request.
#[derive(Debug, Clone, Deserialize)]
pub struct IssueComment {
    pub id: u64,
    pub body: Option<String>,
}

/// Merge method for a pull request.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum MergeMethod {
    #[default]
    Squash,
    Merge,
    Rebase,
}

impl std::fmt::Display for MergeMethod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Squash => write!(f, "squash"),
            Self::Merge => write!(f, "merge"),
            Self::Rebase => write!(f, "rebase"),
        }
    }
}

/// Which PRs in the stack should receive reviewer requests.
///
/// `Bottom` (default): only the bottommost LIVE PR — i.e., the lowest
/// segment that hasn't been merged yet. As the stack drains via merges,
/// the next iteration's bottom is whichever PR is now lowest. This is
/// the natural workflow: ask for review where it's actually needed next.
///
/// `Leaf`: only the topmost PR.
///
/// `All`: every PR in the stack. Old jjpr default; kept for users who
/// rely on it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum ReviewerScope {
    #[default]
    Bottom,
    Leaf,
    All,
}

impl std::fmt::Display for ReviewerScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bottom => write!(f, "bottom"),
            Self::Leaf => write!(f, "leaf"),
            Self::All => write!(f, "all"),
        }
    }
}

/// Status of CI checks on a PR's head ref.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChecksStatus {
    /// All checks passed.
    Pass,
    /// Some checks are still running.
    Pending,
    /// One or more checks failed.
    Fail,
    /// No checks configured on this repo/branch.
    None,
}

/// Review summary for a PR.
#[derive(Debug, Clone)]
pub struct ReviewSummary {
    pub approved_count: u32,
    pub changes_requested: bool,
}

/// Lightweight PR state for verifying merge outcomes.
#[derive(Debug, Clone)]
pub struct PrState {
    pub merged: bool,
    pub state: String,
}

/// Mergeability status from the single-PR endpoint.
#[derive(Debug, Clone)]
pub struct PrMergeability {
    /// `None` means the forge is still computing.
    pub mergeable: Option<bool>,
    /// "clean", "dirty", "blocked", "behind", "unknown", etc.
    ///
    /// Advisory only, and not uniform across forges: Forgejo has no equivalent
    /// field and synthesizes one, as does GitHub's batch path. Branch on
    /// [`Self::mergeable`] instead.
    pub mergeable_state: String,
}

impl PullRequest {
    /// The ref this PR's CI checks hang off.
    ///
    /// Prefer the head sha: querying by branch name can return checks for a
    /// commit the branch has since moved past, which reads as a stale pass right
    /// after a push. Not every forge populates the sha on its PR list, so the
    /// branch name remains the fallback.
    pub fn checks_ref(&self) -> &str {
        if self.head.sha.is_empty() {
            &self.head.ref_name
        } else {
            &self.head.sha
        }
    }
}

/// Everything the status view needs about one pull request.
///
/// Each field is independently optional because a forge may answer some parts
/// and not others; a missing field means "unknown", which renders as nothing
/// rather than as a false negative.
#[derive(Debug, Clone, Default)]
pub struct PrStatusBundle {
    pub mergeability: Option<PrMergeability>,
    pub checks: Option<ChecksStatus>,
    pub reviews: Option<ReviewSummary>,
}
#[cfg(test)]
mod tests {
    use super::*;

    struct NoneDeserializer;

    impl<'de> serde::Deserializer<'de> for NoneDeserializer {
        type Error = serde::de::value::Error;

        fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, Self::Error>
        where
            V: Visitor<'de>,
        {
            visitor.visit_none()
        }

        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
            bytes byte_buf option unit unit_struct newtype_struct seq tuple
            tuple_struct map struct enum identifier ignored_any
        }
    }

    #[test]
    fn reviewer_scope_displays_as_lowercase() {
        assert_eq!(ReviewerScope::Bottom.to_string(), "bottom");
        assert_eq!(ReviewerScope::Leaf.to_string(), "leaf");
        assert_eq!(ReviewerScope::All.to_string(), "all");
    }

    #[test]
    fn reviewer_visitor_reports_expected_type_and_handles_none() {
        let err = serde_json::from_str::<PullRequest>(
            r#"{"number":1,"html_url":"u","title":"t","base":{"ref":"m"},"head":{"ref":"h"},"requested_reviewers":"bad"}"#,
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("an array of user objects with login or username fields, or null"),
            "{err}"
        );

        let logins =
            deserialize_reviewer_logins(NoneDeserializer).expect("none visitor returns empty");
        assert!(logins.is_empty());
    }

    #[test]
    fn pull_request_ref_deserializes_positive_repo_id_and_rejects_zero() {
        let zero_nested: PullRequestRef =
            serde_json::from_str(r#"{"ref":"a","repo":{"id":0}}"#).unwrap();
        assert_eq!(zero_nested.repo_id, None);

        let positive_flat: PullRequestRef =
            serde_json::from_str(r#"{"ref":"a","repo_id":42}"#).unwrap();
        assert_eq!(positive_flat.repo_id, Some(42));

        let zero_flat: PullRequestRef = serde_json::from_str(r#"{"ref":"a","repo_id":0}"#).unwrap();
        assert_eq!(zero_flat.repo_id, None);
    }
}
