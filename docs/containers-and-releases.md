# Containers and releases

## Build and run the container image

Install the container requirements in [Prerequisites](prerequisites.md).

The multi-stage `Containerfile` uses Red Hat UBI 10.1 to build the binary and
UBI 10.1 Minimal to run it as a non-root user. The image includes the OpenSSL
runtime libraries and starts the embedded runtime.

The build adds the native architecture suffix (`-x86_64` or `-aarch64`) to the tag.
Replace `<arch>` in the run commands with the architecture shown in the build output.

The build uses Docker when `docker version` succeeds. Otherwise, it uses Podman.
Use the tool shown in the build output to run the image.

Build the image:

```bash
cargo build-image --tag localhost/rhaf-portal-core:dev
```

If the build uses Docker, run:

```bash
docker run --rm 'localhost/rhaf-portal-core:dev-<arch>' --version
```

If the build uses Podman, run:

```bash
podman run --rm 'localhost/rhaf-portal-core:dev-<arch>' --version
```

Mount a writable data directory to retain state. The image runs as UID 1001
and GID 0. The mount must permit writes by the effective container user.
On SELinux hosts, use `:Z` on a private bind mount to label it for the
container.

Set the MCP listener address to `0.0.0.0:8081` inside the container when you
publish the MCP port.
See [Security](operations.md#security) before you publish the management port.

## Publish a multi-architecture image

See [Prerequisites](prerequisites.md) for the manifest publication tools.

To publish a multi-architecture image, run the first command on both Linux x86_64
and ARM64 hosts. Then run the second command once. Manifest publication requires
Podman and registry authentication.

```bash
cargo build-image --push --tag REGISTRY/GROUP/rhaf-portal-core:TAG
cargo build-image-manifest --tag REGISTRY/GROUP/rhaf-portal-core:TAG
```
