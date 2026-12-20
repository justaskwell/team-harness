---
name: team-harness-health
description: Check whether the Team Harness HTTP handler responds and read its running version.
---

# Team Harness health

Send `GET /health` relative to the supplied Cell base URL. Use the configured Cell transport credential for private access. In a local Cell development session, run `cell invoke /health` from the application directory.

A successful response has HTTP status 200, a `status` field set to `ok`, and a `version` field. This checks the handler only. Member access, synchronization, and publishing require separate checks.

For team discovery use `GET /v1/info` without an existing session. Use the official `th` client for sign-in, verified Git transfers, publication and receipt recovery. Member requests require a current Cell application session and the intended Workspace. A health check cannot establish team access. The client displays team URLs and invitation links during sign-in. Keep session credentials and authorization codes out of tool arguments and reports. Obtain approval for the exact preview before sharing. For an uncertain publication, check the original request before sending content again.
