# Munarium Matrix history

This page records where the code and documentation stand and how they got
there. It is written from public sources only: this repository's Git history,
tags, merged pull requests, changelogs and documents, and the public package
registries. Dates are UTC. Statements that the sources do not settle are marked
**Uncertain**.

Last updated 6 December 2026, at `main` commit `db9eb6a`.

## Current state

### What Matrix is

Munarium Matrix is the structured-evidence plane of Munarium: a separately
deployed, read-only Rust service that registers data sources, materializes
governed record collections from them, executes pre-declared query contracts,
seals the typed evidence an answer used into Munarium Server, and produces typed
observations the Server reconciles. See the
[architecture](concepts/architecture.md).

### Components

| Component | Location | Role |
|---|---|---|
| Kernel | `src/munarium-matrix-core` | Evidence identity (`canon@1`), refusals, the SQL and semantic compilers. No runtime or driver dependency. |
| Types | `src/munarium-matrix-types` | The asset grammar, contract data types and validators. |
| Adapter interface | `src/munarium-matrix-adapter` | The public `SourceAdapter` seam that every adapter implements. |
| Adapters | `src/munarium-matrix-adapter-landing`, `-postgres`, `-mysql`, `-sqlserver` | The adapter crates in this repository. Version 1.5.0 added Cosmos DB and DynamoDB sources and the document connectors; the [support matrix](adapters/build-matrix.md) lists what each can do. |
| Server client | `src/munarium-matrix-server-client` | A thin REST client for Munarium Server, with a mock. |
| Store | `src/munarium-matrix-store` | PostgreSQL persistence in schema `matrix`; ten additive migrations. |
| Workers | `src/munarium-matrix-workers` | The sync (mode A), query (mode B) and reconcile (mode C) roles. |
| Service | `src/munarium-matrix-server` | The `munarium-matrix` binary: REST, gRPC, MCP, the operator console and the ops listener. |
| Rust client and CLI | `src/munarium-matrix-client`, `src/munarium-matrix-cli` | The Rust client and `mxctl`. |
| Wire contract | `contract/` | JSON Schemas and examples shared with the Server; contract version `0.1.0`. |
| Conformance | `conformance/` | The scenario registry; [SCENARIOS.md](../conformance/SCENARIOS.md) is generated from it. |
| Clients | `clients/python`, `clients/dotnet`, `clients/java` | REST clients for Python, .NET and Java. |
| Deployment | `Dockerfile`, `docker-compose.yml`, `deploy/helm/munarium-matrix` | The container image, the development stack and the Helm chart (chart `0.3.1`). |

### Documentation layout

The layout after the December 2026 reorganization. The [index](README.md)
describes every document; the [move map](reorg-map.md) records what moved.

| Path | Contents |
|---|---|
| `docs/README.md` | The index, with reading paths by role. |
| `docs/getting-started/` | The user guide. |
| `docs/guides/` | The three mode guides, the operator console guide and the technical guide. |
| `docs/concepts/` | The architecture. |
| `docs/api/`, `docs/adapters/`, `docs/errors.md` | Reference: the API surfaces, the adapters and connectors, and the refusal registry. |
| `docs/ops/` | Operations and release: runbooks, the upgrade guide and the image release guide. |
| `docs/security/` | The operator console threat model. |
| `docs/design/` | Design records. |
| `docs/ai/` | Pages written for AI agents, also indexed by the root `llms.txt`. |
| `docs/HISTORY.md`, `docs/reorg-map.md` | This page and the move map. |

### Release channels and current versions

One version number names the service, its image, the Helm chart's `appVersion`
and the three clients. The checked-in version is **1.5.1**.

| Channel | Name | Latest | Observed |
|---|---|---|---|
| Container image | `docker.io/iokaio/munarium-matrix` | `1.5.1` (also tagged `1.5` and `latest`); `1.5.0` is also published | Docker Hub, 2026-12-06 |
| Python client | `munarium-matrix` on PyPI | 1.5.1 | PyPI, 2026-12-06 |
| .NET client | `Ioka.Munarium.Matrix.Client` on NuGet | 1.5.1 | NuGet, 2026-12-06 |
| Java client | `io.ioka.munarium:munarium-matrix-client` on Maven Central | 1.5.1 | Maven Central, 2026-12-06 |
| Helm chart | `deploy/helm/munarium-matrix` in this repository | chart `0.3.1`, app `1.5.1` | `Chart.yaml`. **Uncertain:** whether the chart is published outside this repository. |
| Wire contract | `contract/`, vendored by the Server | `0.1.0` | `contract/VERSION` |

