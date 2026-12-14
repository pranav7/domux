//! A workspace no longer makes a worktree (decision 0077). `n` makes an empty one in the
//! project's own directory, the agent makes the worktree, and the workspace takes it on once:
//! by `workspace.worktree`, or from the working directory a hook reports. A delete never
//! touches git.
//!
//! Every test builds its own repository under `tempfile::tempdir`.

mod support;

use domux_core::api::ErrorCode;
use domux_core::config::Config;
use domux_core::ids::WorkspaceId;
use domux_core::model::agent::AgentKind;
use domux_core::model::{Model, WorkspaceHandle, MAIN_TAKES_NO_WORKTREE};
use domux_server::testing::{git, row, worktree_add, Harness};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(5);

/// The workspaces of the project at `root`, by what their rows say first: the name, or the
/// handle while there is none.
fn rows(h: &Harness, root: &Path) -> Vec<String> {
    let canonical = root.canonicalize().expect("the project root is there");
    h.model()
        .project_at(&canonical)
        .map(|p| p.workspaces.iter().map(|w| w.display_name()).collect())
        .unwrap_or_default()
}

/// A git project, and an untitled workspace in it made through `workspace.create`.
async fn project_with_an_untitled_workspace(h: &mut Harness) -> (PathBuf, WorkspaceId) {
    let root = h.git_project("main").await;
    let made = h
        .api("workspace.create", json!({"project": "audrey-app"}))
        .await
        .expect("workspace.create");
    (root, WorkspaceId(made["id"].as_str().unwrap().to_string()))
}

/// A worktree of the project at `root`, where Claude Code makes its own, on `branch`.
fn agent_worktree(root: &Path, name: &str, branch: &str) -> PathBuf {
    let path = root.join(".claude/worktrees").join(name);
    worktree_add(root, &path, branch, "origin/main").expect("a worktree");
    path.canonicalize().unwrap()
}

