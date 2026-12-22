# Start a team

A team needs one Cell service, a business Workspace and a private GitHub branch. The **operator** manages hosting and repository access. The **team lead** signs in as an application user and becomes the Workspace Owner. One person can perform both roles. Members use `th` without a Cell platform account, a Cell CLI installation or access to the resource repository.

For [Team Secrets](secrets.md), configure a dedicated `TH_SECRETS_KEK` in this service's Cell secrets and arrange protected backup of that key and the Workspace KV record. Follow the [service configuration and recovery instructions](../apps/th-server/README.md#team-secrets). Verify a new member can sign in, run with synthetic data and sync before using business credentials.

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

Set `TH_REALM_ID` to the verified Realm UUID. Keep it distinct from the Space binding, Cell application and Google client IDs.

## Initialize the private repository

Use an empty **private** GitHub repository dedicated to this team. For a new repository set `RESOURCE_URL` to its credential-free clone URL and `SEED` to a new directory outside this source checkout. The CLI includes the [workspace template](../examples/workspace/). Generate it locally before initializing Git. Review the guidance, catalog and example Skill and customize them before pushing. The seed command creates files only. Members will receive the committed version when they join.

```sh
th operator seed "$SEED"
git init -b main "$SEED"
git -C "$SEED" add -A
git -C "$SEED" diff --cached
git -C "$SEED" commit -m "Initialize team instructions and example Skill"
git -C "$SEED" remote add origin "$RESOURCE_URL"
git -C "$SEED" push origin main
git -C "$SEED" rev-parse HEAD 'HEAD^{tree}'
```

For an existing repository, review **all ancestors** for disclosure and verify linear history before connecting. Members can keep every fetched commit, including deleted files. A reviewed README-only branch is sufficient. An empty branch needs its first commit. If history is unsuitable, start a fresh repository from reviewed content. Preserve the old history separately.

Give the service a credential limited to that repository with Contents read/write and Metadata read-only. Keep the branch fast-forward only and make the service its only writer after setup.

## Establish the first Owner

The operator needs GitHub CLI (`gh`) read access to the private repository and a full local clone at the pushed branch head. Set `TH_GITHUB_REPOSITORY` to its exact `OWNER/REPO`, `TH_GITHUB_BRANCH` to the branch and `SEED` to the checkout. Freeze the branch during setup and check the seed hash again before deployment. The lead needs a local browser with the registered loopback callback. Run together in a private terminal.

```sh
th operator bootstrap --space "$SPACE" --cell "$CELL_NAME" --realm "$TH_REALM_ID" \
  --repository "$TH_GITHUB_REPOSITORY" --branch "$TH_GITHUB_BRANCH" --seed "$SEED" \
  --create "Design team"
```

The client checks privacy, linear history and seed contents before sign-in. Verify the displayed Space, seed and Google Web application. If discovery reports several applications, select the intended Cell ID with `--application`. The lead signs in and checks the account and all accessible Workspaces. Names can repeat. For an existing team replace `--create "Design team"` with `--reuse <workspace-id>` or omit both options and enter the exact ID at the prompt.

Confirm creation only for a new team. The client saves a private request under `~/.th/bootstrap-<space>_<cell>.json` before sending. After an interruption, repeat the same command from the original home with the same account. Keep the request until setup has been verified. Recovery checks the saved Workspace ID first and uses the original operation ID for any confirmed retry.

The client verifies an active Workspace, the lead as sole Owner and exactly one member for a new team. It revokes the temporary application session without storing it as a member credential. If revocation is uncertain, check the application session separately. Set `TH_WORKSPACE_ID` from the verified result and review the four printed configuration commands. Deployment remains a separate operator action.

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

Pipe the repository credential directly from your secret source to `cell env set --space "$SPACE" --cell "$CELL_NAME" --expected-version 0 TH_GITHUB_TOKEN --value-stdin`. Check the Cell scope, four variables and the repository credential with `cell env list`. To enable Team Secrets, supply the dedicated wrapping key separately using the same protected input method. Keep credentials out of command arguments and terminal recordings. Follow [packaging and deployment](../apps/th-server/README.md#independent-deployment) and verify the active release and limits before continuing.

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
