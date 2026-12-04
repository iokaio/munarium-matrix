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
   Supply a client ID to select a user-assigned identity and configure the
   site or drive that identity should read. Microsoft Graph authenticates the
   access token, which can be opaque. Matrix accepts opaque and claimless tokens.
   A readable JWT `tid` mismatch causes refusal as a best-effort consistency
   check. Microsoft does not guarantee that claim for Graph tokens. The configured
   site or drive remains the source binding. Use `.default` for the Graph
   resource through Entra and assign only read-only roles.
4. Set `allowHosts` to the exact required hosts. Include `graph.microsoft.com`,
   `login.microsoftonline.com` for Entra token exchange, and the tenant's actual
   content download hosts. For hosted managed identity include the local host
   from `IDENTITY_ENDPOINT`. For VM managed identity include `169.254.169.254`.
   Client secrets and assertions go only to Entra. Matrix checks Graph paging
   links against the Graph origin and configured resource before following the
   vendor's path and query intact. Site listings stay at the site's drives
   collection, permission pages stay with the same item, and delta links stay
   within the drive. Matrix refuses paging links with userinfo or dot segments.
   It follows the Graph content redirect without a bearer token and refuses
   other redirects.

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
documents a `302` and `If-None-Match` for `/content`. Matrix checks both tags
before and after downloading the bytes and refuses a change as `version_changed`.
It verifies Graph's `file.hashes.quickXorHash` when returned. It also checks a
supplied `sha256Hash`, which Microsoft lists as unsupported. A strong download
ETag adds a check when Matrix recognizes it as the same Graph tag or as a
revision of that file's eTag or cTag. Matrix accepts missing or unfamiliar
download ETags when the metadata and available checksums agree. With no
checksum, verification rests on metadata reads around the download. Those reads
cannot establish an atomic snapshot. The precise download headers still need
live-tenant qualification. Matrix checks the byte limit over the entire
response and rechecks folder membership after a folder-scoped download.

For changed files, Matrix reads every page of visible sharing permissions and
emits `AccessChanged` when that visible grant set changes. Returned user and
group grants retain their principal kinds. Anonymous, organization and named
recipient links remain link principals, distinguished by scope and permission
ID. Named-recipient link identities include a fingerprint of the sorted
recipients, so revoking a recipient changes the reported ACL while retaining
the link requirement. A missing scope or type produces an `unclassified` link
principal. The foundation worker treats items with Link principals as unmapped
for materialization, including items with an unclassified link. A permission
without a readable role produces no grant. A missing or null `preventsDownload`
supplies no explicit restriction. Link principals require proof of their access conditions. Existing-access
links grant nothing new, and Matrix excludes links marked download-blocked.
Matrix discards share URLs and tokens. It does not expand groups.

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
redirect, and a post-download metadata check.

Graph and content requests honor `Retry-After` on 429, 503 and 509. Matrix returns a
typed throttling refusal with the requested delay when the retry budget cannot
accommodate it. Graph 401 triggers one credential refresh. VM IMDS retries 404,
410, 429, 5xx and request timeouts with exponential backoff. It starts at one
second when the configured maximum allows it and caps the backoff at that
maximum. Microsoft documents an IMDS update window of up to 70 seconds after
a 410. Matrix stays within the call deadline and retry count, which can end the
attempts sooner. Exhausted IMDS 404 and 410 retries return `unavailable`.
Requests use the `NONISV|Munarium|Matrix/<version>` user agent.
The qualification
tier is a local Graph-shaped HTTP fake covering the foundation conformance
suite and Graph-specific protocol cases. Microsoft's developer sandbox is an
online subscription. No official local Graph emulator or live tenant was used.

## Documentation basis

Checked against Microsoft Learn on 3 December 2026.

