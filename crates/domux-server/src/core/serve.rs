//! The served side of a link (decision 0069): what this server does with the frames a domux on
//! another machine sends over a link it opened with `link.open`, and when the tree and the
//! replies go back. `machine::serve` holds each link's state; this is the part of `impl Core`
//! that acts on it.

use super::*;

impl Core {
    /// A message from the other side of a served link (decision 0069). Nothing counts before
    /// its hello, and a hello in another link version closes the link.
    pub(super) fn served_in(&mut self, link: ServedId, msg: FromLocal) {
        let Some(served) = self.served.links.get(&link) else {
            return;
        };
        if !served.hello_seen {
            if let FromLocal::Hello(hello) = msg {
                if self.served.hello(link, &hello) {
                    // The first tree says which panes hold their keys, rather than waiting a
                    // tick to say it.
                    self.refresh_holds();
                    self.serve_trees();
                }
            }
            return;
        }
        if matches!(
            msg,
            FromLocal::Call(_)
                | FromLocal::Watch(_)
                | FromLocal::Input { .. }
                | FromLocal::PasteImages { .. }
                | FromLocal::Seen(_)
        ) {
            let seq = self.model.next_activity();
            self.served.active(link, seq);
        }
        match msg {
            // A second hello says nothing new.
            FromLocal::Hello(_) => {}
            FromLocal::Call(call) => self.served_call(link, call),
            FromLocal::Watch(watch) => self.served_watch(link, watch),
            FromLocal::Unwatch { pane } => {
                if let Some(served) = self.served.links.get_mut(&link) {
                    let pane = PaneId(pane);
                    served.watched.remove(&pane);
                    served.stale.remove(&pane);
                }
            }
            // Input from a person at the other machine, so it counts for `last_input_at`. It
            // does not clear `unseen`: the other side says so with `Seen` when its view
            // focuses the pane.
            FromLocal::Input { pane, bytes } => self.type_into(&PaneId(pane), &bytes),
            // The same, for images: saved here, and their paths pasted (decision 0074).
            FromLocal::PasteImages { pane, images } => {
                self.paste_images_here(&PaneId(pane), &images)
            }
            FromLocal::Resize(size) => self.resize_for_link(
                &PaneId(size.pane),
                Size {
                    cols: size.cols,
                    rows: size.rows,
                },
            ),
            FromLocal::Area(area) => {
                if let Some(served) = self.served.links.get_mut(&link) {
                    served.areas.insert(
                        TabId(area.tab),
                        domux_core::model::Rect {
                            x: 0,
                            y: 0,
                            width: area.cols,
                            height: area.rows,
                        },
                    );
                }
            }
            FromLocal::Seen(seen) => {
                let cleared = self.model.clear_unseen_for_pane(&PaneId(seen.pane));
                self.view_dirty |= !cleared.is_empty();
                self.pending_events.extend(cleared);
                self.served.seen(link, seen.seq);
                self.serve_trees();
            }
            FromLocal::Colours(colours) => {
                if let Some(served) = self.served.links.get_mut(&link) {
                    served.colours = Some(colours);
                }
            }
            // The link task takes these; one that reaches the core says nothing.
            FromLocal::Keepalive => {}
        }
    }

    /// The other side shows `pane` at the size given: the pane takes that size, the link is
    /// sent its screen, and from then on its output (decision 0069).
    pub(super) fn served_watch(&mut self, link: ServedId, watch: Watch) {
        let pane = PaneId(watch.pane);
        self.resize_for_link(
            &pane,
            Size {
                cols: watch.cols,
                rows: watch.rows,
            },
        );
        let screen = crate::machine::serve::screen(self.panes.get(&pane));
        if let Some(served) = self.served.links.get_mut(&link) {
            served.watched.insert(pane.clone());
            served.send_screen(&pane, screen);
        }
    }

    /// A size the other side of a link gives a pane. `sync_pane_sizes` leaves a watched pane
    /// alone, so a client attached here does not take it back.
    pub(super) fn resize_for_link(&mut self, pane: &PaneId, size: Size) {
        let size = Size {
            cols: size.cols.max(1),
            rows: size.rows.max(1),
        };
        let Some(rt) = self.panes.get_mut(pane) else {
            return;
        };
        if rt.size() == size {
            return;
        }
        rt.resize(size);
        self.pending_events.push(Event::PaneResized {
            pane: pane.clone(),
            cols: size.cols,
            rows: size.rows,
        });
        self.view_dirty = true;
    }

    /// Runs a call from a served link through the handler every other caller reaches, with no
    /// client. The reply goes out after the tree that holds its change, so a handler that
    /// defers its answer has it brought back through the core.
    pub(super) fn served_call(&mut self, link: ServedId, call: LinkCall) {
        // `through` moves when the reply is queued, not here: a handler that defers its answer
        // changes the model only when its job finishes (`ServedLink::through`).
        if !self.served.links.contains_key(&link) {
            return;
        }
        let seq = call.seq;
        let request = Request {
            id: serde_json::Value::from(seq),
            method: call.method,
            params: call.params,
        };
        let (tx, mut rx) = oneshot::channel();
        self.api(request, tx, None, true);
        match rx.try_recv() {
            Ok(response) => self.served_reply(link, seq, response),
            Err(oneshot::error::TryRecvError::Empty) => {
                let core_tx = self.core_tx.clone();
                tokio::spawn(async move {
                    if let Ok(response) = rx.await {
                        let _ = core_tx
                            .send(CoreMsg::ServedReply {
                                link,
                                seq,
                                response,
                            })
                            .await;
                    }
                });
            }
            // The answer's sender went without sending, so there is nothing to pass on.
            Err(oneshot::error::TryRecvError::Closed) => {}
        }
    }

    pub(super) fn served_reply(&mut self, link: ServedId, seq: u64, response: Response) {
        self.served.reply(link, LinkReply { seq, response });
        self.serve_trees();
    }

    /// Sends each served link whose slot is open the tree, when it changed, and then the
    /// replies waiting for it: one tree at most every `crate::machine::serve::TREE_INTERVAL` (decision 0069).
    /// A link whose slot is not open yet gets them on a later animation tick.
    pub(super) fn serve_trees(&mut self) {
        let now = Instant::now();
        if !self.served.due(now) {
            return;
        }
        let tree = crate::machine::serve::tree(&self.model, &self.facts, &self.served.holds, 0);
        self.served.slot(&tree, now);
    }
}
