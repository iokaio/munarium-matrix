# Amazon DynamoDB

The DynamoDB adapter implements Matrix Mode A for a single DynamoDB table.
Use `spec.adapter: dynamodb` in a `DataSource`. The Matrix binary registers the
adapter at startup. Hosts that omit that registration still accept the
declaration and refuse execution as `adapter_not_available`.
[Example DataSource](../../fixtures/assets/valid/dynamodb-datasource.yaml).

## Table and projection

Set `connection.region`, `sync.entity.table`, and `sync.projection`.
List each top-level attribute in `connection.attributes` in projection order,
with its DynamoDB `kind` and typed Matrix `column`. Attribute names are case
sensitive. Declare both the
partition key and any sort key, in that order, as non-null attributes.
`DescribeTable` verifies the key names and DynamoDB types.

| DynamoDB tag | Matrix type |
|---|---|
| `S`, `B`, `BOOL` | `string`, `bytes`, `bool`, respectively |
| `N` | `int64` or `decimal` at a declared scale |
| `NULL` | Null in a nullable column. A missing nullable attribute also produces null. |
| `M`, `L` | `json`. Nested DynamoDB tags distinguish numbers, strings, bytes, lists, and sets. |
| `SS`, `NS`, `BS` | `array` with elements of type `string`, `int64` or `decimal`, and `bytes`, respectively |

Sets have deterministic ordering in the output. DynamoDB supports up to 38
significant digits. Matrix's `rust_decimal` representation has a 96-bit
coefficient and a maximum scale of 28. A value outside that range, one that
would round at its declared scale, or an unexpected tag causes a typed refusal
that names the attribute. The schema fingerprint includes the declared
projection, column metadata, and key order.

## Scans, checkpoints, and coverage

A snapshot walks the table with paginated `Scan`. Set `connection.consistentRead` for
strongly consistent item reads. DynamoDB provides no point-in-time isolation
across the scan, so Matrix emits no native snapshot marker or source time-travel
claim. Set `connection.segments` to 1 for a sequential scan or 2–16 to
evaluate multiple segments concurrently within the batch limits.

Each adapter batch reports the items returned and the number DynamoDB evaluated and
filtered out. A continuation remains active while any segment has pages left,
including when a page returns zero items. Persist the returned checkpoint after
committing the batch. Resuming uses each segment's `LastEvaluatedKey` as that
segment's `ExclusiveStartKey`. Replaying a batch against a stable table reproduces
its row identities. Concurrent writes can change results from a repeated scan.
A completed checkpoint clears its cursors so the next run can start a new scan.
The Matrix scheduler advances one batch per run. Its current evidence describes
the run's row count. It labels exclusions as row-limit exclusions, including
items excluded by a DynamoDB watermark filter. Use adapter batch counts for
the filtering breakdown until worker coverage reporting is qualified.

Watermark mode filters on a declared, non-null `S` or `N` attribute. Configure
an optional tie break of the same supported types and require one for an
exclusive boundary. The source writer must maintain a monotonic comparison
key for new and changed items. The adapter holds the starting boundary fixed
until all segments finish, then promotes the greatest pair observed. The
watermark filter **still scans the whole table**. Read capacity is charged
for evaluated items before the filter, and strongly consistent reads consume
more capacity.

DynamoDB Scan provides no deletion or item ACL events. Discovering an absent
key requires comparing two full scans. The adapter emits no tombstone and
provides no deletion or ACL lag bound. Coverage freshness depends on scan
cadence and duration. DynamoDB Streams and export to S3 are future design
options. Mode B returns `not_covered`. PartiQL needs a separate decision.

## AWS access

Grant the process role only `dynamodb:Scan` and `dynamodb:DescribeTable` on the
declared table ARN. One adapter uses one ambient AWS identity. DynamoDB
`DescribeTable` verifies the table key, and the operator controls the IAM grant.
Matrix refuses declarations that require it to prove read-only IAM privileges,
non-ownership, or row-level authorization from DynamoDB. The example explicitly
waives those IAM posture checks and uses a single `source_native` collection.
All DynamoDB sources in the process share its IAM grant. The factory refuses
multiple configured Matrix tenants. Use separate Matrix instances and database
scopes for tenants with distinct AWS permissions. Matrix sends only
`DescribeTable` and `Scan` to DynamoDB in production.

