# Object-store document sources

The `munarium-matrix-docsource-objstore` crate reads documents from one Azure
Blob container (`azblob`), Amazon S3 bucket (`s3`) or Google Cloud Storage
bucket (`gcs`). The constructor takes a Matrix tenant and source namespace,
the cloud location, one directory prefix, the egress `allowHosts` and one
Matrix authorization class. The library is ready for registry integration.
Asset registration and scheduling depend on the document-source worker.

## Set up access

Give the connector a dedicated cloud identity and grant access to the smallest
container or bucket scope that lets it enumerate and read the configured
prefix. A prefix such as `exports/` covers descendants of that directory.
An empty prefix covers the whole container or bucket. Preserve the namespace
and persisted cursor between syncs.

| Source | Identity and grant | Data host for `allowHosts` |
|---|---|---|
| Azure Blob | Grant **Storage Blob Data Reader** on the container. Container Apps and App Service managed identity use `IDENTITY_ENDPOINT` and `IDENTITY_HEADER` with API version `2019-08-01`. Azure VM IMDS is the fallback. Set `AZURE_CLIENT_ID` for a user-assigned identity. Workload identity uses `AZURE_CLIENT_ID`, `AZURE_TENANT_ID` and `AZURE_FEDERATED_TOKEN_FILE`. | `<account>.blob.core.windows.net` |
| Amazon S3 | Grant `s3:ListBucket` on the bucket, with an `s3:prefix` condition when possible, and `s3:GetObject` on the covered keys. Supply a region. The connector checks web identity (`AWS_ROLE_ARN`, `AWS_WEB_IDENTITY_TOKEN_FILE`, optional `AWS_ROLE_SESSION_NAME`), ECS task credentials (`AWS_CONTAINER_CREDENTIALS_RELATIVE_URI`), EKS Pod Identity (`AWS_CONTAINER_CREDENTIALS_FULL_URI` and `AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE`), then EC2 IMDSv2. A configured container endpoint also accepts `AWS_CONTAINER_AUTHORIZATION_TOKEN` when the file variable is absent. | `s3.amazonaws.com` for `us-east-1`, otherwise `s3.<region>.amazonaws.com` |
| Google Cloud Storage | Grant `roles/storage.objectViewer` on the bucket. Use the metadata server for Compute Engine or GKE Workload Identity Federation, or exchange a projected OIDC token for a federated principal with a direct bucket grant. An optional service-account key uses an `env:NAME` or `file:PATH` reference. Key and direct federation token requests use `devstorage.read_only`. For Compute Engine metadata, provision an instance with the Cloud Storage read-only access scope. | `storage.googleapis.com` |

Include the selected credential host in `allowHosts` as well. Azure uses
`login.microsoftonline.com` by default for workload identity, or the host in
`AZURE_AUTHORITY_HOST`, and the platform identity endpoint for managed
identity. S3 uses `sts.<region>.amazonaws.com`, the configured container
credential endpoint, `169.254.170.2` for ECS relative URIs or
`169.254.169.254` for EC2. For EKS Pod Identity, use `169.254.170.23`
or `[fd00:ec2::23]` for the corresponding address family. GCS uses `metadata.google.internal`,
`sts.googleapis.com` or `oauth2.googleapis.com`. The connector uses HTTPS
for cloud data, permits HTTP on selected local identity routes, and blocks
redirects and requests to other hosts.

The probe confirms that a listing succeeds. Effective cloud permissions are
verified by the operator through the grants above. The connector issues
only GET and HEAD requests to data endpoints. Identity token requests can
also use POST, or PUT for the IMDSv2 session token.

## Coverage, deletion and access

Each scan enumerates the configured prefix in full and emits the current
documents as upserts. The listing is paged across independent requests, so
concurrent changes can appear on a later scan. A denied, interrupted or
malformed page leaves the cursor at its previous position. A new scan starts
at the beginning of the prefix after a terminal page.

Deletion detection is unavailable with the current worker interface. A
change of key appears as an upsert for the new key. The planned worker pass
API will compare a completed listing with durable item state. Until that
integration, there is no deletion propagation or lag bound.

The connector uses the key as the document identity within the source. It
checks metadata and downloads with `If-Match`. A successful conditional read
proves the listed version. If the response includes an ETag, the connector
checks that it agrees. The returned media type comes from object metadata and
the bytes stay in their original format. The connector reports individual
skips for incomplete metadata, unrepresentable paths, unpinnable versions,
unsupported media types and content encodings other than identity. The cursor
stores the provider's opaque paging token and a source-scope binding. The
connector passes the token back to the same configured prefix and refuses
serialized cursors over 64 KiB.

ACL support is **none**. Assign every object under a prefix to the same
configured Matrix class. The connector reads neither IAM nor bucket,
container or per-object access policies and emits no source principals.
There is no ACL lag bound. A source-side permission change can deny a
connector read, but it produces no per-object ACL event.

The connector retries transient HTTP failures up to twice, using exponential
backoff with jitter within the operation deadline. It waits for `Retry-After`
or Azure's `x-ms-retry-after-ms` when supplied. If the delay would exceed the
deadline, the connector returns it to the caller. A final throttling response
without a delay returns one second. Retry the page from its current cursor.
The connector refreshes credentials and retries once after an HTTP 401 or a
recognized S3 expired-credential error.

