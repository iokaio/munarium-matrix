# SharePoint Online and OneDrive

The `munarium-matrix-docsource-msgraph` crate reads files from Microsoft Graph
v1.0 in the public cloud. Its `GraphSource` constructor accepts `sharepoint` or
`onedrive`. It emits document references and reads original file bytes,
including Office formats. The crate is ready to register with the Matrix
document-source worker when that worker and its registry are available.

## Set up the source

1. Supply your Entra tenant ID and one scope. For SharePoint, use the canonical
   Graph site ID to cover its visible document libraries, or supply a drive ID.
   For OneDrive for Business, supply the user's drive ID. Add a folder item ID
   to a drive scope to cover that folder's descendants. The connector scans the
   containing drive's delta feed so it can detect moves into and out of scope.
   It reads drive metadata outside that folder to resolve ancestry. Permission
   and content calls for files require in-scope membership.
2. Grant the application read access. Prefer the Microsoft Graph application
   permission `Sites.Selected` with a `read` assignment on the selected site
   collection. The administrator makes that assignment outside Matrix. The
   endpoint reference tables document `Files.Read.All` for drive reads and
   `Sites.Read.All` as a broader alternative. Those permissions extend beyond
   the configured Matrix scope. The compatibility of `Sites.Selected` with
   each endpoint in this connector and with a given user's OneDrive site
   requires tenant qualification. The whole-drive scan requires read coverage
   across the drive even when Matrix publishes a single folder.
3. Choose an application credential. Prefer `Auth::Certificate` with a DER
   X.509 certificate registered in Entra and a mounted RSA PKCS#8 DER key.
   `Auth::ClientSecret` reads the secret from a named environment variable or
   mounted file. `Auth::WorkloadIdentity` reads a federated assertion from a
   rotating file or an environment reference, using the issuer, subject and
   audience configured in Entra. `Auth::ManagedIdentity` uses the platform's
   `IDENTITY_ENDPOINT` and rotating `IDENTITY_HEADER` on Azure Container Apps
   and App Service. When both variables are absent it uses Azure VM IMDS.
   Supply a client ID to select a user-assigned identity. Managed identity
   requires a token with a tenant claim matching the configured tenant. A
   token without a readable tenant claim is refused. Use `.default` for the
   Graph resource through Entra and assign only read-only roles.
4. Set `allowHosts` to the exact required hosts. Include `graph.microsoft.com`,
   `login.microsoftonline.com` for Entra token exchange, and the tenant's actual
   content download hosts. For hosted managed identity include the local host
   from `IDENTITY_ENDPOINT`. For VM managed identity include `169.254.169.254`.
   Client secrets and assertions go only to Entra. Matrix checks Graph paging
   links against the Graph origin and resource, and follows the Graph content
   redirect without a bearer token. It refuses other redirects.

## Security notes

Read-only posture rests on the operator's Entra role and site-grant configuration.
Probe verifies that the configured identity can read the scope. It cannot prove
its effective Graph roles or whether its site grants also permit writes.

Hosted managed identity has a cleartext HTTP exception for the platform-provided
`IDENTITY_ENDPOINT` on private, link-local or loopback hosts explicitly listed in
`allowHosts`. Matrix sends `X-IDENTITY-HEADER` only to that token endpoint and
refuses redirects. The VM IMDS exception is limited to its fixed endpoint.

## Change, content and access coverage

Graph delta returns the latest state it reports for an item. Matrix checkpoints
site library discovery and splits Graph pages into bounded batches of item
reads. A durable cursor holds each drive's continuation or terminal delta link,
compact item state, unread IDs from the current page and pending deletion IDs.
Item state includes IDs, versions, ancestry, last reported paths and hashes
used to detect metadata and ACL changes. The current cursor format is capped
at 64 KiB of UTF-8. An incoming or newly generated cursor over that limit
returns a typed `too_large` refusal, so a large scope can stop advancing even
with small pages. The compact format requires a fresh checkpoint for any
source using the earlier format. Persist the cursor only after applying the
entire Matrix page. A `410 Gone` starts a replacement enumeration. Matrix
reports missing items only after Graph supplies a new terminal delta link. It
also reports Graph `deleted` facets and files that leave the configured folder
or the visible library set. A removal from coverage may reflect lost visibility.
Matrix applies Graph tombstones at the end of each drive poll, after resolving
duplicate IDs and folder moves.
Deletion lag depends on Graph delta publication and the worker's poll schedule.

Files use drive and item IDs for stable identity within a drive. A transfer to
another drive appears as a removal and a new file. Matrix resolves parent IDs
into relative paths and emits moves when those paths change. Site-wide paths
start with the drive ID to distinguish libraries with identical paths. Shortcuts
to other drives, packages such as OneNote, and items with unusable paths or
media types are outside byte coverage. The connector emits coverage skips for
these when it can identify the item's path. It provides no format exports.

Each `DocumentRef` records the Graph eTag, with cTag as a fallback. Microsoft
documents a `302` and `If-None-Match` for `/content`. Its content API does not
promise an `If-Match` precondition or a matching version marker on every
download response. Matrix requires a byte response with an ETag matching the
listed tag or the cTag from same-version metadata. When the byte response is
pinned by cTag, Matrix re-reads both tags after download and refuses a change
to either. It refuses a missing, weak or different marker as `version_changed`.
Matrix checks the byte limit over the entire response and rechecks folder
membership after a folder-scoped download.

