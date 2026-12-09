//! The local side of a link (decision 0069): connecting to each machine, what its frames do to
//! the copy, the calls this server sends over it, the input held behind them, and the machine
//! panes it watches. The state is the core's; this is the part of `impl Core` that keeps it.

use super::*;

impl Core {
    /// Every machine whose link is down and due, and every machine not tried since this server
    /// started, connects in the background. The copy from the state file is on screen from
    /// the start, before any link is live (decision 0069).
    pub(super) fn connect_due_links(&mut self) {
        let now = self.deps.clock.now();
        let due: Vec<String> = self
            .model
            .machines
            .iter()
            .map(|r| r.host.clone())
            .filter(|host| match self.links.runtimes.get(host) {
                None => true,
                Some(runtime) => {
                    runtime.state == LinkState::Down && runtime.next_at.is_some_and(|at| at <= now)
                }
            })
            .collect();
        for host in due {
            self.connect(&host, false);
        }
    }

    /// Connects to `host`. A foreground connect is one the user asked for: ssh runs without
    /// `BACKGROUND_ENV`, and what it prints shows as toasts.
    pub fn connect(&mut self, host: &str, foreground: bool) {
        self.connect_carrying(host, foreground, None);
    }

    /// `connect`, answering `waiter` once the link is live, or with the reason it is not. A
    /// link that is already live answers at once, and an attempt in flight is joined, unless
    /// it is a background attempt and this one is not: that one ends and a foreground attempt
    /// takes its place.
    pub(super) fn connect_carrying(
        &mut self,
        host: &str,
        foreground: bool,
        waiter: Option<JobReply>,
    ) {
        let refuse = |waiter: Option<JobReply>, error: ApiError| {
            if let Some(waiter) = waiter {
                let _ = waiter.tx.send(Response::err(waiter.id, error));
            }
        };
        let Some(machine) = self.model.machine(host).cloned() else {
            refuse(waiter, domux_core::model::machine::not_a_machine(host));
            return;
        };
        if self.upgrade.is_some() {
            refuse(
                waiter,
                ApiError::busy("the server is upgrading; try again once it has"),
            );
            return;
        }
        let runtime = self.links.runtime(host);
        match runtime.state {
            // Before its first tree a live link has nothing to count yet, so the caller waits
            // with the others for it.
            LinkState::Live => {
                match runtime.first_tree {
                    FirstTree::Waiting => runtime.waiters.extend(waiter),
                    FirstTree::Read => {
                        if let Some(waiter) = waiter {
                            self.answer_with_machine(waiter, host);
                        }
                    }
                    FirstTree::Unreadable => {
                        refuse(waiter, ApiError::unavailable(unreadable_tree(host)));
                    }
                }
                return;
            }
            LinkState::Connecting if runtime.foreground || !foreground => {
                runtime.waiters.extend(waiter);
                return;
            }
            _ => {}
        }
        // The attempt this one replaces, if any, ends here: its task kills its ssh.
        drop(runtime.end_attempt());
        let attempt = self.links.next_attempt();
        let runtime = self.links.runtime(host);
        runtime.attempt = attempt;
        runtime.state = LinkState::Connecting;
        runtime.first_tree = FirstTree::Waiting;
        runtime.foreground = foreground;
        runtime.next_at = None;
        runtime.said_why = false;
        runtime.waiters.extend(waiter);
        self.pending_events.push(Event::MachineState {
            machine: host.to_string(),
            state: LinkState::Connecting,
        });
        self.view_dirty = true;
        match self.deps.links.spawn(&machine, !foreground) {
            Ok(transport) => {
                let (tx, rx) = mpsc::channel(crate::machine::LINK_QUEUE);
                let task = tokio::spawn(crate::machine::run(
                    host.to_string(),
                    attempt,
                    transport,
                    rx,
                    self.core_tx.clone(),
                ));
                let runtime = self.links.runtime(host);
                runtime.tx = Some(tx);
                runtime.child_task = Some(task);
            }
            Err(e) => self.link_ended(host, attempt, Some(e.to_string())),
        }
    }

    /// Answers a call with the machine as `machine.list` reports it.
    pub(super) fn answer_with_machine(&self, waiter: JobReply, host: &str) {
        let response = match api::machine::info(&self.model, &self.links, host) {
            Some(info) => match serde_json::to_value(info) {
                Ok(value) => Response::ok(waiter.id, value),
                Err(e) => Response::err(waiter.id, ApiError::internal(e.to_string())),
            },
            None => Response::err(waiter.id, domux_core::model::machine::not_a_machine(host)),
        };
        let _ = waiter.tx.send(response);
    }

    /// A line ssh printed. It is kept as the reason a failure gives, and a foreground attempt
    /// shows it as a toast while it connects, after the host. A background attempt shows
    /// nothing, so a machine that is asleep does not toast on every retry.
    ///
    /// ssh's own sign-off, such as `Connection closed by UNKNOWN port 65535`, says only that
    /// the connection ended, so it does not replace a line of this attempt that said why: a
    /// ProxyCommand that fails prints its reason before it.
    pub(super) fn link_line(&mut self, host: &str, attempt: u64, line: String) {
        let now = self.deps.clock.now();
        let Some(runtime) = self.links.current(host, attempt) else {
            return;
        };
        let sign_off = domux_core::machine::ssh_sign_off(&line);
        if sign_off && runtime.said_why {
            return;
        }
        runtime.said_why |= !sign_off;
        let toast = runtime.foreground && runtime.state == LinkState::Connecting;
        runtime.last_line = Some(line.clone());
        if toast {
            self.toast = Some(crate::toast::Toast::new(with_host(host, &line), now));
            self.view_dirty = true;
        }
    }

    /// The machine said a hello this build reads: the link is live and the machine is told the
    /// colours of the terminal used last. The callers waiting on the connect are answered with
    /// the first tree, which the machine sends next, so the answer counts its projects.
    pub(super) fn link_opened(&mut self, host: &str, attempt: u64, hello: &LinkHello) {
        let now = self.deps.clock.now();
        let colours = self
            .model
            .most_recent_client()
            .and_then(|id| self.model.client(&id))
            .map(|view| view.caps.colors.clone());
        let Some(runtime) = self.links.current(host, attempt) else {
            return;
        };
        tracing::info!(
            "the link to {host} is live, to {} {}",
            domux_core::names::PRODUCT_NAME,
            hello.version
        );
        runtime.state = LinkState::Live;
        runtime.hello = Some(hello.clone());
        // `failures` stays until the link has stayed live (`link_ended`): a machine that says
        // hello and fails at once must not be tried again on every tick.
        runtime.live_since = None;
        runtime.tree_unreadable = false;
        runtime.unreadable_said = false;
        runtime.next_at = None;
        runtime.start_calls();
        // A line from the connect is not a reason for anything that happens after it.
        runtime.last_line = None;
        if let (Some(tx), Some(colours)) = (&runtime.tx, colours) {
            let _ = tx.try_send(FromLocal::Colours(colours));
        }
        let foreground = runtime.foreground;
        self.pending_events.push(Event::MachineState {
            machine: host.to_string(),
            state: LinkState::Live,
        });
        if foreground {
            self.toast = Some(crate::toast::Toast::new(
                format!("Connected to {host}"),
                now,
            ));
        }
        self.view_dirty = true;
    }

    /// Tells every live link the colours a client's terminal answered with, so a program on a
    /// machine that asks for them gets this machine's (decision 0069). A client whose terminal
    /// has not answered yet has nothing to say.
    pub(super) fn colours_to_links(&self, colours: &domux_core::theme::TerminalColors) {
        if *colours == domux_core::theme::TerminalColors::default() {
            return;
        }
        for runtime in self.links.runtimes.values() {
            if runtime.state != LinkState::Live {
                continue;
            }
            if let Some(tx) = &runtime.tx {
                let _ = tx.try_send(FromLocal::Colours(colours.clone()));
            }
        }
    }

    /// A message from a live link.
    pub(super) fn link_in(&mut self, host: &str, attempt: u64, msg: FromMachine) {
        let live = self
            .links
            .current(host, attempt)
            .is_some_and(|runtime| runtime.state == LinkState::Live);
        if !live {
            return;
        }
        match msg {
            FromMachine::Tree(tree) => {
                let taken = self
                    .links
                    .current(host, attempt)
                    .and_then(|runtime| runtime.take_tree(tree));
                if let Some(tree) = taken {
                    self.apply_link_tree(host, &tree);
                }
                self.answer_waiters(host, attempt);
            }
            FromMachine::Screen { pane, bytes } => self.machine_screen(host, &pane, &bytes),
            FromMachine::Output { pane, bytes } => self.machine_output(host, &pane, &bytes),
            FromMachine::FocusRequest(request) => self.machine_focus_request(host, &request),
            FromMachine::Reply(reply) => self.machine_reply(host, reply),
            // A second hello says nothing new.
            FromMachine::Hello(_) => {}
        }
    }

