//! The copy of each machine in the local model (decision 0069). A machine's projects sit in
//! `Model::projects` beside the local ones, each marked with its host, and its agent records in
//! `Model::agents`. Each machine keeps a table from the machine's ids to the local ids this
//! machine gave them, so a local id never collides with a local object and stays the same
//! across trees, reconnects and restarts.

use super::{Agent, AgentSource, LayoutNode, Model, Pane, PaneContent, Project, Tab, Workspace};
use crate::api::{ApiError, Event};
use crate::facts::{Fact, FactKey, FACT_BRANCH, FACT_PR};
use crate::ids::{AgentId, PaneId, ProjectId, TabId, WorkspaceId};
use crate::machine::tree::{Tree, TreePane};
use crate::machine::{validate_command, validate_host};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};

/// A machine this server reaches over ssh, as the state file records it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Machine {
    /// The ssh host, as it was given to `machine add`.
    pub host: String,
    /// The command ssh runs on the machine before `link`.
    pub command: String,
    /// The machine's id of each object in the copy, to the local id it was given.
    #[serde(default)]
    pub ids: BTreeMap<String, String>,
}

/// What one tree did to the copy.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TreeApplied {
    /// `machine.updated` when the copy changed, and nothing when it did not.
    pub events: Vec<Event>,
    /// The branch and pull request of every workspace and agent in the tree, under the local
    /// ids, and `None` for each of those that left it. The server compares them with what it
    /// holds.
    pub facts: Vec<(FactKey, Option<Fact>)>,
    /// The panes that left the copy, whose runtimes go.
    pub gone_panes: Vec<PaneId>,
    /// False when the copy came out equal to what it was, so nothing is persisted or drawn.
    pub changed: bool,
}

/// The fields of a call's params and results that hold ids. A string anywhere else is text,
/// such as a pane's input, a name or a line read from a screen, and is never translated however
/// much it looks like an id.
const ID_FIELDS: &[&str] = &[
    "project",
    "workspace",
    "tab",
    "pane",
    "agent",
    "id",
    "target",
    "focused",
    "panes",
    "with",
    "zoomed",
    "last_tab",
    "last_focused",
    "last_workspace",
];

/// The prefix of an id of an object a machine holds: a project, workspace, tab, pane or agent.
/// A client id names a client of one server and never crosses a link.
fn id_prefix(s: &str) -> Option<&'static str> {
    if s.parse::<ProjectId>().is_ok() {
        Some(ProjectId::PREFIX)
    } else if s.parse::<WorkspaceId>().is_ok() {
        Some(WorkspaceId::PREFIX)
    } else if s.parse::<TabId>().is_ok() {
        Some(TabId::PREFIX)
    } else if s.parse::<PaneId>().is_ok() {
        Some(PaneId::PREFIX)
    } else if s.parse::<AgentId>().is_ok() {
        Some(AgentId::PREFIX)
    } else {
        None
    }
}

