# API contracts

The `rhaf-api` crate defines the RHAF lifecycle and product catalog contracts.
It uses Wanaku's `utoipa` pattern: Rust types derive `ToSchema`, and
`utoipa::path` declarations define the operations. The management wrapper
serves the schema and routes management requests.

See the [glossary](glossary.md) for Core terminology.

The management listener serves the RHAF schema at
`/api/rhaf/v1/openapi.json`. The upstream schema stays at `/openapi.json`.
Unknown RHAF paths return 404. Unsupported methods on reserved RHAF paths return
405 with an `Allow` header. Management responses use `Cache-Control: no-store`.

## Generate the schema

Build the workspace:

```bash
cargo build --workspace --locked
```

The contract crate build script generates `openapi.json` in Cargo's `OUT_DIR`.
The library exposes those bytes as `rhaf_api::OPENAPI_JSON`. The build script and
the exporter use the same Rust types and path declarations. Generation does not
start Core or contact an upstream server.

Update the committed snapshot after a contract change:

```bash
cargo openapi crates/rhaf-api/openapi.json
```

Check the snapshot without changing it:

```bash
cargo openapi --check crates/rhaf-api/openapi.json
```

PR and branch CI run the drift check. A mismatch fails the check. Both workflows
upload the checked snapshot as an artifact with the source commit in its name.
Consumers without Rust can use
[`crates/rhaf-api/openapi.json`](../crates/rhaf-api/openapi.json) from a specific
Core commit or tag. The schema version follows the workspace package version.

Use the same Core revision for operator, UI, and mock-server development.

## Lifecycle behavior

Create uses `POST /api/rhaf/v1/forwards`. Explicit replacement uses
`PUT /api/rhaf/v1/forwards/{name}`. List, read, and delete use the same collection
and item paths. The schema defines status codes for each operation. Response
examples cover creation, failed-registration cleanup, pending and completed
deletion, invalid requests, missing registrations, and catalog states.

Requests contain desired configuration. The name and namespace base are
immutable. Core derives `<base>-all` and `<base>-progressive` from the base.
Runtime state, derived namespace names, and internal lifecycle labels are not
request fields. Credential bindings contain configured binding identifiers.
They do not contain secret values.

Encode the forward name as one URL path segment when you use an item route.
Use a namespace base of 1 to 51 lowercase ASCII letters, digits, or hyphens.
Start and end the base with a letter or digit.

Responses use a `data`/`error` envelope. Successful responses contain data and a
null error. Error responses contain null data and a safe error string.
Availability can be true, false, or null. Null means that availability has not
been determined. Lifecycle state and availability are separate fields.

Create returns 201 after Wanaku persists the forward and both namespace
reservations. If discovery fails for a valid new forward, Core keeps the
registration active with availability set to false. A duplicate create returns
409. A successful replacement returns 200 after persistence and keeps the
registration identity. Failed replacement discovery returns 502 and preserves
the previous registration.

Lifecycle reads return managed reservations. A namespace-only reservation has
an empty address and null availability.
An existing namespace conflicts with a new reservation even when the namespace
is empty.

Deletion returns 202 while cleanup is pending and 200 after durable completion.
A registration stays in `deleting` state until cleanup persistence is
acknowledged. The `deleted` state means durable completion. Before that
acknowledgment, neither GET nor list reports `deleted` or absence.
A 404 response means confirmed absence. If persistence fails or times out, the
API does not confirm that deletion is complete. Core retains the reserved base
until cleanup persistence is acknowledged.

If unrelated records or references prevent namespace removal, deletion stays
pending. Configured credential binding definitions remain in place.

Repeat DELETE to resume cleanup or confirm completion after a storage error.

### Registration identity decision

The public API exposes a read-only opaque `registrationId`. It stays stable
through replacement and changes after deletion followed by recreation.
It is not a configuration revision, authorization token, or conditional-write
precondition.

Consumers must not parse `registrationId` or read internal labels to obtain
an identity.

The maintainer approved this decision on 2026-11-19 for the identity contract
required by issues #3 and #8. Operators and other consumers can use this identity
to distinguish replacement from deletion followed by recreation.

## Product catalog

`GET /api/rhaf/v1/catalog` returns HTTP 200 with `data` and a null `error`.
The `data` object contains `status`, `products`, and `message`.
Core loads the configured catalog at startup.

| Status | Products | Message |
| --- | --- | --- |
| `loaded` | The configured product list | `null` |
| `absent` | Empty | `null` |
| `invalid` | Empty | A diagnostic without file contents or credentials |

Core returns `absent` if the catalog path is unset or the file is missing.
A read error or an invalid entry makes the complete catalog `invalid`.
Catalog reads do not register products, probe links, or report product
availability.

## Raw Wanaku management APIs

The UI uses the raw forward routes `/api/v1/forwards` and
`/api/v1/forwards/{name}`.

Keep the upstream schema separate from the RHAF schema when consuming the raw
APIs. Use the Wanaku revision pinned in [`Cargo.toml`](../Cargo.toml). At that
revision, see `server/src/openapi.rs` for the schema source and
`ui/admin/openapi.json` for the consumer snapshot.

The upstream specification also describes operations that Core can restrict or
disable. It does not establish permission to bypass the RHAF lifecycle for
managed records. Core protects reservation metadata on the raw forward and
namespace routes. Bootstrap also preserves reserved ownership metadata.
Core returns 409 for raw writes that affect an RHAF-managed namespace,
including tool, resource, and prompt mutations. Reads and writes to unmanaged
namespaces continue to use Wanaku. The tool-handler collection update replaces
the complete binding set, so it conflicts if the update would change managed
bindings.

During deletion, use raw DELETE to remove a blocking non-WASM tool, resource,
or prompt with no forward owner.

## Implementation requirements

Core must enforce schema constraints before it changes state. Core must
validate string patterns, URL rules, and catalog ID uniqueness in addition to
Serde deserialization.

Core must reserve the forward name and both derived namespaces before
discovery. To let Core detect the reservation before publication and retain it
during cleanup, Wanaku must persist ownership and lifecycle state as internal
namespace labels. Wanaku must record the same forward name, base, and
registration identity on both namespaces. Wanaku must include that base and
identity on the forward when it publishes the discovery result.

Core must check ownership again before reconnect publishes a discovery result.
Wanaku must confirm that the registration and its bindings remain current
through discovery before publishing the result.

Core must persist the deletion marker before it removes the forward and its
discovered capabilities. Core must remove the conventional namespace last.
