# Fictional DynamoDB query fixture

This fixture creates two balance entries for `customer-1` in a disposable
DynamoDB Local table. [source.yaml](source.yaml) declares that table and its
typed projection; the [customer balance contract](../assets/valid/contract.dynamodb-customer-balance.yaml)
reads the entries and derives their total. For the seeded data, the contract's
verified question expects two rows and a total of `300`.

The following PowerShell commands exercise the fixture setup and local asset
validation. They require Docker Desktop with a Linux daemon, Python, and the
Rust toolchain. Port 18085 must be free. The emulator and Matrix must run on
the same host because the source endpoint is loopback-only.

```powershell
$fixtureName = 'matrix-dynamo-example-' + [guid]::NewGuid().ToString('N')
$fixtureImage = 'amazon/dynamodb-local@sha256:bc216b4351fab2299ed73511118405721ecc6e26d9a231344b08dc3e8bdddcaf'
docker run --rm -d --name $fixtureName -p '127.0.0.1:18085:8000' $fixtureImage -jar DynamoDBLocal.jar -inMemory -sharedDb
if ($LASTEXITCODE -ne 0) { throw 'Could not start the disposable emulator' }
try {
    py fixtures/dynamodb-query-document/seed.py
    if ($LASTEXITCODE -ne 0) { throw 'Fixture setup failed' }
    cargo run -q -p munarium-matrix-cli -- validate -f fixtures/dynamodb-query-document/source.yaml
    if ($LASTEXITCODE -ne 0) { throw 'DataSource validation failed' }
    cargo run -q -p munarium-matrix-cli -- validate -f fixtures/assets/valid/contract.dynamodb-customer-balance.yaml
    if ($LASTEXITCODE -ne 0) { throw 'QueryContract validation failed' }
} finally {
    docker stop $fixtureName
}
```

The setup prints `Created Inventory with two fictional balance entries.` and
each validation ends with `valid`. The seeder refuses a non-loopback endpoint
and an existing table; it does not reset or overwrite a table. The adapter's
opt-in DynamoDB Local test runs this seeder, executes the contract's verified
question through the worker, and seals evidence to a mock Server:

```powershell
cargo test -p munarium-matrix-adapter-dynamodb --lib dynamodb_local_executes_paginated_partiql_with_typed_results -- --ignored --nocapture
```

This fixture does not itself start Matrix or a real Server, publish a query
document, or prove search indexing. Those steps require the query-document
integration. The source does not declare preserved history, so a date filter
over its current items is suitable for capture now, not a historical backfill.
