//! One file per API namespace. Each subcommand is one API call.
//!
//! Machine output follows principle 12: stdout carries data, stderr carries messages, and
//! a failure leaves a status of 1. So `pane read` and `api` print on stdout, while
//! "Server started" and "Config reloaded." print on stderr, and a subcommand that only
//! changed something says nothing at all.

pub mod agent;
pub mod api;
pub mod attach;
pub mod config;
pub mod events;
pub mod import;
pub mod install;
pub mod link;
pub mod machine;
pub mod open;
pub mod pane;
pub mod project;
pub mod server;
pub mod stay_awake;
pub mod tab;
pub mod workspace;

use anyhow::Context;
use domux_client::control;
use domux_core::api::{ApiError, ErrorCode};
use domux_core::names::BIN_NAME;
use serde_json::Value;
use std::io::Write;
use std::path::PathBuf;

pub fn socket() -> PathBuf {
    domux_core::paths::socket_path()
}

/// A path typed on the command line, as the full path the server needs.
///
/// The server is another process, and its directory is wherever the command that started it
/// was typed, so a relative path sent as typed would name a folder under that directory rather
/// than under this one. `.` then meant the server's directory, and `open .` answered for the
/// wrong folder with a status of 0 (decision record 0041). The path is made full against this
/// command's directory and not resolved further, because the server resolves links itself,
/// unless it is not UTF-8 as it stands.
pub fn full_path(typed: &str) -> anyhow::Result<String> {
    let full = std::path::absolute(typed).with_context(|| format!("make {typed:?} a full path"))?;
    as_text(full)
}

/// A folder typed as `host:path`, read with scp's rule: a colon before any `/`, after a host
/// that is not empty, names a machine (decision 0072). So `./a:b` and `/x/a:b` are local
/// folders, and `a:b` is `b` on the machine `a`.
///
/// The machine reads the path against its own home, which this side does not know, so it goes
/// as written, except that a relative path is relative to that home, as scp reads it: `rel`
/// goes as `~/rel`, and an empty one as `~`. `None` for a local folder.
pub fn on_machine(typed: &str) -> Option<(&str, String)> {
    let colon = typed.find(':')?;
    let (host, path) = (&typed[..colon], &typed[colon + 1..]);
    if host.is_empty() || host.contains('/') {
        return None;
    }
    let path = if path.is_empty() {
        "~".to_string()
    } else if path.starts_with('/') || path.starts_with('~') {
        path.to_string()
    } else {
        format!("~/{path}")
    };
    Some((host, path))
}

/// The `project.add` params for a folder typed on the command line: on a machine for
/// `host:path`, and otherwise the local folder, made full against this command's directory.
pub fn project_add_params(typed: &str) -> anyhow::Result<Value> {
    Ok(match on_machine(typed) {
        Some((host, path)) => serde_json::json!({ "path": path, "machine": host }),
        None => serde_json::json!({ "path": full_path(typed)? }),
    })
}

/// A full path as the text the server takes. A path reaches it as a JSON string, so a path that
/// is not UTF-8 cannot be sent, and `json!` panics on one rather than failing: such a path is
/// refused here instead, with a status of 1.
///
/// A full path keeps a `..` as it was typed, so `open ../x` typed in a directory whose name is
/// not UTF-8 is not UTF-8 either, although `x` may well be. Such a path is resolved first, and
/// the directory it resolves to is sent when its path is UTF-8. The server resolves the path it
/// is given, so the resolved path names the same directory.
fn as_text(full: PathBuf) -> anyhow::Result<String> {
    let full = match full.into_os_string().into_string() {
        Ok(text) => return Ok(text),
        Err(full) => PathBuf::from(full),
    };
    if let Some(text) = full
        .canonicalize()
        .ok()
        .and_then(|resolved| resolved.into_os_string().into_string().ok())
    {
        return Ok(text);
    }
    Err(anyhow::anyhow!(
        "{} is not valid UTF-8, which a project's path has to be",
        full.display()
    ))
}

/// The one message for a server that is not listening, so every subcommand names the same
/// state, object and next action (principle 9).
pub fn not_running() -> anyhow::Error {
    anyhow::anyhow!("The server is not running. Start it with {BIN_NAME} server start.")
}

