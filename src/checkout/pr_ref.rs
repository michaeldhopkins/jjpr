//! Pure boundary parsing, URL verification, refspec construction, and origin
//! classification for `jjpr checkout`.

use anyhow::{Result, bail};

use crate::forge::ForgeKind;
use crate::forge::remote;
use crate::forge::types::{PullRequest, RepoInfo};
use crate::jj::types::GitRemote;

/// Typed pull/merge request reference parsed from user input at the CLI boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrRef {
    Number(u64),
    Url(PrUrl),
}

impl PrRef {
    pub fn number(&self) -> u64 {
        match self {
            Self::Number(n) => *n,
            Self::Url(u) => u.number,
        }
    }
}

/// Parsed forge PR/MR URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrUrl {
    pub kind: Option<ForgeKind>,
    pub host: String,
    pub owner: String,
    pub repo: String,
    pub number: u64,
}

/// Parse an untrusted PR reference from the command line into a typed [`PrRef`].
///
/// Accepts only a positive integer (`>= 1`) or an HTTP(S) PR/MR URL for GitHub,
/// GitLab, or Forgejo/Codeberg. Rejects everything else (branch names, refspecs,
/// flags, userinfo-bearing URLs, issue URLs, path traversal).
pub fn parse_pr_ref(input: &str) -> Result<PrRef> {
    if input.chars().any(|c| c.is_control() || c.is_whitespace()) {
        bail!(invalid_pr_ref_message(input));
    }

    if input.bytes().all(|b| b.is_ascii_digit()) {
        let number = parse_positive_pr_number(input)
            .ok_or_else(|| anyhow::anyhow!("{}", invalid_pr_ref_message(input)))?;
        return Ok(PrRef::Number(number));
    }

    parse_pr_url(input)
        .map(PrRef::Url)
        .ok_or_else(|| anyhow::anyhow!("{}", invalid_pr_ref_message(input)))
}

fn invalid_pr_ref_message(input: &str) -> String {
    format!(
        "invalid PR reference '{input}': expected a PR number (e.g. 42) or PR/MR URL \
         (e.g. https://github.com/owner/repo/pull/42)"
    )
}

fn parse_positive_pr_number(s: &str) -> Option<u64> {
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = s.parse::<u64>().ok()?;
    (n >= 1).then_some(n)
}

fn parse_pr_url(input: &str) -> Option<PrUrl> {
    let (rest, default_port) = input
        .strip_prefix("https://")
        .map(|r| (r, ":443"))
        .or_else(|| input.strip_prefix("http://").map(|r| (r, ":80")))?;
    let (authority, raw_path) = rest.split_once('/')?;
    if authority.is_empty()
        || authority.contains('@')
        || authority.contains('?')
        || authority.contains('#')
    {
        return None;
    }
    validate_host_port(authority)?;
    let lower_authority = authority.to_ascii_lowercase();
    let host = lower_authority
        .strip_suffix(default_port)
        .unwrap_or(&lower_authority)
        .to_string();

    // Strip #fragment then ?query from the path.
    let path = raw_path.split('#').next().unwrap_or(raw_path);
    let path = path.split('?').next().unwrap_or(path);
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segments
        .iter()
        .any(|s| *s == "." || (s.len() == 2 && s.bytes().all(|b| b == b'.')) || s.contains(':'))
    {
        return None;
    }

    // GitHub: /<owner>/<repo>/pull/<number>[/...]
    // Forgejo: /<owner>/<repo>/pulls/<number>[/...]
    if segments.len() >= 4 && matches!(segments[2], "pull" | "pulls") {
        let (owner, repo) = (segments[0], segments[1]);
        if owner == "-" || repo == "-" {
            return None;
        }
        let number = parse_positive_pr_number(segments[3])?;
        let kind = if segments[2] == "pull" {
            ForgeKind::GitHub
        } else {
            ForgeKind::Forgejo
        };
        return Some(PrUrl {
            kind: Some(kind),
            host,
            owner: owner.to_string(),
            repo: repo.to_string(),
            number,
        });
    }

    // GitLab: /<namespace...>/<repo>/-/merge_requests/<number>[/...]
    // (also accepts /<namespace...>/<repo>/merge_requests/<number>[/...])
    let mr_idx = segments.iter().position(|s| *s == "merge_requests")?;
    let number = parse_positive_pr_number(segments.get(mr_idx + 1)?)?;
    let prefix = if mr_idx >= 1 && segments[mr_idx - 1] == "-" {
        &segments[..mr_idx - 1]
    } else {
        &segments[..mr_idx]
    };
    if prefix.len() < 2 || prefix.contains(&"-") {
        return None;
    }
    let (repo, ns) = prefix.split_last()?;
    Some(PrUrl {
        kind: Some(ForgeKind::GitLab),
        host,
        owner: ns.join("/"),
        repo: (*repo).to_string(),
        number,
    })
}

