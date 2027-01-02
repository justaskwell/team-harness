# Command reference

Generated from this checkout's `th 0.6.17` build with `scripts/command_reference.py`. Installed releases may differ.
Use `th --help` for groups, `th <command> --help` for syntax and `th schema <command> --json` for arguments, defaults and conflicts.

Use `--workspace <directory>` to select an initialized root except for `init`, `workspace forget`, `operator`, `daemon`, `agent`, `job routes` and user-wide readiness checks. Use `--non-interactive` to disable prompts or `--json` to also request a single machine-readable result. Neither option grants permission.

For a paged result, pass the returned cursor to `--cursor` with the same query. Restart the inspection if its input changes.

## Exit codes

- `0` means ok.
- `1` means error.
- `2` means input required or invalid input.
- `3` means access required.
- `4` means conflict.
- `5` means pending.
- `6` means partial.

Inspect the returned data even on success. A request lookup can describe a pending write.

For [Team Secrets](secrets.md), use `th run -- <program> [args...]`. A launched program supplies its own exit status. Putting `--json` before the separator suppresses child output. Options after it belong to the program.

Read `output_schema.variants` in the full schema for successful `data` shapes. Each form lists fields with their type, requiredness and nullability. Use `group` in the index to identify the audience.

Use `th status --for <operation> --json` for independent blockers and one suggested next action. A known blocker gives false, insufficient evidence alone gives null, and verified prerequisites give true. The operation still checks the actual inputs and authority.

## Member operations

### th schema

Discover installed operations offline.

- `--index` — Return compact operation summaries
- `<command>` — Operation or group, dotted or space separated

### th secret list

List team variable names by default or inspect declared gaps as a Viewer.

- `--show` — Show every team NAME=value immediately in a private terminal (Owner or Editor)

### th secret get

Show one team value immediately in a private terminal.

- `<name>` — Team environment variable name

### th secret set

Create or replace a team variable using hidden terminal input.

- `<name>` — Team environment variable name
- `--stdin` — Read the exact UTF-8 value from a pipe or file, including trailing newlines. Requires --apply
- `--apply` — Authorize this team-wide change without prompting

### th secret delete

Remove a team variable after reviewing its impact.

- `<name>` — Team environment variable name
- `--apply` — Authorize this team-wide change without prompting

### th run

Run a program with team variables, keeping existing environment values.

- `--dry-run` — Show the local revision, names and team variables skipped because an environment value already exists
- `<program>` — After -- pass a program and its literal arguments, including any child options

### th schedule list

List personal tasks and Skill suggestions.

- `--source` — Filter by task origin (`personal`, `skill`)
- `--limit` — Rows per page (default 50)
- `--cursor` — Opaque position from the previous page

### th schedule show

Inspect launch inputs, timing, approval and blockers.

- `<task>` — Personal name or exact skill/task

### th schedule add

Save a disabled personal command.

- `<task>` — Personal task name (unqualified)
- `--cron` — Local minute, hour, day, month and weekday (Sunday 0)
- `--timeout` — Maximum run time in seconds (1-86400, default 300)
- `<program>` — After -- pass a program and literal arguments, including any child options
- `--dry-run` — Inspect without writing or saving a review

### th schedule enable

Enable a recurring task or update its timing.

- `--cron` — Local minute, hour, day, month and weekday (Sunday 0)
- `--timeout` — Maximum run time in seconds (1-86400, default 300)
- `--apply` — Proceed without prompting or a separate review
- `--review` — Save a review for later confirmation without applying it
- `--confirm` — Apply the saved review by ID without repeating action inputs
- `--with-secrets` — Add team variables to the restricted task environment. Existing task values win. Discard raw output
- `<task>` — Personal name or exact skill/task

### th schedule disable

Revoke future starts of this task.

- `<task>` — Personal name or exact skill/task
- `--dry-run` — Inspect without writing or saving a review

### th schedule remove

Retire local settings while keeping Skill files.

- `<task>` — Personal name or exact skill/task
- `--dry-run` — Inspect without writing or saving a review

### th schedule run

Run once without changing the schedule.

