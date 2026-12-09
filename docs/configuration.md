# Configuration: `gregor.toml`

gregor reads `gregor.toml` from the repository root, or the file given with
`--config <PATH>`. Without a config file it warns and uses the defaults below. Unknown
keys are errors; a config that parses is validated as a whole, and every problem is
reported at once.

Every key is optional. The complete default configuration:

```toml
[release]
tag-template         = "v{version}"
initial-version      = "0.1.0"
pre-release-channels = ["alpha", "beta", "rc"]
breaking-below-1     = "minor"

[[release.branches]]
pattern = "main"

[commits]
bump = { feat = "minor", fix = "patch", perf = "patch" }

[changelog]
sections = [
  { title = "⚠ Breaking Changes", breaking = true },
  { title = "Features",           types = ["feat"] },
  { title = "Bug Fixes",          types = ["fix"] },
  { title = "Performance",        types = ["perf"] },
]
exclude-commits = []

# no [[files]] by default
```

Setting a list or table replaces its default as a whole: configuring
`[[release.branches]]` drops the default `main` entry, and `[commits] bump` replaces all
three default types.

## `[release]`

| Key                    | Default                    | Meaning |
|------------------------|----------------------------|---------|
| `tag-template`         | `"v{version}"`             | Tag name of a release. Must contain `{version}` exactly once. Only tags matching it count as releases. |
| `initial-version`      | `"0.1.0"`                  | Version of the first release when no stable release is reachable yet. Plain `major.minor.patch`. |
| `pre-release-channels` | `["alpha", "beta", "rc"]`  | Pre-release channels, lowest rank first. `stable` is implicit and always ranks highest. |
| `github-prerelease-channels` | all `pre-release-channels` | Channels whose GitHub Releases are marked as pre-release, see [GitHub pre-releases](#github-pre-releases). |
| `breaking-below-1`     | `"minor"`                  | Bump for breaking changes while the version is below `1.0.0`: `"minor"` or `"major"`. |
| `branches`             | one entry, `main`          | Branches gregor releases from, see below. |

### Channels

A channel name consists of ASCII letters, digits, and hyphens, is not only digits, and
is not `stable`. Each name may appear once.

**Order rule:** the channels must be listed in ascending SemVer precedence, which for
pre-release identifiers is ASCII order (`alpha < beta < rc`). That keeps channel rank and
version precedence identical: `1.1.0-beta.2 < 1.1.0-rc.1 < 1.1.0`. A list like
`["rc", "beta"]` is rejected, and so is `["beta", "Alpha"]`, because uppercase letters
sort before lowercase ones.

Releases in a channel are numbered: `1.1.0-rc.1`, `1.1.0-rc.2`, … Within one version
line, channels only move up (`beta` → `rc` → stable). A lower channel can only start a
new version line.

### GitHub pre-releases

`github-prerelease-channels` decides which releases gregor presents as pre-releases on
GitHub: the GitHub Release's pre-release flag, the `prerelease` CI output, and the
`prerelease` field in `--output json`. Unset, every pre-release channel counts; stable
never does. Each entry must be one of `pre-release-channels` (`stable` is rejected); an
empty list marks no channel.

```toml
[release]
pre-release-channels       = ["alpha", "beta", "rc"]
github-prerelease-channels = ["alpha", "beta"]   # rc builds are announced as normal releases
```

A release becomes GitHub's "Latest" only when it is not marked as pre-release and its
version is the highest among all releases in the repository that are not marked as
pre-release (stable releases always count). With the example above, `1.1.0-rc.1` becomes
"Latest" after `1.0.0`, but `1.0.1-rc.1` on a hotfix branch does not once `1.1.0` exists.

Versioning is unaffected: channel ranks, version precedence, and the changelog collapse
of `X.Y.Z-*` into a stable `X.Y.Z` stay the same. Workflows reacting to
`prerelease == 'false'` see these releases too; gregor's own
[`release.yml`](../.github/workflows/release.yml) still only moves the `v<major>` tag to
plain `x.y.z` stable versions.

### Branches

```toml
[[release.branches]]
pattern = "main"

[[release.branches]]
pattern  = "hotfix/*"
max-bump = "patch"

[[release.branches]]
pattern  = "*.x"          # maintenance lines such as 1.x
max-bump = "minor"
```

| Key        | Default   | Meaning |
|------------|-----------|---------|
| `pattern`  | required  | Glob matched against the full branch name. |
| `max-bump` | unlimited | Largest bump a release from this branch may have: `"patch"`, `"minor"`, or `"major"`. |

gregor refuses to release from a branch that matches no pattern, and from a detached
`HEAD`. The first matching pattern applies. In patterns, `*` and `?` do not match `/`:
`release/*` matches `release/1.x` but not `release/a/b`. `**` matches across `/`.

`max-bump` keeps a branch inside its version line. A `feat` on `hotfix/1.0` would yield
`1.1.0`, which belongs to `main`, so gregor fails instead. A `Release-As` version beyond
the limit fails the same way.

## `[commits]`

| Key    | Default                                          | Meaning |
|--------|--------------------------------------------------|---------|
| `bump` | `{ feat = "minor", fix = "patch", perf = "patch" }` | Commit type → bump: `"none"`, `"patch"`, `"minor"`, or `"major"`. Unlisted types do not bump. |

A breaking change (`!` after the type or scope, or a `BREAKING CHANGE:` footer) bumps the
major version, or `breaking-below-1` below `1.0.0`, whatever its type. The built-in type
`release-note` never bumps and cannot be configured here. Project-specific types need
only config:

```toml
[commits]
bump = { feat = "minor", fix = "patch", perf = "patch", deps = "patch", security = "patch" }
```

## `[changelog]`

| Key               | Default   | Meaning |
|-------------------|-----------|---------|
| `sections`        | see above | Sections of a release entry, in output order, see below. |
| `exclude-commits` | `[]`      | Regexes ([`regex` crate syntax](https://docs.rs/regex/latest/regex/#syntax)) matched against the commit subject, the first line of the message. A commit matching any of them is left out of the release notes, including `release-note` commits; it still counts for the version. A match anywhere in the subject counts, so anchor with `^` as needed. |

For example, to hide hand-made release chores and work-in-progress commits:

```toml
[changelog]
exclude-commits = ['^chore\(release\):', '\bWIP\b']
```

gregor's own release commits (`Gregor-Release:` trailer) never appear in release notes.

### `sections`

Each entry is one section of a release entry, in output order.

| Key        | Default | Meaning |
|------------|---------|---------|
| `title`    | required | Section heading. |
| `types`    | `[]`    | Commit types listed in this section. |
| `breaking` | `false` | Collects all breaking changes, whatever their type. |

A section needs `types` or `breaking = true`. A change appears in every section whose
`types` contain its type; commit types without a section are left out of the release
notes (they can still bump the version). A breaking change appears only in the breaking
section, with the text of its `BREAKING CHANGE:` footer when it has one; without a
breaking section it stays in its type's section.

## `[[files]]`

Files whose version gregor updates on release (`gregor release`) and on `gregor bump`.
Each entry locates one version string; only that span is replaced, everything else in
the file stays byte for byte the same.

| Key        | Default        | Meaning |
|------------|----------------|---------|
| `path`     | required       | File path relative to the repository root. |
| `kind`     | required       | `properties`, `toml`, `json`, `xml`, `regex`, or `markers`. |
| `key`      | –              | `properties` and `toml`: the key. |
| `pointer`  | –              | `json`: JSON pointer. |
| `xpath`    | –              | `xml`: absolute element path. |
| `pattern`  | –              | `regex`: regular expression. |
| `channels` | all channels   | Channels whose releases update the file, e.g. `["stable"]` or `["rc", "stable"]`. |
| `format`   | `"{version}"`  | Text written in place of the version. |
| `required` | `true`         | Fail when the locator finds nothing. With `false` the entry is skipped instead. |

Each kind takes exactly its own locator key and rejects the others. Several entries may
name the same file; they are applied in order.

### `format`

Placeholders, shown for `1.4.0-rc.2`:

| Placeholder | Value     | For a stable `1.4.0` |
|-------------|-----------|----------------------|
| `{version}` | `1.4.0-rc.2` | `1.4.0`           |
| `{major}`   | `1`       | `1`                  |
| `{minor}`   | `4`       | `4`                  |
| `{patch}`   | `0`       | `0`                  |
| `{pre}`     | `rc.2`    | empty                |
| `{channel}` | `rc`      | `stable`             |

Example: `format = "{major}.{minor}"` writes `1.4`.

### `properties`

Java properties files, e.g. `gradle.properties`. Matches `key=value`, `key = value`,
`key: value`, and `key value` lines; comment lines (`#`, `!`) and continuation lines are
skipped. Keys with escapes (`\=`, `\:`, `\ `) cannot be addressed.

```toml
[[files]]
path = "gradle.properties"
kind = "properties"
key  = "version"
```

### `toml`

A string at a dotted key path. Keys that contain dots cannot be addressed.

```toml
[[files]]
path = "Cargo.toml"
kind = "toml"
key  = "package.version"
```

### `json`

A string a [JSON pointer](https://www.rfc-editor.org/rfc/rfc6901) points to. The
pointer starts with `/`.

```toml
[[files]]
path    = "package.json"
kind    = "json"
pointer = "/version"
```

### `xml`

The text of the first element at an absolute element path. Element names are compared
including their namespace prefix; the element may contain only text.

```toml
[[files]]
path  = "pom.xml"
kind  = "xml"
xpath = "/project/version"
```

### `regex`

The generic fallback, e.g. for Gradle Kotlin DSL. The pattern
([`regex` crate syntax](https://docs.rs/regex/latest/regex/#syntax)) needs a named group
`version`; gregor replaces that group in the first match in which it takes part.

```toml
[[files]]
path    = "build.gradle.kts"
kind    = "regex"
pattern = '(?m)^version = "(?<version>[^"]+)"'
```

### `markers`

For Markdown and any other text file. Two kinds of markers, in any comment syntax:

- **Line marker:** on every line containing `gregor:version`, every version is replaced.

  ```markdown
  Current release: 1.4.2 <!-- gregor:version -->
  ```

- **Block marker:** on every line between a line containing `gregor:start` and the next
  line containing `gregor:end`, every version is replaced. Use it for fenced code
  blocks, where an inline comment would render literally.

  ````markdown
  <!-- gregor:start -->
  ```kotlin
  dependencies {
      implementation("com.example:demo:1.4.2")
  }
  ```
  <!-- gregor:end -->
  ````

A version here is `major.minor`, `major.minor.patch`, or either followed by gregor's
pre-release suffix (`-rc.1`), as a whole: `21.0.2.1` and `1.4.2+build.5` are left
alone, and in `demo-1.4.2-x86_64.tar.gz` only `1.4.2` is replaced. Every other version
between the markers is replaced too, so keep foreign versions (e.g. a required Java
version) outside of them.

`gregor:start` and `gregor:end` must be on separate lines, blocks cannot nest, and every
block must be closed. Without any marker, or without a version at the markers, the
entry fails (unless `required = false`).

`format` must be `"{version}"`, `"{major}.{minor}.{patch}"`, or `"{major}.{minor}"`: the
next release has to find the written text as a version again.

A README that shows only stable versions:

```toml
[[files]]
path     = "README.md"
kind     = "markers"
channels = ["stable"]
```
