# Testing

## Run workspace checks

```bash
cargo test --workspace --locked
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
```

The workspace builds on Wanaku's Rust and
Clippy settings. It also denies `todo!()` and `unimplemented!()` to reject
unfinished code.

Every workspace crate must inherit the shared lint settings. Add this to each
crate's `Cargo.toml`:

```toml
[lints]
workspace = true
```

PR CI checks this requirement. Run the same Rust check locally:

```bash
cargo check-workspace-lints
```

The `rhaf-api` crate generates RHAF OpenAPI during compilation. See
[API contracts](api-contracts.md) for schema snapshots, generation commands,
and the separate pinned Wanaku schema source. Check schema drift with:

```bash
cargo openapi --check crates/rhaf-api/openapi.json
```

## Verify real MCP forwarding with the external fixture

Core and its integration harness are written in Rust. Use the standard
`cargo test --workspace --locked` command for the regular workspace tests.

To run the optional end-to-end checks against a separate MCP server, build
the controlled fixture from [rhaf-portal-tests](https://github.com/rhaf-ai/rhaf-portal-tests).
That external fixture requires JDK 21 or later and Maven 3.9 or later.
The Rust harness starts the fixture JAR as a separate process. The HTTPS
check uses the JDK's `keytool` to create a temporary certificate.

```bash
cargo build --workspace --locked
git clone --branch main https://github.com/rhaf-ai/rhaf-portal-tests.git /tmp/rhaf-portal-tests
mvn -B -f /tmp/rhaf-portal-tests/pom.xml -pl fixtures/test-mcp-server -am package -DskipTests
RHAF_MCP_FIXTURE_JAR=/tmp/rhaf-portal-tests/fixtures/test-mcp-server/target/quarkus-app/quarkus-run.jar \
RHAF_MCP_FIXTURE_REVISION="$(git -C /tmp/rhaf-portal-tests rev-parse HEAD)" \
cargo test --locked --test runtime_integration -- --ignored --nocapture
```

The Rust integration check starts separate fixture and Core processes on local
ports. Regular `cargo test` runs the harness
regression tests without the external fixture. The explicit integration command
fails if the fixture artifact or revision is missing.

The check registers the fixture through management, initializes two MCP clients, and
executes typed write and read calls through the real MCP listener. It compares
the results with the fixture's independent call observations. It also checks
shared tool enablement, disabled UI routes, startup failures, graceful shutdown,
exclusive data-directory ownership, and registry and audit recovery after restart.
It checks virtual namespace catalogs, qualified calls, and membership recovery.
It removes the test forward and stops both processes.

Each run retains logs, fixture observations, configuration, and `result.json`
under `target/runtime-evidence/run-*`. The dedicated `Integration Tests` reusable
workflow runs after the PR build, lint, and container jobs succeed. It checks
out `main` from `rhaf-portal-tests` and runs the Java integration suite against
the Core binary built from the PR's merge revision. The job summary records the
tests commit. The Java build also
packages the fixture for the Rust integration check. The workflow uploads
`portal-integration-evidence` and `runtime-integration-evidence`.
