//! Asking a policy decision point (PDP) what a caller may do.
//!
//! [`factory_core::authz::authorize`] decides from the caller's
//! [`ActionSet`](factory_core::authz::ActionSet), the grant map's. Where the
//! host has a PDP, the server asks it instead ([`Decide`]): the principal is
//! the caller's `Lakehouse::User` or `Lakehouse::ServiceAccount`, the action
//! one of factory-core's `Factory::Action`s, and the resource the plan the
//! call names (`Factory::Plan::"<root>"`, with the factory as its parent and
//! the plan's `drafters`), or the factory itself
//! (`Factory::Factory::"factory"`). Its answer goes through
//! [`factory_core::authz::decide`], so log mode still only logs.
//!
//! The grant map stays the fallback: a caller the PDP doesn't know (a token's
//! grant, with no [`EntityRef`]) and a host without a PDP (factory-server on
//! its own) are decided by the action set. The tool lists (`GET /roles`, what
//! a client sees) are the grant map's either way.
//!
//! With the `olai-auth` feature, [`PdpDecider`] asks olai-auth's PDP wire API
//! (`POST /v1/authorize`) over HTTP, as the hosted `workgraph` function asks
//! the branch's `authz` function.

use async_trait::async_trait;
use factory_core::authz::Action;

/// The principal entity types of the host's `Lakehouse` namespace.
pub const USER: &str = "Lakehouse::User";
pub const SERVICE_ACCOUNT: &str = "Lakehouse::ServiceAccount";

/// A Cedar entity: its fully qualified type and its id.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EntityRef {
    pub entity_type: String,
    pub id: String,
}

impl EntityRef {
    /// A Neon Auth user, by its id.
    pub fn user(id: impl Into<String>) -> Self {
        Self {
            entity_type: USER.into(),
            id: id.into(),
        }
    }

    /// An `authz` service account, by its id (not its name).
    pub fn service_account(id: impl Into<String>) -> Self {
        Self {
            entity_type: SERVICE_ACCOUNT.into(),
            id: id.into(),
        }
    }
}

/// One question for the PDP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask<'a> {
    pub principal: &'a EntityRef,
    pub action: Action,
    /// The plan's root, when the call names one.
    pub plan: Option<&'a str>,
    /// The ids of the people who wrote the plan's revisions, for the
    /// four-eyes rule: loaded only for `approve` with it on.
    pub drafters: &'a [String],
    /// Ask for the four-eyes rule (`context.four_eyes`).
    pub four_eyes: bool,
}

/// A policy decision point: whether the [`Ask`] is allowed. An error is a
/// deny (the caller fails closed).
#[async_trait]
pub trait Decide: Send + Sync + 'static {
    async fn decide(&self, ask: &Ask<'_>) -> Result<bool, String>;
}

/// The ids of the people among the `actors` of a plan's revisions
/// (`user:<id>`), each once, in order. Service accounts never approve, so
/// they are left out.
pub fn drafters<'a>(actors: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for actor in actors {
        if let Some(id) = actor.strip_prefix("user:")
            && !id.is_empty()
            && !out.iter().any(|d| d == id)
        {
            out.push(id.to_owned());
        }
    }
    out
}

#[cfg(feature = "olai-auth")]
pub use pdp::PdpDecider;

#[cfg(feature = "olai-auth")]
mod pdp {
    use async_trait::async_trait;
    use factory_core::authz::NAMESPACE;
    use olai_auth::{AuthorizeRequest, Authorizer, EntityRef as Ref, HttpAuthorizer};
    use serde_json::{Map, Value, json};

    use super::{Ask, Decide, USER};

    /// The id of the factory's own entity, the resource of a call that names
    /// no plan.
    const FACTORY_ID: &str = "factory";

    /// olai-auth's PDP wire API at a base URL, with the caller's secret.
    #[derive(Debug)]
    pub struct PdpDecider {
        inner: HttpAuthorizer,
    }

