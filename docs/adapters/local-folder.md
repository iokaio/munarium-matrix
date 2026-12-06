<!-- SPDX-License-Identifier: Apache-2.0 -->
# Local folder document source

Matrix can sync documents from an operator-mounted folder through the `folder`
document connector. Matrix reads the folder; it does not modify it. Use a
read-only mount and a dedicated Server ingest identity. The folder connector
does not read file ACLs: the selected Server class applies to every eligible
file in the source.

```mermaid
flowchart LR
    F["Read-only mounted folder"] --> M["Matrix folder source"]
    M -->|"Version-pinned bytes"| S["Server bulk ingest"]
    M -->|"Status, skips and denials"| O["Operator"]
    S --> I["Operator builds and activates index"]
    I --> Q["Governed Server search"]
```

## Source configuration

Set `MUNARIUM_MATRIX_FOLDER_ROOT` to an absolute path in the Matrix process.
It is an operator-controlled allowlisted base. `spec.connection.settings.path`
names a directory relative to that base, such as `documents/reports`. Matrix
rejects absolute paths, `..`, backslashes, colons and empty path segments. It
confines directory traversal and file opens to the configured base; an escape
through a symbolic link or junction is refused. A file's identity is its path
relative to the source directory, within the source scope and Matrix tenant.
Host paths do not form part of the Server upload path.

| Asset field | Meaning and limit |
|---|---|
| `metadata.name`, `metadata.version` | Name the source and its positive asset version. Increase the version to update the asset. |
| `spec.connector` | Set to `folder`. |
| `spec.connection.settings.path` | Required relative directory beneath the configured root. It is the only permitted connection setting. |
| `spec.connection.credentialRefs` | Omit or leave empty. The folder itself has no connector credential. |
| `spec.egress.allowHosts` | Use an empty list; folder reads make no connector network requests. |
| `spec.scope.id` | Required folder scope ID, derived from the asset name, relative directory and source class. The SDK folder builders calculate it. |
| `spec.scope.pathPrefix` | Omit; the connection path already selects the source directory. |
| `spec.scope.include`, `spec.scope.exclude` | Case-sensitive relative-path globs. Empty include means all paths; exclusions take precedence. `*` and `?` match within a segment and `**` crosses directories. Both lists default to empty. |
| `spec.scope.mediaTypes` | Required list of admitted media types. Include only formats the target Server can extract. |
| `spec.maxBytes` | Required maximum per file, from 1 to 67,108,864 bytes. The SDK builders use 8 MiB unless configured otherwise. |
| `spec.sourceClass` | Required key in `serverTargets`. Omit `aclMapping`. |
| `spec.serverTargets` | Define the class's Server bulk label, relative upload `pathPrefix`, ingest `principal` and `credentialRef`. Configure the corresponding clearance, compartments, tenant and collection matching in Server. |
| `spec.unmapped` | Set to `skip`. |

The connector recognizes text, Markdown, HTML, CSV, JSON, NDJSON, YAML, XML,
PDF and DOCX files by extension. Files must also match `scope.mediaTypes`.
Matrix skips hidden names, editor locks, `desktop.ini`, `Thumbs.db`, `.tmp`,
`.partial`, `.part` and `.crdownload` files. An empty file is reported with
reason `empty` and produces no document. Empty files are not proof of a cloud
placeholder.

Keep cloud-synced files available offline before syncing. For example, use
OneDrive's **Always keep on this device**. A Linux container cannot reliably
identify every offline Windows placeholder from a Docker Desktop bind mount.
Matrix reports detectable temporary files and empty files as skips. Filesystem
operations have a 30-second worker budget; a timed-out operation can hold the
shared filesystem slot until the underlying operating-system call returns.

The source walks recursively and sorts entries. It limits a traversal to
100,000 entries and 64 directory levels. A source item path longer than 256
UTF-8 bytes is skipped because the provenance record has that field limit.
The worker bounds each page by the configured maximum file size. An interrupted
or failed scan does not infer deletions or advance its completed checkpoint.
Only a completed enumeration can infer that a previously uploaded file is
missing. Matrix records a pending `deleted` denial for the operator to apply
in Server; it does not automatically delete the Server copy. A rename is a
deletion and a new item. Changes use SHA-256 of the file bytes as the version.

## Governance and diagnostics

Give the source a dedicated Server ingest principal and class. Server owns
the collection's clearance, compartments, tenant and path matching. A local
filesystem does not provide portable per-file ACLs, and Matrix cannot infer
access changes from one. Use separate assets and Server targets for different
access classes. See [class mapping and denial handling](document-sources.md#map-source-access-to-server-classes).

Use an `rw` Matrix credential to apply the asset and request a sync. A `mgmt`
credential can read the committed item provenance at
`GET /v1/document-sources/{name}/status?itemId=<relative-path>` and current
skip reasons at `GET /v1/document-sources/{name}/skips`. The skips endpoint
accepts `limit` and an `after` cursor; each page returns `items` and `next`.
`GET /v1/document-denials`, denial acknowledgement and `reset-pass` also require
`mgmt`. Provenance is retained in Matrix status. Server bulk ingest does not
persist the folder's free-form provenance fields.

If Matrix returns `source_unavailable`, check the allowlisted root, mount,
filesystem availability and paired Server. For `invalid_asset`, validate the
asset and correct the reported field. If a file changes between listing and
fetching, Matrix refuses that pass as `source_stale`; allow the file to settle
and retry. See the [refusal registry](../errors.md#document-sync-and-asset-errors).
