//! Callers as principals of the host's identity provider, and what each may
//! do, from configuration.
//!
//! An [`Authenticate`] says who a request's caller is (a [`Principal`], and
//! the groups it is in); [`Principals`] says what that caller may do (a
//! [`Grant`]). Neither knows about the other's host, so the same map serves
//! Neon Auth's users and service accounts ([`super::olai`]) and, later, a
//! Databricks App's.
//!
//! The roles the map hands out are [`Roles`]: named tool policies, the one
//! declaration both the map and the [role catalog](Roles::catalog) read. A
//! role is what the server enforces, so a gateway route or an agent's tool
//! allowlist derived from the catalog can't ask for more than the server
//! grants.
//!
//! A host may also ship [`Defaults`], the grants it has while its variables
//! are unset ([`REFERENCE`], the reference composition's: a role per group).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::str::FromStr;

use async_trait::async_trait;
use axum::http::request::Parts;
use factory_core::authz::{Action, ActionSet};
use factory_core::tool::{ToolSpec, Visibility};
use serde::Serialize;

use super::{CallerAuth, Grant, Rejection, env_list, split_list, valid_role};
use crate::authz::EntityRef;
use crate::policy::ToolPolicy;

/// What kind of caller a [`Principal`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PrincipalKind {
    /// A person (`user:<id>`, the identity provider's stable user id).
    User,
    /// A non-human caller, such as an agent behind a gateway
    /// (`service-account:<name>`).
    ServiceAccount,
}

impl PrincipalKind {
    fn prefix(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::ServiceAccount => "service-account",
        }
    }
}

/// A caller the host's identity provider vouched for, written
/// `user:<id>` or `service-account:<name>`, as `luminescent-admin` names
/// them.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Principal {
    pub kind: PrincipalKind,
    pub name: String,
}

impl Principal {
    pub fn user(id: impl Into<String>) -> Self {
        Self {
            kind: PrincipalKind::User,
            name: id.into(),
        }
    }

    pub fn service_account(name: impl Into<String>) -> Self {
        Self {
            kind: PrincipalKind::ServiceAccount,
            name: name.into(),
        }
    }
}

impl fmt::Display for Principal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.kind.prefix(), self.name)
    }
}

impl FromStr for Principal {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let principal = match s.split_once(':') {
            Some(("user", id)) => Self::user(id),
            Some(("service-account", name)) => Self::service_account(name),
            _ => {
                return Err(format!(
                    "expected user:<id> or service-account:<name>, got {s:?}"
                ));
            }
        };
        if principal.name.is_empty()
            || principal.name.contains(['=', ';'])
            || principal.name.trim() != principal.name
        {
            return Err(format!("{s:?} has an invalid name"));
        }
        Ok(principal)
    }
}

/// An authenticated caller: the [`Principal`], and the names of the groups it
/// is in, directly or through other groups, where they were asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub principal: Principal,
    pub groups: Vec<String>,
    /// The principal as a policy decision point knows it
    /// (`Lakehouse::User` by its id, `Lakehouse::ServiceAccount` by its
    /// account's id, not its name), where the identity provider is the PDP's:
    /// olai-auth's. `None` decides by the grant map ([`crate::authz`]).
    pub entity: Option<EntityRef>,
}

impl From<Principal> for Identity {
    fn from(principal: Principal) -> Self {
        Self {
            principal,
            groups: Vec::new(),
            entity: None,
        }
    }
}

/// Finds out who a request's caller is.
#[async_trait]
pub trait Authenticate: Send + Sync + 'static {
    /// The caller, or why there is none: a 401 for a missing or invalid
    /// credential, a 403 for a caller the provider refuses (banned), a 503
    /// when it can't be asked.
    async fn principal(&self, req: &Parts) -> Result<Principal, Rejection>;

    /// The caller and, with `groups`, the groups it is in. A provider without
    /// groups answers none, so only direct entries can match.
    async fn identity(&self, req: &Parts, groups: bool) -> Result<Identity, Rejection> {
        let _ = groups;
        Ok(self.principal(req).await?.into())
    }
}

/// The roles' variable, as [`Roles::from_env`] reads it.
pub const ROLES_ENV: &str = "FACTORY_MCP_ROLES";
/// The roles' actions, as [`Roles::from_env`] reads them.
pub const ROLE_ACTIONS_ENV: &str = "FACTORY_ROLE_ACTIONS";

/// Named tool policies: `NAME=POLICY` entries (`planner=@read,add_item`).
///
/// The framework still has no roles of its own: a composition names them in
/// configuration. [`Principals`] entries refer to them by name, and the
/// [catalog](Self::catalog) publishes them, so the server's enforcement and
/// what a host builds on it (a gateway route per role, an agent's tool
/// allowlist) come from one declaration.
///
/// Each role also has an [`ActionSet`], what it may do on factory.v1 and
/// which workgraph-mcp tools' actions it holds: `NAME=ACTIONS` entries of
/// `FACTORY_ROLE_ACTIONS` (`operator=*`, `planner=read,draft,submit`). A
/// role without one gets [`ActionSet::agent`].
#[derive(Debug, Clone, Default)]
pub struct Roles {
    roles: BTreeMap<String, ToolPolicy>,
    actions: BTreeMap<String, ActionSet>,
}

impl Roles {
    /// The roles of a configuration: `NAME=POLICY` entries.
    pub fn from_config(roles: &[String]) -> Result<Self, String> {
        let mut out = BTreeMap::new();
        for spec in roles {
            let (name, policy) = spec
                .split_once('=')
                .ok_or_else(|| format!("{spec:?} wants NAME=POLICY, got no `=`"))?;
            let name = name.trim();
            if !valid_role(name) {
                return Err(format!("invalid role name {name:?}"));
            }
            let policy: ToolPolicy = policy
                .parse()
                .map_err(|e| format!("role {name}'s policy: {e}"))?;
            if out.insert(name.to_owned(), policy).is_some() {
                return Err(format!("role {name} is defined twice"));
            }
        }
        Ok(Self {
            roles: out,
            actions: BTreeMap::new(),
        })
    }

