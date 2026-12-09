# RHAF Portal Core

RHAF Portal brings capabilities from multiple Model Context Protocol (MCP)
servers together for MCP clients. Core is the Rust runtime that registers
those servers, discovers their capabilities, and routes client requests.
This README is for developers who build and test Core and operators who run it.

## Table of contents

- [Architecture](#architecture)
- [Next steps](#next-steps)
- [Build and run](#build-and-run)
- [Run the embedded runtime](#run-the-embedded-runtime)
- [Build the progressive tool component](#build-the-progressive-tool-component)
- [Attach the progressive tools](#attach-the-progressive-tools)
- [Verify real MCP forwarding with the external fixture](#verify-real-mcp-forwarding-with-the-external-fixture)
- [Container image](#container-image)
- [CI and releases](#ci-and-releases)
- [License](#license)

## Architecture

Core embeds [Wanaku](https://github.com/wanaku-ai/wanaku) for MCP request
processing, registry storage, and forwarding. Core runs two HTTP listeners
that share the same registry.

- The **management listener** serves the Wanaku management and RHAF APIs. Use
  it to configure namespaces and register forwards. A forward identifies an
  upstream MCP server. Discovery adds that server's tools, resources, and
  prompts to the registry.
- The **MCP listener** serves MCP clients through namespace endpoints such as
  `/default/mcp`. It uses the registry to list capabilities and routes
  forwarded requests to the upstream MCP server.

```mermaid
flowchart LR
    Admin["Management callers"] --> Management
    Client["MCP clients"] --> MCP
    subgraph Core["RHAF Portal Core"]
        Management["Management listener"] -->|Configure namespaces and forwards| Registry["Shared registry"]
        MCP["MCP listener"] -->|List and resolve capabilities| Registry
        Management --> Discovery["Forward discovery"]
        Discovery -->|Publish discovered capabilities| Registry
    end
    Discovery -->|Discover capabilities| Upstream["Upstream MCP servers"]
    MCP -->|Route forwarded requests| Upstream
```

The [rhaf-portal-operator](https://github.com/rhaf-ai/rhaf-portal-operator)
deploys Core on OpenShift. Core serves the management and MCP APIs. The
[rhaf-portal-console](https://github.com/rhaf-ai/rhaf-portal-console) provides
the portal UI as a separately deployed OpenShift console plugin. The
[rhaf-portal-tests](https://github.com/rhaf-ai/rhaf-portal-tests) repository
provides the external integration suite and the controlled MCP server fixture.

## Next steps

- To build Core from source, follow [Build and run](#build-and-run).
- To configure Core and connect an MCP client, see
  [Run the embedded runtime](#run-the-embedded-runtime).
- To test forwarding against a separate MCP server, follow
  [Verify real MCP forwarding with the external fixture](#verify-real-mcp-forwarding-with-the-external-fixture).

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

- [Configuration](docs/configuration.md) for RHAF settings, Wanaku overrides, the product catalog, and virtual namespaces.
- [Operations](docs/operations.md) for listener security, governance, persistence, health checks, and shutdown.
- [Progressive tools](docs/progressive-tools.md) to build, attach, and register the progressive tool component.
- [Testing](docs/testing.md) for workspace checks and the external MCP fixture.
- [Containers and releases](docs/containers-and-releases.md) for image builds, manifest publication, CI, and releases.
- [API contracts](docs/api-contracts.md) for RHAF and Wanaku management schemas.
- [Glossary](docs/glossary.md) for Core terminology.

## Contributing and security

See the [contribution guide](CONTRIBUTING.md) for local checks and the pull request
process. Use the [security policy](SECURITY.md) to report a vulnerability privately.

## License

[Apache License 2.0](LICENSE).
