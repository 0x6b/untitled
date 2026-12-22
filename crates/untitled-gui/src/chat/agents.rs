use std::collections::HashSet;

use jiff::{Timestamp, ZonedDateTime};
use rune::{Beat, Easing, El, Icon, Label, Link, Sequence, Tx, col, el, icon, labels, row, text};
use rune_kit::{
    Button, Collapsible, ControlSize, Kit, MissingImage,
    glyphs::{CHECK, CIRCLE_X, CLOSE},
};
#[cfg(test)]
use tempfile::tempdir;
use untitled_assistant::ed::AgentEvent;
use untitled_host::open_external;
use untitled_markdown::reply_sections;
use untitled_store::chat::{ResearchOutcome as Outcome, ResearchRecord as Record};

use super::{Sidebar, skills::reference_links};
use crate::{Workspace, markdown::MarkdownView};

pub(super) fn spinner(kit: &Kit) -> El {
    static FILE: Icon = Icon {
        name: "ed-writing",
        view: 16.,
        body: r#"<path d="M3.5 1H9L13.5 5.5V14a1 1 0 0 1-1 1h-9a1 1 0 0 1-1-1V2a1 1 0 0 1 1-1ZM9 1v3.5a1 1 0 0 0 1 1h3.5" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linejoin="round"/>"#,
    };
    // Slide each stroke into its own clip, then fade all three together.
    const FPS: f32 = 15.;
    const RADIUS: f32 = 0.7;
    const fn write(width: f32, start: f64) -> (f32, [Beat; 6]) {
        let fps = FPS as f64;
        let beats = [
            Beat::new(0.).translate(-width, 0.),
            Beat::new(start / fps).translate(-width, 0.),
            Beat::new((start + 10.) / fps).easing(Easing::LINEAR),
            Beat::new(41. / fps),
            Beat::new(53. / fps).opacity(0.).easing(Easing::LINEAR),
            Beat::new(54. / fps).opacity(0.),
        ];
        (width, beats)
    }
    const LINES: [(f32, [Beat; 6]); 3] = [write(7., 2.), write(7., 14.), write(4.5, 26.)];
    let ink = kit.c.border_focus;
    let size = kit.text_size(16.);
    let mut file = el().size(16., 16.).child(icon(&FILE, 16.).color(ink));
    for (i, &(width, ref beats)) in LINES.iter().enumerate() {
        let stroke = el()
            .size(width, 2. * RADIUS)
            .pixel_snap(false)
            .radius(RADIUS)
            .fill(ink)
            .sequence(Sequence::new(beats).repeating().fps(FPS));
        file = file.child(
            el().size(width, 2. * RADIUS)
                .absolute(4.5, 7. + i as f32 * 2.5 - RADIUS)
                .pixel_snap(false)
                .clip_rounded(RADIUS)
                .child(stroke),
        );
    }
    let inset = (size - 16.) / 2.;
    el().role("progressbar")
        .label(labels::label(Label::Loading))
        .size(size, size)
        .pixel_snap(false)
        .child(file.scale(size / 16.).absolute(inset, inset))
}

pub(super) fn running(record: &Record) -> bool {
    matches!(record.outcome, Outcome::Running)
}

#[derive(Clone, Default)]
pub(crate) struct Research {
    attempt: usize,
    expanded: Option<bool>,
    open: HashSet<usize>,
    deleting: Option<usize>,
}

impl Research {
    pub(crate) fn next_attempt(records: &[Record]) -> Self {
        Self {
            attempt: records.last().map_or(1, |r| r.attempt + 1),
            ..Self::default()
        }
    }

