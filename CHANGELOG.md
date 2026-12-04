# Munarium Matrix — release notes

## 1.5.0 — unreleased, the standalone repository

Matrix and its three clients move from `iokaio/munarium` (`matrix/` and
`clients/matrix-*`) to their own repository, `iokaio/munarium-matrix`, and the
service, container image, Helm app version and clients share version 1.5.0
to align with Munarium Server 1.5.0. Matrix 1.1 through 1.4 were never released.

- **Client wire compatibility.** The 1.5 clients support the REST operations
  they expose on Matrix 1.5 and 1.0. Matrix 1.5 adds document-source REST
  operations, asset types and refusal behavior. See the
  [client compatibility notes](clients/README.md#compatibility).
- Add an [Azure Cosmos DB for NoSQL source adapter](docs/adapters/cosmos.md) for
  snapshot and watermark materialization with `adapter: cosmos`. It reports read
  coverage and cannot detect deletions or execute Matrix query contracts.
- Add a [DynamoDB Mode A adapter](docs/adapters/dynamodb.md) for paginated
  table scans with a typed projection in the commercial, GovCloud (US), and
  China partitions. Set `connection.fips` to select a supported FIPS endpoint.
  Timestamp watermarks use `connection.watermarkLookbackSeconds` (300 seconds
  by default). Other watermark types require the explicit
  `connection.allowMaxObservedWatermark: true` opt-in. Watermark filtering
  still scans the full table. Deletion detection requires comparing full scans.
  The asset grammar now accepts `dynamodb` as a source adapter kind.
- Add the [Confluence Cloud document source](docs/adapters/confluence.md) for
  pages, blog posts and attachments in one space, with Markdown export,
  visible read-grant tracking and periodic deletion reconciliation. It retires
  prior uploads for verified invalid items, supersedes active enumeration
  passes, and records export provenance.
- Register Confluence Cloud document sources in the service. OAuth grants
  use encrypted PostgreSQL storage and serialized refresh across replicas.
  Live validation — **To be validated**.
- Add a read-only [Dropbox document source](docs/adapters/dropbox.md) for
  personal and Business namespaces, with cursor-based changes, revision-checked
  content and visible sharing grants. Dropbox is registered in 1.5.
  Live validation — **To be validated**.
- Add the SharePoint Online and OneDrive document-source crate for Microsoft
  Graph v1.0. It supports drive delta, deletion and resynchronization, visible
  sharing grants, and version-verified file downloads. Local tests use a Graph
  HTTP fake. SharePoint and OneDrive ship unregistered in 1.5 pending live
  validation. Live validation — **To be validated**.
- Every document-source connector still awaits validation against a live vendor service.
- Add the document-source interface, asset and sync worker for binary
  documents, with Matrix REST and CLI operations for sync, pass reset and
  operator denials. Document sync uses class-specific Server ingest targets
  and records source deletions and ACL removals for operator denial in Server.
  See [document sources](docs/adapters/document-sources.md).
- Bind ACL-free document sources to a Server class with `sourceClass`. On the
  first committed sync page after a class change, Matrix queues denials for
  earlier uploads of that source under a different class. ACL-capable sources
  require a non-empty `aclMapping`.
- Add `KnownDocumentLookup::lookup_path` and `has_present_descendants` so
  connectors can handle path-only file and folder deletions.
- Add `KnownDocumentLookup::visited_in_active_pass` so connectors can
  detect scope changes that invalidate a committed visit in the active
  enumeration pass.
- Persist bounded provenance for derived documents and expose it through
  the Matrix management status API. Reject secret-shaped fields and cap each
  serialized provenance record at 8 KiB.
- Add `DocumentSyncPage` and `DocumentSource::list_sync_page`. An incomplete
  terminal pass closes without inferring deletions. A sync run can supersede
  one previously active pass using `superseding` and its pass ID.
- Add `DocumentSyncPage::retiring_skip` so a verified, present item that
  cannot be ingested can queue an operator denial for its prior upload.
- Add `HttpError`, `send_with_status` and `send_without_token_with_status`
  to expose the source HTTP status. Shared 429 retries honor
  `X-RateLimit-Reset` or `RateLimit` intervals when `Retry-After` is absent,
  and accept connector fallbacks through `with_throttle_delay`. Retry waits
  add bounded jitter, and `MAX_RETRY_AFTER` caps reported delays.
- Unreleased migration 0009 changed in place for the document path index and
  provenance storage.
  Recreate disposable developer databases that applied an earlier 0009
  because the migration checksum changed.
- Add the `invalid_asset` refusal code. The published cross-repository
  contract under `contract/` keeps its existing version.
- Update rustls to 0.23.45 and refresh third-party notices.
- Use `ring` for SQL Server TLS and reject AWS-LC in both musl release
  dependency graphs. The SQL Server adapter now offers TLS 1.3 alongside TLS 1.2.
  Negotiation depends on the server and TDS protocol in use.
- The release image size gate was removed by maintainer decision. The image
  builds both static binaries with Cargo's standard release profile.
- Add the document-source connector library for Azure Blob Storage, Amazon S3
  and Google Cloud Storage. It lists a configured prefix and pins original
  bytes by ETag or GCS generation. Matrix tracks observed keys and detects
  deletions after a completed pass. Each prefix has one configured
  authorization class. All three are registered in 1.5 and use the Server
  target selected by `spec.sourceClass`. Live validation — **To be validated**.
- Add the Box document source crate for v1.5 with version-pinned reads and
  folder, ACL and deletion reconciliation. It requests retirement of prior
  uploads for verified files rejected as invalid and limits each folder to
  one restart per reconciliation pass. Box ships unregistered in 1.5 pending
  live validation. Live validation — **To be validated**.
  See [Box setup and coverage](docs/adapters/box.md).
- Add the Google Drive document-source crate for My Drive folder trees and
  shared drives. It reads per-file grants, reports removals from the Drive
  change feed, verifies binary downloads and exports Google Docs, Sheets and
  Slides to Office formats with version checks and persisted export
  provenance. Matrix reconciles omissions after a completed Drive baseline
  or recovery pass. Both scope types run periodic reconciliation at a fixed
  24-hour interval in the default connector configuration. Google Drive ships
  unregistered in 1.5 pending live validation. Live validation — **To be validated**.
- The workspace, the Helm chart (`0.3.0`, app `1.5.0`) and the client
  packages name this repository. The Server's vendored copy of the contract,
  `server/contract/matrix/` in `iokaio/munarium`, is unchanged; a future
  contract version is re-vendored there from a published cut.
- Local validation receipts use this repository's own copy of the shared
  receipt runner (`tools/validation.ps1`) and are written under
  `scratch/validation/`. The contract drift check against the Server's
  vendored copy runs when a Server checkout is at hand and is otherwise
  recorded as not requested.
- The image builds for `linux/amd64` and `linux/arm64`, both compiled on the
  builder's CPU with the Munarium Server's cross-compilation recipe
  (tonistiigi/xx), verified static, labelled with source, revision and version,
  and carrying `LICENSE`, `NOTICE` and `THIRD_PARTY_NOTICES.md` under
  `/usr/share/licenses/munarium-matrix/`.
- The compose `server-source` profile builds the Server from a sibling
  `iokaio/munarium` checkout (`../munarium/server`, or `MUNARIUM_SERVER_SOURCE`).

### Accepted limitations

- `contract/README.md` still describes the single-repository layout. It is part
  of the published contract bundle, so it changes with the next contract cut,
  never by a hand edit.

## 1.0.0

The first public release.

**What 1.0 commits to.** The wire contract, the asset grammar, the refusal
registry and the adapter interface, all under semantic versioning. It does not
claim every planned capability is finished. The list below is that gap, stated
rather than implied.

### Accepted limitations

- **Core ships four adapters**: `postgres`, `mysql`, `sqlserver` and
  `landing`. The analytics-platform adapters — Databricks, Snowflake,
  BigQuery, Cube and dbt — are **Munarium Matrix Enterprise**, a separate
  proprietary distribution, and their crates are not in this repository.
- **The asset grammar does not change between editions.** A core build still
  *accepts* a DataSource naming one of those adapters, and refuses it at
  execution by name with `adapter_not_available`, rather than failing to parse
  it. That is deliberate: the grammar is one contract, and a refusal that says
  which product serves the asset is more useful than a parse error.
- **Out-of-tree adapters register through `adapters::AdapterRegistry`.** The
  `AdapterFactory` trait is the public seam; there is no patch point inside
  `runtime::open_adapter`.
- **The conformance registry describes this repository.** 86 scenarios across
  six tiers — offline, postgres, grpc, http, mysql and sqlserver — every one of
  which this tree can build and run, on compose or on every push. Scenario
  names for adapters that are not here are not listed: a registry that
  advertises coverage the tree cannot execute is the failure mode the suite
  exists to prevent.
- **The Helm chart's image repository is required and empty by default.**
  Rendering fails until you supply an image repository. Build the image from
  this repository and make it available to your cluster.

### Verification

`cargo clippy --workspace --all-features --all-targets -- -D warnings` and
`cargo test --workspace --all-features` are both green, and both run in CI.
`scripts/boundaries.py` enforces the adapter inventory, the no-server-crate
rule, the rustls-only rule and the additive-migration rule.