    /// The local id of the pane `host` calls `theirs`, while this server's link to `host`
    /// watches it. A message about any other pane is late, and is dropped.
    pub(super) fn watched_machine_pane(&self, host: &str, theirs: &str) -> Option<PaneId> {
        let pane = PaneId(self.model.local_id(host, theirs)?);
        let runtime = self.links.runtimes.get(host)?;
        runtime.watched.contains_key(&pane).then_some(pane)
    }

    /// A watched pane's screen: it replaces whatever this server drew for the pane, in a fresh
    /// emulator at the pane's size, and the output that follows is fed on top of it.
    pub(super) fn machine_screen(&mut self, host: &str, theirs: &str, bytes: &[u8]) {
        let Some(pane) = self.watched_machine_pane(host, theirs) else {
            return;
        };
        let (fg, bg) = self.default_colors();
        let scrollback = self.config.config.terminal.scrollback;
        let Some(rt) = self.panes.get_mut(&pane) else {
            return;
        };
        match new_pane_emulator(rt.size(), scrollback, fg, bg) {
            Ok(emulator) => rt.emulator = emulator,
            Err(e) => {
                tracing::error!(pane = %pane, "emulator: {e}");
                return;
            }
        }
        rt.feed(bytes);
        // A screen is a state, not an event: a bell in it rang before the watch, and a
        // clipboard write in it is not a new copy.
        rt.emulator.take_bell();
        rt.emulator.take_clipboard();
        rt.awaiting_screen = false;
    }

    /// A watched pane's output, fed to this server's emulator as a local pane's is. Output that
    /// arrives before the pane's screen is dropped, because the screen holds it.
    pub(super) fn machine_output(&mut self, host: &str, theirs: &str, bytes: &[u8]) {
        let Some(pane) = self.watched_machine_pane(host, theirs) else {
            return;
        };
        let (bell, clipboard) = match self.panes.get_mut(&pane) {
            Some(rt) if !rt.awaiting_screen => {
                rt.feed(bytes);
                (rt.emulator.take_bell(), rt.emulator.take_clipboard())
            }
            _ => (false, Vec::new()),
        };
        if bell {
            self.bell(&pane);
        }
        // A program on the machine that writes the clipboard writes the clipboard here, through
        // the same path as a local pane's write (decision 0070).
        for text in clipboard {
            self.clipboard_from_pane(&pane, text);
        }
    }

    /// A program in a watched pane asked to move the focus out of itself. The view is here, so
    /// the move is made here: the client used last among those whose focused pane it is runs
    /// `focus.<dir>` with the pane named, through the one handler, so decision 0054's rule
    /// holds for it as for a program in a local pane.
    pub(super) fn machine_focus_request(&mut self, host: &str, request: &FocusRequest) {
        let Some(pane) = self.watched_machine_pane(host, &request.pane) else {
            return;
        };
        let Some(client) = self
            .model
            .clients
            .iter()
            .filter(|view| self.focused_pane(&view.id).as_ref() == Some(&pane))
            .max_by_key(|view| view.last_active_seq)
            .map(|view| view.id.clone())
        else {
            return;
        };
        let params = domux_core::api::FocusStepParams {
            pane: Some(pane.to_string()),
            client: Some(client.clone()),
        };
        let method = match request.dir {
            FocusDir::Left => Method::FocusLeft(params),
            FocusDir::Right => Method::FocusRight(params),
            FocusDir::Up => Method::FocusUp(params),
            FocusDir::Down => Method::FocusDown(params),
            FocusDir::Last => Method::FocusLast(params),
        };
        if let Err(e) = self.dispatch(method, Some(client)) {
            tracing::debug!(pane = %pane, "a focus request from {host} moved nothing: {}", e.message);
        }
    }

    /// A tree arrived on a live link: from here the copy holds the machine's projects, and every
    /// caller waiting on the connect is answered. A tree the model refused still answers them,
    /// with the copy it kept, rather than leaving them waiting on a tree that may not come.
    pub(super) fn answer_waiters(&mut self, host: &str, attempt: u64) {
        let now = self.deps.clock.now();
        let Some(runtime) = self.links.current(host, attempt) else {
            return;
        };
        runtime.live_since.get_or_insert(now);
        runtime.first_tree = FirstTree::Read;
        for waiter in std::mem::take(&mut runtime.waiters) {
            self.answer_with_machine(waiter, host);
        }
    }

    /// A tree of a live link could not be read. The link stays up and the copy stays as the
    /// last tree left it, and `tree_not_read` says so. When it was the first tree, every caller
    /// waiting on the connect is refused, rather than left waiting for a tree that comes only
    /// after the next change on the machine.
    pub(super) fn link_tree_unreadable(&mut self, host: &str, attempt: u64) {
        let Some(runtime) = self.links.current(host, attempt) else {
            return;
        };
        if runtime.state != LinkState::Live {
            return;
        }
        if runtime.first_tree == FirstTree::Waiting {
            runtime.first_tree = FirstTree::Unreadable;
            runtime.refuse_waiters(&ApiError::unavailable(unreadable_tree(host)));
        }
        self.tree_not_read(host);
    }

    /// The copy of `host` no longer follows the machine, because a tree could not be read or
    /// applied: `machine list` says why under the machine, and a toast says it once per attempt.
    /// The next tree that applies takes the sentence away.
    pub(super) fn tree_not_read(&mut self, host: &str) {
        let now = self.deps.clock.now();
        let Some(runtime) = self.links.runtimes.get_mut(host) else {
            return;
        };
        let sentence = unreadable_tree(host);
        runtime.last_line = Some(sentence.clone());
        runtime.tree_unreadable = true;
        if !std::mem::replace(&mut runtime.unreadable_said, true) {
            self.toast = Some(crate::toast::Toast::new(sentence, now));
        }
        self.view_dirty = true;
    }

    /// Swaps the copy of `host` for `tree`. A tree the model refuses leaves the copy as it was
    /// and the link up, and the next tree replaces it.
    pub(super) fn apply_machine_tree(
        &mut self,
        host: &str,
        tree: &domux_core::machine::tree::Tree,
    ) {
        let applied = match self.model.apply_tree(host, tree) {
            Ok(applied) => applied,
            Err(e) => {
                tracing::warn!(
                    "a tree from {host} was refused, so the copy is kept: {}",
                    e.message
                );
                self.tree_not_read(host);
                return;
            }
        };
        if let Some(runtime) = self.links.runtimes.get_mut(host) {
            if std::mem::take(&mut runtime.tree_unreadable) {
                runtime.last_line = None;
                self.view_dirty = true;
            }
        }
        for (key, fact) in applied.facts {
            let changed = shown(self.facts.get(&key)) != shown(fact.as_ref());
            let present = fact.is_some();
            self.facts.set(key.clone(), fact);
            if changed {
                self.pending_events
                    .push(Event::FactUpdated { key, present });
                self.view_dirty = true;
            }
        }
        for pane in &applied.gone_panes {
            if let Some(mut runtime) = self.panes.remove(pane) {
                runtime.pty.kill();
            }
            self.pane_started_at.remove(pane);
        }
        self.pending_events.extend(applied.events);
        if applied.changed {
            let moved = api::project::reseat_stranded_clients(&mut self.model);
            self.pending_events.extend(moved);
            self.view_dirty = true;
        }
    }

    /// The attempt ended. A link that stayed live for `STAYED_LIVE` after its first tree is
    /// tried again on the next tick; any other end is one more failure, and waits
    /// `retry_delay`, longer after each one. Every caller waiting on the connect
    /// is told why, and a foreground attempt says it in a toast too.
    pub(super) fn link_ended(&mut self, host: &str, attempt: u64, reason: Option<String>) {
        let now = self.deps.clock.now();
        let Some(runtime) = self.links.current(host, attempt) else {
            return;
        };
        let was_live = runtime.state == LinkState::Live;
        let stayed = was_live
            && runtime.live_since.is_some_and(|since| {
                now.signed_duration_since(since)
                    .to_std()
                    .is_ok_and(|live| live >= crate::machine::STAYED_LIVE)
            });
        runtime.live_since = None;
        runtime.state = LinkState::Down;
        runtime.tx = None;
        runtime.child_task = None;
        // The machine forgets what this link watched. A pane on screen keeps the last screen it
        // was sent, and the next live link watches it again from a fresh one.
        runtime.watched.clear();
        runtime.areas.clear();
        if reason.is_some() {
            runtime.last_line = reason;
        }
        if was_live {
            runtime.foreground = false;
        }
        if stayed {
            runtime.failures = 0;
            runtime.next_at = Some(now);
        } else {
            runtime.failures = runtime.failures.saturating_add(1);
            let wait = domux_core::machine::retry_delay(runtime.failures);
            runtime.next_at = Some(now + chrono::Duration::from_std(wait).unwrap_or_default());
        }
        let said = match &runtime.last_line {
            Some(line) => format!(
                "{host} could not be reached: {}",
                crate::machine::after_host(host, line)
            ),
            None => format!("{host} could not be reached"),
        };
        runtime.refuse_waiters(&ApiError::unavailable(said.clone()));
        // The machine forgets this link's calls with it, so none of them will be answered.
        let unanswered = not_connected(host, runtime.last_line.as_deref());
        let (calls, dropped) = runtime.abandon_calls();
        let toast = runtime.foreground && !was_live;
        match (was_live, stayed) {
            (true, true) => tracing::info!("the link to {host} ended, so it is tried again"),
            (true, false) => tracing::info!(
                "the link to {host} ended before it had been live for {} seconds, so it is tried again after a wait",
                crate::machine::STAYED_LIVE.as_secs()
            ),
            (false, _) => tracing::info!("{said}"),
        }
        self.pending_events.push(Event::MachineState {
            machine: host.to_string(),
            state: LinkState::Down,
        });
        if toast {
            self.toast = Some(crate::toast::Toast::new(said, now));
        }
        self.abandoned(host, calls, dropped, &unanswered);
        self.view_dirty = true;
    }