/// Calls a method and turns transport and API errors into one message for stderr.
pub async fn call(method: &str, params: Value) -> anyhow::Result<Value> {
    answer(method, params).await?.map_err(api_error)
}

/// The server's own answer to one call: the result, or the error as the server wrote it.
///
/// `call` turns that error into a line for stderr, and loses `data` doing it. A caller that
/// needs the structured refusal reads it here instead.
async fn answer(method: &str, params: Value) -> anyhow::Result<Result<Value, ApiError>> {
    let socket = socket();
    if !control::is_live(&socket).await {
        return Err(not_running());
    }
    // The probe cannot rule out a server that dies, or closes the connection, between it and
    // this call. That one case used to reach the reader as a bare "EOF while parsing a value
    // at line 1 column 0", which names neither the state, the object nor the next action.
    let answer = control::call(&socket, method, params)
        .await
        .with_context(|| {
            format!(
                "The server did not answer {method} on {}. Run {BIN_NAME} server status.",
                socket.display()
            )
        })?;
    Ok(answer)
}

/// Calls a method that asks before it acts, and lays its question out for a reader who has
/// no screen to draw it on (principle 10).
///
/// A destructive call with no consent is refused with the whole consequence: the question in
/// `message`, and the same content in `data` as a list of what goes and a list of what stays.
/// A shell reader gets the lists, one item to a line under its label, which is the shape the
/// confirmation overlay draws, so a reader who has seen one and then the other is not told
/// two different things.
///
/// Only a subcommand that has a `--yes` flag may use this, because the last line names that
/// flag. Every other refusal still prints as one line.
pub async fn call_that_asks(method: &str, params: Value) -> anyhow::Result<Value> {
    match answer(method, params).await? {
        Ok(v) => Ok(v),
        Err(e) => Err(match question(&e) {
            // Under the same code word every other failure carries. A question laid out over
            // several lines is still a refusal, and a caller that tells refusals apart by the
            // code must not lose it on the one subcommand that lays its refusal out: without
            // this, `workspace clear`'s refusal reads `refused: ...` and `workspace delete`'s
            // does not.
            Some(text) => anyhow::anyhow!("{}: {text}", code_word(e.code)),
            None => api_error(e),
        }),
    }
}

/// The question a refusal is asking, laid out, or `None` when the refusal is not a question.
///
/// Written from `data` rather than from `message`, because `message` ends in the server's own
/// "Answer with --yes", which names a parameter rather than the flag a shell reader has. The
/// question itself is `confirmation`, the same sentence without that tail.
fn question(err: &ApiError) -> Option<String> {
    if err.code != ErrorCode::Refused {
        return None;
    }
    // `ApiError::ambiguous` puts a bare array in `data`, so this asks whatever the refusal
    // carried rather than assuming it carried an object.
    let data = err.data.as_ref()?;
    let mut text = data.get("confirmation")?.as_str()?.to_string();
    for (label, key) in [("Removes:", "removes"), ("Keeps:", "keeps")] {
        let items: Vec<&str> = data
            .get(key)
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        // A label with nothing under it would read as "this removes nothing", which is a
        // fact the server did not report (principle 4).
        if items.is_empty() {
            continue;
        }
        text.push('\n');
        text.push_str(label);
        for item in items {
            text.push_str("\n  ");
            text.push_str(item);
        }
    }
    // On the same stream as the question, because a reader who redirects one and not the
    // other must not lose the half that says how to answer it.
    text.push_str("\nRun it again with --yes.");
    Some(text)
}

/// Calls a method and reads its answer as the result type this build declares. A server
/// that answered something else is reported rather than read past, so no field the CLI
/// prints was invented here.
pub async fn call_as<T: serde::de::DeserializeOwned>(
    method: &str,
    params: Value,
) -> anyhow::Result<T> {
    let value = call(method, params).await?;
    serde_json::from_value(value).map_err(|e| {
        anyhow::anyhow!(
            "the server's answer to {method} does not match this build of {BIN_NAME}: {e}"
        )
    })
}

/// The stable code as the word the wire spells it with. Every failure the CLI prints starts
/// with it, so a script can tell a refusal from a not found without reading the sentence.
fn code_word(code: ErrorCode) -> String {
    serde_json::to_value(code)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "error".to_string())
}

/// An API error as one line: the stable code, then the server's own sentence.
fn api_error(e: ApiError) -> anyhow::Error {
    anyhow::anyhow!("{}: {}", code_word(e.code), e.message)
}