fn hosts_match(remote_host: &str, url_host: &str) -> bool {
    let normalized_remote = remote_host.strip_suffix(":443").unwrap_or(remote_host);
    normalized_remote.eq_ignore_ascii_case(url_host)
}

fn validate_host_port(authority: &str) -> Option<()> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (ipv6, after) = rest.split_once(']')?;
        if ipv6.is_empty() {
            return None;
        }
        if after.is_empty() {
            return Some(());
        }
        let port = after.strip_prefix(':')?;
        return (!port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())).then_some(());
    }
    if let Some((host, port)) = authority.split_once(':') {
        return (!host.is_empty() && !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
            .then_some(());
    }
    Some(())
}

/// Construct the forge's git ref for PR/MR `number` from typed inputs only.
pub fn pr_head_refspec(kind: ForgeKind, number: u64) -> String {
    match kind {
        ForgeKind::GitHub | ForgeKind::Forgejo => format!("refs/pull/{number}/head"),
        ForgeKind::GitLab => format!("refs/merge-requests/{number}/head"),
    }
}

/// Origin of a pull/merge request relative to the target repository,
/// decided strictly from stable positive repository IDs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrOrigin {
    /// Positively confirmed same repository (`head.repo_id == base.repo_id`).
    SameRepo,
    /// Positively confirmed fork (`head.repo_id != base.repo_id`).
    Fork,
    /// Confirmed target repository (`base.repo_id > 0`), deleted/missing source
    /// repo (`head.repo_id` missing or zero): handled fail-closed like `Fork`.
    DeletedFork,
    /// Target repository ID itself cannot be confirmed: refuses checkout.
    Unknown,
}

/// Classify whether `pr` originates in the target repository or a fork,
/// strictly from stable positive repository IDs (`head.repo_id` vs
/// `base.repo_id`). Never falls back to mutable names or empty labels.
pub fn classify_pr_origin(pr: &PullRequest) -> PrOrigin {
    match (pr.head.repo_id, pr.base.repo_id) {
        (Some(head), Some(base)) if head > 0 && base > 0 => {
            if head == base {
                PrOrigin::SameRepo
            } else {
                PrOrigin::Fork
            }
        }
        (None, Some(base)) if base > 0 => PrOrigin::DeletedFork,
        _ => PrOrigin::Unknown,
    }
}

/// Find the unique remote in `remotes` matching `url` (host, owner, repo, and
/// forge kind when inferred from the URL). Returns `Ok(None)` if none match.
pub fn find_matching_remote(
    url: &PrUrl,
    remotes: &[GitRemote],
    config_forge: Option<ForgeKind>,
) -> Result<Option<String>> {
    let mut matches = Vec::new();
    for r in remotes {
        let Some(host) = remote::extract_host(&r.url) else {
            continue;
        };
        if !hosts_match(host, &url.host) {
            continue;
        }
        let parsed = match config_forge {
            Some(kind) => remote::parse_url_as(&r.url, kind).map(|info| (kind, info)),
            None => remote::detect_forge(&r.url),
        };
        let Some((kind, info)) = parsed else {
            continue;
        };
        if url.kind.is_some_and(|k| k != kind) {
            continue;
        }
        if info.owner.eq_ignore_ascii_case(&url.owner) && info.repo.eq_ignore_ascii_case(&url.repo)
        {
            matches.push(r.name.clone());
        }
    }

    match matches.len() {
        0 => Ok(None),
        1 => Ok(matches.into_iter().next()),
        _ => bail!(
            "multiple remotes match {}/{}: {}. Use --remote to specify one.",
            url.owner,
            url.repo,
            matches.join(", ")
        ),
    }
}

