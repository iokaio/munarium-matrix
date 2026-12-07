<!-- SPDX-License-Identifier: Apache-2.0 -->
# 1.5.3 console review (input to the 1.6.0 plan)

This document records what Matrix's web UI, the `/admin` operator console,
looks like and does in the published 1.5.3 image. It is an input to the
[unified console plan for 1.6.0](https://github.com/iokaio/munarium/blob/docs/unified-console-plan-1.6.0/server/docs/design/unified-console-1.6.0/README.md)
in the Server repository. That link points at an unmerged branch and will be
pinned to the merge commit once the plan lands.

The maintainer has decided that **the Matrix console is removed in 1.6.0**
and that the Server console becomes the single operator UI for Server,
Matrix and Lens. This page is therefore a record of what the Server console
must replace. The section
[What 1.6.0 does with this console](#what-160-does-with-this-console)
replaces the earlier sign-in plan and candidate list. The folder keeps its
original name so that existing links still work.

The companion review of Munarium Server's `/admin` console is in
`iokaio/munarium` as
[`server/docs/design/console-ui-1.5.4/README.md`](https://github.com/iokaio/munarium/blob/docs/unified-console-plan-1.6.0/server/docs/design/console-ui-1.5.4/README.md),
on the same unmerged branch.

## Scope

- **In scope:** every page and action under `/admin` that the 1.5.3 image
  serves, captured from a real browser; the console's stack and source; the
  operator tasks the console does not cover.
- **Out of scope:** the REST, gRPC and MCP planes themselves; Munarium
  Server's own console (`/admin/matrix` there); any change to code. The
  console's behaviour is described in the
  [operator console guide](../../guides/admin-ui.md) and its threat model in
  [security/admin-ui.md](../../security/admin-ui.md). This page does not
  repeat them.

## Capture method

| Fact | Value |
|---|---|
| Image | `docker.io/iokaio/munarium-matrix@sha256:87f90cd6e427bc3fa136209ec796925295df48925a57d2cae09c27d7bdb93c2a` (`/version` reported `1.5.3`, contract `0.1.0`) |
| Source read | `main` at `a4ed512` |
| Date | 2026-12-07 |
| Topology | One disposable Compose project: Matrix with role `all`, plus `pgvector/pgvector:pg16` initialised with the repository's own `fixtures/t0/sql` files (01, 02, 05, 06). Loopback ports only. **No Munarium Server** was configured. |
| Credentials | Freshly generated, test-only static tokens (one each of `rw`, `ro` and `mgmt`), discarded with the stack. None appears in any screenshot. |
| Data | Fictional fixtures only: the `crm` DataSource from `fixtures/assets/valid/datasource.crm.yaml`, pointed at the fixture database; the contracts `open-pipeline-by-region@3` and `captable-holdings@1`; the DataView `pipeline-by-region@2`; and the ClaimMapping `captable-holdings@1`. One sync and one reconcile pass were enqueued through `/v1`. |
| Browser | Playwright with Chromium, light colour scheme. Desktop shots at 1440×900, full page. The overview was also taken at 390×844 (phone) and with `prefers-color-scheme: dark`. |
| Console checks | Every page was checked for `<script>` tags and browser console errors. None were found on any page. |

Pages 15 to 20 were produced by submitting the console's own forms. In
order, those forms were a probe, an introspect seed, validate-and-diff of a
`v4` draft of `open-pipeline-by-region`, export, and apply in place under
the fictional decision id `dec-ui-capture-0001`.

## Does a UI exist?

Yes. Matrix serves a complete operator console at `/admin` from the Matrix
binary itself, on the `control` and `all` roles. Setting
`MUNARIUM_MATRIX_ADMIN=disabled` removes it. It has three halves:

- **Observe:** overview, sources, runs, journal, verification, mappings and
  registry. All of these are reads against the store, and none of them sends
  traffic to a source.
- **Operate:** probe, introspect and sync on a source; verify on a contract;
  run, promote and demote on a mapping. Every one of these runs the same `op_*`
  function that `/v1` runs, using an **rw token typed into the form for each
  submission**. The journal records these actions with `via: admin-ui`.
- **Configure:** the author page. It seeds a contract draft from an
  introspect, validates the draft with the service's own validators, diffs it
  against the applied version, and then either exports a bundle to commit
  (the default) or applies it in place, which raises a *drifted from git*
  flag.

You sign in with a `mgmt` token, either on the login form (which sets an
HttpOnly, `SameSite=Strict` cookie scoped to `/admin`) or with
`Authorization: Bearer`. A `ro` or `rw` token cannot sign in.

## Page inventory

| # | Page | URL path | Screenshot |
|---|---|---|---|
| 01 | Login | `/admin/login` (anonymous `/admin` redirects here) | [01-login.png](screenshots/01-login.png) |
| 02 | Login, wrong token | `POST /admin/login` | [02-login-invalid.png](screenshots/02-login-invalid.png) |
| 03 | Overview | `/admin` | [03-overview.png](screenshots/03-overview.png) |
| 04 | Sources | `/admin/sources` | [04-sources.png](screenshots/04-sources.png) |
| 05 | A source | `/admin/sources/crm` | [05-source-crm.png](screenshots/05-source-crm.png) |
| 06 | Runs and checkpoints | `/admin/runs` | [06-runs.png](screenshots/06-runs.png) |
| 07 | Journal | `/admin/journal` | [07-journal.png](screenshots/07-journal.png) |
| 08 | Journal, refusals only | `/admin/journal?refusals=1` | [08-journal-refusals.png](screenshots/08-journal-refusals.png) |
| 09 | Verification | `/admin/verification` | [09-verification.png](screenshots/09-verification.png) |
| 10 | Mappings | `/admin/mappings` | [10-mappings.png](screenshots/10-mappings.png) |
| 11 | A mapping | `/admin/mappings/captable-holdings` | [11-mapping-captable.png](screenshots/11-mapping-captable.png) |
| 12 | Registry | `/admin/registry` | [12-registry.png](screenshots/12-registry.png) |
| 13 | A registry asset | `/admin/registry/contracts/open-pipeline-by-region` | [13-registry-contract.png](screenshots/13-registry-contract.png) |
| 14 | Author | `/admin/author` | [14-author.png](screenshots/14-author.png) |
| 15 | Probe result | `POST /admin/sources/crm/probe` | [15-probe-result.png](screenshots/15-probe-result.png) |
| 16 | Author, introspect seed | `POST /admin/author` (seed) | [16-author-introspect.png](screenshots/16-author-introspect.png) |
| 17 | Author, validate and diff | `POST /admin/author` (draft) | [17-author-validate-diff.png](screenshots/17-author-validate-diff.png) |
| 18 | Export | `POST /admin/author/export` | [18-author-export.png](screenshots/18-author-export.png) |
| 19 | Apply in place | `POST /admin/author/apply` | [19-author-apply-in-place.png](screenshots/19-author-apply-in-place.png) |
| 20 | Registry, drifted | `/admin/registry` after 19 | [20-registry-drifted.png](screenshots/20-registry-drifted.png) |
| 21 | Overview, 390×844 | `/admin` | [21-overview-mobile.png](screenshots/21-overview-mobile.png) |
| 22 | Overview, dark preference | `/admin` | [22-overview-dark.png](screenshots/22-overview-dark.png) |

The following routes were not captured: `/admin/registry/{kind}/{name}` for
the other kinds (they use the same layout as 13), and the verify, sync, run,
promote and demote result pages (they use the same outcome layout as 15).

## Per-page observations

### 01–02 Login

![Login](screenshots/01-login.png)

- The form is minimal and has one field. A wrong token gets "invalid token",
  and an `rw` or `ro` token gets "not a management (mgmt) token", so the
  operator learns which role is needed.
- **Design note:** the cookie value is the mgmt token itself. There is no
  server-side session, no expiry beyond the browser session and no way to
  revoke one browser short of rotating the token. The source
  documents this as deliberate ("the credential IS the session", in `admin/mod.rs`).

### 03 Overview

![Overview](screenshots/03-overview.png)

- **Defect: the queues panel fails as soon as a job exists.** It shows a raw
  database error: `error occurred while decoding column 3: mismatched types;
  Rust type Option<f64> (as SQL type FLOAT8) is not compatible with SQL type
  NUMERIC`. The cause is in `MatrixStore::queue_depth`
  (`src/munarium-matrix-store/src/reports.rs`). In PostgreSQL 14 and later,
  `EXTRACT(EPOCH FROM …)` returns `numeric`, while the query decodes it as
  `f64`. An empty queue shows "nothing queued", so the defect only appears in
  exactly the state the panel exists to show. Casting with `::float8` in the
  SQL would fix it. The page tests did not catch it, probably because their
  runs had no queued job when the page rendered. That cause is inferred, not
  verified.
- The panel shows the raw store error text, including Rust type names, to
  the operator. That output is useful for diagnosis but does not suit an
  operator page.
- **Misleading badge:** with no Server configured, the "server" row shows
  `— (targets 1.5.2)` with a red **drifted** badge, while the lockstep row
  says `unknown`. Every value other than `exact` is badged "drifted", so a
  deployment that has no server looks broken rather than unconfigured.
- Activity counts were correct: 5 applies (6 after page 19), 1
  schedule_sync and 1 schedule_reconcile. Refusals showed "none in this
  window", even though both enqueued jobs had been refused (see 06).
- Content is capped at 1100 px, so a 1440 px window leaves about a quarter of
  the width empty. Tables and labels are readable.

### 04 Sources

- Lists name, version, adapter and host. The page says it measures
  registration, not reachability. There is no status column: last sync,
  checkpoint age and last probe outcome are all missing. To see anything
  about health, an operator must open each source.
- Only `DataSource` assets appear. **Document sources** (`folder`, Box,
  Confluence, Dropbox, Google Drive, Microsoft Graph, object store), which
  1.5 added, appear nowhere in the console.

### 05 A source

![Source page](screenshots/05-source-crm.png)

- The three actions (probe, introspect, sync now) sit on one line. Each has
  its own unlabelled "rw token" box, so the operator types the same token up
  to three times and must tell which box belongs to which button.
- The applied YAML takes most of the page. It is displayed verbatim,
  including the fixture's comments, and the checkpoints and recent syncs sit
  below it. On a long asset, the operational state is below the fold.
- "Checkpoints: none — this source has never completed a sync" was true. The
  page does not say that a sync **was** enqueued and refused. That
  information was only in the container log.

### 06 Runs and checkpoints

- Both sections were empty. The sync job enqueued through `/v1` had been
  refused (`source_unavailable`: `MUNARIUM_MATRIX_SERVER_URL` is unset), and
  the refusal is visible **only in the container log**. It is not shown as a
  run, it is not in the journal, and it is not among the overview's
  refusals. The reconcile job for the mapping was refused the same way, and
  page 11 still says "no completed run to measure — run it in shadow first".
- There is no job list. Once a job is queued, the operator cannot see it,
  its state or its error.

### 07–08 Journal

![Journal](screenshots/07-journal.png)

- Shows when, kind, source, asset, outcome, refusal, via, actor, took and
  evidence. The `all · refusals` filter works. The "via" column correctly
  showed `admin-ui` for the apply in place (19).
- Timestamps are full Postgres text with microseconds and `+00`. That is
  precise but hard to scan. The "actor" and "took" columns were empty on
  every row.
- **Refused synchronous operations are not journaled.** The probe,
  introspect and verify calls (through `/v1` and through the console's own
  probe form) were all refused, and none of them produced a row. The
  refusals view (08) was therefore empty. The result page for page 15 says
  "the journal row for this action carries `via: admin-ui`", but no such
  row exists for a refused probe.
- There is no paging control, no time window and no filter by source or
  asset in the UI. The handler supports `kind` and `source` query
  parameters, but the page offers no control for either.

### 09 Verification

- Lists contracts, each with an rw-token box and a "verify now" button
  (role `all`). The "views: last verification on record" section was empty.
  The applied DataView `pipeline-by-region@2` is not listed with a verify
  button: **verify exists only for QueryContracts**, although `/v1` also
  serves verify for metric views and data views.
- No column shows the last verification time or outcome per contract.

### 10–11 Mappings

![Mapping](screenshots/11-mapping-captable.png)

- The list and detail pages are clear: declared mode, state badge, authority
  scopes, decision and gates. The detail page puts the reason the gates are
  empty in words ("no completed run to measure").
- "Run a pass" and "promote" share one row. Promote needs an rw token, a
  decision id and a reason in three unlabelled boxes, so the row is easy to
  misread. Demote was not offered because the mapping is in shadow.
- There is no rollback action and no gate history, although `/v1` serves
  both (`/v1/mappings/{name}/rollback`, `/gate-history`). The demote note
  points the operator to `mxctl mappings rollback`.

### 12–13 Registry

![Registry](screenshots/12-registry.png)

- Lists every applied version per kind, with a byte hash, the applied time
  and a git (drift) column. Hashes are truncated in the list and shown in
  full on the asset page.
- The asset page shows the YAML, a version table and, when there is a
  previous version, a diff. Nothing on it is editable, which is by design.
- **Kinds missing:** the registry covers DataSource, QueryContract,
  MetricView, DataView and ClaimMapping. **DocumentSource and QueryDocument
  assets are not browsable** (see `KINDS` in `configure.rs`).

### 14, 16 Author: seeding

- The seed form introspects a chosen source. In this deployment it failed
  with the server-URL message (16), because the role was `all` and had no
  Server. The textarea stays empty and the message appears at the bottom of
  the page, below the empty draft, so a first-time user may miss it.

### 17 Author: validate and diff

![Validate and diff](screenshots/17-author-validate-diff.png)

- Validation said "ok, no findings". The diff marked exactly the two changed
  lines (`version: 3 → 4`, `timeoutMs: 6000 → 5000`).
- **The diff is the whole file.** Unchanged lines are not collapsed, so two
  changed lines sit inside about 70 lines of context. On a large asset the
  changes are hard to find.
- The textarea has a fixed height of 22 rows and no line numbers. A finding
  that names a line cannot be located without counting.
- The page then offers "export a bundle to commit" next to an rw token box,
  a decision id box and "apply in place" (styled as the danger action). That
  ordering follows the GitOps-first rule.

### 18 Export

- Shows the file name, its full YAML and a `sha256` manifest line, with
  instructions to commit both. **Nothing is downloadable**. The operator
  copies text from the page. The operator console guide calls export "the
  default", and copy-and-paste of a long YAML file is the weakest step in
  that loop.

### 19–20 Apply in place and drift

![Registry drifted](screenshots/20-registry-drifted.png)

- The apply result names the asset, the drift and the decision id. The
  registry then shows a banner and a per-row **drifted decision
  `dec-ui-capture-0001`** badge, as the guide describes.
- The banner time (journal time) and the row's applied time differ by about
  half a second. That is harmless, but the page does not say which time is
  which.

### 21 Phone width (390×844)

![Overview at 390 px](screenshots/21-overview-mobile.png)

- The page works at phone width. The nav wraps onto two lines, and the
  tables fit because they only have two or three columns. Wider tables
  (journal, registry) were not checked at this width.

### 22 Dark preference

- **There is no dark theme.** With `prefers-color-scheme: dark`, the
  rendering is identical to the light one (compare 03 and 22).

### Across all pages

- No page carries a `<script>`, and the browser logged no console errors.
  That matches the zero-JavaScript posture.
- Every write form asks for the rw token again on each submission. The
  security posture requires this, but the forms neither label the box nor
  say which action it belongs to.
- No page refreshes itself, so queue and run state needs a manual reload.
  Without JavaScript, a `<meta http-equiv="refresh">` on observe pages would
  be the only option.
- Lower-case page titles and nav entries are used throughout. That is
  consistent, but some headings read like keys rather than titles.

## Tech stack and source locations

- **Rendering:** server-rendered HTML strings built with `format!` in Rust,
  served by axum handlers in the Matrix binary. There is no template engine,
  no JavaScript, no external CSS and no CDN. One inline stylesheet
  (`chrome::STYLE`) uses CSS variables and a system font stack, and inline
  SVG is used for badges.
- **Security headers on every response:** CSP `default-src 'self'` with no
  script source, `frame-ancestors 'none'`, `X-Frame-Options: DENY`,
  `Referrer-Policy: same-origin` and `Cache-Control: no-store`.
- **CSRF:** a stateless synchronizer token, HMAC-shaped over a per-process
  boot secret and the credential, plus an Origin/Host check on writes. A
  view-only mode removes every button when a proxy sends
  `X-Munarium-Admin-View-Only`.

| File | Lines | What it holds |
|---|---|---|
| [`src/munarium-matrix-server/src/admin/mod.rs`](../../../src/munarium-matrix-server/src/admin/mod.rs) | 593 | Router, nav, auth (bearer or cookie), CSRF, Origin check, security headers, login and logout |
| [`src/munarium-matrix-server/src/admin/chrome.rs`](../../../src/munarium-matrix-server/src/admin/chrome.rs) | 319 | Stylesheet, escaping, table, key-value and badge helpers |
| [`src/munarium-matrix-server/src/admin/observe.rs`](../../../src/munarium-matrix-server/src/admin/observe.rs) | 752 | Overview, sources, source, runs, journal, verification, mappings, mapping |
| [`src/munarium-matrix-server/src/admin/operate.rs`](../../../src/munarium-matrix-server/src/admin/operate.rs) | 391 | Probe, introspect, sync, verify, run, promote, demote |
| [`src/munarium-matrix-server/src/admin/configure.rs`](../../../src/munarium-matrix-server/src/admin/configure.rs) | 639 | Registry, asset, author, draft, export, apply in place, drift flag |
| [`src/munarium-matrix-server/src/admin/security_tests.rs`](../../../src/munarium-matrix-server/src/admin/security_tests.rs) | 521 | Router-level security tests |
| [`src/munarium-matrix-store/src/reports.rs`](../../../src/munarium-matrix-store/src/reports.rs) | — | Queue depth, activity and refusal reads used by the overview (source of the queue defect) |
| [`conformance/src/admin_tier.rs`](../../../conformance/src/admin_tier.rs) | — | Over-the-wire admin tests |
| [`ui-smoke/smoke.mjs`](../../../ui-smoke/smoke.mjs) | — | Browser tier (`test.ps1 -BlackBox -Browser`); writes the guide's screenshots |

## Operator tasks with no UI

These tasks can be done only through `/v1`, gRPC, MCP or `mxctl`:

- **Document sources:** list, inspect, status, skips, sync and reset-pass
  (`/v1/document-sources/...`), plus **document denials** and their
  acknowledgement (`/v1/document-denials`). The console has no page for any
  of these.
- **Query documents:** list, inspect, runs and slices
  (`/v1/query-documents/...`).
- **Mapping rollback** (`/v1/mappings/{name}/rollback`, `mxctl mappings
  rollback`) and **gate history** (`/gate-history`).
- **Verify a MetricView or DataView**
  (`/v1/metricviews|dataviews/{name}/verify`). The console verifies only
  QueryContracts.
- **Execute** a contract, metric view or data view, and see a sealed result.
  This is deliberate: evidence is the Server's.
- **Planner ask** (`/v1/datasources/{name}/planner/ask`).
- **Seeing queued, running, failed or refused jobs** and their errors. No API
  page exists for this either. The container log is the only place.
- **Token and tenant administration:** tokens come only from
  `MUNARIUM_MATRIX_STATIC_TOKENS` or `_FILE`.
- **Validate any kind without diffing,** and **apply a DataSource** from the
  console. Apply in place works for any kind the validator accepts, but the
  seed loop produces only contracts.

## What 1.6.0 does with this console

Matrix's `/admin` console is **removed in 1.6.0**. It is not switched off
and kept: the code, routes, tests, browser tier, documentation and the
`MUNARIUM_MATRIX_ADMIN` setting all go. The operator UI moves to the Server
console at Server's `/admin`, which gains a `matrix` group with a page for
every capability recorded above that is still needed, including the
contract author loop. `mxctl` is the fallback when Server is down.

The plan is the
[unified console plan for 1.6.0](https://github.com/iokaio/munarium/blob/docs/unified-console-plan-1.6.0/server/docs/design/unified-console-1.6.0/README.md)
in the Server repository (unmerged branch; pinned after merge). Its
[page map](https://github.com/iokaio/munarium/blob/docs/unified-console-plan-1.6.0/server/docs/design/unified-console-1.6.0/README.md#page-map) gives the 1.6.0
home of each page in the inventory above. Its
[integration page](https://github.com/iokaio/munarium/blob/docs/unified-console-plan-1.6.0/server/docs/design/unified-console-1.6.0/integration.md#matrix-side-changes)
specifies the Matrix changes, and its
[work breakdown](https://github.com/iokaio/munarium/blob/docs/unified-console-plan-1.6.0/server/docs/design/unified-console-1.6.0/work-breakdown.md#matrix-units)
lists them as units M-01 to M-08. Work in this repository follows this
repository's `AGENTS.md` and CI.

### Where each capability goes

| This console | 1.6.0 |
|---|---|
| Overview, sources, runs, journal, verification, mappings, registry | Pages in the Server console's `matrix` group, reading Matrix's management API |
| Probe, introspect, sync, verify, mapping run, promote and demote | Actions in the Server console, calling the existing `/v1` routes |
| Author: seed, validate, diff, export, apply in place | The Server console's author page. Seeding moves behind `POST /v1/datasources/{name}/introspect?draft=contract`; diff and export are computed in Server. |
| Not offered here: document sources, denials, query documents, a job list, mapping rollback, gate history, verify for metric views and data views | Added in the Server console |
| Login page and the cookie that holds the mgmt token | **Dropped.** Server's sign-in replaces it, and Matrix keeps no browser session. |
| An rw token typed into every action form | **Dropped under proxy sign-on**, where Matrix authorizes the operator's own roles. Kept under token sign-in. |
| Raw store error text on a page | **Dropped.** Pages show a short message and a request id. |
| View-only mode | Kept, as Server's view-only header and a `view` role |

### Changes Matrix needs in 1.6.0

1. **Report decode fixes (M-01).** `queue_depth` casts `EXTRACT(EPOCH …)`
   to `float8`. `budget_ledger` has the same class of fault with
   `SUM(units)` and is fixed with it. Both get regression tests against
   PostgreSQL 16 with a queued job and a reservation. These reports are
   served over the API from 1.6.0, so the fix is not console-only.
2. **Refusal journaling (M-02).** Refused probe, introspect, sync, verify,
   apply and early execute calls, and role refusals, write a journal row
   with a refusal code. Refused and failed jobs record an error code and
   message in new job columns, instead of the message being stored as a run
   id. Reconcile passes are journaled.
3. **Operator identity (M-03).** Matrix verifies an operator's OIDC ID
   token that Server forwards in `X-Munarium-Operator-Token`, next to a
   service token that identifies Server. Matrix checks the signature,
   issuer, audience and expiry itself, resolves its own mapping file to a
   tenant and a set of roles, and never falls back to the service token's
   role. Plain `X-Forwarded-*` headers grant nothing. The journal records
   the operator as `actor`, with `via` set to `server-console`. A new
   `GET /v1/whoami` reports what Matrix resolved. This is off by default
   (`MUNARIUM_MATRIX_OPERATOR_AUTH`); with it off, static tokens work
   exactly as in 1.5.
4. **API additions (M-04, M-05).** Read routes for what the overview showed
   and what it lacked: queues, activity, refusals, budgets, sync runs,
   checkpoints, verifications, drift, a job list, and the effective
   configuration with secrets shown only as present or absent. `/version`
   gains a `capabilities` list and `server_configured`, so that a Matrix
   with no Server reads "not configured" and not "drifted". Introspect can
   return a seeded contract draft.
5. **`mxctl` (M-06).** It gains `probe`, `introspect`, `queues`, `jobs`,
   `config`, `whoami` and `reports`, so that every console operation has a
   command.
6. **Console removal (M-07).** After the Server pages have merged and a
   parity check against this page's inventory has passed:
   `src/munarium-matrix-server/src/admin/`, its mount in `rest.rs`,
   `MUNARIUM_MATRIX_ADMIN` and the Helm `admin` value,
   `conformance/src/admin_tier.rs`, `ui-smoke/`, the operator console guide
   and the console threat model are removed. A variable that is still set
   produces one startup warning. The upgrade notes
   (`docs/ops/upgrade-1.6.md`) state the removal, point to the Server
   console, and keep `mxctl` as the fallback.
7. **Matrix 1.6.0 (M-08).** The version and the lockstep target move to
   1.6.0 with Server, Lens and the clients.

The earlier proposals on this page for a Matrix proxy sign-in, a server-side
console session, a dark theme and other console improvements are withdrawn,
because there is no Matrix console to improve. The defects they addressed
are carried by the items above or by the Server console's pages.
