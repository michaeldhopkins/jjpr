mod fetch;
pub mod revset;
pub mod runner;
pub mod stale;
pub mod templates;
pub mod types;
pub mod version;

pub use runner::JjRunner;
pub use types::*;

use std::path::{Path, PathBuf};

use anyhow::Result;

/// Trait abstracting jj operations for testability.
///
/// A parameter named for a revset (`source`, `destination`, `root`, `base`,
/// `revset`) is a revset, built with [`revset`]: a bookmark name passed there
/// must go through [`revset::symbol`]. A parameter named for a bookmark is a
/// name, which the implementation quotes.
pub trait Jj: Send + Sync {
    fn git_fetch(&self) -> Result<()>;
    /// The configured local `user.email`, or empty if unset. Seeds the set of
    /// identities that count as you. Defaults to empty for stubs.
    fn get_user_email(&self) -> Result<String> {
        Ok(String::new())
    }
    fn get_my_bookmarks(&self) -> Result<Vec<Bookmark>>;
    /// Bookmarks to display in `status`, regardless of author (unlike
    /// [`Jj::get_my_bookmarks`], which is author-scoped for the mutating
    /// commands). This surfaces a coworker's branch you've stacked on.
    ///
    /// `all_owned_stacks = false` (the bare working-copy view) discovers only
    /// the working copy's ancestry — cheap, and all `infer_target_stack` needs.
    /// `true` (positional or `--all`) also includes your own stacks elsewhere so
    /// they're findable by name, at the cost of a much larger ancestor closure.
    /// Defaults to `get_my_bookmarks` for stubs that don't distinguish.
    fn get_status_bookmarks(&self, all_owned_stacks: bool) -> Result<Vec<Bookmark>> {
        let _ = all_owned_stacks;
        self.get_my_bookmarks()
    }
    /// Get all changes between trunk and `to_commit_id`.
    fn get_changes_to_commit(&self, to_commit_id: &str) -> Result<Vec<LogEntry>>;
    fn get_git_remotes(&self) -> Result<Vec<GitRemote>>;
    fn get_default_branch(&self) -> Result<String>;
    fn push_bookmark(&self, name: &str, remote: &str) -> Result<()>;
    fn get_working_copy_commit_id(&self) -> Result<String>;
    /// `@` and the commits it sits on. Read before and after a fetch to tell whether the
    /// fetch rewrote them. Defaults to empty for stubs.
    fn working_copy_view(&self) -> Result<types::WorkingCopyView> {
        Ok(types::WorkingCopyView::default())
    }
    /// Rebase the subtree rooted at `source` onto `destination`.
    /// Runs `jj rebase -s <source> -d <destination>`.
    fn rebase_onto(&self, source: &str, destination: &str) -> Result<()>;
    /// [`Jj::rebase_onto`] with `--skip-emptied`: a commit the rebase leaves
    /// empty is abandoned. Restacking a survivor whose merged base was squashed
    /// into trunk drops the merged commits this way. Stubs that never restack
    /// need not implement it.
    fn rebase_onto_skipping_emptied(&self, source: &str, destination: &str) -> Result<()> {
        let _ = (source, destination);
        anyhow::bail!("rebase_onto_skipping_emptied is not implemented here")
    }
    /// `jj rebase -s <source> -d <each destination>`: a merge commit keeps its
    /// other parents while one is swapped for trunk. Stubs that never restack
    /// need not implement it.
    fn rebase_onto_all(&self, source: &str, destinations: &[String]) -> Result<()> {
        let _ = (source, destinations);
        anyhow::bail!("rebase_onto_all is not implemented here")
    }
    /// Bookmarks skipped so far because they point at a missing or conflicted
    /// commit. Stubs without such bookmarks need not implement it.
    fn stale_bookmarks(&self) -> Vec<String> {
        Vec::new()
    }
    /// `jj bookmark forget <name>`: drop a local bookmark without pushing a
    /// deletion.
    fn forget_bookmark(&self, name: &str) -> Result<()> {
        let _ = name;
        anyhow::bail!("forget_bookmark is not implemented here")
    }
    /// Abandon every commit in `revset` (`jj abandon`). Restacking drops the
    /// merged commits a survivor no longer sits on this way. Stubs that never
    /// restack need not implement it.
    fn abandon(&self, revset: &str) -> Result<()> {
        let _ = revset;
        anyhow::bail!("abandon is not implemented here")
    }
    /// Create a merge commit combining the bookmarks named `bookmark` and
    /// `dest` (names, not revsets), then move the bookmark to it. Used for
    /// merge-based reconciliation (avoids force pushes).
    fn merge_into(&self, bookmark: &str, dest: &str) -> Result<()>;

