// The trestle release this repository deploys with: its deploy action
// (`open-lakehouse/trestle/deploy@<commit> # olai-trestle-v<version>` in
// .github/workflows/ and docs/deployment.md), the `trestle` it installs, and
// the JSON Schemas of the files a release and a deploy repository exchange
// with it. Bump all three together: `just tooling-test` checks the pins match.

/** trestle's GitHub repository. */
export const TRESTLE_REPOSITORY = "open-lakehouse/trestle";

/** The `olai-trestle` release. */
export const TRESTLE_VERSION = "0.0.46";

/** The commit its tag (`olai-trestle-v<version>`) points to. */
export const TRESTLE_COMMIT = "074b3cd3e2c0f91a0751ec8906ba97aa2af284db";
