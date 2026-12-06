# Run the Docker image

Part of the [agent documentation](README.md). Describes Matrix 1.5.1.

## Image

| Fact | Value | Source |
|---|---|---|
| Repository | `docker.io/iokaio/munarium-matrix` | [image release guide](../ops/image-release.md) |
| Current version tag | `1.5.1` | Docker Hub, observed 2026-12-06 |
| Other tags | `1.5` and `latest` (both pointed at 1.5.1 on 2026-12-06), `1.5.0`, and `sha-<full commit>` per release | Docker Hub; [image release guide](../ops/image-release.md#rehearse-and-publish) |
| Platforms | `linux/amd64`, `linux/arm64` | `Dockerfile` |
| Base | Distroless static, user `nonroot`. No shell, no `curl`. | `Dockerfile` |
| Binaries | `/munarium-matrix` (entrypoint) and `/mxctl` | `Dockerfile` |
| Exposed ports | 8180, 9190, 50151 | `Dockerfile` |
| Licences | `/usr/share/licenses/munarium-matrix/` | `Dockerfile` |

Pin `1.5.1` or a digest in anything you build; `latest` moves. To verify the
signature, follow [Verify an image signature](../ops/image-release.md#verify-an-image-signature).

## What it needs

1. **PostgreSQL**, with a login role that owns a schema named `matrix`. Matrix
   applies its own migrations into that schema at startup. The role is designed
   to have no write access to `public`. Nothing else is created for you.
2. **`MUNARIUM_MATRIX_DATABASE_URL`**. Startup fails without it.
3. **Tokens**: `MUNARIUM_MATRIX_STATIC_TOKENS`, unless authentication is
   disabled for development.
4. **Optional: a Munarium Server** to seal evidence into. Without one Matrix
   starts, manages assets and validates; an execute that must seal is refused.

## Minimal Compose example

This file was run against `iokaio/munarium-matrix:1.5.1` on 2026-12-06: the
service started, migrated, and answered `/healthz`, `/readyz`, `/version`, an
authenticated `GET /v1/datasources` and an MCP `tools/list`. Replace every
`change-me` value. Ports are bound to loopback on purpose.

`compose.yaml`:

```yaml
services:
  matrix-db:
    image: postgres:16
    environment:
      POSTGRES_USER: postgres
      POSTGRES_PASSWORD: change-me-admin
      POSTGRES_DB: matrix
    volumes:
      - matrix-db:/var/lib/postgresql/data
      - ./matrix-init.sql:/docker-entrypoint-initdb.d/01-matrix.sql:ro
    healthcheck:
      test: ["CMD-SHELL", "pg_isready -U postgres -d matrix"]
      interval: 3s
      timeout: 3s
      retries: 20

  munarium-matrix:
    image: docker.io/iokaio/munarium-matrix:1.5.1
    depends_on:
      matrix-db:
        condition: service_healthy
    environment:
      MUNARIUM_MATRIX_ROLE: all
      MUNARIUM_MATRIX_DATABASE_URL: postgres://matrix_owner:change-me-owner@matrix-db:5432/matrix
      MUNARIUM_MATRIX_AUTH_MODE: static
      MUNARIUM_MATRIX_STATIC_TOKENS: "change-me-rw:tenant-default:rw,change-me-mgmt:tenant-default:mgmt"
    ports:
      - "127.0.0.1:8180:8180"   # REST, /mcp, /admin
      - "127.0.0.1:50151:50151" # gRPC (h2c)
      - "127.0.0.1:9190:9190"   # ops: /healthz, /readyz, /metrics

volumes:
  matrix-db:
```

`matrix-init.sql`, beside it. PostgreSQL runs it only when the data volume is
empty:

```sql
-- Matrix runs as matrix_owner, which owns schema matrix and cannot write to public.
CREATE ROLE matrix_owner LOGIN PASSWORD 'change-me-owner';
CREATE SCHEMA IF NOT EXISTS matrix AUTHORIZATION matrix_owner;
REVOKE ALL ON SCHEMA public FROM PUBLIC;
REVOKE ALL ON SCHEMA public FROM matrix_owner;
GRANT USAGE ON SCHEMA public TO matrix_owner;
```

The same role and schema statements open `fixtures/t0/sql/01-roles-and-schema.sql`,
which the repository's own `docker-compose.yml` mounts.

Start it and check it:

```sh
docker compose up -d
curl -fsS http://127.0.0.1:8180/healthz     # {"ok":true}
curl -fsS http://127.0.0.1:8180/version     # version, role, contract_version, server_compatibility
export MUNARIUM_MATRIX_TOKEN=change-me-rw   # the rw token from MUNARIUM_MATRIX_STATIC_TOKENS
curl -fsS -H "authorization: Bearer $MUNARIUM_MATRIX_TOKEN" http://127.0.0.1:8180/v1/datasources
docker compose exec -e MUNARIUM_MATRIX_TOKEN="$MUNARIUM_MATRIX_TOKEN" munarium-matrix /mxctl version
```

With no Server configured, `/version` reports `"server_compatibility":"unknown"`.

## Ports

| Port | Plane | Notes |
|---|---|---|
| 8180 | REST, `/mcp`, `/admin`, `/openapi.json`, `/docs` | `MUNARIUM_MATRIX_HTTP_ADDR` |
| 50151 | gRPC `matrix.v1.MatrixQuery`, health and reflection | Plain h2c; terminate TLS at an ingress. `MUNARIUM_MATRIX_GRPC_ADDR`. |
| 9190 | Ops: `/healthz`, `/readyz`, `/metrics` (Prometheus text) | `MUNARIUM_MATRIX_OPS_ADDR` |

The ports differ from Munarium Server's 8080, 50051 and 9090 so both run on one
host. Source: [README.md](../../README.md#ports).

## Health checks

- `GET /healthz`: liveness, unauthenticated, on 8180 and 9190.
- `GET /readyz`: readiness; 503 while draining.
- The image has no shell or HTTP client, so a Compose `healthcheck` using
  `CMD-SHELL`, `curl` or `wget` inside the container cannot work. Probe from
  outside: an orchestrator HTTP probe, or the host.
- gRPC health is `grpc.health.v1.Health` on 50151.

Source: [REST reference](../api/rest.md#meta--every-role), `src/munarium-matrix-server/src/ops.rs`.

## Volumes

The container keeps no state on disk; all state is in PostgreSQL. Mount a volume
only for:

- a read-only export directory for filesystem `landing` sources, named by
  `MUNARIUM_MATRIX_FILE_ROOT` ([mode A guide](../guides/mode-a-materialize.md#materializing-a-filesystem-export));
- files that `file:` secret references or `MUNARIUM_MATRIX_STATIC_TOKEN_FILE` read.

## Authentication

- Every route except the meta routes takes `authorization: Bearer <token>`.
- `MUNARIUM_MATRIX_STATIC_TOKENS` is a comma-separated list of
  `token:tenant:role`. Roles: `ro` reads, `rw` applies assets and executes,
  `mgmt` reads the journal, signs in to `/admin` and manages document denials.
- `MUNARIUM_MATRIX_AUTH_MODE=disabled` makes every caller `rw` and `mgmt` on
  `tenant-default`. Development only.
- The tokens `mxdev` and `mxmgmt` in the repository's `docker-compose.yml` are
  development values. Do not reuse them.

Source: `src/munarium-matrix-server/src/config.rs`, [REST reference](../api/rest.md#shape).

## Environment variables

All configuration is environment variables prefixed `MUNARIUM_MATRIX_`. A blank
value counts as unset. A bad value stops startup with exit code 2 before any
port is bound. Defaults are from `src/munarium-matrix-server/src/config.rs`.

| Variable | Default | Meaning |
|---|---|---|
| `MUNARIUM_MATRIX_ROLE` | `all` | `control`, `query`, `sync`, `reconcile` or `all`. |
| `MUNARIUM_MATRIX_DATABASE_URL` | none; required | PostgreSQL URL for the role that owns schema `matrix`. |
| `MUNARIUM_MATRIX_DB_MAX_CONNS` | `10` | Pool size per process. Minimum 2 for `sync`, 3 for `all`. |
| `MUNARIUM_MATRIX_HTTP_ADDR` | `0.0.0.0:8180` | REST listener. |
| `MUNARIUM_MATRIX_OPS_ADDR` | `0.0.0.0:9190` | Ops listener. |
| `MUNARIUM_MATRIX_GRPC_ADDR` | `0.0.0.0:50151` | gRPC listener; `disabled` turns it off. |
| `MUNARIUM_MATRIX_AUTH_MODE` | `static` | `static` or `disabled`. |
| `MUNARIUM_MATRIX_STATIC_TOKENS` | none; required for `static` | `token:tenant:role,...` with role `rw`, `ro` or `mgmt`. |
| `MUNARIUM_MATRIX_STATIC_TOKEN_FILE` | none | A file holding the same list; read when `STATIC_TOKENS` is unset. |
| `MUNARIUM_MATRIX_SERVER_URL` | none | Munarium Server base URL. Unset: the version check is skipped and sealing is unavailable. |
| `MUNARIUM_MATRIX_SERVER_TOKEN_REF` | none | A reference to the Server token, resolved at call time. |
| `MUNARIUM_MATRIX_TARGET_SERVER_VERSION` | `1.5.1` | The Server version this build targets. A different major stops startup. |
| `MUNARIUM_MATRIX_SECRET_<NAME>` | none | The value a bare credential reference resolves to: `credentialRef: matrix-crm` reads `MUNARIUM_MATRIX_SECRET_MATRIX_CRM`. |
| `MUNARIUM_MATRIX_FILE_ROOT` | none | Root mount for filesystem `landing` manifests and export files. |
| `MUNARIUM_MATRIX_ADMIN` | `enabled` | `disabled` removes every `/admin` route. |
| `MUNARIUM_MATRIX_MAX_CONCURRENCY` | `64` | Per-role concurrency ceiling. |
| `MUNARIUM_MATRIX_EGRESS_DEFAULT_DENY` | `true` | DataSource egress is denied unless allowed; only the literal `false` turns it off. |
| `MUNARIUM_MATRIX_PROMOTION_MIN_IDENTITY_PRECISION` | `0.95` | Mode C promotion gate. |
| `MUNARIUM_MATRIX_PROMOTION_MIN_VALUE_CONFORMANCE` | `0.99` | Mode C promotion gate. |
| `MUNARIUM_MATRIX_LOG` | `info` | Log filter. Read in `src/munarium-matrix-server/src/lib.rs`. |
| `MUNARIUM_MATRIX_LOG_FORMAT` | `plain` | `plain` or `json`. |
| `MUNARIUM_MATRIX_INSTANCE_ID` | random `matrix-<uuid>` | Instance name in logs. |

Secret references take three forms: `env:NAME` reads an environment variable,
`file:PATH` reads a file, and a bare name reads `MUNARIUM_MATRIX_SECRET_<NAME>`
with the name upper-cased and hyphens turned into underscores. Connector-specific
variables and required egress hosts are in each
[adapter page](../adapters/build-matrix.md).

## Adding a Munarium Server

To seal evidence, point Matrix at a Server and give it a Server token scoped to
the same tenant Matrix's callers use:

```yaml
    environment:
      MUNARIUM_MATRIX_SERVER_URL: http://munarium-server:8080
      MUNARIUM_MATRIX_SERVER_TOKEN_REF: env:MATRIX_SEAL_TOKEN
      MATRIX_SEAL_TOKEN: change-me-server-rw-token
```

Matrix 1.5.1 targets Server 1.5.1 and reports `exact` for a Server 1.5.x peer.
The repository's `docker-compose.yml` shows a complete pairing under its
`server` and `server-source` profiles. See [integration](integration.md).

## Other ways to run it

- **Split roles**: one container per role with the same image and database; see
  the `roles` profile in `docker-compose.yml`.
- **Kubernetes**: the [Helm chart](../../deploy/helm/munarium-matrix/README.md).
  It does not create the database, role or schema.
- **From source**: `docker compose up -d --build` in a checkout builds the image
  and adds fixture databases ([README.md](../../README.md#quickstart)).