For changed files, Matrix reads every page of visible sharing permissions and
emits `AccessChanged` when that visible grant set changes. Returned user and
group grants retain their principal kinds. Anonymous, organization and named
recipient links remain link principals, distinguished by scope and permission
ID. A link principal is descriptive and still requires proof of the link's
access conditions. The connector emits no unrestricted `Anyone` principal.
Existing-access links grant nothing new. Matrix retains
vendor IDs and discards share URLs and tokens. It does not expand groups.

ACL coverage is best effort with unbounded lag. Graph may include inherited
sharing permissions. SharePoint and OneDrive for Business do not reliably
identify their origin, and nonowners can see only permissions that apply to
the caller. Matrix does not reconstruct effective
site, library or group entitlements from that partial view. Microsoft documents
sharing-change delta headers with permission processing that requires
`Sites.FullControl.All`. Matrix omits those headers and re-reads permissions
for changed items and known descendants of a changed folder. ACL-only changes,
expiries and directory membership changes can remain invisible until a later
item refresh or full enumeration. A partial ACL page fails the whole Matrix
page. The downstream worker needs an authorized retention and retrieval policy
to apply denial events to historical copies.

Each changed file costs one Graph metadata request, one or more permission
requests for an in-scope file, and a metadata request per ancestor absent
from the current batch's cache. A folder rename or move re-reads all tracked
descendants. These calls set sync throughput and count against Graph throttling
limits. Fetching bytes adds a metadata request, the content request and its
redirect, and a post-download metadata check for cTag or folder-scoped reads.

Graph and content requests honor `Retry-After` on 429 and 503. Matrix returns a
typed throttling refusal with the requested delay when the retry budget cannot
accommodate it. Graph 401 triggers one credential refresh. The qualification
tier is a local Graph-shaped HTTP fake covering the foundation conformance
suite and Graph-specific protocol cases. Microsoft's developer sandbox is an
online subscription. No official local Graph emulator or live tenant was used.

## Documentation basis

Checked against Microsoft Learn on 3 December 2026.

| Calls and behavior | Reference |
|---|---|
| `GET /sites/{site-id}/drives` and drive paging | [List available drives](https://learn.microsoft.com/en-us/graph/api/drive-list?view=graph-rest-1.0), [Site IDs](https://learn.microsoft.com/en-us/graph/api/resources/site?view=graph-rest-1.0), [Microsoft Graph paging](https://learn.microsoft.com/en-us/graph/paging) |
| `GET /drives/{drive-id}/root/delta`, next and delta links, `deleted`, 410 recovery, and permission delta headers | [Drive item delta](https://learn.microsoft.com/en-us/graph/api/driveitem-delta?view=graph-rest-1.0), [Graph errors](https://learn.microsoft.com/en-us/graph/errors) |
| `GET /drives/{drive-id}/items/{item-id}` and `/root`, metadata, file and folder facets and ancestry | [Get driveItem](https://learn.microsoft.com/en-us/graph/api/driveitem-get?view=graph-rest-1.0), [Drive item resource](https://learn.microsoft.com/en-us/graph/api/resources/driveitem?view=graph-rest-1.0), [Item reference](https://learn.microsoft.com/en-us/graph/api/resources/itemreference?view=graph-rest-1.0) |
| `GET /drives/{drive-id}/items/{item-id}/content` and unauthenticated GET of its redirect | [Download drive item content](https://learn.microsoft.com/en-us/graph/api/driveitem-get-content?view=graph-rest-1.0) |
| `GET /drives/{drive-id}/items/{item-id}/permissions`, roles, identities and link conditions | [List sharing permissions](https://learn.microsoft.com/en-us/graph/api/driveitem-list-permissions?view=graph-rest-1.0), [Permission](https://learn.microsoft.com/en-us/graph/api/resources/permission?view=graph-rest-1.0), [SharePoint identity set](https://learn.microsoft.com/en-us/graph/api/resources/sharepointidentityset?view=graph-rest-1.0), [Sharing link](https://learn.microsoft.com/en-us/graph/api/resources/sharinglink?view=graph-rest-1.0) |
| Entra `POST /{tenant}/oauth2/v2.0/token`, certificate assertion and federation | [Client credentials grant](https://learn.microsoft.com/en-us/entra/identity-platform/v2-oauth2-client-creds-grant-flow), [Certificate credentials](https://learn.microsoft.com/en-us/entra/identity-platform/certificate-credentials), [Workload identity federation](https://learn.microsoft.com/en-us/entra/workload-id/workload-identity-federation) |
| Hosted managed identity `GET IDENTITY_ENDPOINT` with API version `2019-08-01` | [Container Apps REST endpoint](https://learn.microsoft.com/en-us/azure/container-apps/managed-identity#rest-endpoint-reference), [App Service REST endpoint](https://learn.microsoft.com/en-us/azure/app-service/overview-managed-identity#rest-endpoint-reference) |
| IMDS `GET /metadata/identity/oauth2/token`, resource and tenant claim | [Acquire a VM managed identity token](https://learn.microsoft.com/en-us/entra/identity/managed-identities-azure-resources/how-to-use-vm-token), [Access token claims](https://learn.microsoft.com/en-us/entra/identity-platform/access-token-claims-reference), [Access tokens](https://learn.microsoft.com/en-us/entra/identity-platform/access-tokens) |
| Application consent, selected resource assignments and throttling | [Selected permissions](https://learn.microsoft.com/en-us/graph/permissions-selected-overview), [Graph permission reference](https://learn.microsoft.com/en-us/graph/permissions-reference), [Graph throttling](https://learn.microsoft.com/en-us/graph/throttling) |
| Qualification environment | [Microsoft 365 developer sandbox](https://learn.microsoft.com/en-us/office/developer-program/microsoft-365-developer-program-get-started) |