    /// Answers the calls a link took with it, and says in a toast that the input held behind
    /// them was dropped.
    pub(super) fn abandoned(
        &mut self,
        host: &str,
        calls: Vec<PendingCall>,
        dropped: bool,
        error: &ApiError,
    ) {
        if dropped {
            self.toast = Some(crate::toast::Toast::new(
                format!("{host} is not connected, so the input waiting for it was dropped"),
                self.deps.clock.now(),
            ));
            self.view_dirty = true;
        }
        for call in calls {
            self.answer_call(call, Err(error.clone()));
        }
    }

    /// Forgets `host`'s link: its attempt ends, and every caller waiting on it is answered with
    /// `error`, as when a link ends. Answers the link task, which kills ssh on its own.
    pub(super) fn drop_link(
        &mut self,
        host: &str,
        error: &ApiError,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let mut runtime = self.links.runtimes.remove(host)?;
        runtime.refuse_waiters(error);
        let (calls, dropped) = runtime.abandon_calls();
        self.abandoned(host, calls, dropped, error);
        runtime.end_attempt()
    }

    /// Swaps the copy of `host` for a tree the link no longer holds back, and records each of
    /// its tabs' focus and zoom as the machine's, so `sync_machine_focus` sends none of them
    /// back.
    pub(super) fn apply_link_tree(&mut self, host: &str, tree: &domux_core::machine::tree::Tree) {
        self.apply_machine_tree(host, tree);
        let focus = self.machine_tab_focus(host);
        if let Some(runtime) = self.links.runtimes.get_mut(host) {
            runtime.focus = focus;
        }
    }

    /// The focused and zoomed pane of every tab of `host` in the copy.
    pub(super) fn machine_tab_focus(&self, host: &str) -> HashMap<TabId, (PaneId, Option<PaneId>)> {
        self.model
            .projects
            .iter()
            .filter(|p| p.machine.as_deref() == Some(host))
            .flat_map(|p| p.workspaces.iter())
            .flat_map(|w| w.tabs.iter())
            .map(|t| (t.id.clone(), (t.focused.clone(), t.zoomed.clone())))
            .collect()
    }

    /// Applies each tree a link kept back while no focus or zoom is in flight on it: a seen has
    /// no reply, and one the machine had nothing to change for sends no tree after it.
    pub(super) fn apply_settled_trees(&mut self) {
        let settled: Vec<(String, domux_core::machine::tree::Tree)> = self
            .links
            .runtimes
            .iter_mut()
            .filter(|(_, runtime)| runtime.state == LinkState::Live)
            .filter_map(|(host, runtime)| runtime.settled_tree().map(|tree| (host.clone(), tree)))
            .collect();
        for (host, tree) in settled {
            self.apply_link_tree(&host, &tree);
        }
    }

    /// Runs the input that has waited longer than `HOLD_LIMIT` for a machine's answer: a slow
    /// machine must not keep the keys from a pane for good.
    pub(super) fn release_stale_holds(&mut self) {
        let now = self.deps.clock.now();
        let stale: Vec<String> = self
            .links
            .runtimes
            .iter()
            .filter(|(_, runtime)| runtime.hold_expired(now))
            .map(|(host, _)| host.clone())
            .collect();
        for host in stale {
            self.release_held(&host, true);
        }
    }

    /// Sends a call to its machine's handler, with the caller's answer to come with the reply.
    pub(super) fn send_forwarded(&mut self, call: Forwarded, reply: Option<JobReply>) {
        let pending = PendingCall {
            reply,
            client: call.client,
            follow_up: call.follow_up,
            moves_input: call.moves_input,
            ahead: false,
        };
        // An upgrade drops the links, so a call sent now would only be refused by it.
        if self.upgrade.is_some() {
            let busy = ApiError::busy("the server is upgrading; try again once it has");
            self.answer_call(pending, Err(busy));
            return;
        }
        self.send_call(&call.host, &call.method, call.params, pending);
    }

    /// Sends one call over `host`'s link, or answers it with the reason it could not go.
    pub(super) fn send_call(
        &mut self,
        host: &str,
        method: &str,
        params: serde_json::Value,
        call: PendingCall,
    ) {
        let sent = match self.links.runtimes.get_mut(host) {
            Some(runtime) => runtime.call(host, method, params, call),
            None => Err(Box::new((call, not_connected(host, None)))),
        };
        if let Err(refused) = sent {
            let (call, error) = *refused;
            self.answer_call(call, Err(error));
        }
    }

    /// A machine answered a call: the result in local ids, what the handler would have done here
    /// for the calling client, and the answer. When it was the last call in flight, the tree
    /// kept back is applied and the input held behind the calls runs.
    pub(super) fn machine_reply(&mut self, host: &str, reply: LinkReply) {
        let Some(runtime) = self.links.runtimes.get_mut(host) else {
            return;
        };
        let Some(call) = runtime.calls.remove(&reply.seq) else {
            return;
        };
        let settled = runtime.settled_tree();
        let quiet = !runtime.holds_input();
        if let Some(tree) = settled {
            self.apply_link_tree(host, &tree);
        }
        let result = match (reply.response.result, reply.response.error) {
            (_, Some(error)) => Err(error),
            (Some(mut value), None) => self.model.ids_to_local(host, &mut value).map(|()| value),
            (None, None) => Err(ApiError::internal(format!(
                "{host} answered a call with neither a result nor an error"
            ))),
        };
        if let (Ok(value), Some(client)) = (&result, &call.client) {
            self.follow_up(call.follow_up, client, value);
        }
        self.answer_call(call, result);
        if quiet {
            self.release_held(host, false);
        }
    }

