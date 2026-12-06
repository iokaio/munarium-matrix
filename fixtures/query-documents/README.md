# Fictional query-document fixture

This fixture has an immutable account definition and append-only events. The
first capture includes one event worth 10 USD; the second adds an event worth
20 USD. The joined section reports the `west` region; the events section reads
only event IDs and amounts. The account and events are fictional. The source
reader cannot select `private_note`.

The PostgreSQL integration test runs these source and SQL files with unique
fixture IDs and dates relative to the test's UTC run date. It seals evidence
and uploads both dated documents to a Server **test double**. It does not test
Server indexing or search. From the repository root, run the complete T0
PostgreSQL tier with Docker Desktop running:

```powershell
./test.ps1 -Postgres
```

For a manual capture, use a fresh disposable T0 PostgreSQL database initialized
with all files in [../t0/sql](../t0/sql). Run Matrix on the host with a control
and sync role sharing its store, and configure a compatible Server as the seal
and bulk-ingest peer. The reader URL must point at that database. For the
standard T0 credentials and a loopback port chosen for the fixture, set
`MATRIX_QUERY_DOCUMENT_TEST_READER` in the Matrix worker's environment:

```text
postgres://matrix_reader:matrix-reader-dev@127.0.0.1:5434/matrix
```

The source declaration uses the environment variable by reference; adjust the
port in the URL to the port actually assigned to your disposable database.
Apply [source.yaml](source.yaml), both contracts and [document.yaml](document.yaml)
with `mxctl apply -f`. Set `MUNARIUM_MATRIX_URL` and `MUNARIUM_MATRIX_TOKEN`
for the control endpoint. Using `psql` as the fixture administrator, apply the
first SQL file and wait for publication before adding the second:

```sh
psql -v ON_ERROR_STOP=1 -f fixtures/query-documents/first-slice.sql
mxctl query-documents run fictional-pipeline --slice 2026-09-30
mxctl query-documents slices fictional-pipeline
# Wait for 2026-09-30 to report published: true.
psql -v ON_ERROR_STOP=1 -f fixtures/query-documents/second-slice.sql
mxctl query-documents run fictional-pipeline --slice 2026-10-31
mxctl query-documents slices fictional-pipeline
```

Set the standard `psql` connection variables for the disposable fixture
administrator before running these commands. The dates must not be in the
future. The fixture's historical assertion depends on retaining the immutable
account and all append-only event rows; it would not be valid if those rows
were overwritten or deleted.

Expected paths are
`reports/fictional-pipeline/fictional-pipeline/2026-09-30.md` and
`reports/fictional-pipeline/fictional-pipeline/2026-10-31.md`. Each has two
sections with their own evidence IDs. The first includes 10 but not 20; the
second includes both. Neither exposes `private_note`. Evidence IDs, hashes,
snapshots and capture times are supplied by each run and are not fixed fixture
values. Configure a Server collection for the exclusive prefix and build and
activate its index before searching; see the [query-document guide](../../docs/guides/query-documents.md).
A real-Server, empty-Docker-to-search walkthrough has not yet been validated.
