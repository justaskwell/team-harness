# Security and sensitive reports

Team Harness is a source preview. Use the [service guide](apps/th-server/README.md) to configure a trusted gateway. Health and team discovery are public. Git, membership and publication require verified access. A user allowed to fetch can keep the branch's full history after access ends. Review all ancestors before sharing a repository.

Treat invitation links as single-use credentials. Verify the service URL with the operator and check the account and role in the private terminal. Keep session material in the system credential store. Protect the workspace, including local previews, request records and Git recovery refs. Review instructions and scripts before using them.

Install only from a trusted source. A release checksum can detect a corrupt download. Anyone able to replace both an archive and its checksum can alter the program. Keep independently installed Skills under your own update policy.

If the repository offers **Security → Report a vulnerability**, use that private channel. Otherwise contact a maintainer privately or request a private contact without including details in a public discussion. Include the affected revision, expected and observed behavior and a minimal example using synthetic data.

Keep credentials, authorization links, account identifiers, repository contents and raw session logs out of public reports. If a credential has been disclosed, revoke or rotate it through its provider. Removing a file from the current tree leaves earlier Git history intact.
