//! Who may do what: the one seam every factory.v1 RPC and workgraph-mcp tool
//! calls, [`authorize`].
//!
//! A caller holds an [`ActionSet`]. Each RPC and tool needs one [`Action`],
//! and `authorize` checks that the caller holds it. The actions are the
//! ones docs/factory/architecture.md (§7) names:
//!
//! | Action | Covers |
//! |---|---|
//! | `read` | reads, `WatchGraph` |
//! | `draft` | node and edge writes, `annotate`, `propose`, `StartPlanning` |
//! | `submit` | submitting a plan for approval |
//! | `approve` | approving a plan or a revision, returning a plan, accepting an `approval` item |
//! | `operate` | run control, resolving asks, gates, stalled runs and proposals, `StartExecution` |
//! | `administer` | abandoning a plan |
//!
//! Where a caller's actions come from is the host's choice: workgraph-mcp's
//! principals map them per role (`FACTORY_ROLE_ACTIONS`), and an
//! unauthenticated local server's caller is the `operator` with every action.
//! An agent never holds `approve`: workgraph-mcp refuses a service account
//! that would when its configuration loads.
//!
//! [`AuthzMode`] says what a refusal does. `log` (the default for one
//! release) records it and lets the call through. `enforce` refuses it with
//! [`Error::PermissionDenied`]. Cedar (olai-pdp's `Factory` namespace) is
//! meant to replace this check's body later. Callers keep calling it the same way.

use std::fmt;
use std::str::FromStr;

use crate::{Error, Result};

/// What a call does, as authorization sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    Read,
    Draft,
    Submit,
    Approve,
    Operate,
    Administer,
}

impl Action {
    pub const ALL: [Self; 6] = [
        Self::Read,
        Self::Draft,
        Self::Submit,
        Self::Approve,
        Self::Operate,
        Self::Administer,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Draft => "draft",
            Self::Submit => "submit",
            Self::Approve => "approve",
            Self::Operate => "operate",
            Self::Administer => "administer",
        }
    }

    const fn bit(self) -> u8 {
        1 << self as u8
    }
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Action {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|a| a.as_str() == s)
            .ok_or_else(|| {
                format!(
                    "unknown action {s:?}: expected one of read, draft, submit, approve, \
                     operate, administer, or *"
                )
            })
    }
}

/// A set of [`Action`]s, written `read,draft,submit` or `*` for all.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ActionSet(u8);

impl ActionSet {
    /// No action at all.
    pub const NONE: Self = Self(0);

    /// Every action: the local operator's.
    pub const fn all() -> Self {
        let mut bits = 0;
        let mut i = 0;
        while i < Action::ALL.len() {
            bits |= Action::ALL[i].bit();
            i += 1;
        }
        Self(bits)
    }

    /// What an agent gets unless its role says otherwise: everything but
    /// `approve` and `administer`. Its tool policy still narrows it.
    pub const fn agent() -> Self {
        Self(
            Action::Read.bit() | Action::Draft.bit() | Action::Submit.bit() | Action::Operate.bit(),
        )
    }

    pub fn of(actions: impl IntoIterator<Item = Action>) -> Self {
        actions.into_iter().fold(Self::NONE, Self::with)
    }

    pub const fn contains(self, action: Action) -> bool {
        self.0 & action.bit() != 0
    }

    #[must_use]
    pub const fn with(self, action: Action) -> Self {
        Self(self.0 | action.bit())
    }

    #[must_use]
    pub const fn without(self, action: Action) -> Self {
        Self(self.0 & !action.bit())
    }

    pub fn iter(self) -> impl Iterator<Item = Action> {
        Action::ALL.into_iter().filter(move |a| self.contains(*a))
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl fmt::Debug for ActionSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ActionSet({self})")
    }
}

impl fmt::Display for ActionSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if *self == Self::all() {
            return f.write_str("*");
        }
        let mut first = true;
        for a in self.iter() {
            if !first {
                f.write_str(",")?;
            }
            first = false;
            f.write_str(a.as_str())?;
        }
        Ok(())
    }
}

impl FromStr for ActionSet {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut set = Self::NONE;
        for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            set = if part == "*" {
                Self::all()
            } else {
                set.with(part.parse()?)
            };
        }
        Ok(set)
    }
}

/// What a refusal does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AuthzMode {
    /// No check at all: a local server with no authenticator, whose only
    /// caller is the operator.
    Off,
    /// Check, log a refusal, and let the call through. The default for one
    /// release, so a deployment can see what enforcing would refuse.
    #[default]
    Log,
    /// Refuse what the caller doesn't hold.
    Enforce,
}

impl FromStr for AuthzMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "off" => Ok(Self::Off),
            "log" => Ok(Self::Log),
            "enforce" => Ok(Self::Enforce),
            _ => Err(format!(
                "unknown authz mode {s:?}: expected off, log or enforce"
            )),
        }
    }
}

impl fmt::Display for AuthzMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Off => "off",
            Self::Log => "log",
            Self::Enforce => "enforce",
        })
    }
}

/// Whether `actor`, holding `actions`, may do `action` on `plan` (a root,
/// when the call names one). This is the one seam: every RPC and tool calls it.
pub fn authorize(
    actor: &str,
    actions: ActionSet,
    action: Action,
    plan: Option<&str>,
    mode: AuthzMode,
) -> Result<()> {
    if mode == AuthzMode::Off || actions.contains(action) {
        return Ok(());
    }
    let plan = plan.unwrap_or("");
    match mode {
        AuthzMode::Enforce => {
            tracing::info!(actor, %action, plan, "refused");
            Err(Error::PermissionDenied(format!(
                "{actor} may not {action}{}",
                if plan.is_empty() {
                    String::new()
                } else {
                    format!(" on {plan}")
                }
            )))
        }
        _ => {
            tracing::warn!(actor, %action, plan, held = %actions, "would refuse (authz log mode)");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets_parse_and_print() {
        let set: ActionSet = "read, draft,submit".parse().unwrap();
        assert!(set.contains(Action::Draft));
        assert!(!set.contains(Action::Approve));
        assert_eq!(set.to_string(), "read,draft,submit");
        assert_eq!("*".parse::<ActionSet>().unwrap(), ActionSet::all());
        assert_eq!(ActionSet::all().to_string(), "*");
        assert_eq!("".parse::<ActionSet>().unwrap(), ActionSet::NONE);
        assert!("read,merge".parse::<ActionSet>().is_err());
        assert!(!ActionSet::agent().contains(Action::Approve));
        assert!(!ActionSet::agent().contains(Action::Administer));
    }

    #[test]
    fn modes_decide_what_a_refusal_does() {
        let agent = ActionSet::agent();
        assert!(authorize("a", agent, Action::Draft, Some("p"), AuthzMode::Enforce).is_ok());
        let refused = authorize("a", agent, Action::Approve, Some("p"), AuthzMode::Enforce);
        assert!(
            matches!(refused, Err(Error::PermissionDenied(m)) if m == "a may not approve on p")
        );
        assert!(authorize("a", agent, Action::Approve, Some("p"), AuthzMode::Log).is_ok());
        assert!(authorize("a", ActionSet::NONE, Action::Approve, None, AuthzMode::Off).is_ok());
    }
}
