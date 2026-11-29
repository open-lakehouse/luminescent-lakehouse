//! A `proposal` attention item's detail, and the task draft accepting it
//! adds.
//!
//! An agent's `propose` raises the item with a [`wg::ProposalDetail`]; items
//! from before it carry a [`wg::ReconcileNote`], which reads as the text
//! alone. Accepting one with a draft adds the task: the reconciler creates it
//! under the proposer's parent, after the proposer, labelled [`LABEL`] with
//! the item's ref so a retried pass finds it instead of adding it twice.

use buffa_types::google::protobuf::Struct;
use factory_proto::workgraph::v1 as wg;

/// The label on a task an accepted proposal added: the item's ref.
pub const LABEL: &str = "factory.proposal";

/// A proposal's detail: its `ProposalDetail`, or an older item's
/// `ReconcileNote` as the text alone. `None` for other kinds of item.
pub fn detail(item: &wg::Attention) -> Option<wg::ProposalDetail> {
    if item.kind.as_known() != Some(wg::AttentionKind::ATTENTION_KIND_PROPOSAL) {
        return None;
    }
    let any = item.detail.as_option();
    if let Some(d) = any
        .filter(|a| a.type_url == wg::ProposalDetail::TYPE_URL)
        .and_then(|a| a.unpack_unchecked::<wg::ProposalDetail>().ok())
    {
        return Some(d);
    }
    let text = any
        .filter(|a| a.type_url == wg::ReconcileNote::TYPE_URL)
        .and_then(|a| a.unpack_unchecked::<wg::ReconcileNote>().ok())
        .map(|n| n.text)
        .unwrap_or_default();
    Some(wg::ProposalDetail {
        text,
        ..Default::default()
    })
}

/// The draft to add on accepting: `content`'s keys (`title`, `repo`,
/// `body`, `base_branch`; a person's edits) over the stored draft. `None`
/// when neither has one, or the result has no title.
pub fn draft(stored: Option<&wg::TaskDraft>, content: Option<&Struct>) -> Option<wg::TaskDraft> {
    let edits = content.and_then(|c| match serde_json::to_value(c) {
        Ok(serde_json::Value::Object(m)) if !m.is_empty() => Some(m),
        _ => None,
    });
    if stored.is_none() && edits.is_none() {
        return None;
    }
    let mut out = stored.cloned().unwrap_or_default();
    for (key, value) in edits.iter().flatten() {
        let Some(v) = value.as_str() else { continue };
        let field = match key.as_str() {
            "title" => &mut out.title,
            "repo" => &mut out.repo,
            "body" => &mut out.body,
            "base_branch" | "baseBranch" => &mut out.base_branch,
            _ => continue,
        };
        *field = v.to_owned();
    }
    (!out.title.trim().is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::payload::pack;
    use serde_json::json;

    fn item(detail: buffa_types::google::protobuf::Any) -> wg::Attention {
        wg::Attention {
            kind: wg::AttentionKind::ATTENTION_KIND_PROPOSAL.into(),
            detail: detail.into(),
            ..Default::default()
        }
    }

    #[test]
    fn an_old_note_reads_as_its_text() {
        let old = item(pack(&wg::ReconcileNote {
            text: "split it".into(),
            ..Default::default()
        }));
        let d = detail(&old).unwrap();
        assert_eq!(d.text, "split it");
        assert!(d.draft.as_option().is_none());
        let ask = wg::Attention {
            kind: wg::AttentionKind::ATTENTION_KIND_ASK.into(),
            ..Default::default()
        };
        assert!(detail(&ask).is_none());
    }

    #[test]
    fn edits_win_over_the_draft() {
        let stored = wg::TaskDraft {
            title: "Add docs".into(),
            repo: "o/r".into(),
            body: "the body".into(),
            ..Default::default()
        };
        let edits: Struct =
            serde_json::from_value(json!({"title": "Add the docs", "base_branch": "dev"})).unwrap();
        let d = draft(Some(&stored), Some(&edits)).unwrap();
        assert_eq!(d.title, "Add the docs");
        assert_eq!(d.repo, "o/r");
        assert_eq!(d.body, "the body");
        assert_eq!(d.base_branch, "dev");
        assert_eq!(draft(Some(&stored), None).unwrap(), stored);
        assert!(draft(None, None).is_none());
        let empty: Struct = serde_json::from_value(json!({})).unwrap();
        assert!(draft(None, Some(&empty)).is_none());
        let titled: Struct = serde_json::from_value(json!({"title": "New"})).unwrap();
        assert_eq!(draft(None, Some(&titled)).unwrap().title, "New");
    }
}