- `--apply` — Proceed without prompting or a separate review
- `--review` — Save a review for later confirmation without applying it
- `--confirm` — Apply the saved review by ID without repeating action inputs
- `--with-secrets` — Add team variables to the restricted task environment. Existing task values win. Discard raw output
- `<task>` — Personal name or exact skill/task

### th schedule status

Compare saved and loaded revisions, daemon readiness and run results.

- `<task>` — Personal name or exact skill/task
- `--limit` — Rows per page (default 50)
- `--cursor` — Opaque position from the previous page

### th schedule logs

Inspect recent runs, including reported coverage and verification needs, newest first.

- `<task>` — Personal name or skill/task. Required unless --failed is set
- `--run` — Filter by one run ID
- `--failed` — Only failed or timed-out runs. Omit the task to search this workspace
- `--limit` — Rows per page (default 50)
- `--cursor` — Opaque position from the previous page

### th job routes

Inspect independent execution options offline.

### th job list

List this workspace's private jobs.

- `--limit` — Rows per page (default 50)
- `--cursor` — Opaque position from the previous page

### th job submit

Preview, review or confirm one independent text job.

- `--dry-run` — Preview one request from stdin without saving it or checking the account
- `--review` — Check eligibility and save the request from stdin without starting a turn
- `--confirm` — Authorize the saved job with its review UUID. Omit stdin

### th job start

Release the approved first turn in a waiting Claude session.

- `<job_id>` — Job UUID from the original request

### th job stop

Request interruption of one active Claude turn.

- `<job_id>` — Job UUID from the original request
- `--turn` — Exact turn number from job status, from 1 to 8

### th job correct

Request a new turn on the same idle Claude session.

- `<job_id>` — Job UUID from the original request
- `--turn` — Exact turn number from job status, from 1 to 8
- `--request-id` — A new UUID for this correction. Reuse it only for the identical request

### th job status

Inspect the saved job state without waking the worker.

- `<job_id>` — Job UUID from the original request

### th job result

Read the private result and available usage for one job.

- `<job_id>` — Job UUID from the original request

### th job cancel

Request cancellation and preserve the job and any saved result.

- `<job_id>` — Job UUID from the original request

### th job open

Show exact native recovery guidance without launching or resuming a session.

- `<job_id>` — Job UUID from the original request
- `--verify` — Check the active Claude session or completed Codex history. Can contact the provider. Never opens Desktop or takes control

### th daemon status

Inspect startup, manager state, readiness, tasks and mailbox checks.

### th daemon start

Start the user service without changing automatic startup.

### th daemon stop

Pause dispatch and message delivery until a start or the next enabled session.

### th daemon restart

Drain and restart through the user manager, preserving startup policy.

### th daemon enable

Start now and automatically in future user sessions.

### th daemon disable

Stop now and turn off automatic startup, keeping all approvals.

### th agent peer-stdio

Serve local and team peer tools for a verified Claude Desktop Code session.

- `--quiet` — Require an offline read without desktop actions. Only capabilities and local list or find without --bound or --team qualify

### th agent autopilot

Coordinate a local run from one JSON object on stdin.

- `--quiet` — Require an offline read without desktop actions. Only capabilities and local list or find without --bound or --team qualify

### th agent handoff

Continue a stopped Claude Code CLI session in the local macOS Desktop.

- `<desktop>` — Desktop to open (`claude`)
- `<session>` — Exact CLI session UUID. Reserve a fresh UUID for --prepare
- `--project` — Original absolute project directory. Defaults to the current directory
- `--profile` — Explicit private CLI configuration directory. Defaults to ~/.claude
- `--binary` — Absolute signed Claude Code executable. Defaults to Desktop’s local Code binary
- `--prepare` — Before the first CLI turn, share one new private project history with Desktop
- `--open` — Request Desktop once in an interactive terminal. May activate a window
- `--retry` — With --open, explicitly retry only after confirming the previous attempt had no effect
- `--verify` — Inspect the pinned history, live Desktop binding and subsequent turn without launching
- `--release` — Withdraw only the prepared project link when both writers have stopped
- `--quiet` — Require an offline read without desktop actions. Only capabilities and local list or find without --bound or --team qualify

### th agent probe

Check Claude Chat, a Claude Code channel or a signed Zed installation.