| Calls and behavior | Reference |
|---|---|
| `GET /sites/{site-id}/drives` and drive paging | [List available drives](https://learn.microsoft.com/en-us/graph/api/drive-list?view=graph-rest-1.0), [Site IDs](https://learn.microsoft.com/en-us/graph/api/resources/site?view=graph-rest-1.0), [Microsoft Graph paging](https://learn.microsoft.com/en-us/graph/paging) |
| `GET /drives/{drive-id}/root/delta`, opaque next and delta links, `deleted`, 410 recovery, and permission delta headers | [Drive item delta](https://learn.microsoft.com/en-us/graph/api/driveitem-delta?view=graph-rest-1.0), [Delta query](https://learn.microsoft.com/en-us/graph/delta-query-overview), [Deleted facet](https://learn.microsoft.com/en-us/graph/api/resources/deleted?view=graph-rest-1.0), [OneDrive and SharePoint errors](https://learn.microsoft.com/en-us/onedrive/developer/rest-api/concepts/errors?view=odsp-graph-online) |
| `GET /drives/{drive-id}/items/{item-id}` and `/root`, metadata, file and folder facets and ancestry | [Get driveItem](https://learn.microsoft.com/en-us/graph/api/driveitem-get?view=graph-rest-1.0), [Drive item resource](https://learn.microsoft.com/en-us/graph/api/resources/driveitem?view=graph-rest-1.0), [Item reference](https://learn.microsoft.com/en-us/graph/api/resources/itemreference?view=graph-rest-1.0) |
| `GET /drives/{drive-id}/items/{item-id}/content`, unauthenticated GET of its redirect, and file checksums | [Download drive item content](https://learn.microsoft.com/en-us/graph/api/driveitem-get-content?view=graph-rest-1.0), [File hashes](https://learn.microsoft.com/en-us/graph/api/resources/hashes?view=graph-rest-1.0), [QuickXorHash](https://learn.microsoft.com/en-us/onedrive/developer/code-snippets/quickxorhash?view=odsp-graph-online) |
| `GET /drives/{drive-id}/items/{item-id}/permissions`, roles, identities and link conditions | [List sharing permissions](https://learn.microsoft.com/en-us/graph/api/driveitem-list-permissions?view=graph-rest-1.0), [Permission](https://learn.microsoft.com/en-us/graph/api/resources/permission?view=graph-rest-1.0), [SharePoint identity set](https://learn.microsoft.com/en-us/graph/api/resources/sharepointidentityset?view=graph-rest-1.0), [Sharing link](https://learn.microsoft.com/en-us/graph/api/resources/sharinglink?view=graph-rest-1.0) |
| Entra `POST /{tenant}/oauth2/v2.0/token`, certificate assertion and federation | [Client credentials grant](https://learn.microsoft.com/en-us/entra/identity-platform/v2-oauth2-client-creds-grant-flow), [Certificate credentials](https://learn.microsoft.com/en-us/entra/identity-platform/certificate-credentials), [Workload identity federation](https://learn.microsoft.com/en-us/entra/workload-id/workload-identity-federation) |
| Hosted managed identity `GET IDENTITY_ENDPOINT` with API version `2019-08-01` | [Container Apps REST endpoint](https://learn.microsoft.com/en-us/azure/container-apps/managed-identity#rest-endpoint-reference), [App Service REST endpoint](https://learn.microsoft.com/en-us/azure/app-service/overview-managed-identity#rest-endpoint-reference) |
| IMDS `GET /metadata/identity/oauth2/token`, resource and retries | [Acquire a VM managed identity token](https://learn.microsoft.com/en-us/entra/identity/managed-identities-azure-resources/how-to-use-vm-token) |
| Access token opacity and client behavior | [Microsoft identity platform access tokens](https://learn.microsoft.com/en-us/entra/identity-platform/access-tokens) |
| Application consent and selected resource assignments | [Selected permissions](https://learn.microsoft.com/en-us/graph/permissions-selected-overview), [Graph permission reference](https://learn.microsoft.com/en-us/graph/permissions-reference) |
| 429, 503 and 509 throttling, retry delays, and traffic decoration | [Graph throttling](https://learn.microsoft.com/en-us/graph/throttling), [SharePoint Online throttling](https://learn.microsoft.com/en-us/sharepoint/dev/general-development/how-to-avoid-getting-throttled-or-blocked-in-sharepoint-online), [Scan guidance](https://learn.microsoft.com/en-us/onedrive/developer/rest-api/concepts/scan-guidance?view=odsp-graph-online), [OneDrive and SharePoint errors](https://learn.microsoft.com/en-us/onedrive/developer/rest-api/concepts/errors?view=odsp-graph-online) |
| Qualification environment | [Microsoft 365 developer sandbox](https://learn.microsoft.com/en-us/office/developer-program/microsoft-365-developer-program-get-started) |
