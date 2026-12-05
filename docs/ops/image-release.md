<!-- SPDX-License-Identifier: Apache-2.0 -->
# Matrix image release

The Matrix image is released from this repository by the manual
[`matrix-release` workflow](../../.github/workflows/matrix-release.yml). Matrix
client packages continue to publish through `iokaio/munarium-clients-publish`.
The maintainer chooses the next version; this workflow does not change versions,
create tags, or write release notes.

## Before the first release

1. Protect `main`. The migration assessment found no branch protection on
   Matrix `main`; establish protection equivalent to `iokaio/munarium`, with
   required CI checks, `signed-off`, pull requests, linear history, and no force
   push or deletion. Apply the rules to administrators without bypass. Require
   code-owner review for the protected release files when another eligible
   reviewer is available; an author cannot approve their own pull request.
2. Configure tag rulesets to restrict creation, update and deletion of release
   tags to the maintainer and to prevent bypass. Require full SHA pins for
   Actions and enforce two-factor authentication for organization members.
3. Configure the `release` environment with `@tylerje` as required reviewer,
   self-review allowed, a 10-minute wait timer, no administrator bypass and
   deployments restricted to `main`. Review the rules before enabling the first publish.
4. Configure the Docker Hub OIDC connection to grant image push only to the
   Matrix repository. Restrict the subject to this repository, this workflow on
   `refs/heads/main`, and the `release` environment. GitHub's default subject
   for an environment identifies the environment rather than the workflow and
   branch; configure and verify a subject-claim template including the workflow
   reference, and match the actual issued subject exactly in Docker. The
   environment's `main` rule is an additional control. Account for immutable
   repository identifiers if GitHub includes them. See [GitHub's OIDC
   reference](https://docs.github.com/en/actions/reference/security/oidc) and
   [Docker's ruleset guidance](https://docs.docker.com/security/authentication/oidc-connections/rulesets-claims/).
5. Set the repository or `release` environment variable
   `DOCKERHUB_OIDC_CONNECTIONID` to the Docker connection ID. Docker's
   [setup guidance](https://docs.docker.com/security/authentication/oidc-connections/create-manage/)
   describes the tokenless login. Do not add a Docker Hub token.
6. Check the Docker Hub immutable-tag policy and README manually. Review the
   workflow and the evidence produced by a rehearsal before the first publish.

## Rehearse and publish

Dispatch from `main` with `version` equal to the checked-in Cargo workspace
version. `publish` and `move_latest` default to false. A rehearsal checks the
source and CI, builds each architecture on its native runner, assembles and
audits the index, tests both platforms against isolated PostgreSQL, scans the
images, and cuts the contract bundle. Review the uploaded source CI, contract,
certification and release evidence, including each build's elapsed time, CLI peak
memory and disk-use snapshots. A rehearsal queries the public registry
anonymously and fails if the version tag already exists; it does not enter the
`release` environment or perform an OIDC login. The first approved publish
exercises that login.

After the maintainer reviews that evidence, dispatch with `publish` enabled.
The protected `release` job rechecks the archive and evidence, logs into Docker
Hub with OIDC, and pushes the audited index as `sha-<full-revision>`. It signs
and verifies the digest before creating `X.Y.Z` and moving `X.Y`. Select
`move_latest` only when `latest` should also move. A retry can resume when an
existing version or source tag already points to the audited digest; it refuses
either tag if it points elsewhere. Native runners then verify the signature and
exercise each pulled platform. Review the publication and pulled-image evidence.
A failure can leave the source tag or some release tags published; inspect the
registry before retrying. Release notes, Docker Hub README and immutable-tag
updates remain manual.

## Verify an image signature

Resolve the release tag to a digest and verify that digest with cosign. Matrix
1.5.0 was signed by the legacy `iokaio/munarium-int` workflow at
`https://github.com/iokaio/munarium-int/.github/workflows/matrix-release.yml@refs/heads/main`.
Later images released by this workflow use:

```text
https://github.com/iokaio/munarium-matrix/.github/workflows/matrix-release.yml@refs/heads/main
```

For Matrix 1.5.1, resolve `docker.io/iokaio/munarium-matrix:1.5.1` and replace
`<digest>` with its resolved digest:

```sh
cosign verify --certificate-identity 'https://github.com/iokaio/munarium-matrix/.github/workflows/matrix-release.yml@refs/heads/main' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  'docker.io/iokaio/munarium-matrix@<digest>'
```

Use the legacy identity for 1.5.0. Keep the legacy workflow history available
for verification of existing signatures.