    /// True if every parent of `root` is already an ancestor of `base` — i.e.
    /// the change rooted at `root` sits cleanly on `base`'s history, so rebasing
    /// it onto `base` would only rewrite SHAs without changing the diff.
    ///
    /// Used by the post-merge reconcile to skip a needless rebase+force-push of
    /// descendants after a merge-commit landing (where the merged commit stays
    /// in trunk): the descendant is already based on trunk, so only the PR base
    /// needs retargeting. Force-pushing an unchanged rebase would dismiss
    /// standing approvals under branch protection for nothing.
    ///
    /// Defaults to `false` so stubs keep the always-rebase behavior.
    fn is_rooted_in(&self, root: &str, base: &str) -> Result<bool> {
        let _ = (root, base);
        Ok(false)
    }
    /// Resolve a change ID to its commit IDs. Returns >1 if divergent.
    fn resolve_change_id(&self, change_id: &str) -> Result<Vec<String>>;
    /// Check whether the commit at `revset` has unresolved conflicts.
    fn is_conflicted(&self, revset: &str) -> Result<bool>;
    /// The change id of the oldest conflicted commit in `revset`, to name in
    /// the resolve command. `None` when there is none or it cannot be told;
    /// the message then says how to list them instead.
    fn first_conflict(&self, revset: &str) -> Result<Option<String>> {
        let _ = revset;
        Ok(None)
    }

    /// Snapshot the working copy into `@` — capture the user's current edits.
    /// jjpr is otherwise working-copy-agnostic (it never snapshots incidentally);
    /// user-invoked commands like `submit` call this once so they act on the
    /// user's latest state, while the autonomous watch loop never does (it
    /// operates on committed, bookmarked state). Default is inert for stubs.
    fn snapshot(&self) -> Result<()> {
        Ok(())
    }

    /// Snapshot the working copy only when `@` is in `descendants(source)`, the
    /// subtree a rebase rooted at `source` moves (and so would snapshot anyway).
    /// Lets a caller record the user's edits in an operation it can restore to.
    /// Returns whether it snapshotted.
    fn snapshot_if_moved_by(&self, _source: &str) -> Result<bool> {
        Ok(false)
    }

    // --- Operation-log awareness (concurrent-modification recovery) ---
    //
    // A second jj process mutating the same repo (e.g. `jjpr watch` racing a
    // foreground command) forks the operation log; jj then reconciles the two
    // heads. jj preserves both sides' commits, so the only corruption signature
    // is a divergent change — which `divergent_change_ids` reports directly. On
    // that signal the reconcile gates before its rebase, or rolls only the rebase
    // back to `current_operation_id`'s post-fetch value via `restore_operation`.
    // The defaults are inert so test stubs that don't care keep compiling.

    /// The id of the current (head) operation in the operation log. Captured
    /// after fetch as the point to `restore_operation` back to if a rebase mangles.
    fn current_operation_id(&self) -> Result<String> {
        Ok(String::new())
    }

    /// Change ids that are divergent (one change id on multiple visible commits).
    /// Non-empty is the corruption signal left by a concurrent op-log reconcile
    /// (or a rebase racing one) — the sole thing recovery gates on.
    fn divergent_change_ids(&self) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    /// Roll the repo back to `op_id` (`jj op restore`). The recovery primitive:
    /// undo only our own mangling rebase, back to the clean post-fetch op.
    fn restore_operation(&self, _op_id: &str) -> Result<()> {
        Ok(())
    }

