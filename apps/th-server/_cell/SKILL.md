---
name: team-harness-health
description: Check whether the Team Harness HTTP handler responds and read its running version.
---

# Team Harness health

Send `GET /health` relative to the supplied Cell base URL. Use the configured Cell transport credential for private access. In a local Cell development session, run `cell invoke /health` from the application directory.

A successful response has HTTP status 200, a `status` field set to `ok`, and a `version` field. This checks the handler only. Member access, synchronization, publishing and Agent delivery require separate checks. Use the native th client for authenticated mailbox operations.
