# Confluence Cloud document source

The connector reads published pages, blog posts and their attachments from one
Confluence Cloud space. It implements `DocumentSource` in
[`munarium-matrix-docsource-confluence`](../../src/munarium-matrix-docsource-confluence/Cargo.toml).
On the interface-only base, callers use `Confluence::new(Config)` directly.
Bind `DocumentHistory` to committed worker state for the configured source so
the connector can report moves and ACL changes. Deployment through Matrix assets
requires the document-source worker and registry.

## Setup

1. Configure the space by key or numeric ID. Matrix resolves it through Confluence
   and binds each checkpoint to the tenant, space and configured credential
   identity. Give `credential_identity` a nonsecret label that changes when the
   Atlassian account or app grant changes. Token rotation for the same grant can
   keep the label.
2. Choose an authentication option below. Give the account access to the intended
   space and set its Confluence time zone to UTC for incremental search.
3. Set `allowHosts` to the API hostname, the OAuth token hostname when using 3LO,
   and the exact Atlassian download hostnames used by the tenant. Each hop is
   checked separately and follows a vendor download redirect without the API
   credential. API and search pagination stays on the configured tenant route.
4. Set the full-scan interval to the longest reconciliation lag the deployment
   can tolerate, allowing time for the scan and any retry. Set it to zero if each
   cycle should run a full scan. Persist the opaque cursor only after applying its
   entire page and resume until `more` is false.

### Authentication

**Scoped API token.** Use email and token secret references from the runtime
environment or mounted files. Select `Site::Cloud` with the Cloud ID and allow
`api.atlassian.com`. Use the read-only scopes below where the token issuer offers
them. A classic token uses `Site::Classic` and the tenant's `*.atlassian.net`
hostname. A classic token inherits the account's permissions, so use an account
whose permissions are read-only. The API-token probe can verify tenant and space
access. It reports the credential's granted scopes as unverified.

**OAuth 2.0 (3LO).** Use a dedicated Atlassian grant with the read scopes below
and `offline_access`. Allow `auth.atlassian.com` and `api.atlassian.com` and
configure the selected Cloud ID with `Site::Cloud`. Supply the application secret
through an environment or file reference and bind `OAuthRefreshStore` to durable
secret storage. Its `replace` method must persist the rotated refresh token
before returning success. Use one refresher per grant, including across
replicas. Matrix checks the access token's scopes and the configured site's entry
in Atlassian's accessible-resource response before calling the space API. A 401
on an authenticated read permits one refresh and replay.

| Read scope | Used for |
| --- | --- |
| `read:space:confluence` | Resolve the space and list its permission assignments. |
| `read:page:confluence` | List and fetch pages, and read direct page and blog restrictions. |
| `read:blogpost:confluence` | List and fetch blog posts. |
| `read:attachment:confluence` | List attachments, read versioned metadata and request original bytes. |
| `read:content-details:confluence` | Search `lastmodified` by CQL. |
| `read:content.metadata:confluence` | Walk the page ancestor chain. |
| `read:folder:confluence`, `read:whiteboard:confluence`, `read:database:confluence` | Read restrictions on those ancestor types. |

## Content and change coverage

- Pages and blogs export as `text/markdown` from the versioned `atlas_doc_format`
  body. The export preserves headings, paragraph boundaries and table row and
  column order. A merged cell contributes its text at its first coordinate,
  with blank placeholders in the remaining coordinates. ADF formatting marks,
  macros, embedded media and comment content are outside the export. Attachments
  keep their own bytes and source media type, with paths under their parent
  title. The attachment ID distinguishes files even when parent titles and
  filenames coincide.
- `version.number` identifies the listed version. The connector checks the exact
  body response version and requests the pinned attachment version through the
  download endpoint. It verifies the attachment's parent, media and byte count
  against metadata while enforcing the fetch limit. If a historical version is
  inaccessible, fetch refuses it.
- Full scans page through modification-ordered pages, blogs and attachments.
  Between scans, CQL reads recent changes with a 15-minute overlap to account
  for minute precision and some search-index delay. Changes outside that overlap
  are picked up by reconciliation. Current items may disappear from CQL when
  archived, trashed or purged. The connector emits a deletion for each visible
  tombstone. The worker owns set comparison for missing items, including
  attachments under an archived or trashed parent. Compare sets only after both
  collections and all attachment listings finish in a full scan.
  `Confluence::is_full_enumeration` distinguishes the emitted positions for a
  full scan from those for an incremental pass. The worker should count skipped
  items with known IDs as observed and withhold set comparison if a skipped
  record has no usable ID.
  A disappearance can mean a move outside the configured space, reduced account
  visibility, or a purge. Confluence's cursor listing is a live view, so a full
  scan can race with edits. This is full-enumeration deletion coverage, with lag
  determined by account visibility, scan cadence, duration and successful retries.
- The 64 KiB cursor carries the listing position, source binding and incremental
  watermark. Inventory size is independent of the page and cursor limits.
  A listing failure leaves the caller's previous checkpoint unchanged. If the
  upstream cursor has expired, the worker must restart the pass. A search hit
  that no longer resolves is skipped and reconsidered during full reconciliation.

## ACL coverage and lag

