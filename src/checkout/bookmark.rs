//! Bookmark validation, collision detection, and naming rules for `jjpr checkout`.

use anyhow::{Result, bail};

use super::pr_ref::PrOrigin;
use crate::forge::types::PullRequest;
use crate::jj::types::BookmarkInventory;

/// Validate that `name` is safe and legal as a git/jj branch/bookmark name.
pub fn is_valid_bookmark_name(name: &str) -> bool {
    if name == "@" || name == "HEAD" || name.starts_with("refs/") || name.starts_with('-') {
        return false;
    }
    if has_double_dot(name) || name.contains("@{") {
        return false;
    }
    if name.chars().any(|c| {
        c.is_control()
            || c.is_whitespace()
            || is_invisible_or_bidi_format(c)
            || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
    }) {
        return false;
    }
    // Covers empty names, leading/trailing/consecutive `/`, `.` / `..` / hidden
    // or dot-suffixed path components, and `.lock` components.
    name.split('/').all(|part| {
        !part.is_empty()
            && !part.starts_with('.')
            && !part.ends_with('.')
            && !part.ends_with(".lock")
    })
}

fn has_double_dot(s: &str) -> bool {
    s.as_bytes()
        .windows(2)
        .any(|w| w[0] == b'.' && w[1] == b'.')
}

