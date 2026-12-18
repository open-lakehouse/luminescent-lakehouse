//! The JSON Schemas of the payloads the tools take as proto-JSON: one per
//! kind the factory knows, so an agent sees each message's fields and which
//! are lists (#412). The parse stays strict: a field of the wrong shape is
//! refused, and the error says the shape.

use factory_core::schema::{self, short_kind};
use factory_proto::workgraph::v1 as wg;
use serde_json::{Value, json};

fn string(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}

fn strings(description: &str) -> Value {
    json!({ "type": "array", "items": { "type": "string" }, "description": description })
}

/// The annotation kinds `annotate` names, by type URL, with their fields.
pub(crate) fn annotation_kinds() -> Vec<(&'static str, Value)> {
    vec![
        (
            schema::LEARNING,
            json!({
                "lesson": string("What was learned (Markdown)."),
                "evidence": strings("Links that show it: a PR, a review thread, a trace. A list, even of one.")
            }),
        ),
        (
            schema::RECONCILE_NOTE,
            json!({ "text": string("Markdown.") }),
        ),
        (
            wg::ReviewVerdict::TYPE_URL,
            json!({
                "run": string("The run reviewed."),
                "step": { "type": "integer", "description": "The step reviewed." },
                "pass": { "type": "boolean" },
                "findings": string("Markdown.")
            }),
        ),
        (
            schema::DECISION_OUTCOME,
            json!({
                "option": string("The option chosen."),
                "rationale": string("Why (Markdown).")
            }),
        ),
    ]
}

/// The node kinds `add_item` and `update_item` describe, by type URL, with
/// their plain fields (a Task's prompt and extensions, and a Gate's
/// condition, are messages of their own).
pub(crate) fn node_kinds() -> Vec<(&'static str, Value)> {
    vec![
        (
            schema::TASK,
            json!({
                "acceptance": string("What done means (Markdown)."),
                "touchedPaths": strings("The paths it's expected to change. A list."),
                "repo": string("`owner/name`."),
                "baseBranch": string("Empty for the repo's default branch."),
                "changeTitle": string("The PR's title, a conventional commit."),
                "profile": string("The implementing session's profile (`list_profiles`)."),
                "reviewProfile": string("The reviewing session's profile."),
                "requires": strings("Requirements the placement must meet. A list.")
            }),
        ),
        (
            schema::DECISION,
            json!({
                "question": string("What to decide."),
                "options": strings("The options. A list."),
                "outcome": string("The option chosen, once decided.")
            }),
        ),
    ]
}

/// One titled schema per kind, and one for any other message by `@type`.
pub(crate) fn payload_schema(kinds: &[(&'static str, Value)], description: &str) -> Value {
    let mut any_of: Vec<Value> = kinds
        .iter()
        .map(|(url, properties)| {
            json!({
                "title": short_kind(url),
                "type": "object",
                "properties": properties,
            })
        })
        .collect();
    any_of.push(json!({
        "title": "Another kind",
        "type": "object",
        "description": "Another kind's message, with its type URL as `@type`.",
        "properties": { "@type": { "type": "string" } },
    }));
    json!({ "description": description, "anyOf": any_of })
}

/// `{evidence: [string], lesson: string}`: a kind's fields, as the tool
/// descriptions and errors say them.
pub(crate) fn shape(properties: &Value) -> String {
    let Some(map) = properties.as_object() else {
        return "{}".into();
    };
    let fields: Vec<String> = map
        .iter()
        .map(|(name, p)| format!("{name}: {}", type_name(p)))
        .collect();
    format!("{{{}}}", fields.join(", "))
}

fn type_name(p: &Value) -> String {
    match p.get("type").and_then(Value::as_str) {
        Some("array") => format!("[{}]", p.get("items").map_or("any".into(), type_name)),
        Some(t) => t.to_owned(),
        None => "any".into(),
    }
}

/// The shape of `type_url`'s message, if it's a kind these schemas know.
pub(crate) fn shape_of(type_url: &str) -> Option<String> {
    annotation_kinds()
        .into_iter()
        .chain(node_kinds())
        .find(|(url, _)| *url == type_url)
        .map(|(url, properties)| format!("a {} is {}", short_kind(url), shape(&properties)))
}

/// `` `Learning` {evidence: [string], lesson: string}, … ``, for a description.
pub(crate) fn shapes(kinds: &[(&'static str, Value)]) -> String {
    kinds
        .iter()
        .map(|(url, p)| format!("`{}` {}", short_kind(url), shape(p)))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A value of each property's type: `"x"`, `["x"]`, `1`, `true`.
    fn example(properties: &Value) -> Value {
        let map = properties.as_object().unwrap();
        map.iter()
            .map(|(name, p)| {
                let v = match p["type"].as_str().unwrap() {
                    "string" => json!("x"),
                    "array" => json!(["x"]),
                    "integer" => json!(1),
                    "boolean" => json!(true),
                    t => panic!("{name}: no example of {t}"),
                };
                (name.clone(), v)
            })
            .collect::<serde_json::Map<_, _>>()
            .into()
    }

    /// Parse the example as `T` and serialize it back: every field the
    /// schema names is one of `T`'s, of that type, or it doesn't come back.
    fn round_trips<T>(url: &str, kinds: &[(&'static str, Value)])
    where
        T: serde::de::DeserializeOwned + serde::Serialize,
    {
        let (_, properties) = kinds.iter().find(|(u, _)| *u == url).unwrap();
        let example = example(properties);
        let parsed: T =
            serde_json::from_value(example.clone()).unwrap_or_else(|e| panic!("{url}: {e}"));
        let back = serde_json::to_value(&parsed).unwrap();
        for (name, v) in example.as_object().unwrap() {
            assert_eq!(back.get(name), Some(v), "{url}: {name}");
        }
    }

    #[test]
    fn the_schemas_are_the_messages_fields() {
        let a = annotation_kinds();
        round_trips::<wg::Learning>(schema::LEARNING, &a);
        round_trips::<wg::ReconcileNote>(schema::RECONCILE_NOTE, &a);
        round_trips::<wg::ReviewVerdict>(wg::ReviewVerdict::TYPE_URL, &a);
        round_trips::<wg::DecisionOutcome>(schema::DECISION_OUTCOME, &a);
        assert_eq!(a.len(), 4, "a new kind needs its round trip here");
        let n = node_kinds();
        round_trips::<wg::Task>(schema::TASK, &n);
        round_trips::<wg::Decision>(schema::DECISION, &n);
        assert_eq!(n.len(), 2, "a new kind needs its round trip here");
    }

    #[test]
    fn a_learnings_evidence_is_a_list() {
        assert_eq!(
            shape_of(schema::LEARNING).unwrap(),
            "a Learning is {evidence: [string], lesson: string}"
        );
        let s = payload_schema(&annotation_kinds(), "");
        let learning = &s["anyOf"][0];
        assert_eq!(learning["title"], "Learning");
        assert_eq!(learning["properties"]["evidence"]["type"], "array");
    }
}
