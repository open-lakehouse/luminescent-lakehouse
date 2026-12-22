import { create } from "@bufbuild/protobuf";
import {
  ArtifactSchema,
  ArtifactSource,
  AttentionKind,
  GroupSchema,
} from "@open-lakehouse/factory-client";
import { type FakeFactory, seedInbox } from "@open-lakehouse/factory-client/testing";
import type { Meta, StoryObj } from "@storybook/react-vite";
import { useAttention } from "../queries.js";
import { AttentionCard } from "./cards.js";

/** The inbox's open `merge` items, each as its card. */
function MergeItems() {
  const items = useAttention(false).items.filter((e) => e.item.kind === AttentionKind.MERGE);
  return (
    <div className="flex max-w-xl flex-col gap-3 p-4">
      {items.map((entry) => (
        <AttentionCard
          key={entry.item.ref}
          entry={entry}
          links={{ onOpenRun: (root, run) => console.info("open run", root, run) }}
        />
      ))}
    </div>
  );
}

const meta: Meta<typeof MergeItems> = { title: "Factory/Inbox/Merge", component: MergeItems };
export default meta;

const REPO = "open-lakehouse/luminescent-lakehouse";
const PR = `https://github.com/${REPO}/pull/41`;

const seed = (fake: FakeFactory) => seedInbox(fake, [...fake.graphs.keys()][0] as string);

/** A reviewed PR waiting on a person: its button opens it on GitHub, and the
 * card says it goes by itself. Hide only dismisses it. */
export const OnePr: StoryObj<typeof MergeItems> = {
  parameters: { factory: { setup: seed } },
};

/** A stack of two, its first PR merged already: the card names the one
 * left. */
export const Stack: StoryObj<typeof MergeItems> = {
  parameters: {
    factory: {
      setup: (fake: FakeFactory) => {
        const { runs } = seed(fake);
        const g = [...fake.graphs.values()][0];
        const run = g?.runs.find((r) => r.ref === runs.merging);
        if (!run) return;
        const group = (position: number) =>
          create(GroupSchema, { name: "stack-1", position, of: 2 });
        const first = create(ArtifactSchema, {
          source: ArtifactSource.CODE_HOST,
          artifact: {
            case: "pullRequest",
            value: {
              url: `https://github.com/${REPO}/pull/40`,
              repo: REPO,
              number: 40,
              title: "feat(factory): the control room's API",
              state: "merged",
              group: group(1),
            },
          },
        });
        const artifacts = run.artifacts.map((a) =>
          a.artifact.case === "pullRequest"
            ? { ...a, artifact: { ...a.artifact, value: { ...a.artifact.value, group: group(2) } } }
            : a,
        );
        fake.putRun({ ...run, artifacts: [first, ...artifacts] });
      },
    },
  },
};

/** Merged on GitHub, and not yet seen by the factory: click the button, come
 * back to this window, and the card goes. */
export const MergedOnHost: StoryObj<typeof MergeItems> = {
  parameters: {
    factory: {
      setup: (fake: FakeFactory) => {
        seed(fake);
        fake.mergeOnHost(PR);
      },
    },
  },
};
