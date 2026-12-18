//! A [`Jj`] that records each push for `jjpr undo`, and passes everything else
//! straight through.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;

use crate::jj::Jj;
use crate::jj::types::{Bookmark, BookmarkInventory, GitRemote, LogEntry};

use super::journal::Action;
use super::recorder::Recorder;

pub struct RecordingJj<J> {
    inner: J,
    recorder: Arc<Recorder>,
}

impl<J: Jj> RecordingJj<J> {
    pub fn new(inner: J, recorder: Arc<Recorder>) -> Self {
        Self { inner, recorder }
    }
}

impl<J> Drop for RecordingJj<J> {
    fn drop(&mut self) {
        if self.recorder.finish()
            && let Some(hint) = super::report::after_command(self.recorder.command())
        {
            println!("{hint}");
        }
    }
}

impl<J: Jj> Jj for RecordingJj<J> {
    fn push_bookmark(&self, name: &str, remote: &str) -> Result<()> {
        let intent = match self.recorder.repo().targets(name, remote) {
            Ok(targets) => targets.local.map(|after| {
                self.recorder.intent(Action::Push {
                    bookmark: name.to_string(),
                    remote: remote.to_string(),
                    before: targets.remote,
                    after,
                    pr: self.recorder.open_pr_for(name),
                })
            }),
            Err(_) => {
                self.recorder.missed(format!("the push of '{name}'"));
                None
            }
        }
        .flatten();
        match self
            .recorder
            .around(|| self.inner.push_bookmark(name, remote))
        {
            Ok(()) => {
                self.recorder.confirm(intent, None);
                Ok(())
            }
            Err(e) => {
                self.recorder.retract(intent);
                Err(e)
            }
        }
    }

    fn checkpoint(&self) {
        self.recorder.checkpoint();
        self.inner.checkpoint();
    }

