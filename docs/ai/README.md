# Munarium Matrix: documentation for AI agents

> Munarium Matrix is a read-only Rust service that gives Munarium Server
> governed access to structured data. It registers data sources, materializes
> record collections, runs pre-declared query contracts, and seals the exact
> typed evidence behind an answer into Munarium Server. It answers anything it
> cannot do with a typed refusal. Published image:
> `docker.io/iokaio/munarium-matrix:1.5.1`.

These pages are written for an AI agent that must use Matrix from another
project or change this repository. They are short, factual and cite the file
each claim comes from. Where a page and the code disagree, the code is right;
report the difference.

**Versions.** These pages describe Matrix **1.5.1**, the current published
version (image and clients observed on their registries on 2026-12-06). Work
towards 1.5.2 is in progress on unmerged branches and is not described here as
released.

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
  1.5.1.

## Authoritative references

Use these when a task needs more detail than the pages above.

- [Architecture](../concepts/architecture.md): modes, guarantees, roles, ground rules.
- [User guide](../getting-started/user-guide.md): authoring and applying assets, `mxctl`.
- [REST reference](../api/rest.md) and the generated [OpenAPI document](../api/openapi.json).
- [gRPC reference](../api/grpc.md) and [`matrix.proto`](../../proto/matrix/v1/matrix.proto).
- [MCP reference](../api/mcp.md).
- [Refusal registry](../errors.md): every refusal class and code.
- [Adapter support matrix](../adapters/build-matrix.md): what each adapter can and cannot do.
- [Wire contract](../../contract/README.md): the JSON Schemas shared with the Server.
- [Conformance scenarios](../../conformance/SCENARIOS.md): the behaviour that is tested.
- [Release notes](../../CHANGELOG.md) and [history](../HISTORY.md).
- [Documentation index](../README.md): every document, for human readers.

## If you are changing this repository

Read [AGENTS.md](../../AGENTS.md) first. It governs work here: the read-only
rule, the Enterprise boundary, the checks to run and how to commit.