    pub(crate) fn update(&self, records: &mut Vec<Record>, id: String, event: AgentEvent) {
        let now = Timestamp::now().as_millisecond();
        if let AgentEvent::Started { task, web, forked } = event {
            records.push(Record {
                attempt: self.attempt,
                id,
                task,
                web,
                forked,
                start: now,
                finish: None,
                sources: Vec::new(),
                citations: Vec::new(),
                outcome: Outcome::Running,
                delivered: false,
            });
            return;
        }
        let Some(agent) = records.iter_mut().find(|a| a.attempt == self.attempt && a.id == id)
        else {
            return;
        };
        if matches!(event, AgentEvent::Delivered) && matches!(agent.outcome, Outcome::Report(_)) {
            agent.delivered = true;
        }
        if !running(agent) {
            return;
        }
        match event {
            AgentEvent::Started { .. } | AgentEvent::Delivered => return,
            AgentEvent::Read(source) => {
                if !agent.sources.contains(&source) {
                    agent.sources.push(source);
                }
            }
            AgentEvent::Citations(citations) => agent.citations = citations,
            AgentEvent::Finished(Ok(report)) => {
                agent.outcome = Outcome::Report(report);
                agent.delivered = agent.web;
            }
            AgentEvent::Finished(Err(error)) => agent.outcome = Outcome::Failed(error),
            AgentEvent::Stopped => agent.outcome = Outcome::Stopped,
        }
        if !running(agent) {
            agent.finish = Some(now);
        }
    }

    pub(crate) fn stop(records: &mut [Record]) -> bool {
        let mut changed = false;
        for agent in records.iter_mut().filter(|a| running(a)) {
            agent.finish = Some(Timestamp::now().as_millisecond());
            agent.outcome = Outcome::Stopped;
            changed = true;
        }
        changed
    }

