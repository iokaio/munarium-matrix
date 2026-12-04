# Azure Cosmos DB for NoSQL

The Cosmos adapter materializes declared fields from one NoSQL container. Mode A supports a full read or an incremental watermark. Mode B returns `not_covered` because Matrix has no Cosmos query-contract compiler.

Selecting `cosmos` in a Matrix server build requires the v1.5 asset-kind and runtime registration.

The adapter uses Cosmos DB REST with Matrix's existing HTTP stack. This keeps the JSON numeric text available to the decoder and avoids adding the Rust SDK and its native Cosmos driver. [Rust SDK general availability](https://devblogs.microsoft.com/cosmosdb/announcing-the-general-availability-of-the-azure-cosmos-db-sdk-for-rust/)

## Source declaration

The `connection` block names the Azure `account`, `database`, and the `columns` that type the ordered list in `sync.projection`. The `sync.entity.table` field names the container. Each column has a `name`, a `type`, optional `nullable` (default false), and a required `scale` for decimals. The adapter models top-level `bool`, `int64`, `decimal`, `float64` and `string` attributes. Explicit JSON null requires `nullable: true`. Missing attributes and incompatible values refuse the batch by attribute name. The schema fingerprint covers the declared names, types, nullability and decimal scales.

The conventional watermark is `column: _ts` with `tieBreak: id`. Include both in the projection and declare `_ts` as `int64` and `id` as a non-null `string`. Declare the watermark explicitly. Its fields accept non-null strings and integers in the exact binary64 integer range. Cross-partition watermark strings must be ASCII so Matrix can compare them locally. An exclusive watermark needs a pair that is unique across the read scope. Cosmos `_ts` has second-level granularity, so an update behind an already advanced boundary can be missed. Choose a monotonically advancing application watermark when that matters. The `inclusive` flag includes the declared boundary.

Set `connection.partitionKey` to the full JSON array of values for one logical partition, using the order in the container's partition definition. For this path, a two-column watermark requires an ascending composite index in declaration order, such as `/_ts ASC, /id ASC`. The operator creates that index in Cosmos. Omitting `partitionKey` scopes the read to the container. Include `id` and every top-level partition key attribute in `sync.entity.key` and the projection, since Cosmos only guarantees item IDs are unique within a logical partition. The REST gateway can stream cross-partition projections and filters. Matrix computes the high watermark after draining those pages because the gateway cannot directly serve cross-partition `ORDER BY`.

Matrix decodes exact decimals from JSON text and refuses numbers outside the declared scale or decimal range. Cosmos documents binary64 precision for numeric properties. Matrix preserves the digits it receives. Use a declared string when the source stores exact digits as text.

This source configuration reads one logical partition with the system watermark.

```yaml
connection:
  account: contoso
  database: commerce
  columns:
    - { name: id, type: string }
    - { name: _ts, type: int64 }
    - { name: amount, type: decimal, scale: 4 }
  partitionKey: [west]
egress:
  allowHosts: [contoso.documents.azure.com, 169.254.169.254]
sync:
  mode: watermark
  entity: { table: orders, key: [id] }
  projection: [id, _ts, amount]
  watermark: { column: _ts, tieBreak: id, inclusive: true }
  deletes: { kind: unsupported }
```

## Identity and egress

For Azure, use `connection.auth: managed_identity` (the default) for Azure VM Instance Metadata Service, or `workload_identity` for a federated deployment. Set `AZURE_CLIENT_ID` for a user-assigned managed identity. Workload identity uses `AZURE_CLIENT_ID`, `AZURE_TENANT_ID` and `AZURE_FEDERATED_TOKEN_FILE`. The Entra scope is `https://cosmos.azure.com/.default`. VM metadata uses the corresponding resource, `https://cosmos.azure.com`.

Assign **Cosmos DB Built-in Data Reader** at the container's data-plane scope. Matrix reads container metadata and queries items. It uses a single deployment identity and refuses row-security or per-class principal requirements. The probe verifies metadata access. Role assignment and item-level ACLs need operator verification. Restrict retrieval of the materialized collection separately.

In `egress.allowHosts` list the account host, such as `contoso.documents.azure.com`, and the identity host, `169.254.169.254` for VM metadata or `login.microsoftonline.com` for workload identity. Use `allowPrivateRanges` for a private data endpoint. Matrix disables proxies and redirects.

For the Linux vNext emulator, replace `account` with `emulatorEndpoint`, set `auth: emulator_key`, and supply the account key through `credentialRef`. This mode requires a loopback HTTP origin with private ranges enabled and the loopback host allowlisted.

## Coverage and freshness

