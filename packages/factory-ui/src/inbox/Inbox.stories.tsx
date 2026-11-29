import { type FakeFactory, seedInbox } from "@open-lakehouse/factory-client/testing";
import type { Meta, StoryObj } from "@storybook/react-vite";
import { Inbox } from "./Inbox.js";

const meta: Meta<typeof Inbox> = {
  title: "Factory/Inbox",
  component: Inbox,
  args: {
    onOpenRun: (root, run) => console.info("open run", root, run),
    onOpenNode: (root, node) => console.info("open node", root, node),
    onOpenSession: (id) => console.info("open session", id),
  },
};
export default meta;

const withInbox = {
  factory: { setup: (fake: FakeFactory) => seedInbox(fake, [...fake.graphs.keys()][0] as string) },
};

/** One open item of every kind on the demo plan: a sub-agent's questions, a
 * form ask, a push permission, an amendment's approval, a proposal with a
 * task draft, a stalled run, a review escalation and a person stepping in.
 * The Resolved tab has proposals that added a task (approved, and waiting on
 * approval) or nothing, an ask answered in Omnigent and a held amendment. */
export const EveryKind: StoryObj<typeof Inbox> = { parameters: withInbox };

/** Nothing needs anyone. */
export const Empty: StoryObj<typeof Inbox> = {};
