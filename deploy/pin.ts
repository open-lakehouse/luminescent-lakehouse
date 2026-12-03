// The release a deploy repository pins, for the deploy action's install step
// (deploy/action.yml): `release.version` and `release.repository` of its
// luminescent.toml, read as TOML (inline comments and all), under the action's
// `version` and `repository` inputs when they are set. Appends them to
// `$GITHUB_OUTPUT` (stdout outside a runner). `bun test ./deploy` (`just
// tooling-test`) tests it.

import { appendFileSync } from "node:fs";

/** Whose GitHub releases, when neither the input nor luminescent.toml says. */
export const DEFAULT_REPOSITORY = "open-lakehouse/luminescent-lakehouse";

export type Pin = { version: string; repository: string };

const VERSION = /^[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.-]+)?$/;
const REPOSITORY = /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/;

/**
 * The pin, from luminescent.toml's text (`undefined` when there is none) and
 * the action's inputs (empty when unset). Throws on a version or repository
 * the install can't use.
 */
export function resolvePin(toml: string | undefined, inputs: { version?: string; repository?: string }): Pin {
  const release = toml === undefined ? undefined : (Bun.TOML.parse(toml) as { release?: Record<string, unknown> }).release;
  const field = (key: string): string | undefined => {
    const value = release?.[key];
    return typeof value === "string" ? value : undefined;
  };
  const version = (inputs.version || field("version") || "").replace(/^v/, "");
  if (!VERSION.test(version)) {
    throw new Error(`'${version}' is not a release version (set luminescent.toml's release.version or the version input)`);
  }
  const repository = inputs.repository || field("repository") || DEFAULT_REPOSITORY;
  if (!REPOSITORY.test(repository)) {
    throw new Error(`'${repository}' is not an owner/name repository (luminescent.toml's release.repository or the repository input)`);
  }
  return { version, repository };
}

if (import.meta.main) {
  const file = Bun.file("luminescent.toml");
  const toml = (await file.exists()) ? await file.text() : undefined;
  try {
    const pin = resolvePin(toml, { version: process.env.VERSION, repository: process.env.REPOSITORY });
    const lines = `version=${pin.version}\nrepository=${pin.repository}\n`;
    const output = process.env.GITHUB_OUTPUT;
    if (output) appendFileSync(output, lines);
    else process.stdout.write(lines);
  } catch (e) {
    console.log(`::error::${(e as Error).message}`);
    process.exit(1);
  }
}
