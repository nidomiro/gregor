# Plan 0001: gregor – initial implementation

Status: draft, all open questions resolved.

## 1. Goal

`gregor` is a Rust CLI that versions and releases applications in git repositories. It
is inspired by [release-please](https://github.com/googleapis/release-please): it reads
Conventional Commits, picks the next SemVer version, generates release notes, and
updates version strings in arbitrary files. Unlike release-please it does **not** use a
release PR and does **not** commit a changelog file. A release is planned, approved,
and then executed by CI: commit (only if files change), tag, push, GitHub Release. The
GitHub Releases are the changelog, and `gregor changelog` regenerates it from git
history at any time. Building and publishing artifacts stays in CI. gregor only tells
CI that a release happened and what it contains.

Features release-please does not offer this way (the reason gregor exists):

1. Pre-release channels (`alpha`, `beta`, `rc`, …) with counters (`-beta.1`, `-beta.2`).
   You configure which channels exist and how they are ranked.
2. Promotion: `1.1.0-rc.1` → `1.1.0`. The changelog covers every change since the last
   release of the same or a higher rank.
3. Version updates in any file (Gradle, `pom.xml`, `package.json`, Markdown, …). Each file
   chooses which version it receives, for example stable versions only in the README.
4. A CI-agnostic "release created" signal instead of triggering artifact builds itself.

## 2. Non-goals (initial version)

- Building or publishing artifacts (Maven Central, npm, crates.io, …).
- Release PRs. They were dropped deliberately, see §8.
- A committed changelog file (`CHANGELOG.md`). Dropped deliberately, see §7.
- Monorepos with several independently versioned packages. Left out until needed.
- Forges other than GitHub. A `Forge` trait keeps others possible later.
- Non-SemVer schemes (CalVer, …).

## 3. Domain model

### 3.1 Channels, ranks, releases

```
alpha < beta < rc < stable
```

- The config lists pre-release channels in ascending order. `stable` is implicit and
  always ranks highest. The order must also be ascending SemVer precedence (ASCII order
  of the names, e.g. `alpha < beta < rc`), so that channel rank and version precedence
  never disagree; config validation rejects other orders.
- A release is `(version, channel, commit)`. Its channel comes from the SemVer pre-release
  identifier (`1.1.0-beta.2` → channel `beta`, counter `2`; `1.1.0` → `stable`).
- Releases come from tags that match the configured tag template (default
  `v{version}`, e.g. `v0.6.0`).
  - **Reachable** releases (ancestors of `HEAD`) drive the changelog range and the
    version line (§3.2, §3.3). Releases on other branches don't affect them.
  - **All** releases in the repo are checked for collisions: gregor never creates a tag
    that already exists, and pre-release counters continue after the highest counter
    found anywhere for that `(base, channel)`.
- gregor's own release commits (trailer `Gregor-Release:`) never count as changes.

### 3.2 Changelog range ("since the last release of the same kind unless superseded")

For a new release with channel `c` at `HEAD`:

```
baseline = highest-SemVer release reachable from HEAD with rank(channel) >= rank(c)
range    = commits in baseline..HEAD
```

Example:

| Release         | Releases with rank ≥ own | Baseline       | Changelog contains          |
|-----------------|--------------------------|----------------|-----------------------------|
| `1.1.0-beta.1`  | `1.0.0`                  | `1.0.0`        | all since 1.0.0             |
| `1.1.0-beta.2`  | `1.0.0`, `beta.1`        | `1.1.0-beta.1` | all since beta.1            |
| `1.1.0-rc.1`    | `1.0.0`                  | `1.0.0`        | all since 1.0.0             |
| `1.1.0`         | `1.0.0`                  | `1.0.0`        | all since 1.0.0             |
| `1.2.0-alpha.1` | everything above         | `1.1.0`        | all since 1.1.0             |

`baseline..HEAD` is git range semantics, so commits that are already part of the
baseline's history are excluded even when branches were merged.

### 3.3 Next-version computation

Inputs: requested channel `c`, optional override (`--release-as`, `Release-As:` footer).

1. `S` = highest-SemVer stable release reachable from `HEAD` (none → `initial-version`).
   Highest, not most recent: after a branch with `v1.0.1` was merged into `main`, which
   already released `v1.1.0`, `S` stays `1.1.0`.
2. `bump` = highest bump over **all commits in `S..HEAD`**, not just since the last
   pre-release. A breaking change in `beta.3` therefore moves the line to `2.0.0-beta.1`.
   - `BREAKING CHANGE` / `!` → major; while `< 1.0.0` → minor (config `breaking-below-1`,
     default `minor`).
   - `feat` → minor; `fix`, `perf` → patch; further types per config (§5).
   - If the bump exceeds the branch's `max-bump` (§4), the release fails. That keeps a
     hotfix branch from producing a version that belongs to `main`.
3. `base` = `max(S.bump(bump), base of the current pre-release line above S)`.
4. Channel:
   - `stable` → `base`. When pre-releases of `base` exist this is a promotion and needs
     no new commits, since `S..HEAD` is non-empty anyway.
   - pre-release `c`:
     - a release of `base` in a **higher** channel already exists → error. Channels only
       move up within one version line (`beta` → `rc`, never `rc` → `beta` or `alpha`).
       A lower channel can only start a new line (a new `base`), and only after the
       current line was released as stable or the bump changed `base`.
     - otherwise `counter = max(existing counter for (base, c), repo-wide) + 1`,
       starting at `1`.
5. The resulting tag already exists anywhere in the repo → error.
6. A commit in `S..HEAD` carries a `Gregor-Release: X` trailer although tag `vX` is not
   reachable → error. That means a branched release's release commit was cherry-picked
   or the whole branch was squash-merged (§8.6).
7. No releasable commits in `S..HEAD` and no pre-release to promote → "nothing to
   release" (non-zero exit only with `--fail-if-empty`).

The planner is a **pure function** (`releases + commits + config + request → ReleasePlan`)
with no git or network access. Most tests target it.

## 4. Configuration

File: `gregor.toml` at the repo root (path overridable with `--config`). Sketch:

```toml
[release]
tag-template         = "v{version}"
initial-version      = "0.1.0"
pre-release-channels = ["alpha", "beta", "rc"]    # ascending rank
# Channels whose GitHub Releases are pre-releases (§8.3); default: all of
# pre-release-channels. Only those names; `[]` marks none. Versioning is unaffected.
# github-prerelease-channels = ["alpha", "beta"]
breaking-below-1     = "minor"                    # major | minor

# gregor refuses to release from branches not matching any pattern; the first
# matching pattern applies. `*` does not match `/` (`release/*` matches `release/1.x`,
# not `release/a/b`); `**` does.
[[release.branches]]
pattern = "main"

[[release.branches]]
pattern  = "hotfix/*"
max-bump = "patch"

[[release.branches]]
pattern  = "*.x"                                 # maintenance lines, e.g. 1.x
max-bump = "minor"

[commits]
# type → bump. Unlisted types don't bump.
bump = { feat = "minor", fix = "patch", perf = "patch" }

[changelog]
sections = [
  { title = "⚠ Breaking Changes", breaking = true },
  { title = "Features",           types = ["feat"] },
  { title = "Bug Fixes",          types = ["fix"] },
  { title = "Performance",        types = ["perf"] },
]

[[files]]
path = "gradle.properties"
kind = "properties"
key  = "version"

[[files]]
path  = "pom.xml"
kind  = "xml"
xpath = "/project/version"

[[files]]
path    = "package.json"
kind    = "json"
pointer = "/version"

[[files]]
path     = "README.md"
kind     = "markers"           # see §6
channels = ["stable"]          # only stable releases touch this file
format   = "{version}"         # {version} {major} {minor} {patch} {pre} {channel}
```

## 5. Conventional commits

- Parser: `git-conventional` crate. Non-conformant commits get a warning and are
  excluded from bump and changelog. `--strict` turns this into an error.
- Conventional Commits itself only defines `feat`, `fix`, and `BREAKING CHANGE`.
  Everything else (`docs`, `chore`, `refactor`, …) is a convention, so the type set is
  open. `[commits].bump` and `[changelog].sections` decide what any type does. A
  project-specific type such as `deps` or `security` therefore needs config only, no
  code.
- Footers: `BREAKING CHANGE:`, `Release-As: x.y.z`. Recognized only in the trailing
  footer block, as the spec requires, never in body prose. This matters with "PR title
  and description" squash messages, where the whole PR description becomes the body.
  `!` in the PR title is the reliable way to mark a breaking change.
- `release-note:` commits carry hand-written release notes, see §7.2.
- Squash merges: the squash commit message (PR title) is the conventional commit.
- Merge commits are skipped. Their parents' commits count individually.

## 6. File updaters

Principle: **format-preserving, minimal diff**. Locate a byte span and replace only that
span. Never re-serialize a file.

| kind         | Locator                          | Implementation                               |
|--------------|----------------------------------|----------------------------------------------|
| `properties` | key                              | line-based                                   |
| `toml`       | dotted key                       | `toml_edit`                                  |
| `json`       | JSON pointer                     | span-aware parser, replace string literal    |
| `xml`        | simple absolute path             | `quick-xml` reader, byte offsets             |
| `regex`      | regex with named group `version` | `regex`; generic fallback (Gradle KTS, …)    |
| `markers`    | comment markers                  | see below                                    |

Markers (Markdown and any text file):

- Line marker: the line containing `gregor:version` (in any comment syntax) has its
  SemVer replaced.
- Block marker: everything between `<!-- gregor:start -->` and `<!-- gregor:end -->` has
  its SemVer occurrences replaced. This is required for fenced code blocks, where an
  inline comment would render literally.

An updater fails loudly when its locator matches nothing (opt out per file with
`required = false`).

## 7. Changelog and release notes

No changelog file is committed. The changelog is fully determined by tags, commits, and
the range rule in §3.2, so it can be regenerated at any time. Benefits: nothing is ever
rewritten, branched releases cause no changelog merge conflicts, and future output
formats need only a new renderer.

### 7.1 Rendering

- One renderer produces a **release entry**: heading, release notes (§7.2), then the
  configured sections. Its inputs are the version and the commits in its §3.2 range.
- The same entry is used for the GitHub Release body (§8.3), the `gregor plan` preview,
  and `gregor changelog`.
- A breaking change is listed only in the breaking section (`breaking = true`), not
  additionally in its type's section. Without a breaking section it stays in its type's
  section.
- An entry without release notes and section items reads "No notable changes.".
- Output formats: `markdown` (default) and `json`. More formats only need a renderer.

### 7.2 Release notes via `release-note:` commits

Hand-written notes are commits, so they live in git history and every output format can
include them:

```
git commit --allow-empty -m "release-note: New batching API" -m "Markdown body …"
```

- `release-note` is a built-in type. It never bumps the version and never triggers a
  release on its own.
- Rendered at the top of the entry: subject as a sub-heading, body as Markdown, verbatim.
- Follows the normal range rules: a note committed before `1.1.0-beta.1` also appears in
  `1.1.0-rc.1` and `1.1.0`, because their ranges start at `1.0.0`.
- On a protected `main` the note arrives through a PR. Verified on GitHub
  (`nidomiro/gregor-sandbox`, 2026-12-08, merged via the REST API with the repo's
  default squash message):
  - A PR made only of empty commits can be opened (0 changed files, mergeable), and a
    squash merge produces an empty commit on `main`.
  - The repo default ("default message") keeps type and body **only for single-commit
    PRs**. With 2+ commits the body becomes a bullet list of all commit messages.
  - With "Pull request title and description", the squash commit is the PR title plus
    the PR description, regardless of the number of commits. Recommended setting.
  - GitHub appends ` (#N)` to the subject. gregor strips a trailing `(#N)` from the
    subject and renders it as a link to the PR instead.

### 7.3 `gregor changelog`

| Invocation                        | Output                                                              |
|-----------------------------------|---------------------------------------------------------------------|
| `gregor changelog`                | entry for the next, unreleased version (like `plan`)                 |
| `gregor changelog --all`          | entries for every release reachable from `HEAD`                      |
| `gregor changelog --since v1.0.0` | entries for every reachable release not contained in `v1.0.0`'s history |

- Entries are sorted by SemVer, descending, with each entry's commits taken from its
  §3.2 range.
- **Collapse**: pre-release entries `X.Y.Z-*` are omitted when the stable `X.Y.Z` is
  reachable. Pre-release entries of a line that is not yet stable are shown.
- Branched releases merged into the current branch are reachable, so they appear in
  the right place automatically.
- Releases without notable changes (no release notes, no section items) are left out;
  only the planned entry (`gregor changelog` without flags, `plan`) says "No notable
  changes.".
- `--output markdown|json`, written to stdout. CI can generate a `CHANGELOG.md` for
  artifacts (jar, docs site) without committing it.
- `--since` takes a tag. An unknown or unreachable tag, or a tag that does not match the
  tag template, is an error. The selection follows ancestry, not SemVer: a hotfix
  `1.0.1` merged into `main` after `v1.1.0` is not in `v1.1.0`'s history, so
  `--since v1.1.0` shows it.

## 8. Release flow

Decision: gregor commits directly onto the branch the workflow runs on. There is no
release PR. Reasons:

- With squash merges, a release PR cannot guarantee that the tagged commit equals the
  state that was planned, because `main` may move between PR creation and merge.
- A direct commit plus an **atomic push** makes concurrency trivial. If anything landed
  on the branch since checkout, the push is rejected as non-fast-forward, nothing is
  tagged, and the release fails. Rerun the workflow.

Review happens before execution instead: the workflow has two jobs, and the second one
waits for manual approval via a GitHub Environment with required reviewers.

```mermaid
sequenceDiagram
  actor Dev
  participant P as Job plan
  participant R as Job release (environment: release)
  participant GH as GitHub
  Dev->>P: workflow_dispatch(channel) on main / hotfix/*
  P->>P: gregor plan --channel rc
  P-->>Dev: job summary: version, release notes, file diffs
  P-->>R: outputs version, sha
  Dev->>R: approve environment
  R->>R: gregor release --channel rc --expect-version <v> --expect-sha <sha>
  alt HEAD != sha or version differs
    R-->>Dev: fail, nothing changed
  else matches
    R->>R: update files + commit (only if files change), annotated tag
    R->>GH: git push --atomic origin [HEAD:<branch>] <tag>
    alt push rejected (branch moved)
      R-->>Dev: fail, nothing published
    else pushed
      R->>GH: create GitHub Release
      R->>R: outputs release_created, version, tag, …
      R->>R: if release_created: build + publish (e.g. Maven Central)
    end
  end
```

The release job checks out the **branch** (`actions/checkout` with `ref: <branch>`), not
the planned sha: gregor commits onto the branch and refuses a detached `HEAD`.
`--expect-sha` is what ties the job to the approved commit. On a rerun after the release
commit was pushed, the branch tip is that release commit, and `--expect-sha` accepts the
planned commit as its parent (§8.2, resume).

### 8.1 `gregor plan`

- Computes the release for `--channel` without writing anything.
- Output: version, tag, baseline, rendered release entry, and a diff of every file change.
  Text, `--output json`, and in GitHub Actions also the job summary.
- Writes `release_planned`, `version`, `tag`, and `sha` to `$GITHUB_OUTPUT` so the
  release job can verify them.
- A release of the requested channel that is already tagged at `HEAD` (or at `HEAD`'s
  release commit, see resume in §8.2) takes the place of a new one. With an API token
  (`GITHUB_TOKEN`, else `GH_TOKEN`) and a GitHub `origin`, `plan` asks whether its
  GitHub Release exists: if so, it reports "already released" and
  `release_planned=false`, so no approval is requested. Otherwise (no release, or no
  token to ask with) it shows that release, marked as tagged, and `release` then
  finishes it. This keeps `plan` and `release` in agreement, so `--expect-version`
  from the plan always matches.
- `--fail-if-empty`: "nothing to release" exits with code 1 (after writing the CI
  outputs); without it the exit code is 0 and `release_planned=false`.

### 8.2 `gregor release`

- Inputs: `--channel` (required), `--release-as`, `--expect-version`, `--expect-sha`,
  `--remote` (default `origin`), `--fail-if-empty` (as in §8.1), `--dry-run`.
- Preconditions, all checked before anything is written: clean working tree, on a
  branch matching `release.branches` (not detached), full history and tags fetched
  (`fetch-depth: 0`), an API token (`GITHUB_TOKEN`, else `GH_TOKEN`), and a GitHub
  repository named by the remote's fetch URL. Each violation produces a clear error.
  The API base is `GITHUB_API_URL` (set by GitHub Actions), default
  `https://api.github.com`.
- `--expect-*`: if `HEAD` differs from the approved sha, or the recomputed version
  differs from the approved one, gregor aborts before writing anything. The approval is
  therefore always for exactly what gets released. The one exception is a rerun that
  finds the release commit made from the approved sha at `HEAD` (resume below).
- Steps: plan → apply file updates → commit `chore(release): <tag>` with trailer
  `Gregor-Release: <version>` → annotated tag (message `<tag>`) → atomic push → GitHub
  Release → CI outputs.
- **No file changes** (no `[[files]]` configured, or none applies to the channel):
  no commit. gregor tags `HEAD` and pushes only the tag. Branch protection is then not
  involved.
- **Push rejected** (branch or tag moved, or refused by a hook or branch protection):
  gregor deletes the local tag and moves the branch back to the original `HEAD`
  (`git reset --keep`), so a rerun starts from the same state. Every undo step runs even
  if an earlier one fails; all failures are reported. A rejection because the branch or
  tag moved says "rerun the release"; a refusal shows git's per-ref message.
- **Push failed without a verdict** (connection lost, a second push URL failed, …): the
  push is atomic, so gregor looks up the tag on the remote. At the new commit: the push
  went through, and gregor continues with the GitHub Release. Missing or elsewhere:
  nothing changed, and gregor undoes as above. Lookup failed too: the outcome is
  unknown, so gregor keeps the local release and says how to rerun or drop it.
- **Resumable**: a release of the requested channel that is already tagged takes
  precedence over planning a new one. It counts when its tag is at `HEAD`, or at
  `HEAD`'s release commit (a `Gregor-Release` commit for that version whose only parent
  is `HEAD`, what a job that checks out the planned sha finds). Then:
  - Tag on the remote at the same commit, GitHub Release missing (e.g. the API call
    failed): gregor moves the branch to the release commit if needed and only creates
    the GitHub Release; outputs as for a new release.
  - Tag at `HEAD` but not on the remote (interrupted between tagging and pushing):
    gregor pushes it when `HEAD` is the remote branch tip (tag-only release) or a
    release commit directly on top of it, together with the branch; then it creates
    the GitHub Release. Otherwise it fails and names the commands to push or drop it.
  - GitHub Release present: "already released", `release_created=false`, exit code 0.
  - Only the requested channel counts: on a commit tagged `1.1.0-rc.1`,
    `--channel stable` still plans the promotion to `1.1.0`.
- **GitHub Release failed after the push**: the error says to rerun (which resumes),
  and the CI outputs still carry `release_created=false`, `version`, `tag`, and `sha`,
  so a later step can fail clearly.
- `--dry-run` runs every check (including the GitHub Release lookup of a tagged
  release) and prints the plan, the file diffs, and the steps it would take. It writes
  nothing, not even CI outputs.

### 8.3 GitHub Release

- Title and tag `v<version>`, body = the rendered release entry (§7.1), exactly as
  `gregor plan` previews it (including its `##` heading with compare link and date).
- `prerelease` = the channel is in `release.github-prerelease-channels` (default: every
  pre-release channel; stable never). The same value is the `prerelease` CI output
  (§8.4) and JSON field.
- `make_latest = true` only if the release is not a pre-release and its version is the
  highest of all releases in the whole repo that are not pre-releases (stable releases
  always count). A hotfix `1.0.1` released after `1.1.0` therefore does not become
  "Latest"; with `github-prerelease-channels = ["alpha", "beta"]` a `1.1.0-rc.1` after
  `1.0.0` does.

### 8.4 CI signal

- `$GITHUB_OUTPUT`: `release_created`, `version`, `tag`, `channel`, `prerelease`, `sha`
  (the tagged commit), plus a job summary. Nothing to release: `release_created=false`
  and `channel` only.
- `--output json` on stdout carries the same data for any other CI.
- Default setup: build and publish run in later steps/jobs of the same workflow,
  gated on `release_created`. Alternatively, a separate tag-triggered workflow can do
  the build. Pushes made with `GITHUB_TOKEN` do not trigger workflows, so that variant
  needs the GitHub App token for the push.

### 8.5 Authentication and branch protection

- **git push** (commit + tag onto protected branches) uses an identity on the ruleset
  bypass list. Either:
  - a GitHub App installation token (the action accepts it as input), or
  - an SSH deploy key with write access (bypass list → "Deploy keys"), configured via
    `actions/checkout` with `ssh-key`.
- **GitHub API** (creating the Release, reading tags) uses `GITHUB_TOKEN` with
  `contents: write`, or the App token if one is provided. The deploy key cannot call the
  API.
- gregor itself uses whatever remote and credentials git is configured with. No
  credential handling in gregor besides the API token.

### 8.6 Branched releases (hotfix and maintenance branches)

A release on a branch other than `main` is a **branched release**. It happens entirely
on that branch: version commit and tag stay there. `main` is not touched.

Two kinds, both just `release.branches` patterns with a `max-bump`:

| Kind        | Example      | Lifetime                             | `max-bump` | Example versions |
|-------------|--------------|--------------------------------------|------------|------------------|
| Hotfix      | `hotfix/1.0` | short, fixes cherry-picked to `main` | `patch`    | `1.0.1`          |
| Maintenance | `1.x`        | long-lived, never merged back        | `minor`    | `1.5.0`, `1.5.1` |

`max-bump` keeps a branch inside its version line: a `feat` on `hotfix/1.0` would yield
`1.1.0`, and a breaking change on `1.x` would yield `2.0.0`. Both would collide with
`main`, so gregor rejects them. Pre-releases work on branches too
(`1.0.1-rc.1` → `1.0.1`).

Hotfix example (`main` is at `1.1.0-rc.2`):

```
git switch -c hotfix/1.0 v1.0.0
# commit "fix: …", push the branch
# run the release workflow on hotfix/1.0, channel stable → v1.0.1
# cherry-pick the fix commits onto main (via PR, squash as usual)
```

- On the branch: `S = 1.0.0`, bump `patch` → `1.0.1`.
- **Bringing fixes to `main`: cherry-pick (the default workflow).** The branch is never
  merged, so `v1.0.1` stays unreachable from `main` and `main`'s versioning is
  unaffected. The cherry-picked commits are new commits on `main`, so the fix also
  appears in `main`'s next release notes. Accepted: from `main`'s point of view it is a
  new change in that version line.
  - Cherry-pick only the fix commits, never gregor's release commit. Its
    `Gregor-Release:` trailer would point to an unreachable tag, and gregor fails
    (§3.3 step 6). The same check fires if the whole hotfix branch is squash-merged into
    `main`.
  - No version-file conflicts, since the release commit stays on the branch.
- **Merging back with a merge commit** stays supported for repos that allow it. It makes
  `v1.0.1` reachable from `main`:
  - `S` = highest reachable stable. If `main` was at `1.1.0-rc.2`, `S` becomes `1.0.1`,
    and `1.0.1..HEAD` excludes the already released hotfix commits. If `main` already
    released `1.1.0`, `S` stays `1.1.0` and the hotfix commits appear in `1.2.0`, which
    is correct because `1.1.0` did not contain them.
  - gregor's release commit from the branch is excluded via its trailer. Expect
    conflicts in the version files (keep `main`'s values).
- Maintenance branches like `1.x` work like hotfix branches with cherry-picks. Their
  releases never become "Latest" on GitHub while `main` has a higher stable version
  (§8.3).

## 9. CLI surface

| Command            | Purpose                                                        |
|--------------------|----------------------------------------------------------------|
| `gregor plan`      | §8.1                                                           |
| `gregor changelog` | §7.3 (`--all`, `--since <tag>`)                                |
| `gregor bump`      | apply file updates locally, no commit/tag/push                 |
| `gregor release`   | §8.2                                                           |
| `gregor init`      | write a starter `gregor.toml`, detect existing tags            |

Global flags: `--config`, `--output {text,markdown,json}`, `-v`. `--dry-run` belongs to
`release` (`plan` never writes, `bump` only writes files).

## 10. Architecture

Single binary crate, with modules split along test boundaries:

```
src/
  main.rs          clap CLI, wiring only
  config.rs        serde model + validation
  commits.rs       conventional commit parsing → Change
  version.rs       Channel, Rank, ReleaseVersion (wraps semver::Version)
  planner.rs       pure: releases + commits + request → ReleasePlan
  changelog.rs     release entries (§7.1), --all/--since selection + collapse, renderers
  updaters/        one module per kind, trait FileUpdater
  git.rs           trait Repo; impl shells out to the `git` CLI
  forge/           trait Forge; github.rs via octocrab
  ci.rs            output writers (GITHUB_OUTPUT, job summary, JSON)
```

Crates: `clap`, `serde` + `toml`, `semver`, `git-conventional`, `toml_edit`,
`quick-xml`, `regex`, `globset`, `octocrab` + `tokio`, `thiserror` (lib) / `anyhow`
(main), `minijinja` (changelog template), `insta` + `tempfile` + `wiremock` (tests).

Decisions:

- **Shelling out to `git`** instead of `git2`/`gix`: CI already has git with
  credentials and push configured (App token or deploy key, §8.5), there is no native
  dependency, and the behavior matches what users see. The `Repo` trait isolates it.
- Rust edition 2024, MSRV = latest stable at project start.
- **Tooling via [mise](https://mise.jdx.dev)**: `mise.toml` at the repo root pins every
  dev/CI dependency: the Rust toolchain (`rust`, with `rustfmt` + `clippy` components)
  and cargo tools such as `cargo-nextest`, `cargo-deny`, and `cargo-insta`. Common
  workflows are `mise` tasks (`mise run check`, `test`, `lint`, `fmt`). CI uses
  `jdx/mise-action`, so local and CI versions are always identical. No
  `rust-toolchain.toml` alongside it, because that would be a second source of truth.

## 11. Distribution

- **Release assets**: every gregor GitHub Release carries one archive per target,
  `gregor-<target-triple>.tar.gz` (Windows: `gregor-x86_64-pc-windows-msvc.zip`) with
  the single binary `gregor` (`gregor.exe`) at the archive root, plus
  `<archive>.sha256` (`sha256sum` format). Targets: `x86_64-unknown-linux-musl`,
  `aarch64-unknown-linux-musl`, `x86_64-apple-darwin`, `aarch64-apple-darwin`,
  `x86_64-pc-windows-msvc`. That is the layout mise's `github:` backend detects.
- **mise**: `mise use github:nidomiro/gregor` works from the first release with no extra
  effort. Registering an alias in the mise registry (`mise use gregor`) comes later.
- **GitHub Action** `nidomiro/gregor` (`action.yml` at the repo root, `uses:
  nidomiro/gregor@v0`): composite action that installs `github:nidomiro/gregor@<version>`
  via `jdx/mise-action` and runs `command: plan | release | changelog`, with the §8.4
  outputs as action outputs. The `version` input defaults to the release the action
  was tagged with (a `gregor:version` marker, §6). The README ships a ready-made
  two-job workflow (plan → environment approval → release), including the hotfix
  branch trigger.
- **Major tag**: `v<major>` (e.g. `v0`) points to the newest stable release of that
  major, so `@v0` follows it. Pre-releases and hotfixes of an older line never move it.
  The workflow only moves it to plain `x.y.z` versions, also when
  `github-prerelease-channels` makes a channel's releases non-pre-releases.
  gregor ignores such floating tags (`v<major>`, `v<major>.<minor>`) silently instead
  of warning about them as invalid versions.

### 11.1 gregor releases itself

`gregor.toml` in gregor's repo: channels alpha/beta/rc, `initial-version = "0.1.0"`,
branches `main` and `hotfix/*` (`max-bump = "patch"`). Files: `Cargo.toml`
`package.version` (toml), gregor's own package entry in `Cargo.lock` (regex, so
`cargo build --locked` keeps working after the release commit), `action.yml`
(markers, all channels), and `README.md` (markers, stable only).

`.github/workflows/release.yml`, `workflow_dispatch` with `channel` (alpha, beta, rc,
stable) and optional `release-as`. Every job builds gregor **from source** at the
checked-out commit, so the workflow never depends on a published binary:

1. `plan` (`contents: read`): checks out the branch (`fetch-depth: 0`), builds
   gregor, runs `gregor plan`; the job summary is gregor's preview. Outputs
   `release_planned`, `version`, `sha`.
2. `release` (`environment: release` with required reviewers, `contents: write`):
   checks out the branch, builds, runs `gregor release --expect-version
   --expect-sha` as GitHub Actions bot. Pushes with the deploy key from secret
   `RELEASE_DEPLOY_KEY` when set (needed once `main` is protected, §8.5), else with
   `GITHUB_TOKEN`.
3. `build` (`contents: write`), when `release_created`: matrix over the five targets
   on native runners (`ubuntu-24.04` / `ubuntu-24.04-arm` with `musl-tools`, macOS
   with `x86_64-apple-darwin` cross-compiled on Apple silicon, Windows), checks out
   the tag, `cargo build --release --locked --target <triple>` without restored
   caches, checks `gregor --version` against the release (native targets), packages,
   and uploads with `gh release upload --clobber` (reruns replace assets).
4. `major-tag` (`contents: write`), after all builds of a stable release: force-moves
   `v<major>` to the release tag if it is the newest stable `v<major>.*`.

Everything runs in this one workflow, so pushes made with `GITHUB_TOKEN` not
triggering other workflows doesn't matter (§8.4).

## 12. Phases

1. **Scaffold**: `mise.toml` (toolchain, cargo tools, tasks), cargo project, CI via
   `jdx/mise-action` running the mise tasks (fmt, clippy `-D warnings`, test). gregor
   itself is released manually at first.
2. **Core (pure)**: config, commit parsing, version/channel model, planner. Table-driven
   tests covering §3.2/§3.3: the beta → rc → stable scenario, breaking change during
   pre-release, pre-1.0 behavior, channel downgrade error, `Release-As`, `max-bump`
   violation, repo-wide tag collision and counter continuation.
3. **Git + local CLI**: `Repo` impl, `plan`, `changelog` (`--all`, `--since`, collapse,
   `release-note:` commits), `bump`. Integration tests against real temporary git repos,
   including both branched release kinds from §8.6: hotfix with fixes cherry-picked to
   `main`, hotfix merged back via merge commit (main before and after its own stable
   release), detection of a cherry-picked or squash-merged release commit, and a
   long-lived `1.x` branch.
4. **File updaters**: all kinds from §6, snapshot tests (`insta`) on fixture files.
5. **Release**: `release` with `--expect-*` checks, atomic push, tag-only release
   without file changes, GitHub Release (`make_latest` logic), CI outputs, resume path.
   Tests: a local bare repo as `origin` (incl. a rejected push), `wiremock` for the
   GitHub API, plus one manual end-to-end run on `nidomiro/gregor-sandbox` with branch
   protection and an approval environment.
6. **Distribution + dogfooding**: done for gregor itself (§11): release assets, the
   composite GitHub Action, the major tag, and the self-release workflow with
   `gregor.toml`. Open: migration of KDataLoader (existing tags `v0.6.0`,
   `v0.6.0-alpha.N` already match `v{version}`; squash message already "PR title and
   description"; hotfix fixes reach `main` by cherry-pick, so merge commits stay
   disabled, §8.6).
7. **Later**: monorepo/multi-package, other forges, custom changelog templates.