    /// What a handler does here for the calling client once its machine has answered.
    pub(super) fn follow_up(
        &mut self,
        follow_up: FollowUp,
        client: &ClientId,
        value: &serde_json::Value,
    ) {
        match follow_up {
            FollowUp::None => {}
            FollowUp::SelectTab => {
                let Some(tab) = value
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|id| id.parse::<TabId>().ok())
                else {
                    return;
                };
                let workspace = self.model.workspace_of_tab(&tab).map(|w| w.id.clone());
                let here = self.model.client(client).map(|view| view.workspace.clone());
                if workspace.is_none() || workspace != here {
                    return;
                }
                match self.model.select_tab(client, &tab) {
                    Ok(events) => {
                        self.pending_events.extend(events);
                        self.view_dirty = true;
                    }
                    Err(e) => tracing::debug!("the new tab {tab} was not selected: {}", e.message),
                }
            }
            FollowUp::SayCreated => {
                if let Some(handle) = value.get("handle").and_then(serde_json::Value::as_str) {
                    self.set_pill(Some(client), api::workspace::created_pill(handle), true);
                }
            }
            FollowUp::SayCleared => {
                if let Some(name) = value.get("name").and_then(serde_json::Value::as_str) {
                    self.set_pill(Some(client), api::workspace::cleared_pill(name), true);
                }
            }
        }
    }

    /// Answers a call to a machine: its caller, or, for a key and for a focus or zoom the core
    /// sent, a failure in the client's hint row and as a red pill, as a key's job does.
    pub(super) fn answer_call(
        &mut self,
        call: PendingCall,
        result: Result<serde_json::Value, ApiError>,
    ) {
        if call.reply.is_none() {
            if let Err(e) = &result {
                self.set_pill(call.client.as_ref(), e.message.clone(), false);
            }
        }
        self.answer(result, call.reply, call.client);
    }

    /// Runs the input held for `host`'s panes, in order. The panes the calls made are watched
    /// first, so a key typed into one of them reaches it. With `give_up`, the calls in flight
    /// hold no more input and a toast says the input went without waiting.
    pub(super) fn release_held(&mut self, host: &str, give_up: bool) {
        let held = match self.links.runtimes.get_mut(host) {
            Some(runtime) if !runtime.held.is_empty() => runtime.release(give_up),
            _ => return,
        };
        if give_up {
            self.toast = Some(crate::toast::Toast::new(
                format!(
                    "{host} has not answered for {} seconds, so the input waiting for it was sent",
                    crate::machine::HOLD_LIMIT.as_secs()
                ),
                self.deps.clock.now(),
            ));
            self.view_dirty = true;
        }
        self.sync_machine_watches();
        let mut dropped = None;
        for input in held {
            if let Err(why) = self.let_go(host, input) {
                dropped = Some(why);
            }
        }
        if let Some(why) = dropped {
            self.toast = Some(crate::toast::Toast::new(why, self.deps.clock.now()));
            self.view_dirty = true;
        }
    }

    /// Sends one held key or paste to the focused pane of the tab it was typed in, as that tab
    /// stands now. It is not routed again: the leader, a box or a tab switch that came after it
    /// does not change where it goes. A click is dropped, because the screen it was aimed at has
    /// moved, and so is input for a tab that is gone. Answers why it was dropped.
    pub(super) fn let_go(&mut self, host: &str, input: HeldInput) -> Result<(), String> {
        let HeldInput { client, tab, msg } = input;
        let gone = || {
            format!("The tab typed in while waiting for {host} is gone, so that input was dropped")
        };
        let pane = match self.model.machine_of_tab(&tab) == Some(host) {
            true => self.model.tab(&tab).map(|t| t.focused.clone()),
            false => None,
        };
        let bytes = match (&msg, &pane) {
            (ClientMsg::Mouse { .. }, _) => {
                // The gesture the click was part of is over: a drag or a release after it
                // must not go to the pane its press was meant for.
                if let Some(conn) = self.clients.get_mut(&client) {
                    conn.reported_press = None;
                    conn.selecting = None;
                }
                return Err(format!(
                    "A click made while waiting for {host} was dropped; click again"
                ));
            }
            (ClientMsg::Scroll { .. }, _) => {
                return Err(format!(
                    "Scrolling done while waiting for {host} was dropped; scroll again"
                ));
            }
            (ClientMsg::Key(key), Some(pane)) => {
                self.encode_for(pane, |e, out| e.encode_key(key, out))
            }
            (ClientMsg::Paste(text), Some(pane)) => {
                self.encode_for(pane, |e, out| e.encode_paste(text, out))
            }
            (ClientMsg::Key(_) | ClientMsg::Paste(_), None) => return Err(gone()),
            _ => return Ok(()),
        };
        let Some(pane) = pane else {
            return Err(gone());
        };
        let bytes = bytes.map_err(|e| {
            format!("The input typed while waiting for {host} could not be encoded, so it was dropped: {e}")
        })?;
        self.model.touch_client(&client);
        self.write_held(host, &pane, &bytes);
        self.seen_by_input(&pane);
        self.view_dirty = true;
        Ok(())
    }

    /// Encodes input for `pane` with its emulator. A pane no client shows now has none, so a
    /// fresh one encodes it, with the modes a program starts in. Answers why when that fresh
    /// emulator could not be made.
    pub(super) fn encode_for(
        &mut self,
        pane: &PaneId,
        encode: impl FnOnce(&mut dyn Emulator, &mut Vec<u8>),
    ) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        match self.panes.get_mut(pane) {
            Some(rt) => encode(&mut rt.emulator, &mut out),
            None => {
                let (fg, bg) = self.default_colors();
                let mut emulator = new_pane_emulator(Size { cols: 80, rows: 24 }, 0, fg, bg)
                    .map_err(|e| e.to_string())?;
                encode(&mut emulator, &mut out);
            }
        }
        Ok(out)
    }

    /// Writes held input to a machine's pane: through its runtime when a client shows it, and
    /// straight over the link when none does.
    pub(super) fn write_held(&mut self, host: &str, pane: &PaneId, bytes: &[u8]) {
        if self.panes.contains_key(pane) {
            self.type_into(pane, bytes);
            return;
        }
        let (Some(theirs), Some(runtime)) = (
            self.model.machine_id(host, pane.as_str()),
            self.links.runtimes.get(host),
        ) else {
            return;
        };
        let sent = runtime.tx.as_ref().is_some_and(|tx| {
            tx.try_send(FromLocal::Input {
                pane: theirs,
                bytes: bytes.to_vec(),
            })
            .is_ok()
        });
        if sent && !bytes.is_empty() {
            self.note_input();
        }
    }

    /// Sends `Seen` for every dot this batch cleared on a machine's agent, naming the agent's
    /// pane in the machine's ids, so the dot clears there for every viewer (decision 0069).
    pub(super) fn send_seen(&mut self) {
        let seen: Vec<(String, String)> = self
            .pending_events
            .iter()
            .filter_map(|event| match event {
                Event::AgentUnseenChanged {
                    agent,
                    unseen: false,
                } => {
                    let host = self.model.machine_of_agent(agent)?;
                    let pane = self.model.agent(agent)?.pane.as_ref()?;
                    Some((
                        host.to_string(),
                        self.model.machine_id(host, pane.as_str())?,
                    ))
                }
                _ => None,
            })
            .collect();
        for (host, pane) in seen {
            if let Some(runtime) = self.links.runtimes.get_mut(&host) {
                runtime.seen(&host, pane);
            }
        }
    }

    /// Sends `pane.focus` or `pane.zoom` for each tab of a live machine whose focused or zoomed
    /// pane moved here since the machine last said, which catches every key, click and handler
    /// that moves them. Nobody waits on the reply; a failure reaches the hint row of the client
    /// on that tab.
    pub(super) fn sync_machine_focus(&mut self) {
        let hosts: Vec<String> = self.model.machines.iter().map(|r| r.host.clone()).collect();
        for host in hosts {
            if self.links.state(&host) != LinkState::Live {
                continue;
            }
            let now = self.machine_tab_focus(&host);
            let Some(runtime) = self.links.runtimes.get_mut(&host) else {
                continue;
            };
            let before = std::mem::replace(&mut runtime.focus, now.clone());
            for (tab, (focused, zoomed)) in now {
                let Some((was_focused, was_zoomed)) = before.get(&tab) else {
                    continue;
                };
                // `pane.zoom` toggles the tab's zoom and focuses the pane it names.
                let zooms = match (was_zoomed, &zoomed) {
                    (None, Some(pane)) | (Some(pane), None) => vec![pane.clone()],
                    (Some(was), Some(is)) if was != is => vec![was.clone(), is.clone()],
                    _ => Vec::new(),
                };
                let there = zooms.last().unwrap_or(was_focused).clone();
                for pane in zooms {
                    self.send_view_call(&host, &tab, pane, true);
                }
                if focused != there {
                    self.send_view_call(&host, &tab, focused, false);
                }
            }
        }
    }

    /// One `pane.focus`, or `pane.zoom` when `zoom`, for a pane of `host`'s tab `tab`.
    pub(super) fn send_view_call(&mut self, host: &str, tab: &TabId, pane: PaneId, zoom: bool) {
        let Some(theirs) = self.model.machine_id(host, pane.as_str()) else {
            return;
        };
        let method = match zoom {
            true => Method::PaneZoom(Default::default()),
            false => Method::PaneFocus(Default::default()),
        };
        let client = self
            .model
            .clients
            .iter()
            .filter(|view| view.tab == *tab)
            .max_by_key(|view| view.last_active_seq)
            .map(|view| view.id.clone());
        // The copy moved first, so it is ahead of the machine until the reply, and input typed
        // now belongs in the pane it moved to.
        let pending = PendingCall {
            reply: None,
            client,
            follow_up: FollowUp::None,
            moves_input: true,
            ahead: true,
        };
        let params = serde_json::json!({ "pane": theirs });
        self.send_call(host, method.name(), params, pending);
    }

    /// Watches every machine's pane a client here shows, over its machine's live link, and stops
    /// watching the rest (decision 0069). The panes are those `sync_pane_sizes` sizes, at the
    /// sizes it gives them, so the machine's program gets the screen it is drawn in.
    ///
    /// A pane that is shown and not yet watched gets a runtime whose PTY is the link, and the
    /// link is told to watch it; output waits for its screen. A pane that is no longer shown
    /// loses its runtime, and the link stops watching it. A pane of a machine whose link is not
    /// live keeps the runtime it has while it is shown, so its last screen stays on screen,
    /// dimmed, until a live link watches it again.
    pub(super) fn sync_machine_watches(&mut self) {
        if self.model.machines.is_empty() {
            return;
        }
        let mut shown: HashMap<PaneId, (String, Size)> = HashMap::new();
        let mut areas: HashMap<String, HashMap<TabId, Size>> = HashMap::new();
        for (tab_id, fallback) in self.viewed_tabs() {
            let Some(host) = self.model.machine_of_tab(&tab_id).map(str::to_string) else {
                continue;
            };
            let Some(tab) = self.model.tab(&tab_id) else {
                continue;
            };
            let area = render::tab_workpanel(&self.model, &tab_id, fallback);
            for (pane, rect) in
                domux_core::model::layout::solve(&tab.layout, area, tab.zoomed.as_ref())
            {
                shown.insert(pane, (host.clone(), render::pane_screen(rect)));
            }
            areas.entry(host).or_default().insert(
                tab_id,
                Size {
                    cols: area.width,
                    rows: area.height,
                },
            );
        }
        let unshown: Vec<PaneId> = self
            .panes
            .keys()
            .filter(|pane| !shown.contains_key(*pane) && self.model.machine_of_pane(pane).is_some())
            .cloned()
            .collect();
        for pane in unshown {
            self.panes.remove(&pane);
            // Copy mode lives in the runtime, so it ends with it.
            self.model.set_pane_copy_mode(&pane, false);
            self.view_dirty = true;
        }
        let (fg, bg) = self.default_colors();
        let scrollback = self.config.config.terminal.scrollback;
        let hosts: Vec<String> = self.model.machines.iter().map(|r| r.host.clone()).collect();
        for host in hosts {
            let Some(link) = self.links.runtimes.get_mut(&host) else {
                continue;
            };
            let Some(tx) = link.tx.clone().filter(|_| link.state == LinkState::Live) else {
                continue;
            };
            let send = |msg: FromLocal| match tx.try_send(msg) {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!("a message to {host} could not be queued: {e}");
                    false
                }
            };
            let theirs = |local: &str| self.model.machine_id(&host, local);
            let gone: Vec<PaneId> = link
                .watched
                .keys()
                .filter(|pane| !shown.get(*pane).is_some_and(|(h, _)| *h == host))
                .cloned()
                .collect();
            for pane in gone {
                link.watched.remove(&pane);
                // A pane the machine has since closed has no id there any more, and nothing to
                // stop watching.
                if let Some(pane) = theirs(pane.as_str()) {
                    send(FromLocal::Unwatch { pane });
                }
            }
            let wanted = areas.remove(&host).unwrap_or_default();
            link.areas.retain(|tab, _| wanted.contains_key(tab));
            for (tab, size) in wanted {
                if link.areas.get(&tab) == Some(&size) {
                    continue;
                }
                let sent = theirs(tab.as_str()).is_some_and(|id| {
                    send(FromLocal::Area(TabArea {
                        tab: id,
                        cols: size.cols,
                        rows: size.rows,
                    }))
                });
                if sent {
                    link.areas.insert(tab, size);
                }
            }
            for (pane, (_, size)) in shown.iter().filter(|(_, (h, _))| *h == host) {
                if let Some(watched) = link.watched.get_mut(pane) {
                    *watched = *size;
                    continue;
                }
                let Some(id) = theirs(pane.as_str()) else {
                    continue;
                };
                let pty = Box::new(crate::machine::pty::MachinePty::new(
                    host.clone(),
                    id.clone(),
                    tx.downgrade(),
                ));
                let rt = match self.panes.entry(pane.clone()) {
                    // The pane kept its last screen while the link was down.
                    std::collections::hash_map::Entry::Occupied(entry) => {
                        let rt = entry.into_mut();
                        rt.pty = pty;
                        rt
                    }
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        match new_pane_emulator(*size, scrollback, fg, bg) {
                            Ok(emulator) => {
                                entry.insert(PaneRuntime::new(pane.clone(), emulator, pty))
                            }
                            Err(e) => {
                                tracing::error!(pane = %pane, "emulator: {e}");
                                continue;
                            }
                        }
                    }
                };
                rt.awaiting_screen = true;
                self.view_dirty = true;
                // A watch the queue could not take is asked for again on the next batch.
                if send(FromLocal::Watch(Watch {
                    pane: id,
                    cols: size.cols,
                    rows: size.rows,
                })) {
                    link.watched.insert(pane.clone(), *size);
                }
            }
        }
    }
}