/// Verify that `url` matches the resolved remote's host, forge kind, and owner/repo.
pub fn verify_url_matches_remote(
    url: &PrUrl,
    remote_name: &str,
    remote_kind: ForgeKind,
    remote_host: Option<&str>,
    repo_info: &RepoInfo,
) -> Result<()> {
    if let Some(url_kind) = url.kind
        && url_kind != remote_kind
    {
        bail!(
            "PR URL is a {url_kind} URL, but remote '{remote_name}' is {remote_kind} \
             ({}/{})",
            repo_info.owner,
            repo_info.repo
        );
    }
    let Some(host) = remote_host else {
        bail!(
            "cannot verify PR URL host '{}' against remote '{remote_name}': remote host is unknown",
            url.host
        );
    };
    if !hosts_match(host, &url.host) {
        bail!(
            "PR URL host '{}' does not match remote '{remote_name}' host '{host}'",
            url.host
        );
    }
    if !repo_info.owner.eq_ignore_ascii_case(&url.owner)
        || !repo_info.repo.eq_ignore_ascii_case(&url.repo)
    {
        bail!(
            "PR URL targets '{}/{}', which does not match remote '{remote_name}' ('{}/{}')",
            url.owner,
            url.repo,
            repo_info.owner,
            repo_info.repo
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn parses_positive_pr_numbers_and_forge_urls() {
        assert_eq!(parse_pr_ref("1").unwrap(), PrRef::Number(1));
        assert_eq!(parse_pr_ref("1234").unwrap(), PrRef::Number(1234));

        assert_eq!(
            parse_pr_ref("https://github.com/owner/repo/pull/42").unwrap(),
            PrRef::Url(PrUrl {
                kind: Some(ForgeKind::GitHub),
                host: "github.com".to_string(),
                owner: "owner".to_string(),
                repo: "repo".to_string(),
                number: 42,
            })
        );
        assert_eq!(
            parse_pr_ref("https://github.com/owner/repo/pull/42/files?w=1#diff-abc").unwrap(),
            PrRef::Url(PrUrl {
                kind: Some(ForgeKind::GitHub),
                host: "github.com".to_string(),
                owner: "owner".to_string(),
                repo: "repo".to_string(),
                number: 42,
            })
        );
        assert_eq!(
            parse_pr_ref("https://codeberg.org/owner/repo/pulls/19/").unwrap(),
            PrRef::Url(PrUrl {
                kind: Some(ForgeKind::Forgejo),
                host: "codeberg.org".to_string(),
                owner: "owner".to_string(),
                repo: "repo".to_string(),
                number: 19,
            })
        );
        assert_eq!(
            parse_pr_ref("https://gitlab.com/group/sub/repo/-/merge_requests/77/diffs#note_1")
                .unwrap(),
            PrRef::Url(PrUrl {
                kind: Some(ForgeKind::GitLab),
                host: "gitlab.com".to_string(),
                owner: "group/sub".to_string(),
                repo: "repo".to_string(),
                number: 77,
            })
        );
        assert_eq!(
            parse_pr_ref("https://gitlab.com/owner/repo/merge_requests/8").unwrap(),
            PrRef::Url(PrUrl {
                kind: Some(ForgeKind::GitLab),
                host: "gitlab.com".to_string(),
                owner: "owner".to_string(),
                repo: "repo".to_string(),
                number: 8,
            })
        );
    }

    #[test]
    fn rejects_invalid_pr_refs() {
        for bad in [
            "",
            "0",
            "-1",
            " 42",
            "42 ",
            "42\n",
            "feat/branch",
            "+refs/heads/main:refs/heads/pwn",
            "https://user:pass@github.com/o/r/pull/42",
            "https://github.com/o/r/issues/42",
            "https://github.com/o/r/pull/0",
            "https://github.com/o/r/pull/abc",
            "https://github.com/../r/pull/42",
            "https://gitlab.com/group/-/merge_requests/42",
            "https://gitlab.com/g/sub/r/pull/42",
        ] {
            assert!(parse_pr_ref(bad).is_err(), "must reject {bad:?}");
        }
    }

    #[test]
    fn refspec_matches_each_forge() {
        assert_eq!(pr_head_refspec(ForgeKind::GitHub, 42), "refs/pull/42/head");
        assert_eq!(pr_head_refspec(ForgeKind::Forgejo, 42), "refs/pull/42/head");
        assert_eq!(
            pr_head_refspec(ForgeKind::GitLab, 42),
            "refs/merge-requests/42/head"
        );
    }

    #[test]
    fn url_verification_rejects_mismatched_repo_host_or_forge() {
        let PrRef::Url(url) = parse_pr_ref("https://github.com/other/repo/pull/5").unwrap() else {
            panic!("url")
        };
        let repo = RepoInfo {
            owner: "owner".to_string(),
            repo: "repo".to_string(),
        };
        assert!(
            verify_url_matches_remote(&url, "origin", ForgeKind::GitHub, Some("github.com"), &repo)
                .is_err()
        );
        let PrRef::Url(ok_url) = parse_pr_ref("https://github.com/Owner/Repo/pull/5").unwrap()
        else {
            panic!("url")
        };
        assert!(
            verify_url_matches_remote(
                &ok_url,
                "origin",
                ForgeKind::GitHub,
                Some("github.com"),
                &repo
            )
            .is_ok()
        );
        // Mismatched host must be rejected.
        let host_err = verify_url_matches_remote(
            &ok_url,
            "origin",
            ForgeKind::GitHub,
            Some("ghe.example.com"),
            &repo,
        )
        .unwrap_err();
        assert!(
            host_err
                .to_string()
                .contains("host 'github.com' does not match"),
            "{host_err}"
        );
        // Unknown remote host fails closed when verifying a URL.
        let unknown_err =
            verify_url_matches_remote(&ok_url, "origin", ForgeKind::GitHub, None, &repo)
                .unwrap_err();
        assert!(
            unknown_err.to_string().contains("remote host is unknown"),
            "{unknown_err}"
        );
        // Explicit default port (:443 for https, :80 for http) normalizes to bare host,
        // while non-default ports remain distinct and are refused on mismatch.
        let PrRef::Url(default_port_url) =
            parse_pr_ref("https://github.com:443/owner/repo/pull/5").unwrap()
        else {
            panic!("url")
        };
        assert_eq!(default_port_url.host, "github.com");
        assert!(
            verify_url_matches_remote(
                &default_port_url,
                "origin",
                ForgeKind::GitHub,
                Some("github.com"),
                &repo
            )
            .is_ok()
        );
        assert!(
            verify_url_matches_remote(
                &ok_url,
                "origin",
                ForgeKind::GitHub,
                Some("github.com:443"),
                &repo
            )
            .is_ok()
        );
        let PrRef::Url(non_default_port_url) =
            parse_pr_ref("https://github.com:8443/owner/repo/pull/5").unwrap()
        else {
            panic!("url")
        };
        assert!(
            verify_url_matches_remote(
                &non_default_port_url,
                "origin",
                ForgeKind::GitHub,
                Some("github.com"),
                &repo
            )
            .is_err()
        );
        // Mismatched forge kind must be rejected.
        assert!(
            verify_url_matches_remote(
                &ok_url,
                "origin",
                ForgeKind::Forgejo,
                Some("github.com"),
                &repo
            )
            .is_err()
        );
    }

    #[test]
    fn find_matching_remote_picks_matching_upstream_over_origin() {
        let PrRef::Url(url) = parse_pr_ref("https://github.com/upstream/proj/pull/9").unwrap()
        else {
            panic!("url")
        };
        let remotes = vec![
            GitRemote {
                name: "origin".to_string(),
                url: "git@github.com:me/proj.git".to_string(),
            },
            GitRemote {
                name: "upstream".to_string(),
                url: "https://github.com/upstream/proj.git".to_string(),
            },
        ];
        assert_eq!(
            find_matching_remote(&url, &remotes, None)
                .unwrap()
                .as_deref(),
            Some("upstream")
        );
    }

    #[test]
    fn parse_pr_ref_rejects_control_whitespace_authority_and_host_port_edge_cases() {
        for bad in [
            "",
            "+42",
            "https://github.com/o\x07/r/pull/42",
            "https://github.com/o /r/pull/42",
            "https:///o/r/pull/42",
            "https://user@github.com/o/r/pull/42",
            "https://github.com?x/o/r/pull/42",
            "https://github.com#x/o/r/pull/42",
            "https://github.com/-/r/pull/42",
            "https://github.com/o/-/pull/42",
            "https://[::1]:/o/r/pull/42",
            "https://[::1]:abc/o/r/pull/42",
            "https://:443/o/r/pull/42",
            "https://github.com:/o/r/pull/42",
            "https://github.com:abc/o/r/pull/42",
        ] {
            assert!(parse_pr_ref(bad).is_err(), "expected err for {bad:?}");
        }
        assert!(parse_pr_ref("https://[::1]:8443/o/r/pull/42").is_ok());
        assert!(parse_pr_ref("https://[::1]/o/r/pull/42").is_ok());
    }

    #[test]
    fn classify_pr_origin_rejects_zero_repo_ids() {
        use crate::forge::types::PullRequestRef;
        let make = |head_id, base_id| PullRequest {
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
                ref_name: "feat".to_string(),
                label: "o:feat".to_string(),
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
        assert_eq!(
            classify_pr_origin(&make(Some(0), Some(0))),
            PrOrigin::Unknown
        );
        assert_eq!(
            classify_pr_origin(&make(Some(0), Some(10))),
            PrOrigin::Unknown
        );
        assert_eq!(
            classify_pr_origin(&make(Some(10), Some(0))),
            PrOrigin::Unknown
        );
        assert_eq!(classify_pr_origin(&make(None, Some(0))), PrOrigin::Unknown);
        assert_eq!(
            classify_pr_origin(&make(None, Some(10))),
            PrOrigin::DeletedFork
        );
    }

    proptest! {
        #[test]
        fn parse_pr_ref_never_panics_and_numbers_roundtrip(n in 1u64..1_000_000_000) {
            let s = n.to_string();
            prop_assert_eq!(parse_pr_ref(&s).unwrap(), PrRef::Number(n));
        }

        #[test]
        fn pr_head_refspec_contains_only_safe_ref_chars(n in 1u64..1_000_000_000) {
            for kind in [ForgeKind::GitHub, ForgeKind::GitLab, ForgeKind::Forgejo] {
                let r = pr_head_refspec(kind, n);
                prop_assert!(r.starts_with("refs/"));
                prop_assert!(!r.chars().any(|c| c.is_whitespace() || c.is_control() || c == ':'));
            }
        }

        #[test]
        fn classify_pr_origin_requires_matching_positive_repo_ids_for_same_repo(
            head_id in prop::option::of(0u64..10_000),
            base_id in prop::option::of(0u64..10_000),
            label in any::<String>(),
        ) {
            use crate::forge::types::PullRequestRef;
            let pr = PullRequest {
                number: 1,
                html_url: String::new(),
                title: String::new(),
                body: None,
                base: PullRequestRef {
                    ref_name: "main".to_string(),
                    label: "owner:main".to_string(),
                    sha: String::new(),
                    repo_id: base_id,
                },
                head: PullRequestRef {
                    ref_name: "feat".to_string(),
                    label,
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
            let origin = classify_pr_origin(&pr);
            match (head_id, base_id) {
                (Some(h), Some(b)) if h > 0 && b > 0 && h == b => {
                    prop_assert_eq!(origin, PrOrigin::SameRepo);
                }
                (Some(h), Some(b)) if h > 0 && b > 0 => {
                    prop_assert_eq!(origin, PrOrigin::Fork);
                }
                (None, Some(b)) if b > 0 => {
                    prop_assert_eq!(origin, PrOrigin::DeletedFork);
                }
                _ => {
                    prop_assert_eq!(origin, PrOrigin::Unknown);
                }
            }
        }
    }
}
