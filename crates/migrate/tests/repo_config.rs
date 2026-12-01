//! This repository's own luminescent.toml: it parses, and its `[[branches]]`
//! give the branch policy neon.ts's `branch` hook, the retired scripts/migrate.sh and the
//! deploy workflows used to spell out (docs/deployment.md, "This repository's
//! deploys").

use std::path::Path;

use luminescent_migrate::branch::{policy, rule_for, treatment};
use luminescent_migrate::config::{AuthzReset, Config};
use serde_json::json;

fn config() -> Config {
    Config::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
}

#[test]
fn production_is_protected() {
    let c = config();
    let t = treatment(&c, "main", true);
    assert!(t.protected);
    assert_eq!(t.authz_reset, AuthzReset::Never);
    // neon.ts: `if (branch.isDefault) return { protected: true }`.
    assert_eq!(
        policy(rule_for(&c, "main", true).unwrap()),
        json!({ "protected": true })
    );
}

#[test]
fn staging_is_created_from_production_and_never_reset() {
    let c = config();
    let t = treatment(&c, "staging", false);
    assert_eq!(t.parent, None);
    assert_eq!(t.ttl, None);
    assert!(!t.protected);
    assert_eq!(t.authz_reset, AuthzReset::Never);
    assert_eq!(policy(rule_for(&c, "staging", false).unwrap()), json!({}));
}

#[test]
fn previews_come_off_staging_expire_and_reset_a_legacy_authz() {
    let c = config();
    let t = treatment(&c, "preview/pr-42", false);
    // preview.yml's `parent: staging`.
    assert_eq!(t.parent.as_deref(), Some("staging"));
    assert_eq!(t.ttl, Some(std::time::Duration::from_secs(7 * 86_400)));
    assert!(!t.protected);
    // scripts/migrate.sh's `preview/*) migrate authz --reset-legacy`.
    assert_eq!(t.authz_reset, AuthzReset::Legacy);
    // neon.ts's `preview/` branch: the same object it returned.
    assert_eq!(
        policy(rule_for(&c, "preview/pr-42", false).unwrap()),
        json!({
            "ttl": "7d",
            "postgres": { "computeSettings": {
                "autoscalingLimitMinCu": 0.25,
                "autoscalingLimitMaxCu": 1.0,
                "suspendTimeout": "5m",
            }},
        })
    );
}

#[test]
fn any_other_branch_gets_neon_defaults() {
    let c = config();
    assert!(rule_for(&c, "robert-dev", false).is_none());
    assert_eq!(treatment(&c, "previews/x", false), Default::default());
}

#[test]
fn deploys_every_function_with_this_lakehouse_s_origin() {
    let c = config();
    assert_eq!(
        c.functions.as_deref().unwrap(),
        ["headwaters", "authz", "workgraph", "unitycatalog"]
    );
    assert_eq!(c.web.origin, "https://luminescent-lakehouse.vercel.app");
    assert_eq!(c.neon.project_id.as_deref(), Some("cool-poetry-28343550"));
}
