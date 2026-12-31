# Distribution: hosted planner, shared accounts, desktop

Status: design, decided 2026-12-31. Nothing here is built yet. It covers work in
this repository and in [trestle](https://github.com/open-lakehouse/trestle).

## Why

Trestle's planner is only usable by people who install the CLI or the desktop app. We want a website where people sign in with GitHub, design environments, and share them. The same account should work from the desktop app and from the CLI alone, and either can run what was designed. Secrets must be unreadable to us as operators. The desktop app should also install from our Homebrew tap.

Decided for the first version: a personal secret vault (team sharing later), read-only links plus invited collaborators, and a cask that ships ad-hoc signed. The app's name is still open.

## Where we stand

Most of this exists. The missing piece is a multi-user service between the clients and Postgres.

| Need | Today | Gap |
|---|---|---|
| Planner in a browser | `node/env-app` in trestle runs the editor on the real wasm planner (2.2 MB) and `localStorage` | Not deployed. The published `stack-wasm` package leaves the wasm out |
| Pluggable storage | `WorkspaceStore` (env-editor), with revisions and `subscribe` | No remote implementation |
| Shared state | `olai-stack-state` on Postgres: `trestle state attach`, `--state team`, draft conflict checks, immutable revisions | Access means membership of the Neon project, and the schema has no users. The desktop can't open attached stores |
| Accounts | Neon Auth, GitHub sign-in, OAuth pages (`apps/web`), `olai-auth` verification | No `trestle login`; desktop sign-in is still open ([#27](https://github.com/open-lakehouse/luminescent-lakehouse/issues/27)) |
| Hosting | Rust-on-Neon-Functions harness, `trestle deploy` | – |
| Secrets | `SecretRef {provider, key}`; `SecretProvider` and `SecretSink` traits; keychain and env providers | No provider that follows a user between machines |
| Homebrew | Tap and generated `trestle` formula | No cask |

## Design

```
 website (wasm planner)     desktop app      trestle CLI
        └──────────── olai.hub.v1 (HTTPS) ───────┘
                 hub function  ── Neon Auth (GitHub)
                       │
            Postgres: workspaces, revisions, members,
                      links, vault ciphertext
 Running, Docker, decryption: always on the user's machine
```

**1. A hub API, not direct Postgres.** Public users can't be members of our Neon project. The existing `trestle state attach --neon` stays as the self-hosted team option.

**2. A separate Neon project for the hub.** In the current project, `headwaters` lets *any* authenticated user read and write lineage ([auth.md](auth.md)). Public sign-ups there would get that access.

**3. Attach, don't sync.** The hub becomes a third kind of attached store (`trestle --state hub up demo/dev`), so conflict checks, machine-local vars and local instances work as they do for teams. Fetched revisions are cached in `state.db`, so a known revision still starts offline.

**4. Repository split** (the boundary in trestle's [environment-host.md](https://github.com/open-lakehouse/trestle/blob/main/docs/environment-host.md#the-boundary)):
- **trestle:** API, server library, client, vault crypto, CLI.
- **luminescent-lakehouse:** the Neon function, the website, the desktop.

**5. The website plans but never runs or deploys.** It needs no cloud credentials. Planning works without an account; signing in adds saving and sharing.

**6. Vercel first, custom domain later.**
- **The planner gets its own Vercel project** from this repository, at `open-lakehouse-trestle.vercel.app` (`trestle.vercel.app` is taken; this one currently has no deployment). It isn't added to the existing `luminescent-lakehouse` app because pages on one origin share browser storage and sessions, and that app handles production lakehouse sign-ins.
- **The existing app is reused for the CLI and desktop sign-in and consent pages.** It already serves any Neon project (`/a/<auth-host>/<db>/…`), so the hub needs no new pages.
- **The origin is configuration, not code:** the hub's `deploy.toml` (`web.origin`), its CORS list and Neon Auth's trusted domains. Share links store only a token, so they work on either domain.
- **Switching later to a subdomain of `openlakehouse.io`:** add the new origin beside the old one, then redirect the old one, keeping paths so shared links survive. Browser storage doesn't follow a domain change, so before the redirect the old site prompts people to save to their account or download.

### Secrets

- The client creates a random vault key and wraps it twice: with a key derived from the passphrase (Argon2id), and with a one-time recovery code. The hub stores only wrapped keys and AES-256-GCM ciphertext bound to user, item and version.
- Items are addressed by environment and variable name. Those names are visible to us; values aren't. Collaborators see which secrets are needed and supply their own.
- CLI and desktop unlock once, then keep the vault key in the OS keychain. The vault is a new `SecretProvider`, just below machine-local vars in precedence.
- One Rust crate serves native and wasm. Its format should also cover [trestle#471](https://github.com/open-lakehouse/trestle/issues/471) (encrypted keyring export), so there is one format to review.
- Minted module keyrings stay on the machine in this version.

**Limits to state publicly:**
- Losing both passphrase and recovery code loses the secrets.
- A leaked database allows offline guessing, so weak passphrases are refused.
- In the browser, users trust the JavaScript we serve. CLI and desktop don't have that exposure.
- Plain (non-secret) variables are readable by us. The UI says so and warns on values that look like credentials.

### Post-quantum

In December 2026 NIST [deprecated curves under 384 bits](https://csrc.nist.gov/News/2026/accelerating-cryptographic-algorithm-transition), including P-256 and Ed25519, and disallows them after 2027. A [30 December US government statement](https://www.nist.gov/news-events/news/2026/12/usg-follow-joint-statement-post-quantum-cryptography) asks for a quick move off them. NIST's post-quantum standards are [reported unaffected](https://openai.com/index/joint-statement-recent-advances-cryptography/).

| Part | Position | Action |
|---|---|---|
| Stored secrets | Personal vault uses only symmetric crypto (AES-256-GCM, Argon2id), which these attacks don't target. ML-KEM would add nothing here | **Rule: no public-key crypto in vault v1.** All keys 256-bit, recovery code included. The passphrase stays the weakest link |
| Vault format | – | Versioned suite ID, authenticated with the data. Clients accept a fixed list, so a server can't downgrade them |
| Team vaults (later) | Sharing needs public keys, so this is where post-quantum matters | ML-KEM from the first version, never a classical-only one. Leaning towards `MLKEM1024-P384` from the [HPKE draft](https://datatracker.ietf.org/doc/html/draft-ietf-hpke-pq-05), since its classical half isn't a deprecated curve. The draft isn't final and no audit was found of RustCrypto's `ml-kem`; both are gates |
| Connections | Tested 2026-12-31 with `X25519MLKEM768`: Neon Auth, Neon Functions and `openlakehouse.io` accept it; `luminescent-lakehouse.vercel.app` **refused** it | Fine for the first iteration: `vercel.app` serves only public static files, while sessions, workspaces and vault data go straight to Neon. The custom domain fixes it. Build CLI and desktop hub clients on rustls with `aws-lc-rs`, not `ring` |
| **Sign-in tokens** | Neon Auth signs with Ed25519 only, and `olai-auth` accepts only Ed25519. A forged token could otherwise read or change a user's workspaces, though not decrypt their vault | The hub takes unsigned, opaque tokens instead (below) |
| **Desktop updater** | Tauri's updater verifies Ed25519 signatures against a key fixed in each installed app | Don't ship the updater until it can verify a post-quantum signature. Homebrew upgrades (SHA-256) cover the gap |

**Sign-in tokens.** The hub doesn't accept signed tokens at all. Neon Auth's OAuth
server issues an *opaque* access token when a client asks for no `resource`: a
random string, of which `neon_auth."oauthAccessToken"` keeps only the SHA-256.
Checked on a preview branch on 2026-12-31.
- Website, CLI and desktop each sign in as a public OAuth client of the hub's
  Neon Auth (PKCE) without `resource`.
- The hub hashes the token and looks it up. It must belong to one of the hub's
  own clients (opaque tokens carry no audience), be unexpired and not revoked,
  and its session must still be in `neon_auth.session`. Signing out deletes that
  row, so it takes effect at once.
- This reads tables Neon owns, as `olai-auth` already does for user status. A
  test on each preview catches a change in their shape.

The already deployed functions (`unitycatalog`, `headwaters`, `workgraph`) have the same Ed25519 dependency. That is tracked separately.

### Running someone else's environment

A `module.yaml` carries a full Compose fragment, so it can run any image or mount any path. A collaborator could also redirect a variable to capture your secret. Therefore:
- The first start of a revision you didn't author shows its images, mounts, custom modules and requested secrets, and asks for approval.
- Approval is stored locally per revision digest, so any new revision asks again. The CLI takes `--trust <digest>` for scripts.
- Forks never carry secrets, and publishing a link refuses revisions with credential-looking literals.

## Work plan

Each item is roughly one PR. **T** = trestle, **L** = luminescent-lakehouse.

### Phase 0: settle the unknowns
- **Auth cookies (nearly settled).** Neon Auth's session cookie is `Partitioned`, so it isn't shared between sites and browsers that block third-party cookies can keep it. Sign-in and a reload worked in Chromium, in Chromium with third-party cookies blocked, and in Playwright's WebKit. Still to check: Safari itself, since Playwright's WebKit doesn't apply its cookie blocking, and Firefox. Background: our pages use a third-party session cookie ([web.md](web.md)). If either fails, proxy Neon Auth through the website's own origin with a Vercel rewrite and check that issuer and GitHub callback still work. That would send sessions through `vercel.app`, so in that case the custom domain has to come before public sign-up.
- **Function size.** Build a hub skeleton and measure it against the 10 MiB limit (`workgraph` is 7.4 MB).
- **Vault format.** Write it up, suite IDs included, and get it reviewed before any code stores data.
- **Sign-in tokens (settled).** Opaque tokens, looked up in the database ([Post-quantum](#post-quantum)).
- **Loopback sign-in (blocked on Neon).** Since the end of December 2026 Neon Auth refuses `http://127.0.0.1` redirects for clients created through its API, because it records them as `web` and not `native`. The CLI and desktop can't sign in until that is fixed; the website isn't affected.

### Phase 1: public planner, no accounts
1. **T** Publish the wasm build in `@open-lakehouse/stack-wasm` (`publish-npm.yml`, `node/stack-wasm/package.json`).
2. **T** Download a workspace from the editor as an archive; `trestle ws import` accepts that archive.
3. **L** New `apps/planner`: Vite SPA modelled on `node/env-app`, consuming released packages as the desktop does. Strict CSP, no third-party scripts, its own Vercel project (design point 6).

*Result: anyone can design an environment, download it and run it.*

### Phase 2: accounts, saving, sharing
1. **T** `olai.hub.v1` proto and `crates/stack-hub` (`olai-stack-hub`): axum router, Postgres store, own migrations.
   - Tables: workspace (owner), member (viewer/editor), environment, immutable revision, share link, invite, vault.
   - Reuses `olai-stack-state`'s draft, revision and digest types. Callers are authenticated by the opaque-token lookup above.
   - Change counters are per workspace, quotas per user, and account deletion and export are included.
   - Unauthorized reads return "not found". Links and invites are random tokens stored hashed, revocable and expiring; invites are links, so no mailer is needed.
2. **T** `node/hub-client`: generated TypeScript client and `createHubWorkspaceStore()`.
3. **L** `crates/hub-neon` (function `hub`), following `crates/workgraph-neon`; its cases in `scripts/function.sh`, `release.ts` and the migrator; CORS limited to the website.
4. **L** `deployments/hub/` with its own `deploy.toml` and `neon.ts`, plus CI for preview, staging and production. The tooling test that requires every function in the root `deploy.toml` changes to cover both files.
5. **L** `apps/planner`: sign in, import the browser's workspace, history, share and fork, invite people.

### Phase 3: the same account in CLI and desktop
1. **T** `olai-stack-state`: put the shared tables behind a trait (today `Shared` runs SQL closures, which can't go over HTTP) and add the hub backend, `RemoteLocation::Hub` and the revision cache. This bumps the `state.db` schema, so CLI and desktop must release together.
2. **T** `trestle login` / `logout` / `whoami` (OAuth with PKCE, loopback redirect, tokens in the keychain) and `trestle state attach --hub`.
3. **T** Revision approval in `olai-stack-host`, used by both front ends.
4. **L** Desktop: account settings, hub workspaces in the picker, approval dialog. `shell-core`'s `Runner::open` learns to hold attached stores. Shares its sign-in code with #27.

### Phase 4: vault
1. **T** `crates/vault` (`olai-vault`) with wasm bindings and published test vectors.
2. **T** Vault provider and sink; `trestle vault unlock | lock | set | recover | change-passphrase`.
3. **L** Unlock and set secrets on the website and in the desktop.
4. **T** `trestle secrets push <branch>`: decrypts locally and sets a deployment's missing function secrets, completing `trestle secrets check`. External providers (1Password, cloud secret managers) can follow behind the same trait.

### Desktop distribution (parallel)
- **Now:** fix the second-instance bug ([#372](https://github.com/open-lakehouse/luminescent-lakehouse/issues/372)) and blank service UIs on macOS 15 ([#404](https://github.com/open-lakehouse/luminescent-lakehouse/issues/404)), or require macOS 26. Write the cask generator with the name as a parameter.
- **Once named:** rename, publish the cask to `open-lakehouse/homebrew-tap` from `deploy.yml`, and document "Open Anyway". [desktop-release.md](desktop-release.md), sections 1 and 5, specifies these. Leave `auto_updates` out of the cask, so `brew upgrade` updates the app.
- **Updater:** waits for post-quantum signature verification ([desktop-release.md](desktop-release.md#2-updater)).
- **When the Apple certificate arrives:** sign and notarize.

**Later:** team vaults, organizations, passkey unlock, live co-editing, and the host server and MCP ([trestle#511](https://github.com/open-lakehouse/trestle/issues/511), step 4).

## Open items

| Needed | Blocks |
|---|---|
| Create the Vercel project (once `apps/planner` is on `main`) | Phase 1 launch |
| Which `openlakehouse.io` subdomain | Nothing yet; the later domain switch |
| New Neon project, and GitHub OAuth apps for its staging and production | Phase 2 deploy |
| Who operates a public service holding user emails, with a privacy notice and terms | Phase 2 launch |
| Someone to ask Neon when Auth will sign with ML-DSA | Nothing yet; decides how long the token workaround stays |
| App name | Cask and updater |
| Reviewer for the vault format | Phase 4 |

## Verification

- **Phase 1:** Playwright designs and downloads a workspace; `trestle ws import` and `env render` give the same files the browser showed.
- **Phase 2:** hub tests on real Postgres run every operation as owner, editor, viewer, stranger and link holder. `just test hub`, `just test-arm64 hub`, then a preview e2e with two users: save, share, fork, invite, conflicting edit, revoke. Sign-in checked in Chromium, WebKit and Firefox.
- **Phase 3:** existing `olai-stack-state` tests run against all three backends. End to end: design on the website, `trestle login`, `trestle --state hub up`, see the instance in the desktop, restart it offline. An unapproved revision doesn't start.
- **Phase 4:** native and wasm agree on the test vectors. A test stores a known secret, then searches the whole database and function logs for it. Recovery and passphrase change are covered.
- **Post-quantum:** the hub refuses signed tokens, tokens of other clients, and tokens whose session has ended; a vault item with an unknown or altered suite ID is refused; CI checks that Auth and the hub (and the site, once on its own domain) negotiate `X25519MLKEM768`, and that the CLI and desktop clients offer it.
- **Cask:** `brew audit` and `brew install --cask` on clean Apple Silicon and Intel Macs, then the app's `--smoke`.
