use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::Result;

use jjpr::checkout::{CheckoutOptions, RemoteTarget, run_with_forge};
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
        self.calls.lock().expect("lock calls").clone()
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
        self.calls
            .lock()
            .expect("lock calls")
            .push("git_root".to_string());
        Ok(PathBuf::from("/tmp/repo/.git"))
    }
    fn git_fetch_ref(&self, _: &Path, remote: &str, src_ref: &str, dst_ref: &str) -> Result<()> {
        self.calls
            .lock()
            .expect("lock calls")
            .push(format!("fetch:{remote}:{src_ref}:{dst_ref}"));
        Ok(())
    }
    fn git_delete_ref(&self, _: &Path, ref_name: &str) -> Result<()> {
        self.calls
            .lock()
            .expect("lock calls")
            .push(format!("del:{ref_name}"));
        Ok(())
    }
    fn git_update_ref(&self, _: &Path, ref_name: &str, commit_id: &str) -> Result<()> {
        self.calls
            .lock()
            .expect("lock calls")
            .push(format!("update:{ref_name}:{commit_id}"));
        Ok(())
    }
    fn git_import(&self) -> Result<()> {
        self.calls
            .lock()
            .expect("lock calls")
            .push("import".to_string());
        Ok(())
    }
    fn resolve_revision(&self, revset: &str) -> Result<Option<String>> {
        self.calls
            .lock()
            .expect("lock calls")
            .push(format!("resolve:{revset}"));
        Ok(Some(self.imported_commit.clone()))
    }
    fn create_bookmark(&self, name: &str, revset: &str) -> Result<()> {
        self.calls
            .lock()
            .expect("lock calls")
            .push(format!("create:{name}:{revset}"));
        Ok(())
    }
    fn track_bookmark(&self, name: &str, remote: &str) -> Result<()> {
        self.calls
            .lock()
            .expect("lock calls")
            .push(format!("track:{name}:{remote}"));
        Ok(())
    }
    fn new_working_copy(&self, revset: &str) -> Result<()> {
        self.calls
            .lock()
            .expect("lock calls")
            .push(format!("new:{revset}"));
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
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind stub http listener");
        let addr = listener.local_addr().expect("stub listener local_addr");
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
    let info = repo();
    run_with_forge(
        &jj_gh,
        &gh,
        &RemoteTarget {
            forge_kind: ForgeKind::GitHub,
            remote_name: "origin",
            remote_host: Some("github.com"),
            repo_info: &info,
        },
        CheckoutOptions {
            pr_input: "https://github.com/o/r/pull/11",
            bookmark_override: None,
            dry_run: false,
        },
    )
    .unwrap();
    let pid = std::process::id();
    let gh_temp = format!("tmp-11-{pid}");
    assert_eq!(
        jj_gh.log(),
        vec![
            "git_root".to_string(),
            format!("fetch:origin:refs/pull/11/head:refs/remotes/jjpr-checkout/{gh_temp}"),
            "import".to_string(),
            format!(r#"resolve:remote_bookmarks(exact:"{gh_temp}", exact:"jjpr-checkout")"#),
            "update:refs/remotes/origin/feat-gh:1111111aaaa".to_string(),
            format!("del:refs/remotes/jjpr-checkout/{gh_temp}"),
            "import".to_string(),
            "track:feat-gh:origin".to_string(),
            r#"new:"feat-gh""#.to_string(),
        ]
    );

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
        &RemoteTarget {
            forge_kind: ForgeKind::GitLab,
            remote_name: "origin",
            remote_host: Some("gitlab.com"),
            repo_info: &info,
        },
        CheckoutOptions {
            pr_input: "22",
            bookmark_override: None,
            dry_run: false,
        },
    )
    .unwrap();
    let gl_temp = format!("tmp-22-{pid}");
    assert_eq!(
        jj_gl.log(),
        vec![
            "git_root".to_string(),
            format!(
                "fetch:origin:refs/merge-requests/22/head:refs/remotes/jjpr-checkout/{gl_temp}"
            ),
            "import".to_string(),
            format!(r#"resolve:remote_bookmarks(exact:"{gl_temp}", exact:"jjpr-checkout")"#),
            r#"create:pr-22:"2222222bbbb""#.to_string(),
            format!("del:refs/remotes/jjpr-checkout/{gl_temp}"),
            "import".to_string(),
            r#"new:"pr-22""#.to_string(),
        ]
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
    let info = repo();
    run_with_forge(
        &jj_fj,
        &fj,
        &RemoteTarget {
            forge_kind: ForgeKind::Forgejo,
            remote_name: "origin",
            remote_host: Some("codeberg.org"),
            repo_info: &info,
        },
        CheckoutOptions {
            pr_input: "https://codeberg.org/o/r/pulls/33",
            bookmark_override: None,
            dry_run: false,
        },
    )
    .unwrap();
    let pid = std::process::id();
    let fj_temp = format!("tmp-33-{pid}");
    assert_eq!(
        jj_fj.log(),
        vec![
            "git_root".to_string(),
            format!("fetch:origin:refs/pull/33/head:refs/remotes/jjpr-checkout/{fj_temp}"),
            "import".to_string(),
            format!(r#"resolve:remote_bookmarks(exact:"{fj_temp}", exact:"jjpr-checkout")"#),
            "update:refs/remotes/origin/feat-fj:3333333cccc".to_string(),
            format!("del:refs/remotes/jjpr-checkout/{fj_temp}"),
            "import".to_string(),
            "track:feat-fj:origin".to_string(),
            r#"new:"feat-fj""#.to_string(),
        ]
    );
}

#[test]
fn checkout_dry_run_issues_zero_git_or_jj_write_calls() {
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
    let jj = MockJj::new("1111111aaaa");
    let info = repo();
    run_with_forge(
        &jj,
        &gh,
        &RemoteTarget {
            forge_kind: ForgeKind::GitHub,
            remote_name: "origin",
            remote_host: Some("github.com"),
            repo_info: &info,
        },
        CheckoutOptions {
            pr_input: "11",
            bookmark_override: None,
            dry_run: true,
        },
    )
    .unwrap();
    assert!(
        jj.log().is_empty(),
        "dry_run must make zero git/jj write or fetch calls: {:?}",
        jj.log()
    );
}

#[test]
fn checkout_gitlab_and_forgejo_refuse_sha_mismatch_and_clean_temp_ref() {
    let info = repo();
    let pid = std::process::id();

    let gl_body = r#"{"iid":23,"web_url":"https://gitlab.com/o/r/-/merge_requests/23","title":"GL Mismatch",
        "state":"opened","target_branch":"main","source_branch":"feat-gl","sha":"2222222bbbb",
        "source_project_id":10,"target_project_id":10}"#;
    let gl_srv = StubHttpServer::serve_once("/projects/o%2Fr/merge_requests/23", gl_body);
    let gl = GitLabForge::new(ForgeClient::new(
        &gl_srv.base_url,
        "t".into(),
        AuthScheme::PrivateToken,
        PaginationStyle::LinkHeader,
    ));
    let jj_gl = MockJj::new("deadbeef9999");
    let err = run_with_forge(
        &jj_gl,
        &gl,
        &RemoteTarget {
            forge_kind: ForgeKind::GitLab,
            remote_name: "origin",
            remote_host: Some("gitlab.com"),
            repo_info: &info,
        },
        CheckoutOptions {
            pr_input: "23",
            bookmark_override: None,
            dry_run: false,
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("2222222bbbb"), "{err}");
    let gl_temp = format!("tmp-23-{pid}");
    assert_eq!(
        jj_gl.log(),
        vec![
            "git_root".to_string(),
            format!(
                "fetch:origin:refs/merge-requests/23/head:refs/remotes/jjpr-checkout/{gl_temp}"
            ),
            "import".to_string(),
            format!(r#"resolve:remote_bookmarks(exact:"{gl_temp}", exact:"jjpr-checkout")"#),
            format!("del:refs/remotes/jjpr-checkout/{gl_temp}"),
            "import".to_string(),
        ]
    );

    let fj_body = r#"{"number":34,"html_url":"https://codeberg.org/o/r/pulls/34","title":"FJ Mismatch",
        "state":"open","merged":false,
        "base":{"ref":"main","repo_id":10,"repo":{"id":10}},
        "head":{"ref":"feat-fj","label":"feat-fj","sha":"3333333cccc","repo_id":10,"repo":{"id":10}}}"#;
    let fj_srv = StubHttpServer::serve_once("/repos/o/r/pulls/34", fj_body);
    let fj = ForgejoForge::new(ForgeClient::new(
        &fj_srv.base_url,
        "t".into(),
        AuthScheme::Token,
        PaginationStyle::PageNumber { limit: 50 },
    ));
    let jj_fj = MockJj::new("deadbeef9999");
    let err = run_with_forge(
        &jj_fj,
        &fj,
        &RemoteTarget {
            forge_kind: ForgeKind::Forgejo,
            remote_name: "origin",
            remote_host: Some("codeberg.org"),
            repo_info: &info,
        },
        CheckoutOptions {
            pr_input: "34",
            bookmark_override: None,
            dry_run: false,
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("3333333cccc"), "{err}");
    let fj_temp = format!("tmp-34-{pid}");
    assert_eq!(
        jj_fj.log(),
        vec![
            "git_root".to_string(),
            format!("fetch:origin:refs/pull/34/head:refs/remotes/jjpr-checkout/{fj_temp}"),
            "import".to_string(),
            format!(r#"resolve:remote_bookmarks(exact:"{fj_temp}", exact:"jjpr-checkout")"#),
            format!("del:refs/remotes/jjpr-checkout/{fj_temp}"),
            "import".to_string(),
        ]
    );
}

#[test]
fn checkout_rejects_mismatched_url_before_touching_forge() {
    let gh = GitHubForge::new(ForgeClient::new(
        "http://127.0.0.1:9",
        "t".into(),
        AuthScheme::Bearer,
        PaginationStyle::LinkHeader,
    ));
    let info = repo();

    // Repo mismatch
    let jj = MockJj::new("1111111aaaa");
    let err = run_with_forge(
        &jj,
        &gh,
        &RemoteTarget {
            forge_kind: ForgeKind::GitHub,
            remote_name: "origin",
            remote_host: Some("github.com"),
            repo_info: &info,
        },
        CheckoutOptions {
            pr_input: "https://github.com/other/repo/pull/11",
            bookmark_override: None,
            dry_run: false,
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("does not match remote"), "{err}");
    assert!(jj.log().is_empty());

    // Host mismatch through run_with_forge
    let jj_host = MockJj::new("1111111aaaa");
    let err = run_with_forge(
        &jj_host,
        &gh,
        &RemoteTarget {
            forge_kind: ForgeKind::GitHub,
            remote_name: "origin",
            remote_host: Some("github.com"),
            repo_info: &info,
        },
        CheckoutOptions {
            pr_input: "https://ghe.example.com/o/r/pull/11",
            bookmark_override: None,
            dry_run: false,
        },
    )
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("host 'ghe.example.com' does not match remote 'origin' host 'github.com'"),
        "{err}"
    );
    assert!(jj_host.log().is_empty());

    // Unknown remote host fails closed when given a PR URL
    let jj_unknown = MockJj::new("1111111aaaa");
    let err = run_with_forge(
        &jj_unknown,
        &gh,
        &RemoteTarget {
            forge_kind: ForgeKind::GitHub,
            remote_name: "origin",
            remote_host: None,
            repo_info: &info,
        },
        CheckoutOptions {
            pr_input: "https://github.com/o/r/pull/11",
            bookmark_override: None,
            dry_run: false,
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("remote host is unknown"), "{err}");
    assert!(jj_unknown.log().is_empty());
}
