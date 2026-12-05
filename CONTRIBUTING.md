# Contributing

## Merging pull requests

`main` is protected by a ruleset named **main: required checks**. A pull request can only merge once these checks pass on its latest commit:

| Check | Workflow |
|---|---|
| `check` | CI: fmt, clippy, tests, client compat ratchet |
| `reference` | Client compatibility against real Jellyfin |
| `image` | Docker image build and smoke test |

Don't wait for CI and merge by hand. **Turn on auto-merge as soon as the PR is open**, and GitHub squash-merges it when the checks pass:

```sh
gh pr merge <number> --auto --squash
```

Claude cloud sessions, where `gh pr` isn't available, use the REST equivalent:

```sh
gh api -X PUT repos/skalthoff/superawesomeprojectthatissooooriginal/pulls/<number>/ccr/auto_merge -f merge_method=squash
```

Run it straight after opening the PR, while checks are still pending. GitHub only accepts auto-merge then: on a PR whose checks have already passed it answers `422 Pull request is in clean status`. That means the PR is ready, so merge it directly (`gh pr merge <number> --squash`, or `gh api -X PUT repos/skalthoff/superawesomeprojectthatissooooriginal/pulls/<number>/merge -f merge_method=squash`).

What happens next:

- **Checks pass:** the PR merges and its branch is deleted. Nothing else to do.
- **A check fails:** auto-merge stays on. Push a fix and it merges when the checks pass.
- **Merge conflict with `main`:** auto-merge waits. Merge `main` into the branch, fix the conflict and push.
- **Work that needs S to test it by hand** (on kenmore or with real clients): don't turn on auto-merge. Ask S instead.

The PR doesn't have to be up to date with `main` before it merges. Without a merge queue, that rule would make parallel PRs wait on each other and need constant updating. GitHub still refuses PRs with textual conflicts, and CI runs again on every push to `main`, so a clash between two PRs shows up there.

## Where CI runs

Jobs run on the self-hosted runners birchbay and whatcom (labels `self-hosted`, `jellyfin-rs`). They fall back to GitHub's runners for PRs from forks, when the repository variable `CI_RUNNER` is `hosted`, or when no runner is online (only if the `RUNNER_STATUS_TOKEN` secret is set). See `.github/workflows/pick-runner.yml`.

Jobs skip when a change can't affect them, so runners stay free for the PRs that need them. A skipped job still counts as passing for the required checks.

| Job | Skips when the change only touches |
|---|---|
| `check` | top-level `*.md`, `LICENSE`, `.gitignore`, `tools/` |
| `reference` | anything outside `crates/jf-compat/`, `Cargo.toml`/`Cargo.lock`, `ci/` and its own workflows (it runs against real Jellyfin, so server code can't change its result) |
| `image` | docs, `tools/`, `crates/jf-compat/`, `ci/` (PRs only: pushes to `main` and tags always build and publish) |

The patterns are the `paths`/`ignore` inputs in each workflow's `runner` job. On `main`, a newer merge cancels the older `CI` and `Client compatibility` runs; image builds are never cancelled while running.

## Merge queue

GitHub only offers merge queues for repositories owned by an organization. This repository belongs to a personal account. The workflows already listen for `merge_group` events, so if the repository moves to an organization, a merge queue can be turned on in the ruleset without changing CI.
