# Getting the most from Munarium Server with Matrix

Matrix turns the systems and files an organization already has into
**structured, citable evidence** that Munarium Server can govern, index,
version and answer from. This guide explains what that buys you, which
situations it fits, how to run it step by step, and where the limits are.

All data in the examples is fictional. Every capability claim links to the code
or document that backs it. What this guide could not verify is listed under
[Limitations and open questions](#limitations-and-open-questions).

- [What Matrix is](#what-matrix-is)
- [Why materialize documents](#why-materialize-documents)
- [How Matrix output reaches Server](#how-matrix-output-reaches-server)
- [What "point in time" means end to end](#what-point-in-time-means-end-to-end)
- [Governance: tenants, access levels, compartments, audit](#governance-tenants-access-levels-compartments-audit)
- [Use cases](#use-cases)
- [How to: from source to cited answer](#how-to-from-source-to-cited-answer)
- [Lens: better retrieval over Matrix documents](#lens-better-retrieval-over-matrix-documents)
- [Choosing what to materialize](#choosing-what-to-materialize)
- [Limitations and open questions](#limitations-and-open-questions)

## What Matrix is

Matrix is a separately deployed, **read-only** Rust service. It never issues
DDL or DML against a source, never talks to a model provider and never writes a
Server table ([architecture](../architecture.md)). It does three jobs:

| Mode | What Matrix does | Output | Guide |
|---|---|---|---|
| **A, materialize** | Reads rows from a source and renders each record as a Markdown document. Separately, a `DocumentSource` syncs binary files from a file store. | Documents uploaded through bulk ingest; record sync seals count and coverage evidence, while document sync reports journal counters | [Mode A](mode-a-materialize.md), [document sources](../adapters/document-sources.md) |
| **B, query** | Runs a pre-declared, parameter-bound `QueryContract`, `DataView` or `MetricView` and seals the exact typed result. | Sealed evidence in Server, cited by an evidence id | [Mode B](mode-b-query.md) |
| **C, reconcile** | Compares source values with document-derived claims through a `ClaimMapping`. In shadow it files findings only. | Findings, and after a human promotion decision, claims. Rollback is supersession | [Mode C](mode-c-reconcile.md) |

Sources and connectors in this repository:

| Kind | Available | Not available |
|---|---|---|
| Structured adapters | `landing` (CSV and JSONL exports with a manifest), `postgres`, `mysql`, `sqlserver`, `cosmos`, `dynamodb` ([support matrix](../adapters/build-matrix.md)) | `databricks`, `bigquery`, `snowflake`, `cube` and `dbt` are Munarium Matrix Enterprise. A core build refuses them with `adapter_not_available` |
| Document connectors | `dropbox`, `confluence`, `azblob`, `s3`, `gcs`: the five registered by [`DocumentConnectorRegistry::builtins()`](../../src/munarium-matrix-server/src/document_sources.rs) | `box`, `gdrive`, `sharepoint` and `onedrive` ship as libraries but are **not registered**. The stock service answers their syncs with `adapter_not_available` ([registration](../adapters/document-sources.md#registration-in-15)). Vendor-service validation of every connector is still "To be validated" |

The wire contract between Matrix and Server lives in [contract/](../../contract/README.md)
(version `0.1.0`, published by `contract/publish.py`, vendored by the Server).
It defines the evidence manifest and block, observation batches, refusals and
the `canon@1` canonicalization.

**Architecture overview.** Sources flow through Matrix's adapters and connectors into rendered documents and sealed evidence, cross the versioned wire contract into Server's ledger and indexes, and from there reach Lens-assisted retrieval and the clients, agents and runbooks that cite the result.

```mermaid
flowchart LR
  subgraph SRC["Sources"]
    DB["Postgres, MySQL, SQL Server,<br/>Cosmos, DynamoDB"]
    EXP["Landing exports<br/>CSV or JSONL plus manifest"]
    FILES["Dropbox, Confluence,<br/>S3, Azure Blob, GCS"]
  end
  subgraph MX["Munarium Matrix - read-only"]
    AD["Source adapters<br/>and document connectors"]
    MA["Mode A<br/>record to Markdown document"]
    DS["DocumentSource<br/>binary sync"]
    MB["Mode B<br/>sealed typed evidence"]
    MC["Mode C<br/>findings and claim proposals"]
  end
  WIRE["Versioned wire contract<br/>and Server HTTP API"]
  subgraph SRV["Munarium Server - governance authority"]
    ING["Bulk ingest<br/>sources by path"]
    COL["Collections and<br/>immutable index versions"]
    LED["Append-only ledger<br/>claims, findings"]
    EV["Sealed evidence"]
  end
  LENS["Munarium Lens<br/>embeddings and reranking"]
  OUT["Clients, agents, runbooks<br/>cited answers"]
  DB --> AD
  EXP --> AD
  FILES --> DS
  AD --> MA
  AD --> MB
  AD --> MC
  MA --> WIRE
  DS --> WIRE
  MB --> WIRE
  MC --> WIRE
  WIRE --> ING
  WIRE --> EV
  WIRE --> LED
  ING --> COL
  COL <--> LENS
  COL --> OUT
  EV --> OUT
  LED --> OUT
```

## Why materialize documents

Ad hoc retrieval answers from whatever a source holds at the moment of the
question. Materialization gives Server a **stable, named input** instead.

| Property | What it means in practice | Where it comes from |
|---|---|---|
| **Reproducibility** | Identical input bytes produce identical documents: LF-only, declared field order, one `record-documents@1` rendering. Re-running an unchanged source uploads nothing | [`render.rs`](../../src/munarium-matrix-core/src/render.rs), manifest diff in [`sync.rs`](../../src/munarium-matrix-workers/src/sync.rs) |
| **Citations** | An answer names its source paths, content hashes, index version and ledger watermark. Matrix evidence is cited by an evidence id | Server [architecture](https://github.com/iokaio/munarium/blob/v1.5.1/server/docs/architecture.md), [evidence manifest schema](../../contract/README.md) |
| **Audit** | Every Matrix operation is journaled with redacted parameters. Server keeps an immutable per-user interaction audit and audits evidence access (uid, kind, outcome, never content) | [REST audit](../api/rest.md#audit--mgmt), Server [security posture](https://github.com/iokaio/munarium/blob/v1.5.1/server/docs/security-posture.md) |
| **Stable answers while sources change** | Server serves the active, immutable index version. A changed source does not alter an answer until a new index version is built and activated | Server [architecture](https://github.com/iokaio/munarium/blob/v1.5.1/server/docs/architecture.md) (index versions, section 5.3) |
| **"What did we know on date X?"** | Four Server layers, each with its own scope. See [point in time](#what-point-in-time-means-end-to-end) | Server [REST reference](https://github.com/iokaio/munarium/blob/v1.5.1/server/docs/api/rest.md#point-in-time-reads) |
| **Honest incompleteness** | A result that cannot name its rows cannot be sealed. A partial read is a typed refusal and the checkpoint does not advance. Excluded records are reported, never folded into totals | [errors](../errors.md), [Mode A](mode-a-materialize.md) |

Materialization is not free. It adds a sync to run, storage in Server and a lag
between a source change and the next published document. The
[choosing section](#choosing-what-to-materialize) covers when that trade is
worth it, and when a sealed Mode B query is the better tool.

## How Matrix output reaches Server

1. **Authorization class first.** Each source declares `authorization` classes,
   each with an `accessLevel`, `compartments` and a credential reference. There
   is no default class, and a source that cannot be classified is refused
   ([`classes.rs`](../../src/munarium-matrix-workers/src/classes.rs)).
2. **Render.** Mode A renders one record to
   `<source>/<entity>/<key parts joined by ~>.md`, with percent-encoded keys,
   a `| field | value |` table and metadata (`doctype=record`, `entity`,
   `class`, `render_version`, and `snapshot_marker` when the source has one).
   A document source keeps the vendor's item id, relative path and version.
3. **Upload.** Matrix opens a Server bulk session (`POST /v1/ingest/bulk`) with
   a manifest of filename, sha256 and size, sends only the files Server reports
   as `needed` in chunks of at most 500, then completes the session. Server
   binds each file to a collection through a runbook `filenamePrefix`
   ([Server: loading corpora](https://github.com/iokaio/munarium/blob/v1.5.1/server/docs/guides/loading-corpora.md)).
   **Matrix does not create Server collections.** You bind a collection to the
   Matrix path prefix on the Server side.
4. **Record coverage.** After a nonempty record upload, Matrix seals a count
   and coverage record as evidence (`POST /v1/evidence`) before advancing its
   checkpoint. Record runs report `records_read`, `records_rendered`,
   `records_excluded`, `documents_uploaded` and `documents_skipped`. Document
   sync reports its counters in the journal; it does not seal a count.
5. **Index.** Server stores each file under `sources/<tenant>/<filename>`.
   The same path with the same bytes is an idempotent replay. The same path
   with new bytes is an in-place update and a rebuild is owed. An operator or
   builder requests a build with
   `POST /v1/indexes/{shape_ref}/build` and activates the resulting version with
   `POST /v1/collections/{id}/activate-index`, using Server `rw` credentials.
6. **Identity and provenance.** A document-source upload path is
   `<pathPrefix>/<digest of tenant, asset and item id>/<generation>/<source path>`.
   The item id and source path travel with the upload and Matrix keeps
   provenance in its item state, exported through
   `GET /v1/document-sources/{name}/status` ([REST](../api/rest.md)). Server
   claims written by Mode C carry an `origin` block naming the connector.

**Sequence.** A record sync renders and uploads changed bytes, seals coverage, and an operator builds and activates a Server index before an answer cites it.

```mermaid
sequenceDiagram
  autonumber
  participant S as Source system
  participant M as Matrix sync role
  participant V as Server ingest
  participant E as Server evidence
  participant I as Server index
  participant O as Operator or builder
  participant A as Client or agent
  S->>M: row changed since the checkpoint
  M->>M: drift check, read, render to Markdown
  M->>V: POST /v1/ingest/bulk with manifest
  V-->>M: needed files only
  M->>V: chunks, then complete
  V->>I: same path, new bytes: update owed
  M->>E: POST /v1/evidence count and coverage
  M->>M: advance checkpoint last
  O->>I: POST /v1/indexes/{shape_ref}/build
  O->>I: POST /v1/collections/{id}/activate-index
  A->>I: question
  I-->>A: answer with source paths, hashes, index_version
```

## What "point in time" means end to end

In Matrix 1.5.1, Mode A updates a re-materialized record in place at the same
path ([Mode A](mode-a-materialize.md)). Dated query-result documents are
planned for Matrix 1.5.2. <!-- TODO: Link query-documents.md when it exists. -->
Server keeps history in four separate layers. They answer different questions
and should not be confused.

| Layer | Question it answers | How to read it | Source |
|---|---|---|---|
| **Index version** | "What did the collection contain when this answer was given?" | Every answer carries `index_version`, source ids, paths and content hashes. Old versions are kept per retention policy | Server [architecture](https://github.com/iokaio/munarium/blob/v1.5.1/server/docs/architecture.md) |
| **Governance publication and `effective_on`** | "What was the approved, business-effective version of this document on date X?" | `POST /v1.2/query` with `effective_on`. Publications carry `effective_from` and `effective_until` (start inclusive, end exclusive) and states `approved`, `superseded`, `withdrawn`. Future dates are rejected and earlier dates need historical clearance | Server [collection vocabularies](https://github.com/iokaio/munarium/blob/v1.5.1/server/docs/guides/collection-vocabularies.md) |
| **Ledger `as_of_seq`** | "What facts and claims were accepted at sequence N?" | `?as_of_seq=N` on ledger reads. Corrections are `SupersedeClaim`, never deletion. `as_of_date` on `ComposeContext` is declared but **not implemented** | Server [REST reference](https://github.com/iokaio/munarium/blob/v1.5.1/server/docs/api/rest.md#point-in-time-reads) |
| **Sealed evidence** | "Exactly which rows did this answer use?" | An evidence id resolves to the manifest and block: `logical_result_hash` (same answer?), `artifact_hash` (same bytes?), `snapshot_vector`, completeness and authorization class | [contract](../../contract/README.md), [Mode B](mode-b-query.md) |

Matrix's contribution to each layer:

- **Snapshot identity.** A landing export names its snapshot (`snapshotId` in
  its manifest). Database sources record the engine's snapshot marker, or
  refuse when they cannot pin one. Each document carries `snapshot_marker`
  when one exists, and sealed evidence carries `snapshot_vector`.
- **Revision.** A changed record gets the same path and new bytes. PostgreSQL
  CDC turns an observed delete into a tombstone document at that path, with
  `deleted=true` metadata. MySQL, SQL Server, Cosmos, DynamoDB and landing do
  not detect deletes. Databricks CDF is Enterprise only. See the
  [adapter matrix](../adapters/build-matrix.md) and [Mode A](mode-a-materialize.md).
- **Re-materialization.** Run the sync again. Unchanged documents are skipped,
  and `skipped_existing` plus `stored` must equal the document count.
  If the checkpoint falls behind the source, resnapshot per the
  [runbook](../ops/runbooks.md).
- **Business effective dates are a Server act.** Matrix uploads content.
  Approving it as effective from a date is a Server governance publication
  that an authorized person makes.

**Timeline.** Successive syncs update documents in place, a correction supersedes an earlier claim without deleting it, and each of Server's reads pins the earlier state it asks for.

```mermaid
flowchart LR
  subgraph T1["Jan 1 - sync 1"]
    S1["Docs created<br/>Orchid 12.50, Linden 27.05<br/>index version 1"]
  end
  subgraph T2["Mar 1 - sync 2"]
    S2["Linden updated in place to 28.10<br/>Willow added, effective_on 2026-03-01<br/>index version 2"]
  end
  subgraph T3["Mar 2 - correction"]
    S3["Mode C promoted claim superseded<br/>by a correction, ledger seq grows<br/>history stays"]
  end
  S1 --> S2 --> S3
  Q1(["Read as of Jan 15<br/>effective_on 01-15<br/>or ledger as_of_seq"])
  Q2(["Read today<br/>active index version"])
  Q1 -. "sees publication in effect then" .-> S1
  Q2 -. "sees latest" .-> S3
```

The values in the first two snapshots come from the fictional fixture in
[fixtures/clearview/landing/](../../fixtures/clearview/landing/): `public-v1`
holds two allotments and `public-v2` changes one amount and adds one. The
subsequent correction is purely illustrative. Willow's `effective_on` is
`2026-03-01`.

## Governance: tenants, access levels, compartments, audit

Matrix preserves **classification and provenance**. It does not reproduce a
source's per-document ACL inside Server.

- **Tenant.** Every Matrix asset, run and credential is tenant-scoped, and the
  Server path carries the tenant.
- **Access level and compartments.** A class names `accessLevel` and
  `compartments`. Server's capability token carries `lvl` and `cmp`. A
  collection at level L needs `lvl >= L` and the collection's compartments must
  be a subset of the token's. Matrix uploads each class with its own ingest
  credential and its own `pathPrefix`, so separation is by class and collection
  binding ([document sources](../adapters/document-sources.md#map-source-access-to-server-classes)).
- **Source permissions.** Connectors that report grants (Dropbox, Confluence)
  use an `aclMapping`; Matrix uploads a document only when every grant maps to
  one class. Empty, link-wide, unknown or mixed-class ACLs are skipped.
  Azure Blob, S3 and Google Cloud Storage report no ACLs, so the whole configured
  scope takes one declared `sourceClass`. The bulk request has no
  per-document authorization field, so this is class separation, not a copy of
  each source ACL.
- **Revocation.** A deleted, moved or de-permissioned item queues an operator
  denial. Matrix never performs it; an operator applies `POST /v1/source-retention`
  in Server and then runs `mxctl document-denials acknowledge <id>`.
- **Audit.** Matrix journals operations. Server requires `X-Munarium-Uid` and
  keeps the per-user audit. Evidence reads are audited by uid, kind and outcome.

**Governance flow.** A source's access classification becomes a class, which fixes the credential and path prefix used for upload, which in turn decides which Server collection indexes the document and who can read the cited answer.

```mermaid
flowchart TB
  SRC["Source item<br/>grants or configured scope"]
  MAP["Matrix class<br/>aclMapping or sourceClass<br/>accessLevel + compartments"]
  SKIP{"Every grant maps<br/>to one class?"}
  REF["Skip upload<br/>or refuse the class"]
  CRED["Class ingest credential<br/>and pathPrefix"]
  BIND["Server runbook binds<br/>prefix to a collection<br/>tenant + level + compartments"]
  Q["Reader token<br/>tenant, lvl, cmp, uid"]
  CHECK{"lvl at least collection level<br/>and compartments subset?"}
  ANS["Cited answer<br/>per-user audit entry"]
  DENY["Not visible"]
  REV["Source delete, move or ACL removal<br/>queues operator denial"]
  SRC --> MAP --> SKIP
  SKIP -- no --> REF
  SKIP -- yes --> CRED --> BIND
  Q --> CHECK
  BIND --> CHECK
  CHECK -- yes --> ANS
  CHECK -- no --> DENY
  SRC -.-> REV
  REV -. "operator applies deny in Server" .-> BIND
```

## Use cases

Each case lists the situation, sources, what Matrix produces, how Server uses
it and what you gain. The sources are limited to what this repository supports.
Names, amounts and dates are invented. These are illustrations, not tested
deployments: live-vendor validation of the document connectors and of Cosmos and
DynamoDB is still pending (see the [support matrix](../adapters/build-matrix.md)).

### 1. Policy and handbook corpus with effective dates

- **Situation.** HR publishes the Fernwood leave policy. A revised version takes
  effect on 1 July and employees keep asking about the old rules.
- **Sources.** Confluence space `HR-POLICY` through the `confluence` connector,
  or PDFs in an S3 prefix through `s3`.
- **Matrix produces.** A `DocumentSource` sync uploads each page as Markdown
  (Confluence exports Markdown) or each file as bytes, with item id, version
  and source path kept in provenance.
- **Server uses it.** A collection bound to the policy prefix. The operator
  publishes each version with `effective_from`, and the older one becomes
  `superseded` rather than deleted.
- **You gain.** Answers cite the policy version in effect, and `effective_on`
  answers "what did the policy say on 15 March?" Matrix does not set the
  effective date: that is a Server governance act.

### 2. Incident and postmortem knowledge

- **Situation.** Postmortems live in a wiki and the incident register in
  PostgreSQL. On-call engineers need the pattern across both.
- **Sources.** `confluence` for postmortem pages, `postgres` Mode A for the
  `incidents` table (snapshot plus watermark).
- **Matrix produces.** One Markdown document per incident row
  (`incidents-db/incidents/<id>.md`) and the synced postmortem pages.
- **Server uses it.** One collection over both prefixes so a runbook query finds
  the register row and the narrative together, with citations to each.
- **You gain.** A reproducible incident corpus. After an update, the earlier
  index version still shows what the answer was when the incident was handled.

### 3. Contract and obligation tracking

- **Situation.** Signed contracts sit in a file store. Renewal dates and amounts
  are kept in a contract register that sometimes disagrees with them.
- **Sources.** `azblob` for the signed files (one class, via `sourceClass`),
  `sqlserver` Mode A for the register.
- **Matrix produces.** Contract documents, register rows as documents and, with
  a `ClaimMapping`, shadow findings listing where the register differs from
  claims derived from the contracts.
- **Server uses it.** Findings land in the ledger as `matrix.discrepancy-candidate`
  (warn or info). After a human promotion decision, accepted values become
  claims. A rollback supersedes them.
- **You gain.** Discrepancies are surfaced with evidence references and nothing
  overwrites canon silently. By default a document outranks the source
  (`document_over_source`).

### 4. Regulatory and audit evidence packs

- **Situation.** Auditors ask for the exact figures behind a quarterly
  statement, and ask again a year later.
- **Sources.** `postgres` or `mysql` through a Mode B `QueryContract` with
  bounded parameters and verified questions.
- **Matrix produces.** Sealed evidence: the typed rows, `logical_result_hash`,
  `artifact_hash`, `snapshot_vector`, coverage and the authorization class, plus
  a count seal for a nonempty Mode A record sync.
- **Server uses it.** Stores the evidence under retention and legal hold. A
  resolving session must hold the artifact's class.
- **You gain.** An answer that cites an evidence id can be re-derived, and
  `logical_result_hash` shows whether a re-run gives the same answer. Evidence
  is immutable while retained. Retention or deletion can expire its bytes, so
  a citation may resolve as `evidence-expired`, subject to legal hold
  ([Server errors](https://github.com/iokaio/munarium/blob/v1.5.1/server/docs/api/errors.md#problem-evidence-expired)).
  Matrix refuses to seal a result that cannot name its rows.

### 5. Engineering docs, ADRs and runbooks

- **Situation.** ADRs and runbooks are Markdown and PDFs in a bucket. Agents keep
  quoting superseded decisions.
- **Sources.** `gcs` (or `s3`, `azblob`) over a prefix, or a `dropbox` folder.
- **Matrix produces.** Version-pinned uploads (generation or ETag), with a moved
  file becoming a new Server path and an old-path denial.
- **Server uses it.** A collection for engineering knowledge. A document
  replaced in the bucket is an in-place update and a new index version.
- **You gain.** Agents cite the document and its content hash. Retired files
  can be denied permanently, so a withdrawn runbook stops being retrievable
  once an operator applies the denial.

### 6. Customer support knowledge

- **Situation.** Support answers come from a knowledge-article table and a
  macros table, and some articles are for staff only.
- **Sources.** `mysql` Mode A with two classes: `public` (level 0) and `staff`
  (level 1, compartment `support`).
- **Matrix produces.** One document per article under its class's prefix, with
  a separate credential per class.
- **Server uses it.** Two collections, one per prefix. A customer-facing agent's
  token reaches only the public one.
- **You gain.** One materialization feeds both audiences without mixing them.
  Excluded rows are counted in `records_excluded`, not hidden.

### 7. Project status snapshots

- **Situation.** The delivery office exports project status every Friday.
  Leadership asks how a project looked three weeks ago.
- **Sources.** `landing`, a CSV export plus `manifest.json` for each Friday, with
  the manifest's `snapshotId` naming the week.
- **Matrix produces.** One document per project from the manifest-verified
  rows ([landing fixture](../../fixtures/clearview/README.md) shows `public-v1`
  then `public-v2`).
- **Server uses it.** In-place updates and a new index version per sync.
  The earlier version stays in the retention window.
- **You gain.** A deterministic, hash-checked input for each week. For a
  business-dated view, publish each week as an `effective_from` publication in
  Server, or use a distinct `DataSource` name per period.
  Renaming the source gives new paths under the new name. That pattern is an
  inference from the path rules, not a documented recipe.

### 8. Onboarding packs

- **Situation.** New hires need the team directory, the tooling checklist and the
  handbook in one place.
- **Sources.** `dynamodb` for a team-directory table (`not_covered` for Mode B,
  so Mode A only), `s3` for the checklist PDFs.
- **Matrix produces.** Directory rows as documents (declared projection, so
  private columns never leave) and the checklist files.
- **Server uses it.** A collection restricted to the new-hire compartment.
- **You gain.** An onboarding assistant that cites the directory entry and the
  checklist version it used.

### 9. Due-diligence data room

- **Situation.** A seller shares financial and legal folders with a buyer's
  team. Finance material is for a smaller group.
- **Sources.** A `dropbox` folder with per-item grants, mapped by `aclMapping`
  to two classes.
- **Matrix produces.** Only files whose every grant maps to one class. Files
  with link-wide or unknown grants are skipped and counted.
- **Server uses it.** Two class prefixes bound to two collections with
  different compartments, much as Server's own due-diligence sample runbook
  binds `northgate/03_finance/` to its own collection
  ([loading corpora](https://github.com/iokaio/munarium/blob/v1.5.1/server/docs/guides/loading-corpora.md)).
- **You gain.** Provenance on each file and permanent denial when a grant is
  removed. Dropbox ACL lag and ACL-free stores are limits to read first in the
  [connector coverage table](../adapters/document-sources.md#connector-coverage).
- **Not available.** A data room in Box, Google Drive, SharePoint or OneDrive
  needs an unregistered connector. Matrix refuses it with `adapter_not_available`.

### 10. Change logs that reconcile across systems

- **Situation.** A cap table in PostgreSQL and the signed share-issue documents
  describe the same holdings and sometimes drift.
- **Sources.** `postgres` with CDC (logical replication) so deletes are
  visible, and the document collection.
- **Matrix produces.** Tombstone documents for deleted rows, and Mode C shadow
  findings ([fixture mapping](../../fixtures/assets/valid/mapping.captable.yaml)).
- **Server uses it.** Findings in the ledger, claims only after promotion, and
  `as_of_seq` reads of what was accepted at any earlier sequence.
- **You gain.** A log of disagreements with evidence, and a promotion path with
  a defined rollback. The mapping gates are
  [identity precision at least 0.95 and value conformance at least 0.99](mode-c-reconcile.md).

### Not offered

Anything that needs Databricks, BigQuery, Snowflake, Cube or dbt (Enterprise),
or Box, Google Drive, SharePoint or OneDrive (unregistered), is not available in
this repository. Nothing here is offered for a customer database or live
analytics platform on the strength of fixture tests.

## How to: from source to cited answer

The steps use commands that appear in the repository. Prerequisites: PowerShell,
the Rust toolchain in [rust-toolchain.toml](../../rust-toolchain.toml) and
Docker with Compose. Detail lives in the linked guides.

### 1. Install and run Matrix

Create a local Compose override that mounts the fictional `public-v1` export
read-only and sets the root inside the Matrix container. From the repository
root, in PowerShell:

```powershell
@'
services:
  munarium-matrix:
    volumes:
      - ./fixtures/clearview/landing/public-v1:/exports:ro
    environment:
      MUNARIUM_MATRIX_FILE_ROOT: /exports
'@ | Set-Content -Encoding utf8 compose.landing.local.yaml
$env:MUNARIUM_SERVER_IMAGE = 'iokaio/munarium:1.5.1'
$env:MUNARIUM_MATRIX_COMPOSE_SERVER_URL = 'http://munarium-server:8080'
docker compose -f docker-compose.yml -f compose.landing.local.yaml --profile server up -d --build
$env:MUNARIUM_MATRIX_TOKEN = 'mxdev' # Matrix rw, tenant-default; development only
cargo run -p munarium-matrix-cli -- version
Invoke-RestMethod http://127.0.0.1:8180/version
```

The paired Server is required for sync: without its URL, the worker refuses
with `source_unavailable`. Compose supplies a development Server token for
`tenant-default`; replace these credentials for real deployments. See the
[README quickstart](../../README.md#quickstart). The `/version` response reports
`server_compatibility`; without a Server URL `unknown` is expected. Values
other than `exact` mean compatibility is not established. See
[the user guide](../user-guide.md) and [upgrade notes](../ops/upgrade-1.5.md).

### 2. Configure a source

Use the ClearView [public source](../../fixtures/clearview/landing/public.source.yaml),
whose name is `allotments-public`. Validate locally, then apply with Matrix
`rw`; listing accepts any authenticated Matrix role:

```powershell
cargo run -p munarium-matrix-cli -- validate -f fixtures/clearview/landing/public.source.yaml
cargo run -p munarium-matrix-cli -- apply -f fixtures/clearview/landing/public.source.yaml
cargo run -p munarium-matrix-cli -- list datasources
```

Assets are immutable once applied. A correction is a new version and apply is
idempotent by `name@version` ([REST](../api/rest.md#registry--control)). For
document connectors see [document sources](../adapters/document-sources.md#configure-an-asset)
and, per connector, [Dropbox](../adapters/dropbox.md),
[Confluence](../adapters/confluence.md) and
[object stores](../adapters/document-object-stores.md).

### 3. Prepare Server to receive it

Matrix uploads. Server must have a collection whose runbook `filenamePrefix`
matches the Matrix path (`allotments-public/allotments/` for this record source,
or the class `pathPrefix` for document sources). Limit the ingest credential
to its intended collection. Use Server `rw` to configure the collection and
runbook, with the required user identity header. See
[Server: loading corpora](https://github.com/iokaio/munarium/blob/v1.5.1/server/docs/guides/loading-corpora.md)
and [collection vocabularies](https://github.com/iokaio/munarium/blob/v1.5.1/server/docs/guides/collection-vocabularies.md).
Record sync reads its Server token from `MUNARIUM_MATRIX_SERVER_TOKEN_REF`;
document-source classes use their configured ingest credentials.

### 4. Materialize

```powershell
cargo run -p munarium-matrix-cli -- sync allotments-public        # records, Mode A
```

`sync` needs Matrix `rw` and queues one job per authorization class. Watch
`/admin/runs` or `mxctl journal` with Matrix `mgmt` (the Compose token is
`mxmgmt`; switch `MUNARIUM_MATRIX_TOKEN` back to `mxdev` for `rw` operations).
For a separately configured document asset, `mxctl sync-documents <name>` also
needs `rw`. A source with a `sync.schedule` cron runs on that schedule.
A `schema_drift` refusal stops the run unless the asset opts in with
`onDrift: compat:<decision-id>`. For the landing export, point
`MUNARIUM_MATRIX_FILE_ROOT` at the export directory
([clearview fixtures](../../fixtures/clearview/README.md)).

### 5. Verify in Server

Check each of the following, using the
[Server REST reference](https://github.com/iokaio/munarium/blob/v1.5.1/server/docs/api/rest.md):

- **Collection.** Check the collection and source count against the run's
  uploaded and skipped documents. With Server `rw`, request
  `POST /v1/indexes/{shape_ref}/build`, then
  `POST /v1/collections/{id}/activate-index` with the resulting version and
  expected active version. Check the activation response; the Server REST
  reference describes the required body and any serving-binding prerequisites.
- **Provenance.** For a document source,
  `GET /v1/document-sources/{name}/status?itemId=<encoded-id>` returns the
  Server path and provenance; this endpoint needs Matrix `mgmt`. For a Matrix
  record, the document's metadata carries `entity`, `class` and `snapshot_marker`.
- **Evidence.** A record sync's sealed count evidence id resolves in Server and
  shows coverage when read with a Server credential authorized for its class.
  Document sync instead reports journal counters. For Mode B,
  run `mxctl verify <contract>` with Matrix `rw`: exit 3 means a verified
  question failed.
- **Point in time.** With a Server read credential authorized for the collection
  and its tenant and user, query with `effective_on` for a publication date,
  or read ledger facts with `?as_of_seq=N`. Confirm the answer cites `index_version`.

### 6. Re-run, reconcile and correct

- **Re-run.** `mxctl sync <source>` again. Unchanged documents are skipped and
  changed ones update in place.
- **Source cannot see deletes.** PostgreSQL CDC detects deletes; MySQL, SQL
  Server, Cosmos, DynamoDB and landing do not. Databricks CDF is Enterprise
  only. See the [adapter matrix](../adapters/build-matrix.md) and
  [Mode A](mode-a-materialize.md).
- **Checkpoint gap.** Follow the [resnapshot runbook](../ops/runbooks.md).
  Do not hand-edit a checkpoint.
- **Apply denials.** With Matrix `mgmt`, run `mxctl document-denials list`, deny
  the path in Server with the required Server management credential, then run
  `mxctl document-denials acknowledge <id>`. `mxctl reset-document-pass <name>`
  and the document status endpoint also need Matrix `mgmt`.
- **Reconcile.** With Matrix `rw`, run `mxctl reconcile <mapping>`. Shadow
  files findings and leaves canon unchanged. Apply a new mapping version with `mode: authoritative` and
  at least one `authority:` scope (see the [fixture](../../fixtures/clearview/mode-c-authoritative-mapping.yaml)),
  then, after a decision, `mxctl mappings promote <name>
  --decision <id>` and, if needed, `mxctl mappings rollback <name> --decision <id>`.

**Reconciliation.** A mapping starts in shadow, only a recorded decision that passes both gates lets it write, and a rollback appends corrections that supersede earlier claims rather than deleting anything.

```mermaid
stateDiagram-v2
  [*] --> Shadow: apply mapping, mode shadow
  Shadow --> Shadow: reconcile pass files findings, canon unchanged
  Shadow --> Scoped: apply authoritative mapping with authority scope
  Scoped --> Authoritative: promote with decision id, gates pass at decision time
  Scoped --> Scoped: promote refused if a gate is below its minimum
  Shadow --> Shadow: promote refused while mapping is shadow
  Authoritative --> Authoritative: reconcile pass proposes claims
  Authoritative --> Scoped: demote with decision id, writes stop on next poll
  Authoritative --> Authoritative: rollback with decision id appends corrections, history kept
```

### 7. Enable Lens, then re-index

See the [next section](#lens-better-retrieval-over-matrix-documents). Matrix
itself needs no change: Lens works on the documents Server already indexes.

## Lens: better retrieval over Matrix documents

[Munarium Lens](https://github.com/iokaio/munarium-lens/blob/v1.5.2/README.md)
serves embeddings and reranking over a loopback or private network endpoint.
Lens is distributed only as images on Docker Hub, `docker.io/iokaio/munarium-lens`,
in a CPU and a CUDA (`-cuda`) variant, with no GitHub releases, archives or GHCR
images. Lens's own `v1.5.2` pages can still mention other channels.
Server calls it as an `openai-compatible` inference endpoint. Matrix never
calls a model provider, so Lens affects only how Server retrieves from the
documents Matrix delivered.

| Capability | Server version | Lens |
|---|---|---|
| Reranking | 1.5.1 and later | 1.5.2: a reranker that returns a raw logit |
| Embeddings at **768** dimensions | **1.5.2 or later** | 1.5.2: gte ModernBERT, normalized CLS |

Server 1.5.1 accepts embeddings at exactly 1,024 dimensions only, so a
768-dimension Lens needs Server 1.5.2, which supports 64 to 4,096. A
rerank-only configuration is allowed on 1.5.1.

Steps (Server side, detail in the Server guide):

1. Run Lens ([serving guide](https://github.com/iokaio/munarium-lens/blob/v1.5.2/docs/ops/serving.md),
   [endpoint profile](https://github.com/iokaio/munarium-lens/blob/v1.5.2/docs/design/endpoint-profile.md)).
   It listens on loopback by default.
2. On Server set `MUNARIUM_INFERENCE=enabled`, with the PostgreSQL store and a
   builder process (`MUNARIUM_DATASTORE_BUILDER=enabled`).
3. Apply an `openai-compatible` provider configuration, probe it, bind it to
   the collection, enroll, build the semantic index and verify, as in the
   [Server inference guide](https://github.com/iokaio/munarium/blob/v1.5.1/server/docs/guides/inference-endpoints.md).
4. For Lens's gte models, follow the Lens configuration in the
   [Server 1.5.2 inference guide](https://github.com/iokaio/munarium/blob/v1.5.2/server/docs/guides/inference-endpoints.md)
   (**link waits for the Server `v1.5.2` tag**). Switching dimensions needs a
   new index version, and rollback needs a pre-upgrade backup.

Because a semantic index is a new index version over the same sources, the
Matrix documents and their citations are unchanged. Lens production
qualification is pending, so treat it as a preview in production planning.

## Choosing what to materialize

| Choice | Guidance |
|---|---|
| **Granularity** | Mode A renders one record to one document. Prefer entities whose rows read well alone (an incident, an article, a contract). Avoid very narrow lookup tables. A projection (`sync.projection`) limits which fields leave the source |
| **Freshness cadence** | Set `sync.schedule` (cron) to how stale an answer may be. Every run reads, diffs and uploads only changes, but each upload leads to an index rebuild owed in Server. Match cadence to the rebuild you can afford |
| **Structured vs document evidence** | Use Mode A documents when the *text* should be retrieved and cited. Use Mode B when the answer is a figure that must be **exact and re-derivable**: a sealed query with bounded parameters is better than a rendered table. Use `DocumentSource` for files that already exist as documents |
| **Deletes** | Watermark cannot see them. Use CDC (Postgres) or CDF where deletes matter. Cosmos has no deletion detection |
| **What to leave out** | Columns not needed to answer (use a projection), secrets and personal data beyond need, producer-only columns (the landing fixture's `internal_note` is excluded by projection), rows that cannot be classified (refused), sources whose ACL you cannot map to one class, and anything that needs an unregistered or Enterprise connector |
| **Classes** | One class per audience. Start with fewer classes. A source that cannot be classified is refused |

## Limitations and open questions

- **No dated copies from Matrix.** History comes from Server (index versions,
  publications, ledger, evidence). Whether Server retains old raw source bytes
  after an in-place update is not documented clearly enough to promise, so this
  guide does not.
- **`effective_on` and publications are Server-side acts.** Matrix does not
  create them or collections. Setting up collection bindings and publications is
  manual operator work.
- **Class separation, not ACL mirroring.** A bulk upload has no per-document
  authorization field.
- **ACL lag and deletion gaps.** SharePoint and OneDrive ACLs are best effort
  with unbounded lag (and are unregistered). Blob, S3 and GCS report no ACLs.
  Denial lag includes the connector's detection time and the operator's action.
- **Server denial is permanent per path.** A restored grant gets a new upload
  generation.
- **Publication is not atomic across a page.** A crash can leave Server ahead of
  the Matrix cursor. A retry checks by path and hash.
- **Validation status.** Document connectors have only local fakes and emulators.
  Live-vendor validation is "To be validated". Cosmos and DynamoDB live testing
  is pending. Lens production qualification is pending.
- **Server 1.5.2 is not tagged.** The 768-dimension content here was read from an
  unreleased Server branch and may change before release.
- **Not capabilities of 1.5.x.** Registering query capabilities with Munarium
  Registry, accepting the platform's verified identity context and assembling
  evidence packets for Council are planned and tracked in the
  [platform hub](https://github.com/iokaio/munarium-platform), not implemented.
- **Open question.** The per-period `DataSource` name for dated document sets
  is an inference from the path rules and is not exercised by a conformance scenario.
