//! `[[branches]]`: which rule a branch falls under, and what that rule means to
//! neon.ts (its `branch` hook) and to `deploy` (how a missing branch is
//! created, whether it is protected, how `authz` migrates on it).

use serde_json::{Map, Value, json};

use crate::config::{AuthzReset, BranchRule, Config, DEFAULT_BRANCH_MATCH, parse_duration};

/// The first rule matching the branch `name` (`is_default`: the project's
/// default branch).
pub fn rule_for<'c>(config: &'c Config, name: &str, is_default: bool) -> Option<&'c BranchRule> {
    config
        .branches
        .iter()
        .find(|r| matches(r, name, is_default))
}

/// Whether `rule` matches the branch.
pub fn matches(rule: &BranchRule, name: &str, is_default: bool) -> bool {
    if rule.pattern == DEFAULT_BRANCH_MATCH {
        is_default
    } else {
        glob(&rule.pattern, name)
    }
}

/// `*` matches any run of characters, `/` included; everything else matches
/// itself.
pub fn glob(pattern: &str, name: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = name.strip_prefix(first) else {
        return false;
    };
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else {
        return rest.is_empty();
    };
    for part in middle {
        match rest.find(part) {
            Some(i) => rest = &rest[i + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

/// The rule's pattern as a JavaScript `RegExp` source, for neon.ts's `branch`
/// hook (`None` for `@default`).
pub fn regex_source(rule: &BranchRule) -> Option<String> {
    if rule.pattern == DEFAULT_BRANCH_MATCH {
        return None;
    }
    let mut out = String::from("^");
    for (i, part) in rule.pattern.split('*').enumerate() {
        if i > 0 {
            out.push_str(".*");
        }
        for c in part.chars() {
            if "\\^$.|?*+()[]{}/".contains(c) {
                out.push('\\');
            }
            out.push(c);
        }
    }
    out.push('$');
    Some(out)
}

/// What neon.ts's `branch` hook returns for a branch the rule matches:
/// `{ protected, ttl, postgres: { computeSettings } }`, as `@neon/config`
/// takes them.
pub fn policy(rule: &BranchRule) -> Value {
    let mut policy = Map::new();
    if let Some(protected) = rule.protected {
        policy.insert("protected".into(), protected.into());
    }
    if let Some(ttl) = &rule.ttl {
        policy.insert("ttl".into(), ttl.clone().into());
    }
    if let Some(compute) = &rule.compute {
        let mut settings = Map::new();
        if let Some(min) = compute.min_cu {
            settings.insert("autoscalingLimitMinCu".into(), json!(min));
        }
        if let Some(max) = compute.max_cu {
            settings.insert("autoscalingLimitMaxCu".into(), json!(max));
        }
        if let Some(timeout) = &compute.suspend_timeout {
            settings.insert("suspendTimeout".into(), timeout.clone().into());
        }
        policy.insert("postgres".into(), json!({ "computeSettings": settings }));
    }
    Value::Object(policy)
}

/// How `deploy` and `migrate` treat a branch.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Treatment {
    /// Created from this branch when missing (the default branch: `None`).
    pub parent: Option<String>,
    /// Its lifetime when created.
    pub ttl: Option<std::time::Duration>,
    /// `neon deploy --allow-protected`.
    pub protected: bool,
    pub authz_reset: AuthzReset,
}

/// The treatment of the branch `name` under `config`'s rules.
pub fn treatment(config: &Config, name: &str, is_default: bool) -> Treatment {
    let Some(rule) = rule_for(config, name, is_default) else {
        return Treatment::default();
    };
    Treatment {
        parent: rule.parent.clone(),
        // Validated when the config was parsed.
        ttl: rule.ttl.as_deref().and_then(|t| parse_duration(t).ok()),
        protected: rule.protected.unwrap_or(false),
        authz_reset: rule.authz_reset.unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(pattern: &str) -> BranchRule {
        BranchRule {
            pattern: pattern.into(),
            protected: None,
            parent: None,
            ttl: None,
            compute: None,
            authz_reset: None,
        }
    }

    #[test]
    fn globs() {
        assert!(glob("preview/*", "preview/pr-12"));
        assert!(glob("preview/*", "preview/"));
        assert!(!glob("preview/*", "previews/pr-12"));
        assert!(glob("*", "anything/at/all"));
        assert!(glob("staging", "staging"));
        assert!(!glob("staging", "staging-2"));
        assert!(glob("a*b*c", "a-x-b-y-c"));
        assert!(!glob("a*b*c", "a-x-c"));
        assert!(!glob("ab*ba", "aba"));
        assert!(glob("*-dev", "robert-dev"));
    }

    #[test]
    fn regex_sources_escape() {
        assert_eq!(regex_source(&rule("preview/*")).unwrap(), "^preview\\/.*$");
        assert_eq!(regex_source(&rule("v1.2+x")).unwrap(), "^v1\\.2\\+x$");
        assert_eq!(regex_source(&rule("@default")), None);
    }

    #[test]
    fn policies_take_neon_config_names() {
        let mut r = rule("preview/*");
        r.ttl = Some("7d".into());
        r.compute = Some(crate::config::Compute {
            min_cu: Some(0.25),
            max_cu: Some(1.0),
            suspend_timeout: Some("5m".into()),
        });
        assert_eq!(
            policy(&r),
            json!({
                "ttl": "7d",
                "postgres": { "computeSettings": {
                    "autoscalingLimitMinCu": 0.25,
                    "autoscalingLimitMaxCu": 1.0,
                    "suspendTimeout": "5m",
                }},
            })
        );
        let mut d = rule("@default");
        d.protected = Some(true);
        assert_eq!(policy(&d), json!({ "protected": true }));
    }
}