    /// The roles' actions: `NAME=ACTIONS` entries, `ACTIONS` a
    /// comma-separated [`ActionSet`] or `*`. A role named here needn't have
    /// a tool policy: factory.v1's callers (the control room's people) use
    /// no tools.
    pub fn with_actions(mut self, actions: &[String]) -> Result<Self, String> {
        for spec in actions {
            let (name, set) = spec
                .split_once('=')
                .ok_or_else(|| format!("{spec:?} wants NAME=ACTIONS, got no `=`"))?;
            let name = name.trim();
            if !valid_role(name) {
                return Err(format!("invalid role name {name:?}"));
            }
            let set: ActionSet = set
                .parse()
                .map_err(|e| format!("role {name}'s actions: {e}"))?;
            if self.actions.insert(name.to_owned(), set).is_some() {
                return Err(format!("role {name}'s actions are given twice"));
            }
        }
        Ok(self)
    }

    /// [`from_config`](Self::from_config) over `FACTORY_MCP_ROLES`, and
    /// [`with_actions`](Self::with_actions) over `FACTORY_ROLE_ACTIONS`,
    /// each `;`-separated. Unset is none.
    pub fn from_env() -> Result<Self, String> {
        Self::from_config(&env_list(ROLES_ENV))
            .map_err(|e| format!("{ROLES_ENV}: {e}"))?
            .with_actions(&env_list(ROLE_ACTIONS_ENV))
            .map_err(|e| format!("{ROLE_ACTIONS_ENV}: {e}"))
    }

    /// [`from_env`](Self::from_env), each variable that is unset (or empty)
    /// read as `defaults`' list instead.
    pub fn from_env_or(defaults: &Defaults) -> Result<Self, String> {
        Self::from_vars_or(|name| std::env::var(name).ok(), defaults)
    }

    /// [`from_env_or`](Self::from_env_or) over `vars` instead of the
    /// environment.
    pub fn from_vars_or(
        vars: impl Fn(&str) -> Option<String>,
        defaults: &Defaults,
    ) -> Result<Self, String> {
        Self::from_config(&var_or(&vars, ROLES_ENV, defaults.roles))
            .map_err(|e| format!("{ROLES_ENV}: {e}"))?
            .with_actions(&var_or(&vars, ROLE_ACTIONS_ENV, defaults.role_actions))
            .map_err(|e| format!("{ROLE_ACTIONS_ENV}: {e}"))
    }

    /// What `role` may do: its configured actions, or an agent's.
    pub fn actions(&self, role: &str) -> ActionSet {
        self.actions
            .get(role)
            .copied()
            .unwrap_or(ActionSet::agent())
    }

    pub fn get(&self, name: &str) -> Option<&ToolPolicy> {
        self.roles.get(name)
    }

    pub fn len(&self) -> usize {
        self.roles.len()
    }

    pub fn is_empty(&self) -> bool {
        self.roles.is_empty()
    }

    /// Each role with the tools its policy allows out of `tools`, by name, in
    /// `tools`' order. App-only tools are left out: a role never carries the
    /// right to MCP Apps, which only a person's own entry can.
    pub fn catalog(&self, tools: &[ToolSpec]) -> RoleCatalog {
        RoleCatalog {
            roles: self
                .roles
                .iter()
                .map(|(name, policy)| CatalogRole {
                    name: name.clone(),
                    policy: policy.to_string(),
                    tools: tools
                        .iter()
                        .filter(|t| t.visibility != Visibility::App && policy.allows(t))
                        .map(|t| t.name.clone())
                        .collect(),
                })
                .collect(),
        }
    }
}

/// What [`Roles::catalog`] publishes: no principal and no credential, only
/// which roles the server grants and the tools each reaches.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RoleCatalog {
    pub roles: Vec<CatalogRole>,
}

/// One role of a [`RoleCatalog`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CatalogRole {
    pub name: String,
    /// The policy as configured (`@read,annotate`).
    pub policy: String,
    /// The tools the policy allows, by name.
    pub tools: Vec<String>,
}

/// The grants a host has while its variables are unset, each list in its
/// variable's form: [`Roles::from_env_or`] and [`Principals::from_env_or`]
/// read a list instead of a variable that is unset or empty. A variable that
/// is set replaces its list whole; the others keep theirs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Defaults {
    /// `FACTORY_MCP_ROLES`' entries, `NAME=POLICY`.
    pub roles: &'static [&'static str],
    /// `FACTORY_ROLE_ACTIONS`' entries, `NAME=ACTIONS`.
    pub role_actions: &'static [&'static str],
    /// `FACTORY_MCP_PRINCIPALS`' entries, `SUBJECT=ROLE`.
    pub principals: &'static [&'static str],
    /// `FACTORY_MCP_APP_PRINCIPALS`' entries.
    pub app_principals: &'static [&'static str],
}

/// The reference composition's grants: four roles, each granted to the
/// members of a group (`factory-<role>s`), and MCP Apps (with `approve`) for
/// the people in `factory-approvers` who also hold a role. Who holds what is
/// then group membership in the host's identity provider (`authz` on a Neon
/// branch: `luminescent-admin group add`).
pub const REFERENCE: Defaults = Defaults {
    roles: &[
        // A person's role: every tool a model sees.
        "operator=*",
        "planner=@read,create_plan,add_item,update_item,add_edge,annotate,submit",
        "executor=@read,add_item,add_edge,annotate,propose,report_change",
        "reviewer=@read,annotate",
    ],
    role_actions: &[
        "operator=*",
        "planner=read,draft,submit",
        // `report_change` operates the run.
        "executor=read,draft,operate",
        "reviewer=read,draft",
    ],
    principals: &[
        "group:factory-operators=operator",
        "group:factory-planners=planner",
        "group:factory-executors=executor",
        "group:factory-reviewers=reviewer",
    ],
    app_principals: &["group:factory-approvers"],
};