    /// `restore_operation` without snapshotting or updating the working copy, for
    /// an `@` that is the same commit at both operations: its unsnapshotted
    /// edits stay on disk. Fails, restoring nothing, when `@` differs between
    /// the two operations.
    fn restore_operation_keeping_working_copy(&self, _op_id: &str) -> Result<()> {
        Ok(())
    }

    /// `jjpr watch` calls this at the top of each poll. Recording for `jjpr
    /// undo` starts a new entry here, so each poll is undone on its own.
    fn checkpoint(&self) {}

    /// Underlying Git directory (`jj git root`), supporting colocated,
    /// non-colocated, and multi-workspace repos.
    fn git_root(&self) -> Result<PathBuf> {
        anyhow::bail!("git_root is not implemented here")
    }

    /// Fetch `src_ref` from `remote` into `dst_ref` via `git --git-dir <git_dir> fetch`.
    fn git_fetch_ref(
        &self,
        git_dir: &Path,
        remote: &str,
        src_ref: &str,
        dst_ref: &str,
    ) -> Result<()> {
        let _ = (git_dir, remote, src_ref, dst_ref);
        anyhow::bail!("git_fetch_ref is not implemented here")
    }

    /// Delete a git ref via `git --git-dir <git_dir> update-ref -d <ref_name>`.
    fn git_delete_ref(&self, git_dir: &Path, ref_name: &str) -> Result<()> {
        let _ = (git_dir, ref_name);
        anyhow::bail!("git_delete_ref is not implemented here")
    }

    /// Point a git ref at an already-imported `commit_id` via
    /// `git --git-dir <git_dir> update-ref <ref_name> <commit_id>`.
    fn git_update_ref(&self, git_dir: &Path, ref_name: &str, commit_id: &str) -> Result<()> {
        let _ = (git_dir, ref_name, commit_id);
        anyhow::bail!("git_update_ref is not implemented here")
    }

    /// Import changes made in the underlying Git repo (`jj git import`).
    fn git_import(&self) -> Result<()> {
        anyhow::bail!("git_import is not implemented here")
    }

    /// Import changes made in the underlying Git repo (`jj git import`),
    /// updating the working copy when `@` sits on `bookmark` so force-pushed
    /// remote updates do not leave the working copy stale.
    fn git_import_for_bookmark(&self, _bookmark: &str) -> Result<()> {
        self.git_import()
    }

    /// Every local bookmark in the repo (not scoped to `mine()` or `@`).
    fn list_all_local_bookmarks(&self) -> Result<Vec<Bookmark>> {
        self.get_my_bookmarks()
    }

    /// Local bookmark inventory for `checkout`: usable bookmarks with their
    /// associated remotes plus conflicted/unreadable bookmark names.
    fn checkout_bookmark_inventory(&self) -> Result<types::BookmarkInventory> {
        let bookmarks = self
            .list_all_local_bookmarks()?
            .into_iter()
            .map(|bookmark| types::CheckoutBookmark {
                bookmark,
                remotes: Vec::new(),
            })
            .collect();
        Ok(types::BookmarkInventory {
            bookmarks,
            conflicted: self.stale_bookmarks(),
        })
    }

    /// Resolve a revset to a single commit ID, or `None` if empty.
    fn resolve_revision(&self, revset: &str) -> Result<Option<String>> {
        let _ = revset;
        anyhow::bail!("resolve_revision is not implemented here")
    }

    /// Create a local bookmark pointing at `revset` (`jj bookmark create <name> -r <revset>`).
    fn create_bookmark(&self, name: &str, revset: &str) -> Result<()> {
        let _ = (name, revset);
        anyhow::bail!("create_bookmark is not implemented here")
    }

    /// Track a remote bookmark (`jj bookmark track <name> --remote <remote>`).
    fn track_bookmark(&self, name: &str, remote: &str) -> Result<()> {
        let _ = (name, remote);
        anyhow::bail!("track_bookmark is not implemented here")
    }

    /// Create a new working-copy change on top of `revset` (`jj new <revset>`).
    fn new_working_copy(&self, revset: &str) -> Result<()> {
        let _ = revset;
        anyhow::bail!("new_working_copy is not implemented here")
    }
}