Images are published by the manual
[`matrix-release` workflow](../.github/workflows/matrix-release.yml), described
in the [image release guide](ops/image-release.md). Client packages are
published from `iokaio/munarium-clients-publish`, from `matrix-clients-v<version>`
tags in this repository.

Two things are worth knowing when reading the other documents:

- `CHANGELOG.md`, the root README and the client READMEs still describe 1.5.1 as
  unreleased or "prepared for release". The registries listed 1.5.1 on
  2026-12-06, so those statements predate the publication.
- This repository has no GitHub Releases and no service version tags. The only
  tags are the two client tags below.

Work towards 1.5.2 is in progress on unmerged branches. It is not released and
is not described here.

## Chronology

### Before this repository (to September 2026)

Matrix was developed inside `iokaio/munarium`, beside Munarium Server.

- **Matrix 1.0.0, the first public release.** It committed to the wire
  contract, the asset grammar, the refusal registry and the adapter interface
  under semantic versioning, with four adapters (`postgres`, `mysql`,
  `sqlserver`, `landing`) and 86 conformance scenarios across six tiers. The
  analytics-platform adapters were excluded as Munarium Matrix Enterprise. See
  [CHANGELOG.md](../CHANGELOG.md#100). **Uncertain:** the release date of the
  1.0.0 service is not recorded in this repository.
- **Client 1.0.0, 15 September 2026.** The Python, .NET and Java clients were
  first published to PyPI, NuGet and Maven Central from `iokaio/munarium`
  ([clients/CHANGELOG.md](../clients/CHANGELOG.md)).
- **Client 1.1.1.** All Munarium client packages moved to 1.1.1 together with no
  API change. The clients changelog recorded 1.1.1 on PyPI and NuGet and 1.0.0
  on Maven Central at the time; Maven Central listed a 1.1.1 on 2026-12-06.
  **Uncertain:** when the Java 1.1.1 was published.
- **Matrix 1.1 to 1.4 were never released** ([clients/README.md](../clients/README.md#compatibility)).

### The move to a standalone repository (28–29 September 2026)

- **[#1](https://github.com/iokaio/munarium-matrix/pull/1) Import prior Matrix
  work** (commit `7cc0a68`, merged 28 September). Imported the pre-release tree,
  350 files.
- **[#2](https://github.com/iokaio/munarium-matrix/pull/2) Move Matrix and its
  clients from munarium; prepare 1.2.0** (commit `2203173`, merged 29 September).
  Brought the released source, the clients, the workflows and the tooling from
  `iokaio/munarium`. Where the two trees differed, the released source won, which
  removed the pre-release Enterprise adapter arms from this repository. Version
  1.2.0 was prepared here but never released.
- **[#3](https://github.com/iokaio/munarium-matrix/pull/3) Document Matrix
  platform role and contributor guidance** (commit `643863f`, merged
  29 September). Described Matrix as the governed-read component of the Munarium
  Governance Platform, with three planned integrations that are not current
  capabilities, and added `AGENTS.md` and `CLAUDE.md`.

### ClearView isolation (4 December 2026)

- **[#4](https://github.com/iokaio/munarium-matrix/pull/4) Prepare Matrix
  isolation for Server ClearView** (commit `f8d61b6`). Added the Server consumer
  profile (`contract/server-consumer-v1.json`) and its publisher checks, so the
  Server could switch from vendored Matrix sources to a Matrix-owned export while
  the original `0.1.0` wire cut stayed byte-for-byte reproducible. See
  [contract publication](contract-publication.md) and the
  [transfer inventory](design/clearview-transfer.md).
- **[#5](https://github.com/iokaio/munarium-matrix/pull/5) Raise the pull request
  size review trigger to 5000 lines** (commit `0cc2812`). Guidance only.

### Matrix 1.5.0 (5 December 2026)

- **[#9](https://github.com/iokaio/munarium-matrix/pull/9) Matrix 1.5.0** (commit
  `67074b7`, merged 5 December). The first release from this repository, aligned
  with Munarium Server 1.5.0. It added:
  - Mode A materialization from [Azure Cosmos DB for NoSQL](adapters/cosmos.md)
    and [DynamoDB](adapters/dynamodb.md);
  - [document sources](adapters/document-sources.md) with a shared sync worker,
    operator denials and nine connectors, five of them registered (Dropbox,
    Confluence Cloud, Azure Blob Storage, Amazon S3, Google Cloud Storage) and
    four shipped as unregistered libraries (Box, Google Drive, SharePoint Online,
    OneDrive);
  - eight REST operations for document sources and denials;
  - additive migrations 0008 to 0010;
  - the move to Rust 1.100.1, and the removal of AWS-LC from both shipping
    dependency graphs.

  The changelog lists the limitations, chiefly that the new cloud integrations
  await validation against the vendors' services. See
  [CHANGELOG.md](../CHANGELOG.md#150--the-standalone-repository) and the
  [upgrade guide](ops/upgrade-1.5.md).
- **Tag `matrix-clients-v1.5.0`** on commit `67074b7`. The 1.5.0 clients reached
  PyPI on 5 December.
- **Image `1.5.0`** reached Docker Hub on 5 December. It was signed by the legacy
  `iokaio/munarium-int` release workflow, as the
  [image release guide](ops/image-release.md#verify-an-image-signature) records.
- Earlier pull requests
  [#6](https://github.com/iokaio/munarium-matrix/pull/6),
  [#7](https://github.com/iokaio/munarium-matrix/pull/7) and
  [#8](https://github.com/iokaio/munarium-matrix/pull/8) were closed without
  merging. **Uncertain:** the history does not say whether #9 carried all of
  their content, although its changelog includes the dependency updates that #7
  proposed.

### Self-published releases and Matrix 1.5.1 (5–6 December 2026)

- **[#10](https://github.com/iokaio/munarium-matrix/pull/10) Release Matrix from
  its own protected workflow; prepare 1.5.1** (commit `e91002f`, merged
  5 December). Moved image release into this repository as a manual workflow
  that builds and certifies both architectures on native runners and publishes
  only from a protected environment. Version 1.5.1 is a maintenance release with
  no API change; the default Server lockstep target became 1.5.1.
- **Tag `matrix-clients-v1.5.1`** on commit `e91002f`. The 1.5.1 clients reached
  PyPI on 5 December.
- **Release rehearsal**, 5 December:
  [workflow run 47546039482](https://github.com/iokaio/munarium-matrix/actions/runs/47546039482)
  at `e91002f` built, certified and collected evidence without publishing.
- **[#11](https://github.com/iokaio/munarium-matrix/pull/11) Log in to Docker Hub
  with the protected environment token** (commit `7f7c7be`, merged 6 December).
- **Image `1.5.1` published**, 6 December:
  [workflow run 47587809262](https://github.com/iokaio/munarium-matrix/actions/runs/47587809262)
  at `7f7c7be` pushed and signed the image and verified it on both
  architectures. It is the first image signed by this repository's workflow
  identity.
- **[#12](https://github.com/iokaio/munarium-matrix/pull/12) Retry release
  signature verification while Docker Hub indexes the referrer** (commit
  `db9eb6a`, merged 6 December). The first publish attempt failed at signature
  verification seconds after signing, before the registry listed the signature;
  a rerun succeeded. The change adds a bounded retry for that case only.

### Documentation reorganization (December 2026)

Three documents moved into new `getting-started`, `concepts` and `design`
sections; this page, a rewritten [index](README.md), the [move map](reorg-map.md)
and the [agent pages](ai/README.md) were added. No document was reworded.

## How to extend this page

Add an entry when a release ships or a significant effort merges. Cite the pull
request, the merge commit and any tag, link the documents that describe the
change, and update the tables under [Current state](#current-state). Keep
unreleased work out of the release tables.
