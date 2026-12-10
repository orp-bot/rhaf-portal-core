# Contribute to RHAF Portal Core

## Build and verify your change

Install Rust through rustup. The repository selects Rust 1.96.0 through
`rust-toolchain.toml`. Install the native build dependencies listed in
[Quick start](README.md#quick-start).

Run these checks from the repository root before you request review:

```bash
cargo build --workspace --locked
cargo test --workspace --locked
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo check-workspace-lints
```

Add Rust tests and documentation for new features. Add or update a regression
test for a bug fix when practical.

Run the [process integration check](docs/testing.md#verify-real-mcp-forwarding-with-the-external-fixture)
with the controlled MCP fixture when you change runtime behavior such as MCP
forwarding, startup, graceful shutdown, or persistence recovery.

## Name your branch and commits

Fork the repository and create your branch from the upstream `main` branch.
Use the branch name and commit subject for your change:

| Change | Branch | Commit subject |
| --- | --- | --- |
| Feature | `ci-feature-<ISSUE_NUMBER>-<short-slug>` | `Fix #<ISSUE_NUMBER>: <brief description>` |
| Bug fix | `ci-fix-<ISSUE_NUMBER>` | `Fix #<ISSUE_NUMBER>: <brief description>` |
| Quick fix | `quick-fix/<short-slug>` | `chore: <brief description>` |
| CI issue | `ci-issue-<ISSUE_NUMBER>` | `ci: <brief description>` |

Keep related changes in one commit. Stage the intended files by name. Use
`git commit -S` if you have configured commit signing. The project prefers signed
commits and accepts unsigned commits if signing fails.

## Submit a pull request

1. Push your branch to your fork.
2. When a maintainer requests a pull request, open it against the upstream
   `main` branch.
3. Link the issue in the pull request description. Describe the change and list
   the checks you ran.
4. Address review feedback and CI failures on the same branch. Rebase onto
   upstream `main` if you need to resolve conflicts.
