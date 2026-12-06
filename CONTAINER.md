<!-- SPDX-License-Identifier: Apache-2.0 -->
# Munarium Matrix container

`docker.io/iokaio/munarium-matrix` is the image of **Munarium Matrix**, the
read-only structured-evidence service for
[Munarium Server](https://github.com/iokaio/munarium/tree/v1.5.1/server). The
source, contract and documentation are in
[iokaio/munarium-matrix](https://github.com/iokaio/munarium-matrix). Every link
on this page is absolute and pinned, because Docker Hub cannot resolve relative
links.

- [What Matrix is](#what-matrix-is)
- [How Matrix maximizes Munarium Server](#how-matrix-maximizes-munarium-server)
- [Image tags](#image-tags)
- [Quick start](#quick-start)
- [Required configuration](#required-configuration)
- [Ports, roles and the image](#ports-roles-and-the-image)
- [Verify the signature](#verify-the-signature)
- [Published image: 1.5.1](#published-image-151)
- [Pair it with Lens](#pair-it-with-lens)
- [Documentation](#documentation)
- [License](#license)

## What Matrix is

Matrix connects the systems and files an organization already has to Munarium
Server, which stays the governance authority. It is a separately deployed Rust
service with three modes:

| Mode | What it does |
|---|---|
| **A, materialize** | Renders each source record as a deterministic Markdown document, and syncs files from document stores, then uploads them to Server through bulk ingest with a sealed count and coverage record. |
| **B, query** | Runs a pre-declared, parameter-bound query and seals the exact typed result as evidence that an answer can cite. |
| **C, reconcile** | Compares source values with document-derived claims. It files findings in shadow, and writes claims only after a recorded promotion decision. Rollback is supersession, never deletion. |

Matrix is read-only. It never issues DDL or DML against a source, never talks to
a model provider and never writes a Server table. It refuses what it cannot do
with a typed error, such as `adapter_not_available`, instead of guessing.

Sources in this image:

- **Structured:** landing exports (CSV or JSONL with a manifest), PostgreSQL,
  MySQL, SQL Server, Azure Cosmos DB for NoSQL and DynamoDB.
- **Document connectors registered:** Dropbox, Confluence Cloud, Azure Blob
  Storage, Amazon S3 and Google Cloud Storage.
- **Not available:** Box, Google Drive, SharePoint and OneDrive ship as
  libraries but are not registered, so the service refuses them with
  `adapter_not_available`. Databricks, BigQuery, Snowflake, Cube and dbt belong
  to Munarium Matrix Enterprise, a separate proprietary product, and are refused
  the same way.

Live-vendor validation of the document connectors, and live Cosmos DB and
DynamoDB testing, are still pending. See the
[adapter support matrix](https://github.com/iokaio/munarium-matrix/blob/ce998c732d68b9ed9d7b2df8dfbfc9f08304699e/docs/adapters/build-matrix.md).

## How Matrix maximizes Munarium Server

Server answers from governed collections and keeps history. Matrix is how your
sources get there as **materialized, citable, reproducible evidence** instead of
live, ad hoc reads:

- **Reproducible.** Identical input produces identical documents. An unchanged
  source uploads nothing.
- **Citable.** An answer names its source paths, content hashes and index
  version. Matrix evidence is cited by an evidence id with a
  `logical_result_hash` (same answer?) and an `artifact_hash` (same bytes?).
- **Point in time, through Server.** Matrix updates a document in place. Server's
  immutable index versions, effective-dated publications (`effective_on`),
  ledger `as_of_seq` reads and sealed evidence keep the history, so you can ask
  what you knew on an earlier date.
- **Governed.** Each source declares authorization classes with an access level
  and compartments. A source that cannot be classified is refused. Matrix
  preserves classification and provenance, not each source's per-document ACL.
- **Better retrieval with Lens.** Once Matrix documents are in Server,
  [Munarium Lens](#pair-it-with-lens) embeddings and reranking improve search
  over them.

The guide
[Getting the most from Munarium Server with Matrix](https://github.com/iokaio/munarium-matrix/blob/ce998c732d68b9ed9d7b2df8dfbfc9f08304699e/docs/guides/maximizing-munarium.md)
has ten use cases, a step-by-step how-to, five diagrams, advice on what to
materialize and the limitations. The repository README's
[Why Matrix](https://github.com/iokaio/munarium-matrix/blob/ce998c732d68b9ed9d7b2df8dfbfc9f08304699e/README.md#why-matrix)
and [Use cases](https://github.com/iokaio/munarium-matrix/blob/ce998c732d68b9ed9d7b2df8dfbfc9f08304699e/README.md#use-cases)
sections summarize them.

## Image tags

| Tag | Meaning |
|---|---|
| `1.5.1` | The exact release. Prefer it, or its digest, in production. |
| `1.5` | The newest `1.5.x` patch release. |
| `latest` | The newest release, when the maintainer moves it. |

Each tag is a multi-architecture index for `linux/amd64` and `linux/arm64`. The
image is a static binary on a distroless `nonroot` base. Matrix 1.5.1 targets
Munarium Server 1.5.1 by default, and the wire contract is version `0.1.0`.
Tags other than the release tag are conveniences. Pin by digest when you need
an exact image.

## Quick start

Matrix needs a PostgreSQL database of its own. It does not create the database,
the schema or the role. Create a database with schema `matrix`, owned by the
role `matrix_owner`, which is denied `public`. The repository's
[roles and schema SQL](https://github.com/iokaio/munarium-matrix/blob/ce998c732d68b9ed9d7b2df8dfbfc9f08304699e/fixtures/t0/sql/01-roles-and-schema.sql)
shows the posture. Matrix applies its own additive migrations at startup.

Run Matrix with development credentials. Replace the host and passwords:

```sh
docker run -d --name munarium-matrix \
  -p 127.0.0.1:8180:8180 -p 127.0.0.1:9190:9190 \
  -e MUNARIUM_MATRIX_ROLE=all \
  -e MUNARIUM_MATRIX_DATABASE_URL='postgres://matrix_owner:<password>@<postgres-host>:5432/matrix' \
  -e MUNARIUM_MATRIX_AUTH_MODE=static \
  -e MUNARIUM_MATRIX_STATIC_TOKENS='<rw-token>:tenant-default:rw,<mgmt-token>:tenant-default:mgmt' \
  docker.io/iokaio/munarium-matrix:1.5.1
```

Check it:

```sh
curl -s http://127.0.0.1:8180/healthz
curl -s -H 'Authorization: Bearer <rw-token>' http://127.0.0.1:8180/version
```

`/version` reports `server_compatibility`. Anything but `exact` means an
evidence id minted by Matrix may not resolve in Server. The REST reference is
served at `/docs` and `/openapi.json`.

The image contains `mxctl` beside the service. Run it through the same image:

```sh
docker run --rm --network host \
  -e MUNARIUM_MATRIX_URL=http://127.0.0.1:8180 \
  -e MUNARIUM_MATRIX_TOKEN='<rw-token>' \
  --entrypoint /mxctl docker.io/iokaio/munarium-matrix:1.5.1 version
```

(`--network host` works on Linux hosts. Elsewhere, put both containers on one
Docker network and use the service name.) To apply and run a source, follow the
[user guide](https://github.com/iokaio/munarium-matrix/blob/ce998c732d68b9ed9d7b2df8dfbfc9f08304699e/docs/user-guide.md)
and the guide's
[how-to](https://github.com/iokaio/munarium-matrix/blob/ce998c732d68b9ed9d7b2df8dfbfc9f08304699e/docs/guides/maximizing-munarium.md#how-to-from-source-to-cited-answer).
The repository's
[compose file](https://github.com/iokaio/munarium-matrix/blob/ce998c732d68b9ed9d7b2df8dfbfc9f08304699e/docker-compose.yml)
shows a complete local stack, including a profile that starts a real Server.

## Required configuration

| Variable | Needed for | Notes |
|---|---|---|
| `MUNARIUM_MATRIX_DATABASE_URL` | Always | Required. Connects as `matrix_owner` to schema `matrix`. Set `MUNARIUM_MATRIX_DB_MAX_CONNS` to at least 2 for `sync` and 3 for `all`. |
| `MUNARIUM_MATRIX_ROLE` | Always | One of `control`, `query`, `sync`, `reconcile` or `all`. One process runs one role. |
| `MUNARIUM_MATRIX_AUTH_MODE` | Always | `static` (default) or `disabled`. `static` needs `MUNARIUM_MATRIX_STATIC_TOKENS` or `MUNARIUM_MATRIX_STATIC_TOKEN_FILE`, as `token:tenant:role,...` with roles such as `rw` and `mgmt`. Replace every demo token. |
| `MUNARIUM_MATRIX_SERVER_URL` | Sealing, document sync and Mode A upload | The Munarium Server base URL. Left unset, an execute refuses `source_unavailable` and names this variable. |
| `MUNARIUM_MATRIX_SERVER_TOKEN_REF` | With the Server URL | A reference to a Server token scoped to Matrix's tenant, for example `env:NAME`. Matrix's Server token needs the `findings` and `evidence` scopes. Document sync and Mode A uploads use each class's own ingest credential. |
| `MUNARIUM_MATRIX_TARGET_SERVER_VERSION` | Compatibility check | Defaults to `1.5.1`. A different major refuses startup. A newer Server minor is `minor_drift` and an older one is `minor_behind`. |
| `MUNARIUM_MATRIX_SECRET_<NAME>` | Source credentials | A source's `credentialRef: <name>` reads this variable. Prefer your orchestrator's secret mounts. |
| `MUNARIUM_MATRIX_FILE_ROOT` | `landing` exports | The mounted directory holding each export's `manifest.json` and data. |
| `MUNARIUM_MATRIX_LOG`, `MUNARIUM_MATRIX_LOG_FORMAT` | Optional | Log level and format. |
| `MUNARIUM_MATRIX_ADMIN` | Optional | `enabled` or `disabled`, for the `/admin` operator console on the control role. |

Egress is an allow list declared in each source asset (`egress.allowHosts`).
The compose file's tokens and passwords are development conveniences confined
to loopback and the compose network. Do not carry them to production. Do not
print environment dumps or tokens in logs.

For Kubernetes, the
[Helm chart](https://github.com/iokaio/munarium-matrix/blob/ce998c732d68b9ed9d7b2df8dfbfc9f08304699e/deploy/helm/munarium-matrix/README.md)
deploys one Deployment and Service per role and reads the database URL from an
existing Secret.

## Ports, roles and the image

| Port | Purpose |
|---|---|
| `8180` | REST, `/docs` and `/openapi.json` |
| `9190` | Operations and metrics |
| `50151` | gRPC data plane (query role) |

The container runs as the distroless `nonroot` user, and the entrypoint is
`/munarium-matrix`. Licenses and third-party notices are at
`/usr/share/licenses/munarium-matrix/`. Back up the Matrix database before an
upgrade. See the
[upgrade guide](https://github.com/iokaio/munarium-matrix/blob/ce998c732d68b9ed9d7b2df8dfbfc9f08304699e/docs/ops/upgrade-1.5.md).

## Verify the signature

Release images are signed with cosign keyless signing from the repository's
protected release workflow. Resolve a tag to its digest, then verify that digest
instead of the tag:

```sh
docker buildx imagetools inspect docker.io/iokaio/munarium-matrix:1.5.1
```

```sh
cosign verify \
  --certificate-identity 'https://github.com/iokaio/munarium-matrix/.github/workflows/matrix-release.yml@refs/heads/main' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  'docker.io/iokaio/munarium-matrix@sha256:8387a0fb6be06a8beb62fb8a9817edb0fb32e7a10e0ee4d041f29d800dfcb1ba'
```

The identity applies to images released from this repository, from 1.5.1.
Matrix 1.5.0 was signed by the earlier release workflow of another repository,
and its identity is in the
[image release guide](https://github.com/iokaio/munarium-matrix/blob/ce998c732d68b9ed9d7b2df8dfbfc9f08304699e/docs/ops/image-release.md#verify-an-image-signature),
which also describes how images are built, audited and published.

## Published image: 1.5.1

| | |
|---|---|
| Tags | `1.5.1`, `1.5`, `latest` |
| Index digest | `sha256:8387a0fb6be06a8beb62fb8a9817edb0fb32e7a10e0ee4d041f29d800dfcb1ba` |
| Platforms | `linux/amd64`, `linux/arm64` |
| Wire contract | `0.1.0` |
| Default Server target | `1.5.1` |

Pin the digest where you need an immutable reference:

```sh
docker pull docker.io/iokaio/munarium-matrix@sha256:8387a0fb6be06a8beb62fb8a9817edb0fb32e7a10e0ee4d041f29d800dfcb1ba
```

## Pair it with Lens

[Munarium Lens](https://github.com/iokaio/munarium-lens/blob/v1.5.2/README.md)
serves embeddings and reranking that Munarium Server uses to retrieve from the
documents Matrix delivers. Matrix itself never calls a model provider, so Lens
changes retrieval, not the documents or their citations.

Lens is distributed **only as images on Docker Hub**, at
`docker.io/iokaio/munarium-lens`, in two variants: the CPU image (for example
`1.5.2`) and the CUDA image (`1.5.2-cuda`). There are no GitHub releases, no
release archives and no GHCR images. Pull the image and verify its signature
the way this page does for Matrix, using the signing identity in Lens's own
documentation. See the
[Lens serving guide](https://github.com/iokaio/munarium-lens/blob/v1.5.2/docs/ops/serving.md).
Its `v1.5.2` pages can still mention other distribution channels from before
this change. Treat Docker Hub as authoritative.

| Capability | Munarium Server |
|---|---|
| Reranking | 1.5.1 and later |
| 768-dimension embeddings | **1.5.2 or later**, which is not yet tagged |

Server 1.5.1 accepts embeddings at exactly 1,024 dimensions only. See the
[Server inference guide](https://github.com/iokaio/munarium/blob/v1.5.1/server/docs/guides/inference-endpoints.md).
Lens production qualification is pending.

## Documentation

- [Guide: getting the most from Munarium Server](https://github.com/iokaio/munarium-matrix/blob/ce998c732d68b9ed9d7b2df8dfbfc9f08304699e/docs/guides/maximizing-munarium.md)
- [README](https://github.com/iokaio/munarium-matrix/blob/ce998c732d68b9ed9d7b2df8dfbfc9f08304699e/README.md)
  and [documentation index](https://github.com/iokaio/munarium-matrix/blob/ce998c732d68b9ed9d7b2df8dfbfc9f08304699e/docs/README.md)
- [Refusal registry](https://github.com/iokaio/munarium-matrix/blob/ce998c732d68b9ed9d7b2df8dfbfc9f08304699e/docs/errors.md)
- [Document sources](https://github.com/iokaio/munarium-matrix/blob/ce998c732d68b9ed9d7b2df8dfbfc9f08304699e/docs/adapters/document-sources.md)
- [Wire contract](https://github.com/iokaio/munarium-matrix/blob/ce998c732d68b9ed9d7b2df8dfbfc9f08304699e/contract/README.md)
- [Release notes](https://github.com/iokaio/munarium-matrix/blob/ce998c732d68b9ed9d7b2df8dfbfc9f08304699e/CHANGELOG.md)
- [Support](https://github.com/iokaio/munarium-matrix/blob/ce998c732d68b9ed9d7b2df8dfbfc9f08304699e/SUPPORT.md)
  and [security policy](https://github.com/iokaio/munarium-matrix/blob/ce998c732d68b9ed9d7b2df8dfbfc9f08304699e/SECURITY.md)
- [Munarium Server](https://github.com/iokaio/munarium/tree/v1.5.1/server)

## License

Apache-2.0. The image includes the license, `NOTICE` and third-party notices.
The adapters for Databricks, BigQuery, Snowflake, Cube and dbt are Munarium
Matrix Enterprise, a separate proprietary product, and are not in this image.
