# Documentation reorganization map

This map records the December 2026 reorganization of the Matrix documentation:
what moved, what stayed and why, and how to re-apply the moves on a branch that
predates them. The reader-facing index is [README.md](README.md).

The reorganization changed file locations and links only. No document was
reworded, merged, split or deleted.

## Sections

The three Munarium repositories (Server, Matrix and Lens) use the same section
names where they apply. In this repository some sections are directories and
some are groupings in the index, because several paths are fixed by code, CI or
code ownership (see [Kept in place](#kept-in-place)).

| Section | Where it lives | Status |
|---|---|---|
| getting-started | `docs/getting-started/` | New directory |
| guides | `docs/guides/` | Unchanged |
| concepts | `docs/concepts/`, plus the technical guide in `docs/guides/technical/` | New directory |
| reference | `docs/api/`, `docs/adapters/`, `docs/errors.md`, `contract/`, `conformance/SCENARIOS.md` | Index grouping; paths unchanged |
| operations | `docs/ops/`, the Helm chart README | Index grouping; paths unchanged |
| security | `docs/security/`, root `SECURITY.md` | Unchanged |
| release | `docs/ops/image-release.md`, `docs/contract-publication.md`, the changelogs | Index grouping; paths unchanged |
| design | `docs/design/` | New directory |
| history | `docs/HISTORY.md` | New file |
| ai | `docs/ai/`, root `llms.txt` | New directory |

## Moves

| Old path | New path | Reason |
|---|---|---|
| `docs/user-guide.md` | `docs/getting-started/user-guide.md` | It is the first document a new user follows: author an asset, apply it, read the answer. |
| `docs/architecture.md` | `docs/concepts/architecture.md` | It explains the model (modes, guarantees, roles, ground rules) and belongs with concepts, not at the top level beside the index. |
| `docs/clearview-transfer.md` | `docs/design/clearview-transfer.md` | It is a point-in-time transfer inventory, a design record and not a guide or reference. |

The exact commands, run from the repository root:

```sh
mkdir -p docs/getting-started docs/concepts docs/design
git mv docs/user-guide.md docs/getting-started/user-guide.md
git mv docs/architecture.md docs/concepts/architecture.md
git mv docs/clearview-transfer.md docs/design/clearview-transfer.md
```

### Re-applying the moves after a rebase

The moves and the link edits are separate commits so that each can be replayed.
When a branch that changes documentation lands first:

1. Rebase this work onto the new `main`. Git follows the three renames, so edits
   made to the old paths carry over to the new ones.
2. Fix links: every relative link *inside* a moved file gains one `../` (the
   three files each moved one directory deeper), and every link *to* a moved
   file uses its new path.
3. Add any new document to [README.md](README.md) under its section.
4. Run `python scripts/doclint.py`. It fails on any relative link that no longer
   resolves, which is the check that the re-mapping is complete.

Absolute `https://github.com/iokaio/munarium-matrix/blob/main/docs/...` URLs to
the three old paths are not caught by doclint; search for them by hand.

## Kept in place

A documentation-only change must not alter code, tests or CI. Each file below
stays where it is for the reason given.

| Path | Why it stays |
|---|---|
| `docs/errors.md` | A unit test reads it by path to keep the refusal registry honest (`src/munarium-matrix-core/src/refusal.rs`). |
| `docs/api/openapi.json` | CI and the local validation tiers run `openapi --check docs/api/openapi.json` (`.github/workflows/matrix-ci.yml`, `tools/validation-tiers.ps1`). |
| `docs/api/rest.md`, `grpc.md`, `mcp.md`, `planner.md` | They sit beside `openapi.json`, which cannot move; `rest.md` documents the check command with that path. Code comments name `docs/api/grpc.md` and `docs/api/planner.md`. |
| `docs/guides/images/admin-ui/` | The browser smoke writes the screenshots there by default (`ui-smoke/smoke.mjs`), and `scripts/private_material_scan.allow` lists each image by path. |
| `docs/guides/admin-ui.md` | It embeds those screenshots and stays beside them. |
| `docs/guides/technical/images/` | `scripts/diagrams.py` writes the figures to this directory. |
| `docs/guides/technical/matrix-technical-guide.md` | It embeds those figures and stays beside them. |
| `docs/guides/mode-a-materialize.md`, `mode-b-query.md`, `mode-c-reconcile.md` | Already in the right section with clear names. |
| `docs/ops/` (`image-release.md`, `runbooks.md`, `upgrade-1.5.md`) | `.github/CODEOWNERS` protects `/docs/ops/` by path. Moving a file out, or renaming the directory to `operations`, would drop that protection unless CODEOWNERS changed too. |
| `docs/contract-publication.md` | Protected by path in `.github/CODEOWNERS`. |
| `docs/README.md` | Protected by path in `.github/CODEOWNERS`, and the conventional location of the index. |
| `docs/adapters/build-matrix.md` | A conformance message printed at run time and two code comments name this path (`conformance/src/scenarios.rs`), and `AGENTS.md` and `CLAUDE.md` link to it. |
| `docs/adapters/*.md` (the per-source pages) | Already one consistent section, named for the adapter or connector kind an asset declares. Five unmerged branches add or change pages here. |
| `docs/security/admin-ui.md` | Already in the right section; a module comment names this path (`src/munarium-matrix-server/src/admin/mod.rs`). |
| `contract/` (including `contract/README.md`) | Normative, versioned and published byte for byte into the Server repository. |
| `conformance/SCENARIOS.md` | Generated; a test fails if it drifts. |
| `README.md`, `CHANGELOG.md`, `CONTRIBUTING.md`, `SECURITY.md`, `SUPPORT.md`, `CODE_OF_CONDUCT.md`, `TRADEMARK.md`, `THIRD_PARTY_NOTICES.md`, `LICENSE`, `NOTICE`, `AGENTS.md`, `CLAUDE.md`, `.github/*` | Location is a GitHub or ecosystem convention, or the licence gate checks the path. |
| `clients/README.md`, `clients/CHANGELOG.md`, `clients/python/README.md`, `clients/dotnet/README.md`, `clients/java/README.md` | Package READMEs that PyPI, NuGet and Maven Central publish, and the clients' own front door. |
| `deploy/helm/munarium-matrix/README.md` | The chart's README, by Helm convention. |
| `fixtures/*/README.md` | Each describes the fixture directory it sits in. |

No Docker Hub README source (`CONTAINER.md`) exists on `main` yet. One is added
on the unmerged `docs/matrix-use-cases` branch and should stay at the root.

## References in code that now point at an old path

These are comments, so nothing breaks, and this change does not edit code. They
are listed for a follow-up.

| Location | Text | New path |
|---|---|---|
| `scripts/boundaries.py`, line 5 (docstring) | `../docs/architecture.md` | `docs/concepts/architecture.md` |

## Recommendations

None of these is done here. Each needs a change outside the documentation, so
each is a maintainer decision.

| Recommendation | What it needs |
|---|---|
| Rename `docs/ops/` to `docs/operations/` to match the other repositories. | A `.github/CODEOWNERS` path change in the same pull request. |
| Move `docs/ops/image-release.md` and `docs/contract-publication.md` into `docs/release/`. | New CODEOWNERS entries; link updates in `AGENTS.md`, `CLAUDE.md` and the root README. |
| Gather `docs/api/`, `docs/adapters/` and `docs/errors.md` under `docs/reference/`. | Path changes in the refusal-registry test, the CI OpenAPI check and `tools/validation-tiers.ps1`. |
| Rename `docs/adapters/build-matrix.md` to `support-matrix.md`; its title is already "Adapter support matrix". | Updates to the conformance message and comments, and to `AGENTS.md` and `CLAUDE.md`. |
| Rename `docs/security/admin-ui.md` to `admin-ui-threat-model.md`, so it no longer shares a file name with the guide. | An update to the module comment that names it. |
| Move the technical guide to `docs/concepts/`. | A change to the output directory in `scripts/diagrams.py`, or an images path that crosses sections. |

No document is recommended for removal. Two status statements have gone stale
and are left as written, because this change does not edit prose: the root
README and the client READMEs describe 1.5.1 as "prepared for release" and quote
registry versions as of 2026-09-15, while the registries listed 1.5.1 on
2026-12-06 (see [HISTORY.md](HISTORY.md)). `CHANGELOG.md` and
`clients/CHANGELOG.md` likewise still head 1.5.1 as "unreleased".

## Unmerged branches that need re-mapping

Five branches change documentation and were unmerged when this map was written.

| Branch | What needs attention after it lands |
|---|---|
| `docs/matrix-use-cases` | Edits `docs/clearview-transfer.md` (now in `design/`; the link it adds needs `../`). Adds `docs/guides/maximizing-munarium.md`, which links `../architecture.md` and `../user-guide.md`. Adds root `CONTAINER.md` with an absolute `blob/main/docs/user-guide.md` URL. Edits the index and root README. |
| `feat/local-folder-source` | Edits `docs/user-guide.md` (now in `getting-started/`). Adds `docs/adapters/local-folder.md`. Edits the index and root README. |
| `feat/query-documents` | Edits `docs/user-guide.md` and adds a relative link inside it. Adds `docs/guides/query-documents.md` and `docs/guides/query-document-design.md`; the second is a design document and fits `docs/design/`. Edits the index and root README. |
| `feat/nosql-query-contracts` | Edits `docs/user-guide.md` and adds relative links inside it. Adds `docs/guides/dynamodb-query-documents.md`. Edits the index and root README. |
| `feat/cosmos-query-contracts` | Touches no moved file. Its edits to `docs/adapters/` and `docs/errors.md` apply unchanged. |

Every new document from these branches also needs an entry in
[README.md](README.md), and the agent pages under [ai/](ai/README.md) and
[HISTORY.md](HISTORY.md) need the new release described once it ships.
