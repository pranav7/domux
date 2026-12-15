//! The `SessionStart` context block. The agent report subcommand writes it in Claude's or
//! Codex's wire format, and that client adds it to the session's context (architecture spec 3.4).
//!
//! It says where this agent is, that peers exist, and names the verbs. `peek` and `whoami`
//! work; `send`, `wait` and `read` answer with an `unavailable` error, because domux has no
//! messaging between agents (the author closed M4 on 2026-09-11 with none built), so the block
//! says so rather than showing an example that fails (M3 plan assumption 39).
//!
//! The block describes that refusal rather than quoting it. There is no one sentence to
//! quote: each of the three answers its own, naming its own method, and the CLI prints the
//! error code in front of it. A quotation here would be a fourth wording that nothing keeps
//! equal to the three in `api::dispatch`, which is how this paragraph came to claim a sentence
//! the server has never written.

use domux_core::model::{Agent, Model};
use domux_core::names::{BIN_NAME, PRODUCT_NAME};

/// The exact text the report subcommand prints on `SessionStart`.
pub fn session_start_context(model: &Model, agent: &Agent) -> String {
    let place = place_of(model, agent);
    let pane = agent
        .pane
        .as_ref()
        .map(|p| p.to_string())
        .unwrap_or_else(|| "no pane".into());
    let peers = model.agents.iter().filter(|a| a.id != agent.id).count();
    let workspace = workspace_block(model, agent);
    let session = session_block(agent);
    let peer_line = match peers {
        0 => "No other agent is running right now; others may start while you work.".to_string(),
        1 => "One other agent is running right now.".to_string(),
        n => format!("{n} other agents are running right now."),
    };
    format!(
        "[{product}] You are agent {id} ({kind}) in {place}, pane {pane}, working directory {cwd}.\n\
         \n\
         {peer_line} {product} is the multiplexer around all of you. These commands talk to it:\n\
         \n\
         \x20 {bin} peek      every agent: kind, place, state, recap\n\
         \x20 {bin} whoami    this agent's project, workspace, tab and pane\n\
         \n\
         {session}\
         {workspace}\
         \n\
         {product} has no messaging between agents: {bin} send, {bin} wait and {bin} read\n\
         fail with an error.\n",
        product = PRODUCT_NAME,
        id = agent.id,
        kind = agent.kind,
        place = place,
        pane = pane,
        cwd = agent.cwd.display(),
        peer_line = peer_line,
        bin = BIN_NAME,
        session = session,
        workspace = workspace,
    )
}

/// What the hook of a prompt adds for a session that still has no name, and nothing once it has
/// one. The start note alone was read and passed over: the work is not known until a prompt
/// says it, so that is when the agent is asked (decision record 0078).
pub fn prompt_context(agent: &Agent) -> Option<String> {
    agent.name.is_none().then(|| {
        format!(
            "[{PRODUCT_NAME}] This session has no name, so nobody can tell it apart from the others. Before you \
             answer, run `{BIN_NAME} agent name <name>` once, with two to four words for the work this \
             prompt asks for. Don't mention it in your reply.\n"
        )
    })
}

/// How a session with no name gets one, and nothing for a session that has one (decision
/// record 0078). Until it has a name, its row says only its kind.
fn session_block(agent: &Agent) -> String {
    if agent.name.is_some() {
        return String::new();
    }
    format!(
        "This session has no name, so the person you work for sees only \"{kind}\" in {PRODUCT_NAME}.\n\
         As soon as you know what the work is, name it in two to four words:\n\
         \x20 {BIN_NAME} agent name <name>\n\
         \n",
        kind = agent.kind,
    )
}