The connector reads space permission assignments, direct viewing restrictions,
and restrictions inherited from page ancestors. Attachments inherit their
parent's known grants. Matrix reports explicit users and groups by stable
Atlassian IDs. It intersects identity grants across the space and each restricted
ancestor and item. Accounts that qualify through different group memberships
at different levels may be underrepresented. The connector emits `AccessChanged`
when the known read set changes, including when the set becomes empty.

Without admin visibility, space-level permission information can be incomplete.
Denied permission reads and an unverifiable ancestor chain leave the affected
item with no proved grants. Role-derived permissions, anonymous site-wide access,
public links and organisation-wide sharing links are outside current ACL coverage.
The documented content permission API exposes only users and groups. The public
link setting is separate from those grants, and Matrix cannot infer access from
it or translate it to `Anyone`. A full scan checks ACL-only changes even when no
content has changed, so ACL withdrawal can lag by a full reconciliation cycle.
The worker and receiving Server determine when the withdrawal takes effect on
already ingested material. [Confluence permission model](https://support.atlassian.com/confluence-cloud/docs/what-are-confluence-cloud-permissions-and-restrictions/) · [Public links](https://support.atlassian.com/confluence-cloud/docs/share-content-externally-with-public-links/)

## Throttling and validation

The shared HTTP transport honors `Retry-After` on 429 responses and returns the
remaining delay as `Throttled` if a retry would exceed its budget. A successful
response with `X-RateLimit-Remaining: 0` and a future `X-RateLimit-Reset`
defers the next API request. The common transport consumes 429 responses before
the connector can read their supplemental rate-limit headers. It also honors
`Retry-After` on 503 and uses backoff for other 5xx statuses. The OAuth refresh
exchange may rotate the credential and is sent once per refresh attempt.

The local axum fake checks pagination, request methods and scopes, retries and
auth failures, version and tenant checks, Markdown, attachment downloads, ACL
withdrawals and deletion reconciliation. No Confluence Cloud tenant was used.
An official local Confluence Cloud emulator was not identified.

## Documentation basis

Atlassian documentation and the published API schemas were checked on
2026-12-03. The v2 API provides metadata and ACLs. The v1 endpoints provide
timestamp-filtered content search and version-specific original attachment
downloads.

| Implemented request or representation | Official reference |
| --- | --- |
| `GET /wiki/api/v2/spaces`, `GET /wiki/api/v2/spaces/{id}` | [Spaces](https://developer.atlassian.com/cloud/confluence/rest/v2/api-group-space/) |
| `GET /wiki/api/v2/pages`, `GET /wiki/api/v2/pages/{id}` with `version` and `body-format` | [Pages](https://developer.atlassian.com/cloud/confluence/rest/v2/api-group-page/) |
| `GET /wiki/api/v2/blogposts`, `GET /wiki/api/v2/blogposts/{id}` | [Blog posts](https://developer.atlassian.com/cloud/confluence/rest/v2/api-group-blog-post/) |
| `GET /wiki/api/v2/pages/{id}/attachments`, `GET /wiki/api/v2/blogposts/{id}/attachments`, `GET /wiki/api/v2/attachments/{id}` | [Attachments](https://developer.atlassian.com/cloud/confluence/rest/v2/api-group-attachment/) |
| `GET /wiki/rest/api/content/{id}/child/attachment/{attachmentId}/download?version=…` and the returned 302 | [Original attachment download](https://developer.atlassian.com/cloud/confluence/rest/v1/api-group-content---attachments/#api-wiki-rest-api-content-id-child-attachment-attachmentid-download-get) |
| `GET /wiki/api/v2/spaces/{id}/permissions` | [Space permissions](https://developer.atlassian.com/cloud/confluence/rest/v2/api-group-space-permissions/) |
| `GET …/{id}/restriction-state` and `GET …/{id}/permissions` for pages, blogs, folders, databases and whiteboards | [Content permissions](https://developer.atlassian.com/cloud/confluence/rest/v2/api-group-content-permissions/) |
| `GET …/{id}/ancestors` and continuation through the highest returned ancestor | [Ancestors](https://developer.atlassian.com/cloud/confluence/rest/v2/api-group-ancestors/) |
| `GET /wiki/rest/api/search` with CQL, sort and cursor | [Search](https://developer.atlassian.com/cloud/confluence/rest/v1/api-group-search/) · [CQL fields](https://developer.atlassian.com/cloud/confluence/cql-fields/) |
| `Link` and `_links.next` pagination, status and sort values | [v2 pagination](https://developer.atlassian.com/cloud/confluence/rest/v2/intro/) · [v2 OpenAPI schema](https://dac-static.atlassian.com/cloud/confluence/openapi-v2.v3.json) |
| JSON body nodes and table cell spans | [Atlassian Document Format](https://developer.atlassian.com/cloud/jira/platform/apis/document/structure/) |
| Basic authorization with scoped or classic API token | [Basic auth](https://developer.atlassian.com/cloud/confluence/basic-auth-for-rest-apis/) · [Scoped API tokens](https://support.atlassian.com/confluence/kb/scoped-api-tokens-in-confluence-cloud/) |
| `POST https://auth.atlassian.com/oauth/token`, `GET https://api.atlassian.com/oauth/token/accessible-resources` | [Confluence OAuth 2.0](https://developer.atlassian.com/cloud/confluence/oauth-2-3lo-apps/) |
| `Retry-After`, remaining quota and reset headers | [Rate limiting](https://developer.atlassian.com/cloud/confluence/rate-limiting/) |