    fn git_fetch(&self) -> Result<()> {
        self.recorder.around_fetch(|| self.inner.git_fetch())
    }
    fn get_user_email(&self) -> Result<String> {
        self.inner.get_user_email()
    }
    fn get_my_bookmarks(&self) -> Result<Vec<Bookmark>> {
        self.inner.get_my_bookmarks()
    }
    fn get_status_bookmarks(&self, all_owned_stacks: bool) -> Result<Vec<Bookmark>> {
        self.inner.get_status_bookmarks(all_owned_stacks)
    }
    fn get_changes_to_commit(&self, to_commit_id: &str) -> Result<Vec<LogEntry>> {
        self.inner.get_changes_to_commit(to_commit_id)
    }
    fn get_git_remotes(&self) -> Result<Vec<GitRemote>> {
        self.inner.get_git_remotes()
    }
    fn get_default_branch(&self) -> Result<String> {
        self.inner.get_default_branch()
    }
    fn get_working_copy_commit_id(&self) -> Result<String> {
        self.inner.get_working_copy_commit_id()
    }
    fn working_copy_view(&self) -> Result<crate::jj::types::WorkingCopyView> {
        self.inner.working_copy_view()
    }
    fn rebase_onto(&self, source: &str, destination: &str) -> Result<()> {
        self.recorder
            .around(|| self.inner.rebase_onto(source, destination))
    }
    fn rebase_onto_skipping_emptied(&self, source: &str, destination: &str) -> Result<()> {
        self.recorder
            .around(|| self.inner.rebase_onto_skipping_emptied(source, destination))
    }
    fn rebase_onto_all(&self, source: &str, destinations: &[String]) -> Result<()> {
        self.recorder
            .around(|| self.inner.rebase_onto_all(source, destinations))
    }
    fn stale_bookmarks(&self) -> Vec<String> {
        self.inner.stale_bookmarks()
    }
    fn forget_bookmark(&self, name: &str) -> Result<()> {
        self.recorder.around(|| self.inner.forget_bookmark(name))
    }
    fn abandon(&self, revset: &str) -> Result<()> {
        self.recorder.around(|| self.inner.abandon(revset))
    }
    fn merge_into(&self, bookmark: &str, dest: &str) -> Result<()> {
        self.recorder
            .around(|| self.inner.merge_into(bookmark, dest))
    }
    fn is_rooted_in(&self, root: &str, base: &str) -> Result<bool> {
        self.inner.is_rooted_in(root, base)
    }
    fn resolve_change_id(&self, change_id: &str) -> Result<Vec<String>> {
        self.inner.resolve_change_id(change_id)
    }
    fn is_conflicted(&self, revset: &str) -> Result<bool> {
        self.inner.is_conflicted(revset)
    }
    fn first_conflict(&self, revset: &str) -> Result<Option<String>> {
        self.inner.first_conflict(revset)
    }
    fn snapshot(&self) -> Result<()> {
        self.recorder.around(|| self.inner.snapshot())
    }
    fn snapshot_if_moved_by(&self, source: &str) -> Result<bool> {
        self.inner.snapshot_if_moved_by(source)
    }
    fn current_operation_id(&self) -> Result<String> {
        self.inner.current_operation_id()
    }
    fn divergent_change_ids(&self) -> Result<Vec<String>> {
        self.inner.divergent_change_ids()
    }
    fn restore_operation(&self, op_id: &str) -> Result<()> {
        self.recorder.around(|| self.inner.restore_operation(op_id))
    }
    fn restore_operation_keeping_working_copy(&self, op_id: &str) -> Result<()> {
        self.recorder
            .around(|| self.inner.restore_operation_keeping_working_copy(op_id))
    }
    fn git_root(&self) -> Result<PathBuf> {
        self.inner.git_root()
    }
    fn git_fetch_ref(
        &self,
        git_dir: &Path,
        remote: &str,
        src_ref: &str,
        dst_ref: &str,
    ) -> Result<()> {
        self.inner.git_fetch_ref(git_dir, remote, src_ref, dst_ref)
    }
    fn git_delete_ref(&self, git_dir: &Path, ref_name: &str) -> Result<()> {
        self.inner.git_delete_ref(git_dir, ref_name)
    }
    fn git_update_ref(&self, git_dir: &Path, ref_name: &str, commit_id: &str) -> Result<()> {
        self.inner.git_update_ref(git_dir, ref_name, commit_id)
    }
    fn git_import(&self) -> Result<()> {
        self.inner.git_import()
    }
    fn git_import_for_bookmark(&self, bookmark: &str) -> Result<()> {
        self.inner.git_import_for_bookmark(bookmark)
    }
    fn list_all_local_bookmarks(&self) -> Result<Vec<Bookmark>> {
        self.inner.list_all_local_bookmarks()
    }
    fn checkout_bookmark_inventory(&self) -> Result<BookmarkInventory> {
        self.inner.checkout_bookmark_inventory()
    }
    fn resolve_revision(&self, revset: &str) -> Result<Option<String>> {
        self.inner.resolve_revision(revset)
    }
    fn create_bookmark(&self, name: &str, revset: &str) -> Result<()> {
        self.inner.create_bookmark(name, revset)
    }
    fn track_bookmark(&self, name: &str, remote: &str) -> Result<()> {
        self.inner.track_bookmark(name, remote)
    }
    fn new_working_copy(&self, revset: &str) -> Result<()> {
        self.inner.new_working_copy(revset)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::{Arc, Mutex};

    use anyhow::Result;

    use super::RecordingJj;
    use crate::jj::Jj;
    use crate::jj::types::{Bookmark, BookmarkInventory, CheckoutBookmark, GitRemote, LogEntry};
    use crate::undo::journal::Journal;
    use crate::undo::recorder::Recorder;
    use crate::undo::recorder::tests::{FakeRepo, meta};

    /// Answers the snapshot question as told and records restores and forwarded calls.
    #[derive(Default)]
    struct Plain {
        moved: bool,
        restored: Mutex<Vec<String>>,
        forwarded: Mutex<Vec<String>>,
    }

    impl Jj for Plain {
        fn snapshot_if_moved_by(&self, _: &str) -> Result<bool> {
            Ok(self.moved)
        }
        fn restore_operation_keeping_working_copy(&self, op_id: &str) -> Result<()> {
            self.restored.lock().unwrap().push(op_id.to_string());
            Ok(())
        }
        fn git_fetch(&self) -> Result<()> {
            Ok(())
        }
        fn get_my_bookmarks(&self) -> Result<Vec<Bookmark>> {
            Ok(vec![])
        }
        fn get_changes_to_commit(&self, _: &str) -> Result<Vec<LogEntry>> {
            Ok(vec![])
        }
        fn get_git_remotes(&self) -> Result<Vec<GitRemote>> {
            Ok(vec![])
        }
        fn get_default_branch(&self) -> Result<String> {
            Ok("main".into())
        }
        fn push_bookmark(&self, _: &str, _: &str) -> Result<()> {
            Ok(())
        }
        fn get_working_copy_commit_id(&self) -> Result<String> {
            Ok("wc".into())
        }
        fn rebase_onto(&self, _: &str, _: &str) -> Result<()> {
            Ok(())
        }
        fn merge_into(&self, _: &str, _: &str) -> Result<()> {
            Ok(())
        }
        fn resolve_change_id(&self, _: &str) -> Result<Vec<String>> {
            Ok(vec![])
        }
        fn is_conflicted(&self, _: &str) -> Result<bool> {
            Ok(false)
        }
        fn git_root(&self) -> Result<std::path::PathBuf> {
            self.forwarded.lock().unwrap().push("git_root".into());
            Ok(std::path::PathBuf::from("/fake/.git"))
        }
        fn git_fetch_ref(
            &self,
            _: &std::path::Path,
            remote: &str,
            src: &str,
            dst: &str,
        ) -> Result<()> {
            self.forwarded
                .lock()
                .unwrap()
                .push(format!("fetch:{remote}:{src}:{dst}"));
            Ok(())
        }
        fn git_delete_ref(&self, _: &std::path::Path, ref_name: &str) -> Result<()> {
            self.forwarded
                .lock()
                .unwrap()
                .push(format!("del:{ref_name}"));
            Ok(())
        }
        fn git_update_ref(
            &self,
            _: &std::path::Path,
            ref_name: &str,
            commit_id: &str,
        ) -> Result<()> {
            self.forwarded
                .lock()
                .unwrap()
                .push(format!("upd:{ref_name}:{commit_id}"));
            Ok(())
        }
        fn git_import(&self) -> Result<()> {
            self.forwarded.lock().unwrap().push("import".into());
            Ok(())
        }
        fn git_import_for_bookmark(&self, bookmark: &str) -> Result<()> {
            self.forwarded
                .lock()
                .unwrap()
                .push(format!("import_bm:{bookmark}"));
            Ok(())
        }
        fn list_all_local_bookmarks(&self) -> Result<Vec<Bookmark>> {
            self.forwarded.lock().unwrap().push("list_all".into());
            Ok(vec![Bookmark {
                name: "b1".into(),
                commit_id: "c1".into(),
                change_id: "ch1".into(),
                has_remote: false,
                is_synced: false,
            }])
        }
        fn checkout_bookmark_inventory(&self) -> Result<BookmarkInventory> {
            self.forwarded.lock().unwrap().push("inv".into());
            Ok(BookmarkInventory {
                bookmarks: vec![CheckoutBookmark {
                    bookmark: Bookmark {
                        name: "b1".into(),
                        commit_id: "c1".into(),
                        change_id: "ch1".into(),
                        has_remote: false,
                        is_synced: false,
                    },
                    remotes: vec![],
                }],
                conflicted: vec!["conf".into()],
            })
        }
        fn resolve_revision(&self, revset: &str) -> Result<Option<String>> {
            self.forwarded.lock().unwrap().push(format!("res:{revset}"));
            Ok(Some("resolved123".into()))
        }
        fn create_bookmark(&self, name: &str, revset: &str) -> Result<()> {
            self.forwarded
                .lock()
                .unwrap()
                .push(format!("create:{name}:{revset}"));
            Ok(())
        }
        fn track_bookmark(&self, name: &str, remote: &str) -> Result<()> {
            self.forwarded
                .lock()
                .unwrap()
                .push(format!("track:{name}:{remote}"));
            Ok(())
        }
        fn new_working_copy(&self, revset: &str) -> Result<()> {
            self.forwarded.lock().unwrap().push(format!("new:{revset}"));
            Ok(())
        }
    }

    /// Implements only what the trait requires.
    struct Bare;

    impl Jj for Bare {
        fn git_fetch(&self) -> Result<()> {
            Ok(())
        }
        fn get_my_bookmarks(&self) -> Result<Vec<Bookmark>> {
            Ok(vec![Bookmark {
                name: "mine".into(),
                commit_id: "c1".into(),
                change_id: "ch1".into(),
                has_remote: false,
                is_synced: false,
            }])
        }
        fn stale_bookmarks(&self) -> Vec<String> {
            vec!["stale".into()]
        }
        fn get_changes_to_commit(&self, _: &str) -> Result<Vec<LogEntry>> {
            Ok(vec![])
        }
        fn get_git_remotes(&self) -> Result<Vec<GitRemote>> {
            Ok(vec![])
        }
        fn get_default_branch(&self) -> Result<String> {
            Ok("main".into())
        }
        fn push_bookmark(&self, _: &str, _: &str) -> Result<()> {
            Ok(())
        }
        fn get_working_copy_commit_id(&self) -> Result<String> {
            Ok("wc".into())
        }
        fn rebase_onto(&self, _: &str, _: &str) -> Result<()> {
            Ok(())
        }
        fn merge_into(&self, _: &str, _: &str) -> Result<()> {
            Ok(())
        }
        fn resolve_change_id(&self, _: &str) -> Result<Vec<String>> {
            Ok(vec![])
        }
        fn is_conflicted(&self, _: &str) -> Result<bool> {
            Ok(false)
        }
    }

    fn recording(inner: Plain) -> (tempfile::TempDir, RecordingJj<Plain>) {
        let dir = tempfile::tempdir().unwrap();
        let rec = Recorder::start(
            Journal::at(dir.path().to_path_buf()),
            Box::new(Arc::new(FakeRepo::at("op"))),
            meta(),
        );
        (dir, RecordingJj::new(inner, rec))
    }

    #[test]
    fn a_stub_claims_no_snapshot_by_default() {
        assert!(!Bare.snapshot_if_moved_by("ch_next").unwrap());
    }

    #[test]
    fn the_snapshot_answer_comes_from_the_wrapped_jj() {
        for moved in [true, false] {
            let (_dir, jj) = recording(Plain {
                moved,
                ..Default::default()
            });
            assert_eq!(jj.snapshot_if_moved_by("ch_next").unwrap(), moved);
        }
    }

    #[test]
    fn a_restore_keeping_the_working_copy_reaches_the_wrapped_jj() {
        let (_dir, jj) = recording(Plain::default());
        jj.restore_operation_keeping_working_copy("op_before")
            .unwrap();
        assert_eq!(*jj.inner.restored.lock().unwrap(), vec!["op_before"]);
    }

    #[test]
    fn jj_trait_checkout_defaults_fail_or_delegate() {
        let p = std::path::Path::new("/tmp/g");
        assert!(Bare.git_root().is_err());
        assert!(Bare.git_fetch_ref(p, "origin", "a", "b").is_err());
        assert!(Bare.git_delete_ref(p, "r").is_err());
        assert!(Bare.git_update_ref(p, "r", "c").is_err());
        assert!(Bare.git_import().is_err());
        assert!(Bare.resolve_revision("@").is_err());
        assert!(Bare.create_bookmark("b", "@").is_err());
        assert!(Bare.track_bookmark("b", "origin").is_err());
        assert!(Bare.new_working_copy("@").is_err());

        let all = Bare.list_all_local_bookmarks().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].name, "mine");

