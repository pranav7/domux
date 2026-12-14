//! `workspace ...`: each subcommand is one workspace.* call, on the workspace
//! `DOMUX_WORKSPACE` names or on the one you name.

use super::{call, call_that_asks, location, print_line};
use clap::{Args, Subcommand};
use serde_json::json;

#[derive(Args)]
pub struct WorkspaceCmd {
    #[command(subcommand)]
    pub action: WorkspaceAction,
}

#[derive(Subcommand)]
pub enum WorkspaceAction {
    /// Create an empty workspace in this project's own directory
    Create {
        /// A project id or name; the default is the project this shell is in
        #[arg(long)]
        project: Option<String>,
    },
    /// Name this workspace; an empty name clears it
    Name { name: String },
    /// Give this workspace its handle back
    ClearName,
    /// Tie this workspace to a worktree of its project, once; new panes open there
    Worktree {
        /// The worktree's directory; a relative path is read from this directory
        path: std::path::PathBuf,
    },
    /// Delete a workspace and its tabs; its worktree stays on disk
    Delete {
        /// A workspace id, handle, name or branch
        workspace: String,
        /// Delete it without asking
        #[arg(long)]
        yes: bool,
    },
    /// List the workspaces as JSON
    List {
        /// A project id or name; the default is every project
        #[arg(long)]
        project: Option<String>,
    },
}

pub async fn run(cmd: WorkspaceCmd) -> anyhow::Result<()> {
    // Absent from the environment means "the view's own workspace", which is what the server
    // reads a null `workspace` as, so a shell outside a pane acts on the most recent client.
    let here = location::workspace_from_env();
    match cmd.action {
        // The workspace it made, on stdout: its id and its handle.
        WorkspaceAction::Create { project } => {
            let made = call("workspace.create", json!({ "project": project })).await?;
            print_line(&serde_json::to_string_pretty(&made)?)?;
        }
        // An empty argument is a clear, the rule `tab name` follows. No argument at all is a
        // different request, "ask me for one here", and a shell has nowhere to draw the name
        // box, so this subcommand always sends a name.
        WorkspaceAction::Name { name } => {
            call(
                "workspace.rename",
                json!({ "workspace": here, "name": name }),
            )
            .await?;
        }
        WorkspaceAction::ClearName => {
            call("workspace.clear_name", json!({ "workspace": here })).await?;
        }
        // This workspace, the one `workspace name` names. The path goes full, because the
        // server reads it against no directory of its own (decision 0077).
        WorkspaceAction::Worktree { path } => {
            let full = std::path::absolute(&path)?;
            let took = call(
                "workspace.worktree",
                json!({ "workspace": here, "path": full }),
            )
            .await?;
            let name = took["name"]
                .as_str()
                .or(took["handle"].as_str())
                .unwrap_or_default();
            let path = took["path"].as_str().unwrap_or_default();
            print_line(&format!("{name} works in {path}"))?;
        }
        // Named, never taken from the environment: a subcommand that could act on wherever the
        // shell happened to be is one typo from closing the wrong tabs.
        WorkspaceAction::Delete { workspace, yes } => {
            call_that_asks(
                "workspace.delete",
                json!({ "workspace": workspace, "yes": yes }),
            )
            .await?;
        }
        WorkspaceAction::List { project } => {
            let rows = call("workspace.list", json!({ "project": project })).await?;
            print_line(&serde_json::to_string_pretty(&rows)?)?;
        }
    }
    Ok(())
}
