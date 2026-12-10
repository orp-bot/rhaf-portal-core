# Progressive tools

## Build the progressive tool component

Install the WASM requirements in [Prerequisites](../README.md#prerequisites).
Build and precompile the guest component:

```bash
cargo build --locked --release --target wasm32-wasip2 -p rhaf-progressive
cargo precompile-progressive target/wasm32-wasip2/release/rhaf_progressive.wasm
```

The build writes `target/wasm32-wasip2/release/rhaf_progressive.wasm`.
The precompile command writes `rhaf_progressive.cwasm` next to the portable
component. It verifies that the pinned Wasmtime engine can deserialize the
compiled component. The PR build uploads both artifacts. The native artifact
depends on the build host's platform, CPU features, and engine configuration.
Use the portable `.wasm` with the pinned Wanaku handler loader. The guest uses Wanaku's
`wanaku:tool-handler@1.0.0` interface from the pinned Wanaku revision.

- `search` matches literal, case-insensitive substrings in original names and
  descriptions. It sorts by original name, then applies the offset and limit.
  Omit the query to match all enabled tools in the conventional namespace.
  The offset defaults to zero. The guest rejects limits outside the schema.
  Whole numbers can use integer, decimal, or exponent notation.
  The result includes `tools`, `total`, `limit`, `offset`, and `hasMore`.
- `describe` accepts an exact, case-sensitive original `name` and returns the
  complete definition supplied by the host.
- `invoke` accepts the exact original `name` and an `arguments` object. The
  guest sends one call through the host and returns its complete MCP result
  or host error.

The guest places search and describe results in MCP `structuredContent`.

## Attach the progressive tools

Install the example requirements in [Prerequisites](../README.md#prerequisites).

### Prepare the component and settings

From the repository root, create a directory for this example. Copy the
portable component from the build above. If you downloaded the PR build
artifact, extract it and replace the source path in the `install` command
with the path to the extracted `rhaf_progressive.wasm`.

```bash
demo_dir="$PWD/progressive-demo"
mkdir -p "$demo_dir/data"
install -d -m 0755 "$demo_dir/components"
install -m 0644 target/wasm32-wasip2/release/rhaf_progressive.wasm \
  "$demo_dir/components/rhaf_progressive.wasm"
cat > "$demo_dir/rhaf.yaml" <<'YAML'
search:
  max_results: 50
YAML
chmod 0644 "$demo_dir/rhaf.yaml"
```

The RHAF settings file sets the maximum page size for `search`. Pass it to
both Core and the binding generator. This example uses the embedded Wanaku
settings and registers the forward and handlers through management.

### Start Core

For a native process, start Core from the repository root:

```bash
cargo run --locked -- --data-dir "$demo_dir/data" --rhaf-config "$demo_dir/rhaf.yaml"
```

For a Linux deployment with rootful Docker, follow the [container image build instructions](containers-and-releases.md#build-and-run-the-container-image).

Replace `<arch>` with the architecture in the tag shown in the build output.
Give the image runtime user (UID 1001, GID 0) write access to the data directory.
Mount the component and settings read-only.

```bash
sudo chown 1001:0 "$demo_dir/data"
docker run --rm \
  -p 127.0.0.1:8080:8080 -p 127.0.0.1:8081:8081 \
  --mount "type=bind,src=$demo_dir/components,dst=/opt/rhaf/components,readonly" \
  --mount "type=bind,src=$demo_dir/rhaf.yaml,dst=/etc/rhaf-portal/rhaf.yaml,readonly" \
  --mount "type=bind,src=$demo_dir/data,dst=/var/lib/rhaf-portal" \
  'localhost/rhaf-portal-core:dev-<arch>' \
  --management-listen 0.0.0.0:8080 --mcp-listen 0.0.0.0:8081 \
  --data-dir /var/lib/rhaf-portal --rhaf-config /etc/rhaf-portal/rhaf.yaml
```

If SELinux blocks access to these dedicated example mounts, use Docker's
`-v host_path:container_path:ro,Z` form for the component and settings.
Use `-v host_path:container_path:Z` for the writable data directory.

### Register the forward and handlers

Open a second terminal in the repository root. Register a forward with the
namespace base `example`. Replace the forward address with the address of your
MCP server as seen by Core. For Docker, use an address reachable from the
container. Core creates the concrete namespaces `example-all` and
`example-progressive`. Create the virtual namespace `example` with both as
members.

The following commands use the local management listener of an isolated
instance. See [Security](operations.md#security) for management access.

```bash
management=http://127.0.0.1:8080
curl --fail-with-body "$management/api/rhaf/v1/forwards" \
  -H 'Content-Type: application/json' \
  -d '{"name":"example-source","namespaceBase":"example","address":"https://mcp.example.com/mcp"}'
curl --fail-with-body "$management/api/v1/namespaces" \
  -H 'Content-Type: application/json' \
  -d '{"name":"example","members":["example-all","example-progressive"]}'
```

Generate the definitions. Set `component` to the absolute path as seen by
the running Core process. For Docker, set it to
`/opt/rhaf/components/rhaf_progressive.wasm`.

```bash
demo_dir="$PWD/progressive-demo"
component="$demo_dir/components/rhaf_progressive.wasm"
cargo run --locked -- --rhaf-config "$demo_dir/rhaf.yaml" progressive-bindings \
  --base example --component "$component" > "$demo_dir/handlers.json"
```

Apply the array.

```bash
curl --fail-with-body -X PUT "$management/api/v1/tool-handlers" \
  -H 'Content-Type: application/json' --data-binary "@$demo_dir/handlers.json"
```

`PUT` replaces the full handler configuration. On a shared instance, follow
these steps to keep existing bindings.

1. Get the current array from the `data` field of `GET /api/v1/tool-handlers`.
2. Include the definitions you want to keep in the replacement array.
3. Include all other managed bindings in the replacement array.

If replacement fails, Core keeps the previous bindings. Core records the
registration ID as the owner of each managed binding. Forward discovery updates
the capabilities that the forward owns. It preserves the generated bindings.

To remove a binding, send `DELETE /api/v1/tool-handlers/{namespace}/{name}`.
Before deleting a managed registration, remove its handler bindings and
delete the virtual namespace that references the pair.
Core returns HTTP 409 if you try to delete a namespace or make it virtual
while a handler owns a tool there or grants access to it. Remove or replace
the dependent handler first.

Core saves active definitions in `tool-handlers.json` in the data directory.
Keep the portable component files at their registered paths across restarts.
Core compiles the files again during startup. Startup fails if a saved
definition or component cannot load. For independently administered namespaces,
configure `tool_handlers` in the bootstrap YAML to seed the initial handler
configuration. Core saves the namespace registry before it activates the seed.
If activation fails, correct the seed or component and start Core again.
Once the handler snapshot exists, Core restores it on restart. Remove or
replace dependent bindings before changing a concrete namespace to virtual in
the bootstrap YAML.

Point MCP clients to `http://127.0.0.1:8081/virtual-ns/example/mcp`. The virtual
namespace exposes both members, subject to their configured policies. `search`
reads its own definition to get the same maximum as its input schema.

The host allows a handler to access a namespace only when both the handler's
grants and the MCP request scope include it. A request to the concrete
progressive endpoint has scope only for `example-progressive`. Use the virtual
endpoint with both namespaces as members so the handler can access tools in
`example-all`. See [tracking issue #20](https://github.com/rhaf-ai/rhaf-portal-core/issues/20)
for related work.

<!-- When issue #20 closes, verify the scope description and remove the tracking link. -->

List the tools to check for `example-progressive/search`,
`example-progressive/describe`, and `example-progressive/invoke`. Call
`search` to check the structured response.

```bash
endpoint=http://127.0.0.1:8081/virtual-ns/example/mcp
curl --fail-with-body "$endpoint" -H 'Content-Type: application/json' \
  -H 'Accept: application/json, text/event-stream' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}'
curl --fail-with-body "$endpoint" -H 'Content-Type: application/json' \
  -H 'Accept: application/json, text/event-stream' \
  -d '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"example-progressive/search","arguments":{}}}'
```

Target calls use the same validation, governance, audit, and credential broker
as direct MCP calls. The guest receives typed arguments and MCP results.
Credentials stay in the host. Wanaku limits guest fuel, memory, execution time,
concurrent execution, and nested calls. See the [Wanaku handler contract](https://github.com/wanaku-ai/wanaku/blob/986a171823bf9106bb1273974d91f170fce6c622/docs/extend/wasm-tool-handlers.md).
