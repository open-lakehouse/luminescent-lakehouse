// The release an environment on Neon plans from (`[context.neon_release]`): its Neon
// Functions are a release's, deployed to the branch (`trestle deploy`), and its
// manifest says what each function needs and how it authenticates its callers. An
// environment that goes onto Neon is pinned to the default release; here it picks
// another. The draft keeps the release's manifest, fetched from its GitHub release,
// and the next commit plans from it. The draft is changed only once the release is
// fetched, so a pin that can't be is shown here and nothing is written.

import { Badge, Button, Input } from "@open-lakehouse/ui-kit";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { type FormEvent, useEffect, useId, useState } from "react";
import { Failure } from "./RunPanel";
import { useShellHost } from "./shell-host";

export const releaseQueryKey = (environment: string) => ["release", environment] as const;

export function ReleaseForm({
  environmentId,
  locked,
}: {
  /** The store's id. */
  environmentId: string;
  /** Why it can't change now, if it can't. */
  locked?: string;
}) {
  const shell = useShellHost();
  const client = useQueryClient();
  const field = useId();
  const release = useQuery({
    queryKey: releaseQueryKey(environmentId),
    queryFn: () => shell.neon.release(environmentId),
  });
  // The draft changed (an edit that puts it on Neon pins the default, here or in the CLI).
  useEffect(
    () =>
      shell.workspaces.subscribe(
        () => void client.invalidateQueries({ queryKey: releaseQueryKey(environmentId) }),
      ),
    [shell, client, environmentId],
  );
  const [version, setVersion] = useState("");
  const save = useMutation({
    mutationFn: (v: string) => shell.neon.setRelease(environmentId, v),
    onSuccess: (info) => {
      client.setQueryData(releaseQueryKey(environmentId), info);
      setVersion("");
    },
  });
  const current = release.data;
  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (version.trim()) save.mutate(version.trim());
  };

  return (
    <form className="space-y-2" onSubmit={submit} data-testid="release-form">
      <div className="flex items-center gap-2 text-sm">
        <span className="font-medium">Release</span>
        {current ? (
          <>
            <span data-testid="release-current">
              v{current.version} of {current.repository}
            </span>
            {!current.fetched && (
              <Badge variant="outline" title="Its manifest couldn't be fetched yet">
                not fetched
              </Badge>
            )}
          </>
        ) : (
          <span className="text-muted-foreground">
            {release.isPending ? "…" : "none: it runs nothing on Neon yet"}
          </span>
        )}
      </div>
      {current && !current.fetched && (
        <p className="text-xs text-muted-foreground" data-testid="release-unfetched">
          It plans from its release's manifest, which couldn't be fetched from GitHub yet: check
          your connection, or pick another release. Committing tries again.
        </p>
      )}
      <div className="flex items-center gap-2">
        <label htmlFor={field} className="sr-only">
          Release version
        </label>
        <Input
          id={field}
          className="w-40"
          placeholder={current ? current.version : "0.0.8"}
          value={version}
          onChange={(e) => setVersion(e.target.value)}
          disabled={!!locked || !current}
          data-testid="release-version"
        />
        <Button
          type="submit"
          variant="outline"
          disabled={!!locked || !current || !version.trim() || save.isPending}
          title={locked}
          data-testid="release-save"
        >
          {save.isPending ? "Fetching…" : "Use release"}
        </Button>
      </div>
      {release.isError && <Failure error={release.error} />}
      {save.isError && <Failure error={save.error} />}
    </form>
  );
}
