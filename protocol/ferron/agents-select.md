# Linux IPC 1.6 · agents.select

Require agents.select on system.hello and a live subscription with tasks.read
and tasks.write. Use agents.list.backend for agent, available state only.
For Git require git.context and git.prepare with the git.prepare grant.
Use git::SelectedCreate instead of git::Create for either mode. Example params

    {"project_id":"p1","operation_id":"00000000-0000-4000-8000-000000000001","title":"Fix","prompt":"Fix test","agent":"codex","options":{"model":null,"mode":null,"effort":null},"git_mode":"isolated","rules_revision":"1"}

For workspace omit git_mode. Use null mode and effort and null for an
unknown CLI default model or a supported model ID. Never substitute fixture
or offline. Both {"agent":"fixture"} and {"options":{"mode":"offline"}}
as replacements above are invalid. Reusing an accepted operation UUID with
changed options or agent returns operation_conflict. Confirm a fresh preview
with the same selection. Expect policy and access.profile configured,
access.network true (possible), access.approval provider, provider null.
Keep the original project subscription. Compare git.preview.execution_dir,
Ready.prepared_sha, repository_id and context.target.actual_root to
results.get for the selected attempt. Check current registration with
git worktree list --porcelain -z and branch/HEAD before live comparisons.
Missing worktrees do not invalidate historical results.

Creation receipts are planned and inactive with the submitted title. Revision
is 1 for workspace/shared or 2 for isolated, plus 1 for an explicit model.
Use Client::recover_selected after binding and subscribing again. Configured
confirmation tokens use context:confirm:cli: or context:confirm:git:cli:.
