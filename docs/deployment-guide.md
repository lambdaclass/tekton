# Deployment Guide

Complete guide to deploying Tekton from scratch and maintaining it afterwards.

## Prerequisites

**Local machine:**
- [Nix installed](https://nixos.org/download/) with flakes enabled
- SSH key pair (`ssh-keygen -t ed25519` if you don't have one)
- Git

**Server:**
- A Hetzner dedicated server (e.g., AX41-NVMe) with at least 2 disks

**External services (set up before or during install):**
- [Cloudflare](https://dash.cloudflare.com) account with your domain added
- A private [GitHub App](#2-github-app) owned by your org, for the preview webhook and the dashboard's task commits and PRs
- [GitHub OAuth App](https://github.com/settings/developers) for dashboard login
- Claude Max/Teams subscription

## External Services Setup

### 1. Cloudflare DNS + Origin CA

#### Add your domain to Cloudflare

1. Create a [Cloudflare account](https://dash.cloudflare.com/sign-up) if you don't have one
2. Click **Add a site** and enter your domain (e.g., `example.com`)
3. Select the **Free** plan
4. Cloudflare will scan your existing DNS records — review and confirm
5. Cloudflare will give you two nameservers (e.g., `anna.ns.cloudflare.com`, `bob.ns.cloudflare.com`)
6. Go to your domain registrar and **replace your current nameservers** with the Cloudflare ones
7. Back in Cloudflare, click **Done, check nameservers**

Nameserver propagation can take up to 24 hours, but usually completes within minutes. Cloudflare will email you when the domain is active.

#### Set SSL/TLS mode to Full (strict)

**Critical** — without this, preview URLs will show `NET::ERR_CERT_AUTHORITY_INVALID` in the browser.

1. Go to **Cloudflare Dashboard > your domain > SSL/TLS > Overview**
2. Set the encryption mode to **Full (strict)**
3. Under Edge Certificates, enable **Always Use HTTPS**

Origin CA certificates are only trusted by Cloudflare's proxy, not by browsers directly. "Full (strict)" ensures Cloudflare validates the Origin CA cert on the server and presents its own trusted certificate to browsers.

#### Generate an Origin CA certificate

1. Go to **Cloudflare Dashboard > your domain > SSL/TLS > Origin Server**
2. Click **Create Certificate**
3. Keep the default key type (RSA)
4. Set hostnames to: `*.yourdomain.com` and `yourdomain.com`
5. Choose validity period (15 years recommended)
6. Click **Create**
7. **Important**: You will see two text boxes — the **Origin Certificate** and the **Private Key**. Copy each one and save them as separate `.pem` files (e.g., `cloudflare-origin.pem` and `cloudflare-origin-key.pem`). **The private key is only shown once** — if you lose it, you'll need to generate a new certificate.

The setup script will prompt for these file paths and upload them to the server.

#### Configure DNS records

In Cloudflare DNS, add these records (all must be **Proxied** — orange cloud icon):

| Type | Name | Content | Proxy |
|------|------|---------|-------|
| A | `dashboard` | `YOUR_SERVER_IP` | Proxied |
| A | `*` | `YOUR_SERVER_IP` | Proxied |
| A | `@` | `YOUR_SERVER_IP` | Proxied |

The wildcard record covers preview subdomains (e.g., `42.yourdomain.com`) and the webhook subdomain.

**Important**: All records must be **proxied** (orange cloud). If set to "DNS only" (grey cloud), browsers will connect directly to your server and reject the Origin CA certificate.

### 2. GitHub App

The preview webhook and the dashboard authenticate to GitHub as a GitHub App. For each request they mint an installation token that expires after one hour and is limited to one repo and the minimum permission.

The preview webhook uses:

- `contents: read` to look up commits, read `preview-config.nix`, and clone inside the preview container;
- `pull_requests: write` to add the preview link to the PR description.

The dashboard uses:

- `contents: read` to fetch task repos into its host mirrors;
- `contents: write` to create task branches and commits. GitHub signs these commits as the App (e.g. `tekton[bot]`), so they show as verified; each one carries a `Tekton-Task` trailer and a `Co-authored-by` trailer for the person the task ran for (see [Task pipeline](#task-pipeline) for intake tasks);
- `pull_requests: write` to open the PRs of intake tasks, which nobody opens by hand.

A PR opened with the dashboard's **Create PR** button still uses the clicking user's own OAuth token, so GitHub keeps them from approving it themselves.

Personal Access Tokens are not supported. The webhook refuses to start if `GITHUB_TOKEN` is set in `preview.env`.

**Register the App** at **Org settings > Developer settings > GitHub Apps > New GitHub App** (`https://github.com/organizations/<org>/settings/apps/new`):

1. **GitHub App name**: e.g., "Tekton"
2. **Homepage URL**: `https://dashboard.yourdomain.com`
3. **Webhook**: uncheck **Active**. Previews are triggered by the per-repo webhooks (see [Post-setup](#step-3-post-setup)), not by App events.
4. **Repository permissions**: set **Contents** and **Pull requests** to *Read and write*. **Metadata** becomes *Read-only* automatically. Leave everything else at *No access*.
5. **Where can this GitHub App be installed?**: **Only on this account**. A private App can't be installed by any other account.
6. Click **Create GitHub App**.
7. Note the **App ID** shown under **About** on the App's settings page.
8. Under **Private keys**, click **Generate a private key**. A `.pem` file downloads. This is the most sensitive secret in the deployment: it can mint tokens for every repo the App is installed on. Keep it out of shared drives and chat, and delete your local copy once it's uploaded.

**Install the App**: on the App's page, click **Install App**, choose your org, select **Only select repositories**, and pick the repos that should get previews or tasks. After installing, the browser lands on `https://github.com/organizations/<org>/settings/installations/<installation-id>`. The number at the end is the **installation ID**.

Only repos owned by the installation's account can get tokens. If `ALLOWED_REPOS` lists repos from another owner, their previews and tasks will fail.

The setup scripts ask for:
- **Path to the App's private key** (`setup.sh`, local), uploaded to `/var/secrets/github-app.pem`, owned by root, mode `0400`
- **App ID** and **installation ID** (`server-setup.sh`), written to `preview.env` and `dashboard.env`

**Rotating the key**: generate a new private key on the App's settings page, replace `/var/secrets/github-app.pem` (root, `0400`), run `systemctl restart preview-webhook dashboard`, check that a preview still gets created and a task still pushes, then delete the old key on the App's settings page.

### 3. GitHub OAuth App

The dashboard uses GitHub OAuth for login. Users must be members of a specified GitHub organization to access it. Their OAuth token is used for what must run with the person's own access: checking that they can read or push to a repo before a preview or task, listing branches, showing diffs, and opening a PR with **Create PR**. Task branches and commits use the [GitHub App](#2-github-app).

1. Go to [GitHub Settings > Developer settings > OAuth Apps](https://github.com/settings/developers)
2. Click **New OAuth App**
3. Fill in:
   - **Application name**: e.g., "Preview Dashboard"
   - **Homepage URL**: `https://dashboard.yourdomain.com`
   - **Authorization callback URL**: `https://dashboard.yourdomain.com/api/auth/callback`
4. Click **Register application**
5. Note the **Client ID** (shown on the app page)
6. Click **Generate a new client secret** and **copy it immediately** — it's only shown once

The setup script will prompt for:
- **GitHub OAuth App Client ID** — the Client ID from step 5
- **GitHub OAuth App Client Secret** — the secret from step 6
- **GitHub organization** — only members of this org can log in (e.g., `lambdaclass`)

**Important**: The OAuth App requests `repo` and `read:org` scopes. The `repo` scope lets the dashboard check each user's access to private repos and open PRs as them. The `read:org` scope is used to verify org membership.

## First-Time Setup

### Step 1: Prepare the Hetzner server

1. Order a dedicated server at [Hetzner Robot](https://robot.hetzner.com)
2. Wait for provisioning and note your server IP
3. Activate rescue mode: **Server > Rescue tab > Activate Linux 64-bit**
4. Reset the server: **Reset tab > Hardware reset**
5. Wait ~1 minute for the server to boot into rescue mode
6. Verify you can SSH in: `ssh root@YOUR_SERVER_IP`

### Step 2: Run setup.sh

```bash
./setup.sh
```

Or, if NixOS is already installed (e.g., re-running after a failed setup):

```bash
./setup.sh --skip-install
```

#### What setup.sh does

The script runs through 3 phases:

**Phase 1: Gather information (local)**
- Prompts for your server IP and selects your SSH key
- SSHes into rescue mode to auto-detect: gateway IP, network interface (translates rescue `eth0` to predictable name like `enp3s0`), prefix length, disk devices, and kernel modules
- Asks for secret file paths to upload (Cloudflare cert + key, GitHub App private key)
- Shows a summary and asks for confirmation

With `--skip-install`, rescue-mode hardware detection is skipped (the server is already running NixOS).

**Phase 2: Install NixOS**
- Copies `initial-install/` to a temp directory, substitutes detected hardware values
- Runs [nixos-anywhere](https://github.com/nix-community/nixos-anywhere) to install NixOS remotely (takes 5-10 minutes)
- Waits for the server to reboot and come back online

Skipped with `--skip-install`.

**Phase 3: Server setup**
- Clones this repository on the server at `/opt/src/`
- Uploads secret files to `/var/secrets/` (Cloudflare certs, GitHub App private key as `github-app.pem`, root `0400`)
- SSHes into the server and runs `server-setup.sh` interactively

#### What server-setup.sh does (runs on the server)

The `server-setup.sh` script is the main server-side configuration tool. It prompts for all configuration values and handles the full build:

1. **Configuration prompts**: domain, GitHub OAuth App credentials, GitHub organization, webhook secret, GitHub App ID and installation ID, allowed repos, SSH public key
2. **Hardware detection**: auto-detects server IP, gateway, interface, disks, and kernel modules from the running system
3. **Secret generation**: JWT secret, root SSH key
4. **NixOS configuration**: backs up the current configs to `/var/backups/nixos/`, writes the server's values to `/etc/nixos/host.nix` (see [Host-specific configuration](#host-specific-configuration-hostnix)), and copies the shared files, `configuration.nix` included, to `/etc/nixos/`. If `host.nix` already exists it's kept unless you choose to replace it.
5. **Environment files**: writes `dashboard.env`, `preview.env`, and Caddy webhook route
6. **NixOS rebuild**: runs `nixos-rebuild switch` (handles Caddy hash auto-fix on first build)
7. **Cloudflare cert permissions**: fixes cert ownership for Caddy
8. **Dashboard build**: builds frontend (React) and backend (Rust) from the repo
9. **Webhook build**: builds the preview webhook service (TypeScript)
10. **Container closures**: pre-builds agent and preview container closures
11. **Service startup**: starts dashboard and webhook services, verifies they're running
12. **Claude login**: interactive Claude Code authentication

You can also run `server-setup.sh` standalone (SSH into the server and run `cd /opt/src && ./server-setup.sh`).

### Step 3: Post-setup

After setup completes, you'll see a summary with:
- Dashboard URL
- Webhook URL and secret (for GitHub webhook config)
- DNS records to add
- Quick start commands

**Configure the GitHub webhook** on each repo:
1. Go to **Settings > Webhooks > Add webhook**
2. **Payload URL**: `https://webhook.yourdomain.com/webhook/github`
3. **Content type**: `application/json`
4. **Secret**: The webhook secret from setup
5. **Events**: Select "Pull requests" only

## Deploying Changes

After making changes to the codebase, use `deploy.sh` to update the server. It pushes your current branch, pulls it on the server, and builds everything remotely — no local builds needed.

```bash
./deploy.sh <server-ip>                    # Deploy everything
./deploy.sh <server-ip> dashboard          # Dashboard only (backend + frontend)
./deploy.sh <server-ip> webhook            # Preview webhook only
./deploy.sh <server-ip> nix                # NixOS configs only (build, diff, switch)
./deploy.sh <server-ip> nix-agents         # NixOS configs + rebuild agent closure
./deploy.sh <server-ip> nix-previews       # NixOS configs + rebuild preview closures
```

### How deploy.sh works

1. Ensures a git clone exists at `/opt/src/` on the server (creates on first run)
2. Pushes your current branch to origin and pulls it on the server
3. Checks the GitHub App configuration (`preflight_github_app`): `preview.env` must not set `GITHUB_TOKEN`, both `preview.env` and `dashboard.env` must set the three `GITHUB_APP_*` variables, and `/var/secrets/github-app.pem` must exist, owned by root, mode `0400`. On failure it prints the migration steps and stops before anything is installed. It only checks names, paths and modes, never values.
4. Builds the requested components using `nix-shell` on the server
5. Restarts affected services

### What each component does

- **`dashboard`** — Builds frontend (Node.js) and backend (Rust) from `/opt/src/dashboard/`, deploys to `/opt/dashboard/`, restarts the service
- **`webhook`** — Copies webhook source to `/opt/preview-webhook/`, runs `npm ci && npm run build`, restarts the service
- **`nix`** — On a server with `/etc/nixos/host.nix`:
  1. Copies `/etc/nixos` to a staging directory, `/run/tekton-deploy/stage-<id>/`, and puts the new `configuration.nix`, `flake.nix`, `nixbld-firewall.nix`, `agent.sh` and `preview.sh` there. It never replaces `host.nix` or `agent-config.nix`.
  2. Builds the new system from the staging directory without switching, then prints `nix store diff-closures` against the running one (package changes) and a `diff -u` of the deployed `.nix` files against `/etc/nixos` (setting changes such as firewall, `pg_hba` or SSH, which `diff-closures` doesn't show). If the build fails, nothing on the server has changed.
  3. Asks before switching. If you say no, or press Ctrl-D, the staging directory is dropped. Without a terminal there's no prompt, so it doesn't switch unless `DEPLOY_YES=1` is set (`DEPLOY_YES=1 ./deploy.sh <server-ip> nix`); otherwise it fails. If the built system is the one already running, it doesn't switch, but it still installs changed files in `/etc/nixos` (with the checks and backup of step 4): a change to `flake.nix` that only the agent closure sees, or to `agent.sh` or `preview.sh`, leaves the system as it is and must still land there. Until you confirm, `/etc/nixos` and the running system are untouched, so interrupting the deploy here (Ctrl-C, a dropped connection) changes nothing.
  4. After you confirm, it checks that nothing else in `/etc/nixos` (such as `host.nix`) changed since the build, backs up the files it's about to replace to `/var/backups/nixos/<timestamp>/`, and copies the staged files into `/etc/nixos/`.
  5. Activates exactly the system it built and diffed (it doesn't evaluate `/etc/nixos` again), the way `nixos-rebuild switch` does after its build. If the new system went live but a unit failed to start or reload, it warns (check `systemctl --failed` on the server) and carries on; rolling back wouldn't fix that. Only a switch that left the old system running fails the deploy, with the rollback command.

  On a server without `host.nix` (not [moved to host.nix](#moving-a-server-to-hostnix) yet), it warns, skips `configuration.nix`, copies the other files and runs `nixos-rebuild switch`, as before. Either way it then warns if the `tekton-nixbld` firewall chain is missing (see [Isolating preview builds](#isolating-preview-builds)).
- **`nix-agents`** — Same as `nix`, plus rebuilds the agent container closure (`agent build`)
- **`nix-previews`** — Same as `nix`, plus rebuilds the preview closure (`preview build`)

### Important notes

- **Per-server changes go in `/etc/nixos/host.nix`** on that server, never in `configuration.nix`: the next `deploy.sh nix` overwrites `configuration.nix`. Changes for every server go in `server-config/configuration.nix` and ship with `deploy.sh nix`.
- **Never scp `agent-config.nix` directly**: it still has placeholder values, and the deploy script skips it.
- **Server metrics (Prometheus + node_exporter) are in `configuration.nix`**, so `deploy.sh nix` rolls them out to every server. Both listen on `127.0.0.1` only. The dashboard's Server page reads from `PROMETHEUS_URL` (default `http://127.0.0.1:9090`).
- First Rust build on a fresh server takes a while (downloading crates). Subsequent builds are fast.

### Migrating from a PAT

Servers set up before the GitHub App change have a Personal Access Token as `GITHUB_TOKEN` in `/var/secrets/preview.env`. `deploy.sh` refuses to deploy until it's replaced:

1. **Create and install the App** as described in [GitHub App](#2-github-app), and note the App ID and installation ID.
2. **Upload the key** to the server:
   ```bash
   scp tekton-app.private-key.pem root@<server-ip>:/var/secrets/github-app.pem
   ssh root@<server-ip> 'chown root:root /var/secrets/github-app.pem && chmod 0400 /var/secrets/github-app.pem'
   ```
3. **Edit `/var/secrets/preview.env`** on the server: delete the `GITHUB_TOKEN=` line and add:
   ```bash
   GITHUB_APP_ID=<app-id>
   GITHUB_APP_INSTALLATION_ID=<installation-id>
   GITHUB_APP_PRIVATE_KEY_PATH=/var/secrets/github-app.pem
   ```
4. **Deploy**: `./deploy.sh <server-ip>`. The preflight should pass and `systemctl status preview-webhook` should show it running with `Auth mode: GitHub App` in its log.
5. **Check it works**: open (or close and reopen) a PR on an installed repo, confirm the preview gets created, and confirm the PR description gets its preview link. The edit now shows the App (e.g. `tekton[bot]`) as the editor.
6. **Revoke the PAT** on GitHub (**Settings > Developer settings > Personal access tokens**). Nothing on the server uses it anymore.

### Moving task commits to the GitHub App

Servers set up before the dashboard used the App have no `GITHUB_APP_*` lines in `/var/secrets/dashboard.env`, and `deploy.sh` refuses to deploy until they're added:

1. **Grant the App write access**: on the App's settings page, under **Permissions & events > Repository permissions**, set **Contents** to *Read and write* (**Pull requests** should already be *Read and write*). The org owner then accepts the new permissions under **Org settings > GitHub Apps > Configure**.
2. **Install it on the task repos**: on the same page, add every repo tasks or intake sources work on.
3. **Edit `/var/secrets/dashboard.env`** on the server and add the same three lines as `preview.env`:
   ```bash
   GITHUB_APP_ID=<app-id>
   GITHUB_APP_INSTALLATION_ID=<installation-id>
   GITHUB_APP_PRIVATE_KEY_PATH=/var/secrets/github-app.pem
   ```
4. **Deploy**: `./deploy.sh <server-ip>`, then run a task and check that its commit shows as verified, authored by the App, with `Co-authored-by` and `Tekton-Task` trailers.

### Claude OAuth token refresh

Claude Code authenticates via a long-lived OAuth token (valid for ~1 year) tied to your Claude Max/Teams subscription.

**Generate the token** (on your local machine):
```bash
claude setup-token
```

**Upload to server:**
```bash
ssh root@<server> 'echo "sk-ant-oat01-XXXXX" > /var/secrets/claude/oauth_token && chmod 600 /var/secrets/claude/oauth_token'
```

No service restart needed — the dashboard reads the file on each task.

**How it works at runtime:**
- The dashboard backend reads `/var/secrets/claude/oauth_token` on the host
- When running Claude inside an agent container, the token is passed as `CLAUDE_CODE_OAUTH_TOKEN` env var
- The same token is used for the auto-classify feature
- No credential files (`.credentials.json`, `.claude.json`) are needed

## Server Reference

### Architecture overview

```
                         Cloudflare (DNS + proxy)
                                  |
                           Caddy (TLS termination)
                          /                \
            dashboard.yourdomain.com    *.yourdomain.com
                     |                          |
              Dashboard (port 3200)      Preview containers
              - Rust/Axum backend        - One per PR/branch
              - React SPA                - Config from repo's preview-config.nix
              - SQLite DB
                     |
              Agent containers (a-XXXXXX)
              - Claude Code (auth via CLAUDE_CODE_OAUTH_TOKEN)
              - No GitHub credentials (git goes through the host mirror)
              - Created per task, destroyed after completion
```

### Task pipeline

When a user submits a task via the dashboard:

```
1. Create agent container (a-{short_id})
2. Fetch the repo into the host mirror, push it into the agent over SSH, create the task branch
3. Run Claude (stream-json) -> commit locally -> push via GitHub API -> create preview (t-{short_id}) -> screenshot
4. Follow-up loop:
   a. Status -> awaiting_followup
   b. Wait for message (poll 10s)
   c. If message: run Claude -> commit -> push via API -> update preview -> screenshot -> repeat
   d. If __done__: break
5. Destroy agent container -> status: completed
```

Key points:
- Agent and preview containers have different prefixes (`a-` for agents, `t-` for previews)
- Push + preview happen after each Claude run, not just at the end
- Pushes use the GitHub GraphQL `createCommitOnBranch` mutation with a GitHub App token, producing verified (signed) commits authored by the App, with `Co-authored-by: <requester>` and `Tekton-Task: <id>` trailers. For an intake task the requester is the admin who moved its issue to pending on the intake board (no `Co-authored-by` if nobody did, never the source's `run_as_user`), and a `Tekton-Source: <issue URL>` trailer links the issue. The PR footer names the same requester and issue. Nothing in the task pipeline uses a user's OAuth token, so an intake source keeps working if its `run_as_user` token expires or is revoked
- When a task is created or reopened, and again before each push, the dashboard checks with the task user's own token that GitHub lets them push to the repo, since the App can push to every repo it's installed on. Losing write access on GitHub therefore also stops follow-ups. Intake tasks skip this: they run for a source an admin set up, not a person
- No GitHub token enters the agent container. The agent has passwordless sudo, so nothing inside it can be kept from Claude. Instead the backend fetches from GitHub into a root-owned bare mirror (`MIRROR_DIR`, default `/var/lib/dashboard/mirrors`) and pushes the commits into the agent's repo over SSH as `refs/remotes/origin/*`. The agent's `origin` is the plain `https://github.com/<repo>.git` URL, so it can't push.
- A cron job with **Let runs update this job's open PRs** on gives each run the open PRs that Tekton opened for the job's earlier runs (`dashboard/backend/src/shared_prs.rs`). The run finds their descriptions, conflicts, reviews and unresolved review threads in `/home/agent/shared-prs.json` (only from people who can push to the repo, since on a public one anyone can review and the agent acts on it), commits on their branches, and the backend pushes each branch as one commit after the turn. A PR whose conflicts were fixed gets a merge commit, made with the Git Data API since `createCommitOnBranch` can't record one. Only PRs on that list are pushed to, never with force, and one at a time per PR: while a run works on a PR, the task it came from can't be reopened. If GitHub can't be asked for the list, the run fails instead of repeating work
- Claude's system prompt tells it it can't push or open PRs. Whatever it leaves in the working tree is delivered: pushed, previewed and, for intake tasks, opened as a PR. An intake task that changes no files delivers nothing, so a prompt template that tells the agent not to modify files gives a report with no PR.
- Claude's actions are streamed via `--output-format stream-json --verbose`
- Claude authenticates via `CLAUDE_CODE_OAUTH_TOKEN` env var

### Directory structure

```
/opt/src/                              # Git clone of this repo (setup.sh clones it)

/opt/dashboard/
  dashboard                            # Rust binary
  static/                              # Frontend build (index.html, assets/)

/opt/preview-webhook/
  dist/                                # Compiled TypeScript
  node_modules/
  package.json

/var/secrets/
  dashboard.env                        # Dashboard environment variables
  preview.env                          # Preview webhook environment variables
  cloudflare-origin.pem                # Cloudflare Origin CA cert
  cloudflare-origin-key.pem            # Cloudflare Origin CA key
  github-app.pem                       # GitHub App private key (root, 0400)
  claude/
    oauth_token                        # Long-lived Claude OAuth token

/var/lib/dashboard/
  dashboard.db                         # SQLite database (created automatically)

/var/lib/claude-agents/
  .next_slot                           # Monotonic IP allocation counter (shared)
  .system-path                         # Cached agent system closure store path
  a-XXXXXX                             # Tracking files for active agents

/var/lib/preview-deploys/
  t-XXXXXX                             # Tracking files for active previews
  t-XXXXXX.meta                        # Preview meta JSON (from preview-config.nix)
  t-XXXXXX.sha                         # Commit SHA of the deployed version

/etc/nixos/
  configuration.nix                    # Shared NixOS config (copied by deploy.sh as is)
  host.nix                             # This server's values and hand edits (never deployed)
  agent-config.nix                     # Agent container NixOS config
  agent.sh                             # Agent lifecycle script
  preview-config.nix                   # Default preview container config (Node.js)
  preview.sh                           # Preview lifecycle script
  flake.nix                            # Nix flake for building container closures

/etc/caddy/previews/
  webhook.caddy                        # Webhook Caddy route
  t-XXXXXX.caddy                       # Auto-generated per-preview Caddy routes
```

### Environment files

**`/var/secrets/dashboard.env`:**

```bash
LISTEN_ADDR=0.0.0.0:3200
DATABASE_URL=sqlite:///var/lib/dashboard/dashboard.db
JWT_SECRET=<random-64-char-hex-string>
SECRETS_ENCRYPTION_KEY=<random-64-char-hex-string>
GITHUB_CLIENT_ID=<from-github-oauth-app>
GITHUB_CLIENT_SECRET=<from-github-oauth-app>
GITHUB_REDIRECT_URI=https://dashboard.yourdomain.com/api/auth/callback
GITHUB_ORG=yourorg
PREVIEW_DOMAIN=yourdomain.com
ALLOWED_REPOS=yourorg/repo1,yourorg/repo2
PREVIEW_BIN=/run/current-system/sw/bin/preview
AGENT_BIN=/run/current-system/sw/bin/agent
# MIRROR_DIR=/var/lib/dashboard/mirrors   # optional: host-side bare mirrors of task repos
STATIC_DIR=/opt/dashboard/static
GITHUB_APP_ID=<app-id>
GITHUB_APP_INSTALLATION_ID=<installation-id>
GITHUB_APP_PRIVATE_KEY_PATH=/var/secrets/github-app.pem
```

The `GITHUB_APP_*` variables are required on a server: tasks fail without them. Leave all three out only in local development and tests, which never push. Setting only some of them, or a key the dashboard can't read, stops it from starting.

#### Secrets encryption key

`SECRETS_ENCRYPTION_KEY` is required: the dashboard won't start without it. It encrypts everything the dashboard stores for users at rest, including GitHub OAuth tokens, repo secrets, AI provider keys and Sentry tokens. The key is never stored in the database, so a database dump doesn't expose them.

- **Never change or lose it on an existing install.** If you do, users must sign in again to store a fresh GitHub token, intake and Sentry sources fail until their `run_as_user` signs in again, and repo secrets, AI keys and Sentry tokens must be re-entered. Back it up separately from database backups.
- **Upgrading from a version that stored GitHub tokens in plaintext:** set the key if it isn't set yet (`od -An -tx1 -N32 /dev/urandom | tr -d ' \n'`). If repo secrets, AI keys or Sentry sources are already configured, the key is already set, so keep it. The first start encrypts the stored tokens, clears the plaintext column, and runs `VACUUM FULL users` so the old row versions are dropped from the table files. If the log says the vacuum failed, run it by hand. This doesn't reach backups, dumps, replicas or WAL archives taken before the upgrade, which still hold live tokens; the only way to invalidate those is to revoke the OAuth App's tokens on GitHub and have users sign in again. Rolling back to an older build after the upgrade breaks GitHub calls until each user signs in again, because the plaintext column is now empty.

**`/var/secrets/preview.env`:**

```bash
GITHUB_WEBHOOK_SECRET=<webhook-secret>
PREVIEW_DOMAIN=yourdomain.com
WEBHOOK_PORT=3100
ALLOWED_REPOS=yourorg/repo1,yourorg/repo2
GITHUB_APP_ID=<app-id>
GITHUB_APP_INSTALLATION_ID=<installation-id>
GITHUB_APP_PRIVATE_KEY_PATH=/var/secrets/github-app.pem
ADMIN_SSH_KEY="ssh-ed25519 AAAA..."
```

No `GITHUB_TOKEN`: the webhook refuses to start if it's set, and `preview` refuses to run.

**`/var/secrets/claude/oauth_token`:**

```
sk-ant-oat01-XXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXX
```

Just the raw token string, no newlines or quotes.

### Isolating preview builds

A repo's `preview-config.nix` is untrusted code (an agent can write it), and the host runs it: `preview` evaluates and builds it to make the container. Without isolation it could read the GitHub App key, `SECRETS_ENCRYPTION_KEY` or any other host secret, and copy it into the world-readable `/nix/store` or send it out. Two layers prevent that:

- **Evaluation.** As root, `preview` resolves the trusted inputs: nixpkgs from `/etc/nixos/flake.lock`, as a locked store path (read from the lock file directly, so `/etc/nixos` itself is never copied into the store), and the config, added to the store with `nix-store --add`. Then it evaluates through `systemd-run` as a throwaway `DynamicUser`, with an empty environment, Nix's `restrict-eval` on and `allowed-uris` empty, and no network (`IPAddressDeny=any`, Unix sockets only). Its root directory is an empty, per-run directory, with only `/nix/store` and the nix-daemon socket bound in. That's an allowlist, so no host file is visible: not `/var/secrets`, `/opt`, `/etc/nix` or anything else. Restricted evaluation alone isn't enough, because `builtins.getFlake "path:/some/dir"` still copies any directory the evaluator can read into the store. The evaluation is capped at 6 GB of memory, 512 tasks and one hour. The closures are the same as before the isolation.
- **Builds.** They run in nix-daemon's sandbox as `nixbld` users. Fixed-output builds share the host network, so the `tekton-nixbld` firewall chain (`server-config/nixbld-firewall.nix`, imported by `configuration.nix`) rejects their traffic to loopback (the dashboard's `/internal/secrets`, the webhook's `/internal/token` and Caddy's admin API trust loopback), and to private and link-local addresses (containers, cloud metadata), including through NAT64 (`64:ff9b::/96`, `64:ff9b:1::/48`). The one exception is DNS (port 53, UDP and TCP) to Tailscale's MagicDNS resolver, `100.100.100.100` and `fd7a:115c:a1e0::53`. Servers otherwise use public resolvers (the `host.nix` that `server-setup.sh` writes pins 1.1.1.1 and 1.0.0.1, and Hetzner Cloud's DHCP hands out public ones), but when tailscaled manages DNS it makes itself the only nameserver in `/etc/resolv.conf`, whatever `host.nix` sets. Its addresses are in `100.64.0.0/10` and `fc00::/7`, so without the exception fixed-output builds can't resolve any host. Builds can look up tailnet names but still can't connect to them. A server using some other resolver on loopback or a private address would need its own exception. The chain is filled with one `iptables-restore` batch per address family, so a firewall start or reload never leaves it empty while a build is running. Stopping the firewall leaves the chain in place, so builds stay restricted. The chain only filters IP traffic: fixed-output builds can still connect to abstract Unix sockets in the host's network namespace (on a stock server, only udevd's internal one).

The chain matches builds by the `nixbld` group, so the module also pins `sandbox = true` and `sandbox-fallback = false` (both NixOS defaults). `preview` refuses to build if any rule of the chain is missing, or if builds might not run sandboxed as `nixbld` users: `sandbox` off, `sandbox-fallback` on, `build-users-group` not `nixbld`, or `auto-allocate-uids` on.

For repo configs, this means a `preview-config.nix` can't read host files outside the store, can't read environment variables (`builtins.getEnv` returns an empty string), and can't fetch at evaluation time (`builtins.fetchTarball`, `fetchGit`, `fetchurl`). Fetchers inside derivations (`pkgs.fetchurl`, `fetchFromGitHub`, …) still work.

#### Upgrading an existing server

A server [moved to host.nix](#moving-a-server-to-hostnix) gets the import with `configuration.nix` on the next `deploy.sh nix`; nothing to do here. A server that hasn't moved yet keeps its own `configuration.nix`, so it has to import the file once by hand. Until it does, previews refuse to build. Run these from your laptop, in order:

1. Set the server's address:

   ```bash
   SERVER=<server-ip>
   ```

2. Deploy, which copies `nixbld-firewall.nix` to `/etc/nixos`. It warns that the chain is missing; that's expected at this point.

   ```bash
   ./deploy.sh "$SERVER" nix
   ```

3. Back up `configuration.nix` to `configuration.nix.bak-nixbld` (unless that backup already exists), then add `./nixbld-firewall.nix` as the first entry of its `imports = [` list. If the import is already there, nothing changes. The command ends by printing the import line. If it prints nothing, your `imports` line has a different layout: add `./nixbld-firewall.nix` to the list by hand.

   ```bash
   ssh root@"$SERVER" '{ [ -e /etc/nixos/configuration.nix.bak-nixbld ] || cp /etc/nixos/configuration.nix /etc/nixos/configuration.nix.bak-nixbld; } && { grep -q "nixbld-firewall.nix" /etc/nixos/configuration.nix || sed -i "s|^  imports = \[$|&\n    ./nixbld-firewall.nix|" /etc/nixos/configuration.nix; } && grep -n "nixbld-firewall.nix" /etc/nixos/configuration.nix'
   ```

4. Rebuild, which creates the chain:

   ```bash
   ssh root@"$SERVER" 'cd /etc/nixos && nixos-rebuild switch'
   ```

5. Check the chain. This should print `iptables OK` and `ip6tables OK` (only `iptables OK` on a server with `networking.enableIPv6 = false`, where no IPv6 rules are added):

   ```bash
   ssh root@"$SERVER" 'for ipt in iptables ip6tables; do $ipt -w -C OUTPUT -m owner --gid-owner nixbld -j tekton-nixbld && $ipt -w -C tekton-nixbld -o lo -j REJECT && echo "$ipt OK"; done'
   ```

To undo, restore the backup and rebuild. The chain stays in place until the next reboot (stopping the firewall doesn't remove it), and after that previews refuse to build again:

```bash
ssh root@"$SERVER" 'cp /etc/nixos/configuration.nix.bak-nixbld /etc/nixos/configuration.nix && cd /etc/nixos && nixos-rebuild switch'
```

### Host-specific configuration (host.nix)

`server-config/configuration.nix` is shared by every server and has no placeholders, so `deploy.sh nix` copies it as is. It holds only the tekton services: containers and NAT, firewall, SSH, PostgreSQL, Caddy, packages, the dashboard and the webhook. It imports `/etc/nixos/host.nix`, which holds everything about the machine and which deploys never touch:

| Setting | Notes |
|---------|-------|
| Boot loader, `boot.initrd.availableKernelModules`, `boot.swraid`, `fileSystems` | How the machine boots and where its disks are. A dedicated server has BIOS GRUB on both RAID 1 disks and `/` and `/boot` on `/dev/md/*`. A cloud VM imports its own `hardware-configuration.nix` instead |
| `networking.*` (interfaces, gateway, `useDHCP`, nameservers), `networking.nat.externalInterface` | Static address or DHCP, and the interface container NAT goes out through. Resolvers must be public: the [`tekton-nixbld` chain](#isolating-preview-builds) rejects builds' traffic to loopback and private addresses, except DNS to Tailscale's MagicDNS |
| `users.users.root.openssh.authorizedKeys.keys` | Every key that may log in as root |
| `tekton.domain` | The dashboard is served at `dashboard.<domain>` |
| `system.stateVersion` | What the server's state was created with. Never change it: it can switch the PostgreSQL major and leave Postgres unable to start |
| Hand edits | Anything for this server only: Tailscale, firewall tweaks, extra users, extra packages |

`server-setup.sh` writes it for a dedicated server; `server-config/host.nix.example` shows that shape. If `host.nix` leaves out a required setting, the build fails with an assertion naming it (NixOS adds its own for a missing root filesystem or boot loader target), so a deploy never switches to a server with no root keys or a defaulted `stateVersion`.

**Never put secrets in `host.nix`** (or any file in `/etc/nixos`): building the flake copies `/etc/nixos` into the Nix store, which every local user and container can read. Public keys and addresses are fine. Tokens, auth keys and password hashes go in `/var/secrets`, referenced by path (for example `services.tailscale.authKeyFile`).

Lists that both files set keep the order servers had before `host.nix`: `configuration.nix` puts its trusted interfaces (`ve-+`) first, so a `tailscale0` added in `host.nix` comes after them.

To change something on one server, edit its `/etc/nixos/host.nix` and run `./deploy.sh <server-ip> nix` (or `nixos-rebuild switch` on the server). After a change to keys, network or firewall, check you can still SSH in from a second terminal before closing the first.

`agent-config.nix` still has placeholders (your SSH key and the server's root key), which `server-setup.sh` substitutes; `deploy.sh` never copies it.

### Moving a server to host.nix

Servers set up before `host.nix` existed have one `configuration.nix` with their values filled in, often plus hand edits. `deploy.sh nix` skips `configuration.nix` on them (and warns) until they're moved, once per server. The goal is to change nothing: the new layout must build exactly the system that's running.

Run these from your laptop, on a branch that has `server-config/host.nix.example`.

1. Set the server's address:

   ```bash
   SERVER=<server-ip>
   ```

2. Pre-flight (read-only). Check each item before going on:

   ```bash
   ssh root@"$SERVER" 'hostname; ls -la /etc/nixos /etc/nixos/tekton 2>/dev/null; grep -n "ssh-\|stateVersion" /etc/nixos/*.nix; ls /var/lib/postgresql; nixos-version --json'
   ```

   - The hostname is `nixos-server`: deploys build `/etc/nixos#nixos-server`.
   - `/etc/nixos/flake.nix` and `/etc/nixos/flake.lock` exist. Without a lock, every rebuild pulls today's nixos-unstable, so nothing can match what's running. To pin the nixpkgs the server runs, take `nixpkgsRevision` from `nixos-version --json` and run `nix flake lock --override-input nixpkgs github:NixOS/nixpkgs/<rev>` in `/etc/nixos`.
   - Note every root SSH key line, the `stateVersion`, and the PostgreSQL data directory (`/var/lib/postgresql/<major>`).
   - If there's a `tekton-services.nix` (the layout from the `feat/update-server-config-2` branch, used on staging, a Hetzner Cloud VM converted with nixos-infect), the services live in `tekton-services.nix`, the machine in `hardware-configuration.nix`, and users and other hand edits in `configuration.nix`. Hand edits can be in any of them. Check which files `configuration.nix` actually imports: on staging, `networking.nix` exists but isn't imported, so its network comes from DHCP.
   - The live config builds the running system. Both lines this prints must be the same path:

     ```bash
     ssh root@"$SERVER" 'nix build --no-link --print-out-paths "/etc/nixos#nixosConfigurations.nixos-server.config.system.build.toplevel"; readlink -f /run/current-system'
     ```

     If they differ, the server is running something other than its files (unapplied edits, or a system built another way, such as without a flake on the staging layout). Find out why before going on.

3. Back up `/etc/nixos` and make a working copy:

   ```bash
   ssh root@"$SERVER" 'mkdir -p /var/backups/nixos && cp -a /etc/nixos /var/backups/nixos/pre-host-nix && rm -rf /root/nixos-migrate && cp -a /etc/nixos /root/nixos-migrate'
   ```

   ```bash
   scp server-config/configuration.nix root@"$SERVER":/root/nixos-migrate/configuration.nix
   ```

4. Write `/root/nixos-migrate/host.nix` on the server.
   - **A server set up from the template** (dedicated, RAID 1): start from `server-config/host.nix.example` and copy the values from the live `configuration.nix`: boot loader, disks, initrd modules, RAID, filesystems, interface, address, prefix length, gateway, nameservers, **every** root key, domain and `stateVersion`, all exactly as they are.
   - **The staging layout**: keep `hardware-configuration.nix` and import it from `host.nix` (`imports = [ ./hardware-configuration.nix ];`). Then add the NAT interface, **every** root key, the domain and `stateVersion`.

   Then add every hand edit, i.e. anything in the live files that isn't in the template the server was set up from (`git log -p server-config/configuration.nix` helps). On staging that's Tailscale, `tailscale0` in the trusted interfaces, `services.openssh.openFirewall = false`, and the `admin` and `app` users with their sudo rule. Leave out `services.prometheus`: `configuration.nix` has it, and a second copy in `host.nix` lists the `node` scrape job twice.

5. Build the working copy and compare:

   ```bash
   ssh root@"$SERVER" 'cd /root/nixos-migrate && nix build --no-link --print-out-paths ".#nixosConfigurations.nixos-server.config.system.build.toplevel"; readlink -f /run/current-system'
   ```

   The same path twice means zero behavioral change: go on. If they differ, find every difference before going on. `nix store diff-closures /run/current-system <new-path>` shows package changes, but a config-only change (a firewall rule, a unit's options) shows up there as nothing, so also run `diff -r /run/current-system/etc <new-path>/etc`. Each difference is either a hand edit missing from `host.nix` (add it and rebuild), or a shared change the server never got because it was set up from an older template. Only accept the second kind on purpose. Both servers have some, checked by evaluating their files against this layout:
   - **Prod**: Postgres trusts `10.100.0.0/24` instead of `/16`, and `preview` lacks the `git` and `util-linux` runtime inputs (#199). #150 widened the Postgres rule along with the container subnet, so containers outside `10.100.0.x` can't reach Postgres on prod today. Taking `/16` fixes that but also widens access: the rule is `host all all`, and PostgreSQL grants `CONNECT` to `PUBLIC` by default, so any container with any valid database password can reach every database. Decide that on purpose before moving prod; narrowing it (per-database rules, or `REVOKE CONNECT … FROM PUBLIC`) is a separate change.
   - **Staging**: `preview` lacks the `iptables`, `git` and `util-linux` runtime inputs.

   With exactly those put back, each server's new layout builds its running system.

6. Swap it in, then deploy. With identical paths, the deploy builds, reports that the built system is the one already running, and doesn't switch:

   ```bash
   ssh root@"$SERVER" 'cp /root/nixos-migrate/configuration.nix /root/nixos-migrate/host.nix /etc/nixos/'
   ```

   ```bash
   ./deploy.sh "$SERVER" nix
   ```

From then on, shared changes ship with `deploy.sh nix`. To undo before anything was switched, put the backup back:

```bash
ssh root@"$SERVER" 'rm /etc/nixos/host.nix && cp -a /var/backups/nixos/pre-host-nix/. /etc/nixos/'
```

If a switch already happened, `nixos-rebuild switch --rollback` on the server goes back one generation.

## Troubleshooting

### Setup issues

| Problem | Solution |
|---------|----------|
| Can't SSH into rescue mode | Verify rescue mode is active in Hetzner Robot. Check your SSH key. |
| nixos-anywhere fails | Check DNS in rescue system (`cat /etc/resolv.conf`). The script configures this automatically but it can fail. |
| Server doesn't come back after install | Check the Hetzner console (KVM) for boot errors. May need to re-run setup from rescue mode. |
| Caddy hash error on first build | Handled automatically — the script extracts the correct hash, patches the config, and retries. |

### Service issues

| Problem | Solution |
|---------|----------|
| Dashboard won't start | `journalctl -u dashboard -n 50`. Check `/var/secrets/dashboard.env` exists and has all variables. |
| Webhook not receiving events | `systemctl status preview-webhook` and check GitHub webhook deliveries. |
| Preview returns 502 | App is still building. Check `preview logs <slug> --follow`. Some builds (e.g. Elixir) take 10-15 minutes. |
| Container fails to start | `journalctl -u container@<name>` on host. |
| Server page says Prometheus is not reachable | `systemctl status prometheus prometheus-node-exporter`. Check `curl -s localhost:9090/-/ready` on the host. |

### Authentication issues

| Problem | Solution |
|---------|----------|
| Claude "Invalid API key" | Re-run `claude login` on host, fix permissions, recreate container. |
| Claude "OAuth token has expired" | Generate a new token: `claude setup-token` (local), then update `/var/secrets/claude/oauth_token` on server. |
| Claude "Failed to read Claude OAuth token" | File `/var/secrets/claude/oauth_token` doesn't exist. Create it (see Claude OAuth section above). |
| SSH asks for password | SSH key not baked into container config. Run `agent build` after config changes, then recreate. |
| SSH host key warning | `ssh-keygen -R <container-ip>` |
| Preview webhook won't start: "GITHUB_TOKEN is set" | Remove `GITHUB_TOKEN` from `/var/secrets/preview.env`. See [Migrating from a PAT](#migrating-from-a-pat). |
| `preview create/update`: "Could not get a GitHub App token for owner/repo" | Check `journalctl -u preview-webhook`. HTTP 403 means the repo isn't in `ALLOWED_REPOS` or isn't owned by the App installation's account. HTTP 502 usually means the App isn't installed on that repo or the App ID, installation ID or key is wrong. HTTP 000 means the webhook isn't running. |
| Push rejected / commit not verified | Commits are created via the GitHub GraphQL API with a GitHub App token. Check that the App is installed on the repo with **Contents** set to *Read and write*, and that `dashboard.env` sets the `GITHUB_APP_*` variables. |

### Network issues

| Problem | Solution |
|---------|----------|
| Containers can't reach internet | Check NAT: `sysctl net.ipv4.ip_forward` (should be 1), `iptables -t nat -L POSTROUTING` (should show MASQUERADE). |
| Browser shows `NET::ERR_CERT_AUTHORITY_INVALID` | Cloudflare SSL/TLS mode must be **Full (strict)**. DNS records must be **Proxied** (orange cloud). Check DNS propagation with `dig`. |
| Database connection issues (node previews) | Verify PostgreSQL: `systemctl status postgresql`. Verify firewall trusts container interfaces: `networking.firewall.trustedInterfaces = [ "ve-+" ]` in `configuration.nix`. |

### Preview-specific issues

```bash
# Re-trigger a build inside a container (service name comes from the repo's preview-config.nix)
nixos-container run <slug> -- systemctl restart <setup-service-name>

# Clean up a stuck preview manually
nixos-container stop <slug> 2>/dev/null
nixos-container destroy <slug>
rm -f /var/lib/preview-deploys/<slug> /var/lib/preview-deploys/<slug>.meta /var/lib/preview-deploys/<slug>.sha
rm -f /etc/caddy/previews/<slug>.caddy
systemctl reload caddy
# If the preview used database = "host":
sudo -u postgres psql -c "DROP DATABASE IF EXISTS preview_<slug_underscored>;"
sudo -u postgres psql -c "DROP USER IF EXISTS preview_<slug_underscored>;"
```

### Host secrets for previews (optional)

If a repo's `preview-config.nix` declares `hostSecrets` (e.g. `hostSecrets = [ "POSTMARK_API_KEY" ];`), add those keys to `/var/secrets/preview.env`:

```bash
POSTMARK_API_KEY=your-key
GOOGLE_CLIENT_ID=your-client-id
```

Tekton forwards any matching keys into the container's `/etc/preview.env` at create time. If a key is missing, tekton warns but does not abort.

## Local Development

You can run the dashboard (frontend + backend) locally for UI and API development. Agent containers, task execution, and preview deployments require the full NixOS server setup and **will not work locally** — those features depend on systemd-nspawn, NixOS containers, and the server's Caddy/Cloudflare networking stack.

### Prerequisites

- **Docker** (install [Docker Desktop](https://docs.docker.com/get-docker/))
- **Rust** (stable toolchain, install via [rustup](https://rustup.rs/))
- **Node.js** (22+)
- A **GitHub OAuth App** for local login (see below)

### Create a GitHub OAuth App

1. Go to [GitHub Settings > Developer settings > OAuth Apps](https://github.com/settings/developers) and click **New OAuth App**
2. Fill in:
   - **Application name**: anything (e.g. "Tekton Local Dev")
   - **Homepage URL**: `http://localhost:5173`
   - **Authorization callback URL**: `http://localhost:5173/api/auth/callback`
3. Click **Register application**
4. Copy the **Client ID** from the app page
5. Click **Generate a new client secret** and copy it (shown once)

You'll also need the name of a GitHub organization you belong to — only members of that org can log in.

**Important**: The callback URL must match exactly. For local development it must be `http://localhost:5173/api/auth/callback` (not `localhost:3200` — the Vite dev server proxies API requests to the backend). If you reuse an existing OAuth App that points to a production URL, login will fail. Create a separate OAuth App for local dev.

### Quick start

```bash
make deps
```

This checks prerequisites, starts a PostgreSQL container via Docker, installs frontend npm packages, and creates `dashboard/backend/.env` with placeholders.

Edit `dashboard/backend/.env` and fill in three values:

```
GITHUB_CLIENT_ID=<your client id>
GITHUB_CLIENT_SECRET=<your client secret>
GITHUB_ORG=<your github org>
```

Then:

```bash
make run
```

This starts the Rust backend (port 3200) and the Vite dev server at `http://localhost:5173` (proxies `/api` to the backend). Ctrl-C stops both. Database tables are auto-created on first startup.

### Other commands

```bash
make run-backend    # Run only the backend
make run-frontend   # Run only the frontend
make stop           # Kill running dev servers (keeps database running)
make down           # Stop everything: dev servers + database container
make clean          # Stop everything and delete database data
```

### What works locally

- Dashboard UI (all pages, navigation, admin panel)
- GitHub OAuth login
- Task list, task detail (viewing existing data)
- Intake board (Kanban view, drag-and-drop status changes)
- Admin settings (intake sources, policy presets, AI settings)
- Cost dashboard, audit log
- API endpoints

### What does NOT work locally

- **Creating and running tasks** — requires agent containers (NixOS + systemd-nspawn)
- **Preview deployments** — requires the preview container system and Caddy reverse proxy
- **Screenshots** — requires Chromium inside agent containers
- **Claude Code execution** — requires the Claude binary and OAuth token inside containers

For testing these features, deploy to a server using `./deploy.sh`.