/// Whether the reader is still there. A reader that stopped reading is the normal end of
/// output, not a failure, so `events | head` and `api pane.list | head` end quietly.
#[derive(Debug, PartialEq)]
pub enum Wrote {
    Line,
    ReaderGone,
}

/// Writes one line of data. Rust ignores SIGPIPE, so a write to a pipe whose reader has gone
/// returns `BrokenPipe` and `println!` turns that into a panic and a status of 101. Every
/// line of data the CLI prints goes through here instead.
pub fn write_line(out: &mut impl Write, text: &str) -> anyhow::Result<Wrote> {
    match writeln!(out, "{text}").and_then(|()| out.flush()) {
        Ok(()) => Ok(Wrote::Line),
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(Wrote::ReaderGone),
        Err(e) => Err(anyhow::Error::new(e).context("write to stdout")),
    }
}

/// One line of data on stdout.
pub fn print_line(text: &str) -> anyhow::Result<()> {
    write_line(&mut std::io::stdout().lock(), text)?;
    Ok(())
}

/// Where the shell that runs us lives, from the variables the server sets in every pane.
pub mod location {
    pub fn pane_from_env() -> Option<String> {
        var("DOMUX_PANE")
    }
    pub fn tab_from_env() -> Option<String> {
        var("DOMUX_TAB")
    }
    pub fn workspace_from_env() -> Option<String> {
        var("DOMUX_WORKSPACE")
    }

