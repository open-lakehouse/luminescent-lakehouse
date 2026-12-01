// What `neon deploy` applies to a branch; `luminescent deploy <branch>` runs it
// after migrating the branch, and configures Neon Auth after it.
//
// The lakehouse's functions, triggers and branch policy come from
// `.luminescent/lakehouse.ts`, which `luminescent fetch` writes from the
// release luminescent.toml pins (don't edit it; it is regenerated). Add your
// own functions or settings here.
//
// Function `env` is for non-secret settings only. Set secrets once per branch
// on Neon (`luminescent secrets check <branch>` lists the missing ones); `neon
// deploy` leaves env it doesn't declare alone.

import { defineConfig } from "@neon/config/v1";
import lakehouse from "./.luminescent/lakehouse.ts";

export default defineConfig({
  // Neon Auth on every branch; `luminescent auth-setup` sets the rest.
  auth: true,
  ...lakehouse,
});