        let inv = Bare.checkout_bookmark_inventory().unwrap();
        assert_eq!(inv.bookmarks.len(), 1);
        assert_eq!(inv.bookmarks[0].bookmark.name, "mine");
        assert_eq!(inv.conflicted, vec!["stale"]);
    }

    #[test]
    fn recording_jj_forwards_all_checkout_methods_to_inner() {
        let (_dir, jj) = recording(Plain::default());
        let p = std::path::Path::new("/fake/.git");
        assert_eq!(jj.git_root().unwrap(), p);
        jj.git_fetch_ref(p, "origin", "src", "dst").unwrap();
        jj.git_delete_ref(p, "refs/tmp").unwrap();
        jj.git_update_ref(p, "refs/r", "abc").unwrap();
        jj.git_import().unwrap();
        jj.git_import_for_bookmark("feat").unwrap();
        assert_eq!(jj.list_all_local_bookmarks().unwrap().len(), 1);
        let inv = jj.checkout_bookmark_inventory().unwrap();
        assert_eq!(inv.bookmarks.len(), 1);
        assert_eq!(inv.conflicted, vec!["conf"]);
        assert_eq!(
            jj.resolve_revision("rev").unwrap().as_deref(),
            Some("resolved123")
        );
        jj.create_bookmark("b", "c").unwrap();
        jj.track_bookmark("b", "origin").unwrap();
        jj.new_working_copy("b").unwrap();

        assert_eq!(
            *jj.inner.forwarded.lock().unwrap(),
            vec![
                "git_root",
                "fetch:origin:src:dst",
                "del:refs/tmp",
                "upd:refs/r:abc",
                "import",
                "import_bm:feat",
                "list_all",
                "inv",
                "res:rev",
                "create:b:c",
                "track:b:origin",
                "new:b",
            ]
        );
    }

    fn fn_names(source: &str) -> BTreeSet<&str> {
        source
            .split("fn ")
            .skip(1)
            .filter_map(|rest| rest.split(['(', '<']).next())
            .filter(|name| name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
            .collect()
    }

    /// A trait method left to its default here bypasses `inner`, so a recorded
    /// command would silently call the stub default instead of jj.
    #[test]
    fn every_jj_method_is_forwarded() {
        let trait_methods = fn_names(include_str!("../jj/mod.rs"));
        let forwarded = fn_names(include_str!("recording_jj.rs"));
        assert!(trait_methods.len() > 20, "found {trait_methods:?}");
        let missing: Vec<_> = trait_methods.difference(&forwarded).collect();
        assert!(missing.is_empty(), "not forwarded: {missing:?}");
    }
}
