//! Git/jj primitives for `jjpr checkout`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use vcs_runner::{git_available, is_transient_error, run_git_utf8, run_git_utf8_with_retry};

use super::super::templates::{self, BOOKMARK_TEMPLATE, CHECKOUT_BOOKMARK_TEMPLATE};
use super::super::types::{Bookmark, BookmarkInventory};
use super::super::{revset, version};
use super::JjRunner;
use crate::undo::journal::repo_store_dir;

fn git_dir_str<'a>(git_dir: &'a Path, missing_git_msg: &str) -> Result<&'a str> {
    if !git_available() {
        anyhow::bail!("{missing_git_msg}");
    }
    git_dir
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("non-UTF-8 git directory path: {}", git_dir.display()))
}

impl JjRunner {
    pub(super) fn do_git_root(&self) -> Result<PathBuf> {
        if let Ok(out) = self.run_jj(&["git", "root"]) {
            let trimmed = out.trim();
            if !trimmed.is_empty() {
                return Ok(PathBuf::from(trimmed));
            }
        }
        // Fallback for older jj or non-standard setups: read `.jj/repo/store/git_target`.
        let store = repo_store_dir(self.repo_path())?.join("store");
        let target = std::fs::read_to_string(store.join("git_target"))
            .context("failed to locate underlying git directory (`jj git root`)")?;
        let path = Path::new(target.trim());
        Ok(if path.is_absolute() {
            path.to_path_buf()
        } else {
            store.join(path)
        })
    }

    pub(super) fn do_git_fetch_ref(
        &self,
        git_dir: &Path,
        remote: &str,
        src_ref: &str,
        dst_ref: &str,
    ) -> Result<()> {
        let dir = git_dir_str(
            git_dir,
            "git not found. `jjpr checkout` needs git to fetch PR refs.",
        )?;
        let refspec = format!("+{src_ref}:{dst_ref}");
        let args = ["--git-dir", dir, "fetch", "--", remote, &refspec];
        crate::verbose::jj(&args, || {
            run_git_utf8_with_retry(self.repo_path(), &args, is_transient_error)
        })?;
        Ok(())
    }

    pub(super) fn do_git_delete_ref(&self, git_dir: &Path, ref_name: &str) -> Result<()> {
        let dir = git_dir_str(git_dir, "git not found")?;
        let args = ["--git-dir", dir, "update-ref", "-d", ref_name];
        crate::verbose::jj(&args, || run_git_utf8(self.repo_path(), &args))?;
        Ok(())
    }

    pub(super) fn do_git_update_ref(
        &self,
        git_dir: &Path,
        ref_name: &str,
        commit_id: &str,
    ) -> Result<()> {
        let dir = git_dir_str(git_dir, "git not found")?;
        let args = ["--git-dir", dir, "update-ref", ref_name, commit_id];
        crate::verbose::jj(&args, || run_git_utf8(self.repo_path(), &args))?;
        Ok(())
    }

    pub(super) fn do_git_import(&self) -> Result<()> {
        self.run_jj(&["git", "import"])?;
        Ok(())
    }

    pub(super) fn do_git_import_for_bookmark(&self, bookmark: &str) -> Result<()> {
        let sym = revset::symbol(bookmark);
        self.run_stack_op(&sym, &["git", "import"])?;
        Ok(())
    }

    pub(super) fn do_list_all_local_bookmarks(&self) -> Result<Vec<Bookmark>> {
        let output = self.run_jj(&["bookmark", "list", "--template", BOOKMARK_TEMPLATE])?;
        let (bookmarks, warnings) = templates::parse_bookmark_output(&output)?;
        self.warned_stale.warn(warnings);
        Ok(bookmarks)
    }

    pub(super) fn do_checkout_bookmark_inventory(&self) -> Result<BookmarkInventory> {
        let output =
            self.run_jj(&["bookmark", "list", "--template", CHECKOUT_BOOKMARK_TEMPLATE])?;
        let (bookmarks, conflicted) = templates::parse_bookmark_inventory(&output)?;
        self.warned_stale.warn(conflicted.clone());
        Ok(BookmarkInventory {
            bookmarks,
            conflicted,
        })
    }

    pub(super) fn do_resolve_revision(&self, revset: &str) -> Result<Option<String>> {
        let output = self.run_jj(&[
            "log",
            "-r",
            revset,
            "--no-graph",
            "--limit",
            "1",
            "--template",
            "commit_id",
        ])?;
        let trimmed = output.trim();
        Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
    }

    pub(super) fn do_create_bookmark(&self, name: &str, revset: &str) -> Result<()> {
        let sym = revset::symbol(name);
        self.run_jj(&["bookmark", "create", &sym, "-r", revset])?;
        Ok(())
    }

    pub(super) fn do_track_bookmark(&self, name: &str, remote: &str) -> Result<()> {
        if version::track_uses_remote_flag(version::installed_jj_version()) {
            let pattern = revset::exact_name(name);
            let remote_pattern = revset::exact_name(remote);
            self.run_jj(&["bookmark", "track", &pattern, "--remote", &remote_pattern])?;
        } else {
            let pattern = revset::exact_remote_bookmark_legacy(name, remote);
            self.run_jj(&["bookmark", "track", &pattern])?;
        }
        Ok(())
    }

    pub(super) fn do_new_working_copy(&self, revset: &str) -> Result<()> {
        self.run_jj_touching_wc(&["new", revset])?;
        Ok(())
    }
}
