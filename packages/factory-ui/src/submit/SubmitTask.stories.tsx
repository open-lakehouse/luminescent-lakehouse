import type { Meta, StoryObj } from "@storybook/react-vite";
import { SubmitTask } from "./SubmitTask.js";

const meta: Meta<typeof SubmitTask> = {
  title: "Factory/Submit a task",
  component: SubmitTask,
  args: {
    onSubmitted: (root, task) => console.info("submitted", root, task),
    onOpenPlan: (root) => console.info("open plan", root),
  },
};
export default meta;

/** Against the fake's registries: two repos (one needing the corporate
 * network) and the `local` and `sandbox` environments. */
export const Form: StoryObj<typeof SubmitTask> = {};
