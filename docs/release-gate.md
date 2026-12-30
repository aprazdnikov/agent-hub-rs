# Hub release controls

Run Release manually on g17/integration or protected main with the full commit SHA.
Leave publish disabled for build validation. CI and all four native builds must finish
in the same first attempt. The verify job checks the 12 files and their checksums
with a disposable key and exercises the DEB in Ubuntu containers. A rerun requires
a new dispatch. No prior run ID or external ZIP can be supplied.

Before publication, protect main and the version tags against modification, require
review of workflow changes, and restrict the hub-release environment to main.
Require manual approval by aprazdnikov, allow owner self-review and disable admin bypass.
Only the owner may dispatch and approve the same first attempt. The gate checks
the run and approval endpoints, actor IDs, SHA and environment ID 32673244705.
Recreating the environment requires reviewing the pinned ID before use. Put
AGENT_HUB_RELEASE_PRIVATE_PEM only in that environment. Set the repository
variable AGENT_HUB_RELEASE_PUBLIC_KEY and the environment variable HUB_APPROVED_PIN
to the independently verified lowercase Ed25519 public key used by Ferron.
Keep the github-pages environment restricted to main as well.

After native acceptance and OS signature review, authorize a protected vX.Y.Z tag
at the reviewed main commit. Dispatch Release again from that commit with publish
enabled. Review this run's artifacts, OS signatures, clean installation checks,
SHA and inventory before approving hub-release. Refuse unsigned or untested
artifacts. A tag alone does nothing. Any existing release, including a draft,
blocks creation. After verifying the published downloads, update the site and
dispatch Pages manually.

## Integration packaging

A push to g17/integration runs a separate read-only package check. Its public-pin
job checks only the availability and format of the repository variable. The four
builds use a disposable public key whose private half is discarded immediately.
A different one-time key exercises signing and verification of the full inventory
in the final job. Neither the signature nor the manifest is uploaded. The test-*
artifacts expire after one day and must never be distributed. Release always
builds its own inventory and checks its own run and approved pin.
