# Jewel

Jewel is a self-hosted Git forge with agent editing, review, merge and deployment workflows.
The public beta is intended for evaluation on isolated Linux hosts. See [progress and outstanding production checks](docs/PROGRESS.md).

See the [Chinese README](README.md), [roadmap](docs/ROADMAP.md), and [status](docs/STATUS.md).

On a fresh Linux amd64 host, use the version-specific commands and Docker ZIP in
[Releases](https://github.com/LYOfficial/Jewel/releases). Check the [installation prerequisites](docs/OPERATIONS.md#install-from-a-verified-archive)
including Docker's classic image store. You can also use the [Compose source build](docs/OPERATIONS.md#compose-quick-start)
or [native x86_64 and ARM64 packages](docs/OPERATIONS.md#linux-packages).
For a [mixed worker pool](docs/OPERATIONS.md#mixed-architecture-worker-pools), use the offline tool on main to verify the two packages and prepare the extra node binary. The main branch also supports [rolling worker updates](docs/OPERATIONS.md#rolling-worker-updates).
Sign in on loopback, change the initial password, then create a private repository and
[commit a README](docs/OPERATIONS.md#first-commit-in-the-browser). Use a new branch and a pull request
for the next change. No model or external account is required for this workflow.
On `main`, return to the dashboard and [check your first agent run](docs/OPERATIONS.md#prepare-your-first-agent-run) before you create a task. Dispatch remains a separate action.
After dispatch, a human superadmin can [review monthly gateway usage and cost estimates](docs/OPERATIONS.md#historical-gateway-costs).

The server accepts
[TOML and environment overrides](docs/OPERATIONS.md#server-configuration).
[Offline backups](docs/OPERATIONS.md#backup-and-restore) include SQLite, Git and
the effective server settings. Keep the master key separately.
Before upgrading, use the main branch's [restore rehearsal](docs/OPERATIONS.md#verify-a-backup-before-upgrading)
to check the backup and test migrations on a temporary copy.
The current main branch also supports [encrypted copies of individual checkpoints](docs/OPERATIONS.md#save-an-encrypted-checkpoint) with a separate offline reader.

[v0.1.0-beta.1](https://github.com/LYOfficial/Jewel/releases/tag/v0.1.0-beta.1) passed the [raw ZIP installation checks](https://github.com/LYOfficial/Jewel/actions/runs/52718786681) in independent Ubuntu 22.04, Ubuntu 24.04 and Debian 12 guests. With the Jewel checkout and ZIP already available, VM preparation through readiness took 60.40, 54.27 and 47.55 seconds respectively. Each guest passed a private push, a cross-volume restore and all 16 demo scenarios. Use the release tag for these packages. The main branch includes subsequent work.

The web interface is built with Next.js, React, TypeScript, and Tailwind CSS. It is statically exported during the Docker build and embedded in the Rust binary. Sign in with the bootstrap administrator account and change its password before managing infrastructure.

The [Compose demo](scripts/e2e-demo.sh) exercises Git Smart HTTP, SSH workers, Agent review and rework, tested merges, deployment and rollback, Harness evaluation, Docker management, imports and HTTPS forwarding through an enrolled deployment node. It uses a scripted model and Pebble. For HTTPS, create a [personal Git token](docs/OPERATIONS.md#personal-git-tokens) scoped to one repository. [Git over SSH](docs/OPERATIONS.md#git-over-ssh) is optional and supports personal Ed25519 keys.

Superadmins can issue [external agent Git tokens](docs/OPERATIONS.md#external-agent-git-tokens) with read access to one repository and push access restricted to a branch prefix.

Export the [OpenAPI 3.1 document](docs/API.md#openapi) for repositories, issues, reviews and other Forge operations with `jewel-server openapi`, or download it using an authenticated session.

Superadmins can configure [signed HTTPS webhooks](docs/API.md#repository-webhooks) in repository settings for Git pushes, pull requests, reviews, runs and deployments. Send a test and inspect delivery attempts and retries there.

Signed-in members can browse their own repositories, authorized organization repositories, and public and internal code. The web editor and personal Git token options follow Git read and push permissions.

Choose the default branch when creating a repository. Writers can [create the first commit in the browser](docs/OPERATIONS.md#first-commit-in-the-browser) with one or more files. The default branch is protected from subsequent direct edits.

The editor lets writers [rename, move and delete text files](docs/OPERATIONS.md#moving-and-deleting-files-in-the-browser) in one commit. Undo changes before committing or review the latest contents if someone pushes first.

The [Branches page](docs/OPERATIONS.md#branches-and-tags) lets readers filter branches, search lightweight and annotated tags across pages, copy object IDs and page through a fixed commit's history by file or directory.
Writers can create tags at a reviewed branch tip and delete them after confirming the exact tag name and object ID.

Search issues by title and state, comment and link work in the same repository. When you [create a task from an issue](docs/OPERATIONS.md#issues-and-linked-work), you write the instructions separately.

Personal repository owners and superadmins can [edit, close or reopen ordinary pull requests](docs/OPERATIONS.md#ordinary-pull-request-changes). Changes require fresh approvals and preserve the review history.

Reviewers can post a comment without approving or requesting changes, and jump from a conflict to the file diff. The web approval and merge action stays disabled for ordinary pull requests while the preview reports conflicts.
On added or deleted lines, reviewers can [assign a severity and suggest a change](docs/API.md#review-and-conflict-handling). These comments never apply edits or block a merge.

When merging an ordinary pull request manually, choose a merge commit, squash the changes into one commit, or [rebase individual commits](docs/API.md#merge-methods) with their original authors and messages.

Superadmins can create organizations and [manage organization-wide Git roles](docs/OPERATIONS.md#organization-membership) in the administration page. Organization owners can also import repositories.

Personal owners and superadmins can [grant access to one repository](docs/OPERATIONS.md#repository-members) by username. Repository admins can manage read and write access. The roster shows what access would remain after removing each direct grant.

Personal owners and superadmins can [change repository visibility](docs/OPERATIONS.md#repository-visibility). Both internal and public repositories allow all signed-in members to read and clone code.

GitHub and Gitee sign-in requires an existing linked account. One-time imports use a separate read-scoped PAT and preserve branch and tag object IDs, signed commits and discussion attribution. The offline integration test uses local TLS fixtures for both providers. See [scope and exclusions](docs/OPERATIONS.md#one-time-repository-imports).
