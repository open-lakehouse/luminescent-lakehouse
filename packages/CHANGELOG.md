# Changelog

All notable changes to `@open-lakehouse/factory-client` and
`@open-lakehouse/factory-ui` are documented in this file. Both packages share
one version and are released together as `factory-v<version>`
([docs/factory/packages.md](../docs/factory/packages.md)).

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.0.9](https://github.com/open-lakehouse/luminescent-lakehouse/compare/factory-v0.0.8...factory-v0.0.9) - 2026-12-22

### Added

- *(factory-ui)* the merge card leads to the PR and clears itself ([#457](https://github.com/open-lakehouse/luminescent-lakehouse/pull/457))
- *(factory)* RefreshPullRequests re-reads a run's PRs from the code host ([#456](https://github.com/open-lakehouse/luminescent-lakehouse/pull/456))

## [0.0.8](https://github.com/open-lakehouse/luminescent-lakehouse/compare/factory-v0.0.7...factory-v0.0.8) - 2026-12-21

### Added

- *(factory)* the control room shows merge waits and offers take over ([#442](https://github.com/open-lakehouse/luminescent-lakehouse/pull/442))

### Fixed

- *(factory)* a PR waiting on its merge raises a merge item ([#441](https://github.com/open-lakehouse/luminescent-lakehouse/pull/441))
- *(factory-server)* clean worktrees go unasked, gone hosts resolve ([#445](https://github.com/open-lakehouse/luminescent-lakehouse/pull/445))
- *(factory-server)* a restart's late stop doesn't cancel its turn ([#444](https://github.com/open-lakehouse/luminescent-lakehouse/pull/444))
- *(factory-core)* a fix round waits for the change ([#439](https://github.com/open-lakehouse/luminescent-lakehouse/pull/439))

## [0.0.7](https://github.com/open-lakehouse/luminescent-lakehouse/compare/factory-v0.0.6...factory-v0.0.7) - 2026-12-19

### Fixed

- *(factory)* a cancelled task resolves its node and its worktree goes ([#430](https://github.com/open-lakehouse/luminescent-lakehouse/pull/430))
- *(factory)* relaunch a session whose workgraph MCP died ([#427](https://github.com/open-lakehouse/luminescent-lakehouse/pull/427))
- *(factory)* a model-credential failure holds the run, not an attempt ([#426](https://github.com/open-lakehouse/luminescent-lakehouse/pull/426))

## [0.0.6](https://github.com/open-lakehouse/luminescent-lakehouse/compare/factory-v0.0.5...factory-v0.0.6) - 2026-12-15

### Added

- *(factory)* per-environment session env in the registry ([#401](https://github.com/open-lakehouse/luminescent-lakehouse/pull/401))

### Fixed

- *(factory)* reviews get their own worktree, cut from the fetched base ([#400](https://github.com/open-lakehouse/luminescent-lakehouse/pull/400))
- *(factory)* a run's end removes its worktrees and branches ([#399](https://github.com/open-lakehouse/luminescent-lakehouse/pull/399))
- *(factory-core)* a fix round waits for the fix ([#396](https://github.com/open-lakehouse/luminescent-lakehouse/pull/396))
- *(factory)* one inbox item per ask, closed when its tool call ends ([#393](https://github.com/open-lakehouse/luminescent-lakehouse/pull/393))
- *(factory)* a host going offline waits instead of pausing the run ([#392](https://github.com/open-lakehouse/luminescent-lakehouse/pull/392))

## [0.0.5](https://github.com/open-lakehouse/luminescent-lakehouse/compare/factory-v0.0.4...factory-v0.0.5) - 2026-12-06

### Added

- *(desktop)* [**breaking**] release the app with the environments as v* ([#332](https://github.com/open-lakehouse/luminescent-lakehouse/pull/332))

## [0.0.4](https://github.com/open-lakehouse/luminescent-lakehouse/compare/factory-v0.0.3...factory-v0.0.4) - 2026-12-01

### Added

- *(factory)* create draft plans with create_plan and CreatePlan ([#297](https://github.com/open-lakehouse/luminescent-lakehouse/pull/297))
- *(factory-ui)* approve and start a plan in one step ([#293](https://github.com/open-lakehouse/luminescent-lakehouse/pull/293))
- *(factory)* give plans a lifecycle and approve them in one step ([#292](https://github.com/open-lakehouse/luminescent-lakehouse/pull/292))

## [0.0.3](https://github.com/open-lakehouse/luminescent-lakehouse/compare/factory-v0.0.2...factory-v0.0.3) - 2026-11-30

### Added

- *(factory-ui)* show why a run waits or fails ([#286](https://github.com/open-lakehouse/luminescent-lakehouse/pull/286))
- *(factory)* keep a run's driving error and derive node state from it ([#285](https://github.com/open-lakehouse/luminescent-lakehouse/pull/285))

### Fixed

- *(factory-core)* a session waiting on the inbox isn't idle ([#284](https://github.com/open-lakehouse/luminescent-lakehouse/pull/284))
- *(factory-core)* a task needs a repo, and Omnigent's 4xx is final ([#283](https://github.com/open-lakehouse/luminescent-lakehouse/pull/283))

## [0.0.2](https://github.com/open-lakehouse/luminescent-lakehouse/compare/factory-v0.0.1...factory-v0.0.2) - 2026-11-29

### Added

- *(factory-ui)* inbox, run view and submitting a task ([#277](https://github.com/open-lakehouse/luminescent-lakehouse/pull/277))
- *(factory)* an accepted proposal adds its task ([#275](https://github.com/open-lakehouse/luminescent-lakehouse/pull/275))
- *(factory)* pause a run when a person steps in ([#270](https://github.com/open-lakehouse/luminescent-lakehouse/pull/270))
- *(factory)* answer an agent's ask on the session that asked ([#269](https://github.com/open-lakehouse/luminescent-lakehouse/pull/269))
- *(factory-server)* stop idle sessions and archive a run's sessions when it ends ([#268](https://github.com/open-lakehouse/luminescent-lakehouse/pull/268))