    pub(super) fn view(
        &self,
        (thread, index): (i64, usize),
        records: &[Record],
        kit: &Kit,
        md: &MarkdownView,
        active: bool,
    ) -> El {
        let detail = kit.ty.ui_compact;
        let now = ZonedDateTime::now();
        let duration = |a: &Record| {
            a.finish
                .or_else(|| running(a).then(|| now.timestamp().as_millisecond()))
                .map(|end| (end - a.start).max(0))
        };
        let elapsed = |ms: Option<i64>| {
            text(ms.map_or_else(|| "–".into(), |ms| format!("{}s", ms / 1000)))
                .font(detail)
                .color(kit.c.text_muted)
        };
        let busy = records.iter().any(running);
        let open = self.expanded.unwrap_or(busy);
        let count = records.len();
        let noun = if count == 1 { "agent" } else { "agents" };
        let status = if busy {
            "Researching"
        } else if records.iter().any(|a| matches!(a.outcome, Outcome::Interrupted)) {
            "Interrupted"
        } else if records.iter().any(|a| matches!(a.outcome, Outcome::Failed(_))) {
            "Failed"
        } else if records.iter().any(|a| matches!(a.outcome, Outcome::Stopped)) {
            "Stopped"
        } else {
            "Research"
        };
        // Count overlapping workers once and omit idle time between retries.
        let total = records
            .chunk_by(|a, b| a.attempt == b.attempt)
            .map(|attempt| {
                attempt
                    .iter()
                    .map(|a| Some(a.start - attempt[0].start + duration(a)?))
                    .max()
                    .flatten()
            })
            .sum();
        let mut group = Collapsible::new(format!("{status} · {count} {noun}"), open)
            .key("research")
            .ghost()
            .arrow_start()
            .arrow_always()
            .wrap()
            .control_size(ControlSize::Regular)
            .trailing(elapsed(total))
            .on_toggle(move |s: &mut Workspace| {
                if let Some((chat, _)) = s.chat.conversation(thread) {
                    let state = chat.view.research.entry(index).or_default();
                    state.expanded = Some(!open);
                    state.deleting = None;
                }
            });
        if busy && !open {
            group = group.leading(spinner(kit));
        } else if status == "Research" {
            group = group.leading(icon(&CHECK, 14.).color(kit.c.text_muted));
        }
        if !open {
            return group.build(kit);
        }
        let note =
            |s: String| text(s).font(detail).color(kit.c.text_muted).w_full().wrap_anywhere();
        let mut list = col().w_full().pl(8.).pt(4.).gap(8.);
        for (n, agent) in records.iter().enumerate() {
            let indicator = match agent.outcome {
                Outcome::Running => spinner(kit).key("agent-spinner"),
                Outcome::Report(_) => icon(&CHECK, 14.).color(kit.c.text_muted),
                Outcome::Failed(_) => icon(&CIRCLE_X, 14.).color(kit.c.danger.icon),
                Outcome::Stopped | Outcome::Interrupted => {
                    icon(&CLOSE, 14.).color(kit.c.text_muted)
                }
            };
            let expanded = self.open.contains(&n);
            let mut task = agent.task.split_whitespace().collect::<Vec<_>>().join(" ");
            if agent.web {
                task.insert_str(0, "Web: ");
            }
            let mut item = Collapsible::new(&task, expanded)
                .key(format!("agent-{n}"))
                .ghost()
                .arrow_start()
                .arrow_always()
                .control_size(ControlSize::Regular)
                .leading(indicator)
                .grow_header()
                .title_with(move |font, ink| {
                    let title = text(task).font(font).color(ink).min_w(0.).shrink();
                    if expanded { title.wrap_anywhere() } else { title.truncate() }
                })
                .trailing(elapsed(duration(agent)))
                .on_toggle(move |s: &mut Workspace| {
                    if let Some((chat, _)) = s.chat.conversation(thread) {
                        let state = chat.view.research.entry(index).or_default();
                        if !state.open.remove(&n) {
                            state.open.insert(n);
                        }
                        state.expanded = Some(true);
                        state.deleting = None;
                    }
                });
            if expanded {
                let mut body = col().w_full().pl(12.).pt(4.).gap(5.);
                let status = match agent.outcome {
                    Outcome::Running => "Running",
                    Outcome::Report(_) if agent.delivered => "Delivered to Ed",
                    Outcome::Report(_) => "Not delivered to Ed",
                    Outcome::Failed(_) => "Failed",
                    Outcome::Stopped => "Stopped",
                    Outcome::Interrupted => "Interrupted",
                };
                if let Ok(start) = Timestamp::from_millisecond(agent.start) {
                    let date = start.to_zoned_datetime(now.time_zone().clone());
                    let kind = if agent.web {
                        "Searched"
                    } else if agent.forked {
                        "With chat context"
                    } else {
                        "Without chat context"
                    };
                    body = body.child(note(format!(
                        "{kind} · {}\nAttempt {} · {status}",
                        date.strftime("%Y-%m-%d %H:%M:%S"),
                        agent.attempt
                    )));
                }
                if !agent.sources.is_empty() {
                    body = body.child(note(format!("Read: {}", agent.sources.join(", "))));
                }
                match &agent.outcome {
                    Outcome::Report(report) => {
                        body = body.child(md.render(
                            col().w_full(),
                            &reply_sections(report),
                            |md, _| {
                                reference_links(
                                    md.missing_image(MissingImage::AltText),
                                    None,
                                    agent.web,
                                )
                            },
                        ));
                    }
                    Outcome::Failed(error) => {
                        body = body.child(
                            text(error)
                                .font(kit.ty.ui)
                                .color(kit.c.danger.fg)
                                .w_full()
                                .wrap_anywhere(),
                        );
                    }
                    _ => (),
                }
                for citation in &agent.citations {
                    let label =
                        if citation.title.is_empty() { &citation.url } else { &citation.title };
                    body = body.child(
                        text(label)
                            .font(kit.ty.ui_compact)
                            .color(kit.c.border_focus)
                            .link(Link::new(0..label.len(), citation.url.clone()))
                            .help(citation.url.clone())
                            .w_full()
                            .wrap_anywhere()
                            .on_link(|s: &mut Workspace, url, _| {
                                if (url.starts_with("https://") || url.starts_with("http://"))
                                    && let Err(error) = open_external(url)
                                    && let Some(side) = &mut s.chat.0
                                {
                                    side.chats.active.notice = error.to_string();
                                }
                            }),
                    );
                }
                if !running(agent) && active {
                    let confirming = self.deleting == Some(n);
                    if confirming {
                        body = body.child(note(
                            "Delete this record? Quotes in replies and drafts will remain.".into(),
                        ));
                    }
                    let mut actions = row().gap(6.);
                    for label in
                        if confirming { ["Cancel", "Confirm delete"] } else { ["Quote", "Delete"] }
                    {
                        if label == "Quote" && !matches!(agent.outcome, Outcome::Report(_)) {
                            continue;
                        }
                        actions = actions.child(
                            Button::new(label)
                                .control_size(ControlSize::Small)
                                .on_press(move |s: &mut Workspace, tx: &mut Tx| {
                                    if let Some(side) = &mut s.chat.0
                                        && side.chats.active.thread.id == thread
                                    {
                                        side.research_action(index, n, label);
                                        s.changed(tx);
                                    }
                                })
                                .build(kit)
                                .key(label),
                        );
                    }
                    body = body.child(actions);
                }
                item = item.child(body);
            }
            list = list.child(item.build(kit));
        }
        group.child(list).build(kit)
    }
}