impl Defaults {
    /// The groups the entries name (`group:<name>`), each once, in order: the
    /// groups a host creates so that granting is adding a member.
    pub fn groups(&self) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = Vec::new();
        for spec in self.principals.iter().chain(self.app_principals) {
            let subject = spec.split_once('=').map_or(*spec, |(s, _)| s).trim();
            if let Some(group) = subject.strip_prefix("group:")
                && !out.contains(&group)
            {
                out.push(group);
            }
        }
        out
    }
}

/// `name`'s entries from `vars`, or `default`'s when it is unset or empty.
fn var_or(vars: &impl Fn(&str) -> Option<String>, name: &str, default: &[&str]) -> Vec<String> {
    let set = vars(name).map(|v| split_list(&v)).unwrap_or_default();
    if set.is_empty() {
        default.iter().map(|s| (*s).to_owned()).collect()
    } else {
        set
    }
}

/// The principals' variables, as [`Principals::from_env`] reads them.
pub const PRINCIPALS_ENV: &str = "FACTORY_MCP_PRINCIPALS";
/// The people, or the groups of people, who get the right to MCP Apps.
pub const APP_PRINCIPALS_ENV: &str = "FACTORY_MCP_APP_PRINCIPALS";

/// Who an entry is for: one principal, or every member of a group.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Subject {
    Principal(Principal),
    Group(String),
}

impl fmt::Display for Subject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Principal(p) => p.fmt(f),
            Self::Group(g) => write!(f, "group:{g}"),
        }
    }
}

impl FromStr for Subject {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.split_once(':') {
            Some(("group", name)) => {
                if name.is_empty() || name.contains(['=', ';']) || name.trim() != name {
                    return Err(format!("{s:?} has an invalid name"));
                }
                Ok(Self::Group(name.into()))
            }
            _ => s.parse().map(Self::Principal).map_err(|_| {
                format!("expected user:<id>, service-account:<name> or group:<name>, got {s:?}")
            }),
        }
    }
}

/// What each principal may do: `SUBJECT=ROLE` or `SUBJECT=ROLE:POLICY`
/// entries.
///
/// - `SUBJECT` is `user:<id>`, `service-account:<name>`, or `group:<name>`
///   for every member of the group, directly or through other groups.
/// - `ROLE` names one of the [`Roles`]; or, with `:POLICY`, labels a policy
///   given inline (a name the roles define can't be redefined that way).
/// - The actor writes are attributed to is always the principal itself, never
///   the group.
///
/// A principal's own entry comes first; without one, its groups' entries
/// decide, and they must agree on the grant. A principal with neither may do
/// nothing (a 403).
///
/// The app principals are people who also get [`Grant::apps`] (and
/// `approve`), on top of the grant they hold otherwise:
///
/// - `user:<id>` needs an entry of its own;
/// - `group:<name>` gives it to the people among the group's members (directly
///   or through other groups) who hold a grant some other way. Membership
///   alone grants nothing.
///
/// A service account never gets them: one can't be an app principal, and
/// one in an app group gets nothing from it, so no agent can approve its own
/// work.
#[derive(Debug, Clone, Default)]
pub struct Principals {
    grants: HashMap<Principal, Grant>,
    groups: HashMap<String, Grant>,
    app_groups: HashSet<String>,
    roles: Roles,
}

impl Principals {
    /// The map of a configuration without named roles: `principals` are
    /// `SUBJECT=ROLE:POLICY`, `app_principals` are `user:<id>` or
    /// `group:<name>`.
    pub fn from_config(principals: &[String], app_principals: &[String]) -> Result<Self, String> {
        Self::with_roles(Roles::default(), principals, app_principals)
    }

    /// The map of a configuration whose entries may name `roles`.
    pub fn with_roles(
        roles: Roles,
        principals: &[String],
        app_principals: &[String],
    ) -> Result<Self, String> {
        let mut grants = HashMap::new();
        let mut groups = HashMap::new();
        let mut app_groups = HashSet::new();
        for spec in principals {
            let (subject, rest) = spec
                .split_once('=')
                .ok_or_else(|| format!("{spec:?} wants SUBJECT=ROLE, got no `=`"))?;
            let subject: Subject = subject.trim().parse()?;
            let (role, policy) = match rest.split_once(':') {
                Some((role, policy)) => {
                    if roles.get(role).is_some() {
                        return Err(format!(
                            "{subject} redefines role {role}, which {ROLES_ENV} defines: \
                             name it without a policy"
                        ));
                    }
                    let policy: ToolPolicy = policy
                        .parse()
                        .map_err(|e| format!("{subject}'s policy: {e}"))?;
                    (role, policy)
                }
                None => {
                    let role = rest.trim();
                    let policy = match roles.get(role) {
                        Some(policy) => policy.clone(),
                        // A role with actions alone: factory.v1, no tools.
                        None if roles.actions.contains_key(role) => ToolPolicy::default(),
                        None => {
                            return Err(format!(
                                "{subject} names role {role:?}, which {ROLES_ENV} doesn't define \
                                 and {ROLE_ACTIONS_ENV} gives no actions (or give ROLE:POLICY)"
                            ));
                        }
                    };
                    (role, policy)
                }
            };
            let actions = roles.actions(role);
            // Agents never approve: a service account's own entry can't
            // name a role that may (its groups' are stripped in `resolve`).
            if let Subject::Principal(p) = &subject
                && p.kind == PrincipalKind::ServiceAccount
                && actions.contains(Action::Approve)
            {
                return Err(format!(
                    "{subject} has role {role}, which may approve: a service account never can"
                ));
            }
            if !valid_role(role) {
                return Err(format!("{subject} has an invalid role {role:?}"));
            }
            let twice = match &subject {
                Subject::Principal(p) => grants
                    .insert(
                        p.clone(),
                        Grant::new(p.to_string(), policy)
                            .role(role)
                            .actions(actions),
                    )
                    .is_some(),
                // The actor is filled in with the member's own name.
                Subject::Group(g) => groups
                    .insert(
                        g.clone(),
                        Grant::new("", policy).role(role).actions(actions),
                    )
                    .is_some(),
            };
            if twice {
                return Err(format!("{subject} has two entries"));
            }
        }
        for spec in app_principals {
            let principal = match spec.trim().parse()? {
                Subject::Group(group) => {
                    app_groups.insert(group);
                    continue;
                }
                Subject::Principal(principal) => principal,
            };
            if principal.kind != PrincipalKind::User {
                return Err(format!(
                    "{principal} can't get MCP Apps: only people (user:<id>) can"
                ));
            }
            let Some(grant) = grants.get_mut(&principal) else {
                return Err(format!(
                    "{principal} is an app principal without an entry of its own"
                ));
            };
            // A person who approves in plan review approves on factory.v1 too.
            grant.apps = true;
            grant.actions = grant.actions.with(Action::Approve);
        }
        Ok(Self {
            grants,
            groups,
            app_groups,
            roles,
        })
    }

