# Box document source

The Box connector reads versioned files from configured folder trees in one Box
enterprise. It reports visible read grants and changes in folder coverage. The
current integration entry point is `BoxSource::new` in
`munarium-matrix-docsource-box`.

## Configure access

1. Create a Box Platform App with **Server Authentication (Client Credentials
   Grant)**. Enable only **Read all files and folders stored in Box**
   (`root_readonly`) under Application Scopes. Have the Box administrator
   authorize the app and reauthorize it after any settings change.
2. For a service account, use **App Access Only** where sufficient and supply the
   enterprise ID as the CCG subject. For a managed user, use **App + Enterprise
   Access**, enable **Generate User Access Tokens** and supply the managed user
   ID as the subject. In both cases configure the expected enterprise and user
   IDs. The connector verifies both through `/users/me` on every new bearer.
3. Grant the identity access only to the intended folders. The identity must
   be able to list their children and see the relevant file and folder
   collaborators. Supply the app client ID and a Matrix credential reference
   for the client secret, such as `env:BOX_CLIENT_SECRET`. The caller passes
   Matrix's credential resolver to the constructor. The connector resolves the
   reference on a blocking worker when it obtains a new token.
4. Configure distinct, non-overlapping Box folder IDs. With one root, paths
   are relative to that folder. With multiple roots, the connector prefixes
   each path with its root ID. Include `api.box.com` and each required Box
   download host in `allowHosts`. The connector follows one download redirect
   over the configured egress policy and sends the redirected request without
   the bearer.

The CCG response does not attest to the app's Developer Console scope
configuration. `probe` verifies the principal and reports that scope posture
requires operator verification. The connector uses GET for all source reads
and POST only to mint a CCG token. JWT authentication is outside this connector.

