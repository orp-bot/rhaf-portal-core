# Architecture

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