fn is_invisible_or_bidi_format(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// Compare a full SHA against a short jj commit id (or two equal ids).
pub fn commits_match(a: &str, b: &str) -> bool {
    !a.is_empty()
        && !b.is_empty()
        && a.len().min(b.len()) >= 7
        && (a == b || a.starts_with(b) || b.starts_with(a))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BookmarkAction {
    /// Create a brand-new local bookmark (or track a newly-fetched remote bookmark).
    Create,
    /// Bookmark already points to the target commit.
    Reuse,
    /// Existing synced remote-tracking bookmark will fast-forward on import/track.
    SyncTracked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookmarkChoice {
    pub name: String,
    pub action: BookmarkAction,
    /// Whether checkout should update `refs/remotes/<remote>/<name>` and track it.
    /// True only for open same-repo PRs using their unmodified head branch name.
    pub track_remote: bool,
}

/// Inputs needed to decide the local bookmark name and action for `pr`.
pub struct CheckoutContext<'a> {
    pub pr: &'a PullRequest,
    pub origin: PrOrigin,
    pub is_open: bool,
    pub remote_name: &'a str,
    pub default_branch: &'a str,
}

/// Decide the local bookmark name and action for checking out a PR.
///
/// Honors `explicit` if supplied, refusing invalid names, `default_branch`,
/// conflicted bookmarks, bookmarks tracking a different remote, or collisions
/// with existing local work. Otherwise:
/// - `SameRepo`: uses `pr.head.ref_name` (falling back to `pr-<N>` when the
///   branch name is unusable, such as a deleted Forgejo ref).
/// - `Fork`: always uses `pr-<N>`, never the untrusted fork branch name.
/// - `Unknown`: refuses immediately.
pub fn choose_bookmark_name(
    explicit: Option<&str>,
    ctx: &CheckoutContext<'_>,
    inventory: &BookmarkInventory,
    target_commit: &str,
) -> Result<BookmarkChoice> {
    if ctx.origin == PrOrigin::Unknown {
        bail!(
            "cannot determine whether PR #{} is from the same repository or a fork",
            ctx.pr.number
        );
    }

    if let Some(name) = explicit {
        if !is_valid_bookmark_name(name) {
            bail!("invalid bookmark name '{name}'");
        }
        if name == ctx.default_branch {
            bail!(
                "refusing to use default branch '{}' as PR bookmark name",
                ctx.default_branch
            );
        }
        return check_existing_candidate(name, ctx.remote_name, inventory, target_commit, false);
    }

    if matches!(ctx.origin, PrOrigin::Fork | PrOrigin::DeletedFork) {
        let name = format!("pr-{}", ctx.pr.number);
        if name == ctx.default_branch {
            bail!(
                "refusing to use default branch '{}' as PR bookmark name",
                ctx.default_branch
            );
        }
        return check_existing_candidate(&name, ctx.remote_name, inventory, target_commit, false);
    }

    let raw = ctx.pr.head.ref_name.as_str();
    if is_valid_bookmark_name(raw) && raw != ctx.default_branch {
        return check_existing_candidate(
            raw,
            ctx.remote_name,
            inventory,
            target_commit,
            ctx.is_open,
        );
    }

    let fallback = format!("pr-{}", ctx.pr.number);
    if fallback == ctx.default_branch {
        bail!(
            "refusing to use default branch '{}' as PR bookmark name",
            ctx.default_branch
        );
    }
    check_existing_candidate(&fallback, ctx.remote_name, inventory, target_commit, false)
}

fn check_existing_candidate(
    name: &str,
    remote_name: &str,
    inventory: &BookmarkInventory,
    target_commit: &str,
    track_remote: bool,
) -> Result<BookmarkChoice> {
    if inventory.conflicted.iter().any(|c| c == name) {
        bail!(
            "local bookmark '{name}' is conflicted; resolve or forget it \
             (`jj bookmark forget {name}`), or pass --bookmark <other> to choose another name"
        );
    }

    let Some(existing) = inventory.bookmarks.iter().find(|b| b.bookmark.name == name) else {
        return Ok(BookmarkChoice {
            name: name.to_string(),
            action: BookmarkAction::Create,
            track_remote,
        });
    };

    let other_remotes: Vec<&str> = existing
        .remotes
        .iter()
        .map(String::as_str)
        .filter(|r| *r != remote_name)
        .collect();
    if !other_remotes.is_empty() {
        bail!(
            "local bookmark '{name}' tracks a different remote ({}); \
             pass --bookmark <other> to choose another name",
            other_remotes.join(", ")
        );
    }

    if existing.bookmark.has_remote && existing.remotes.is_empty() {
        if !commits_match(&existing.bookmark.commit_id, target_commit) {
            bail!(
                "local bookmark '{name}' tracks an unknown remote at a different commit; \
                 pass --bookmark <other> to choose another name"
            );
        }
        return Ok(BookmarkChoice {
            name: name.to_string(),
            action: BookmarkAction::Reuse,
            track_remote,
        });
    }

    if commits_match(&existing.bookmark.commit_id, target_commit) {
        return Ok(BookmarkChoice {
            name: name.to_string(),
            action: BookmarkAction::Reuse,
            track_remote,
        });
    }

    if track_remote
        && existing.bookmark.has_remote
        && existing.bookmark.is_synced
        && existing.remotes.iter().any(|r| r == remote_name)
    {
        return Ok(BookmarkChoice {
            name: name.to_string(),
            action: BookmarkAction::SyncTracked,
            track_remote,
        });
    }

    bail!(
        "local bookmark '{name}' already exists at a different commit; \
         pass --bookmark <name> to choose another name"
    )
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::jj::types::{Bookmark, CheckoutBookmark};

    fn bm(
        name: &str,
        commit_id: &str,
        has_remote: bool,
        is_synced: bool,
        remotes: &[&str],
    ) -> CheckoutBookmark {
        CheckoutBookmark {
            bookmark: Bookmark {
                name: name.to_string(),
                commit_id: commit_id.to_string(),
                change_id: "ch1".to_string(),
                has_remote,
                is_synced,
            },
            remotes: remotes.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    fn inv(bookmarks: Vec<CheckoutBookmark>, conflicted: &[&str]) -> BookmarkInventory {
        BookmarkInventory {
            bookmarks,
            conflicted: conflicted.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    fn pr(
        number: u64,
        head_ref: &str,
        head_repo: Option<u64>,
        base_repo: Option<u64>,
    ) -> PullRequest {
        PullRequest {
            number,
            html_url: String::new(),
            title: String::new(),
            body: None,
            base: crate::forge::types::PullRequestRef {
                ref_name: "main".to_string(),
                label: "owner:main".to_string(),
                sha: String::new(),
                repo_id: base_repo,
            },
            head: crate::forge::types::PullRequestRef {
                ref_name: head_ref.to_string(),
                label: String::new(),
                sha: "222222222222".to_string(),
                repo_id: head_repo,
            },
            draft: false,
            node_id: String::new(),
            merged_at: None,
            requested_reviewers: vec![],
            author: "alice".to_string(),
            stack: None,
        }
    }

    fn ctx<'a>(pr: &'a PullRequest, is_open: bool) -> CheckoutContext<'a> {
        CheckoutContext {
            pr,
            origin: super::super::pr_ref::classify_pr_origin(pr),
            is_open,
            remote_name: "origin",
            default_branch: "main",
        }
    }

    #[test]
    fn bookmark_naming_handles_same_repo_forks_collisions_and_deleted_refs() {
        let empty = BookmarkInventory::default();

        // Same-repo open PR uses head branch name and tracks remote.
        let p = pr(10, "feat/auth", Some(1), Some(1));
        assert_eq!(
            choose_bookmark_name(None, &ctx(&p, true), &empty, "222222222222").unwrap(),
            BookmarkChoice {
                name: "feat/auth".to_string(),
                action: BookmarkAction::Create,
                track_remote: true,
            }
        );

        // Same-repo closed PR uses head branch name locally without remote tracking.
        assert_eq!(
            choose_bookmark_name(None, &ctx(&p, false), &empty, "222222222222").unwrap(),
            BookmarkChoice {
                name: "feat/auth".to_string(),
                action: BookmarkAction::Create,
                track_remote: false,
            }
        );

        // Existing synced remote-tracking bookmark on origin reuses via SyncTracked when open.
        let synced = inv(
            vec![bm("feat/auth", "111111111111", true, true, &["origin"])],
            &[],
        );
        assert_eq!(
            choose_bookmark_name(None, &ctx(&p, true), &synced, "222222222222").unwrap(),
            BookmarkChoice {
                name: "feat/auth".to_string(),
                action: BookmarkAction::SyncTracked,
                track_remote: true,
            }
        );
        // Closed same-repo PR must NOT SyncTracked (it fetches via temp ref).
        assert!(choose_bookmark_name(None, &ctx(&p, false), &synced, "222222222222").is_err());

        // Same-repo collision with unrelated local work refuses with --bookmark.
        let local_same = inv(
            vec![bm("feat/auth", "111111111111", false, false, &[])],
            &[],
        );
        let err =
            choose_bookmark_name(None, &ctx(&p, true), &local_same, "222222222222").unwrap_err();
        assert!(err.to_string().contains("--bookmark"), "{err}");

        // Conflicted local bookmark refuses before any mutation.
        let conflicted = inv(vec![], &["feat/auth"]);
        let err =
            choose_bookmark_name(None, &ctx(&p, true), &conflicted, "222222222222").unwrap_err();
        assert!(err.to_string().contains("conflicted"), "{err}");

        // Bookmark tracking a different remote refuses (even at matching commit).
        let other_remote = inv(
            vec![bm("feat/auth", "222222222222", true, true, &["backup"])],
            &[],
        );
        let err =
            choose_bookmark_name(None, &ctx(&p, true), &other_remote, "222222222222").unwrap_err();
        assert!(err.to_string().contains("backup"), "{err}");

        // Explicit --bookmark refuses default_branch and invalid names.
        assert!(
            choose_bookmark_name(Some("main"), &ctx(&p, true), &empty, "222222222222").is_err()
        );
        assert!(
            choose_bookmark_name(Some("bad..name"), &ctx(&p, true), &empty, "222222222222")
                .is_err()
        );
    }

    #[test]
    fn same_repo_default_branch_override_deleted_and_bidi_never_track_remote() {
        let empty = BookmarkInventory::default();
        let p = pr(10, "feat/auth", Some(1), Some(1));

        // Open same-repo PR with explicit --bookmark never tracks remote (even if name matches).
        assert_eq!(
            choose_bookmark_name(Some("review"), &ctx(&p, true), &empty, "222222222222").unwrap(),
            BookmarkChoice {
                name: "review".to_string(),
                action: BookmarkAction::Create,
                track_remote: false,
            }
        );
        assert_eq!(
            choose_bookmark_name(Some("feat/auth"), &ctx(&p, true), &empty, "222222222222")
                .unwrap(),
            BookmarkChoice {
                name: "feat/auth".to_string(),
                action: BookmarkAction::Create,
                track_remote: false,
            }
        );

        // Open same-repo PR named `main` (default branch) falls back to `pr-<N>` without tracking.
        let same_main = pr(14, "main", Some(1), Some(1));
        assert_eq!(
            choose_bookmark_name(None, &ctx(&same_main, true), &empty, "222222222222").unwrap(),
            BookmarkChoice {
                name: "pr-14".to_string(),
                action: BookmarkAction::Create,
                track_remote: false,
            }
        );

        // Forgejo deleted branch (`refs/pull/13/head`) on open or closed same-repo falls back to
        // `pr-13` without remote tracking.
        let deleted = pr(13, "refs/pull/13/head", Some(1), Some(1));
        assert_eq!(
            choose_bookmark_name(None, &ctx(&deleted, true), &empty, "222222222222").unwrap(),
            BookmarkChoice {
                name: "pr-13".to_string(),
                action: BookmarkAction::Create,
                track_remote: false,
            }
        );
        assert_eq!(
            choose_bookmark_name(None, &ctx(&deleted, false), &empty, "222222222222").unwrap(),
            BookmarkChoice {
                name: "pr-13".to_string(),
                action: BookmarkAction::Create,
                track_remote: false,
            }
        );

        // Invisible/bidi Unicode format chars are rejected and fall back to `pr-<N>`.
        assert!(!is_valid_bookmark_name("main\u{200B}"));
        assert!(!is_valid_bookmark_name("feat\u{202E}txt"));
        let spoofing_same = pr(15, "main\u{200B}", Some(1), Some(1));
        assert_eq!(
            choose_bookmark_name(None, &ctx(&spoofing_same, true), &empty, "222222222222").unwrap(),
            BookmarkChoice {
                name: "pr-15".to_string(),
                action: BookmarkAction::Create,
                track_remote: false,
            }
        );
    }

    #[test]
    fn fork_pr_defaults_to_pr_number_never_fork_branch_name() {
        let empty = BookmarkInventory::default();
        let fork = pr(42, "release", Some(99), Some(1));
        assert_eq!(
            choose_bookmark_name(None, &ctx(&fork, true), &empty, "222222222222").unwrap(),
            BookmarkChoice {
                name: "pr-42".to_string(),
                action: BookmarkAction::Create,
                track_remote: false,
            }
        );
        let fork_main = pr(12, "main", Some(99), Some(1));
        assert_eq!(
            choose_bookmark_name(None, &ctx(&fork_main, true), &empty, "222222222222").unwrap(),
            BookmarkChoice {
                name: "pr-12".to_string(),
                action: BookmarkAction::Create,
                track_remote: false,
            }
        );
        // Explicit --bookmark overrides pr-<N>.
        assert_eq!(
            choose_bookmark_name(Some("review-42"), &ctx(&fork, true), &empty, "222222222222")
                .unwrap(),
            BookmarkChoice {
                name: "review-42".to_string(),
                action: BookmarkAction::Create,
                track_remote: false,
            }
        );
    }

    #[test]
    fn bookmark_name_validation_covers_all_illegal_forms_and_valid_dots() {
        for valid in ["feat/v1.0", "a.b", "fix_1-2", "release/2026.12"] {
            assert!(is_valid_bookmark_name(valid), "expected valid: {valid:?}");
        }
        for invalid in [
            "",
            ".",
            "..",
            "@",
            "HEAD",
            "refs/heads/main",
            "-flag",
            "/leading",
            "trailing/",
            "a//b",
            "a..b",
            "a@{0}",
            "a\x07b",
            "a b",
            "a/.hidden",
            "a./b",
            "a/b.lock",
            "a.lock/b",
        ] {
            assert!(
                !is_valid_bookmark_name(invalid),
                "expected invalid: {invalid:?}"
            );
        }
    }

    #[test]
    fn unknown_remote_tracking_reuses_same_commit_and_refuses_different_commit() {
        let p = pr(20, "feat/unknown-remote", Some(1), Some(1));
        let inv_unknown = BookmarkInventory {
            bookmarks: vec![CheckoutBookmark {
                bookmark: Bookmark {
                    name: "feat/unknown-remote".to_string(),
                    commit_id: "111111111111".to_string(),
                    change_id: "chg".to_string(),
                    has_remote: true,
                    is_synced: true,
                },
                remotes: vec![],
            }],
            conflicted: vec![],
        };
        assert_eq!(
            choose_bookmark_name(None, &ctx(&p, true), &inv_unknown, "111111111111").unwrap(),
            BookmarkChoice {
                name: "feat/unknown-remote".to_string(),
                action: BookmarkAction::Reuse,
                track_remote: true,
            }
        );
        let err =
            choose_bookmark_name(None, &ctx(&p, true), &inv_unknown, "222222222222").unwrap_err();
        assert!(err.to_string().contains("unknown remote"), "{err}");
    }

    proptest! {
        #[test]
        fn choose_bookmark_name_always_returns_valid_non_trunk_name(
            head_ref in prop_oneof![
                Just("main".to_string()),
                Just("refs/pull/1/head".to_string()),
                any::<String>(),
            ],
            is_fork in any::<bool>(),
            n in 1u64..100_000,
        ) {
            let p = pr(n, &head_ref, Some(if is_fork { 2 } else { 1 }), Some(1));
            let empty = BookmarkInventory::default();
            let chosen = choose_bookmark_name(None, &ctx(&p, true), &empty, "222222222222").unwrap();
            prop_assert!(is_valid_bookmark_name(&chosen.name), "invalid {:?}", chosen.name);
            prop_assert_ne!(chosen.name.as_str(), "main");
            if is_fork || head_ref == "main" || !is_valid_bookmark_name(&head_ref) {
                prop_assert!(!chosen.track_remote);
            }
        }

        #[test]
        fn fork_pr_without_override_always_uses_pr_number(
            head_ref in any::<String>(),
            n in 1u64..100_000,
        ) {
            let p = pr(n, &head_ref, Some(99), Some(1));
            let empty = BookmarkInventory::default();
            let chosen = choose_bookmark_name(None, &ctx(&p, true), &empty, "222222222222").unwrap();
            prop_assert_eq!(chosen.name, format!("pr-{n}"));
        }
    }
}
