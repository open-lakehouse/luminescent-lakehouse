//! A task's repository: its own, or the one its plan names.
//!
//! Every task works in a repository: its session's workspace is a clone of
//! it. A task names one with `Task.repo`, or inherits its plan's when the
//! plan names exactly one (`Plan.repos`). A task with neither can't start,
//! so writing one (`CreateNode`, `UpdateNode`) or approving a graph with one
//! (`ApproveRevision`) is refused with [`Error::MissingRepo`].

use factory_proto::workgraph::v1 as wg;

use crate::executor::payload;
use crate::schema::{PLAN, TASK};
use crate::{Error, Result};

/// The repository `task` works in: its own, else its plan's only one.
pub fn effective_repo<'a>(task: &'a wg::Task, plan: Option<&'a wg::Plan>) -> Option<&'a str> {
    if !task.repo.is_empty() {
        return Some(&task.repo);
    }
    match plan.map(|p| p.repos.as_slice()) {
        Some([only]) if !only.slug.is_empty() => Some(&only.slug),
        _ => None,
    }
}

/// The graph's root plan, when the root is one.
pub fn root_plan(graph: &wg::Graph) -> Option<wg::Plan> {
    graph
        .nodes
        .iter()
        .find(|n| n.r#ref == graph.root && n.kind == PLAN)
        .map(payload)
}

/// The repository `node` (a task) works in, within `graph`.
pub fn node_repo(graph: &wg::Graph, node: &wg::Node) -> Option<String> {
    let task: wg::Task = payload(node);
    let plan = root_plan(graph);
    effective_repo(&task, plan.as_ref()).map(str::to_owned)
}

/// The tasks of `graph` with no repository, as `title (ref)`.
pub fn missing_repos(graph: &wg::Graph) -> Vec<String> {
    let plan = root_plan(graph);
    graph
        .nodes
        .iter()
        .filter(|n| n.kind == TASK)
        .filter(|n| effective_repo(&payload(n), plan.as_ref()).is_none())
        .map(|n| format!("{} ({})", n.spec.title, n.r#ref))
        .collect()
}

/// Refuse a graph whose tasks don't all have a repository.
pub fn check(graph: &wg::Graph) -> Result<()> {
    let missing = missing_repos(graph);
    if missing.is_empty() {
        Ok(())
    } else {
        Err(Error::MissingRepo(missing))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::payload::pack;

    fn plan(repos: &[&str]) -> wg::Plan {
        wg::Plan {
            repos: repos
                .iter()
                .map(|s| wg::Repo {
                    slug: (*s).into(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    fn task(repo: &str) -> wg::Task {
        wg::Task {
            repo: repo.into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_task_inherits_its_plans_only_repo() {
        assert_eq!(
            effective_repo(&task("o/a"), Some(&plan(&["o/b"]))),
            Some("o/a")
        );
        assert_eq!(
            effective_repo(&task(""), Some(&plan(&["o/b"]))),
            Some("o/b")
        );
        assert_eq!(
            effective_repo(&task(""), Some(&plan(&["o/b", "o/c"]))),
            None
        );
        assert_eq!(effective_repo(&task(""), Some(&plan(&[]))), None);
        assert_eq!(effective_repo(&task(""), None), None);
    }

    #[test]
    fn a_graph_lists_its_tasks_without_a_repo() {
        let node = |r: &str, kind: &str, spec: buffa_types::google::protobuf::Any| wg::Node {
            r#ref: r.into(),
            kind: kind.into(),
            spec: wg::NodeSpec {
                title: r.to_uppercase(),
                payload: spec.into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        };
        let graph = |repos: &[&str]| wg::Graph {
            root: "p".into(),
            nodes: vec![
                node("p", PLAN, pack(&plan(repos))),
                node("t1", TASK, pack(&task(""))),
                node("t2", TASK, pack(&task("o/a"))),
            ],
            ..Default::default()
        };
        assert!(check(&graph(&["o/a"])).is_ok());
        let Err(Error::MissingRepo(missing)) = check(&graph(&["o/a", "o/b"])) else {
            panic!("two repos: nothing to inherit");
        };
        assert_eq!(missing, vec!["T1 (t1)"]);
    }
}