Credential selection checks web identity first. Set `AWS_WEB_IDENTITY_TOKEN_FILE`
and `AWS_ROLE_ARN` or use EKS IRSA, which supplies them. `AWS_ROLE_SESSION_NAME`
is optional. The adapter sends an unsigned `AssumeRoleWithWebIdentity` request to
regional STS and refreshes its cached session before expiry. An incomplete or
failed web identity configuration produces a refusal. With no web identity,
the adapter accepts `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, and optional
`AWS_SESSION_TOKEN`. Explicit container credentials configuration is refused.
EC2 instance metadata, shared profiles, and class-specific credential
references are unsupported.

Allowlist the exact regional DynamoDB hostname in `egress.allowHosts`. Add the
regional STS hostname when using web identity. The adapter uses HTTPS for AWS,
disables redirects and proxies, and checks resolution for private addresses
unless `allowPrivateRanges` is enabled. DynamoDB requests use AWS Signature
Version 4. The adapter retries the two documented throttle exceptions with
at most four retries and jittered exponential backoff.

## Local qualification

The default crate tests use fictional values and an Axum fake. The official
DynamoDB Local tier is opt-in. It seeds a disposable in-memory database,
binds a dynamically allocated loopback port, and removes its test container.
The test prints a skip reason if Docker is unavailable.

```powershell
$env:CARGO_BUILD_JOBS = '1'
$env:RUST_TEST_THREADS = '2'
cargo test -p munarium-matrix-adapter-dynamodb
cargo test -p munarium-matrix-adapter-dynamodb dynamodb_local -- --ignored --nocapture
```

DynamoDB Local 3.3.2 pins `sha256:bc216b4351fab2299ed73511118405721ecc6e26d9a231344b08dc3e8bdddcaf`
on amd64 and `sha256:446231fef0b932e294c58f308f83ba8a582eb87837c3d4a45b25a7994c623c93`
on arm64. Local qualification covers protocol behavior. Live IAM, throughput,
and fleet coverage are unverified.

## Documentation basis

Checked on 2026-12-03.

- `Scan` request and response, continuation, read consistency, filters,
  projection aliases, parallel segments, and read-capacity cost.
  [Scan API](https://docs.aws.amazon.com/amazondynamodb/latest/APIReference/API_Scan.html),
  [Scanning tables](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/Scan.html),
  [Expressions](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/Expressions.OperatorsAndFunctions.html),
  [Expression aliases](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/Expressions.ExpressionAttributeNames.html).
- `DescribeTable` request and response and the table-scoped IAM actions.
  [DescribeTable API](https://docs.aws.amazon.com/amazondynamodb/latest/APIReference/API_DescribeTable.html),
  [DynamoDB IAM actions](https://docs.aws.amazon.com/service-authorization/latest/reference/list_dynamodb.html).
- Typed values, numeric precision, JSON protocol, and throttling responses.
  [AttributeValue API](https://docs.aws.amazon.com/amazondynamodb/latest/APIReference/API_AttributeValue.html),
  [DynamoDB types](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/HowItWorks.NamingRulesDataTypes.html),
  [Low-level API](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/Programming.LowLevelAPI.html),
  [Error handling](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/Programming.Errors.html),
  [Matrix's decimal representation](https://docs.rs/rust_decimal/1.42.1/rust_decimal/struct.Decimal.html).
- Regional hosts, web identity exchange, and signing.
  [DynamoDB endpoints](https://docs.aws.amazon.com/general/latest/gr/ddb.html),
  [STS endpoints](https://docs.aws.amazon.com/general/latest/gr/sts.html),
  [AssumeRoleWithWebIdentity API](https://docs.aws.amazon.com/STS/latest/APIReference/API_AssumeRoleWithWebIdentity.html),
  [AWS Query protocol](https://docs.aws.amazon.com/IAM/latest/UserGuide/programming.html),
  [AWS web identity environment](https://docs.aws.amazon.com/sdkref/latest/guide/access-assume-role-web.html),
  [AWS static credential environment](https://docs.aws.amazon.com/sdkref/latest/guide/feature-static-credentials.html),
  [SigV4 canonical request](https://docs.aws.amazon.com/IAM/latest/UserGuide/reference_sigv-create-signed-request.html),
  [Standard POST vector](https://raw.githubusercontent.com/awslabs/aws-c-auth/main/tests/aws-signing-test-suite/v4/post-vanilla/header-signature.txt),
  [Header-case POST vector](https://raw.githubusercontent.com/awslabs/aws-c-auth/main/tests/aws-signing-test-suite/v4/post-header-value-case/header-signature.txt).
- Local tier setup and its test-only write calls.
  [DynamoDB Local setup](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/DynamoDBLocal.DownloadingAndRunning.html),
  [DynamoDB Local behavior](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/DynamoDBLocal.UsageNotes.html),
  [Official image tags](https://hub.docker.com/r/amazon/dynamodb-local/tags),
  [CreateTable API](https://docs.aws.amazon.com/amazondynamodb/latest/APIReference/API_CreateTable.html),
  [PutItem API](https://docs.aws.amazon.com/amazondynamodb/latest/APIReference/API_PutItem.html).
- Future design options.
  [DynamoDB Streams](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/Streams.html),
  [Export to S3](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/S3DataExport.HowItWorks.html),
  [PartiQL ExecuteStatement](https://docs.aws.amazon.com/amazondynamodb/latest/APIReference/API_ExecuteStatement.html).