The connector uses Azure public Blob endpoints, general-purpose S3 buckets
in the standard AWS partition, and the GCS XML API. Scope binds the configured
endpoint, namespace, prefix and class. Use narrowly scoped credentials when a
bucket name could be reassigned. Historical versions, provider-side ACL
reconciliation, S3 directory buckets and GCS service account impersonation
are outside this connector's coverage.

## Local verification

Run the provider-shaped Axum tests with
`cargo test -p munarium-matrix-docsource-objstore`. Run the optional emulator
tiers with `cargo test -p munarium-matrix-docsource-objstore tests::emulator -- --ignored --nocapture --test-threads=1`.
The Docker tests seed disposable loopback-only stores and remove their
containers on exit. Azurite and MinIO exercise listing, downloads, and a
fresh snapshot after an object is removed. The pinned fake-gcs-server omits
the required XML `IsTruncated`
field, so its tier checks that the connector refuses the listing and
exercises fetch and disappearance separately. The Axum fixtures exercise
GCS snapshot pagination with the documented XML. Cloud IAM and
hosted-account behavior require separate live qualification.

## Documentation basis

The following sources were checked on **2026-12-03**.

| Calls or behavior | Published references |
|---|---|
| Azure container listing, blob metadata and bytes, conditional headers | [List Blobs](https://learn.microsoft.com/en-us/rest/api/storageservices/list-blobs), [Get Blob Properties](https://learn.microsoft.com/en-us/rest/api/storageservices/get-blob-properties), [Get Blob](https://learn.microsoft.com/en-us/rest/api/storageservices/get-blob), [conditional headers](https://learn.microsoft.com/en-us/rest/api/storageservices/specifying-conditional-headers-for-blob-service-operations) |
| Azure managed identity and workload token exchange | [Container Apps managed identity](https://learn.microsoft.com/en-us/azure/container-apps/managed-identity), [App Service managed identity](https://learn.microsoft.com/en-us/azure/app-service/overview-managed-identity#rest-endpoint-reference), [VM managed identity token](https://learn.microsoft.com/en-us/entra/identity/managed-identities-azure-resources/how-to-use-vm-token), [AKS Workload ID](https://learn.microsoft.com/en-us/azure/aks/workload-identity-overview), [client credentials with a federated assertion](https://learn.microsoft.com/en-us/entra/identity-platform/v2-oauth2-client-creds-grant-flow) |
| Azure throttling and local emulator | [Storage REST error codes](https://learn.microsoft.com/rest/api/storageservices/common-rest-api-error-codes), [Blob Storage retry policy](https://learn.microsoft.com/en-us/azure/storage/blobs/storage-retry-policy), [Azure SDK retry headers](https://github.com/Azure/azure-sdk-for-js/blob/main/sdk/core/core-rest-pipeline/CHANGELOG.md), [Azurite](https://learn.microsoft.com/en-us/azure/storage/common/storage-use-azurite) |
| S3 bucket listing, object metadata and bytes, throttling | [ListObjectsV2](https://docs.aws.amazon.com/AmazonS3/latest/API/API_ListObjectsV2.html), [HeadObject](https://docs.aws.amazon.com/AmazonS3/latest/API/API_HeadObject.html), [GetObject](https://docs.aws.amazon.com/AmazonS3/latest/API/API_GetObject.html), [S3 error codes](https://docs.aws.amazon.com/AmazonS3/latest/API/API_Error.html), [AWS retry behavior](https://docs.aws.amazon.com/sdkref/latest/guide/feature-retry-behavior.html) |
| AWS credential exchanges | [AssumeRoleWithWebIdentity](https://docs.aws.amazon.com/STS/latest/APIReference/API_AssumeRoleWithWebIdentity.html), [container credential endpoint](https://docs.aws.amazon.com/sdkref/latest/guide/feature-container-credentials.html), [EKS Pod Identity Agent](https://docs.aws.amazon.com/eks/latest/userguide/pod-id-agent-setup.html), [IMDSv2](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/configuring-instance-metadata-service.html), [instance role credentials](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/instance-metadata-security-credentials.html) |
| GCS XML listing, metadata and download | [List objects](https://docs.cloud.google.com/storage/docs/xml-api/get-bucket-list), [HEAD object](https://docs.cloud.google.com/storage/docs/xml-api/head-object), [Download an object](https://docs.cloud.google.com/storage/docs/xml-api/get-object-download), [XML request and response headers](https://docs.cloud.google.com/storage/docs/xml-api/reference-headers), [transcoding](https://docs.cloud.google.com/storage/docs/transcoding), [retry strategy](https://docs.cloud.google.com/storage/docs/retry-strategy) |
| GCS credentials and authorization | [Compute Engine metadata tokens](https://docs.cloud.google.com/compute/docs/access/authenticate-workloads), [GKE Workload Identity Federation](https://docs.cloud.google.com/kubernetes-engine/docs/how-to/workload-identity), [STS token exchange](https://cloud.google.com/iam/docs/reference/sts/rest/v1/TopLevel/token), [service-account OAuth](https://developers.google.com/identity/protocols/oauth2/service-account), [Cloud Storage IAM roles](https://docs.cloud.google.com/storage/docs/access-control/iam-roles) |
| Local S3 and GCS emulation | [MinIO cluster write probe](https://github.com/minio/minio/blob/master/docs/metrics/healthcheck/README.md), [fake-gcs-server](https://github.com/fsouza/fake-gcs-server) |
