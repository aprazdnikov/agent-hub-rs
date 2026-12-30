# Hub release controls

Run Release manually on g17/integration or protected main with the full commit SHA.
Leave publish disabled for build validation. CI and all four native builds must finish
in the same first attempt. The verify job checks the 12 files and their checksums
with a disposable key and exercises the DEB in Ubuntu containers. A rerun requires
a new dispatch. No prior run ID or external ZIP can be supplied.

Before publication, protect main and the version tags against modification, require
review of workflow changes, and restrict the hub-release environment to main.
Require independent reviewers, disable self-approval and admin bypass. Put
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
