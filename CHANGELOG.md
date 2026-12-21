# Changelog

Releases of the deployed environments and the desktop app, one version for
both: the Neon Functions, their migrations, `neon.ts`, the web app's pages and
the desktop app (`apps/desktop`). A release doesn't deploy production;
production runs the release `deploy.toml` pins (docs/deployment.md). Before
the app joined these releases, it had its own, tagged `desktop-v<version>`;
they are at the end of this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.0.14](https://github.com/open-lakehouse/luminescent-lakehouse/compare/v0.0.13...v0.0.14) - 2026-12-21

### Fixed

- just factory-branch stops on a failed Neon call ([#447](https://github.com/open-lakehouse/luminescent-lakehouse/pull/447))

## [0.0.13](https://github.com/open-lakehouse/luminescent-lakehouse/compare/v0.0.12...v0.0.13) - 2026-12-19

### Fixed

- *(desktop)* skip the probe embed where <label>.localhost doesn't resolve ([#405](https://github.com/open-lakehouse/luminescent-lakehouse/pull/405))

## [0.0.12](https://github.com/open-lakehouse/luminescent-lakehouse/compare/v0.0.11...v0.0.12) - 2026-12-15

### Added

- *(factory)* a personal Neon branch for the work graph ([#380](https://github.com/open-lakehouse/luminescent-lakehouse/pull/380))

### Fixed

- *(workgraph-mcp)* serve /mcp without sessions, so a restart is invisible ([#397](https://github.com/open-lakehouse/luminescent-lakehouse/pull/397))
- *(desktop)* restore the embed when its popped-out window closes ([#377](https://github.com/open-lakehouse/luminescent-lakehouse/pull/377))
- *(desktop)* place the service embed exactly over its area on macOS ([#376](https://github.com/open-lakehouse/luminescent-lakehouse/pull/376))
- *(desktop)* allow the gateway's http://<label>.localhost hosts through ATS ([#375](https://github.com/open-lakehouse/luminescent-lakehouse/pull/375))

## [0.0.11](https://github.com/open-lakehouse/luminescent-lakehouse/compare/v0.0.10...v0.0.11) - 2026-12-07

### Added

- *(desktop)* editor state, vars, releases and planner from olai-stack-host ([#361](https://github.com/open-lakehouse/luminescent-lakehouse/pull/361))
- *(desktop)* service directory and proxy from olai-stack-host ([#358](https://github.com/open-lakehouse/luminescent-lakehouse/pull/358))
- *(desktop)* Models choice from olai-stack-host ([#356](https://github.com/open-lakehouse/luminescent-lakehouse/pull/356))
- *(workgraph-neon)* authorize with the branch's authz ([#351](https://github.com/open-lakehouse/luminescent-lakehouse/pull/351))
- *(authz-neon)* the Factory namespace and its policies ([#349](https://github.com/open-lakehouse/luminescent-lakehouse/pull/349))
- *(desktop)* instance runner from olai-stack-host ([#344](https://github.com/open-lakehouse/luminescent-lakehouse/pull/344))

### Changed

- *(desktop)* give the host the app's web origin ([#363](https://github.com/open-lakehouse/luminescent-lakehouse/pull/363))
- *(desktop)* [**breaking**] the desktop on olai-stack-host's Host API ([#362](https://github.com/open-lakehouse/luminescent-lakehouse/pull/362))

### Fixed

- *(desktop)* press Pop out in the MLflow smoke and check the window fallback ([#360](https://github.com/open-lakehouse/luminescent-lakehouse/pull/360))
- route the Neon addons' tracing through console ([#357](https://github.com/open-lakehouse/luminescent-lakehouse/pull/357))

## [0.0.10](https://github.com/open-lakehouse/luminescent-lakehouse/compare/v0.0.9...v0.0.10) - 2026-12-06

### Added

- *(desktop)* Neon binding from olai-stack-host ([#340](https://github.com/open-lakehouse/luminescent-lakehouse/pull/340))
- *(desktop)* doctor, Databricks profiles and token endpoint from olai-stack-host ([#339](https://github.com/open-lakehouse/luminescent-lakehouse/pull/339))

### Fixed

- *(workgraph-neon)* ship roles and group grants with the release ([#341](https://github.com/open-lakehouse/luminescent-lakehouse/pull/341))

## [0.0.9](https://github.com/open-lakehouse/luminescent-lakehouse/compare/v0.0.8...v0.0.9) - 2026-12-05

### Added

- *(desktop)* [**breaking**] release the app with the environments as v* ([#332](https://github.com/open-lakehouse/luminescent-lakehouse/pull/332))
- production deploys the release deploy.toml pins ([#330](https://github.com/open-lakehouse/luminescent-lakehouse/pull/330))
- *(migrate)* [**breaking**] deploy with `trestle deploy` ([#325](https://github.com/open-lakehouse/luminescent-lakehouse/pull/325))

### Build

- *(desktop)* join the root Cargo workspace ([#331](https://github.com/open-lakehouse/luminescent-lakehouse/pull/331))

## [0.0.8](https://github.com/open-lakehouse/luminescent-lakehouse/compare/v0.0.7...v0.0.8) - 2026-12-04

### Added

- *(migrate)* [**breaking**] read trestle's distribution manifest and deploy.toml ([#322](https://github.com/open-lakehouse/luminescent-lakehouse/pull/322))
- *(migrate)* manifest requires; init keeps a valid luminescent.toml ([#319](https://github.com/open-lakehouse/luminescent-lakehouse/pull/319))
- *(desktop)* give a local unity-catalog-rs its keyring on trestle 0.0.21 ([#315](https://github.com/open-lakehouse/luminescent-lakehouse/pull/315))

### Build

- *(migrate)* take olai-stack-runtime 0.0.21 from crates.io ([#314](https://github.com/open-lakehouse/luminescent-lakehouse/pull/314))

### Fixed

- install the deploy action's CLI from luminescent.toml's release repository ([#318](https://github.com/open-lakehouse/luminescent-lakehouse/pull/318))

## [0.0.7](https://github.com/open-lakehouse/luminescent-lakehouse/compare/v0.0.6...v0.0.7) - 2026-12-02

### Added

- *(migrate)* resolve ${<SLUG>_FUNCTION_URL} in function env at deploy ([#307](https://github.com/open-lakehouse/luminescent-lakehouse/pull/307))
- *(migrate)* the luminescent CLI: init, fetch, migrate, auth-setup, deploy ([#296](https://github.com/open-lakehouse/luminescent-lakehouse/pull/296))
- *(factory-server)* run as a databricks app ([#241](https://github.com/open-lakehouse/luminescent-lakehouse/pull/241))

### Build

- move the Neon CLI to 9.9.2 and @neon/config to 1.14.6 ([#312](https://github.com/open-lakehouse/luminescent-lakehouse/pull/312))
- *(factory)* release factory-client and factory-ui as tarballs ([#254](https://github.com/open-lakehouse/luminescent-lakehouse/pull/254))

### Changed

- *(migrate)* drive deploy and Neon Auth through NeonControl ([#306](https://github.com/open-lakehouse/luminescent-lakehouse/pull/306))

## [0.0.6](https://github.com/open-lakehouse/luminescent-lakehouse/compare/v0.0.5...v0.0.6) - 2026-11-23

### Added

- *(desktop)* agents reach the work graph through egress routes ([#230](https://github.com/open-lakehouse/luminescent-lakehouse/pull/230))
- *(workgraph-mcp)* named roles, group principals and a role catalog ([#228](https://github.com/open-lakehouse/luminescent-lakehouse/pull/228))
- *(omnigent-client)* select MCP registry services at session create ([#226](https://github.com/open-lakehouse/luminescent-lakehouse/pull/226))
- *(workgraph-mcp)* authenticate callers as principals, map them to grants ([#224](https://github.com/open-lakehouse/luminescent-lakehouse/pull/224))
- *(desktop)* Start from the tree, the tab and Commit; an environment card ([#221](https://github.com/open-lakehouse/luminescent-lakehouse/pull/221))
- *(workgraph-neon)* workgraph-mcp as a Neon Function ([#222](https://github.com/open-lakehouse/luminescent-lakehouse/pull/222))
- *(desktop)* a Configure tab for the Neon branch, models and variables ([#217](https://github.com/open-lakehouse/luminescent-lakehouse/pull/217))
- *(desktop)* adopt shared-state stores; minted keys stay on this machine ([#206](https://github.com/open-lakehouse/luminescent-lakehouse/pull/206))
- *(workgraph-mcp)* plan review as an MCP App ([#191](https://github.com/open-lakehouse/luminescent-lakehouse/pull/191))
- *(desktop)* factory control room ([#188](https://github.com/open-lakehouse/luminescent-lakehouse/pull/188))
- *(workgraph-mcp)* the agents' MCP server ([#182](https://github.com/open-lakehouse/luminescent-lakehouse/pull/182))
- *(factory-server)* the reconciler, leases and the run-driving RPCs ([#186](https://github.com/open-lakehouse/luminescent-lakehouse/pull/186))
- *(factory-core)* the CodeHost and its GitHub adapter ([#185](https://github.com/open-lakehouse/luminescent-lakehouse/pull/185))
- *(factory-core)* the OmnigentDriver, a fake, and the omnigent-client adapter ([#183](https://github.com/open-lakehouse/luminescent-lakehouse/pull/183))
- *(desktop)* [**breaking**] trestle 0.0.22 and minted declared secrets ([#177](https://github.com/open-lakehouse/luminescent-lakehouse/pull/177))
- *(factory)* the agentic factory framework ([#176](https://github.com/open-lakehouse/luminescent-lakehouse/pull/176))
- *(omnigent-client)* session fields the factory needs ([#173](https://github.com/open-lakehouse/luminescent-lakehouse/pull/173))
- *(desktop)* the Agent app ([#163](https://github.com/open-lakehouse/luminescent-lakehouse/pull/163))
- *(agents)* lakehouse agent bundle ([#162](https://github.com/open-lakehouse/luminescent-lakehouse/pull/162))
- *(desktop)* MCP App sandbox and chatcn's McpAppFrame ([#160](https://github.com/open-lakehouse/luminescent-lakehouse/pull/160))
- *(desktop)* MCP client over the service proxy ([#159](https://github.com/open-lakehouse/luminescent-lakehouse/pull/159))
- *(desktop)* omnigent-client crate ([#156](https://github.com/open-lakehouse/luminescent-lakehouse/pull/156))
- *(desktop)* run SQL against a running instance on the host ([#146](https://github.com/open-lakehouse/luminescent-lakehouse/pull/146))
- trusted compute waives EXTERNAL USE on vends ([#144](https://github.com/open-lakehouse/luminescent-lakehouse/pull/144))

### Build

- *(desktop)* move the hydrofoil pin to main and gate the query engine ([#154](https://github.com/open-lakehouse/luminescent-lakehouse/pull/154))

### Changed

- *(authz-admin)* the authz operations as a crate the desktop can link ([#229](https://github.com/open-lakehouse/luminescent-lakehouse/pull/229))
- *(authz-neon)* host breakwater's olai-pdp ([#205](https://github.com/open-lakehouse/luminescent-lakehouse/pull/205))
- *(omnigent-client)* move to the root workspace, pin Omnigent 0.22 ([#172](https://github.com/open-lakehouse/luminescent-lakehouse/pull/172))

### Fixed

- run `just admin` against the lakehouse's Neon project ([#142](https://github.com/open-lakehouse/luminescent-lakehouse/pull/142))

## [0.0.5](https://github.com/open-lakehouse/luminescent-lakehouse/compare/v0.0.4...v0.0.5) - 2026-11-15

### Added

- *(authz-neon)* [**breaking**] Unity Catalog policies over operations and grants ([#141](https://github.com/open-lakehouse/luminescent-lakehouse/pull/141))
- *(unitycatalog-neon)* trusted Neon credential vending per branch ([#137](https://github.com/open-lakehouse/luminescent-lakehouse/pull/137))

## [0.0.4](https://github.com/open-lakehouse/luminescent-lakehouse/compare/v0.0.3...v0.0.4) - 2026-11-13

### Added

- Cedar policies and grants for Unity Catalog ([#133](https://github.com/open-lakehouse/luminescent-lakehouse/pull/133))
- *(unitycatalog-neon)* authenticate Unity Catalog callers ([#131](https://github.com/open-lakehouse/luminescent-lakehouse/pull/131))
- *(authz-neon)* add the Cedar policy decision point function ([#132](https://github.com/open-lakehouse/luminescent-lakehouse/pull/132))

### Changed

- *(web)* drop the retired /b/<endpoint-id>/ pages ([#118](https://github.com/open-lakehouse/luminescent-lakehouse/pull/118))

### Fixed

- *(unitycatalog-neon)* pin olai-uc-server 0.0.15 for the Delta API fixes ([#123](https://github.com/open-lakehouse/luminescent-lakehouse/pull/123))

## [0.0.3](https://github.com/open-lakehouse/luminescent-lakehouse/compare/v0.0.2...v0.0.3) - 2026-11-11

### Added

- per-lakehouse tenant config, OAuth servers on the /a/ pages ([#115](https://github.com/open-lakehouse/luminescent-lakehouse/pull/115))
- *(web)* serve any Neon branch's auth pages from /a/<auth-host>/<db>/ ([#114](https://github.com/open-lakehouse/luminescent-lakehouse/pull/114))
- *(desktop)* Logs in the bottom panel, Neon target and gateway in the header ([#104](https://github.com/open-lakehouse/luminescent-lakehouse/pull/104))
- *(desktop)* an Apps view for running instances, apart from the editor ([#99](https://github.com/open-lakehouse/luminescent-lakehouse/pull/99))

### Changed

- *(desktop)* consume the service UIs as release tarballs ([#103](https://github.com/open-lakehouse/luminescent-lakehouse/pull/103))

### Fixed

- *(desktop)* adopt trestle's latest releases, for MLflow's embed ([#101](https://github.com/open-lakehouse/luminescent-lakehouse/pull/101))

## [0.0.2](https://github.com/open-lakehouse/luminescent-lakehouse/compare/v0.0.1...v0.0.2) - 2026-11-09

### Added

- *(desktop)* find Unity Catalog by the API it serves ([#84](https://github.com/open-lakehouse/luminescent-lakehouse/pull/84))
- *(desktop)* settings behind a gear, over the workspace ([#79](https://github.com/open-lakehouse/luminescent-lakehouse/pull/79))
- *(desktop)* one frame with environment-scoped views ([#75](https://github.com/open-lakehouse/luminescent-lakehouse/pull/75))

## [0.0.1] - 2026-11-07

### Added

- *(unitycatalog-neon)* deploy Unity Catalog as a Neon Function (#42)
- *(web)* OAuth login and consent pages (#38)
- *(web)* scaffold the web app and document its Vercel deployment (#37)
- *(migrate)* authz schema and admin CLI for accounts, keys and grants (#24)
- host the headwaters and OpenSharing Neon Functions (#1)

## Desktop app releases (`desktop-v*`)

The desktop app's own releases, before it was released with the
environments.

### Desktop [0.0.2](https://github.com/open-lakehouse/luminescent-lakehouse/compare/desktop-v0.0.1...desktop-v0.0.2) - 2026-11-23

#### Added

- *(factory-server)* postgres store with migrations ([#232](https://github.com/open-lakehouse/luminescent-lakehouse/pull/232))
- *(desktop)* agents reach the work graph through egress routes ([#230](https://github.com/open-lakehouse/luminescent-lakehouse/pull/230))
- *(workgraph-mcp)* named roles, group principals and a role catalog ([#228](https://github.com/open-lakehouse/luminescent-lakehouse/pull/228))
- *(factory)* profiles name the MCP registry services their sessions call ([#227](https://github.com/open-lakehouse/luminescent-lakehouse/pull/227))
- *(omnigent-client)* select MCP registry services at session create ([#226](https://github.com/open-lakehouse/luminescent-lakehouse/pull/226))
- *(workgraph-mcp)* authenticate callers as principals, map them to grants ([#224](https://github.com/open-lakehouse/luminescent-lakehouse/pull/224))
- *(desktop)* Start from the tree, the tab and Commit; an environment card ([#221](https://github.com/open-lakehouse/luminescent-lakehouse/pull/221))
- *(workgraph-neon)* workgraph-mcp as a Neon Function ([#222](https://github.com/open-lakehouse/luminescent-lakehouse/pull/222))
- *(workgraph-mcp)* markdown results for plan reads and writes ([#220](https://github.com/open-lakehouse/luminescent-lakehouse/pull/220))
- *(desktop)* a Configure tab for the Neon branch, models and variables ([#217](https://github.com/open-lakehouse/luminescent-lakehouse/pull/217))
- *(desktop)* the effective-env view ([#212](https://github.com/open-lakehouse/luminescent-lakehouse/pull/212))
- *(desktop)* variable editors ([#211](https://github.com/open-lakehouse/luminescent-lakehouse/pull/211))
- *(desktop)* variable scopes and the effective env in shell-core ([#210](https://github.com/open-lakehouse/luminescent-lakehouse/pull/210))
- *(desktop)* adopt shared-state stores; minted keys stay on this machine ([#206](https://github.com/open-lakehouse/luminescent-lakehouse/pull/206))

#### Changed

- *(desktop)* split the environments host into a model and its views ([#215](https://github.com/open-lakehouse/luminescent-lakehouse/pull/215))

#### Fixed

- *(desktop)* keep long variable values inside their tables ([#214](https://github.com/open-lakehouse/luminescent-lakehouse/pull/214))

### Desktop [0.0.1](https://github.com/open-lakehouse/luminescent-lakehouse/releases/tag/desktop-v0.0.1) - 2026-11-20

The first published release of the desktop app.
