# Munarium Matrix: documentation for AI agents

> Munarium Matrix is a read-only Rust service that gives Munarium Server
> governed access to structured data. It registers data sources, materializes
> record collections, runs pre-declared query contracts, and seals the exact
> typed evidence behind an answer into Munarium Server. It answers anything it
> cannot do with a typed refusal. From 1.5.2 it also syncs a mounted local
> folder and publishes dated query documents. Published image:
> `docker.io/iokaio/munarium-matrix:1.5.2`.

These pages are written for an AI agent that must use Matrix from another
project or change this repository. They are short, factual and cite the file
each claim comes from. Where a page and the code disagree, the code is right;
report the difference.

**Versions.** These pages describe Matrix **1.5.2**, published on 2026-12-06
from `main` at `8e6d43d`. It supersedes 1.5.1 and 1.5.0. The Python and .NET
clients are published at 1.5.2; the Java client's 1.5.2 was pending on Maven
Central when checked that day. The wire contract shared with the Server is
unchanged at `0.1.0`.

The checkout itself is Matrix **1.5.3**, prepared for release and not yet
published. It differs from 1.5.2 in one behavior: a class selection that 1.5.2
resolved by declaration order is refused with `class_selection_ambiguous`
([overview](overview.md#authorization-classes-and-credentials)).

## Pages

- [Overview](overview.md): what Matrix is, why it exists, the architecture, the
  data flow, the rules that never bend, and where each lives in the code.
- [Run the Docker image](run-with-docker.md): image names and tags, a tested
  minimal Compose file, ports, volumes, health checks, authentication and every
  environment variable with its default.
- [APIs, clients and common tasks](apis-and-clients.md): REST, gRPC and MCP entry
  points, the `mxctl` CLI, the Python, .NET and Java clients with install
  commands, and exact commands for common tasks.
- [Integration, limits and known gaps](integration.md): how Matrix works with
  Munarium Server and Munarium Lens, what Matrix does not do, and the gaps in
  1.5.2.

## Authoritative references

Use these when a task needs more detail than the pages above.

- [Architecture](../concepts/architecture.md): modes, guarantees, roles, ground rules.
- [User guide](../getting-started/user-guide.md): authoring and applying assets, `mxctl`.
- [REST reference](../api/rest.md) and the generated [OpenAPI document](../api/openapi.json).
- [gRPC reference](../api/grpc.md) and [`matrix.proto`](../../proto/matrix/v1/matrix.proto).
- [MCP reference](../api/mcp.md).
- [Refusal registry](../errors.md): every refusal class and code.
- [Query documents](../guides/query-documents.md): declaration, runs, and the rules for past slices.
- [Local folder source](../adapters/local-folder.md): mounting and syncing a read-only folder.
- [Docker Hub README](../../CONTAINER.md): the published image, its digest and how to verify its signature.
- [Use cases](../guides/maximizing-munarium.md): what to materialize and why, with limits.
- [Adapter support matrix](../adapters/build-matrix.md): what each adapter can and cannot do.
- [Wire contract](../../contract/README.md): the JSON Schemas shared with the Server.
- [Conformance scenarios](../../conformance/SCENARIOS.md): the behaviour that is tested.
- [Release notes](../../CHANGELOG.md) and [history](../HISTORY.md).
- [Documentation index](../README.md): every document, for human readers.

## If you are changing this repository

Read [AGENTS.md](../../AGENTS.md) first. It governs work here: the read-only
rule, the Enterprise boundary, the checks to run and how to commit.
