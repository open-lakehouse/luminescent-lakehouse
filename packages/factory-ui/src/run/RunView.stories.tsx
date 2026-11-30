import {
  type FakeFactory,
  seedInbox,
  seedQueue,
  seedRunWaits,
} from "@open-lakehouse/factory-client/testing";
import type { Meta, StoryObj } from "@storybook/react-vite";
import { useGraphs } from "../queries.js";
import { RunView } from "./RunView.js";

/** The run on the demo plan, whose root ref the fake makes up. */
function OnDemo({ run }: { run: string }) {
  const root = useGraphs().data?.[0]?.root?.ref;
  return root ? (
    <RunView root={root} run={run} onOpenSession={(id) => console.info("open session", id)} />
  ) : null;
}

const meta: Meta<typeof OnDemo> = { title: "Factory/Run", component: OnDemo };
export default meta;

const first = (fake: FakeFactory) => [...fake.graphs.keys()][0] as string;

/** The demo's task in review: two session steps, a PR group of two. */
export const Working: StoryObj<typeof OnDemo> = { args: { run: "mem:run-1" } };

/** A person messaged the reviewer's sub-agent: the run is paused, and the
 * sub-agents' sessions nest under the reviewer's. */
export const Paused: StoryObj<typeof OnDemo> = {
  args: { run: "mem:run-1" },
  parameters: { factory: { setup: (fake: FakeFactory) => seedInbox(fake, first(fake)) } },
};

/** Second in line for a place in `sandbox`. */
export const Waiting: StoryObj<typeof OnDemo> = {
  args: { run: "mem:run-queued-2" },
  parameters: { factory: { setup: (fake: FakeFactory) => seedQueue(fake, first(fake)) } },
};

/** Its first session keeps failing to start (Omnigent answers 503): the run
 * reads as starting, with the error and how long it has failed. */
export const Starting: StoryObj<typeof OnDemo> = {
  args: { run: "mem:run-starting" },
  parameters: { factory: { setup: (fake: FakeFactory) => seedRunWaits(fake, first(fake)) } },
};

/** Its implementer proposed something and waits for the operator. */
export const WaitingOnInbox: StoryObj<typeof OnDemo> = {
  args: { run: "mem:run-inbox" },
  parameters: { factory: { setup: (fake: FakeFactory) => seedRunWaits(fake, first(fake)) } },
};
