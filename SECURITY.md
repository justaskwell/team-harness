# Security and sensitive reports

Use the [service guide](apps/th-server/README.md) to configure a trusted gateway. Health and team discovery are public. Git, membership and publication require verified access. A user allowed to fetch can keep the branch's full history after access ends. Review all ancestors before sharing a repository.

The login prompt displays team URLs and invitation links as you enter them. Anyone who can see your terminal can read them. An unused invitation can grant one person access, so share it with the intended member and revoke it if delivered to the wrong person. Check the destination, account and role before accepting. Protect the workspace, including local previews, request records and Git recovery refs. Review instructions and scripts before using them.

The CLI saves one plaintext session per verified connection in `~/.th/credentials/` on macOS and Linux. It requires a private directory (`0700`) and owner-only regular files (`0600`). Other processes running as your OS user and anyone with access to unencrypted backups can read those sessions. Keep this directory out of shared storage, repositories and diagnostic bundles. Use `th logout --team <alias>` to sign out and check whether the service confirmed revocation.

[Team Secrets](docs/secrets.md) relies on the trusted service, online membership checks and the device key store. The service operator and eligible sessions can obtain the full table. Keep `~/.th/secrets/`, the OS key store, tokens and deployment keys out of diagnostic bundles and Git. Protect server traffic from body logging. Treat any process using the table as able to disclose its contents. Child processes, terminal recordings, memory inspection, dumps and swap are outside the CLI's control. Offline copies and already started programs can outlive membership. Revoke sessions and rotate credentials with their issuers when access ends.

Scheduled checks run as your OS user. Review the command, scripts, helpers and dependencies before enabling a task. A private working copy and filtered environment do not isolate a process from your files or account. Keep secrets out of recipes and arguments. Disable scheduled tasks before removing a client installation. See [execution and permissions](docs/schedules.md#what-to-trust).

Install only from a trusted source. A release checksum can detect a corrupt download. Anyone able to replace both an archive and its checksum can alter the program. Keep independently installed Skills under your own update policy.

If the repository offers **Security → Report a vulnerability**, use that private channel. Otherwise contact a maintainer privately or request a private contact without including details in a public discussion. Include the affected revision, expected and observed behavior and a minimal example using synthetic data.

Keep credentials, authorization links, account identifiers, repository contents and raw session logs out of public reports. If a credential has been disclosed, revoke or rotate it through its provider. Removing a file from the current tree leaves earlier Git history intact.