    /// An empty variable is no answer at all, so it reads as absent rather than as a name
    /// no object has.
    fn var(name: &str) -> Option<String> {
        std::env::var(name).ok().filter(|s| !s.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_machine_sends_a_tilde_path_as_written() {
        assert_eq!(
            on_machine("devbox:~/a"),
            Some(("devbox", "~/a".to_string()))
        );
    }

    #[test]
    fn on_machine_sends_a_full_path_as_written() {
        assert_eq!(
            on_machine("devbox:/abs"),
            Some(("devbox", "/abs".to_string()))
        );
    }

    #[test]
    fn on_machine_reads_a_relative_path_against_the_machines_home() {
        assert_eq!(
            on_machine("devbox:rel/x"),
            Some(("devbox", "~/rel/x".to_string()))
        );
    }

    #[test]
    fn on_machine_reads_a_host_alone_as_its_home() {
        assert_eq!(on_machine("devbox:"), Some(("devbox", "~".to_string())));
    }

    #[test]
    fn on_machine_leaves_a_colon_after_a_slash_local() {
        assert_eq!(on_machine("./a:b"), None);
        assert_eq!(on_machine("/x/a:b"), None);
    }

    #[test]
    fn on_machine_reads_a_colon_before_any_slash_as_a_host() {
        assert_eq!(on_machine("a:b"), Some(("a", "~/b".to_string())));
    }

    #[test]
    fn on_machine_leaves_a_path_without_a_host_local() {
        assert_eq!(on_machine(":b"), None);
        assert_eq!(on_machine("code/app"), None);
    }

    /// A writer that fails every write with the kind it was made with.
    struct Failing(std::io::ErrorKind);

    impl Write for Failing {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::new(self.0, "no"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_reader_that_went_away_ends_the_output_rather_than_failing() {
        let mut gone = Failing(std::io::ErrorKind::BrokenPipe);
        assert_eq!(write_line(&mut gone, "{}").unwrap(), Wrote::ReaderGone);
    }

    #[test]
    fn any_other_write_failure_is_still_a_failure() {
        let mut full = Failing(std::io::ErrorKind::StorageFull);
        let e = write_line(&mut full, "{}").unwrap_err();
        assert!(format!("{e:#}").contains("write to stdout"), "{e:#}");
    }

    fn refused(data: Value) -> ApiError {
        ApiError {
            code: ErrorCode::Refused,
            message: "Delete workspace-1? Answer with --yes".to_string(),
            data: Some(data),
        }
    }

    #[test]
    fn a_question_prints_its_lists_under_their_own_labels() {
        let e = refused(serde_json::json!({
            "confirmation": "Delete workspace-1? It goes.",
            "removes": ["the worktree", "its local branch"],
            "keeps": ["the remote branch"],
        }));
        assert_eq!(
            question(&e).unwrap(),
            "Delete workspace-1? It goes.\n\
             Removes:\n  the worktree\n  its local branch\n\
             Keeps:\n  the remote branch\n\
             Run it again with --yes."
        );
    }

    /// A label with nothing under it would read as "this removes nothing", which is a fact
    /// the server did not report. No method in this build sends an empty list, so this is
    /// the only place the case can be reached: the test goes where the input can.
    #[test]
    fn a_list_the_server_left_empty_gets_no_label() {
        let e = refused(serde_json::json!({
            "confirmation": "Delete workspace-1? It goes.",
            "removes": [],
            "keeps": ["the remote branch"],
        }));
        assert_eq!(
            question(&e).unwrap(),
            "Delete workspace-1? It goes.\n\
             Keeps:\n  the remote branch\n\
             Run it again with --yes."
        );
    }

    #[test]
    fn a_refusal_that_asks_nothing_is_not_a_question() {
        let mut e = refused(Value::Null);
        e.data = None;
        assert_eq!(question(&e), None);
    }

    /// `ApiError::ambiguous` puts a bare array in `data`, so the lookup has to survive data
    /// that is not an object at all.
    #[test]
    fn an_ambiguous_answer_is_not_a_question() {
        let mut e = refused(serde_json::json!(["w_1", "w_2"]));
        e.code = ErrorCode::Ambiguous;
        assert_eq!(question(&e), None);
    }

    /// Only a refusal asks. Nothing in this build sends a confirmation under another code,
    /// and the CLI reads whatever the socket sends it, so the code is checked rather than
    /// inferred from the shape of `data`.
    #[test]
    fn a_confirmation_under_another_code_is_not_a_question() {
        let mut e = refused(serde_json::json!({
            "confirmation": "Delete workspace-1? It goes.",
            "removes": ["the worktree"],
            "keeps": ["the remote branch"],
        }));
        e.code = ErrorCode::NotFound;
        assert_eq!(question(&e), None);
    }

    /// A path reaches the server as a JSON string, and `json!` panics on a path it cannot
    /// write as one.
    #[test]
    fn a_full_path_that_is_not_utf8_is_refused_rather_than_sent() {
        use std::os::unix::ffi::OsStringExt;
        let full = PathBuf::from(std::ffi::OsString::from_vec(b"/home/u/caf\xe9".to_vec()));
        assert_eq!(
            as_text(full).unwrap_err().to_string(),
            "/home/u/caf\u{fffd} is not valid UTF-8, which a project's path has to be"
        );
        assert_eq!(
            as_text(PathBuf::from("/home/u/cafe")).unwrap(),
            "/home/u/cafe"
        );
    }

    /// `std::path::absolute` keeps `..` as it was typed, so `open ../x` typed in a directory
    /// whose name is not UTF-8 made a full path that is not UTF-8 either, although the
    /// directory it names is. Such a path is resolved, and sent resolved when it can be.
    #[test]
    fn a_full_path_that_is_utf8_once_resolved_is_sent_resolved() {
        use std::os::unix::ffi::OsStringExt;
        let tmp = tempfile::tempdir().unwrap();
        let odd = tmp
            .path()
            .join(std::ffi::OsString::from_vec(b"caf\xe9".to_vec()));
        // A file system that refuses a name that is not UTF-8, as APFS does, cannot be typed
        // in such a directory.
        if std::fs::create_dir(&odd).is_err() {
            return;
        }
        let beside = tmp.path().join("x");
        std::fs::create_dir(&beside).unwrap();

        let resolved = beside.canonicalize().unwrap();
        assert_eq!(
            as_text(odd.join("..").join("x")).unwrap(),
            resolved.to_str().unwrap()
        );
        // The directory itself, and a path that is not there, resolve to nothing that can be
        // sent, and are refused.
        for refused in [odd.clone(), odd.join("..").join("gone")] {
            let said = as_text(refused).unwrap_err().to_string();
            assert!(
                said.ends_with(" is not valid UTF-8, which a project's path has to be"),
                "{said}"
            );
        }
    }

    #[test]
    fn a_line_that_was_written_says_so() {
        let mut out = Vec::new();
        assert_eq!(write_line(&mut out, "one").unwrap(), Wrote::Line);
        assert_eq!(String::from_utf8(out).unwrap(), "one\n");
    }
}
