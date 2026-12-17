# CI/CD: what runs, what blocks

Every change reaches `develop` (and later `master`) through a pull request whose checks prove it is tested. The same gates run **locally as git hooks** (fast feedback) and **in CI** (where `git commit --no-verify` or the web editor cannot skip them).

Two levels, so a pull request into `develop` is not held up by checks that only matter before a release:

- **Pull requests into `develop`** (features, fixes, Dependabot, the back-merge): commit messages, hygiene, Python, UI, Desktop and the API (Rust) on Ubuntu (the api's container integration tests included), compose config, the engines, the end-to-end tests and Dependency review. They run in parallel; the end-to-end job is the longest, a few minutes.
- **Release pull requests (into `master`)** and pushes to `master`: all of the above plus Desktop and the API (Rust) on Windows, the image builds, the real-Ollama test, Trivy, Audit and CodeQL (its Rust analysis alone takes about half an hour). Trivy, Audit and CodeQL also run weekly, for new CVEs and queries over unchanged code. Pushes to `develop` run the full `ci.yml` too, so a Windows or Docker break shows up right after the merge instead of at release time.

## Workflows

| Workflow | Runs on | Job | What it enforces |
|---|---|---|---|
| `ci.yml` | every PR; push to `master` / `develop` | **Commit messages** | commitlint over every commit in the PR (PRs only; not the back-merge from `master`, already released) |
| | | **Hygiene** | the repository-wide pre-commit hooks (whitespace, YAML/TOML/JSON, large files, private keys, `uv.lock` up to date, ruff, zizmor on the workflows) |
| | | **Python** (`pron`, the scripts) | ruff, mypy `--strict`, pytest with **≥ 97 %** coverage |
| | | **UI** | ESLint (type-aware), `tsc`, Prettier, Vitest with **≥ 97 %** coverage, production build; generated code up to date (`just types` and the route tree must not change) |
| | | **Desktop** (Ubuntu; + Windows on release PRs and pushes) | `cargo fmt`, clippy pedantic `-D warnings`, `cargo test` under cargo-llvm-cov with **≥ 97 %** coverage |
| | | **API (Rust)** (Ubuntu; + Windows on release PRs and pushes) | `cargo fmt`, clippy pedantic `-D warnings`, `cargo test` under cargo-llvm-cov with **≥ 95 %** of lines, `cargo deny check bans` (no C but `ring` and SQLite's), the Android library build; on Ubuntu the container tests (`just test-containers`: the real api against a recording WireMock started with testcontainers; each AI task reaches its own provider and model, each key only its own URL, provider errors map to the right reasons, and no key leaks into a response, frame or log) and, on release PRs and pushes, one round trip with a real Ollama (`just test-ollama`); on Windows the system trust store and proxy |
| | | **Engines** (Ubuntu; process lifetime also on Windows) | `just test-engines`: the api in local mode with the pinned `llama-server` and `whisper-server` |
| | | **Docker** | `compose.yaml` valid for every profile; on release PRs and pushes, the `api` image builds for both platforms (arm64 started under QEMU, amd64 tested with `just test-image`) and `pron`'s builds |
| | | **E2E** | `just e2e`: Playwright (headless Chromium) on the built UI served by the real api, providers mocked in a container; `just e2e-local`: the all-in-one app's flows with the real engines. The key flows: upgrading saved settings, two providers on two tasks, deleting a provider in use, failing corrections, reset. On failure, the report, traces and api log are uploaded |
| | | **Dependency review** | blocks PRs that add a dependency with a known HIGH vulnerability (PRs only) |
| | | **CI ok** | aggregate: fails if any job above failed or was cancelled. **The check branch protection requires** |
| `security.yml` | release PRs; push to `master`; weekly | **Trivy** | HIGH/CRITICAL fixable CVEs in `Cargo.lock`; secrets; Dockerfile misconfigurations. Policy in `trivy.yaml`; results in the Security tab |
| | | **Audit** | `uv audit` (every Python package in `uv.lock`, OSV database, SARIF to the Security tab) and `pnpm audit` (high/critical). Trivy cannot parse uv's virtual-workspace lockfile nor pnpm 12's two-document lockfile, so each ecosystem uses its own auditor |
| `codeql.yml` | release PRs; push to `master`; weekly | **CodeQL** | `security-extended` queries for Python, TypeScript, Rust and the workflows themselves |
| `apps.yml` | called by `release.yml`; by hand (`gh workflow run apps.yml --ref <branch>`) | **Desktop** (Ubuntu + Windows) | builds the installers (`.deb`, `.rpm`, `.AppImage`; `.msi`, setup `.exe`). Not on every push: a full build takes about 25 minutes. By hand, they stay 30 days as the run's artifacts, to try a branch between releases |
| | | **Android** | a signed arm64 `.apk` from `apps/desktop/src-tauri/gen/android` (the runner brings the Android SDK, NDK and Java 17). If the Android project is missing, generates it instead and uploads it as `android-project`, to commit |
| `release.yml` | PR into `master`; push to `master` | **Version** | the version (`just bump X.Y.Z`) is the same in every package and not released yet. On a PR, that is all it runs |
| | push to `master` | **Apps** | `apps.yml`, from scratch (no caches) |
| | | **Image** · api, pron | multi-arch (`amd64`, `arm64`) images to GHCR: `X.Y.Z`, `X.Y` and `latest` |
| | | **GitHub release** | tags `vX.Y.Z` and publishes the release: download links first, then the merged PRs. The apps get fixed names (`voice-tutor-windows-x64-setup.exe`…), so `releases/latest/download/<name>` always serves the newest |

Coverage reports are uploaded to [Codecov](https://about.codecov.io/) (flags `python`, `ui`, `rust`, `api-rs`) for the PR comment and the README badge. The **floors themselves are enforced by the test runners**, so CI fails before a regression is even uploaded.

## Hooks vs CI

| Gate | pre-commit | commit-msg | pre-push | CI |
|---|---|---|---|---|
| whitespace, EOF, YAML/TOML/JSON, merge markers, large files | yes | | | Hygiene |
| private keys / secrets | `detect-private-key`, gitleaks | | | Hygiene, Trivy |
| no direct commit to `master` / `develop` | yes | | | branch protection |
| `uv.lock` matches `pyproject.toml` | yes | | | Hygiene, Python (`--locked`) |
| `Cargo.lock` matches the manifests | | | `--locked` | API (Rust), Desktop (`--locked`) |
| ruff (lint + format) | yes | | | Hygiene, Python |
| ESLint, Prettier | yes | | | UI |
| `cargo fmt` | yes | | | Desktop, API (Rust) |
| zizmor (workflow security) | yes | | | Hygiene |
| Conventional Commits | | commitlint | | Commit messages |
| mypy `--strict` | | | yes | Python |
| `tsc` | | | yes | UI |
| clippy | | | yes | Desktop, API (Rust) |
| tests | | | yes (no coverage) | Python, UI, Desktop, API (Rust) (with coverage) |
| coverage ≥ 97 % (api ≥ 95 % of lines) | | | | Python, UI, Desktop, API (Rust) |
| no C dependency in the api (`cargo deny check bans`) | | | | API (Rust) |
| compose config | | | | Docker |
| image builds | | | | Docker (release PRs and pushes) |
| CVEs added by the PR | | | | Dependency review |
| CVEs (`just security` locally), CodeQL | | | | Security, CodeQL (release PRs, pushes to `master`, weekly) |

Pre-push hooks only run for the languages you touched. `just check` + `just test` locally is the same set CI runs.

## Coverage policy

- **Floor: 97 %** of lines, branches and functions (regions for Rust) for Python, TypeScript and the desktop app, and **95 % of lines for the api**, set in `pyproject.toml` (`fail_under`), `apps/desktop/vite.config.ts` (`thresholds`) and the `justfile` (`COVERAGE_MIN` and `API_RS_COVERAGE_MIN` for cargo-llvm-cov).
- It is a floor, not a target: raise it as the suite grows; **never lower it to make a build pass**. Lowering it is a visible diff in a pull request, which is the point.
- Exclusions are few and justified where they are declared: entrypoints (`src/main.tsx`, `main.rs`), code that needs a real window/webview (`src-tauri/src/shell.rs`, smoke-tested by hand before each release), generated code and test helpers.

## Branch protection

`master` and `develop` have repository rulesets: changes only through pull requests, **`CI ok` must pass**, no force pushes, no deletion. GitHub counts a *skipped* required check as passing, which is why the single aggregate `CI ok` job is required instead of each job: it fails whenever any job fails or is cancelled.

## Supply chain

- Every action is pinned to a **commit SHA** (the comment shows the release). Dependabot updates them weekly, together with uv, pnpm, cargo, Docker and Compose dependencies, after a 7-day cooldown, into `develop`.
- Local composite actions (`.github/actions/setup-*`) use GitHub's self-repository syntax (`$/…`), so they are resolved from the same commit as the workflow.
- Release builds use no caches that pull request runs could have written.
- Jobs get the minimum `permissions:`; checkouts do not persist credentials; Codecov uploads use OIDC (no stored token).

## Releasing

1. From `develop`: `git switch -c release/X.Y.Z`, then `just bump X.Y.Z` (sets the version in `package.json`, both `Cargo.toml` workspaces, `pron`'s `pyproject.toml`, the api's contract `apps/desktop/openapi.json`, and the lockfiles) and commit it as `chore(release): X.Y.Z`.
2. Open the PR into `master`. The **Version** check fails if the version is already released or differs between packages.
3. Merge it: `release.yml` builds everything and publishes the release (about 30 minutes).
4. Merge `master` back into `develop` (a PR from `master`), so the version bump is there too.

## Maintainer setup (one time)

1. **Codecov:** sign in at codecov.io with GitHub and enable `engish-teacher-erdon` (installs the Codecov app). Uploads use OIDC, so no token is needed. Until then the upload step only warns.
2. **Private vulnerability reporting:** Settings → Code security → enable it (SECURITY.md links to it).
3. **Android signing key** (done 2026-10-23): a PKCS12 key made with `keytool` (alias `voice-tutor`), kept outside the repository by the maintainer, and stored as the secrets `ANDROID_KEYSTORE_BASE64` (`base64 -w0 release.p12`), `ANDROID_KEY_ALIAS` and `ANDROID_KEY_PASSWORD`. The Apps workflow writes `gen/android/keystore.properties` from them (git-ignored). Same key for every build, so APKs update in place; losing it means uninstalling before installing a build signed with a new one.
