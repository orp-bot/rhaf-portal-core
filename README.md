# RHAF Portal Core

RHAF Portal brings capabilities from multiple Model Context Protocol (MCP)
servers together for MCP clients. Core is the Rust runtime that registers
those servers, discovers their capabilities, and routes client requests.
Use the management listener to configure Core. MCP clients use the MCP listener.
This README is for developers who build and test Core and operators who run it.

## Table of contents

- [Next steps](#next-steps)
- [Quick start](#quick-start)
- [Documentation](#documentation)
- [Contributing and security](#contributing-and-security)
- [License](#license)

## Next steps

- To build Core and connect an MCP client, follow [Quick start](#quick-start).
- To configure Core, see [Configuration](docs/configuration.md).
- To test forwarding against a separate MCP server, see [Testing](docs/testing.md).

## Quick start

Install Rust through rustup. The repository pins Rust 1.96.0 in
`rust-toolchain.toml`. Before the first build, install a C/C++ compiler,
CMake, Make, pkg-config, Git, and OpenSSL development libraries.

```bash
cargo build --workspace --locked
cargo run --locked
```

The management listener uses `127.0.0.1:8080`. The default namespace MCP
endpoint is `http://127.0.0.1:8081/default/mcp`. See [Security](docs/operations.md#security)
before you expose management access.

## Documentation

- [Architecture](docs/architecture.md) for the listeners, shared registry, forwarding, and related projects.
- [Configuration](docs/configuration.md) for RHAF settings, Wanaku overrides, the product catalog, and virtual namespaces.
- [Operations](docs/operations.md) for listener security, governance, persistence, health checks, and shutdown.
- [Troubleshooting](docs/troubleshooting.md) for startup, management, and container errors.
- [Progressive tools](docs/progressive-tools.md) to build, attach, and register the progressive tool component.
- [Testing](docs/testing.md) for workspace checks and the external MCP fixture.
- [Containers and releases](docs/containers-and-releases.md) for image builds and manifest publication.
- [API contracts](docs/api-contracts.md) for RHAF and Wanaku management schemas.
- [Glossary](docs/glossary.md) for Core terminology.

## Contributing and security

See the [contribution guide](CONTRIBUTING.md) for local checks and the pull request
process. Use the [security policy](SECURITY.md) to report a vulnerability privately.

## Releases

See the [maintainer guide](docs/releasing.md) for CI and publication procedures
and [GitHub Releases](https://github.com/rhaf-ai/rhaf-portal-core/releases) for release notes.

## License

[Apache License 2.0](LICENSE).
