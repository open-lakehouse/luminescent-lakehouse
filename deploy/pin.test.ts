// The deploy action's pin read: `bun test ./deploy` (`just tooling-test`).

import { describe, expect, test } from "bun:test";
import { join } from "node:path";
import { DEFAULT_REPOSITORY, resolvePin } from "./pin.ts";

/** docs/deployment.md's luminescent.toml example: the first fenced toml block after `schema = 1`'s mention. */
async function docsExample(): Promise<string> {
  const docs = await Bun.file(join(import.meta.dir, "..", "docs", "deployment.md")).text();
  const block = [...docs.matchAll(/```toml\n([\s\S]*?)```/g)].map((m) => m[1]).find((b) => b.includes("[release]"));
  if (!block) throw new Error("docs/deployment.md has no luminescent.toml example");
  return block;
}

describe("resolvePin", () => {
  test("reads docs/deployment.md's example, inline comments and all", async () => {
    const toml = await docsExample();
    // The example carries inline comments on the very lines read (#301).
    expect(toml).toMatch(/^version = "[^"]*" +#/m);
    expect(toml).toMatch(/^repository = "[^"]*" +#/m);
    expect(resolvePin(toml, {})).toEqual({ version: "0.0.6", repository: DEFAULT_REPOSITORY });
  });

  test("takes a fork's repository from luminescent.toml", () => {
    const toml = '[release]\nversion = "v1.2.3" # a fork\'s release\nrepository = "someone/lakehouse" # theirs\n';
    expect(resolvePin(toml, {})).toEqual({ version: "1.2.3", repository: "someone/lakehouse" });
  });

  test("the inputs win over luminescent.toml", () => {
    const toml = '[release]\nversion = "1.2.3"\nrepository = "someone/lakehouse"\n';
    expect(resolvePin(toml, { version: "v2.0.0", repository: "other/fork" })).toEqual({
      version: "2.0.0",
      repository: "other/fork",
    });
    // Unset inputs reach the script as empty strings.
    expect(resolvePin(toml, { version: "", repository: "" })).toEqual({ version: "1.2.3", repository: "someone/lakehouse" });
  });

  test("defaults the repository, and needs a version", () => {
    expect(resolvePin('[release]\nversion = "1.2.3"\n', {}).repository).toBe(DEFAULT_REPOSITORY);
    expect(resolvePin(undefined, { version: "1.2.3" }).repository).toBe(DEFAULT_REPOSITORY);
    expect(() => resolvePin("schema = 1\n", {})).toThrow(/not a release version/);
    expect(() => resolvePin(undefined, {})).toThrow(/not a release version/);
    expect(() => resolvePin('[release]\nversion = "1.2.3 # oops"\n', {})).toThrow(/not a release version/);
  });

  test("refuses a repository that isn't owner/name", () => {
    expect(() => resolvePin('[release]\nversion = "1.2.3"\nrepository = "https://github.com/a/b"\n', {})).toThrow(/owner\/name/);
  });
});
