use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::Result;

use jjpr::checkout::{CheckoutOptions, run_with_forge};
use jjpr::forge::{
    AuthScheme, ForgeClient, ForgeKind, ForgejoForge, GitHubForge, GitLabForge, PaginationStyle,
    types::RepoInfo,
};
use jjpr::jj::Jj;
use jjpr::jj::types::{Bookmark, GitRemote, LogEntry};

struct MockJj {
    calls: Mutex<Vec<String>>,
    imported_commit: String,
}

impl MockJj {
    fn new(imported_commit: &str) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            imported_commit: imported_commit.to_string(),
        }
    }

    fn log(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl Jj for MockJj {
    fn git_fetch(&self) -> Result<()> {
        Ok(())
    }
    fn get_my_bookmarks(&self) -> Result<Vec<Bookmark>> {
        Ok(vec![])
    }
    fn list_all_local_bookmarks(&self) -> Result<Vec<Bookmark>> {
        Ok(vec![])
    }
    fn get_changes_to_commit(&self, _: &str) -> Result<Vec<LogEntry>> {
        Ok(vec![])
    }
    fn get_git_remotes(&self) -> Result<Vec<GitRemote>> {
        Ok(vec![])
    }
    fn get_default_branch(&self) -> Result<String> {
        Ok("main".to_string())
    }
    fn push_bookmark(&self, _: &str, _: &str) -> Result<()> {
        Ok(())
    }
    fn get_working_copy_commit_id(&self) -> Result<String> {
        Ok("wc".to_string())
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
    fn git_root(&self) -> Result<PathBuf> {
        Ok(PathBuf::from("/tmp/repo/.git"))
    }
    fn git_fetch_ref(&self, _: &Path, remote: &str, src_ref: &str, dst_ref: &str) -> Result<()> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("fetch:{remote}:{src_ref}:{dst_ref}"));
        Ok(())
    }
    fn git_delete_ref(&self, _: &Path, ref_name: &str) -> Result<()> {
        self.calls.lock().unwrap().push(format!("del:{ref_name}"));
        Ok(())
    }
    fn git_update_ref(&self, _: &Path, ref_name: &str, commit_id: &str) -> Result<()> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("update:{ref_name}:{commit_id}"));
        Ok(())
    }
    fn git_import(&self) -> Result<()> {
        self.calls.lock().unwrap().push("import".to_string());
        Ok(())
    }
    fn resolve_revision(&self, revset: &str) -> Result<Option<String>> {
        self.calls.lock().unwrap().push(format!("resolve:{revset}"));
        Ok(Some(self.imported_commit.clone()))
    }
    fn create_bookmark(&self, name: &str, revset: &str) -> Result<()> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("create:{name}:{revset}"));
        Ok(())
    }
    fn track_bookmark(&self, name: &str, remote: &str) -> Result<()> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("track:{name}:{remote}"));
        Ok(())
    }
    fn new_working_copy(&self, revset: &str) -> Result<()> {
        self.calls.lock().unwrap().push(format!("new:{revset}"));
        Ok(())
    }
}

struct StubHttpServer {
    base_url: String,
    _handle: std::thread::JoinHandle<()>,
}

impl StubHttpServer {
    fn serve_once(expected_path: &str, body: &str) -> Self {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let expected_path = expected_path.to_string();
        let body = body.to_string();
        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let status = if req.contains(&expected_path) {
                    "200 OK"
                } else {
                    "404 Not Found"
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        Self {
            base_url: format!("http://{addr}"),
            _handle: handle,
        }
    }
}

fn repo() -> RepoInfo {
    RepoInfo {
        owner: "o".to_string(),
        repo: "r".to_string(),
    }
}

#[test]
fn checkout_works_across_github_gitlab_and_forgejo_http_payloads() {
    let gh_body = r#"{"number":11,"html_url":"https://github.com/o/r/pull/11","title":"GH",
        "state":"open","merged_at":null,"node_id":"PR_11",
        "base":{"ref":"main","repo":{"id":1}},"head":{"ref":"feat-gh","label":"o:feat-gh","sha":"1111111aaaa","repo":{"id":1}}}"#;
    let gh_srv = StubHttpServer::serve_once("/repos/o/r/pulls/11", gh_body);
    let gh = GitHubForge::new(ForgeClient::new(
        &gh_srv.base_url,
        "t".into(),
        AuthScheme::Bearer,
        PaginationStyle::LinkHeader,
    ));
    let jj_gh = MockJj::new("1111111aaaa");
    run_with_forge(
        &jj_gh,
        &gh,
        ForgeKind::GitHub,
        "origin",
        &repo(),
        CheckoutOptions {
            pr_input: "https://github.com/o/r/pull/11",
            bookmark_override: None,
            dry_run: false,
        },
    )
    .unwrap();
    assert!(jj_gh.log().iter().any(|l| {
        l.starts_with("fetch:origin:refs/pull/11/head:refs/remotes/jjpr-checkout/tmp-11-")
    }));
    assert!(
        jj_gh
            .log()
            .iter()
            .any(|l| l == "update:refs/remotes/origin/feat-gh:1111111aaaa")
    );
    assert!(jj_gh.log().iter().any(|l| l == "track:feat-gh:origin"));

