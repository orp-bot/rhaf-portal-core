# Registration identity

The maintainer approved this decision on 2026-11-19.

## Context

Operators and other API consumers need to distinguish replacement of an
existing registration from deletion followed by recreation. This identity
contract is required by [issue #3](https://github.com/rhaf-ai/rhaf-portal-core/issues/3)
and [issue #8](https://github.com/rhaf-ai/rhaf-portal-core/issues/8).

## Decision

Expose a read-only, opaque `registrationId` in the public API. Keep the same
ID through replacement and assign a new ID after deletion and recreation.

## Consequences

Consumers can compare IDs to distinguish replacement from deletion followed by
recreation. Consumers must not parse the ID or read internal labels to obtain
an identity. The ID has no role in configuration revision tracking,
authorization, or conditional writes.
