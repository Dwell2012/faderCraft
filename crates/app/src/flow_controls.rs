use super::*;
use djcraft_protocol::script::{ControlSource, InvocationContext};

impl Shell {
    pub(super) fn refresh_flow_choices(&mut self) {
        match Library::open(&crate::storage::database_path()).and_then(|library| library.flows()) {
            Ok(flows) => self.flow_choices = flows,
            Err(error) => self.flow_notice = error.to_string(),
        }
    }

    pub(super) fn start_flow(&mut self, id: i64, cx: &mut Context<Self>) {
        self.start_flow_at(id, 0., false, cx);
    }

    pub(super) fn start_flow_at(
        &mut self,
        id: i64,
        seconds: f64,
        editor: bool,
        cx: &mut Context<Self>,
    ) {
        let loaded = (|| {
            let library = Library::open(&crate::storage::database_path())?;
            let flow = library
                .flows()?
                .into_iter()
                .find(|flow| flow.id == id)
                .ok_or_else(|| djcraft_library::Error::Library("Flow no longer exists".into()))?;
            let clips = library.flow_clips(id)?;
            let scripts = library.flow_scripts(id)?;
            let tempo_points = library.flow_tempo_points(id)?;
            let automation = library.flow_automation_lanes(id)?;
            Ok::<_, djcraft_library::Error>((flow, clips, scripts, tempo_points, automation))
        })();
        let run = match loaded {
            Ok((flow, clips, scripts, tempo_points, automation)) => {
                let tempo_map = djcraft_library::FlowTempoMap::new(flow.tempo_bpm, tempo_points);
                FlowRuntime::new(flow.name, clips, scripts, tempo_map).and_then(|mut run| {
                    run.start_at(seconds)?;
                    run.set_automation(automation);
                    Ok(run)
                })
            }
            Err(error) => Err(error.to_string()),
        };
        match run {
            Ok(run) => {
                if self
                    .engine
                    .as_mut()
                    .and_then(|engine| engine.flow_engine())
                    .is_none()
                {
                    self.flow_notice = "Audio engine is unavailable".into();
                    if editor {
                        self.library.update(cx, |view, cx| {
                            view.set_flow_preview_error("Audio engine is unavailable".into(), cx)
                        });
                    }
                    return;
                }
                if let Some(flow) = self.engine.as_mut().and_then(|engine| engine.flow_engine()) {
                    for lane in 0..4 {
                        for action in [DeckAction::Pause, DeckAction::Unload, DeckAction::Reset] {
                            let _ = flow.apply(Role::Host, Action::Deck { deck: lane, action });
                        }
                    }
                    for command in run.effects_at_start() {
                        if let FlowCommand::Deck(lane, action) = command {
                            let _ = flow.apply(
                                Role::Host,
                                Action::Deck {
                                    deck: lane as u8,
                                    action,
                                },
                            );
                        }
                    }
                }
                self.flow_notice = "Ready · loading the first track".into();
                self.flow_run = Some(run);
                self.flow_run_id = Some(id);
                self.flow_editor_preview = editor.then_some(id);
                self.flow_preview_redraw = Instant::now();
                self.refresh_flow_choices();
                if editor {
                    self.library
                        .update(cx, |view, cx| view.set_flow_preview(id, seconds, true, cx));
                } else {
                    self.show(Tab::Flow, cx);
                }
            }
            Err(error) => {
                if editor {
                    self.library.update(cx, |view, cx| {
                        view.set_flow_preview_error(error.clone(), cx)
                    });
                }
                self.flow_notice = error;
            }
        }
        cx.notify();
    }