async fn model_when(h: &Harness, what: &str, pred: impl Fn(&Model) -> bool) -> Model {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let m = h.model();
        if pred(&m) {
            return m;
        }
        assert!(tokio::time::Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn take_on(
    h: &Harness,
    workspace: &WorkspaceId,
    path: &Path,
) -> Result<serde_json::Value, domux_core::api::ApiError> {
    support::api_at(
        h.socket_path(),
        "workspace.worktree",
        json!({"workspace": workspace.to_string(), "path": path}),
    )
    .await
}

/// `n` in the Navigator makes `untitled` in the project of the row under the cursor, in that
/// project's own directory, and opens its tab. The row draws `◌ untitled`.
#[tokio::test]
async fn n_makes_an_untitled_workspace_in_the_projects_directory_and_opens_its_tab() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    let root = h.git_project("main").await;
    let canonical = root.canonicalize().unwrap();
    let main = h.model().project_at(&canonical).unwrap().workspaces[0]
        .id
        .clone();
    let client = h.client.clone();
    h.api("workspace.focus", json!({"workspace": main.as_str()}))
        .await
        .unwrap();
    h.api("sidebar.show", json!({})).await.unwrap();
    h.wait_for(client.clone(), |f| f.contains("Navigator"), WAIT)
        .await;
    h.key(client.clone(), "C-h").await;
    h.frame(client.clone()).await;

    h.key(client.clone(), "n").await;

    let f = h
        .wait_for(client.clone(), |f| f.contains("◌ untitled"), WAIT)
        .await;
    assert_eq!(rows(&h, &root), ["main", "untitled"]);
    let model = h.model();
    let made = model.project_at(&canonical).unwrap().workspaces[1].clone();
    assert_eq!(made.handle, WorkspaceHandle::Untitled(1));
    assert_eq!(made.path, canonical, "in the project's own directory");
    assert_eq!(
        model.client(&client).unwrap().workspace,
        made.id,
        "the key opens the new workspace's tab:\n{f}"
    );
    let pane = h.focused_pane(client.clone());
    assert_eq!(
        model.pane(&pane).unwrap().cwd,
        canonical,
        "a shell in the project"
    );
    assert!(
        !canonical.join(".domux").exists(),
        "and nothing is made on disk"
    );

    h.key(client.clone(), "C-h").await;
    h.key(client.clone(), "n").await;
    h.wait_for(client.clone(), |f| f.contains("◌ untitled-2"), WAIT)
        .await;
    assert_eq!(rows(&h, &root), ["main", "untitled", "untitled-2"]);
}

/// A hook whose working directory is inside a worktree of the project ties the agent's
/// workspace to it. The row then reads the branch where it read `untitled`, and a new tab
/// opens in the worktree while the pane already open stays where it is.
#[tokio::test]
async fn a_hook_from_inside_a_worktree_takes_it_on_and_the_row_reads_the_branch_in_its_place() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    let (root, ws) = project_with_an_untitled_workspace(&mut h).await;
    h.api("workspace.create", json!({"project": "audrey-app"}))
        .await
        .unwrap();
    let worktree = agent_worktree(&root, "auth", "feat/auth");
    std::fs::create_dir_all(worktree.join("src")).unwrap();
    let pane = h.first_pane_of(ws.as_str()).await;
    let session = json!({
        "hook_event_name": "SessionStart",
        "session_id": "s1",
        "cwd": worktree.join("src"),
    });
    h.report(pane.clone(), AgentKind::Claude, &session.to_string())
        .await;

    let model = model_when(&h, "the workspace took on the worktree", |m| {
        m.workspace(&ws).is_some_and(|w| w.path == worktree)
    })
    .await;
    assert_eq!(
        model.workspace(&ws).unwrap().name.as_deref(),
        Some("feat/auth")
    );
    assert_eq!(
        rows(&h, &root),
        ["main", "feat/auth", "untitled-2"],
        "the row stays where it was"
    );
    assert_eq!(
        model.pane(&pane).unwrap().cwd,
        root.canonicalize().unwrap(),
        "the pane already open stays where it is"
    );

    let tab = h
        .api("tab.create", json!({"workspace": ws.to_string()}))
        .await
        .unwrap();
    let new_pane = h
        .model()
        .tab(&tab["id"].as_str().unwrap().parse().unwrap())
        .unwrap()
        .focused
        .clone();
    assert_eq!(
        h.model().pane(&new_pane).unwrap().cwd,
        worktree,
        "a new pane opens in it"
    );

    h.api("sidebar.show", json!({})).await.unwrap();
    let f = h
        .wait_for(h.client.clone(), |f| f.contains("feat/auth"), WAIT)
        .await;
    let line = |text: &str| {
        (0..24)
            .find(|&n| row(&f, n).contains(text))
            .unwrap_or_else(|| panic!("no row says {text}:\n{f}"))
    };
    assert!(line("│   main") < line("feat/auth"), "{f}");
    assert!(line("feat/auth") < line("◌ untitled-2"), "{f}");
    assert!(!f.contains("◌ untitled "), "{f}");
}

/// A hook from the project's own checkout ties nothing: that is `main`'s directory, and the
/// workspace stays untitled.
#[tokio::test]
async fn a_hook_from_the_projects_own_checkout_takes_nothing_on() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    let (root, ws) = project_with_an_untitled_workspace(&mut h).await;
    let src = root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    let pane = h.first_pane_of(ws.as_str()).await;
    for event in ["SessionStart", "UserPromptSubmit", "Stop"] {
        let payload = json!({"hook_event_name": event, "session_id": "s1", "cwd": src});
        h.report(pane.clone(), AgentKind::Claude, &payload.to_string())
            .await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let w = h.model().workspace(&ws).unwrap().clone();
    assert_eq!(w.path, root.canonicalize().unwrap());
    assert_eq!(w.name, None);
}

/// `workspace.worktree` ties a workspace to a worktree it names and answers with the
/// workspace. A name already set is kept.
#[tokio::test]
async fn workspace_worktree_takes_on_the_worktree_and_a_named_workspace_keeps_its_name() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    let (root, ws) = project_with_an_untitled_workspace(&mut h).await;
    h.api(
        "workspace.rename",
        json!({"workspace": ws.to_string(), "name": "auth cleanup"}),
    )
    .await
    .unwrap();
    let worktree = agent_worktree(&root, "auth", "feat/auth");

    let took = take_on(&h, &ws, &worktree)
        .await
        .expect("workspace.worktree");

    assert_eq!(took["id"], ws.as_str());
    assert_eq!(took["path"], worktree.to_str().unwrap());
    assert_eq!(took["name"], "auth cleanup", "a name already set is kept");
    let w = h.model().workspace(&ws).unwrap().clone();
    assert_eq!(w.path, worktree);
    assert_eq!(w.name.as_deref(), Some("auth cleanup"));
}

