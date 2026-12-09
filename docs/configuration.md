# Configuration

## Override Wanaku settings

Pass `--wanaku-config PATH` to override the embedded Wanaku settings. Core
merges mapping fields and replaces scalar and list values. Omitted fields
keep their baseline values. The file must contain supported Wanaku keys.
Upstream `WANAKU_AUDIT_*` environment controls also apply.

See [Governance and audit](operations.md#governance-and-audit) for the embedded baseline.

## Set RHAF options

Pass `--rhaf-config PATH` to load RHAF settings from a separate YAML file:

```yaml
search:
  max_results: 50
```

`search.max_results` must be a positive 64-bit unsigned integer. The default
is `50`. The progressive search schema uses this value as its maximum.
The default page size is the smaller of `10` and this value.
Core rejects unsupported RHAF keys. Do not put RHAF keys in the Wanaku file.

## Serve a product catalog

Set `catalog.path` in the RHAF settings file to serve a product catalog.
Use an absolute path or a path relative to the RHAF settings file.

```yaml
catalog:
  path: products.yaml
```

Create `products.yaml` with a `products` list.

```yaml
products:
  - id: documentation
    displayName: Documentation
    links:
      - label: User guide
        url: https://example.org/guide
```

Give each product a unique ID and a display name. Links are optional.
Give each link a label and an absolute HTTP or HTTPS URL without credentials.
Restart Core to load changes. Read the catalog at `GET /api/rhaf/v1/catalog`.
Core continues to serve MCP and registration requests if the catalog is absent
or invalid.

## Start Core with both configuration files

See [Security](operations.md#security) to configure upstream credentials.

```bash
cargo run --locked -- --rhaf-config /path/to/rhaf.yaml --wanaku-config /path/to/wanaku.yaml --data-dir ./data
```

## Combine namespaces

To combine concrete namespaces, add a virtual namespace to the bootstrap file:

```yaml
namespaces:
  - name: backend
  - name: portal
    members: [backend]
```

Register forwards in `backend`. Use
`http://127.0.0.1:8081/virtual-ns/portal/mcp` to access the combined inventory.
Tool names include the concrete namespace, for example `backend/read_state`.
Virtual namespace members must be concrete namespaces. Registry persistence
retains namespace definitions and memberships after a restart.
