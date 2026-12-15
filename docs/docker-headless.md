# Run Trusticanum headless in Docker

Trusticanum serves an HTTPS API at **https://127.0.0.1:18443** by default. By default there is no web page. The [team browser client](#optional-browser-access) is opt-in. The CLI, desktop and MCP launcher run outside the container. This configuration is for clients on the Docker host; it does not mount repositories, home directories or the Docker socket.

For routine team access without repeated invitation codes, see [OIDC sign-in and the administration console](accounts.md#docker-compose). The [identity overlay](../deploy/docker/compose.oidc.yaml), [site overlay](../deploy/docker/compose.web.yaml) and [independent backup overlay](../deploy/docker/compose.backup.yaml) are separate. See [account upgrade precautions](accounts.md#upgrade-and-recovery) before changing an existing volume.

## Build and start

On a Linux host, use a local Docker Engine (28+) and Docker Compose with `--wait` and `!reset` support. Run the Bash examples from the root of the source tree. To build the Linux CLI, install Rust, a C/C++ toolchain, CMake, Clang and libclang. No desktop or separate model installation is required.

```bash
host=$(rustc -vV | sed -n 's/^host: //p')
cargo build --locked --release --target "$host" --target-dir target --bin trusticanum
tc="$PWD/target/$host/release/trusticanum"
```

Use a CLI built for the Docker host's architecture with a glibc ABI compatible with the Ubuntu base in the [Dockerfile](../deploy/docker/Dockerfile). Alternatively, verify a trusted Linux release against its published checksum and set `tc` to the absolute path of that executable.

Use the same Compose project, workspace name, port and network mode for every command in one deployment. The default project is `trusticanum`, with volume `trusticanum_data`. If running a second instance, set a different `TRUSTICANUM_DOCKER_PROJECT` and `TRUSTICANUM_PORT` first. `TRUSTICANUM_WORKSPACE` sets the name on first start; changing it does not rename existing data.

```bash
# Pin the local Unix socket. Adjust this path for a rootless engine.
unset DOCKER_CONTEXT
engine=(docker --host unix:///var/run/docker.sock)
dc=("${engine[@]}" compose --env-file /dev/null -p "${TRUSTICANUM_DOCKER_PROJECT:-trusticanum}"
    -f "$PWD/deploy/docker/compose.yaml")
build_network=default

# Only if bridge networking is unavailable on this Linux host:
# dc+=(-f "$PWD/deploy/docker/compose.host.yaml")
# build_network=host

(
    set -e
    image=$("${dc[@]}" config --images)
    test "$("$tc" --version)" = "trusticanum ${image##*:}"
    context=$(mktemp -d)
    trap 'rm -f -- "$context"/{trusticanum,trusticanum.sha256,Dockerfile,entrypoint.sh,BGE-small-LICENSE,BGE-small-NOTICE.md}; rmdir -- "$context"' EXIT
    install -m 755 -- "$tc" "$context/trusticanum"
    cp -- deploy/docker/{Dockerfile,entrypoint.sh} models/{BGE-small-LICENSE,BGE-small-NOTICE.md} "$context/"
    (cd -- "$context"; sha256sum -- trusticanum > trusticanum.sha256)
    "${engine[@]}" build --network "$build_network" --tag "$image" "$context"
) && "${dc[@]}" up --detach --no-build --wait --wait-timeout 60 server
"${dc[@]}" exec -T server trusticanum server status
```

Docker builds from the temporary directory, **not the source tree**, downloading the pinned Ubuntu base and installing OpenSSL. The loopback port belongs to the host; the default [Compose configuration](../deploy/docker/compose.yaml) forwards it to the container's separate network namespace. The Linux [host networking override](../deploy/docker/compose.host.yaml) instead shares the host's network namespace and binds the process directly to loopback. Prefer the default for better isolation.

## Optional browser access

This example enables guest invitations only. For persistent sign-in, follow the [account setup](accounts.md#docker-compose) instead.

The default configuration needs no web assets. To give a colleague access to **explicitly shared project records**, prepare the [three-file site](shared-projects.md#5-desktop-and-optional-web-client) of the same version. Verify its checksums and ensure the unprivileged container user can read the files. Do not mount the desktop bundle or a working tree. Set the directory before starting the service and keep the same Compose files on subsequent operations:

```bash
export TRUSTICANUM_WEB_DIR=/absolute/path/to/verified/site
dc+=(-f "$PWD/deploy/docker/compose.web.yaml")
"${dc[@]}" up --detach --no-build --wait --wait-timeout 60 server
"${dc[@]}" exec -T server trusticanum server team-invite \
  --project "$project" --member reviewer --device browser --channel browser
```

Open the exact origin `https://127.0.0.1:18443/` (or the configured port), with the service's CA trusted in the browser. The Docker preset is for an isolated, trusted local host, **not** a public deployment. [Cookies are not isolated by port](https://www.rfc-editor.org/rfc/rfc6265#section-8.5). Do not use loopback browser mode alongside other HTTPS services on the same host name that you do not trust. Use a dedicated hostname with matching HTTPS credentials and exact `--web-origin` for a network deployment. Never send a team member a personal pairing code.

## Connect a reader

Use an unused client profile for this workspace. The following Bash example extracts the public CA from your own server and pipes a single-use code into the client. Do not run that pipe with shell tracing or log the code.

```bash
export TRUSTICANUM_JOURNAL="$HOME/.local/state/trusticanum/docker-reader/journal"
export TRUSTICANUM_LIBRARY="$HOME/.local/share/trusticanum/docker-reader/library"
port=${TRUSTICANUM_PORT:-18443}
workspace=${TRUSTICANUM_WORKSPACE:-Trusticanum}
(
    set -e -o pipefail
    ca_dir=$(mktemp -d)
    trap 'rm -f -- "$ca_dir/ca.pem"; rmdir -- "$ca_dir"' EXIT
    "${dc[@]}" exec -T server cat /var/lib/trusticanum/state/ca.pem > "$ca_dir/ca.pem"
    "${dc[@]}" exec -T server trusticanum server pair --read-only |
        python3 -c 'import json,sys; print(json.load(sys.stdin)["code"])' |
        "$tc" connect "https://127.0.0.1:$port" --ca "$ca_dir/ca.pem" \
            --workspace "$workspace" --code-stdin --browse-only
)
"$tc" recall projects --remote
```

Pair once. The profile keeps the trust and device grant; browse-only does not download the library, start full sync or approve capture. Pick a project returned by `recall projects`, then launch `"$tc" recall mcp --remote --project PROJECT_ID` in the same profile to restrict the agent to that project. An empty project list is normal on a newly initialized workspace. On desktop, use **Browse workspace** or **Ctrl+K → Workspace** from the paired profile. See [evidence reading and agent scope](recall.md).

To write, use a different unused profile. Remove `--read-only` from the server command and use `--manual` instead of `--browse-only` on the client to defer automatic delivery. Approve capture separately and [review library publications](workspace-recovery.md#review-a-library-before-sending-it) before sharing documents.

## Operate and upgrade

```bash
"${dc[@]}" ps server
"${dc[@]}" exec -T server trusticanum server status
"${dc[@]}" exec -T server trusticanum server devices
"${dc[@]}" logs --tail 60 server
"${dc[@]}" stop server    # keep data
"${dc[@]}" start server
```

The server uses a non-root identity, read-only root filesystem and no Linux capabilities. The health check verifies a TLS handshake. For an end-to-end check, run a paired command such as `"$tc" recall projects --remote`.

Upgrade by verifying a backup, building the new version expected by the updated Compose file, and rerunning `up --detach --no-build --wait` with the **same project and volume**. Verify workspace and server identity in `server status`, then query from an existing paired profile. The CA and server keypair survive container replacement. Before the leaf expires, plan to provision a new certificate and distribute the new trust; there is no automatic rotation. Check expiry with `"${dc[@]}" exec -T server openssl x509 -in /var/lib/trusticanum/state/server.pem -noout -dates`.

## Export a backup

A named volume survives container replacement, not loss of the host. Do not use `down -v` on it. Export points to private storage on another failure domain and verify them there. The in-volume staging area is **not** a separate backup; it uses additional disk and is not pruned automatically.

```bash
(
    set -e -o pipefail
    dest=/absolute/path/to/private/backup-storage   # existing, separate storage
    test -d "$dest"
    "${dc[@]}" exec -T server install -d -m 0700 /var/lib/trusticanum/points
    point=$("${dc[@]}" exec -T server trusticanum server backup --to /var/lib/trusticanum/points |
        python3 -c 'import json,sys; print(json.load(sys.stdin)["id"])')
    [[ $point =~ ^[0-9a-f]{64}$ ]]
    test ! -e "$dest/$point" && test ! -L "$dest/$point" || exit 1
    "${dc[@]}" cp "server:/var/lib/trusticanum/points/$point" "$dest/"
    "$tc" server verify "$dest/$point" --expect "$point" --details
)
```

Keep the directory name and compare the verified ID with a separately retained receipt. Treat points as sensitive: they contain committed evidence and published libraries, not TLS keys or device grants. [Restore to a new server path and pair again](workspace-recovery.md#restore-after-losing-the-server); never let two copies of the workspace accept writes.