    impl PdpDecider {
        /// The PDP at `base_url` (`AUTHZ_URL`), authenticating with `secret`
        /// (`AUTHZ_TOKEN_WORKGRAPH`).
        pub fn new(base_url: impl AsRef<str>, secret: impl AsRef<str>) -> Self {
            Self {
                inner: HttpAuthorizer::new(base_url, secret),
            }
        }
    }

    #[async_trait]
    impl Decide for PdpDecider {
        async fn decide(&self, ask: &Ask<'_>) -> Result<bool, String> {
            let answer = self.inner.authorize(&request(ask)).await;
            if !answer.errors.is_empty() {
                return Err(answer.errors.join("; "));
            }
            Ok(answer.is_allowed())
        }
    }

    /// The wire request for `ask`: the plan (or the factory) and its parent as
    /// entities, since the PDP has no access to the work graph.
    pub(super) fn request(ask: &Ask<'_>) -> AuthorizeRequest {
        let factory = Ref::new(format!("{NAMESPACE}::Factory"), FACTORY_ID);
        let mut entities = vec![json!({ "uid": factory, "attrs": {}, "parents": [] })];
        let resource = match ask.plan {
            Some(root) => {
                let plan = Ref::new(format!("{NAMESPACE}::Plan"), root);
                let drafters: Vec<Value> = ask
                    .drafters
                    .iter()
                    .map(|id| json!({ "__entity": Ref::new(USER, id.as_str()) }))
                    .collect();
                entities.insert(
                    0,
                    json!({ "uid": plan, "attrs": { "drafters": drafters }, "parents": [factory] }),
                );
                plan
            }
            None => factory,
        };
        let mut context = Map::new();
        if ask.four_eyes {
            context.insert("four_eyes".into(), Value::Bool(true));
        }
        AuthorizeRequest {
            principal: Ref::new(
                ask.principal.entity_type.as_str(),
                ask.principal.id.as_str(),
            ),
            action: Ref::new(format!("{NAMESPACE}::Action"), ask.action.cedar_id()),
            resource,
            context,
            entities,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drafters_are_the_people_each_once() {
        assert_eq!(
            drafters([
                "user:a",
                "service-account:planner",
                "user:b",
                "user:a",
                "user:",
                "operator",
            ]),
            ["a", "b"]
        );
    }

    #[cfg(feature = "olai-auth")]
    #[test]
    fn the_request_carries_the_plan_its_drafters_and_four_eyes() {
        let principal = EntityRef::user("u1");
        let drafters = vec!["u2".to_owned()];
        let ask = Ask {
            principal: &principal,
            action: Action::Approve,
            plan: Some("plan-1"),
            drafters: &drafters,
            four_eyes: true,
        };
        let request = serde_json::to_value(pdp::request(&ask)).unwrap();
        assert_eq!(
            request,
            serde_json::json!({
                "principal": { "type": "Lakehouse::User", "id": "u1" },
                "action": { "type": "Factory::Action", "id": "approve" },
                "resource": { "type": "Factory::Plan", "id": "plan-1" },
                "context": { "four_eyes": true },
                "entities": [
                    {
                        "uid": { "type": "Factory::Plan", "id": "plan-1" },
                        "attrs": { "drafters": [{ "__entity": { "type": "Lakehouse::User", "id": "u2" } }] },
                        "parents": [{ "type": "Factory::Factory", "id": "factory" }],
                    },
                    { "uid": { "type": "Factory::Factory", "id": "factory" }, "attrs": {}, "parents": [] },
                ],
            })
        );

        let sa = EntityRef::service_account("b1");
        let read = Ask {
            principal: &sa,
            action: Action::Read,
            plan: None,
            drafters: &[],
            four_eyes: false,
        };
        let request = serde_json::to_value(pdp::request(&read)).unwrap();
        assert_eq!(
            request["resource"],
            serde_json::json!({ "type": "Factory::Factory", "id": "factory" })
        );
        assert_eq!(request["context"], serde_json::json!({}));
        assert_eq!(request["entities"].as_array().unwrap().len(), 1);
    }
}