- `<desktop>` — Desktop to inspect (`claude`, `zed`)
- `--bundle` — Absolute Zed.app path for a read-only CLI capability check
- `--conversation` — Expected Claude Chat UUID
- `--channel-stdio` — Serve a one-shot synthetic Claude Code channel check over MCP stdio
- `--quiet` — Require an offline read without desktop actions. Only capabilities and local list or find without --bound or --team qualify

### th agent capabilities

Compare desktop conversation support and independent runners offline.

- `--mcp-stdio` — Serve only th_capabilities over local MCP stdio until EOF
- `--quiet` — Require an offline read without desktop actions. Only capabilities and local list or find without --bound or --team qualify

### th agent register

Allow local wake-up of a ChatGPT or Gemini Desktop conversation. Automatic turns can consume model usage.

- `--team` — Team connection alias or ID for ChatGPT via Codex or Gemini Desktop
- `<name>` — Stable local name
- `--invitation` — Join this local invitation from the intended new conversation. Allows automatic wake-up and model usage
- `--charter` — Responsibility, required on local enrollment and replacement
- `--doing` — Describe current activity locally
- `--replace` — Expected previous revision when changing conversations
- `--quiet` — Require an offline read without desktop actions. Only capabilities and local list or find without --bound or --team qualify

### th agent unregister

Retire this binding and all team access or withdraw one team only.

- `--team` — Team connection alias or ID for ChatGPT via Codex or Gemini Desktop
- `<name>` — Stable local name
- `--revision` — Require the expected registration revision
- `--quiet` — Require an offline read without desktop actions. Only capabilities and local list or find without --bound or --team qualify

### th agent list

List local registrations across projects without starting a desktop or daemon.

- `--desktop` — Local desktop for this conversation (`chatgpt`, `gemini`, `claude`)
- `--project` — Exact public project label
- `--bound` — Only current bindings of this verified registered conversation
- `--limit` — Rows per page (default 50)
- `--cursor` — Opaque position from the previous page
- `--quiet` — Require an offline read without desktop actions. Only capabilities and local list or find without --bound or --team qualify

### th agent find

Search by responsibility, name, project or activity.

- `--team` — Team connection alias or ID for ChatGPT via Codex or Gemini Desktop
- `<text>` — Search the selected directory
- `--desktop` — Local desktop for this conversation (`chatgpt`, `gemini`, `claude`)
- `--project` — Exact public project label
- `--bound` — Only current bindings of this verified registered conversation
- `--limit` — Rows per page (default 50)
- `--cursor` — Opaque position from the previous page
- `--quiet` — Require an offline read without desktop actions. Only capabilities and local list or find without --bound or --team qualify

### th agent invite

Invite one or more local desktop collaborators from this registered conversation.

- `<desktops>` — chatgpt, gemini or claude. For a single desktop, an optional quoted task may follow
- `--task` — One question for each invited peer. Omit to bind without a question
- `--project` — Verify the current project by label or path. Does not switch projects
- `--request-id` — Stable UUID for the invitation, including all targets
- `--peer` — Explicit local peer UUID for one desktop in this project
- `--new` — Request fresh conversations without changing outstanding routes
- `--existing` — Reuse only. Never create a conversation
- `--blind` — Require independent new context. Block when isolation cannot be verified
- `--temporary` — Do not save new preferences. Registrations have their own lifetime
- `--dry-run` — Inspect the plan without opening targets, saving or sending
- `--quiet` — Require an offline read without desktop actions. Only capabilities and local list or find without --bound or --team qualify

### th agent ask

Save a question for a verified peer and notify the daemon.

- `--team` — Team connection alias or ID for ChatGPT via Codex or Gemini Desktop
- `<target>` — Peer ID or unique name. With --desktop supply just the message here
- `--desktop` — Local desktop for this conversation (`chatgpt`, `gemini`, `claude`)
- `<text>` — Up to 8192 UTF-8 bytes, or - for stdin
- `--request-id` — Stable UUID for an idempotent submission
- `--quiet` — Require an offline read without desktop actions. Only capabilities and local list or find without --bound or --team qualify

### th agent tell

Save a one-way notice and notify the daemon.