/// A line ssh printed, as a toast says it: after the host, unless the line already starts with
/// it. A ProxyCommand can say the host in front of its own lines, and a toast that said
/// `devbox: devbox: starting` would say it twice (decision 0072). A host given as
/// `you@devbox` is said by such a command as `devbox`, so the part after the last `@`
/// counts too, and no other word before a colon does.
fn with_host(host: &str, line: &str) -> String {
    let machine = host.rsplit('@').next().unwrap_or(host);
    let starts_with = |name: &str| {
        line.strip_prefix(name)
            .is_some_and(|rest| rest.starts_with(':'))
    };
    if starts_with(host) || starts_with(machine) {
        line.to_string()
    } else {
        format!("{host}: {line}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::tests::*;

    #[test]
    fn with_host_keeps_a_line_that_starts_with_the_host_after_its_user() {
        assert_eq!(
            with_host("you@devbox", "devbox: starting"),
            "devbox: starting"
        );
        assert_eq!(with_host("devbox", "devbox: starting"), "devbox: starting");
        assert_eq!(
            with_host("you@devbox", "you@devbox: starting"),
            "you@devbox: starting"
        );
    }

    #[test]
    fn with_host_puts_the_host_before_any_other_line() {
        assert_eq!(
            with_host("you@devbox", "error: refused"),
            "you@devbox: error: refused"
        );
        assert_eq!(
            with_host("you@devbox", "devboxes: starting"),
            "you@devbox: devboxes: starting"
        );
        assert_eq!(
            with_host("you@devbox", "you: starting"),
            "you@devbox: you: starting"
        );
    }

    /// A core with the machine `devbox` recorded and its link live on attempt 1, as
    /// `link_opened` leaves it.
    fn core_with_a_live_link(dir: &Path) -> Core {
        let mut core = core(dir);
        core.model.add_machine("devbox", "domux").unwrap();
        let runtime = core.links.runtime("devbox");
        runtime.attempt = 1;
        runtime.state = LinkState::Live;
        core
    }

    fn machine_tree(projects: serde_json::Value) -> FromMachine {
        FromMachine::Tree(
            serde_json::from_value(serde_json::json!({ "projects": projects })).unwrap(),
        )
    }

    fn machine_project(id: &str, name: &str) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "name": name,
            "workspaces": [{
                "id": "w_0001",
                "handle": "main",
                "tabs": [{
                    "id": "t_0001",
                    "layout": {"node": "leaf", "kind": "terminal", "id": "p_0001", "cwd": "/api"},
                    "focused": "p_0001",
                }],
            }],
        })
    }

    fn copied_names(core: &Core) -> Vec<String> {
        core.model
            .projects
            .iter()
            .filter(|p| p.machine.is_some())
            .map(|p| p.name.clone())
            .collect()
    }

    /// A machine's pane's directory is a path on the machine, so a start does not swap it for the
    /// workspace path because this machine has nothing there.
    #[test]
    fn a_start_keeps_the_directory_of_a_machine_pane_this_machine_does_not_have() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = Model::new(7);
        model.add_machine("devbox", "domux").unwrap();
        let mut project = machine_project("pr_0001", "api");
        project["workspaces"][0]["path"] = serde_json::json!("/home/me/api");
        let FromMachine::Tree(tree) = machine_tree(serde_json::json!([project])) else {
            unreachable!()
        };
        model.apply_tree("devbox", &tree).unwrap();
        let saved = dir.path().join("state.json");
        std::fs::write(
            &saved,
            serde_json::to_string(&state_file::snapshot(&model, "2026-09-04T14:32:00+01:00"))
                .unwrap(),
        )
        .unwrap();

        let (core, _rx) = core_with(dir.path(), Vec::new(), &saved);

        let pane = PaneId(core.model.local_id("devbox", "p_0001").unwrap());
        assert_eq!(
            core.model.pane(&pane).unwrap().cwd,
            PathBuf::from("/api"),
            "the machine's directory is kept"
        );
    }

    #[test]
    fn a_tree_the_model_refuses_keeps_the_copy_and_the_link() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = core_with_a_live_link(dir.path());
        core.handle(CoreMsg::LinkIn {
            host: "devbox".into(),
            attempt: 1,
            msg: machine_tree(serde_json::json!([machine_project("pr_0001", "api")])),
        });
        assert_eq!(copied_names(&core), ["api"]);

        // The same project twice, which `apply_tree` refuses.
        core.handle(CoreMsg::LinkIn {
            host: "devbox".into(),
            attempt: 1,
            msg: machine_tree(serde_json::json!([
                machine_project("pr_0001", "web"),
                machine_project("pr_0001", "web"),
            ])),
        });

        assert_eq!(copied_names(&core), ["api"]);
        assert_eq!(core.links.state("devbox"), LinkState::Live);
    }

    /// A first tree the model refuses still answers the callers waiting on the connect, with
    /// the copy as it was, rather than leaving them waiting on a tree that may not come.
    #[test]
    fn a_first_tree_the_model_refuses_still_answers_the_waiters() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = core_with_a_live_link(dir.path());
        let (tx, mut rx) = oneshot::channel();
        core.links.runtime("devbox").waiters.push(JobReply {
            id: serde_json::json!(7),
            tx,
        });

        core.handle(CoreMsg::LinkIn {
            host: "devbox".into(),
            attempt: 1,
            msg: machine_tree(serde_json::json!([
                machine_project("pr_0001", "web"),
                machine_project("pr_0001", "web"),
            ])),
        });

        let answer = rx.try_recv().expect("the waiter was answered");
        assert_eq!(answer.error, None);
        let info: domux_core::api::MachineInfo =
            serde_json::from_value(answer.result.unwrap()).unwrap();
        assert_eq!(info.projects, 0);
        assert!(copied_names(&core).is_empty());
        assert_eq!(core.links.runtime("devbox").first_tree, FirstTree::Read);
    }

    fn tree_in(core: &mut Core, attempt: u64, projects: serde_json::Value) {
        core.handle(CoreMsg::LinkIn {
            host: "devbox".into(),
            attempt,
            msg: machine_tree(projects),
        });
    }

    fn ended(core: &mut Core, attempt: u64) {
        core.handle(CoreMsg::LinkEnded {
            host: "devbox".into(),
            attempt,
            reason: None,
        });
    }

    /// A machine that says hello and then fails would be tried on every tick if its hello
    /// counted as success, so a link counts as having worked only once it has stayed live for
    /// `STAYED_LIVE` after its first tree.
    #[test]
    fn a_link_that_ends_soon_after_its_first_tree_waits_before_it_is_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = core_with_a_live_link(dir.path());
        let now = core.deps.clock.now();
        core.links.runtime("devbox").failures = 2;

        // A hello does not wipe the failures out.
        let runtime = core.links.runtime("devbox");
        runtime.state = LinkState::Connecting;
        core.handle(CoreMsg::LinkOpened {
            host: "devbox".into(),
            attempt: 1,
            hello: LinkHello::ours(),
        });
        assert_eq!(core.links.state("devbox"), LinkState::Live);
        assert_eq!(core.links.runtime("devbox").failures, 2);

        tree_in(
            &mut core,
            1,
            serde_json::json!([machine_project("pr_0001", "api")]),
        );
        ended(&mut core, 1);

        let runtime = core.links.runtime("devbox");
        assert_eq!(runtime.failures, 3, "the short link counted as a failure");
        assert_eq!(
            runtime.next_at,
            Some(now + chrono::Duration::seconds(8)),
            "the third failure waits 8 s"
        );

        // The next attempt stays live for the time it takes.
        runtime.attempt = 2;
        runtime.state = LinkState::Live;
        tree_in(
            &mut core,
            2,
            serde_json::json!([machine_project("pr_0001", "api")]),
        );
        let stayed = chrono::Duration::from_std(crate::machine::STAYED_LIVE).unwrap();
        core.links.runtime("devbox").live_since = Some(now - stayed);
        ended(&mut core, 2);

        let runtime = core.links.runtime("devbox");
        assert_eq!(runtime.failures, 0);
        assert_eq!(runtime.next_at, Some(now), "tried again on the next tick");
    }

    /// A tree this build cannot read leaves the copy as it was, so the user is told: the
    /// sentence is the machine's last line, which `machine list` shows, and a toast says it once
    /// per attempt. The next tree that applies takes the sentence away.
    #[test]
    fn every_unreadable_tree_is_said_and_a_toast_says_it_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = core_with_a_live_link(dir.path());
        tree_in(
            &mut core,
            1,
            serde_json::json!([machine_project("pr_0001", "api")]),
        );
        let sentence = unreadable_tree("devbox");
        let unreadable = || CoreMsg::LinkTreeUnreadable {
            host: "devbox".into(),
            attempt: 1,
        };

        core.handle(unreadable());

        assert_eq!(core.links.last_line("devbox"), Some(sentence.as_str()));
        assert_eq!(
            core.toast.take().map(|t| t.lines),
            Some(vec![sentence.clone()])
        );
        assert_eq!(copied_names(&core), ["api"], "the copy is kept");
        assert_eq!(core.links.state("devbox"), LinkState::Live);

        // A second one, and a tree the model refuses, say it again without a second toast.
        core.links.runtime("devbox").last_line = None;
        core.handle(unreadable());
        assert_eq!(core.links.last_line("devbox"), Some(sentence.as_str()));
        core.links.runtime("devbox").last_line = None;
        tree_in(
            &mut core,
            1,
            serde_json::json!([
                machine_project("pr_0001", "web"),
                machine_project("pr_0001", "web"),
            ]),
        );
        assert_eq!(core.links.last_line("devbox"), Some(sentence.as_str()));
        assert!(core.toast.is_none(), "one toast per attempt");

        tree_in(
            &mut core,
            1,
            serde_json::json!([machine_project("pr_0001", "web")]),
        );
        assert_eq!(core.links.last_line("devbox"), None);
        assert_eq!(copied_names(&core), ["web"]);
    }

    #[test]
    fn a_message_from_an_attempt_that_is_not_the_current_one_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = core_with_a_live_link(dir.path());

        core.handle(CoreMsg::LinkIn {
            host: "devbox".into(),
            attempt: 0,
            msg: machine_tree(serde_json::json!([machine_project("pr_0001", "api")])),
        });
        core.handle(CoreMsg::LinkEnded {
            host: "devbox".into(),
            attempt: 0,
            reason: Some("an old attempt".into()),
        });

        assert!(copied_names(&core).is_empty());
        assert_eq!(core.links.state("devbox"), LinkState::Live);
        assert_eq!(core.links.last_line("devbox"), None);
    }

    /// A machine's project whose one tab holds `p_0001` and `p_0002` side by side, `p_0002`
    /// focused.
    fn machine_project_with_a_split() -> serde_json::Value {
        let leaf = |id: &str| serde_json::json!({"node": "leaf", "kind": "terminal", "id": id, "cwd": "/api"});
        serde_json::json!({
            "id": "pr_0001",
            "name": "api",
            "workspaces": [{
                "id": "w_0001",
                "handle": "main",
                "last_tab": "t_0001",
                "tabs": [{
                    "id": "t_0001",
                    "layout": {
                        "node": "split", "dir": "right", "ratio": 0.5,
                        "first": leaf("p_0001"), "second": leaf("p_0002"),
                    },
                    "focused": "p_0002",
                }],
            }],
        })
    }

    /// A core whose live link to `devbox` writes to the receiver answered, with `devbox`'s
    /// project copied in and a client on its tab, whose panes are watched.
    fn core_on_a_machine_tab(dir: &Path) -> (Core, mpsc::Receiver<FromLocal>, ClientId) {
        let mut core = core_with_a_live_link(dir);
        let (tx, rx) = mpsc::channel(64);
        core.links.runtime("devbox").tx = Some(tx);
        core.handle(CoreMsg::LinkIn {
            host: "devbox".into(),
            attempt: 1,
            msg: machine_tree(serde_json::json!([machine_project_with_a_split()])),
        });
        let client = attached(&mut core);
        let workspace = core.model.local_id("devbox", "w_0001").unwrap();
        core.dispatch(
            Method::WorkspaceFocus(domux_core::api::WorkspaceFocusParams {
                workspace,
                client: Some(client.clone()),
            }),
            Some(client.clone()),
        )
        .unwrap();
        core.sync_machine_watches();
        (core, rx, client)
    }

    /// Everything the core has written to the link so far.
    fn sent(rx: &mut mpsc::Receiver<FromLocal>) -> Vec<FromLocal> {
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    fn typed(sent: &[FromLocal]) -> Vec<u8> {
        sent.iter()
            .filter_map(|msg| match msg {
                FromLocal::Input { bytes, .. } => Some(bytes.clone()),
                _ => None,
            })
            .flatten()
            .collect()
    }

    fn press(core: &mut Core, client: &ClientId, key: &str) {
        let name = domux_core::keymap::KeyName::parse(key).unwrap();
        core.client_input(
            client.clone(),
            ClientMsg::Key(domux_term::KeyEvent {
                key: name.key,
                mods: name.mods,
                action: domux_term::KeyAction::Press,
            }),
        );
    }

    fn split(core: &mut Core, client: &ClientId) {
        core.dispatch(
            Method::PaneSplit(domux_core::api::PaneSplitParams {
                pane: None,
                dir: domux_core::model::Direction::Right,
                cwd: None,
                client: Some(client.clone()),
            }),
            Some(client.clone()),
        )
        .unwrap();
    }

    /// A program on a machine that asks for the terminal's colours gets the colours of the
    /// terminal here, so every live link is told them again when a client attaches with them and
    /// when a client's terminal answers with new ones. A client with no answers says nothing.
    #[test]
    fn the_links_are_told_the_colours_when_a_client_attaches_and_when_they_change() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = core_with_a_live_link(dir.path());
        let (tx, mut rx) = mpsc::channel(64);
        core.links.runtime("devbox").tx = Some(tx);
        let colours = |r| domux_core::theme::TerminalColors {
            bg: Some(domux_term::Rgb { r, g: 2, b: 3 }),
            ..Default::default()
        };
        let colours_sent = |rx: &mut mpsc::Receiver<FromLocal>| -> Vec<_> {
            sent(rx)
                .into_iter()
                .filter_map(|msg| match msg {
                    FromLocal::Colours(c) => Some(c),
                    _ => None,
                })
                .collect()
        };

        let quiet = attached(&mut core);
        assert!(colours_sent(&mut rx).is_empty(), "a client with no answers");

        let (client_tx, _client_rx) = mpsc::channel(8);
        let caps = domux_core::proto::Capabilities {
            colors: colours(1),
            ..Default::default()
        };
        core.attach(
            domux_core::proto::Hello {
                version: domux_core::VERSION.into(),
                protocol: domux_core::proto::PROTOCOL_VERSION,
                cols: 80,
                rows: 24,
                caps,
                desktop: Default::default(),
            },
            client_tx,
        )
        .expect("attach");
        assert_eq!(colours_sent(&mut rx), [colours(1)]);

        core.client_input(quiet, ClientMsg::Colors(colours(9)));
        assert_eq!(colours_sent(&mut rx), [colours(9)]);
    }

    /// A field the caller left out is not sent as `null`: an older machine whose params deny a
    /// field this build added would refuse the call over it.
    #[test]
    fn a_forwarded_call_leaves_out_the_fields_it_was_not_given() {
        let dir = tempfile::tempdir().unwrap();
        let (mut core, mut rx, client) = core_on_a_machine_tab(dir.path());
        sent(&mut rx);

        split(&mut core, &client);

        let call = sent(&mut rx)
            .into_iter()
            .find_map(|msg| match msg {
                FromLocal::Call(call) if call.method == "pane.split" => Some(call),
                _ => None,
            })
            .expect("the split went to the machine");
        let params = call.params.as_object().unwrap();
        assert!(params.values().all(|v| !v.is_null()), "{params:?}");
        assert!(!params.contains_key("cwd"), "{params:?}");
        assert_eq!(params["dir"], "right");
    }

    /// A `workspace.create` on a machine runs git there for seconds. It moves no input, so
    /// nothing waits behind it: not the leader, not a key to the machine's pane, not a key to a
    /// pane of this machine.
    #[test]
    fn a_slow_workspace_create_on_a_machine_holds_no_key() {
        let dir = tempfile::tempdir().unwrap();
        let (mut core, mut rx, client) = core_on_a_machine_tab(dir.path());
        sent(&mut rx);
        let project = core.model.local_id("devbox", "pr_0001").unwrap();
        core.dispatch(
            Method::WorkspaceCreate(domux_core::api::WorkspaceCreateParams {
                project: Some(project),
                base: None,
                client: Some(client.clone()),
            }),
            Some(client.clone()),
        )
        .unwrap();
        assert!(
            matches!(&sent(&mut rx)[..], [FromLocal::Call(call)] if call.method == "workspace.create")
        );

        press(&mut core, &client, "x");
        assert_eq!(
            typed(&sent(&mut rx)),
            b"x",
            "the key reached the machine's pane"
        );
        press(&mut core, &client, "C-s");
        assert!(
            core.model.client(&client).unwrap().chord.is_some(),
            "the leader started its chord"
        );
        press(&mut core, &client, "Esc");
        let own = core
            .model
            .projects
            .iter()
            .find(|p| p.machine.is_none())
            .unwrap()
            .workspaces[0]
            .id
            .clone();
        core.dispatch(
            Method::WorkspaceFocus(domux_core::api::WorkspaceFocusParams {
                workspace: own.to_string(),
                client: Some(client.clone()),
            }),
            Some(client.clone()),
        )
        .unwrap();
        press(&mut core, &client, "y");
        assert!(
            core.links.runtime("devbox").held.is_empty(),
            "a key was held"
        );
    }

    /// Agent rows from a machine keep moving while a slow call runs there: a tree from before the
    /// call is applied, because the copy did not change ahead of it.
    #[test]
    fn a_tree_from_a_machine_with_a_slow_call_in_flight_is_applied() {
        let dir = tempfile::tempdir().unwrap();
        let (mut core, mut rx, client) = core_on_a_machine_tab(dir.path());
        let project = core.model.local_id("devbox", "pr_0001").unwrap();
        core.dispatch(
            Method::WorkspaceCreate(domux_core::api::WorkspaceCreateParams {
                project: Some(project),
                base: None,
                client: Some(client.clone()),
            }),
            Some(client.clone()),
        )
        .unwrap();
        sent(&mut rx);

        let tree = serde_json::json!({
            "through": 0,
            "projects": [machine_project_with_a_split()],
            "agents": [{
                "id": "a_0001", "kind": "claude", "state": "working",
                "workspace": "w_0001", "pane": "p_0001",
            }],
        });
        core.handle(CoreMsg::LinkIn {
            host: "devbox".into(),
            attempt: 1,
            msg: FromMachine::Tree(serde_json::from_value(tree).unwrap()),
        });

        assert_eq!(core.model.agents.len(), 1, "the agent row arrived");
        assert_eq!(core.model.agents[0].state, AgentState::Working);
    }

    /// Input waits behind a split, and a machine that has not answered after `HOLD_LIMIT` gets
    /// it anyway, with a toast; the split holds nothing after that.
    #[test]
    fn a_hold_older_than_five_seconds_sends_the_input_with_a_toast() {
        let dir = tempfile::tempdir().unwrap();
        let (mut core, mut rx, client) = core_on_a_machine_tab(dir.path());
        split(&mut core, &client);
        sent(&mut rx);
        press(&mut core, &client, "x");
        assert!(
            typed(&sent(&mut rx)).is_empty(),
            "the key went before the split's answer"
        );
        assert_eq!(core.links.runtime("devbox").held.len(), 1);

        core.handle(CoreMsg::Tick);
        assert_eq!(core.links.runtime("devbox").held.len(), 1, "released early");
        let waited = core.deps.clock.now() - chrono::Duration::seconds(6);
        core.links.runtime("devbox").held_since = Some(waited);
        core.handle(CoreMsg::Tick);

        assert_eq!(typed(&sent(&mut rx)), b"x");
        assert!(core.links.runtime("devbox").held.is_empty());
        assert_eq!(
            core.toast.as_ref().unwrap().lines[0],
            "devbox has not answered for 5 seconds, so the input waiting for it was sent"
        );
        press(&mut core, &client, "y");
        assert_eq!(typed(&sent(&mut rx)), b"y", "the split still held input");
    }

    /// A focus the machine refuses is answered to nobody, so its failure goes to the hint row of
    /// the client on that tab, and to its pill.
    #[test]
    fn a_focus_the_machine_refuses_reaches_the_hint_row() {
        let dir = tempfile::tempdir().unwrap();
        let (mut core, mut rx, client) = core_on_a_machine_tab(dir.path());
        sent(&mut rx);
        core.dispatch(
            Method::FocusLeft(domux_core::api::FocusStepParams {
                pane: None,
                client: Some(client.clone()),
            }),
            Some(client.clone()),
        )
        .unwrap();
        core.sync_machine_focus();
        let seq = match &sent(&mut rx)[..] {
            [FromLocal::Call(call)] if call.method == "pane.focus" => {
                assert_eq!(call.params, serde_json::json!({"pane": "p_0001"}));
                call.seq
            }
            other => panic!("no pane.focus was sent: {other:?}"),
        };

        let refusal = "pane p_0001 does not exist; run domux api pane.list";
        core.handle(CoreMsg::LinkIn {
            host: "devbox".into(),
            attempt: 1,
            msg: FromMachine::Reply(LinkReply {
                seq,
                response: Response::err(serde_json::json!(seq), ApiError::not_found(refusal)),
            }),
        });

        assert_eq!(core.clients[&client].hint.as_ref().unwrap().text, refusal);
        let pill = core.model.client(&client).unwrap().pill.clone().unwrap();
        assert_eq!((pill.text.as_str(), pill.ok), (refusal, false));
    }

    /// Removing a machine ends its link as a link that drops does: a key's call is told in the
    /// hint row, and the input held behind it is dropped with a toast.
    #[test]
    fn removing_a_machine_answers_its_calls_and_drops_the_held_input_with_a_toast() {
        let dir = tempfile::tempdir().unwrap();
        let (mut core, mut rx, client) = core_on_a_machine_tab(dir.path());
        split(&mut core, &client);
        press(&mut core, &client, "x");
        sent(&mut rx);

        core.dispatch(
            Method::MachineRemove(domux_core::api::MachineTargetParams {
                host: "devbox".into(),
            }),
            Some(client.clone()),
        )
        .unwrap();

        assert!(typed(&sent(&mut rx)).is_empty(), "the held key was sent");
        assert_eq!(
            core.toast.as_ref().unwrap().lines[0],
            "devbox is not connected, so the input waiting for it was dropped"
        );
        assert_eq!(
            core.clients[&client].hint.as_ref().unwrap().text,
            "devbox was removed"
        );
        assert!(core.links.runtimes.is_empty());
    }

    /// The machine's project with a second tab, `t_0002`, holding `p_0003`; `tabs` says which
    /// tabs the tree keeps.
    fn machine_project_with_tabs(tabs: &[&str]) -> serde_json::Value {
        let mut project = machine_project_with_a_split();
        let second = serde_json::json!({
            "id": "t_0002",
            "layout": {"node": "leaf", "kind": "terminal", "id": "p_0003", "cwd": "/api"},
            "focused": "p_0003",
        });
        let workspace = &mut project["workspaces"][0];
        workspace["tabs"].as_array_mut().unwrap().push(second);
        workspace["tabs"]
            .as_array_mut()
            .unwrap()
            .retain(|t| tabs.contains(&t["id"].as_str().unwrap()));
        workspace["last_tab"] = serde_json::json!(tabs[0]);
        project
    }

    fn tree_message(through: u64, project: serde_json::Value) -> CoreMsg {
        CoreMsg::LinkIn {
            host: "devbox".into(),
            attempt: 1,
            msg: FromMachine::Tree(
                serde_json::from_value(
                    serde_json::json!({"through": through, "projects": [project]}),
                )
                .unwrap(),
            ),
        }
    }

    /// Splits the client's pane over the link and answers the seq of the call.
    fn split_in_flight(
        core: &mut Core,
        rx: &mut mpsc::Receiver<FromLocal>,
        client: &ClientId,
    ) -> u64 {
        sent(rx);
        split(core, client);
        match &sent(rx)[..] {
            [FromLocal::Call(call)] if call.method == "pane.split" => call.seq,
            other => panic!("no split was sent: {other:?}"),
        }
    }

    fn reply(seq: u64) -> CoreMsg {
        CoreMsg::LinkIn {
            host: "devbox".into(),
            attempt: 1,
            msg: FromMachine::Reply(LinkReply {
                seq,
                response: Response::ok(serde_json::json!(seq), serde_json::json!({"ok": true})),
            }),
        }
    }

    /// What was typed into each machine's pane, by the machine's id.
    fn typed_into(sent: &[FromLocal]) -> Vec<(String, Vec<u8>)> {
        sent.iter()
            .filter_map(|msg| match msg {
                FromLocal::Input { pane, bytes } => Some((pane.clone(), bytes.clone())),
                _ => None,
            })
            .collect()
    }

    /// The leader passes a held key, but the held key is not read after it: `x` reaches the
    /// pane rather than becoming `leader x`, which closes the tab.
    #[test]
    fn a_held_key_before_the_leader_reaches_the_pane_and_closes_no_tab() {
        let dir = tempfile::tempdir().unwrap();
        let (mut core, mut rx, client) = core_on_a_machine_tab(dir.path());
        let seq = split_in_flight(&mut core, &mut rx, &client);
        press(&mut core, &client, "x");
        press(&mut core, &client, "C-s");
        assert!(core.model.client(&client).unwrap().chord.is_some());

        core.handle(reply(seq));

        let sent = sent(&mut rx);
        assert_eq!(typed_into(&sent), [("p_0002".to_string(), b"x".to_vec())]);
        assert!(
            !sent
                .iter()
                .any(|m| matches!(m, FromLocal::Call(call) if call.method == "tab.close")),
            "a tab was closed: {sent:?}"
        );
        assert_eq!(core.model.client(&client).unwrap().overlay, None);
    }

    /// A key held in one tab reaches that tab's focused pane, though the client moved to another
    /// tab before the reply came.
    #[test]
    fn a_held_key_reaches_the_tab_it_was_typed_in_after_a_tab_switch() {
        let dir = tempfile::tempdir().unwrap();
        let (mut core, mut rx, client) = core_on_a_machine_tab(dir.path());
        core.handle(tree_message(
            0,
            machine_project_with_tabs(&["t_0001", "t_0002"]),
        ));
        let seq = split_in_flight(&mut core, &mut rx, &client);
        press(&mut core, &client, "x");
        let second = core.model.local_id("devbox", "t_0002").unwrap();
        core.dispatch(
            Method::TabSelect(domux_core::api::TabSelectParams {
                tab: second,
                client: Some(client.clone()),
            }),
            Some(client.clone()),
        )
        .unwrap();
        core.sync_machine_watches();

        core.handle(reply(seq));

        assert_eq!(
            typed_into(&sent(&mut rx)),
            [("p_0002".to_string(), b"x".to_vec())],
            "the key went to the tab the client is on now"
        );
    }

    /// The timeout lets a held key go the same way: to the tab it was typed in, or nowhere when
    /// that tab is gone, with a toast.
    #[test]
    fn a_held_key_the_timeout_lets_go_is_dropped_when_its_tab_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let (mut core, mut rx, client) = core_on_a_machine_tab(dir.path());
        core.handle(tree_message(
            0,
            machine_project_with_tabs(&["t_0001", "t_0002"]),
        ));
        split_in_flight(&mut core, &mut rx, &client);
        press(&mut core, &client, "x");
        // The machine closes the tab the key was typed in.
        core.handle(tree_message(0, machine_project_with_tabs(&["t_0002"])));

        let waited = core.deps.clock.now() - chrono::Duration::seconds(6);
        core.links.runtime("devbox").held_since = Some(waited);
        core.handle(CoreMsg::Tick);

        assert!(
            typed_into(&sent(&mut rx)).is_empty(),
            "the key went somewhere"
        );
        assert!(core.links.runtime("devbox").held.is_empty());
        assert_eq!(
            core.toast.as_ref().unwrap().lines[0],
            "The tab typed in while waiting for devbox is gone, so that input was dropped"
        );
    }

    /// A click held behind a split is aimed at a screen that has moved since, so it is dropped.
    #[test]
    fn a_held_click_is_dropped_with_a_toast() {
        let dir = tempfile::tempdir().unwrap();
        let (mut core, mut rx, client) = core_on_a_machine_tab(dir.path());
        let seq = split_in_flight(&mut core, &mut rx, &client);
        let (col, row) = (0..80u16)
            .flat_map(|col| (0..24u16).map(move |row| (col, row)))
            .find(|(col, row)| {
                matches!(
                    core.hit_at(&client, *col, *row),
                    Some(render::Hit::Pane { .. })
                )
            })
            .expect("a cell over a pane");
        let focused = core.model.client_tab(&client).unwrap().focused.clone();
        core.client_input(
            client.clone(),
            ClientMsg::Mouse {
                event: domux_term::MouseEvent {
                    button: domux_term::MouseButton::Left,
                    action: domux_term::MouseAction::Press,
                    mods: domux_term::Mods::empty(),
                    row,
                    col,
                },
                count: 1,
            },
        );
        assert_eq!(
            core.links.runtime("devbox").held.len(),
            1,
            "the click was not held"
        );

        // The press went nowhere, so the gesture it began must not carry on to a pane.
        let conn = core.clients.get_mut(&client).unwrap();
        conn.reported_press = Some(focused.clone());
        conn.selecting = Some((focused.clone(), 0));

        core.handle(reply(seq));

        assert!(core.links.runtime("devbox").held.is_empty());
        assert_eq!(core.model.client_tab(&client).unwrap().focused, focused);
        assert_eq!(
            core.toast.as_ref().unwrap().lines[0],
            "A click made while waiting for devbox was dropped; click again"
        );
        let conn = &core.clients[&client];
        assert_eq!(conn.reported_press, None);
        assert_eq!(conn.selecting, None);
    }

    #[test]
    fn held_scrolling_is_dropped_with_a_toast_that_says_scrolling() {
        let dir = tempfile::tempdir().unwrap();
        let (mut core, mut rx, client) = core_on_a_machine_tab(dir.path());
        let seq = split_in_flight(&mut core, &mut rx, &client);
        let (col, row) = (0..80u16)
            .flat_map(|col| (0..24u16).map(move |row| (col, row)))
            .find(|(col, row)| {
                matches!(
                    core.hit_at(&client, *col, *row),
                    Some(render::Hit::Pane { .. })
                )
            })
            .expect("a cell over a pane");
        core.client_input(
            client.clone(),
            ClientMsg::Scroll {
                column: col,
                row,
                lines: -3,
            },
        );
        assert_eq!(core.links.runtime("devbox").held.len(), 1);

        core.handle(reply(seq));

        assert_eq!(
            core.toast.as_ref().unwrap().lines[0],
            "Scrolling done while waiting for devbox was dropped; scroll again"
        );
    }
}
