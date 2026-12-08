# Upgrade Matrix from 1.5 to 1.6

1. Upgrade Munarium Server to 1.6 first. Verify access to Server's operator
   console at `/admin`, and configure its Matrix control URL and management
   credential. [Server console guide](https://github.com/iokaio/munarium/blob/1de0cc86ee42ce4646a6618c8794e644210f047f/server/docs/guides/console.md)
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
   overrides. Matrix ignores a leftover environment variable and logs one
   warning at startup. Confirm the Server console can read Matrix status.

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