**Download qualification is open.** Box's current scope guide lists
`root_readwrite` as necessary for file downloads. The connector uses the
documented download endpoint with the read-only app configuration and returns
`Denied` if Box rejects the request. The local fake exercises the protocol
for success and denial. A Box account is needed to establish whether
`root_readonly` can serve these downloads. [Box API scopes](https://developer.box.com/guides/api-calls/permissions-and-errors/scopes)

## Coverage and lag

The connector captures the user `changes` stream position before the first
enumeration. It resumes marker-based folder listing through the cursor and
uses subsequent user events to trigger a fresh enumeration. Events may be
duplicated, reordered or limited to the authenticated user's view. Matrix
reads current metadata and ACLs to reconcile an event instead of applying its
payload as a new ACL or file version. Box markers and stream positions are
passed back intact. A rejected position triggers a fresh position and
enumeration.

The connector also reconciles at the first poll at least 15 minutes after a
completed scan, even when the event stream is idle. It detects that a file
left coverage by set difference after reading all pages in the configured
roots. Trash, moves out of scope and files that become unsupported leave the
covered set. An unusable record is reported as a skip. The connector can
still return valid siblings from that page, and an incomplete pass cannot
establish deletions. A denied or failed request leaves the page
uncommitted. A root that becomes
unreadable requires operator attention. Box exposes no atomic tree snapshot.
Concurrent changes can affect observations across API pages and are revisited
on a later scan. Deletion and ACL lag depend on the worker poll interval,
the time required to scan and retry, and the connector's 15-minute
reconciliation interval. There is no hard bound while requests are failing.

Persist the cursor after applying its whole page. Continue while `more` is
true, including pages that contain no document changes. The cursor contains
the events position, the current folder marker during a scan, and a scoped
file inventory used to compare paths, content and ACLs. Cursor size grows
with the number of covered files. The current interface accepts and emits
cursors up to 64 KiB. If a cursor exceeds that limit, the connector returns
`TooLarge` without a page or a new cursor. Larger inventories depend on
the worker-side inventory and full-pass interface.

The connector pins `GET /files/{id}/content` to the listed
`file_version.id` and verifies Box's SHA-1 checksum and the listed length
against the complete response. SHA-1 serves as Box's content checksum.
The Box version ID is the source pin. Before and after downloading, Matrix
checks the file's current ancestry and active status. It preserves original
bytes and labels known document extensions on the reference. Other binary
files use `application/octet-stream`. Web links, Box Notes and other
recognized Box-native markers are reported as unsupported coverage. The
connector has no native Office or PDF export path.

## Access grants

Matrix records the file owner and visible accepted, unexpired user and group
collaborations that permit downloads. It follows Box's waterfall permissions
through ancestor folders inside the configured root. It does not expand groups
or query ancestor folders outside that root. Pending invitations, upload-only
and preview-only roles grant no access to the copied bytes.

Box `open`, `company` and `collaborators` links are distinct `Link`
principals under the prefixes `box:open:`, `box:company:` and
`box:collaborators:`. They represent the effective Box link audience and
must be matched to link possession and the applicable audience. The
company audience is defined by Box for that link. The
connector hashes the link URL for its identifier and excludes the URL itself,
password-protected or expired links, and links without effective download
permission. It carries in-scope folder links only where Box reports the file
accessible via a shared link. A changed grant set, including removal,
produces `AccessChanged` with the newly observed set.

Coverage is limited to the grants the service account or managed user can see.
Box policies such as hidden collaborators, group membership, external sharing
restrictions and Box Shield can further limit effective access. A connector
change reports an observation to Matrix. Retention and retrieval enforcement
for earlier copies depend on the receiving integration.

## Throttling and qualification

On HTTP 429 the connector honors `Retry-After` within the retry and time
budgets, including during token exchange. An HTTP 202 for an unready
download with `Retry-After` rechecks scope and retries the original
version-pinned request.
The connector returns the retry delay when it cannot wait. Each download
enforces the caller's byte limit and verifies the Box version and checksum
even when the response omits `Content-Length` or `Content-Type`.

The Axum fixture exercises the foundation conformance scenarios with Box
request and response shapes. Live Box qualification remains pending. Box
offers hosted developer sandboxes. No official local Box Platform API
emulator was found. [Box developer sandboxes](https://developer.box.com/guides/getting-started/sandbox)

## Documentation basis

Box references checked **2026-12-03**.

| Call or behavior | Box documentation |
| --- | --- |
| `POST /oauth2/token` with CCG subject and secret | [CCG setup and grant examples](https://developer.box.com/guides/authentication/client-credentials/client-credentials-setup), [request access token](https://developer.box.com/reference/post-oauth2-token), [token lifetime](https://developer.box.com/guides/security) |
| `GET /2.0/users/me` with `fields=id,enterprise` | [Get current user](https://developer.box.com/reference/get-users-me) |
| `GET /2.0/events` with `stream_type=changes` and `stream_position` | [List events](https://developer.box.com/reference/get-events), [get user events](https://developer.box.com/guides/events/user-events/for-user) |
| `GET /2.0/folders/{id}`, `GET /2.0/folders/{id}/items` | [Get folder information](https://developer.box.com/reference/get-folders-id), [list folder items](https://developer.box.com/reference/get-folders-id-items), [marker pagination](https://developer.box.com/guides/api-calls/pagination/marker-based) |
| `GET /2.0/files/{id}` and file fields used in list responses | [Get file information](https://developer.box.com/reference/get-files-id), [file resources](https://developer.box.com/reference/files-resources), [web link resources](https://developer.box.com/reference/web-links-resources) |
| `GET /2.0/files/{id}/collaborations`, `GET /2.0/folders/{id}/collaborations` | [File collaborations](https://developer.box.com/reference/get-files-id-collaborations), [folder collaborations](https://developer.box.com/reference/get-folders-id-collaborations), [collaboration resources](https://developer.box.com/reference/user-collaborations-resources), [collaborator roles](https://support.box.com/hc/en-us/articles/360044196413-Understanding-Collaborator-Permission-Levels) |
| Inheritance and shared-link audiences | [Item permissions](https://support.box.com/hc/en-us/articles/360043697254-Understanding-Item-Permissions), [shared-link access and roles](https://support.box.com/hc/en-us/articles/360043697094-Creating-Shared-Links) |
| Box-native file extensions excluded from coverage | [Box-native extensions](https://support.box.com/hc/en-us/articles/53715954102163-Expanded-file-support-for-Custom-Extract-Agents-in-Box-Extract) |
| `GET /2.0/files/{id}/content?version={version}`, redirect and retry | [Download API](https://developer.box.com/reference/get-files-id-content), [download a version](https://developer.box.com/guides/downloads/file-version), [download guide](https://developer.box.com/guides/downloads/file), [Box SDK retry configuration](https://github.com/box/box-node-sdk/blob/main/docs/configuration.md), [rate limits](https://developer.box.com/guides/api-calls/permissions-and-errors/rate-limits) |

The collaboration references list `marker` and describe `usemarker` in
its field text, but omit `usemarker` from the supported query parameters for
these endpoints. The connector and fake use the documented query parameters
and the marker-shaped response. Confirm that choice during live qualification.