/// Calls `f` on every id in `value` that sits in one of `ID_FIELDS`, directly or in a list.
fn each_id(
    value: &mut Value,
    f: &mut dyn FnMut(&mut String) -> Result<(), ApiError>,
) -> Result<(), ApiError> {
    match value {
        Value::Object(map) => {
            for (key, v) in map.iter_mut() {
                if ID_FIELDS.contains(&key.as_str()) {
                    match v {
                        Value::String(s) => {
                            if id_prefix(s).is_some() {
                                f(s)?;
                            }
                            continue;
                        }
                        Value::Array(items) if items.iter().all(Value::is_string) => {
                            for item in items {
                                if let Value::String(s) = item {
                                    if id_prefix(s).is_some() {
                                        f(s)?;
                                    }
                                }
                            }
                            continue;
                        }
                        _ => {}
                    }
                }
                each_id(v, f)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                each_id(item, f)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// The refusal for a host that is no machine of this server.
pub fn not_a_machine(host: &str) -> ApiError {
    ApiError::not_found(format!(
        "{host} is not a machine; add it with domux machine add {host}"
    ))
}

/// The local ids one tree is given, worked out before the model changes.
struct IdPass<'a> {
    host: &'a str,
    old: &'a BTreeMap<String, String>,
    new: BTreeMap<String, String>,
    /// The local ids handed out in this pass, which the model does not hold yet.
    taken: HashSet<String>,
}

impl IdPass<'_> {
    fn get(&self, theirs: &str) -> String {
        self.new[theirs].clone()
    }
}

impl Model {
    /// Records a machine with no copy yet. The link fills the copy in from its first tree.
    pub fn add_machine(&mut self, host: &str, command: &str) -> Result<Vec<Event>, ApiError> {
        validate_host(host).map_err(ApiError::invalid_params)?;
        validate_command(command).map_err(ApiError::invalid_params)?;
        if self.machine(host).is_some() {
            return Err(ApiError::conflict(format!("{host} is already a machine")));
        }
        self.machines.push(Machine {
            host: host.to_string(),
            command: command.to_string(),
            ids: BTreeMap::new(),
        });
        Ok(vec![Event::MachineAdded {
            machine: host.to_string(),
        }])
    }

    /// Forgets a machine: its projects, its agent records and its table of ids go. Answers the
    /// panes of the copy, whose runtimes the server drops. Nothing on the machine changes.
    pub fn remove_machine(&mut self, host: &str) -> Result<(Vec<PaneId>, Vec<Event>), ApiError> {
        let index = self
            .machines
            .iter()
            .position(|r| r.host == host)
            .ok_or_else(|| not_a_machine(host))?;
        let panes = self.copy_pane_ids(host);
        let machine = self.machines.remove(index);
        self.projects.retain(|p| p.machine.as_deref() != Some(host));
        self.agents.retain(|a| a.machine.as_deref() != Some(host));
        // Every object of the copy is in the table, so this retires them all.
        for local in machine.ids.into_values() {
            self.retire(local);
        }
        self.reseat_last_workspace();
        Ok((
            panes,
            vec![Event::MachineRemoved {
                machine: host.to_string(),
            }],
        ))
    }

    pub fn machine(&self, host: &str) -> Option<&Machine> {
        self.machines.iter().find(|r| r.host == host)
    }

    fn machine_mut(&mut self, host: &str) -> Option<&mut Machine> {
        self.machines.iter_mut().find(|r| r.host == host)
    }

    pub fn machine_of_project(&self, id: &ProjectId) -> Option<&str> {
        self.project(id)?.machine.as_deref()
    }

    pub fn machine_of_workspace(&self, id: &WorkspaceId) -> Option<&str> {
        self.project_of_workspace(id)?.machine.as_deref()
    }

    pub fn machine_of_tab(&self, id: &TabId) -> Option<&str> {
        let ws = self.workspace_of_tab(id)?;
        self.machine_of_workspace(&ws.id)
    }

    pub fn machine_of_pane(&self, id: &PaneId) -> Option<&str> {
        let at = self.pane_location(id)?;
        self.machine_of_project(&at.project)
    }

    pub fn machine_of_agent(&self, id: &AgentId) -> Option<&str> {
        self.agent(id)?.machine.as_deref()
    }

    /// The panes this machine runs: those of every project with no machine.
    pub fn local_pane_ids(&self) -> Vec<PaneId> {
        self.pane_ids_where(|p| p.machine.is_none())
    }

    fn copy_pane_ids(&self, host: &str) -> Vec<PaneId> {
        self.pane_ids_where(|p| p.machine.as_deref() == Some(host))
    }

    fn pane_ids_where(&self, keep: impl Fn(&Project) -> bool) -> Vec<PaneId> {
        self.projects
            .iter()
            .filter(|p| keep(p))
            .flat_map(|p| p.workspaces.iter())
            .flat_map(|w| w.tabs.iter())
            .flat_map(|t| t.layout.pane_ids())
            .collect()
    }

    /// Swaps the copy of `host` for what `tree` says. Every id is checked and given its local
    /// id before anything changes, so a tree that is refused leaves the copy as it was.
    pub fn apply_tree(&mut self, host: &str, tree: &Tree) -> Result<TreeApplied, ApiError> {
        let old = self
            .machine(host)
            .ok_or_else(|| not_a_machine(host))?
            .ids
            .clone();
        let mut pass = IdPass {
            host,
            old: &old,
            new: BTreeMap::new(),
            taken: HashSet::new(),
        };
        let mut pane_ids = HashSet::new();
        for p in &tree.projects {
            self.give_id(&mut pass, &p.id, ProjectId::PREFIX)?;
            for w in &p.workspaces {
                self.give_id(&mut pass, &w.id, WorkspaceId::PREFIX)?;
                for t in &w.tabs {
                    self.give_id(&mut pass, &t.id, TabId::PREFIX)?;
                    for pane in t.layout.panes() {
                        self.give_id(&mut pass, pane.id.as_str(), PaneId::PREFIX)?;
                        pane_ids.insert(pane.id.to_string());
                    }
                }
            }
        }
        // A record whose workspace is not in the tree has no place to draw, so it is left out,
        // as a local record goes with its workspace.
        let placed: Vec<_> = tree
            .agents
            .iter()
            .filter(|a| {
                a.workspace.parse::<WorkspaceId>().is_ok() && pass.new.contains_key(&a.workspace)
            })
            .collect();
        for a in &placed {
            self.give_id(&mut pass, &a.id, AgentId::PREFIX)?;
        }

        // What the copy holds now, read before it is replaced.
        let copy_mode: HashMap<PaneId, bool> = self
            .projects
            .iter()
            .filter(|p| p.machine.as_deref() == Some(host))
            .flat_map(|p| p.workspaces.iter())
            .flat_map(|w| w.tabs.iter())
            .flat_map(|t| t.layout.panes())
            .map(|p| (p.id.clone(), p.copy_mode))
            .collect();

        let projects: Vec<Project> = tree
            .projects
            .iter()
            .map(|p| Project {
                id: ProjectId(pass.get(&p.id)),
                name: p.name.clone(),
                root: p.root.clone(),
                kind: p.kind.clone(),
                workspaces: p
                    .workspaces
                    .iter()
                    .map(|w| Workspace {
                        id: WorkspaceId(pass.get(&w.id)),
                        handle: w.handle,
                        name: w.name.clone(),
                        path: w.path.clone(),
                        tabs: w
                            .tabs
                            .iter()
                            .map(|t| copy_tab(t, &pass, &copy_mode))
                            .collect(),
                        last_tab: w
                            .last_tab
                            .as_ref()
                            .filter(|id| w.tabs.iter().any(|t| &t.id == *id))
                            .map(|id| TabId(pass.get(id))),
                    })
                    .collect(),
                machine: Some(host.to_string()),
            })
            .collect();
        let agents: Vec<Agent> = placed
            .iter()
            .map(|a| {
                let pane = a
                    .pane
                    .as_ref()
                    .filter(|p| pane_ids.contains(p.as_str()))
                    .map(|p| PaneId(pass.get(p)));
                Agent {
                    id: AgentId(pass.get(&a.id)),
                    kind: a.kind,
                    name: a.name.clone(),
                    name_untold: false,
                    session_id: a.session_id.clone(),
                    cwd: a.cwd.clone(),
                    pane: pane.clone(),
                    // The process and the transcript are on the machine, and its own server
                    // reads them.
                    pid: None,
                    state: a.state,
                    reason: a.reason.clone(),
                    recap: a.recap.clone(),
                    last_message: None,
                    started_at: a.started_at.clone(),
                    last_activity_at: a.last_activity_at.clone(),
                    unseen: a.unseen,
                    workspace: WorkspaceId(pass.get(&a.workspace)),
                    last_pane: pane,
                    transcript_path: None,
                    // Only the machine's own quiet reads it.
                    open_tools: 0,
                    // The tree does not say who made the record on the machine.
                    source: AgentSource::Hook,
                    machine: Some(host.to_string()),
                }
            })
            .collect();

        let mut facts = Vec::new();
        for (p, copied) in tree.projects.iter().zip(&projects) {
            for (w, ws) in p.workspaces.iter().zip(&copied.workspaces) {
                facts.push((FactKey::workspace(&ws.id, FACT_BRANCH), w.branch.clone()));
                facts.push((FactKey::workspace(&ws.id, FACT_PR), w.pr.clone()));
            }
        }
        for (a, copied) in placed.iter().zip(&agents) {
            facts.push((FactKey::agent(&copied.id, FACT_BRANCH), a.branch.clone()));
            facts.push((FactKey::agent(&copied.id, FACT_PR), a.pr.clone()));
        }
        let kept: HashSet<&String> = pass.new.values().collect();
        for p in self
            .projects
            .iter()
            .filter(|p| p.machine.as_deref() == Some(host))
        {
            for w in p.workspaces.iter().filter(|w| !kept.contains(&w.id.0)) {
                facts.push((FactKey::workspace(&w.id, FACT_BRANCH), None));
                facts.push((FactKey::workspace(&w.id, FACT_PR), None));
            }
        }
        for a in self
            .agents
            .iter()
            .filter(|a| a.machine.as_deref() == Some(host))
        {
            if !kept.contains(&a.id.0) {
                facts.push((FactKey::agent(&a.id, FACT_BRANCH), None));
                facts.push((FactKey::agent(&a.id, FACT_PR), None));
            }
        }

        let same_projects = self
            .projects
            .iter()
            .filter(|p| p.machine.as_deref() == Some(host))
            .eq(projects.iter());
        let same_agents = self
            .agents
            .iter()
            .filter(|a| a.machine.as_deref() == Some(host))
            .eq(agents.iter());
        if same_projects && same_agents {
            return Ok(TreeApplied {
                facts,
                ..TreeApplied::default()
            });
        }

        let new_panes: HashSet<PaneId> = pane_ids.iter().map(|p| PaneId(pass.get(p))).collect();
        let gone_panes: Vec<PaneId> = self
            .copy_pane_ids(host)
            .into_iter()
            .filter(|p| !new_panes.contains(p))
            .collect();
        let IdPass { new, .. } = pass;
        for (theirs, local) in &old {
            if !new.contains_key(theirs) {
                self.retire(local.clone());
            }
        }
        // In the place the copy had, so a project list in the model's order does not move.
        let at = self
            .projects
            .iter()
            .take_while(|p| p.machine.as_deref() != Some(host))
            .count();
        self.projects.retain(|p| p.machine.as_deref() != Some(host));
        self.projects.splice(at..at, projects);
        let at = self
            .agents
            .iter()
            .take_while(|a| a.machine.as_deref() != Some(host))
            .count();
        self.agents.retain(|a| a.machine.as_deref() != Some(host));
        self.agents.splice(at..at, agents);
        self.machine_mut(host).expect("checked above").ids = new;
        self.reseat_last_workspace();
        Ok(TreeApplied {
            events: vec![Event::MachineUpdated {
                machine: host.to_string(),
            }],
            facts,
            gone_panes,
            changed: true,
        })
    }

    /// Gives one id of a machine its local id: the one the table holds, or a fresh one. Refuses an id
    /// of the wrong shape and an id the tree names twice.
    fn give_id(&mut self, pass: &mut IdPass, theirs: &str, prefix: &str) -> Result<(), ApiError> {
        if id_prefix(theirs) != Some(prefix) {
            return Err(ApiError::invalid_params(format!(
                "{} sent {theirs:?} where a {prefix}_ id belongs",
                pass.host
            )));
        }
        if pass.new.contains_key(theirs) {
            return Err(ApiError::invalid_params(format!(
                "{} sent {theirs} twice in one tree",
                pass.host
            )));
        }
        let local = match pass.old.get(theirs) {
            Some(local) => local.clone(),
            None => self.fresh_id(prefix, &pass.taken)?,
        };
        pass.taken.insert(local.clone());
        pass.new.insert(theirs.to_string(), local);
        Ok(())
    }

    /// A fresh local id that is neither in the model nor in `taken`.
    fn fresh_id(&mut self, prefix: &str, taken: &HashSet<String>) -> Result<String, ApiError> {
        for _ in 0..super::ID_DRAW_LIMIT {
            let id = self.next_id(prefix)?;
            if !taken.contains(&id) {
                return Ok(id);
            }
        }
        Err(ApiError::internal(
            "no free id for an object of a machine: every draw hit an id already in use",
        ))
    }

    /// Rewrites the local ids in a call's params as the machine's. A local id that is no object
    /// of this machine is refused, so a call never reaches a machine naming an object it does not
    /// hold.
    pub fn ids_to_machine(&self, host: &str, value: &mut Value) -> Result<(), ApiError> {
        let machine = self.machine(host).ok_or_else(|| not_a_machine(host))?;
        let theirs: HashMap<&str, &str> = machine
            .ids
            .iter()
            .map(|(theirs, local)| (local.as_str(), theirs.as_str()))
            .collect();
        each_id(value, &mut |id| {
            let found = theirs
                .get(id.as_str())
                .ok_or_else(|| ApiError::not_found(format!("{id} is not on {host}")))?;
            *id = found.to_string();
            Ok(())
        })
    }

    /// Rewrites the machine's ids in a call's result as local ones. An object the table does not
    /// hold yet, such as a pane the call just made, gets its local id now, and the next tree
    /// finds it there.
    pub fn ids_to_local(&mut self, host: &str, value: &mut Value) -> Result<(), ApiError> {
        let known = self
            .machine(host)
            .ok_or_else(|| not_a_machine(host))?
            .ids
            .clone();
        let mut missing: Vec<String> = Vec::new();
        each_id(value, &mut |id| {
            if !known.contains_key(id.as_str()) && !missing.contains(id) {
                missing.push(id.clone());
            }
            Ok(())
        })?;
        let mut fresh = BTreeMap::new();
        let mut taken = HashSet::new();
        for theirs in missing {
            let prefix = id_prefix(&theirs).expect("each_id passes only ids");
            let local = self.fresh_id(prefix, &taken)?;
            taken.insert(local.clone());
            fresh.insert(theirs, local);
        }
        let ids = &mut self.machine_mut(host).expect("checked above").ids;
        ids.extend(fresh);
        each_id(value, &mut |id| {
            *id = ids[id.as_str()].clone();
            Ok(())
        })
    }

    /// The machine's id of a local object of `host`.
    pub fn machine_id(&self, host: &str, local: &str) -> Option<String> {
        self.machine(host)?
            .ids
            .iter()
            .find(|(_, l)| l.as_str() == local)
            .map(|(theirs, _)| theirs.clone())
    }

    /// The local id of the object `host` calls `theirs`, for a message from the machine that
    /// names it in the machine's own ids.
    pub fn local_id(&self, host: &str, theirs: &str) -> Option<String> {
        self.machine(host)?.ids.get(theirs).cloned()
    }
}

/// One tab of the tree as the copy holds it: local ids, the facts the tree gives each pane,
/// and the copy mode this machine set, which is this machine's own.
fn copy_tab(
    t: &crate::machine::tree::TreeTab,
    pass: &IdPass,
    copy_mode: &HashMap<PaneId, bool>,
) -> Tab {
    let facts: HashMap<&str, &TreePane> = t.panes.iter().map(|p| (p.id.as_str(), p)).collect();
    let pane = |p: &Pane| {
        let id = PaneId(pass.get(p.id.as_str()));
        let fact = facts.get(p.id.as_str());
        Pane {
            copy_mode: copy_mode.get(&id).copied().unwrap_or(false),
            id,
            cwd: p.cwd.clone(),
            command: fact.and_then(|f| f.command.clone()),
            title: fact.and_then(|f| f.title.clone()),
            pid: None,
            holds_keys: fact.is_some_and(|f| f.holds_keys),
        }
    };
    let in_layout = |id: &String| t.layout.contains(&PaneId(id.clone()));
    let local = |id: &String| PaneId(pass.get(id));
    Tab {
        id: TabId(pass.get(&t.id)),
        name: t.name.clone(),
        layout: copy_layout(&t.layout, &pane),
        // A tab focuses a pane of its own layout, so one that names another focuses its first.
        focused: Some(&t.focused)
            .filter(|id| in_layout(id))
            .map(local)
            .unwrap_or_else(|| local(&t.layout.panes()[0].id.0)),
        zoomed: t.zoomed.as_ref().filter(|id| in_layout(id)).map(local),
        last_focused: t
            .last_focused
            .as_ref()
            .filter(|id| in_layout(id))
            .map(local),
    }
}

fn copy_layout(node: &LayoutNode, pane: &dyn Fn(&Pane) -> Pane) -> LayoutNode {
    match node {
        LayoutNode::Split {
            dir,
            ratio,
            first,
            second,
        } => LayoutNode::Split {
            dir: *dir,
            ratio: *ratio,
            first: Box::new(copy_layout(first, pane)),
            second: Box::new(copy_layout(second, pane)),
        },
        LayoutNode::Leaf(PaneContent::Terminal(p)) => LayoutNode::leaf(pane(p)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::facts::FactState;
    use crate::model::{AgentKind, AgentState, ProjectKind, WorkspaceHandle};
    use serde_json::json;
    use std::path::PathBuf;

    const HOST: &str = "devbox";

    /// A model with one local project, holding one tab, and the machine `devbox` recorded.
    fn model() -> Model {
        let mut m = Model::new(11);
        let (_, ws, _) = m.add_folder_project(PathBuf::from("/here")).unwrap();
        m.create_tab(&ws, PathBuf::from("/here")).unwrap();
        m.add_machine(HOST, "domux").unwrap();
        m
    }

    fn leaf(id: &str) -> Value {
        json!({"node": "leaf", "kind": "terminal", "id": id, "cwd": "/home/me/api"})
    }

    fn fact(text: &str) -> Value {
        json!({"text": text, "state": "OPEN", "fetched_at": "2026-12-08T09:00:00Z", "ttl": 600})
    }

    /// The machine's tree: one git project with two workspaces, a tab of two panes in `main`,
    /// no tab in `workspace-1`, and one agent working in the second pane.
    fn tree_value() -> Value {
        json!({
            "through": 4,
            "projects": [{
                "id": "pr_0001",
                "name": "api",
                "root": "/home/me/api",
                "kind": {"kind": "git", "default_branch": "main"},
                "workspaces": [
                    {
                        "id": "w_0001",
                        "handle": "main",
                        "path": "/home/me/api",
                        "last_tab": "t_0001",
                        "branch": fact("main"),
                        "pr": fact("PR#7"),
                        "tabs": [{
                            "id": "t_0001",
                            "name": "server",
                            "layout": {
                                "node": "split", "dir": "right", "ratio": 0.5,
                                "first": leaf("p_0001"), "second": leaf("p_0002"),
                            },
                            "focused": "p_0002",
                            "last_focused": "p_0001",
                            "panes": [
                                {"id": "p_0001", "command": "zsh", "title": "~/api"},
                                {"id": "p_0002", "command": "nvim", "title": "main.rs", "holds_keys": true},
                            ],
                        }],
                    },
                    {"id": "w_0002", "handle": {"slot": 1}, "path": "/home/me/api/.domux/worktrees/workspace-1", "branch": fact("fix")},
                ],
            }],
            "agents": [{
                "id": "a_0001",
                "kind": "claude",
                "name": "refactor",
                "session_id": "s-1",
                "cwd": "/home/me/api",
                "pane": "p_0002",
                "state": "working",
                "recap": "split the parser",
                "started_at": "2026-12-08T08:00:00Z",
                "last_activity_at": "2026-12-08T09:00:00Z",
                "unseen": true,
                "workspace": "w_0001",
                "branch": fact("main"),
            }],
        })
    }

    fn tree() -> Tree {
        serde_json::from_value(tree_value()).unwrap()
    }

    /// The copy's projects, in the order the model holds them.
    fn copy(m: &Model) -> Vec<&Project> {
        m.projects
            .iter()
            .filter(|p| p.machine.as_deref() == Some(HOST))
            .collect()
    }

    fn local(m: &Model, theirs: &str) -> String {
        m.machine(HOST).unwrap().ids[theirs].clone()
    }

    /// Every id the model holds, local and copied, so a test can ask whether two collide.
    fn every_id(m: &Model) -> Vec<String> {
        let mut ids = Vec::new();
        for p in &m.projects {
            ids.push(p.id.to_string());
            for w in &p.workspaces {
                ids.extend(Model::ids_under_workspace(w));
            }
        }
        ids.extend(m.agents.iter().map(|a| a.id.to_string()));
        ids
    }

    #[test]
    fn a_tree_applied_twice_keeps_every_local_id() {
        let mut m = model();
        m.apply_tree(HOST, &tree()).unwrap();
        let first = every_id(&m);
        let table = m.machine(HOST).unwrap().ids.clone();
        assert_eq!(
            table.len(),
            7,
            "a project, two workspaces, a tab, two panes, an agent"
        );

        let mut renamed = tree_value();
        renamed["projects"][0]["workspaces"][0]["tabs"][0]["name"] = json!("logs");
        let applied = m
            .apply_tree(HOST, &serde_json::from_value(renamed).unwrap())
            .unwrap();
        assert!(applied.changed, "the tab's name changed");
        assert_eq!(every_id(&m), first, "and no id moved");
        assert_eq!(m.machine(HOST).unwrap().ids, table);
        let tab = TabId(local(&m, "t_0001"));
        assert_eq!(m.tab(&tab).unwrap().name.as_deref(), Some("logs"));
    }

    #[test]
    fn a_machine_id_equal_to_a_local_id_gets_a_different_local_id() {
        let mut m = model();
        let here = m.projects[0].clone();
        let tab = &here.workspaces[0].tabs[0];
        let pane = tab.focused.to_string();
        let mut value = tree_value();
        // The machine happens to have drawn the very ids this machine holds.
        value["projects"][0]["id"] = json!(here.id.to_string());
        value["projects"][0]["workspaces"][0]["id"] = json!(here.workspaces[0].id.to_string());
        value["projects"][0]["workspaces"][0]["tabs"][0]["id"] = json!(tab.id.to_string());
        value["projects"][0]["workspaces"][0]["tabs"][0]["layout"]["first"] = leaf(&pane);
        value["projects"][0]["workspaces"][0]["tabs"][0]["panes"][0]["id"] = json!(pane);
        value["projects"][0]["workspaces"][0]["tabs"][0]["last_focused"] = json!(pane);
        value["agents"][0]["workspace"] = json!(here.workspaces[0].id.to_string());

        m.apply_tree(HOST, &serde_json::from_value(value).unwrap())
            .unwrap();

        assert_eq!(m.projects[0], here, "the local project is untouched");
        let copied = copy(&m)[0];
        assert_ne!(copied.id, here.id);
        assert_ne!(copied.workspaces[0].id, here.workspaces[0].id);
        assert_ne!(copied.workspaces[0].tabs[0].id, tab.id);
        assert!(!copied.workspaces[0].tabs[0].layout.contains(&tab.focused));
        let ids = every_id(&m);
        let mut unique = ids.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(
            unique.len(),
            ids.len(),
            "no two objects share an id: {ids:?}"
        );
        assert_eq!(
            m.agents[0].workspace, copied.workspaces[0].id,
            "the agent is placed in the copy, not in the local workspace"
        );
    }

    #[test]
    fn an_object_the_tree_drops_loses_its_id_and_is_named_as_gone() {
        let mut m = model();
        m.apply_tree(HOST, &tree()).unwrap();
        let second = local(&m, "p_0002");
        let slot = WorkspaceId(local(&m, "w_0002"));
        let agent = AgentId(local(&m, "a_0001"));

        let mut value = tree_value();
        let tab = &mut value["projects"][0]["workspaces"][0]["tabs"][0];
        tab["layout"] = leaf("p_0001");
        tab["focused"] = json!("p_0001");
        tab["panes"] = json!([{"id": "p_0001"}]);
        value["projects"][0]["workspaces"]
            .as_array_mut()
            .unwrap()
            .pop();
        value["agents"] = json!([]);
        let applied = m
            .apply_tree(HOST, &serde_json::from_value(value).unwrap())
            .unwrap();

        assert_eq!(applied.gone_panes, vec![PaneId(second.clone())]);
        let table = &m.machine(HOST).unwrap().ids;
        for theirs in ["p_0002", "w_0002", "a_0001"] {
            assert!(!table.contains_key(theirs), "{theirs} left the table");
        }
        assert!(m.pane(&PaneId(second.clone())).is_none());
        assert!(m.workspace(&slot).is_none());
        assert!(m.agents.is_empty());
        for key in [
            FactKey::workspace(&slot, FACT_BRANCH),
            FactKey::workspace(&slot, FACT_PR),
            FactKey::agent(&agent, FACT_BRANCH),
            FactKey::agent(&agent, FACT_PR),
        ] {
            assert!(
                applied.facts.contains(&(key.clone(), None)),
                "{key} is named as gone: {:?}",
                applied.facts
            );
        }
        // The pane comes back in a later tree as a new object with a new id: the old one was
        // retired, so nothing that still holds it reaches the new pane.
        m.apply_tree(HOST, &tree()).unwrap();
        assert_ne!(local(&m, "p_0002"), second);
    }

    #[test]
    fn ids_in_params_go_to_the_machine_and_ids_in_results_come_back() {
        let mut m = model();
        m.apply_tree(HOST, &tree()).unwrap();
        let (pane, tab) = (local(&m, "p_0002"), local(&m, "t_0001"));
        let mut params = json!({"pane": pane, "tab": tab, "text": "hi"});
        m.ids_to_machine(HOST, &mut params).unwrap();
        assert_eq!(
            params,
            json!({"pane": "p_0002", "tab": "t_0001", "text": "hi"})
        );

        let mut result = json!({
            "tab": "t_0001",
            "pane": "p_0003",
            "panes": ["p_0002", "p_0003"],
        });
        m.ids_to_local(HOST, &mut result).unwrap();
        let fresh = result["pane"].as_str().unwrap().to_string();
        assert!(fresh.parse::<PaneId>().is_ok(), "{fresh}");
        assert_ne!(fresh, "p_0003");
        assert_eq!(
            result,
            json!({"tab": tab, "pane": fresh, "panes": [pane, fresh]})
        );
        assert_eq!(m.machine_id(HOST, &fresh).as_deref(), Some("p_0003"));
        assert!(
            !every_id(&m).contains(&fresh),
            "a fresh local id is no local object's"
        );
    }

    #[test]
    fn a_machine_s_id_reads_back_as_its_local_id() {
        let mut m = model();
        m.apply_tree(HOST, &tree()).unwrap();
        let here = local(&m, "p_0002");
        assert_eq!(m.local_id(HOST, "p_0002").as_deref(), Some(here.as_str()));
        assert_eq!(m.machine_id(HOST, &here).as_deref(), Some("p_0002"));
        assert_eq!(m.local_id(HOST, "p_beef"), None, "no object of the machine");
        assert_eq!(m.local_id("elsewhere", "p_0002"), None, "no such machine");
    }

    #[test]
    fn an_id_of_a_local_object_is_not_sent_to_a_machine() {
        let mut m = model();
        m.apply_tree(HOST, &tree()).unwrap();
        let here = m.projects[0].workspaces[0].tabs[0].focused.to_string();
        let mut params = json!({"pane": here});
        let err = m.ids_to_machine(HOST, &mut params).unwrap_err();
        assert_eq!(err.code, crate::api::ErrorCode::NotFound);
        assert_eq!(err.message, format!("{here} is not on devbox"));
    }

    #[test]
    fn text_that_looks_like_an_id_is_sent_unchanged() {
        let mut m = model();
        m.apply_tree(HOST, &tree()).unwrap();
        let pane = local(&m, "p_0001");
        let mut params = json!({"pane": pane, "text": pane, "name": "t_0001"});
        m.ids_to_machine(HOST, &mut params).unwrap();
        assert_eq!(
            params,
            json!({"pane": "p_0001", "text": pane, "name": "t_0001"})
        );

        let table = m.machine(HOST).unwrap().ids.clone();
        let mut result =
            json!({"lines": ["p_beef", "pr_0001"], "content": "a_0001", "name": "w_0009"});
        let before = result.clone();
        m.ids_to_local(HOST, &mut result).unwrap();
        assert_eq!(result, before);
        assert_eq!(
            m.machine(HOST).unwrap().ids,
            table,
            "nothing was added to the table"
        );
    }

    #[test]
    fn removing_a_machine_takes_its_projects_agents_and_ids_with_it() {
        let mut m = model();
        let here = m.projects[0].clone();
        m.apply_tree(HOST, &tree()).unwrap();
        let panes = vec![PaneId(local(&m, "p_0001")), PaneId(local(&m, "p_0002"))];

        let (gone, events) = m.remove_machine(HOST).unwrap();

        assert_eq!(gone, panes);
        assert_eq!(
            events,
            vec![Event::MachineRemoved {
                machine: HOST.into()
            }]
        );
        assert_eq!(m.projects, vec![here]);
        assert!(m.agents.is_empty());
        assert!(m.machine(HOST).is_none());
        assert_eq!(
            m.remove_machine(HOST).unwrap_err().code,
            crate::api::ErrorCode::NotFound
        );
    }

    #[test]
    fn machine_records_keep_their_place_and_carry_no_process_or_transcript() {
        let mut m = model();
        m.apply_tree(HOST, &tree()).unwrap();
        let a = &m.agents[0];
        let pane = PaneId(local(&m, "p_0002"));
        assert_eq!(a.id, AgentId(local(&m, "a_0001")));
        assert_eq!(a.machine.as_deref(), Some(HOST));
        assert_eq!(a.kind, AgentKind::Claude);
        assert_eq!(a.state, AgentState::Working);
        assert_eq!(a.workspace, WorkspaceId(local(&m, "w_0001")));
        assert_eq!(a.pane.as_ref(), Some(&pane));
        assert_eq!(m.agent_on_pane(&pane).map(|a| &a.id), Some(&a.id));
        assert_eq!(a.name.as_deref(), Some("refactor"));
        assert_eq!(a.recap.as_deref(), Some("split the parser"));
        assert!(a.unseen);
        assert_eq!(
            (a.pid, &a.transcript_path, &a.last_message),
            (None, &None, &None)
        );
    }

    #[test]
    fn a_tree_that_changes_nothing_reports_no_change() {
        let mut m = model();
        let applied = m.apply_tree(HOST, &tree()).unwrap();
        assert!(applied.changed);
        assert_eq!(
            applied.events,
            vec![Event::MachineUpdated {
                machine: HOST.into()
            }]
        );
        let before = m.clone();

        let mut again = tree();
        again.through = 9;
        let applied = m.apply_tree(HOST, &again).unwrap();

        assert!(!applied.changed);
        assert!(applied.events.is_empty() && applied.gone_panes.is_empty());
        assert_eq!(m, before);
        // The facts still come back, for the server to compare with what it holds.
        let ws = WorkspaceId(local(&m, "w_0001"));
        let pr = applied
            .facts
            .iter()
            .find(|(k, _)| *k == FactKey::workspace(&ws, FACT_PR))
            .and_then(|(_, f)| f.clone())
            .unwrap();
        assert_eq!(
            (pr.text.as_str(), pr.state),
            ("PR#7", Some(FactState::Open))
        );
    }

    #[test]
    fn a_pane_s_foreground_and_held_keys_come_from_the_tree() {
        let mut m = model();
        m.apply_tree(HOST, &tree()).unwrap();
        let first = m.pane(&PaneId(local(&m, "p_0001"))).unwrap().clone();
        let second = m.pane(&PaneId(local(&m, "p_0002"))).unwrap().clone();
        assert_eq!(first.command.as_deref(), Some("zsh"));
        assert_eq!(first.title.as_deref(), Some("~/api"));
        assert!(!first.holds_keys);
        assert_eq!(second.command.as_deref(), Some("nvim"));
        assert!(second.holds_keys);
        assert_eq!(second.pid, None, "the process is on the machine");
        assert_eq!(second.cwd, PathBuf::from("/home/me/api"));

        let mut value = tree_value();
        value["projects"][0]["workspaces"][0]["tabs"][0]["panes"][1]["holds_keys"] = json!(false);
        let applied = m
            .apply_tree(HOST, &serde_json::from_value(value).unwrap())
            .unwrap();
        assert!(applied.changed);
        assert!(!m.pane(&PaneId(local(&m, "p_0002"))).unwrap().holds_keys);
    }

    #[test]
    fn the_copy_keeps_the_tree_s_structure_and_names_its_machine() {
        let mut m = model();
        m.apply_tree(HOST, &tree()).unwrap();
        let p = copy(&m)[0];
        assert_eq!(p.name, "api");
        assert_eq!(
            p.kind,
            ProjectKind::Git {
                default_branch: "main".into()
            }
        );
        let handles: Vec<WorkspaceHandle> = p.workspaces.iter().map(|w| w.handle).collect();
        assert_eq!(handles, [WorkspaceHandle::Main, WorkspaceHandle::Slot(1)]);
        let (main, slot) = (&p.workspaces[0], &p.workspaces[1]);
        assert!(slot.tabs.is_empty(), "a workspace with no tab stays so");
        assert_eq!(main.last_tab.as_ref(), Some(&main.tabs[0].id));
        let tab = &main.tabs[0];
        assert_eq!(tab.focused, PaneId(local(&m, "p_0002")));
        assert_eq!(tab.last_focused, Some(PaneId(local(&m, "p_0001"))));

        assert_eq!(m.machine_of_project(&p.id), Some(HOST));
        assert_eq!(m.machine_of_workspace(&slot.id), Some(HOST));
        assert_eq!(m.machine_of_tab(&tab.id), Some(HOST));
        assert_eq!(m.machine_of_pane(&tab.focused), Some(HOST));
        assert_eq!(m.machine_of_agent(&m.agents[0].id), Some(HOST));
        let here = &m.projects[0];
        assert_eq!(m.machine_of_project(&here.id), None);
        assert_eq!(
            m.local_pane_ids(),
            here.workspaces[0].tabs[0].layout.pane_ids(),
            "only the panes this machine runs"
        );
    }

    #[test]
    fn a_tree_that_names_an_id_twice_leaves_the_copy_as_it_was() {
        let mut m = model();
        m.apply_tree(HOST, &tree()).unwrap();
        let before = m.clone();
        let mut value = tree_value();
        value["projects"][0]["workspaces"][1]["id"] = json!("w_0001");
        let err = m
            .apply_tree(HOST, &serde_json::from_value(value).unwrap())
            .unwrap_err();
        assert_eq!(err.message, "devbox sent w_0001 twice in one tree");
        assert_eq!(m, before);
    }

    /// `project.add` asks `project_at` whether a path is registered: a machine's project at the
    /// same path is on another machine, so it is not the answer.
    #[test]
    fn a_machine_project_at_a_local_path_is_not_registered_here() {
        let mut m = model();
        m.apply_tree(HOST, &tree()).unwrap();
        let root = PathBuf::from("/home/me/api");
        assert!(copy(&m).iter().any(|p| p.root == root));
        assert!(m.project_at(&root).is_none());

        let (local, _, _) = m.add_folder_project(root.clone()).unwrap();
        assert_eq!(m.project_at(&root).map(|p| &p.id), Some(&local));
    }

    #[test]
    fn adding_a_machine_twice_is_a_conflict() {
        let mut m = model();
        let err = m.add_machine(HOST, "domux").unwrap_err();
        assert_eq!(err.code, crate::api::ErrorCode::Conflict);
        assert_eq!(err.message, "devbox is already a machine");
        assert_eq!(
            m.add_machine("-oProxyCommand=x", "domux").unwrap_err().code,
            crate::api::ErrorCode::InvalidParams
        );
        assert_eq!(
            m.add_machine("other", "-oProxyCommand=x").unwrap_err().code,
            crate::api::ErrorCode::InvalidParams
        );
        assert_eq!(
            m.add_machine("other", "domux\u{7}").unwrap_err().code,
            crate::api::ErrorCode::InvalidParams
        );
        assert_eq!(
            m.add_machine("other", "domux").unwrap(),
            vec![Event::MachineAdded {
                machine: "other".into()
            }]
        );
        assert_eq!(m.machines.len(), 2);
    }
}
