//! `project ...`: each subcommand is one project.* call.

use super::{call, call_that_asks, print_line, project_add_params};
use clap::{Args, Subcommand};
use serde_json::json;

#[derive(Args)]
pub struct ProjectCmd {
    #[command(subcommand)]
    pub action: ProjectAction,
}

#[derive(Subcommand)]
pub enum ProjectAction {
    /// Register a path and adopt the worktrees beside it, here or on a machine
    Add {
        /// The folder to register. A git repository becomes a git project; anything else
        /// becomes a folder project, which has main and no slots. Write host:path for a folder
        /// on a machine, as scp reads it: devbox:~/code/app, devbox:/srv/app, or devbox:code/app,
        /// which is under the machine's home
        path: String,
    },
    /// Let a project go. The folder and its worktrees stay on disk
    Remove {
        /// A project id or name. Leave it out with --all. In the Projects box the key
        /// removes the project of the row under the cursor
        project: Option<String>,
        /// Remove it without asking
        #[arg(long)]
        yes: bool,
        /// Let every project on this machine go, for starting over; a machine's projects stay
        /// until you remove the machine
        #[arg(long, conflicts_with = "project")]
        all: bool,
    },
    /// Give a project a name; an empty name gives it back its folder's name
    Rename {
        /// A project id or name
        project: String,
        /// The new name. Two projects may have the same name; an id still names each one
        name: String,
    },
    /// List the projects as JSON
    List,
}

pub async fn run(cmd: ProjectCmd) -> anyhow::Result<()> {
    match cmd.action {
        // The record it made, on stdout. A create that said nothing would leave the caller
        // with no way to name what it had just made, and the id is in the answer already.
        ProjectAction::Add { path } => {
            let added = call("project.add", project_add_params(&path)?).await?;
            print_line(&serde_json::to_string_pretty(&added)?)?;
        }
        // It asks first, and the answer to a removal that went through is the project no
        // longer being in `project list`.
        ProjectAction::Remove { project, yes, all } => {
            call_that_asks(
                "project.remove",
                json!({ "project": project, "yes": yes, "all": all }),
            )
            .await?;
        }
        // Silent, as `workspace name` is: the new name in `project list` is the answer.
        ProjectAction::Rename { project, name } => {
            call(
                "project.rename",
                json!({ "project": project, "name": name }),
            )
            .await?;
        }
        ProjectAction::List => {
            let projects = call("project.list", json!({})).await?;
            print_line(&serde_json::to_string_pretty(&projects)?)?;
        }
    }
    Ok(())
}
