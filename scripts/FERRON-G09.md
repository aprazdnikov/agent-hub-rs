# IPC 1.9 over SSH

Start the existing user profile separately with `agent-hub --start-service`. Use a verified host key and an explicit account. Launch `ssh -T -o StrictHostKeyChecking=yes -o ForwardAgent=no user@host agent-hub --stdio-bridge`. Keep stderr separate. Never send local credentials or fall back to a local socket.

Send one JSON object per line, up to 1048576 bytes excluding LF.

```json
{"jsonrpc":"2.0","id":"1","method":"system.hello","params":{"client":"ferron-remote","min_version":"1.9","max_version":"1.9"}}
{"jsonrpc":"2.0","id":"2","method":"access.request","params":{"root":"/srv/project","actions":["tasks.read"],"operation_id":"2c44f022-4b14-429f-81b7-411ce553948b"}}
```

Use Client::hello_remote(). Require remote and a single remote.profile.<64 hex> identifier. Pin it with the verified SSH host key, endpoint, port, user and physical root before access.bind. A change requires new consent. Use a separate trusted terminal on the server to run agent-hub --remote-access, compare request ID, profile, path and rights, then agent-hub --remote-access approve REQUEST_ID. Use deny or revoke with the same ID. Never log binding_id. Follow access.status with events.subscribe. After EOF reconnect, bind, subscribe and recover the original operation UUID before considering any new action. Restarting the owner requires new access.

Only negotiated rights apply. Handoff, templates, teams, repositories and GitLab automation use the existing IPC schemas. No remote ACP, MCP or desktop.open. Obtain saved files by artifact ID and range.

For a Linux smoke test in two temporary profiles, run `python3 -IBu scripts/ferron-remote.py ./agent-hub before-receipt` and repeat without the last argument. This exercises the real bridge locally with a synthetic executor, Git and util-linux script. It does not exercise SSH host authentication. Second opinion requires working local sandbox isolation even when handoff is granted. Creating the linked task does not start it. The bridge does not carry ACP.

An oversized or unterminated frame ends the bridge with a diagnostic on stderr. Do not retry a mutation based on exit status alone. To roll back, finish running work, stop the idle owner, restore the previous executable and reconnect locally. No task book migration is required.

**Rollback safety for every restored copy.** Block network access before the first
start of any restored profile, including G09 to G08. Keep both services stopped.
Follow [the G08 rollback procedure](FERRON-G08.md) on a separate offline copy.
Run ferron-rollback.py and inspect the new book. Keep external publication blocked
until all Automatic policies have been switched to Manual and every job and MR
version has been reconciled against existing discussions and receipts. If any
outcome is uncertain, keep publication disabled. Never replay a missing receipt
blindly. Do not edit the live profile.

Two independent optional IPC 1.9 capabilities have the same names as their methods.
With access.session call Client::request_session(AccessRequest) instead of access.request.
The request and status replies have the usual shape. The grant belongs exclusively to
the requesting channel and expires on disconnect. Never bind its binding_id.
With templates.receipt, subscribe with tasks.read, tasks.write and templates, then
call g06::TemplateReceipt { project_id, operation_id }. Check the returned g06::Change
against the original Save or Delete using Method::check after rebinding project_id.
An outcome_unknown error does not authorize repeating the mutation.

### IPC 1.9 wire examples

Negotiate access.session first. Request an absolute root, fresh operation UUID
and explicit actions including tasks.read. Poll access.status on that same
connection with request_id. Only granted actions apply. A denied or expired
request gives no access. Losing the connection requires new consent.
Persistent access.request and access.bind remain separate.

```jsonl
{"jsonrpc":"2.0","id":"8","method":"access.session","params":{"root":"/a/demo","operation_id":"00000000-0000-4000-8000-000000000008","actions":["tasks.read","tasks.write","templates"]}}
{"jsonrpc":"2.0","id":"8","result":{"request_id":"granted","state":"pending","deadline":"2026-12-18T12:00:00Z","actions":[]}}
```

With templates and templates.receipt, after access and events.subscribe for
the same physical project and profile, query the original UUID. All UUIDs,
including nil in existing books, compare exactly. Never reuse one for a
different mutation. Revision is a decimal string. deleted=true identifies
a delete. No capability means unsupported. Missing rights or revocation
deny access. An unknown UUID in this scope gives outcome_unknown.

```jsonl
{"jsonrpc":"2.0","id":"9","method":"templates.receipt","params":{"project_id":"p1","operation_id":"3dd760f6-e535-48c5-bd5c-4895ae03e1bd"}}
{"jsonrpc":"2.0","id":"9","result":{"project_id":"p1","template_id":"local-review","operation_id":"3dd760f6-e535-48c5-bd5c-4895ae03e1bd","revision":"1","deleted":false}}
{"jsonrpc":"2.0","id":"10","method":"templates.receipt","params":{"project_id":"p1","operation_id":"00000000-0000-4000-8000-000000000010"}}
{"jsonrpc":"2.0","id":"10","error":{"code":-32000,"message":"Request rejected","data":{"kind":"outcome_unknown"}}}
```
