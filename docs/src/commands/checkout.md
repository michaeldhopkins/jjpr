# checkout

`jjpr checkout <PR>` fetches a pull request (or merge request) directly
through the forge, creates a jj bookmark for it, and moves your working
copy onto a new change on top of that bookmark. It works for both
same-repo PRs and PRs opened from forks.

```
jjpr checkout 42
jjpr checkout https://github.com/owner/repo/pull/42
jjpr checkout https://gitlab.com/group/repo/-/merge_requests/42
jjpr checkout https://codeberg.org/owner/repo/pulls/42
jjpr checkout 42 --bookmark review-42
```

Accepted inputs are a positive PR/MR number (`42`) or a full forge URL
pointing to a PR/MR on GitHub, GitLab, or Forgejo/Codeberg. Any other
string is rejected before invoking git or jj. `--no-fetch` is rejected
because fetching the PR head from the remote is required.

## Verification before switching

`jjpr checkout` requires a head commit SHA and the target repository ID
from the forge, refusing responses missing either. If the source fork was
deleted after merge/close, it falls back safely to a purely local
`pr-<N>` bookmark (never trusting the fork's branch name or setting
remote tracking). After fetching into a temporary ref, it checks that the
imported commit matches the forge's head SHA before updating any remote
ref, creating or tracking a bookmark, or switching your working copy.

## How bookmarks are named and fetched

`jjpr` fetches the PR head directly via the forge's pull/merge-request ref
(`refs/pull/<N>/head` on GitHub and Forgejo, `refs/merge-requests/<N>/head`
on GitLab) and resolves the local bookmark name as follows:

- **Open same-repo PR**: creates or updates `<branch>` and tracks
  `<branch>@<remote>`, unless `--bookmark` is passed. Refuses before
  fetching if `<branch>` is conflicted, tracks another remote, or points at
  a different untracked local commit.
- **Closed or merged same-repo PR**: fetches via a temporary ref and
  creates a purely local `<branch>` bookmark (falling back to `pr-<N>`
  when the branch name is unusable, such as a deleted Forgejo ref) so a
  later `jj git fetch` does not prune it. Refuses if the bookmark is
  conflicted, tracks another remote, or exists at a different commit; pass
  `--bookmark <name>` to choose another name.
- **Fork PR**: fetches via a temporary ref and creates a purely local
  `pr-<N>` bookmark so a later `jj git fetch` does not prune it and the
  fork's branch name cannot shadow a local or remote branch. Refuses if
  `pr-<N>` is conflicted, tracks another remote, or exists at a different
  commit.
- **`--bookmark <name>`**: uses `<name>` instead of the automatic choice
  as a purely local bookmark, refusing the default branch, an invalid
  name, a conflicted bookmark, a bookmark tracking another remote, or an
  existing bookmark at a different commit.

## Flags

| Flag | Effect |
|---|---|
| `--bookmark <name>` | Override the local bookmark name |
| `--remote <name>` | Git remote to fetch from (useful with multiple remotes) |
| `--dry-run` | Print the plan without fetching or modifying bookmarks/working copy |
| `--verbose` | Print each jj/git call and forge request to stderr, with how long it took |