    /// [`with_roles`](Self::with_roles) over `FACTORY_MCP_ROLES`,
    /// `FACTORY_MCP_PRINCIPALS` and `FACTORY_MCP_APP_PRINCIPALS`,
    /// `;`-separated. Unset is empty: every caller is refused.
    pub fn from_env() -> Result<Self, String> {
        Self::with_roles(
            Roles::from_env()?,
            &env_list(PRINCIPALS_ENV),
            &env_list(APP_PRINCIPALS_ENV),
        )
        .map_err(|e| format!("{PRINCIPALS_ENV}/{APP_PRINCIPALS_ENV}: {e}"))
    }

    /// [`from_env`](Self::from_env), each variable that is unset (or empty)
    /// read as `defaults`' list instead ([`Roles::from_env_or`] for the
    /// roles).
    pub fn from_env_or(defaults: &Defaults) -> Result<Self, String> {
        Self::from_vars_or(|name| std::env::var(name).ok(), defaults)
    }

    /// [`from_env_or`](Self::from_env_or) over `vars` instead of the
    /// environment.
    pub fn from_vars_or(
        vars: impl Fn(&str) -> Option<String>,
        defaults: &Defaults,
    ) -> Result<Self, String> {
        Self::with_roles(
            Roles::from_vars_or(&vars, defaults)?,
            &var_or(&vars, PRINCIPALS_ENV, defaults.principals),
            &var_or(&vars, APP_PRINCIPALS_ENV, defaults.app_principals),
        )
        .map_err(|e| format!("{PRINCIPALS_ENV}/{APP_PRINCIPALS_ENV}: {e}"))
    }

    /// `principal`'s grant, if it has an entry of its own. Only a person's
    /// carries [`Grant::apps`].
    pub fn lookup(&self, principal: &Principal) -> Option<Grant> {
        let mut grant = self.grants.get(principal)?.clone();
        grant.apps &= principal.kind == PrincipalKind::User;
        Some(never_approves(principal, grant))
    }

    /// The caller's grant: its own entry, or else its groups'. Groups whose
    /// entries disagree grant nothing, as no entry does: membership alone
    /// mustn't decide between two roles. A person in an app group then also
    /// gets [`Grant::apps`] and `approve`.
    pub fn resolve(&self, identity: &Identity) -> Option<Grant> {
        let mut grant = self.base_grant(identity)?;
        grant.entity.clone_from(&identity.entity);
        if identity.principal.kind == PrincipalKind::User
            && identity.groups.iter().any(|g| self.app_groups.contains(g))
        {
            grant.apps = true;
            grant.actions = grant.actions.with(Action::Approve);
        }
        Some(never_approves(&identity.principal, grant))
    }

    /// The caller's grant before the app groups: its own entry's, or its
    /// groups'.
    fn base_grant(&self, identity: &Identity) -> Option<Grant> {
        if let Some(grant) = self.lookup(&identity.principal) {
            return Some(grant);
        }
        let mut found: Option<&Grant> = None;
        for group in &identity.groups {
            let Some(grant) = self.groups.get(group) else {
                continue;
            };
            match found {
                Some(seen) if seen != grant => {
                    tracing::warn!(
                        principal = %identity.principal,
                        "the principal's groups map to different grants; refusing"
                    );
                    return None;
                }
                _ => found = Some(grant),
            }
        }
        let mut grant = found?.clone();
        grant.actor = identity.principal.to_string();
        Some(grant)
    }

    /// Whether any entry is a group's (an app group's too), so a caller's
    /// groups are worth asking for.
    pub fn has_groups(&self) -> bool {
        !self.groups.is_empty() || !self.app_groups.is_empty()
    }

    /// The named roles the entries may refer to.
    pub fn roles(&self) -> &Roles {
        &self.roles
    }

    /// The number of entries, principals' and groups'.
    pub fn len(&self) -> usize {
        self.grants.len() + self.groups.len()
    }

    pub fn is_empty(&self) -> bool {
        self.grants.is_empty() && self.groups.is_empty()
    }
}

/// A service account's grant without `approve`, whatever gave it: agents
/// never approve (a group a service account is in may hold it for its people).
fn never_approves(principal: &Principal, mut grant: Grant) -> Grant {
    if principal.kind != PrincipalKind::User {
        grant.actions = grant.actions.without(Action::Approve);
        grant.apps = false;
    }
    grant
}

