//! Construction, identity configuration, and raw jj command execution for [`JjRunner`].

use std::path::{Path, PathBuf};

use anyhow::Result;
use vcs_runner::{jj_available, run_jj_utf8, run_jj_utf8_ignore_wc};

use super::super::revset;
use super::JjRunner;
use crate::verbose;

impl JjRunner {
    pub fn new(repo_path: PathBuf) -> Result<Self> {
        if !jj_available() {
            anyhow::bail!("jj not found. Install it: https://jj-vcs.github.io/jj/");
        }

        if !repo_path.join(".jj").is_dir() {
            anyhow::bail!("{} is not a jj repository", repo_path.display());
        }

        Ok(Self {
            repo_path,
            owned_revset: "mine()".to_string(),
            warned_stale: Default::default(),
            fetch_remote: None,
            owns_working_copy: Default::default(),
        })
    }

    /// Make `remote` the one a fetch requires (issue #11). Other remotes are
    /// still fetched, since trunk can live on one, but a failure on them is a
    /// warning: a mirror the network cannot reach must not stop a submit.
    pub fn set_fetch_remote(&mut self, remote: Option<String>) {
        self.fetch_remote = remote;
    }

    /// Widen ownership discovery to every identity in `identity` (multiple
    /// commit emails across machines). Call once, after resolving the forge, and
    /// before discovery. Left unset, discovery uses `mine()` — the prior
    /// single-local-email behavior.
    pub fn set_identity(&mut self, identity: &crate::identity::Identity) {
        self.owned_revset = identity.owned_revset();
    }

    /// Run jj **working-copy-agnostically** — never snapshots or moves the
    /// user's checkout. This is jjpr's default: as a background actor it operates
    /// on committed, bookmarked state, so it must not perturb a live working
    /// copy. Returns lossy-decoded stdout, trimmed.
    pub(super) fn run_jj(&self, args: &[&str]) -> Result<String> {
        Ok(verbose::jj_ignoring_wc(args, || {
            run_jj_utf8_ignore_wc(&self.repo_path, args)
        })?)
    }

    /// Run jj **allowing** it to snapshot/update the working copy. Reserved for
    /// the few operations that intentionally touch `@`: an explicit snapshot, and
    /// the reconcile rebase/merge when the user is sitting on the affected commit.
    pub(super) fn run_jj_touching_wc(&self, args: &[&str]) -> Result<String> {
        Ok(verbose::jj(args, || run_jj_utf8(&self.repo_path, args))?)
    }

    /// Run a stack-rewriting op (rebase/merge) working-copy-aware: touch the
    /// working copy only when `@` is inside `descendants(affected)` — then jj
    /// moves `@` and carries the user's edits along; otherwise stay agnostic so
    /// an unrelated checkout is never snapshotted or moved. Falls back to the
    /// safe (WC-updating) path if we can't tell.
    pub(super) fn run_stack_op(&self, affected: &str, args: &[&str]) -> Result<String> {
        if self.working_copy_in_subtree(affected).unwrap_or(true) {
            self.run_jj_touching_wc(args)
        } else {
            self.run_jj(args)
        }
    }

    pub fn repo_path(&self) -> &Path {
        &self.repo_path
    }

    /// Whether the working-copy commit (`@`) is within `descendants(source)` —
    /// i.e. a rebase rooted at `source` would move it, so jj must update the
    /// working copy. Checked working-copy-agnostically (via `run_jj`) so the
    /// check itself never snapshots the user's uncommitted edits.
    pub(super) fn working_copy_in_subtree(&self, source: &str) -> Result<bool> {
        let revset = revset::working_copy_under(source);
        let out = self.run_jj(&["log", "-r", &revset, "--no-graph", "-T", r#""x""#])?;
        Ok(!out.trim().is_empty())
    }
}