- `--team` — Team connection alias or ID for ChatGPT via Codex or Gemini Desktop
- `<target>` — Peer ID or unique name. With --desktop supply just the message here
- `--desktop` — Local desktop for this conversation (`chatgpt`, `gemini`, `claude`)
- `<text>` — Up to 8192 UTF-8 bytes, or - for stdin
- `--request-id` — Stable UUID for an idempotent submission
- `--quiet` — Require an offline read without desktop actions. Only capabilities and local list or find without --bound or --team qualify

### th agent reply

Return a finding or blocker to the original caller.

- `<id>` — Request UUID from the original receipt
- `<text>` — Up to 8192 UTF-8 bytes, or - for stdin
- `--committed-attempt` — Stopped question attempt ID. Return an already committed result after verifying its receipt in the original conversation's interactive terminal
- `--outcome` — How the question was resolved (`answered`, `blocked`, `declined`)
- `--quiet` — Require an offline read without desktop actions. Only capabilities and local list or find without --bound or --team qualify

### th agent inbox

Inspect saved exchanges addressed to or from this conversation.

- `--limit` — Rows per page (default 50)
- `--cursor` — Opaque position from the previous page
- `--quiet` — Require an offline read without desktop actions. Only capabilities and local list or find without --bound or --team qualify

### th agent status

Inspect a saved invitation or exchange and any paused delivery.

- `<id>` — Request UUID from the original receipt
- `--quiet` — Require an offline read without desktop actions. Only capabilities and local list or find without --bound or --team qualify

### th agent cancel

Withdraw a request while retaining evidence of earlier effects.

- `<id>` — Request UUID from the original receipt
- `--quiet` — Require an offline read without desktop actions. Only capabilities and local list or find without --bound or --team qualify

### th agent recover

Resume a missing invitation or exchange step without clearing a stop.

- `<id>` — Request UUID from the original receipt
- `--retry-stopped` — Stopped attempt ID. Requires verified no-effect evidence and one-time approval in a personal terminal
- `--quiet` — Require an offline read without desktop actions. Only capabilities and local list or find without --bound or --team qualify

### th cleanup

Reclaim expired local data, keeping workspaces and pending operations.

- `--dry-run` — Inspect without writing or saving a review

### th update

Check and activate a managed client release.

### th doctor

Inspect agent entry points, Git and local setup.

- `--repo` — Check access to a registered GitHub project
- `--skill` — Use a Skill name to inspect its sources, references, declared tools, check entry and schedules without executing it

### th init

Start from the workspace template or join a verified team.

- `--team` — Connection alias or ID
- `<directory>` — New or existing root. A stale registration requires separate confirmation

### th workspace list

List local workspaces and bindings.

- `--limit` — Rows per page (default 50)
- `--cursor` — Opaque position from the previous page

### th workspace fill

Add missing workspace template files without replacing existing files.

- `--dry-run` — Inspect without writing or saving a review

### th workspace forget

Remove a local registration and keep all files and sessions.

- `<directory>` — Exact workspace root, even if missing
- `--stale` — Require this local ID and a missing or empty directory

### th login

Verify a connection or sign in to a team.

- `<target>` — Team URL or invitation link (omit to type or paste)
- `--application` — Choose one discovered application

### th whoami

Check account and effective role.

- `--team` — Connection alias or ID

### th logout

End a connection session without removing local files.

- `--team` — Connection alias or ID

### th member list

List members and roles.

- `--team` — Connection alias or ID
- `--limit` — Rows per page (default 50)
- `--cursor` — Opaque position from the previous page

### th member invite

Create a single-use invitation as Owner.

- `--team` — Connection alias or ID
- `--role` — Target role (`editor`, `viewer`)

### th member invitations

List open invitations without credentials.

- `--team` — Connection alias or ID
- `--limit` — Rows per page (default 50)
- `--cursor` — Opaque position from the previous page

### th member revoke

Cancel a single invitation.

- `--team` — Connection alias or ID
- `<invitation>` — Invitation ID
- `--review` — Save a review for later confirmation without applying it
- `--confirm` — Apply the saved review by ID without repeating action inputs

### th member role

Assign Editor or Viewer access.

- `--team` — Connection alias or ID
- `<member>` — Member ID or unique name
- `<role>` — Target role (`editor`, `viewer`)

### th member remove

Remove a member and revoke future access.

