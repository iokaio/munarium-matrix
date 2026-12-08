# Upgrade Matrix from 1.5 to 1.6

Matrix 1.6 serves HTTPS on its REST and gRPC listeners by default and requires
HTTPS for outbound calls to Server and the operator issuer. Configure a
certificate and key before starting Matrix. For a staged deployment,
`MUNARIUM_MATRIX_TLS=disabled` explicitly enables plaintext listeners, and
`MUNARIUM_MATRIX_OUTBOUND_TLS=optional` accepts an HTTP peer. The ops listener
serves plain HTTP. [Transport setup and staged upgrade](../security/transport.md)

Back up the Matrix database before the first 1.6 startup. Matrix applies these
additive migrations when upgrading from 1.5.3.

| Migration | Change |
|---|---|
| `0017` | Stores operator display names in the journal. |
| `0018` | Stores job error codes and messages separately from run IDs. |
| `0019` | Indexes journal entries by asset reference. |
| `0020` | Records the asset kind on journal entries. |
| `0021` | Adds separate decision IDs and reasons to the journal. |
| `0022` | Records reviewed rollback claims and their completed results. |

To roll back the Matrix binary after it has migrated the database, stop all
Matrix roles, restore the pre-upgrade database backup, then start the matching
older binaries and configuration. Use the 1.6 binary to resume a pending
reviewed rollback before restoring if it has already sent corrections to
Server. A database restore does not undo claims accepted by Server.

1. Upgrade Munarium Server to 1.6 first. Verify access to Server's operator
   console at `/admin`, and configure its Matrix control URL and management
   credential. [Server console guide](https://github.com/iokaio/munarium/blob/v1.6.0/server/docs/guides/console.md)
2. Configure Matrix transport before starting the new version. Supply a TLS
   certificate and key and trust the issuing CA on callers. Follow the
   [transport upgrade steps](../security/transport.md) for private CAs or
   a staged rollout.
3. If you use proxy sign-on, set `MUNARIUM_MATRIX_OPERATOR_AUTH=oidc`,
   `MUNARIUM_MATRIX_OPERATOR_ISSUER`, `MUNARIUM_MATRIX_OPERATOR_AUDIENCE` and
   `MUNARIUM_MATRIX_OPERATOR_MAP_FILE`. Matrix uses the issuer's discovery
   endpoint and its JWKS URL, or the configured
   `MUNARIUM_MATRIX_OPERATOR_JWKS_URL`. Allow outbound access to the issuer
   and any separate JWKS host in your deployment's egress policy. Configure
   `MUNARIUM_MATRIX_CA_BUNDLE_FILE` if they use a private CA. See
   [operator identity](../security/operator-identity.md).
4. Upgrade Matrix. Its built-in console is permanently removed and Matrix
   returns HTTP 404 for `/admin` on every role. Remove
   `MUNARIUM_MATRIX_ADMIN` from the deployment and `admin` from Helm
   overrides. Matrix ignores the setting and logs one warning at startup if
   the value is nonblank. Confirm the Server console can read Matrix status.

## Operate Matrix while Server is unavailable

Point `mxctl` at the Matrix control listener with `MUNARIUM_MATRIX_URL` and
use a Matrix bearer token with the role shown below. For requests that need
the query listener, credential setup, and read commands, see the
[operator runbook](runbooks.md#operate-matrix-when-server-is-unavailable).

| Action | Direct fallback | Matrix role |
|---|---|---|
| Probe source | `mxctl probe <source>` | `rw` |
| Introspect source | `mxctl introspect <source>` | `rw` |
| Seed a contract draft | `mxctl introspect <source> --draft` prints editable YAML. | `rw` |
| Sync source | `mxctl sync <source>` | `rw` |
| Run a query-document slice (`matrix.querydoc.run`) | `mxctl query-documents run <name> --slice <YYYY-MM-DD>` | `rw` |
| Sync document source | `mxctl sync-documents <source>` | `rw` |
| Reset document enumeration | `mxctl reset-document-pass <source>` | `mgmt` |
| Acknowledge a document denial | `mxctl document-denials acknowledge <id>` | `mgmt` |
| Verify a contract | `mxctl verify <contract>` | `rw` |
| Verify a metric view | `mxctl verify-view <view> --kind metricviews` | `rw` |
| Verify a data view | `mxctl verify-view <view> --kind dataviews` | `rw` |
| Run a mapping | `mxctl reconcile <mapping>` | `rw` |
| Promote a mapping | `mxctl mappings promote <mapping> --decision <id> [--reason <text>]` | `rw` |
| Demote a mapping | `mxctl mappings demote <mapping> --decision <id>` | `rw` |
| Roll back a mapping | `mxctl mappings rollback <mapping> --decision <id>` | `rw` |
| Validate a draft | `mxctl validate -f <file> --remote`. Omit `--remote` to validate locally. | Any authenticated role for remote validation |
| Export a draft | `mxctl export -f <file>` prints the manifest line. Commit the local YAML and the manifest together. | Local |
| Apply a draft | `mxctl apply -f <file> [--request-id <id>]` makes an API apply. A successful API apply clears an existing flag for the asset. | `rw` |