    let gl_body = r#"{"iid":22,"web_url":"https://gitlab.com/o/r/-/merge_requests/22","title":"GL Fork",
        "state":"opened","target_branch":"main","source_branch":"patch-gl","sha":"2222222bbbb",
        "source_project_id":99,"target_project_id":10}"#;
    let gl_srv = StubHttpServer::serve_once("/projects/o%2Fr/merge_requests/22", gl_body);
    let gl = GitLabForge::new(ForgeClient::new(
        &gl_srv.base_url,
        "t".into(),
        AuthScheme::PrivateToken,
        PaginationStyle::LinkHeader,
    ));
    let jj_gl = MockJj::new("2222222bbbb");
    run_with_forge(
        &jj_gl,
        &gl,
        ForgeKind::GitLab,
        "origin",
        &repo(),
        CheckoutOptions {
            pr_input: "22",
            bookmark_override: None,
            dry_run: false,
        },
    )
    .unwrap();
    assert!(jj_gl.log().iter().any(|l| l.starts_with(
        "fetch:origin:refs/merge-requests/22/head:refs/remotes/jjpr-checkout/tmp-22-"
    )));
    assert!(
        jj_gl
            .log()
            .iter()
            .any(|l| l == r#"create:pr-22:"2222222bbbb""#)
    );
}

#[test]
fn checkout_works_for_forgejo_http_payload() {
    let fj_body = r#"{"number":33,"html_url":"https://codeberg.org/o/r/pulls/33","title":"FJ",
        "state":"open","merged":false,
        "base":{"ref":"main","repo_id":10,"repo":{"id":10}},
        "head":{"ref":"feat-fj","label":"feat-fj","sha":"3333333cccc","repo_id":10,"repo":{"id":10}}}"#;
    let fj_srv = StubHttpServer::serve_once("/repos/o/r/pulls/33", fj_body);
    let fj = ForgejoForge::new(ForgeClient::new(
        &fj_srv.base_url,
        "t".into(),
        AuthScheme::Token,
        PaginationStyle::PageNumber { limit: 50 },
    ));
    let jj_fj = MockJj::new("3333333cccc");
    run_with_forge(
        &jj_fj,
        &fj,
        ForgeKind::Forgejo,
        "origin",
        &repo(),
        CheckoutOptions {
            pr_input: "https://codeberg.org/o/r/pulls/33",
            bookmark_override: None,
            dry_run: false,
        },
    )
    .unwrap();
    assert!(jj_fj.log().iter().any(|l| {
        l.starts_with("fetch:origin:refs/pull/33/head:refs/remotes/jjpr-checkout/tmp-33-")
    }));
    assert!(
        jj_fj
            .log()
            .iter()
            .any(|l| l == "update:refs/remotes/origin/feat-fj:3333333cccc")
    );
    assert!(jj_fj.log().iter().any(|l| l == "track:feat-fj:origin"));
}

#[test]
fn checkout_rejects_mismatched_url_before_touching_forge() {
    let gh = GitHubForge::new(ForgeClient::new(
        "http://127.0.0.1:9",
        "t".into(),
        AuthScheme::Bearer,
        PaginationStyle::LinkHeader,
    ));
    let jj = MockJj::new("1111111aaaa");
    let err = run_with_forge(
        &jj,
        &gh,
        ForgeKind::GitHub,
        "origin",
        &repo(),
        CheckoutOptions {
            pr_input: "https://github.com/other/repo/pull/11",
            bookmark_override: None,
            dry_run: false,
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("does not match remote"), "{err}");
    assert!(jj.log().is_empty());
}