/// An [`Authenticate`] and the [`Principals`] map behind it: an
/// authenticated caller without an entry is a 403.
pub struct PrincipalAuth<A> {
    pub authn: A,
    pub principals: Principals,
}

impl<A> PrincipalAuth<A> {
    pub fn new(authn: A, principals: Principals) -> Self {
        Self { authn, principals }
    }
}

#[async_trait]
impl<A: Authenticate> CallerAuth for PrincipalAuth<A> {
    async fn grant(&self, req: &Parts) -> Result<Grant, Rejection> {
        let identity = self
            .authn
            .identity(req, self.principals.has_groups())
            .await?;
        self.principals.resolve(&identity).ok_or_else(|| {
            tracing::debug!(principal = %identity.principal, "no grant for the principal");
            Rejection::forbidden("the caller has no grant on this server")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{AnyOf, Tokens};
    use axum::http::{Request, StatusCode, header};

    fn own(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    fn cfg(principals: &[&str], apps: &[&str]) -> Result<Principals, String> {
        Principals::from_config(&own(principals), &own(apps))
    }

    #[test]
    fn principals_print_and_parse() {
        let sa: Principal = "service-account:planner".parse().unwrap();
        assert_eq!(sa, Principal::service_account("planner"));
        assert_eq!(sa.to_string(), "service-account:planner");
        let user: Principal = "user:5e1f".parse().unwrap();
        assert_eq!(user.kind, PrincipalKind::User);
        for bad in ["planner", "group:x", "user:", "service-account: x", ":x"] {
            assert!(bad.parse::<Principal>().is_err(), "{bad}");
        }
    }

    #[test]
    fn entries_grant_their_role_and_policy_to_the_principal() {
        let set = cfg(
            &[
                "service-account:planner=planner:@read,add_item",
                "user:u1=operator:*",
            ],
            &[],
        )
        .unwrap();
        assert_eq!(set.len(), 2);
        let planner = set.lookup(&Principal::service_account("planner")).unwrap();
        assert_eq!(planner.actor, "service-account:planner");
        assert_eq!(planner.role, "planner");
        assert_eq!(planner.policy.to_string(), "@read,add_item");
        assert!(!planner.apps);
        assert!(set.lookup(&Principal::service_account("other")).is_none());
        // The kind is part of the name.
        assert!(set.lookup(&Principal::user("planner")).is_none());
        assert!(!set.lookup(&Principal::user("u1")).unwrap().apps);
    }

    #[test]
    fn bad_entries_are_config_errors() {
        assert!(
            cfg(&["service-account:p"], &[])
                .unwrap_err()
                .contains("`=`")
        );
        // Without `:`, the entry names a role, which must be defined.
        assert!(
            cfg(&["service-account:p=@read"], &[])
                .unwrap_err()
                .contains("doesn't define")
        );
        assert!(
            cfg(&["service-account:p=a b:@read"], &[])
                .unwrap_err()
                .contains("role")
        );
        assert!(cfg(&["service-account:p=:@read"], &[]).is_err());
        assert!(cfg(&["service-account:p=r:@nope"], &[]).is_err());
        assert!(cfg(&["group:=r:*"], &[]).is_err());
        assert!(cfg(&["team:g=r:*"], &[]).is_err());
        let twice = cfg(&["user:u=a:*", "user:u=b:@read"], &[]).unwrap_err();
        assert!(twice.contains("two entries"), "{twice}");
    }

    #[test]
    fn only_people_with_an_entry_get_apps() {
        let set = cfg(&["user:u1=operator:*", "user:u2=operator:*"], &["user:u1"]).unwrap();
        assert!(set.lookup(&Principal::user("u1")).unwrap().apps);
        assert!(!set.lookup(&Principal::user("u2")).unwrap().apps);

        let sa = cfg(&["service-account:p=planner:*"], &["service-account:p"]).unwrap_err();
        assert!(sa.contains("only people"), "{sa}");
        let missing = cfg(&["user:u1=operator:*"], &["user:u3"]).unwrap_err();
        assert!(missing.contains("without an entry"), "{missing}");
    }

    const ROLES: &[&str] = &[
        "planner=@read,add_item,add_edge,annotate,submit",
        "executor=@read,add_item,add_edge,annotate,propose,report_change",
        "reviewer=@read,annotate",
    ];

    fn roles() -> Roles {
        Roles::from_config(&own(ROLES)).unwrap()
    }

    fn identity(principal: &str, groups: &[&str]) -> Identity {
        Identity {
            principal: principal.parse().unwrap(),
            groups: own(groups),
            entity: None,
        }
    }

    #[test]
    fn roles_parse_and_refuse_bad_entries() {
        assert_eq!(roles().len(), 3);
        for (bad, needle) in [
            ("planner", "`=`"),
            ("a b=*", "invalid role name"),
            ("p=@nope", "policy"),
        ] {
            let err = Roles::from_config(&own(&[bad])).unwrap_err();
            assert!(err.contains(needle), "{bad}: {err}");
        }
        let twice = Roles::from_config(&own(&["p=*", "p=@read"])).unwrap_err();
        assert!(twice.contains("twice"), "{twice}");
    }

    #[test]
    fn entries_name_roles_and_cant_redefine_them() {
        let set = Principals::with_roles(
            roles(),
            &own(&[
                "service-account:factory-planner-e1=planner",
                "user:u1=operator:*",
            ]),
            &[],
        )
        .unwrap();
        let planner = set
            .lookup(&Principal::service_account("factory-planner-e1"))
            .unwrap();
        assert_eq!(planner.role, "planner");
        assert_eq!(
            planner.policy.to_string(),
            "@read,add_item,add_edge,annotate,submit"
        );
        let redefine = Principals::with_roles(roles(), &own(&["service-account:p=planner:*"]), &[])
            .unwrap_err();
        assert!(redefine.contains("redefines role planner"), "{redefine}");
        let unknown =
            Principals::with_roles(roles(), &own(&["service-account:p=admin"]), &[]).unwrap_err();
        assert!(unknown.contains("doesn't define"), "{unknown}");
    }

    #[test]
    fn groups_grant_their_members_as_themselves() {
        let set = Principals::with_roles(
            roles(),
            &own(&[
                "group:factory-planners=planner",
                "group:factory-reviewers=reviewer",
                "group:planners-too=planner",
                "service-account:special=reviewer",
            ]),
            &[],
        )
        .unwrap();
        assert!(set.has_groups());
        let member = set
            .resolve(&identity(
                "service-account:factory-planner-e1",
                &["factory-planners", "unmapped"],
            ))
            .unwrap();
        assert_eq!(
            (member.actor.as_str(), member.role.as_str()),
            ("service-account:factory-planner-e1", "planner")
        );
        // Two groups with the same grant agree.
        let both = identity("service-account:x", &["factory-planners", "planners-too"]);
        assert_eq!(set.resolve(&both).unwrap().role, "planner");
        // Groups that disagree grant nothing.
        let torn = identity(
            "service-account:x",
            &["factory-planners", "factory-reviewers"],
        );
        assert!(set.resolve(&torn).is_none());
        // A principal's own entry comes first.
        let own_entry = identity("service-account:special", &["factory-planners"]);
        assert_eq!(set.resolve(&own_entry).unwrap().role, "reviewer");
        assert!(set.resolve(&identity("service-account:x", &[])).is_none());
    }

    #[test]
    fn roles_carry_actions_and_service_accounts_never_approve() {
        let roles = roles()
            .with_actions(&own(&["operator=*", "planner=read,draft,submit"]))
            .unwrap();
        assert_eq!(roles.actions("operator"), ActionSet::all());
        assert_eq!(roles.actions("reviewer"), ActionSet::agent());
        let set = Principals::with_roles(
            roles.clone(),
            &own(&[
                "user:u1=operator",
                "group:operators=operator",
                "service-account:factory-planner-e1=planner",
            ]),
            &[],
        )
        .unwrap();
        // A role with actions alone needs no tool policy.
        let person = set.lookup(&"user:u1".parse().unwrap()).unwrap();
        assert_eq!(person.actions, ActionSet::all());
        assert!(person.policy.allow.is_empty());
        let planner = set
            .lookup(&Principal::service_account("factory-planner-e1"))
            .unwrap();
        assert!(planner.actions.contains(Action::Submit));
        assert!(!planner.actions.contains(Action::Approve));
        // A service account in a group that may approve gets the rest.
        let member = set
            .resolve(&identity("service-account:bot", &["operators"]))
            .unwrap();
        assert!(!member.actions.contains(Action::Approve));
        assert!(member.actions.contains(Action::Administer));
        assert!(
            set.resolve(&identity("user:u2", &["operators"]))
                .unwrap()
                .actions
                .contains(Action::Approve)
        );
        // Its own entry can't name a role that approves.
        let refused = Principals::with_roles(roles, &own(&["service-account:bot=operator"]), &[])
            .unwrap_err();
        assert!(refused.contains("never can"), "{refused}");
        let bad = Roles::default()
            .with_actions(&own(&["p=read,merge"]))
            .unwrap_err();
        assert!(bad.contains("unknown action"), "{bad}");
    }

    #[test]
    fn app_principals_may_approve() {
        let set = Principals::with_roles(roles(), &own(&["user:u1=reviewer"]), &own(&["user:u1"]))
            .unwrap();
        let grant = set.lookup(&"user:u1".parse().unwrap()).unwrap();
        assert!(grant.apps && grant.actions.contains(Action::Approve));
    }

    #[test]
    fn apps_come_only_from_a_persons_own_entry() {
        let set = Principals::with_roles(
            Roles::default(),
            &own(&["group:operators=operator:*", "user:u1=operator:*"]),
            &own(&["user:u1"]),
        )
        .unwrap();
        assert!(
            !set.resolve(&identity("user:u2", &["operators"]))
                .unwrap()
                .apps
        );
        assert!(
            set.resolve(&identity("user:u1", &["operators"]))
                .unwrap()
                .apps
        );
    }

    #[test]
    fn app_groups_add_apps_to_the_people_with_a_grant() {
        let set = Principals::with_roles(
            Roles::default(),
            &own(&["group:operators=operator:*"]),
            &own(&["group:approvers"]),
        )
        .unwrap();
        assert!(set.has_groups());
        let approver = set
            .resolve(&identity("user:u1", &["operators", "approvers"]))
            .unwrap();
        assert!(approver.apps && approver.actions.contains(Action::Approve));
        assert_eq!(approver.actor, "user:u1");
        // Membership alone grants nothing.
        assert!(set.resolve(&identity("user:u2", &["approvers"])).is_none());
        // Nor does it give a service account anything.
        let agent = set
            .resolve(&identity(
                "service-account:bot",
                &["operators", "approvers"],
            ))
            .unwrap();
        assert!(!agent.apps && !agent.actions.contains(Action::Approve));
        // Only app groups do: the operators' own grant has no apps.
        let operator = set.resolve(&identity("user:u3", &["operators"])).unwrap();
        assert!(!operator.apps);
        // App groups alone are worth asking groups for.
        let only_apps = Principals::with_roles(
            Roles::default(),
            &own(&["user:u1=operator:*"]),
            &own(&["group:approvers"]),
        )
        .unwrap();
        assert!(only_apps.has_groups());
        assert!(
            only_apps
                .resolve(&identity("user:u1", &["approvers"]))
                .unwrap()
                .apps
        );
        assert!(cfg(&[], &["group:"]).is_err());
    }

    fn vars(set: &[(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        let set: HashMap<&str, &str> = set.iter().copied().collect();
        move |name| set.get(name).map(|v| (*v).to_owned())
    }

    #[test]
    fn the_reference_grants_load_and_name_their_groups() {
        let set = Principals::from_vars_or(vars(&[]), &REFERENCE).unwrap();
        assert_eq!(set.roles().len(), 4);
        assert_eq!(
            REFERENCE.groups(),
            [
                "factory-operators",
                "factory-planners",
                "factory-executors",
                "factory-reviewers",
                "factory-approvers",
            ]
        );
        let all = |a: &[Action]| a.iter().fold(ActionSet::default(), |s, a| s.with(*a));
        for (group, role, actions) in [
            ("factory-operators", "operator", ActionSet::all()),
            (
                "factory-planners",
                "planner",
                all(&[Action::Read, Action::Draft, Action::Submit]),
            ),
            (
                "factory-executors",
                "executor",
                all(&[Action::Read, Action::Draft, Action::Operate]),
            ),
            (
                "factory-reviewers",
                "reviewer",
                all(&[Action::Read, Action::Draft]),
            ),
        ] {
            let person = set.resolve(&identity("user:u1", &[group])).unwrap();
            assert_eq!(person.role, role, "{group}");
            assert_eq!(person.actions, actions, "{group}");
            assert!(!person.apps, "{group}");
            let agent = set
                .resolve(&identity("service-account:a", &[group]))
                .unwrap();
            assert_eq!(agent.role, role, "{group}");
            assert_eq!(agent.actions, actions.without(Action::Approve), "{group}");
        }
        // An approver who operates gets the apps; one in no group nothing.
        let approver = set
            .resolve(&identity(
                "user:u1",
                &["factory-operators", "factory-approvers"],
            ))
            .unwrap();
        assert!(approver.apps && approver.actions.contains(Action::Approve));
        let planner_approver = set
            .resolve(&identity(
                "user:u1",
                &["factory-planners", "factory-approvers"],
            ))
            .unwrap();
        assert!(planner_approver.apps && planner_approver.actions.contains(Action::Approve));
        assert!(
            set.resolve(&identity("user:u2", &["factory-approvers"]))
                .is_none()
        );
        assert!(set.resolve(&identity("user:u2", &[])).is_none());
        assert!(
            set.resolve(&identity("service-account:s", &["unmapped"]))
                .is_none()
        );
        let agent = set
            .resolve(&identity(
                "service-account:a",
                &["factory-planners", "factory-approvers"],
            ))
            .unwrap();
        assert!(!agent.apps && !agent.actions.contains(Action::Approve));
    }

    #[test]
    fn the_reference_roles_reach_the_tools_their_agents_use() {
        let catalog = Roles::from_vars_or(vars(&[]), &REFERENCE)
            .unwrap()
            .catalog(&crate::tools::builtin());
        let tools_of = |name: &str| -> Vec<String> {
            let mut t = catalog
                .roles
                .iter()
                .find(|r| r.name == name)
                .unwrap_or_else(|| panic!("no role {name}"))
                .tools
                .clone();
            t.sort();
            t
        };
        let read = [
            "plan_read",
            "item_read",
            "ready",
            "list_repos",
            "list_profiles",
            "open_plan_review",
        ];
        let expect = |extra: &[&str]| {
            let mut t: Vec<String> = read.iter().chain(extra).map(|s| (*s).to_owned()).collect();
            t.sort();
            t
        };
        assert_eq!(
            tools_of("planner"),
            expect(&[
                "create_plan",
                "add_item",
                "update_item",
                "add_edge",
                "annotate",
                "submit"
            ])
        );
        assert_eq!(
            tools_of("executor"),
            expect(&[
                "add_item",
                "add_edge",
                "annotate",
                "propose",
                "report_change"
            ])
        );
        assert_eq!(tools_of("reviewer"), expect(&["annotate"]));
        // The operator reaches every tool a model sees, never an app-only one.
        let mut every: Vec<String> = crate::tools::builtin()
            .into_iter()
            .filter(|t| t.visibility != Visibility::App)
            .map(|t| t.name)
            .collect();
        every.sort();
        assert_eq!(tools_of("operator"), every);
        // Each role's tools need only actions the role holds.
        let roles = Roles::from_vars_or(vars(&[]), &REFERENCE).unwrap();
        for role in &catalog.roles {
            for tool in crate::tools::builtin()
                .iter()
                .filter(|t| role.tools.contains(&t.name))
            {
                assert!(
                    roles.actions(&role.name).contains(tool.action),
                    "{} reaches {} without its action",
                    role.name,
                    tool.name
                );
            }
        }
    }

    #[test]
    fn a_variable_replaces_its_default_whole() {
        let set = Principals::from_vars_or(
            vars(&[
                (ROLES_ENV, "operator=*;planner=@read"),
                (PRINCIPALS_ENV, "group:ops=operator;user:u9=planner"),
                // Empty is unset: the default stays.
                (APP_PRINCIPALS_ENV, " ; "),
            ]),
            &REFERENCE,
        )
        .unwrap();
        assert_eq!(set.roles().len(), 2);
        assert_eq!(set.roles().get("planner").unwrap().to_string(), "@read");
        // The default's actions still apply to the roles it names.
        assert_eq!(set.roles().actions("operator"), ActionSet::all());
        assert!(
            set.resolve(&identity("user:u1", &["factory-operators"]))
                .is_none()
        );
        let ops = set.resolve(&identity("user:u1", &["ops"])).unwrap();
        assert_eq!(ops.role, "operator");
        assert!(
            set.resolve(&identity("user:u1", &["ops", "factory-approvers"]))
                .unwrap()
                .apps
        );
        assert_eq!(set.lookup(&Principal::user("u9")).unwrap().role, "planner");
        // A principals override naming a role the defaults lack is a config error.
        let err = Principals::from_vars_or(vars(&[(PRINCIPALS_ENV, "group:x=admin")]), &REFERENCE)
            .unwrap_err();
        assert!(err.contains("doesn't define"), "{err}");
    }

    #[test]
    fn the_catalog_lists_each_roles_tools_and_no_app_tools() {
        let mut tools = crate::tools::builtin();
        tools.push(
            ToolSpec::new(
                "approve_plan",
                "",
                serde_json::json!({"type": "object"}),
                Nop,
            )
            .app_only(),
        );
        let catalog = roles().catalog(&tools);
        let names: Vec<_> = catalog.roles.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["executor", "planner", "reviewer"]);
        // `@read` as the server enforces it: every read-only tool a model sees,
        // the plan review's opener included (it approves nothing).
        let read = [
            "plan_read",
            "item_read",
            "ready",
            "list_repos",
            "list_profiles",
            "open_plan_review",
        ];
        let tools_of = |name: &str| {
            let mut t = catalog
                .roles
                .iter()
                .find(|r| r.name == name)
                .unwrap()
                .tools
                .clone();
            t.sort();
            t
        };
        let expect = |extra: &[&str]| {
            let mut t: Vec<String> = read.iter().chain(extra).map(|s| (*s).to_owned()).collect();
            t.sort();
            t
        };
        assert_eq!(
            tools_of("planner"),
            expect(&["add_item", "add_edge", "annotate", "submit"])
        );
        assert_eq!(
            tools_of("executor"),
            expect(&[
                "add_item",
                "add_edge",
                "annotate",
                "propose",
                "report_change"
            ])
        );
        assert_eq!(tools_of("reviewer"), expect(&["annotate"]));
        let star = Roles::from_config(&own(&["all=*"]))
            .unwrap()
            .catalog(&tools);
        assert!(!star.roles[0].tools.iter().any(|t| t == "approve_plan"));
        let json = serde_json::to_value(&catalog).unwrap();
        assert_eq!(
            json["roles"][1]["policy"],
            "@read,add_item,add_edge,annotate,submit"
        );
    }

    struct Nop;

    #[async_trait]
    impl factory_core::tool::ToolHandler for Nop {
        async fn call(
            &self,
            _: factory_core::tool::ToolCall<'_>,
        ) -> factory_core::Result<factory_core::tool::ToolOutput> {
            Ok(factory_core::tool::ToolOutput::default())
        }
    }

    /// Authenticates the bearer `sa:<name>` or `user:<id>`, refuses the rest;
    /// `sa:<name>` is in the groups `in-<name>`, when asked.
    struct Fake;

    #[async_trait]
    impl Authenticate for Fake {
        async fn principal(&self, req: &Parts) -> Result<Principal, Rejection> {
            match crate::auth::bearer(&req.headers) {
                Some(t) if t.starts_with("sa:") => Ok(Principal::service_account(&t[3..])),
                Some(t) if t.starts_with("user:") => Ok(Principal::user(&t[5..])),
                _ => Err(Rejection::unauthorized("no")),
            }
        }

        async fn identity(&self, req: &Parts, groups: bool) -> Result<Identity, Rejection> {
            let principal = self.principal(req).await?;
            let groups = match (&principal.kind, groups) {
                (PrincipalKind::ServiceAccount, true) => vec![format!("in-{}", principal.name)],
                _ => Vec::new(),
            };
            Ok(Identity {
                principal,
                groups,
                entity: None,
            })
        }
    }

    #[tokio::test]
    async fn principal_auth_asks_for_groups_and_maps_members() {
        let auth = PrincipalAuth::new(Fake, cfg(&["group:in-agent=planner:@read"], &[]).unwrap());
        let grant = auth.grant(&parts("sa:agent")).await.unwrap();
        assert_eq!(
            (grant.actor.as_str(), grant.role.as_str()),
            ("service-account:agent", "planner")
        );
        let other = auth.grant(&parts("sa:other")).await.unwrap_err();
        assert_eq!(other.status(), StatusCode::FORBIDDEN);
    }

    fn parts(bearer: &str) -> Parts {
        Request::builder()
            .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
            .body(())
            .unwrap()
            .into_parts()
            .0
    }

    #[tokio::test]
    async fn principal_auth_maps_or_refuses() {
        let auth = PrincipalAuth::new(
            Fake,
            cfg(
                &["service-account:p=planner:@read", "user:u=operator:*"],
                &["user:u"],
            )
            .unwrap(),
        );
        let grant = auth.grant(&parts("sa:p")).await.unwrap();
        assert_eq!(
            (grant.actor.as_str(), grant.apps),
            ("service-account:p", false)
        );
        assert!(auth.grant(&parts("user:u")).await.unwrap().apps);
        let unknown = auth.grant(&parts("sa:stranger")).await.unwrap_err();
        assert_eq!(unknown.status(), StatusCode::FORBIDDEN);
        let invalid = auth.grant(&parts("garbage")).await.unwrap_err();
        assert_eq!(invalid.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn static_tokens_go_first_and_the_rest_falls_through() {
        let tokens = Tokens::from_config(&[], &own(&["wg_desk=*"])).unwrap();
        let auth = AnyOf {
            tokens,
            rest: PrincipalAuth::new(
                Fake,
                cfg(&["service-account:p=planner:@read"], &[]).unwrap(),
            ),
        };
        let desk = auth.grant(&parts("wg_desk")).await.unwrap();
        assert!(desk.apps && desk.role == "app");
        assert_eq!(auth.grant(&parts("sa:p")).await.unwrap().role, "planner");
        let unknown = auth.grant(&parts("wg_nope")).await.unwrap_err();
        assert_eq!(unknown.status(), StatusCode::UNAUTHORIZED);
    }
}
