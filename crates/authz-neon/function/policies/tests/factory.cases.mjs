// Factory decisions (factory.cedar) against the principals and `factory-*`
// groups of seed.sql: the grant map of the `workgraph` function
// (`workgraph_mcp::auth::REFERENCE`) as policies, the agents' `approve`
// forbid and the four-eyes rule. fixtures.test.mjs runs them, as workgraph
// asks (its AUTHZ_TOKEN_WORKGRAPH).

import { factory, serviceAccount, user } from "../../support.mjs";

export const caller = "WORKGRAPH";

const ADMIN = user(1);
const PLAIN = user(2);
const OPERATOR = user("20");
const PLANNER = user("21");
const APPROVER = user("22"); // a planner in factory-approvers
const ROLELESS_APPROVER = user("23");
const EXECUTOR = user("24");
const REVIEWER = user("25");
const BANNED_OPERATOR = user("26");
const OPERATOR_APPROVER = user("27");
const AGENT_OPERATOR = serviceAccount("20"); // in factory-operators and factory-approvers
const AGENT_PLANNER = serviceAccount("21");

const ACTIONS = ["read", "draft", "submit", "approve", "operate", "administer"];

// What each role's group grants (#341's role actions).
const ROLES = [
  ["an operator", OPERATOR, ACTIONS, "factory-operators"],
  ["a planner", PLANNER, ["read", "draft", "submit"], "factory-planners"],
  ["an executor", EXECUTOR, ["read", "draft", "operate"], "factory-executors"],
  ["a reviewer", REVIEWER, ["read", "draft"], "factory-reviewers"],
];

const roles = ROLES.flatMap(([who, principal, allowed, policy]) =>
  ACTIONS.map((action) =>
    allowed.includes(action)
      ? { name: `${action}: ${who}`, request: factory(principal, action), decision: "allow", policies: [policy] }
      : { name: `${action}: ${who} may not`, request: factory(principal, action), decision: "deny" },
  ),
);

const nobody = ACTIONS.flatMap((action) => [
  { name: `${action}: a user in no factory group`, request: factory(PLAIN, action), decision: "deny" },
  { name: `${action}: a Neon Auth admin gets nothing from \`admin\``, request: factory(ADMIN, action), decision: "deny" },
  { name: `${action}: a banned operator`, request: factory(BANNED_OPERATOR, action), decision: "deny" },
]);

export const cases = [
  ...roles,
  ...nobody,

  // The factory itself, for a call that names no plan.
  { name: "read on the factory: an operator", request: factory(OPERATOR, "read", null), decision: "allow" },
  { name: "draft on the factory: a planner", request: factory(PLANNER, "draft", null), decision: "allow" },
  { name: "operate on the factory: a planner may not", request: factory(PLANNER, "operate", null), decision: "deny" },

  // Approvers approve on top of a role.
  {
    name: "approve: a planner in factory-approvers",
    request: factory(APPROVER, "approve"),
    decision: "allow",
    policies: ["factory-approvers"],
  },
  { name: "approve: an approver without a role", request: factory(ROLELESS_APPROVER, "approve"), decision: "deny" },
  { name: "operate: factory-approvers grants only approve", request: factory(APPROVER, "operate"), decision: "deny" },

  // Agents never approve, whatever their groups.
  { name: "approve: an agent in operators and approvers", request: factory(AGENT_OPERATOR, "approve"), decision: "deny" },
  { name: "operate: an agent in operators", request: factory(AGENT_OPERATOR, "operate"), decision: "allow" },
  { name: "submit: a planner agent", request: factory(AGENT_PLANNER, "submit"), decision: "allow" },
  { name: "approve: a planner agent", request: factory(AGENT_PLANNER, "approve"), decision: "deny" },

  // Four eyes, on where the context says so.
  {
    name: "approve, four eyes: a drafter may not",
    request: factory(APPROVER, "approve", "plan-1", { drafters: [APPROVER, PLANNER], fourEyes: true }),
    decision: "deny",
  },
  {
    name: "approve, four eyes: an operator who drafted may not",
    request: factory(OPERATOR_APPROVER, "approve", "plan-1", { drafters: [OPERATOR_APPROVER], fourEyes: true }),
    decision: "deny",
  },
  {
    name: "approve, four eyes: an approver who didn't draft",
    request: factory(APPROVER, "approve", "plan-1", { drafters: [PLANNER], fourEyes: true }),
    decision: "allow",
  },
  {
    name: "approve, four eyes off: a drafter may",
    request: factory(APPROVER, "approve", "plan-1", { drafters: [APPROVER], fourEyes: false }),
    decision: "allow",
  },
  {
    name: "approve, no four eyes in the context: a drafter may",
    request: factory(APPROVER, "approve", "plan-1", { drafters: [APPROVER] }),
    decision: "allow",
  },
  {
    name: "draft, four eyes: drafting again is no approval",
    request: factory(PLANNER, "draft", "plan-1", { drafters: [PLANNER], fourEyes: true }),
    decision: "allow",
  },
];
