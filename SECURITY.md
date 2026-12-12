# Security

Please report vulnerabilities privately, through GitHub's
**Report a vulnerability** button on the repository's Security tab, not in a
public issue. You'll get a reply within a week.

Only the latest release is supported.

hex runs AI agents with your permissions. What it trusts, what it does to
limit them (approval cards, read-only reviewers, Docker sandboxes, where API
keys are kept) and what it leaves open is in
[docs/SECURITY-MODEL.md](docs/SECURITY-MODEL.md); the sandbox design is in
[docs/SANDBOX.md](docs/SANDBOX.md) and how releases are built and signed is in
[docs/RELEASING.md](docs/RELEASING.md).