    pub(super) fn tick_flow(&mut self, cx: &mut Context<Self>) {
        let Some(mut run) = self.flow_run.take() else {
            return;
        };
        let Some((session, audio_seconds)) = self.engine.as_mut().and_then(|engine| {
            let audio_seconds = engine.flow_audio_seconds();
            engine
                .flow_engine()
                .map(|flow| (flow.state(), audio_seconds))
        }) else {
            self.flow_run = Some(run);
            return;
        };
        let now = Instant::now();
        let commands = run.tick_audio(&session, audio_seconds);
        let repaint =
            now.duration_since(self.flow_preview_redraw) >= std::time::Duration::from_millis(50);
        if repaint {
            self.flow_preview_redraw = now;
        }
        for command in commands {
            match command {
                FlowCommand::Deck(deck, action) => {
                    if let Some(flow) = self.engine.as_mut().and_then(|engine| engine.flow_engine())
                    {
                        let _ = flow.apply(
                            Role::Host,
                            Action::Deck {
                                deck: deck as u8,
                                action,
                            },
                        );
                    }
                }
                FlowCommand::Script(program, value, lane) => {
                    let state = self
                        .engine
                        .as_mut()
                        .and_then(|engine| engine.flow_engine())
                        .map(|flow| flow.state());
                    let context = InvocationContext {
                        source: ControlSource::Custom,
                        state: state.as_ref(),
                        active_deck: Some(lane),
                        visible_decks: 4,
                    };
                    match program.run_in(context, value) {
                        Ok(dispatches) => {
                            for dispatch in dispatches {
                                if let Action::Deck { .. } = &dispatch.action {
                                    if let Some(flow) =
                                        self.engine.as_mut().and_then(|engine| engine.flow_engine())
                                    {
                                        let _ = flow.apply(Role::Host, dispatch.action);
                                    }
                                } else {
                                    self.apply_control_dispatch(dispatch, cx);
                                }
                            }
                        }
                        Err(reason) => self.flow_notice = format!("Flow script: {reason}"),
                    }
                }
            }
        }
        let run_finished = run.finished;
        if run_finished {
            self.flow_run_id = None;
            self.flow_notice = format!("{} finished", run.name);
            if let Some(id) = self.flow_editor_preview.take() {
                self.library.update(cx, |view, cx| {
                    view.set_flow_preview(id, run.seconds, false, cx)
                });
            }
        } else {
            if let Some(id) = self.flow_editor_preview
                && repaint
            {
                self.library.update(cx, |view, cx| {
                    view.set_flow_preview(id, run.seconds, true, cx)
                });
            }
            self.flow_run = Some(run);
        }
        if repaint || run_finished {
            cx.notify();
        }
    }

    pub(super) fn stop_flow(&mut self, cx: &mut Context<Self>) {
        self.flow_run_id = None;
        let mut stopped_at = 0.;
        if let Some(run) = self.flow_run.take() {
            stopped_at = run.seconds;
            let lanes = run
                .clips
                .iter()
                .map(|clip| clip.lane)
                .collect::<std::collections::HashSet<_>>();
            for lane in lanes {
                if let Some(flow) = self.engine.as_mut().and_then(|engine| engine.flow_engine()) {
                    let _ = flow.apply(
                        Role::Host,
                        Action::Deck {
                            deck: lane as u8,
                            action: DeckAction::Pause,
                        },
                    );
                }
            }
        }
        if let Some(id) = self.flow_editor_preview.take() {
            self.library.update(cx, |view, cx| {
                view.set_flow_preview(id, stopped_at, false, cx)
            });
        }
        self.flow_notice = "Flow stopped · decks available for manual control".into();
        cx.notify();
    }

    pub(super) fn update_flow_automation(
        &mut self,
        id: i64,
        lanes: Vec<djcraft_library::FlowAutomationLane>,
        cx: &mut Context<Self>,
    ) {
        if self.flow_run_id != Some(id) {
            return;
        }
        if let Some(run) = &mut self.flow_run {
            run.set_automation(lanes);
            cx.notify();
        }
    }

    pub(super) fn flow_panel(&self, cx: &mut Context<Self>) -> Div {
        let mut panel = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .gap(px(4.))
            .p(px(4.))
            .border_1()
            .border_color(cx.theme().border);
        panel = panel.child(
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .child(div().text_sm().font_weight(FontWeight::BOLD).child("FLOW"))
                .child(div().flex_1())
                .child(
                    Button::new("flow-refresh")
                        .small()
                        .outline()
                        .label("Refresh")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.refresh_flow_choices();
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("flow-stop")
                        .small()
                        .outline()
                        .label("Stop")
                        .disabled(self.flow_run.is_none())
                        .on_click(cx.listener(|this, _, _, cx| this.stop_flow(cx))),
                ),
        );
        if let Some(run) = &self.flow_run {
            panel = panel.child(div().text_sm().child(format!(
                "{} · {} / {}",
                run.name,
                flow_clock(run.seconds),
                flow_clock(run.clips.iter().map(|c| c.end()).fold(0., f64::max))
            )));
        } else {
            panel = panel.child(div().text_sm().child(self.flow_notice.clone()));
        }
        panel = panel.child(div().text_xs().text_color(cx.theme().muted_foreground)
            .child("Start a saved Flow. Clip overlaps crossfade; touching clips cut. Timed fcScript events run on their clip beats."));
        let flows = self
            .flow_choices
            .iter()
            .map(|flow| {
                let id = flow.id;
                Button::new(("flow-choice", id as usize))
                    .outline()
                    .small()
                    .label(format!("{} · {} tracks", flow.name, flow.clip_count))
                    .on_click(cx.listener(move |this, _, _, cx| this.start_flow(id, cx)))
            })
            .collect::<Vec<_>>();
        panel.child(
            div()
                .id("flow-choices")
                .flex()
                .flex_col()
                .gap(px(4.))
                .overflow_y_scroll()
                .children(flows),
        )
    }
}

fn flow_clock(seconds: f64) -> String {
    let seconds = seconds.max(0.) as u64;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}
