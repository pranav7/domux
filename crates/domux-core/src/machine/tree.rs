//! The machine's Navigator as one document. The machine sends it whole at hello and after every
//! change, and the local server swaps its copy for it (decision 0069). Ids are the machine's own
//! strings. Every field past the ids has a default and no struct denies unknown fields, so a
//! newer machine that adds a field still reads; a field whose value has no honest default
//! (an agent's kind, a workspace's handle, a tab's layout) is required.

use crate::facts::Fact;
use crate::model::{AgentKind, AgentState, LayoutNode, ProjectKind, WorkspaceHandle};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Tree {
    /// The sequence number of the last call this tree includes the result of.
    #[serde(default)]
    pub through: u64,
    /// A project this build cannot read, such as one holding a layout node or a workspace
    /// handle a newer machine added, is dropped and the rest are kept, as an agent is.
    #[serde(default, deserialize_with = "lenient")]
    pub projects: Vec<TreeProject>,
    /// An agent record this build cannot read, such as a state a newer machine added, is
    /// dropped and the rest of the tree is kept.
    #[serde(default, deserialize_with = "lenient")]
    pub agents: Vec<TreeAgent>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TreeProject {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub root: PathBuf,
    #[serde(default = "folder")]
    pub kind: ProjectKind,
    #[serde(default)]
    pub workspaces: Vec<TreeWorkspace>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TreeWorkspace {
    pub id: String,
    pub handle: WorkspaceHandle,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub path: PathBuf,
    #[serde(default)]
    pub tabs: Vec<TreeTab>,
    #[serde(default)]
    pub last_tab: Option<String>,
    #[serde(default)]
    pub branch: Option<Fact>,
    #[serde(default)]
    pub pr: Option<Fact>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TreeTab {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    pub layout: LayoutNode,
    #[serde(default)]
    pub focused: String,
    #[serde(default)]
    pub zoomed: Option<String>,
    #[serde(default)]
    pub last_focused: Option<String>,
    #[serde(default)]
    pub panes: Vec<TreePane>,
}

/// The facts of one pane that the machine's inspector and emulator know and the layout does
/// not carry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TreePane {
    pub id: String,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    /// True while a program in the pane holds the passthrough keys (decision 0054).
    #[serde(default)]
    pub holds_keys: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TreeAgent {
    pub id: String,
    pub kind: AgentKind,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub cwd: PathBuf,
    #[serde(default)]
    pub pane: Option<String>,
    #[serde(default = "unknown")]
    pub state: AgentState,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub recap: Option<String>,
    #[serde(default)]
    pub started_at: String,
    #[serde(default)]
    pub last_activity_at: String,
    #[serde(default)]
    pub unseen: bool,
    #[serde(default)]
    pub workspace: String,
    #[serde(default)]
    pub branch: Option<Fact>,
    #[serde(default)]
    pub pr: Option<Fact>,
}

fn folder() -> ProjectKind {
    ProjectKind::Folder
}

/// A record with no state is one nothing is reporting on, which is what `unknown` means.
fn unknown() -> AgentState {
    AgentState::Unknown
}

/// A list that keeps the items it can read and drops the others.
fn lenient<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let items = Vec::<Value>::deserialize(deserializer)?;
    Ok(items
        .into_iter()
        .filter_map(|item| serde_json::from_value(item).ok())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn agent(id: &str, state: &str) -> Value {
        json!({"id": id, "kind": "claude", "state": state, "workspace": "w_0001"})
    }

    #[test]
    fn a_tree_drops_an_agent_it_cannot_read_and_keeps_the_rest() {
        let tree: Tree = serde_json::from_value(json!({
            "through": 3,
            "agents": [
                agent("a_0001", "working"),
                agent("a_0002", "pondering"),
                agent("a_0003", "idle"),
            ],
        }))
        .unwrap();
        let ids: Vec<&str> = tree.agents.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["a_0001", "a_0003"]);
        assert_eq!(tree.through, 3);
    }

    #[test]
    fn a_tree_drops_an_agent_of_a_kind_it_does_not_know() {
        let tree: Tree = serde_json::from_value(json!({
            "agents": [
                {"id": "a_0001", "kind": "aider"},
                {"id": "a_0002", "kind": "codex"},
            ],
        }))
        .unwrap();
        assert_eq!(tree.agents.len(), 1);
        assert_eq!(tree.agents[0].kind, AgentKind::Codex);
    }

    #[test]
    fn a_tree_with_a_field_this_build_does_not_know_still_reads() {
        let tree: Tree = serde_json::from_value(json!({
            "through": 1,
            "future": true,
            "projects": [{
                "id": "pr_0001",
                "name": "domux",
                "colour": "red",
                "workspaces": [{
                    "id": "w_0001",
                    "handle": "main",
                    "icon": 7,
                    "tabs": [{
                        "id": "t_0001",
                        "layout": {"node": "leaf", "kind": "terminal", "id": "p_0001", "cwd": "/x", "extra": 1},
                        "panes": [{"id": "p_0001", "holds_keys": true, "badge": "x"}],
                    }],
                }],
            }],
            "agents": [{"id": "a_0001", "kind": "claude", "mood": "calm"}],
        }))
        .unwrap();
        let ws = &tree.projects[0].workspaces[0];
        assert_eq!(ws.handle, WorkspaceHandle::Main);
        assert!(ws.tabs[0].panes[0].holds_keys);
        assert_eq!(tree.agents[0].state, AgentState::Unknown);
    }

    #[test]
    fn a_tree_with_only_ids_reads_with_defaults() {
        let tree: Tree = serde_json::from_value(json!({
            "projects": [{"id": "pr_0001"}],
        }))
        .unwrap();
        let project = &tree.projects[0];
        assert_eq!(project.kind, ProjectKind::Folder);
        assert!(project.name.is_empty() && project.workspaces.is_empty());
        assert_eq!(tree.through, 0);
        assert!(tree.agents.is_empty());
    }

    #[test]
    fn a_tree_drops_a_project_it_cannot_read_and_keeps_the_rest() {
        let tree: Tree = serde_json::from_value(json!({
            "projects": [
                {"id": "pr_0001", "name": "api"},
                {"id": "pr_0002", "workspaces": [{"id": "w_0001", "handle": {"lane": 3}}]},
                {"id": "pr_0003", "name": "web"},
            ],
        }))
        .unwrap();
        let ids: Vec<&str> = tree.projects.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["pr_0001", "pr_0003"]);
    }

    /// The tree carries three of the model's own types as they are: a project's kind, a
    /// workspace's handle and a tab's layout. A change to how any of them serialises is a
    /// change to the link, which an older machine or laptop may not read, so this pins the
    /// document byte for byte and fails on such a change. Read it with decision 0069 before
    /// updating it: such a change bumps `LINK_VERSION` or stays readable both ways.
    #[test]
    fn the_model_types_in_a_tree_serialise_as_the_link_expects() {
        let golden = json!({
            "through": 0,
            "projects": [{
                "id": "pr_0001",
                "name": "api",
                "root": "/home/me/api",
                "kind": {"kind": "git", "default_branch": "main"},
                "workspaces": [
                    {
                        "id": "w_0001",
                        "handle": "main",
                        "name": null,
                        "path": "/home/me/api",
                        "tabs": [{
                            "id": "t_0001",
                            "name": null,
                            "layout": {
                                "node": "split", "dir": "right", "ratio": 0.5,
                                "first": {"node": "leaf", "kind": "terminal", "id": "p_0001", "cwd": "/home/me/api"},
                                "second": {"node": "leaf", "kind": "terminal", "id": "p_0002", "cwd": "/home/me/api"},
                            },
                            "focused": "p_0001",
                            "zoomed": null,
                            "last_focused": null,
                            "panes": [],
                        }],
                        "last_tab": null,
                        "branch": null,
                        "pr": null,
                    },
                    {
                        "id": "w_0002",
                        "handle": {"slot": 1},
                        "name": null,
                        "path": "/home/me/api/.domux/worktrees/workspace-1",
                        "tabs": [],
                        "last_tab": null,
                        "branch": null,
                        "pr": null,
                    },
                    {
                        "id": "w_0003",
                        "handle": {"untitled": 2},
                        "name": null,
                        "path": "/home/me/api",
                        "tabs": [],
                        "last_tab": null,
                        "branch": null,
                        "pr": null,
                    },
                ],
            }, {
                "id": "pr_0002",
                "name": "notes",
                "root": "/home/me/notes",
                "kind": {"kind": "folder"},
                "workspaces": [],
            }],
            "agents": [],
        });
        let tree: Tree = serde_json::from_value(golden.clone()).unwrap();
        assert_eq!(tree.projects.len(), 2, "every project read");
        assert_eq!(serde_json::to_value(&tree).unwrap(), golden);
    }

    #[test]
    fn an_empty_document_is_an_empty_tree() {
        let tree: Tree = serde_json::from_str("{}").unwrap();
        assert_eq!(tree, Tree::default());
    }
}
