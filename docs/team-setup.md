# Start a team

A team needs one Cell service, a business Workspace and a private GitHub branch. The **operator** manages hosting and repository access. The **team lead** signs in as an application user and becomes the Workspace Owner. One person can perform both roles. Members use `th` without a Cell platform account, a Cell CLI installation or access to the resource repository.

## Prepare the Space and sign-in

Use the [build prerequisites](../CONTRIBUTING.md) and [matching Cell CLI](getting-started.md#check-the-local-service). Run the operator commands from the source root. Start in a private terminal.

```sh
cell login
cell me
cell space list
```

Choose a dedicated Space or create one with `cell space create <name>`. Set `SPACE` to the verified **name** and `CELL_NAME` to the desired service name, for example `team-harness`. Check `cell space get "$SPACE"` before writing. Save any platform receipts privately.

In [Cell App identity](https://github.com/opncool/cell-sdk/blob/v0.13.0/docs/development.md#application-identity), create a Realm for your users, allow the intended registrations and bind it as the Space default. Register a Google Web client in Google Cloud and a Google Web application in this Realm. Keep the provider secret in Cell. Set these exact values in both systems.

| Field | Value |
| --- | --- |
| Allowed origin | `http://127.0.0.1:13315` |
| Redirect URI | `http://127.0.0.1:13315/callback` |

Record the Realm ID for `TH_REALM_ID`. Verify discovery without a session.

```sh
curl -fsS -H 'Content-Type: application/json' -H 'Origin: http://127.0.0.1:13315' \
  -d '{}' "https://api.cell.cool/applications/$SPACE/auth/applications"
```

Check the default `binding_id` and the intended Google Web entry in `items`. Its `id` is the Cell application ID. The binding, Realm, application and Google client each have distinct identifiers. If several apps match, members select the Cell application with `th login --application <id>`.

## Establish the first Owner

Do this **before** configuring the service. A new `th` deployment needs a verified Workspace ID. Visiting its public URL or signing in to the platform cannot claim ownership.

The lead needs an authenticated application client in the intended Realm for this one-time operation. Use an existing [Cell application client](https://github.com/opncool/cell-sdk/blob/v0.13.0/crates/cell-sdk/js/README.md) if available. For a new integration, follow the [Cell Web sign-in flow](https://github.com/opncool/cell-sdk/blob/v0.13.0/docs/development.md#web-applications). A trusted local client can use the registered loopback callback directly.

1. Listen on `127.0.0.1:13315` before starting. POST JSON under `https://api.cell.cool/applications/<space>/auth/` with the registered Origin. Call `start` with the discovered `binding_id`, `application_id` and registered `redirect_uri`.
2. Verify the returned binding and Google authorization destination. Open `authorization_url` in the lead's browser. Check the callback host, path and exact state. Send `complete` once with the original three fields, the attempt's `binding` and `state` and the single-use `code`.
3. Keep the issued `session_token` in memory. Send it as `X-Cell-Session` to `account` with an empty JSON object. Verify the intended lead and application. Exclude callback parameters and session data from logs.

Use [Workspace operations](https://github.com/opncool/cell-sdk/blob/v0.13.0/docs/development.md#application-workspaces) as the lead. The JavaScript examples assume a signed-in SDK client called `client`. Direct clients POST to `workspace` with the same Origin and application session. Use `{"action":"list","page_index":0,"page_size":100}` for the first page. For `get` and `members`, pass the selected `workspace_id` alongside `action`.

1. Call `client.workspaces.list()` and inspect all pages. Reuse the exact intended ID if it exists. Names can repeat.
2. For a new team only, create and save the following request with fresh UUIDs before sending it. Keep the values for recovery.

   ```js
   const request = {
     name: "Design team",
     workspace_id: crypto.randomUUID(),
     operation_id: crypto.randomUUID(),
   }
   ```

   Call `await client.workspaces.create(request)`. For a direct client, add `"action": "create"` to the request. If the response is lost, list memberships and look up the original ID. Reuse the exact request for any retry.
3. Check `await client.workspaces.get(id)` and `await client.workspaces.members(id)` using the selected Workspace ID. Confirm an active Workspace, the intended lead as sole Owner and, for a new team, one member. Give the operator only this Workspace ID for `TH_WORKSPACE_ID`. Close the temporary application session.

## Initialize the private repository

Use an empty **private** GitHub repository dedicated to this team. For a new repository set `RESOURCE_URL` to its credential-free clone URL and `SEED` to a new directory outside this source checkout. Review the [example](../examples/team/) and customize it before pushing.

```sh
git init -b main "$SEED"
cp -R examples/team/. "$SEED/"
git -C "$SEED" add -A
git -C "$SEED" diff --cached
git -C "$SEED" commit -m "Initialize team instructions and example Skill"
git -C "$SEED" remote add origin "$RESOURCE_URL"
git -C "$SEED" push origin main
git -C "$SEED" rev-parse HEAD 'HEAD^{tree}'
```

For an existing repository, review **all ancestors** for disclosure and verify linear history before connecting. Members can keep every fetched commit, including deleted files. A reviewed README-only branch is sufficient. An empty branch needs its first commit. If history is unsuitable, start a fresh repository from reviewed content. Preserve the old history separately.

Give the service a credential limited to that repository with Contents read/write and Metadata read-only. Keep the branch fast-forward only and make the service its only writer after setup.

## Configure and deploy

Set the four [service variables](../apps/th-server/README.md#configuration) in the operator shell, including `TH_GITHUB_REPOSITORY` in `owner/repository` form and `TH_GITHUB_BRANCH` matching the official branch. Create a new Cell once. For an existing Cell, inspect its release, environment and rollback options first.

```sh
cell cell create "$CELL_NAME" --space "$SPACE" --auth public
cell env list --space "$SPACE" --cell "$CELL_NAME"
```

Create only missing entries. A zero expected version protects existing values. Use a private shell with tracing disabled. Stop on any error, check the target and read back entry versions before resuming.

```sh
cell env set --space "$SPACE" --cell "$CELL_NAME" --public --expected-version 0 TH_REALM_ID "$TH_REALM_ID"
cell env set --space "$SPACE" --cell "$CELL_NAME" --public --expected-version 0 TH_WORKSPACE_ID "$TH_WORKSPACE_ID"
cell env set --space "$SPACE" --cell "$CELL_NAME" --public --expected-version 0 TH_GITHUB_REPOSITORY "$TH_GITHUB_REPOSITORY"
cell env set --space "$SPACE" --cell "$CELL_NAME" --public --expected-version 0 TH_GITHUB_BRANCH "$TH_GITHUB_BRANCH"
```

Pipe the repository credential directly from your secret source to `cell env set --space "$SPACE" --cell "$CELL_NAME" --expected-version 0 TH_GITHUB_TOKEN --value-stdin`. Check the Cell scope, four variables and one secret with `cell env list`. Keep credentials out of command arguments and terminal recordings. Follow [packaging and deployment](../apps/th-server/README.md#independent-deployment) and verify the active release and limits before continuing.

## Verify before inviting anyone

Use the service's canonical HTTPS URL including the Cell path and trailing slash. The default is `https://<space>.run.cell.cool/<cell-name>/`. Set `SERVICE` to that URL.

```sh
curl -fsS "${SERVICE}health"
curl -fsS "${SERVICE}v1/info"
curl -sS -o /dev/null -w '%{http_code}\n' "${SERVICE}v1/head"
```

Expect the running version, exactly `space` and `workspace_id` matching the setup, then HTTP 401. Stop if any check fails. The Owner can now run `th login` in a private terminal, enter the stable URL and authorize the browser. Set `TEAM` to the returned connection alias.

```sh
th whoami --team "$TEAM" --json
th member list --team "$TEAM" --json
th init ./team-work --team "$TEAM"
git -C ./team-work rev-parse HEAD 'HEAD^{tree}'
```

Compare both Git IDs to the reviewed official revision. Confirm the Owner and Workspace before granting access. When approved, run `th member invite --team "$TEAM" --role editor` privately and deliver the one-use link directly to the intended member. They type or paste it at the visible `th login` prompt, verify the team, account and role, then [initialize their own copy](getting-started.md#connect-to-a-team). Check the member ID and role on both sides. If invitation creation was interrupted, inspect `th member invitations --team "$TEAM"` and revoke any undelivered invitation by its ID before replacing it.

For a first [reviewed publication](getting-started.md#share-a-tested-change), verify the other member can sync and use the selected files. Keep private edits local. Removing a member blocks new requests and leaves already downloaded files in their possession.