impl Sidebar {
    fn research_action(&mut self, index: usize, n: usize, label: &str) {
        let chat = &mut self.chats.active;
        let Some(records) = chat.thread.research.get_mut(&index) else { return };
        let Some(record) = records.get(n) else { return };
        let state = chat.view.research.entry(index).or_default();
        match label {
            "Quote" => {
                if let Outcome::Report(report) = &record.outcome {
                    let quote = report.clone();
                    self.insert_quote(&quote);
                    self.save();
                }
            }
            "Delete" => state.deleting = Some(n),
            "Confirm delete" if state.deleting == Some(n) => {
                records.remove(n);
                if records.is_empty() {
                    chat.thread.research.remove(&index);
                }
                state.open.clear();
                state.deleting = None;
                chat.mark_research(index);
                chat.persist(&mut self.chats.store);
            }
            _ => state.deleting = None,
        }
    }
}

#[test]
fn retry_reuses_agent_id_without_replacing_a_stopped_attempt() {
    use untitled_store::chat::{Message, Role};

    use crate::{Panel, tests::editor};

    let dir = tempdir().unwrap();
    let mut rt = editor("draft");
    rt.update(|s, tx| {
        s.file = dir.path().join("session.sqlite");
        s.toggle(Panel::Ed, tx);
        let side = s.chat.0.as_mut().unwrap();
        let chat = &mut side.chats.active;
        chat.thread.messages.push(Message::new(Role::User, "check"));
        let records = chat.thread.research.entry(0).or_default();
        let start = || AgentEvent::Started { task: "date".into(), web: true, forked: false };
        Research::next_attempt(records).update(records, "1".into(), start());
        assert!(Research::stop(records));
        let retry = Research::next_attempt(records);
        retry.update(records, "1".into(), start());
        retry.update(records, "1".into(), AgentEvent::Finished(Ok("a\nb".into())));
        chat.mark_research(0);
        chat.persist(&mut side.chats.store);
        let id = chat.thread.id;
        let saved = side.chats.store.load(id).unwrap();
        assert_eq!(saved.research[&0][0].outcome, Outcome::Stopped);
        assert_eq!(saved.research[&0][1].attempt, 2);
        assert!(saved.research[&0][1].delivered);
        side.resume(saved);
        side.research_action(0, 1, "Quote");
        side.research_action(0, 1, "Delete");
        assert_eq!(side.chats.store.load(id).unwrap().research[&0].len(), 2);
        side.research_action(0, 1, "Confirm delete");
        let saved = side.chats.store.load(id).unwrap();
        assert_eq!(saved.research[&0].len(), 1);
        assert_eq!(saved.draft, "> a\n> b\n");
        assert_eq!(saved.messages.len(), 1);
    });
}
