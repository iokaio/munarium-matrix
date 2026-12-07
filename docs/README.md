# Munarium Matrix — documentation index

Start with the repo-level [README](../README.md) for what Matrix is and how to
run it. This index covers everything else.

For an evaluation, read the [adapter support matrix](adapters/build-matrix.md)
and [release limitations](../CHANGELOG.md) first. For implementation detail, use
the [technical guide](guides/technical/matrix-technical-guide.md); its Enterprise
adapter descriptions identify capabilities outside this open-source checkout.

## Using it

| Document | What it answers |
|---|---|
| [user-guide.md](user-guide.md) | Author a DataSource, a QueryContract and a ClaimMapping; apply them; read a refusal. |
| [guides/maximizing-munarium.md](guides/maximizing-munarium.md) | **Getting the most from Munarium Server:** why materialized and dated documents, thirteen use cases, a source-to-answer how-to, Lens retrieval, what to materialize, and honest limits. |
| [adapters/build-matrix.md](adapters/build-matrix.md) | **What each adapter can actually do, and what it refuses** — mode A/B support, replay level, the run behind each row, and which adapters are in this repository. |
| [adapters/cosmos.md](adapters/cosmos.md) | Configure Azure Cosmos DB for NoSQL materialization, partition scope, and watermark coverage. |
| [adapters/dynamodb.md](adapters/dynamodb.md) | DynamoDB table projection, scan checkpoints, PartiQL query configuration and refusals, credential setup, and local qualification. |
| [adapters/document-object-stores.md](adapters/document-object-stores.md) | Document connector setup and coverage for Azure Blob Storage, Amazon S3 and Google Cloud Storage. |
| [Local folder document source](adapters/local-folder.md) | Mount a read-only folder, sync documents and retrieve the fictional example. |
| [adapters/box.md](adapters/box.md) | Set up the Box document source and assess download qualification, coverage and ACL lag. |
| [adapters/msgraph.md](adapters/msgraph.md) | SharePoint Online and OneDrive document coverage, authentication, version pinning and ACL limits. |
| [adapters/document-sources.md](adapters/document-sources.md) | Configure binary document sync, class-specific ingest and operator denials. |
| [Confluence Cloud document source](adapters/confluence.md) | Configure a space, choose read-only credentials, and assess content, ACL and deletion coverage. |
| [adapters/gdrive.md](adapters/gdrive.md) | Configure the Google Drive document source and understand its content, permission and deletion coverage. |
| [adapters/dropbox.md](adapters/dropbox.md) | Dropbox document-source setup, revision and ACL coverage, and change lag. |
| [architecture.md](architecture.md) | The shape in one sitting: three modes, seven guarantees, the runtime roles, the four ground rules, and how a query actually flows. |
| [errors.md](errors.md) | **The refusal registry** — the six closed classes, every code, and which refusals spend budget. Kept honest by a test. |
| [api/rest.md](api/rest.md) | The REST surface, beside the generated [openapi.json](api/openapi.json). |
| [guides/mode-a-materialize.md](guides/mode-a-materialize.md) | Mode A: render source rows into a governed collection, and why a watermark cannot see a delete. |
| [guides/mode-b-query.md](guides/mode-b-query.md) | Mode B: contracts, metric views and native data views — one execution path, and what makes a result sealable. |
| [Query documents](guides/query-documents.md) | Declare dated, multi-section documents, run slices, inspect evidence and understand publication limits. |
| [Query-document coordination design](guides/query-document-design.md) | Declaration and history names shared with the NoSQL work. |
| [DynamoDB query documents](guides/dynamodb-query-documents.md) | Capture a reviewed DynamoDB query, understand history and consistency, and run the local Server search fixture. |
| [guides/mode-c-reconcile.md](guides/mode-c-reconcile.md) | Mode C: shadow first, the two promotion gates, and why rollback is supersession. |
| [Image release](ops/image-release.md) | Rehearse, publish and verify Matrix container images. The [Docker Hub README](../CONTAINER.md) is the source of the repository page for `docker.io/iokaio/munarium-matrix`. |
| [ops/runbooks.md](ops/runbooks.md) | Resnapshot, retention and legal holds, the circuit breaker — each with the reasoning that decides whether to act. |
| [Upgrade from 1.0 to 1.5](ops/upgrade-1.5.md) | Migrations, pool sizing, Server lockstep, Confluence key rotation and operational changes. |
| [guides/admin-ui.md](guides/admin-ui.md) | **The operator console** (`/admin`): every page, the configure loop, and why exporting a bundle is the default path. |
| [security/admin-ui.md](security/admin-ui.md) | The console's threat model, its header set, and — stated plainly — what it does **not** defend against. |
| [api/grpc.md](api/grpc.md) | The gRPC query stream and query-document control operations. |
| [api/mcp.md](api/mcp.md) | The MCP toolset: pre-declared tools from the assets, no free SQL, an evidence id on every answer. |
| [api/planner.md](api/planner.md) | Conversational planners (Genie): it proposes, Matrix decides — and why `genie_plan_unpinned` is a label rather than a failure. |
| [Helm chart](../deploy/helm/munarium-matrix/README.md) | Deploy the roles beside Munarium Server and configure lockstep, credential references and egress. |
| [../scripts/doclint.py](../scripts/doclint.py) | The documentation lint: every relative link in these documents resolves, and a live run a document cites by id must have its results file committed. Runs in `test.ps1` and CI. |
| [../ui-smoke/smoke.mjs](../ui-smoke/smoke.mjs) | The console through a real browser (`test.ps1 -BlackBox -Browser`); the source of the guide's screenshots. |
| [../contract/README.md](../contract/README.md) | The cross-tree wire contract, its versioning rule, and how it is vendored. |
| [contract-publication.md](contract-publication.md) | Publish and verify the Server consumer profile and follow the ClearView transfer evidence. |
| [clearview-transfer.md](clearview-transfer.md) | Pinned source inventory, the Matrix destinations and the remaining Server cutover evidence. |
| [../conformance/SCENARIOS.md](../conformance/SCENARIOS.md) | Every conformance scenario, its tier, and the guarantee it proves. Generated — a test fails if it drifts. |
| [../fixtures/t0/README.md](../fixtures/t0/README.md) | The adversarial fixture and every trap planted in it. |

`fixtures/assets/` is worth reading as documentation in its own right:
`valid/` is a set of annotated, complete assets, and `invalid/` holds one file
per fail-closed rule, **named for the finding code it produces**.

## The one rule that shapes everything

`matrix/` never depends on a `server/` crate, and `server/` never depends on a
`matrix/` crate. `contract/` is the only thing they share, and CI fails the
build if the dependency graph says otherwise. Everything Matrix needs from the
server it gets over REST, against schemas that are versioned and vendored into
both trees.