/// What the agent is told about its workspace: which one, whether it has a worktree, and the
/// two commands that change that, with when to use each (decision 0077). A workspace that
/// cannot take on a worktree, such as `main`, is told only the name command.
fn workspace_block(model: &Model, agent: &Agent) -> String {
    let Some(w) = model.workspace(&agent.workspace) else {
        return String::new();
    };
    let name = w.display_name();
    let mut out = match model.worktree_of(&w.id) {
        Some(path) => format!(
            "This workspace, {name}, works in the worktree {}.\n",
            path.display()
        ),
        None => format!("This workspace, {name}, has no worktree.\n"),
    };
    if model.can_take_worktree(&w.id).is_ok() {
        out.push_str(&format!(
            "\x20 {BIN_NAME} workspace worktree <path>   run once you make a worktree for this work\n"
        ));
    }
    out.push_str(&format!(
        "\x20 {BIN_NAME} workspace name <name>       run once you know what the work is called\n"
    ));
    out
}

/// `project › workspace › tab`, the domain model's place. The tab is dropped when the record
/// names no pane the model still holds.
pub fn place_of(model: &Model, agent: &Agent) -> String {
    place(model, agent, true)
}

/// The same place with the tab left off: the sidebar's agent row has no room for it
/// (interface spec 6.3). One function answers both, so the two lines cannot drift apart and
/// nothing has to take the place back apart to shorten it.
pub fn place_without_tab(model: &Model, agent: &Agent) -> String {
    place(model, agent, false)
}

/// The name of the project the record's workspace belongs to, and an empty string when the
/// model no longer holds either. It is the header the agents overlay groups under (MUX-21).
pub fn project_of(model: &Model, agent: &Agent) -> String {
    parts(model, agent, false).0
}

/// `workspace › tab`: the place with the project left off, for a row drawn under that
/// project's header (MUX-21). The tab is dropped on the same terms as in `place_of`.
pub fn place_in_project(model: &Model, agent: &Agent) -> String {
    let (_, workspace, tab) = parts(model, agent, true);
    match tab {
        Some(t) => format!("{workspace} › {t}"),
        None => workspace,
    }
}

fn place(model: &Model, agent: &Agent, with_tab: bool) -> String {
    let (project, ws_name, tab) = parts(model, agent, with_tab);
    match tab {
        Some(t) => format!("{project} › {ws_name} › {t}"),
        None => format!("{project} › {ws_name}"),
    }
}

/// The three names a place is made of. Every form above is built from these, so a project
/// named in one form and left out of another is one lookup either way.
fn parts(model: &Model, agent: &Agent, with_tab: bool) -> (String, String, Option<String>) {
    let workspace = model.workspace(&agent.workspace);
    let project = workspace
        .and_then(|w| model.project_of_workspace(&w.id))
        .map(|p| p.name.clone())
        .unwrap_or_default();
    let ws_name = workspace.map(|w| w.display_name()).unwrap_or_default();
    let tab = with_tab
        .then(|| agent.pane.as_ref().or(agent.last_pane.as_ref()))
        .flatten()
        .and_then(|p| model.pane_location(p))
        .and_then(|l| model.tab(&l.tab))
        .map(|t| t.name.clone().unwrap_or_else(|| t.id.to_string()));
    (project, ws_name, tab)
}

#[cfg(test)]
mod tests {
    use super::*;
    use domux_core::ids::{AgentId, PaneId};
    use domux_core::model::agent::{AgentKind, AgentSource};
    use std::path::PathBuf;

    #[test]
    fn a_place_names_the_tab_and_the_short_form_stops_at_the_workspace() {
        let mut model = Model::new(7);
        let (_project, ws, _) = model
            .add_git_project(PathBuf::from("/repo/audrey-app"), "main".into())
            .unwrap();
        let (tab, pane, _) = model
            .create_tab(&ws, PathBuf::from("/repo/audrey-app"))
            .unwrap();
        let agent = Agent::new(
            AgentId("a_5e21".into()),
            AgentKind::Claude,
            ws,
            pane,
            PathBuf::from("/repo/audrey-app"),
            AgentSource::Hook,
            "2026-09-04T14:32:00+00:00",
        );
        assert_eq!(
            place_of(&model, &agent),
            format!("audrey-app › main › {tab}")
        );
        assert_eq!(place_without_tab(&model, &agent), "audrey-app › main");
        assert_eq!(project_of(&model, &agent), "audrey-app");
        assert_eq!(place_in_project(&model, &agent), format!("main › {tab}"));
    }