- `--team` — Connection alias or ID
- `<member>` — Member ID or unique name
- `--review` — Save a review for later confirmation without applying it
- `--confirm` — Apply the saved review by ID without repeating action inputs

### th member leave

Leave the team and keep local files.

- `--team` — Connection alias or ID
- `--review` — Save a review for later confirmation without applying it
- `--confirm` — Apply the saved review by ID without repeating action inputs

### th publish

Share selected changes with your team and preview Skill impact.

- `--apply` — Proceed without prompting or a separate review
- `--dry-run` — Inspect without writing or saving a review
- `<paths>` — Files or directories relative to the workspace
- `--all` — Select changes to default paths and files in the adopted team version
- `--staged` — Use the index
- `--worktree` — Use working files
- `--message, -m` — Publication message
- `--review` — Save a review for later confirmation without applying it
- `--confirm` — Apply the saved review by ID without repeating action inputs

### th status

See local changes and unfinished work.

- `--limit` — Rows per page (default 50)
- `--cursor` — Opaque position from the previous page
- `--preview` — Inspect a frozen preview
- `--request` — Check a receipt without sending content
- `--for` — Check prerequisites of one operation

### th diff

Compare local layers or incoming changes.

- `--limit` — Rows per page (default 50)
- `--cursor` — Opaque position from the previous page
- `--incoming` — Compare the downloaded target against the adopted base
- `<paths>` — Files or directories relative to the workspace

### th sync

Fetch and adopt the team version, keeping personal changes.

- `--dry-run` — Inspect without writing or saving a review
- `--fetch-only` — Download without adoption
- `--to` — Adopt a reviewed full commit ID

### th repo search

Match all terms across repository name and purpose.

- `<keyword>` — Search text
- `--limit` — Rows per page (default 50)
- `--cursor` — Opaque position from the previous page

### th repo ensure

Clone or reuse the verified project.

- `<repository>` — GitHub owner/repository

### th repo list

List registered repositories.

- `--limit` — Rows per page (default 50)
- `--cursor` — Opaque position from the previous page

### th repo status

Inspect existing checkouts without fetching.

- `--limit` — Rows per page (default 50)
- `--cursor` — Opaque position from the previous page

### th repo show

Show one catalog entry and local state.

- `<repository>` — GitHub owner/repository

### th repo add

Register a GitHub repository in the local catalog.

- `<repository>` — GitHub owner/repository
- `--description` — Local purpose, defaults to the GitHub description

### th repo remove

Delist a repository locally, retaining its checkout.

- `<repository>` — GitHub owner/repository

### th repo sync

Fast-forward the clean default branch of one project.

- `<repository>` — GitHub owner/repository

### th skill install

Link trusted workspace Skills into ~/.agents/skills.

- `<names>` — One or more workspace Skill names
- `--all` — Select all in this workspace
- `--dry-run` — Inspect without writing or saving a review
- `--replace-from` — For one name only, replace a link to this exact absolute source directory

### th skill uninstall

Remove only user links to this workspace, keeping the Skills.

- `<names>` — One or more workspace Skill names
- `--all` — Select all in this workspace
- `--dry-run` — Inspect without writing or saving a review

### th skill list

List Skill sources, user links and conflicts.

- `--limit` — Rows per page (default 50)
- `--cursor` — Opaque position from the previous page

### th skill search

Match all terms across names, descriptions, tags and keywords.

- `<keyword>` — Search text
- `--limit` — Rows per page (default 50)
- `--cursor` — Opaque position from the previous page

### th skill show

Read one skill and list its resources.

- `<name>` — Skill name
- `--source` — Choose an exact skill directory

## Operator operations

### th operator seed

Write the built-in workspace template to a new or empty directory.

- `<directory>` — Local seed directory before Git initialization

### th operator bootstrap

Check a private seed and establish the first Owner in a private terminal.

- `--space` — Cell Space name
- `--cell` — Cell service name
- `--realm` — Configured Realm UUID
- `--repository` — Private GitHub OWNER/REPO
- `--branch` — Seed branch
- `--seed` — Local full checkout of the pushed seed
- `--application` — Disambiguate the Google Web application
- `--create` — Create or resume a new Workspace by name
- `--reuse` — Reuse a listed Workspace by exact ID
