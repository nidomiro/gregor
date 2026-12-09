# gregor

gregor versions and releases applications in git repositories based on
[Conventional Commits](https://www.conventionalcommits.org). It reads the commits since
the last release, picks the next [SemVer](https://semver.org) version, writes it into
your version files, and releases: commit, tag, atomic push, GitHub Release. Building and
publishing artifacts stays in your CI; gregor tells it that a release happened and what
it contains.

- [How gregor differs from release-please](#how-gregor-differs-from-release-please)
- [Install](#install)
- [Quickstart](#quickstart)
- [GitHub Actions](#github-actions)
- [CLI reference](#cli-reference)
- [Configuration](#configuration)
- [Commits and release notes](#commits-and-release-notes)
- [Hotfix and maintenance branches](#hotfix-and-maintenance-branches)
- [GitHub setup](#github-setup)
- [License](#license)

## How gregor differs from release-please

gregor is inspired by [release-please](https://github.com/googleapis/release-please) and
reads the same commits, but releases differently:

| | release-please | gregor |
|---|---|---|
| Release flow | a release PR, merged to release | a workflow run: plan → approval (GitHub Environment) → release |
| What gets tagged | the merged release PR | exactly the commit that was planned and approved (`--expect-sha`); if the branch moved, nothing happens |
| Changelog | `CHANGELOG.md`, committed | not committed: GitHub Releases are the changelog, and `gregor changelog` regenerates it from git at any time |
| Pre-releases | prerelease versioning | configurable channels (`alpha`, `beta`, `rc`, …) with counters (`1.1.0-rc.2`) and **promotion** (`1.1.0-rc.2` → `1.1.0`, with release notes covering everything since `1.0.0`) |
| Version files | per release type | any file: properties, TOML, JSON, XML, regex, and comment markers in Markdown or any text file; each file chooses its channels, e.g. **stable versions only in the README** |
| CI signal | outputs of the release-please action | step outputs (`release_created`, `version`, `tag`, `channel`, `prerelease`, `sha`), a job summary, and `--output json` for any CI |

## Install

<!-- gregor:start -->
```sh
# mise (https://mise.jdx.dev)
mise use github:nidomiro/gregor@0.3.0

# from source
cargo install --locked --git https://github.com/nidomiro/gregor --tag v0.3.0
```
<!-- gregor:end -->

`mise use github:nidomiro/gregor` without a version installs the latest release.
Building from source needs Rust 1.100 or newer.

Prebuilt binaries are attached to every [GitHub Release](https://github.com/nidomiro/gregor/releases)
as `gregor-<target>.tar.gz` (Windows: `.zip`) with a `.sha256` checksum, containing the
single binary `gregor` (`gregor.exe`):

| Target                       | Platform              |
|------------------------------|-----------------------|
| `x86_64-unknown-linux-musl`  | Linux x86-64 (static) |
| `aarch64-unknown-linux-musl` | Linux ARM64 (static)  |
| `x86_64-apple-darwin`        | macOS Intel           |
| `aarch64-apple-darwin`       | macOS Apple silicon   |
| `x86_64-pc-windows-msvc`     | Windows x86-64        |

```sh
curl -fsSLO https://github.com/nidomiro/gregor/releases/latest/download/gregor-x86_64-unknown-linux-musl.tar.gz
tar -xzf gregor-x86_64-unknown-linux-musl.tar.gz gregor
```

gregor runs `git`, so `git` must be on the `PATH`.

## Quickstart

1. Write Conventional Commits: `feat: …` (minor), `fix: …` (patch), `feat!: …` or a
   `BREAKING CHANGE:` footer (major).
2. Tell gregor where your version lives, in `gregor.toml` at the repository root:

   ```toml
   [[files]]
   path = "gradle.properties"
   kind = "properties"
   key  = "version"
   ```

   Existing tags like `v1.2.3` are picked up as releases. Without any release, the first
   one is `0.1.0` (`initial-version`).
3. See what the next release would be. `plan` writes nothing:

   ```console
   $ gregor plan --channel rc
   Version:         0.2.0-rc.1
   Tag:             v0.2.0-rc.1
   Channel:         rc
   Bump:            minor
   Previous stable: 0.1.0 (v0.1.0)
   Baseline:        0.1.0 (v0.1.0)
   Commit:          0f1998bd3ec57e38e3a492ca9aa9ba681d78f281

   File changes:

   --- a/gradle.properties
   +++ b/gradle.properties
   @@ -1 +1 @@
   -version=0.1.0
   +version=0.2.0-rc.1

   Release entry:

   ## 0.2.0-rc.1 (2026-12-08)

   ### Features

   * add batching (46ec97d)

   ### Bug Fixes

   * **parser:** handle empty input (a670ffb)
   ```

4. Release from CI with the [example workflow](docs/examples/release.yml), see
   [GitHub Actions](#github-actions) and [GitHub setup](#github-setup).

## GitHub Actions

The action installs gregor (via [mise](https://github.com/jdx/mise-action)) and runs one
command:

```yaml
- uses: nidomiro/gregor@a26b6e6176d31e05ecc698829bdbf429f2213ac3 # v0.2.0
  id: plan
  with:
    command: plan
    channel: rc
```

[`docs/examples/release.yml`](docs/examples/release.yml) is a complete workflow: a
`plan` job, a `release` job that waits for approval and releases exactly the planned
commit, and a `publish` job that only runs when a release was created. It runs on
`main` and on `hotfix/*` branches.

| Input               | Default               | Meaning |
|---------------------|-----------------------|---------|
| `command`           | required              | `plan`, `release`, or `changelog` |
| `channel`           | `stable`              | `--channel`; for `changelog` only passed when set |
| `release-as`        |                       | `--release-as` |
| `expect-version`    |                       | `--expect-version` (`release`) |
| `expect-sha`        |                       | `--expect-sha` (`release`) |
| `fail-if-empty`     | `false`               | `true` adds `--fail-if-empty` |
| `args`              |                       | extra arguments, split at whitespace, e.g. `--config ci/gregor.toml` |
| `version`           | this action's release | gregor version to install: `1.2.3`, `1.2`, or `latest` |
| `token`             | `${{ github.token }}` | passed to gregor as `GITHUB_TOKEN` |
| `working-directory` | `.`                   | where gregor runs |

The outputs are gregor's [step outputs](#ci-outputs): `release_planned`,
`release_created`, `version`, `tag`, `channel`, `prerelease`, and `sha`. The action also
puts `gregor` on the `PATH` of later steps, e.g. for
`gregor changelog --all > CHANGELOG.md` in a build. Pin the action to a commit SHA (as in
the examples), a major version (`@v0`) or an exact release (`@v0.3.0`); it installs the gregor <!-- gregor:version -->
version it was released with unless you set `version`. The action pins the actions it
uses itself to commit SHAs, so it also works in repositories that only allow SHA-pinned
actions.

## CLI reference

```
gregor [--config <PATH>] [--output text|markdown|json] [-v] <COMMAND>
```

| Global option      | Meaning |
|--------------------|---------|
| `--config <PATH>`  | Config file. Default: `gregor.toml` in the repository root; without it gregor warns and uses the defaults. |
| `--output <FORMAT>`| `text`, `markdown`, or `json`. Default: `markdown` for `changelog`, `text` otherwise. |
| `-v`, `--verbose`  | Print what gregor finds (repository, config, `HEAD`, releases) to stderr. |
| `-V`, `--version`  | Print gregor's version. |

gregor works on the repository containing the working directory. It needs the full
history and all tags; a shallow clone is an error (`fetch-depth: 0` in
`actions/checkout`). Commits that are not Conventional Commits produce a warning and are
ignored. Exit code `0` is success, `1` an error or `--fail-if-empty` with nothing to
release, `2` invalid arguments.

### `gregor plan`

Shows the next release: version, tag, channel, bump, previous stable release, baseline
(the release the notes start from), the planned commit, a diff of every file change,
and the release entry. Writes nothing, except the [CI outputs](#ci-outputs) and the job
summary in GitHub Actions.

| Option                   | Meaning |
|--------------------------|---------|
| `--channel <CHANNEL>`    | `stable` (default) or a configured pre-release channel. |
| `--release-as <VERSION>` | Release exactly this `major.minor.patch` version, even without changes. |
| `--fail-if-empty`        | Exit with code `1` when there is nothing to release (after writing the CI outputs). Without it, "nothing to release" exits with `0` and `release_planned=false`. |

When a release of the requested channel is already tagged at `HEAD` (or at `HEAD`'s
release commit), `plan` shows that release instead of a new one, so that `release`
finishes it. With a token (`GITHUB_TOKEN`, else `GH_TOKEN`) `plan` checks whether its
GitHub Release exists; if so it reports "already released" and `release_planned=false`.

### `gregor bump`

Writes the next release's version into the configured files, nothing else: no commit,
no tag, no push. Useful for builds that need the upcoming version, or to try a
`[[files]]` config.

| Option                   | Meaning |
|--------------------------|---------|
| `--channel <CHANNEL>`    | `stable` (default) or a configured pre-release channel. |
| `--release-as <VERSION>` | Use exactly this `major.minor.patch` version. |

### `gregor changelog`

Prints release entries as Markdown (default) or JSON to stdout.

| Invocation                         | Output |
|------------------------------------|--------|
| `gregor changelog`                 | the entry of the next, unreleased version, like `plan` |
| `gregor changelog --channel rc`    | the same for the next `rc` release |
| `gregor changelog --all`           | entries of every release reachable from `HEAD` |
| `gregor changelog --since v1.0.0`  | entries of every reachable release not contained in `v1.0.0`'s history |

`--channel` cannot be combined with `--all` or `--since`, and `--all` not with `--since`.
`--since` takes a release tag that is reachable from `HEAD`.

- Entries are sorted by version, newest first. Each covers the commits since the last
  release of the same or a higher channel, so `1.1.0` lists everything since `1.0.0`,
  including what its pre-releases already listed.
- Pre-release entries of a version whose stable release is reachable are left out.
- Past releases without release notes and without section items are left out.
- `--since` follows ancestry, not version order: a hotfix `1.0.1` merged into `main`
  after `v1.1.0` is not in `v1.1.0`'s history, so `--since v1.1.0` shows it.

CI can generate a `CHANGELOG.md` for an artifact without committing it:
`gregor changelog --all > CHANGELOG.md`.

### `gregor release`

Releases: updates the configured files, commits them as `chore(release): <tag>` (with a
`Gregor-Release: <version>` trailer), creates the annotated tag, pushes branch and tag
in one atomic push, and creates the GitHub Release. Without file changes (no
`[[files]]`, or none for this channel) there is no commit: gregor tags `HEAD` and pushes
only the tag.

| Option                       | Meaning |
|------------------------------|---------|
| `--channel <CHANNEL>`        | Required: `stable` or a configured pre-release channel. |
| `--release-as <VERSION>`     | Release exactly this `major.minor.patch` version. |
| `--expect-version <VERSION>` | Abort before writing anything unless the release gets this version. |
| `--expect-sha <SHA>`         | Abort before writing anything unless `HEAD` is this commit (full hash). |
| `--remote <REMOTE>`          | Remote to push to (default `origin`); its URL names the GitHub repository. |
| `--fail-if-empty`            | Exit with code `1` when there is nothing to release. |
| `--dry-run`                  | Run every check and show the plan, the file diffs, and the steps it would take. Writes nothing, not even CI outputs. |

Checked before anything is written: a clean working tree; a branch matching
`release.branches` (not a detached `HEAD`); full history; an API token (`GITHUB_TOKEN`,
else `GH_TOKEN`); a remote on github.com. The API base is `GITHUB_API_URL` (set by
GitHub Actions), default `https://api.github.com`. gregor commits and tags with git's
configured identity (`user.name`, `user.email`) and pushes with git's configured
credentials.

The GitHub Release is named after the tag, carries the release entry as body, and is a
pre-release for the channels in `release.github-prerelease-channels` (default: every
pre-release channel). It becomes "Latest" only when it is not a pre-release and its
version is the highest of all releases in the repository that are not pre-releases (a
hotfix `1.0.1` after `1.1.0` does not).

**When things go wrong:**

- The push is rejected (the branch or tag moved, or a hook or branch protection refused
  it): gregor deletes the local tag and resets the branch to where it was, so a rerun
  starts from the same state. A moved branch says "rerun the release"; a refusal shows
  git's message.
- The push failed without a verdict (e.g. connection lost): gregor looks up the tag on
  the remote. Pushed → it continues with the GitHub Release; not pushed → it undoes as
  above; unknown → it keeps the local release and says how to rerun or drop it.
- The GitHub Release failed after the push: the error says to rerun. The CI outputs
  still carry `release_created=false`, `version`, `tag`, and `sha`.

**Reruns resume.** A release of the requested channel that is already tagged takes
precedence over planning a new one. It counts when its tag is at `HEAD`, or at a
release commit for that version whose only parent is `HEAD` (what a job finds that
checks out the planned sha). A rerun of the release job checks out the branch, whose tip
is then the release commit; `--expect-sha` accepts the planned commit as that release
commit's parent. gregor then:

- pushes the tag (and release commit) if that did not happen yet, as long as the remote
  branch has not moved on,
- creates the GitHub Release if it is missing (outputs as for a new release),
- reports "already released" with `release_created=false` and exit code `0` if the
  GitHub Release exists.

Only the requested channel counts: on a commit tagged `1.1.0-rc.1`, `--channel stable`
still plans the promotion to `1.1.0`.

### CI outputs

In GitHub Actions (`GITHUB_OUTPUT` and `GITHUB_STEP_SUMMARY` set), `plan` and `release`
write step outputs and a job summary. `--output json` prints the same data on stdout for
any other CI.

| Output            | `plan` | `release` | Value |
|-------------------|--------|-----------|-------|
| `release_planned` | always | –         | `true` / `false` |
| `release_created` | –      | always    | `true` when this run created the GitHub Release |
| `version`         | if planned | if there is a release | e.g. `1.1.0-rc.1` |
| `tag`             | if planned | if there is a release | e.g. `v1.1.0-rc.1` |
| `channel`         | –      | always    | e.g. `rc`, `stable` |
| `prerelease`      | –      | if there is a release | `true` / `false`: whether the GitHub Release is a pre-release (`release.github-prerelease-channels`) |
| `sha`             | if planned (the commit `release` must find at `HEAD`) | if there is a release (the tagged commit) | full hash |

## Configuration

`gregor.toml` at the repository root; every key is optional. An overview with the
defaults:

```toml
[release]
tag-template         = "v{version}"                # must contain {version} once
initial-version      = "0.1.0"                     # first release when none exists
pre-release-channels = ["alpha", "beta", "rc"]     # lowest rank first, ASCII order
# github-prerelease-channels = ["alpha", "beta"]   # GitHub pre-releases; default: all channels
breaking-below-1     = "minor"                     # bump for breaking changes < 1.0.0

[[release.branches]]                               # first match applies
pattern = "main"                                   # `*` does not match `/`, `**` does
# max-bump = "patch"                               # e.g. for hotfix/*

[commits]
bump = { feat = "minor", fix = "patch", perf = "patch" }

[changelog]
sections = [
  { title = "⚠ Breaking Changes", breaking = true },
  { title = "Features",           types = ["feat"] },
  { title = "Bug Fixes",          types = ["fix"] },
  { title = "Performance",        types = ["perf"] },
]
exclude-commits = []                               # subject regexes left out of the notes

[[files]]                                          # none by default
path     = "pom.xml"
kind     = "xml"                                   # properties | toml | json | xml | regex | markers
xpath    = "/project/version"
# channels = ["stable"]                            # default: all channels
# format   = "{version}"                           # {major} {minor} {patch} {pre} {channel}
# required = true
```

**[docs/configuration.md](docs/configuration.md)** describes every key, the channel
order rule, branch patterns, and all file kinds with examples, including the
[Markdown markers](docs/configuration.md#markers) that keep versions in a README up to
date (for stable releases only, if you like).

### Channels and promotion

```
alpha < beta < rc < stable
```

`gregor release --channel rc` releases `1.1.0-rc.1`, then `1.1.0-rc.2`, …;
`--channel stable` promotes the line to `1.1.0`. Channels only move up within a version
line. Each release's notes cover everything since the last release of the same or a
higher channel:

| Release        | Notes since    |
|----------------|----------------|
| `1.1.0-beta.1` | `1.0.0`        |
| `1.1.0-beta.2` | `1.1.0-beta.1` |
| `1.1.0-rc.1`   | `1.0.0`        |
| `1.1.0`        | `1.0.0`        |

The version is computed from all commits since the last stable release, so a breaking
change in `1.1.0-beta.3` moves the line to `2.0.0-beta.1`.

## Commits and release notes

- `feat` bumps minor, `fix` and `perf` bump patch; `[commits] bump` configures any type.
  `!` after the type or scope, or a `BREAKING CHANGE:` footer, bumps major (minor below
  `1.0.0`, see `breaking-below-1`).
- Footers count only in the trailing footer block, never in body prose. With squash
  merges the PR description becomes the body, so `!` in the PR title is the reliable way
  to mark a breaking change.
- A `Release-As: 2.0.0` footer sets the version of the next release; `--release-as`
  overrides it. Both must be plain `major.minor.patch` and higher than the latest
  reachable release.
- Merge commits are skipped; the commits they merge count individually.

### Release notes as commits

Hand-written release notes are commits of the built-in type `release-note`, usually
empty:

```sh
git commit --allow-empty -m "release-note: New batching API" -m "Use \`load_many\` to load several keys at once."
```

The subject becomes a heading at the top of the release entry, the body is included
verbatim as Markdown:

```markdown
## 0.2.0 (2026-12-08)

### New batching API

Use `load_many` to load several keys at once.

### Features

* add batching (46ec97d)
```

A `release-note` commit never bumps the version and never triggers a release on its
own. It follows the normal range rules, so a note committed before `1.1.0-beta.1` also
appears in `1.1.0-rc.1` and `1.1.0`.

On a protected branch the note arrives through a PR (a PR of empty commits can be
merged). Set the repository's squash merge message to **"Pull request title and
description"** (Settings → General → Pull Requests → Allow squash merging → Default
commit message): the squash commit is then the PR title plus description, whatever the
number of commits. With GitHub's default message, PRs with two or more commits get a
bullet list of commit messages as body. GitHub appends ` (#123)` to the subject; gregor
renders it as a link to the PR.

## Hotfix and maintenance branches

A release on a branch other than `main` happens entirely on that branch: release commit
and tag stay there. Allow the branch in `gregor.toml` with a `max-bump`, so it cannot
produce a version that belongs to `main`:

```toml
[[release.branches]]
pattern = "main"

[[release.branches]]
pattern  = "hotfix/*"   # short-lived: 1.0.1
max-bump = "patch"

[[release.branches]]
pattern  = "*.x"        # long-lived maintenance lines: 1.5.0, 1.5.1
max-bump = "minor"
```

Hotfix for `1.0.0` while `main` is at `1.1.0-rc.2`:

```sh
git switch -c hotfix/1.0 v1.0.0
# commit "fix: …", push the branch, run the release workflow on hotfix/1.0 → v1.0.1
# then cherry-pick the fix commits onto main (via PR, squashed as usual)
```

- The branch needs the config and the workflow: gregor reads `gregor.toml` from the
  checked-out branch, and `workflow_dispatch` runs the workflow file of the selected
  branch. If the tag predates them, add both to the hotfix branch first.
- **Cherry-pick the fixes to `main`, never gregor's release commit.** Its
  `Gregor-Release:` trailer would point to a tag that is not reachable from `main`, and
  gregor stops with an error. The same happens when the whole hotfix branch is
  squash-merged into `main`. The cherry-picked fixes appear in `main`'s next release
  notes.
- Merging the branch back with a merge commit also works: `v1.0.1` becomes reachable,
  and gregor skips its release commit. Expect conflicts in the version files; keep
  `main`'s values.
- Branch releases never become "Latest" on GitHub while `main` has a higher stable
  version.

## GitHub setup

1. **Full history:** check out with `fetch-depth: 0`.
2. **Approval:** create an environment `release` (Settings → Environments) with required
   reviewers and reference it in the release job (`environment: release`). The plan job's
   summary shows what the reviewers approve: version, release notes, file diffs. The
   release job aborts unless the branch is still at the planned commit
   (`--expect-sha`) and the version is still the planned one (`--expect-version`).
3. **Check out the branch** in the release job (`ref: ${{ github.ref_name }}`), not the
   planned sha: gregor commits onto the branch and refuses a detached `HEAD`.
4. **Git identity:** configure `user.name` and `user.email` before `release`, e.g. as
   `github-actions[bot]`.
5. **Permissions:** the release job needs `contents: write` for the GitHub Release
   (`GITHUB_TOKEN`). The plan job needs `contents: read`.
6. **Branch protection:** without it, the push uses `GITHUB_TOKEN` and nothing else is
   needed. With a ruleset (or classic protection) on the branch, the push needs an
   identity on the bypass list, which `GITHUB_TOKEN` cannot be:
   - **Deploy key:** create a key pair, add the public key as a deploy key with write
     access, add "Deploy keys" to the ruleset's bypass list, store the private key as a
     secret of the `release` environment, and pass it to `actions/checkout` as
     `ssh-key`. The GitHub API calls still use `GITHUB_TOKEN`.
   - **GitHub App:** install an App with `contents: write`, add it to the bypass list,
     and create a token with
     [`actions/create-github-app-token`](https://github.com/actions/create-github-app-token):

     ```yaml
     - id: app-token
       uses: actions/create-github-app-token@f418cff399f7aef4c2f0ad47e25ca7a6abbdd6fc # v3.4.0
       with:
         client-id: ${{ vars.RELEASE_APP_CLIENT_ID }}
         private-key: ${{ secrets.RELEASE_APP_PRIVATE_KEY }}
     - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
       with:
         ref: ${{ github.ref_name }}
         fetch-depth: 0
         token: ${{ steps.app-token.outputs.token }}
     # … git identity …
     - uses: nidomiro/gregor@a26b6e6176d31e05ecc698829bdbf429f2213ac3 # v0.2.0
       with:
         command: release
         token: ${{ steps.app-token.outputs.token }}
         # channel, expect-version, expect-sha as in the example
     ```

     Pushes made with `GITHUB_TOKEN` do not trigger other workflows; pushes made with an
     App token do. Use the App if a separate tag-triggered workflow should build the
     release.
7. **Squash merges:** "Pull request title and description" as default commit message,
   see [release notes](#release-notes-as-commits).
8. **Release assets:** gregor publishes the GitHub Release; artifacts built afterwards
   (e.g. by a matrix job uploading with `gh release upload`) appear a few minutes later.
   Keep GitHub's "immutable releases" disabled if later jobs upload assets, since it
   forbids changing a published release.

## License

[AGPL-3.0](LICENSE)
