// What the factory's principals may do (the `Factory` namespace, factory-core's
// cedar/Factory.cedarschema), over the `authz` groups the `workgraph` function
// ships (`workgraph_mcp::auth::REFERENCE`, #341) and `luminescent-migrate
// workgraph` creates. A grant is a membership (`luminescent-admin group add`),
// as under the grant map these policies reproduce. olai-pdp's baseline already
// forbids a banned user and a disabled service account. A Neon Auth admin gets
// nothing here from lakehouse.cedar's `admin`: the factory's groups alone decide.

// Operators may do everything.
@id("factory-operators")
permit (
  principal in Lakehouse::Group::"factory-operators",
  action in
    [
      Factory::Action::"read",
      Factory::Action::"draft",
      Factory::Action::"submit",
      Factory::Action::"approve",
      Factory::Action::"operate",
      Factory::Action::"administer"
    ],
  resource
);

// Planners draft plans and submit them for approval.
@id("factory-planners")
permit (
  principal in Lakehouse::Group::"factory-planners",
  action in
    [Factory::Action::"read", Factory::Action::"draft", Factory::Action::"submit"],
  resource
);

// Executors draft what they find (proposals, items) and operate their runs
// (`report_change`).
@id("factory-executors")
permit (
  principal in Lakehouse::Group::"factory-executors",
  action in
    [Factory::Action::"read", Factory::Action::"draft", Factory::Action::"operate"],
  resource
);

// Reviewers read and annotate.
@id("factory-reviewers")
permit (
  principal in Lakehouse::Group::"factory-reviewers",
  action in [Factory::Action::"read", Factory::Action::"draft"],
  resource
);

// Approvers approve, on top of a role: a person in `factory-approvers` who also
// holds one of the roles above (the grant map's MCP Apps principals).
@id("factory-approvers")
permit (
  principal is Lakehouse::User in Lakehouse::Group::"factory-approvers",
  action == Factory::Action::"approve",
  resource
)
when
{
  principal in Lakehouse::Group::"factory-operators" ||
  principal in Lakehouse::Group::"factory-planners" ||
  principal in Lakehouse::Group::"factory-executors" ||
  principal in Lakehouse::Group::"factory-reviewers"
};

// Agents never approve: a service account is refused `approve` whatever its
// groups say, so the people of a group approve and its agents don't.
@id("factory-agents-never-approve")
forbid (
  principal is Lakehouse::ServiceAccount,
  action == Factory::Action::"approve",
  resource
);

// Four eyes: nobody approves a plan they drafted. The caller sends the plan's
// drafters (the people who wrote its revisions) and, where the deployment
// switches the rule on (workgraph's FACTORY_FOUR_EYES), `four_eyes`.
@id("factory-four-eyes")
forbid (
  principal is Lakehouse::User,
  action == Factory::Action::"approve",
  resource is Factory::Plan
)
when
{
  context has four_eyes &&
  context.four_eyes &&
  resource.drafters.contains(principal)
};