A successful batch reports the rows read within its declared container or partition and watermark window. Matrix visits every continuation page, including empty pages, before publishing records or advancing the checkpoint. If the window exceeds the row, byte or time budget, the run refuses and leaves the checkpoint where it was. Cosmos queries have no snapshot isolation across pages, snapshot marker, or source time travel. A 429 is retried at most three times. Matrix honors the service delay when it is at most five seconds and within the read deadline.

The adapter cannot detect deletions. Declare `sync.deletes: { kind: unsupported }`. Deleted, expired or access-revoked items can remain in a materialized collection until the operator's retention or access-revocation process removes them. The latest-version change feed also omits deletes. The all-versions-and-deletes feed could be evaluated later for accounts with continuous backup.

## Verification

The crate tests use an axum fake for exact response numbers, parameter binding, continuation, throttling, policy refusals and coverage. The official Linux vNext emulator tier checks REST interoperability and does not enforce authentication. For that tier, set `CARGO_BUILD_JOBS=2` and run `cargo test -p munarium-matrix-adapter-cosmos --test emulator -- --ignored --nocapture`. It prints a skip reason if Docker is unavailable. Microsoft Artifact Registry image digests are `sha256:56ceb8385f33c873fddecb36a2ed6a9b13b44b083c68f2cc5629c96934035cd6` (AMD64) and `sha256:33cbb11869b805a0a7d8af16680ae5f57602268b6291ac86ff4c5d36975cb` (ARM64).

## Documentation basis

Checked 3 December 2026.

- Container metadata and partition paths. [Get a Collection](https://learn.microsoft.com/en-us/rest/api/cosmos-db/get-a-collection), [Cosmos partitioning](https://learn.microsoft.com/en-us/azure/cosmos-db/partitioning), [Hierarchical partition keys](https://learn.microsoft.com/en-us/azure/cosmos-db/hierarchical-partition-keys)
- Query requests, routing, continuation and gateway limits. [Query Documents](https://learn.microsoft.com/en-us/rest/api/cosmos-db/query-documents), [REST gateway queries](https://learn.microsoft.com/en-us/rest/api/cosmos-db/querying-cosmosdb-resources-using-the-rest-api), [Partition-key header example](https://learn.microsoft.com/en-us/rest/api/cosmos-db/create-a-document), [Pagination](https://learn.microsoft.com/en-us/cosmos-db/query/pagination)
- Parameter binding, type guards and composite indexes. [Parameterized queries](https://learn.microsoft.com/en-us/cosmos-db/query/parameterized-queries), [IS_NUMBER](https://learn.microsoft.com/en-us/cosmos-db/query/is-number), [IS_STRING](https://learn.microsoft.com/en-us/cosmos-db/query/is-string), [Indexing policies](https://learn.microsoft.com/en-us/azure/cosmos-db/nosql/how-to-manage-indexing-policy)
- Version and date headers, authorization, continuation, session tokens and 429 delays. [REST API versions](https://learn.microsoft.com/en-us/rest/api/documentdb/), [Common request headers](https://learn.microsoft.com/en-us/rest/api/cosmos-db/common-cosmosdb-rest-request-headers), [Access control](https://learn.microsoft.com/en-us/rest/api/cosmos-db/access-control-on-cosmosdb-resources), [Common response headers](https://learn.microsoft.com/en-us/rest/api/cosmos-db/common-cosmosdb-rest-response-headers)
- Managed and workload identity, Cosmos scope and least-privilege role. [Azure VM identity token](https://learn.microsoft.com/en-us/entra/identity/managed-identities-azure-resources/how-to-use-vm-token), [Federated client credentials](https://learn.microsoft.com/en-us/entra/identity-platform/v2-oauth2-client-creds-grant-flow), [Cosmos Rust SDK scope](https://github.com/Azure/azure-sdk-for-rust/issues/4998), [Data-plane security](https://learn.microsoft.com/en-us/azure/cosmos-db/reference-data-plane-security)
- Numeric precision and deletion behavior. [Service limits](https://learn.microsoft.com/en-us/azure/cosmos-db/concepts-limits), [Change feed modes](https://learn.microsoft.com/en-us/azure/cosmos-db/nosql/change-feed-modes)
- Emulator startup and fixture setup. [Linux vNext emulator](https://learn.microsoft.com/en-us/azure/cosmos-db/emulator-linux), [Create Database](https://learn.microsoft.com/en-us/rest/api/cosmos-db/create-a-database), [Create Collection](https://learn.microsoft.com/en-us/rest/api/cosmos-db/create-a-collection), [Create Document](https://learn.microsoft.com/en-us/rest/api/cosmos-db/create-a-document)