    /// The block names the workspace, says whether it has a worktree, and gives the two
    /// commands; `main`, which never takes one on, is given only the name command.
    #[test]
    fn the_context_names_the_workspace_and_the_commands_that_change_it() {
        let mut model = Model::new(7);
        let (project, main, _) = model
            .add_git_project(PathBuf::from("/repo/audrey-app"), "main".into())
            .unwrap();
        let (ws, _) = model.add_untitled(&project).unwrap();
        let (_tab, pane, _) = model
            .create_tab(&ws, PathBuf::from("/repo/audrey-app"))
            .unwrap();
        let agent = |ws: &domux_core::ids::WorkspaceId| {
            Agent::new(
                AgentId("a_5e21".into()),
                AgentKind::Claude,
                ws.clone(),
                pane.clone(),
                PathBuf::from("/repo/audrey-app"),
                AgentSource::Hook,
                "2026-09-04T14:32:00+00:00",
            )
        };
        let text = session_start_context(&model, &agent(&ws));
        assert!(
            text.contains(
                "This workspace, untitled, has no worktree.\n\
                 \x20 domux workspace worktree <path>   run once you make a worktree for this work\n\
                 \x20 domux workspace name <name>       run once you know what the work is called\n"
            ),
            "{text}"
        );
        model
            .take_worktree(
                &ws,
                &domux_core::worktree::Worktree {
                    path: PathBuf::from("/repo/audrey-app/.claude/worktrees/auth"),
                    branch: Some("feat/auth".into()),
                },
            )
            .unwrap();
        let text = session_start_context(&model, &agent(&ws));
        assert!(
            text.contains(
                "This workspace, feat/auth, works in the worktree /repo/audrey-app/.claude/worktrees/auth.\n"
            ),
            "{text}"
        );
        assert!(!text.contains("workspace worktree <path>"), "{text}");
        let text = session_start_context(&model, &agent(&main));
        assert!(
            text.contains("This workspace, main, has no worktree.\n"),
            "{text}"
        );
        assert!(!text.contains("workspace worktree <path>"), "{text}");
        assert!(text.contains("workspace name <name>"), "{text}");
    }

    #[test]
    fn the_context_asks_for_a_name_only_while_the_session_has_none() {
        let model = Model::new(8);
        let mut agent = Agent::new(
            AgentId("a_5e21".into()),
            AgentKind::Claude,
            domux_core::ids::WorkspaceId("w_gone".into()),
            PaneId("p_8f2a".into()),
            PathBuf::from("/repo"),
            AgentSource::Hook,
            "2026-09-04T14:32:00+00:00",
        );
        let text = session_start_context(&model, &agent);
        assert!(text.contains("\n  domux agent name <name>\n"), "{text}");
        agent.name = Some("auth cleanup".into());
        let text = session_start_context(&model, &agent);
        assert!(!text.contains("agent name"), "{text}");
    }

    /// A record whose workspace the model no longer holds has no project to head it and no
    /// place under one. Both answer with what they have rather than with a guess (principle 4).
    #[test]
    fn a_record_with_no_workspace_has_no_project_and_no_place_under_one() {
        let model = Model::new(8);
        let agent = Agent::new(
            AgentId("a_5e21".into()),
            AgentKind::Claude,
            domux_core::ids::WorkspaceId("w_gone".into()),
            PaneId("p_8f2a".into()),
            PathBuf::from("/repo"),
            AgentSource::Hook,
            "2026-09-04T14:32:00+00:00",
        );
        assert_eq!(project_of(&model, &agent), "");
        assert_eq!(place_in_project(&model, &agent), "");
    }
}