/// Every refusal says why, and leaves the workspace as it was.
#[tokio::test]
async fn workspace_worktree_refuses_main_a_second_worktree_and_a_path_in_no_worktree() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    let (root, ws) = project_with_an_untitled_workspace(&mut h).await;
    let canonical = root.canonicalize().unwrap();
    let main = h.model().project_at(&canonical).unwrap().workspaces[0]
        .id
        .clone();
    let first = agent_worktree(&root, "auth", "feat/auth");
    let second = agent_worktree(&root, "billing", "feat/billing");
    let refused = |r: Result<serde_json::Value, domux_core::api::ApiError>| {
        let e = r.expect_err("refused");
        assert_eq!(e.code, ErrorCode::Refused, "{}", e.message);
        e.message
    };

    let relative = take_on(&h, &ws, Path::new("auth")).await.unwrap_err();
    assert_eq!(
        relative.code,
        ErrorCode::InvalidParams,
        "{}",
        relative.message
    );

    assert_eq!(
        refused(take_on(&h, &main, &first).await),
        MAIN_TAKES_NO_WORKTREE
    );

    let src = canonical.join("src");
    std::fs::create_dir_all(&src).unwrap();
    assert_eq!(
        refused(take_on(&h, &ws, &src).await),
        format!(
            "{} is in audrey-app's own checkout, which is main's; give a worktree of it",
            src.display()
        )
    );

    let outside = tempfile::tempdir().unwrap();
    let outside = outside.path().canonicalize().unwrap();
    assert_eq!(
        refused(take_on(&h, &ws, &outside).await),
        format!(
            "{} is not in a worktree of audrey-app; git worktree list names the ones it has",
            outside.display()
        )
    );
    assert_eq!(
        h.model().workspace(&ws).unwrap().path,
        canonical,
        "nothing tied yet"
    );

    take_on(&h, &ws, &first).await.expect("the first worktree");
    assert_eq!(
        refused(take_on(&h, &ws, &second).await),
        format!(
            "feat/auth already works in {}; a workspace takes on a worktree once",
            first.display()
        )
    );
    assert_eq!(
        h.model().workspace(&ws).unwrap().path,
        first,
        "the first one stays"
    );
}

/// A plain folder has no worktrees, so its workspaces take none on.
#[tokio::test]
async fn a_workspace_in_a_plain_folder_takes_on_no_worktree() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    let folder = h.model().projects[0].id.clone();
    let made = h
        .api("workspace.create", json!({"project": folder.as_str()}))
        .await
        .expect("n works in a folder project");
    let ws = WorkspaceId(made["id"].as_str().unwrap().to_string());
    let elsewhere = tempfile::tempdir().unwrap();
    let e = take_on(&h, &ws, elsewhere.path()).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::Refused);
    assert!(
        e.message
            .ends_with("is a plain folder, so its workspaces have no worktree"),
        "{}",
        e.message
    );
}

/// A delete removes the workspace and its tabs, and leaves the worktree and its branch on
/// disk for the agent or for git to remove.
#[tokio::test]
async fn deleting_a_workspace_leaves_its_worktree_and_branch_on_disk() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    let (root, ws) = project_with_an_untitled_workspace(&mut h).await;
    let worktree = agent_worktree(&root, "auth", "feat/auth");
    take_on(&h, &ws, &worktree).await.unwrap();

    let asked = support::api_at(
        h.socket_path(),
        "workspace.delete",
        json!({"workspace": ws.to_string()}),
    )
    .await
    .expect_err("a delete asks first");
    assert!(
        asked.message.contains(&format!(
            "The worktree at {} and its branch stay on disk.",
            worktree.display()
        )),
        "{}",
        asked.message
    );

    support::api_at(
        h.socket_path(),
        "workspace.delete",
        json!({"workspace": ws.to_string(), "yes": true}),
    )
    .await
    .expect("workspace.delete");

    assert!(h.model().workspace(&ws).is_none(), "the workspace went");
    assert!(worktree.join("README.md").is_file(), "the worktree stays");
    assert_eq!(
        git(&root, &["branch", "--list", "feat/auth"]),
        "+ feat/auth",
        "and so does its branch"
    );
}
