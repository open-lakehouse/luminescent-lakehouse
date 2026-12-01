// Prints the functions a release ships (release.ts), one slug per line, or as a
// JSON array with `--json` (the CI deploy matrix). A slug is also the
// function's name in scripts/function.sh.
//
// Needs Node 24 (type stripping).

import { release } from "../release.ts";

const slugs = Object.keys(release.functions);
console.log(process.argv.includes("--json") ? JSON.stringify(slugs) : slugs.join("\n"));
