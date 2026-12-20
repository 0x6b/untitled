use std::time::Instant;

use rune::{El, TextStyle, col, icon, text};
use rune_kit::{
    Collapsible, ControlSize, Kit, MissingImage, Spinner,
    glyphs::{CHECK, CIRCLE_X, CLOSE},
};
use untitled_assistant::ed::AgentEvent;
use untitled_markdown::{Section, reply_sections};

use crate::{Workspace, markdown::MarkdownView};

pub(super) fn spinner(kit: &Kit) -> El {
    Spinner::new().size(kit.text_size(16.)).color(kit.c.border_focus).build(kit)
}

#[derive(Default)]
pub(crate) struct Research {
    agents: Vec<Agent>,
    // A manual choice takes precedence over folding on completion.
    expanded: Option<bool>,
}

struct Agent {
    id: String,
    task: String,
    sources: Vec<String>,
    start: Instant,
    finish: Option<Instant>,
    outcome: Outcome,
    expanded: bool,
}

enum Outcome {
    Running,
    Report(Vec<Section>),
    Failed(String),
    Stopped,
}

impl Research {
    pub(crate) fn update(&mut self, id: String, event: AgentEvent) {
        if let AgentEvent::Started(task) = event {
            self.agents.push(Agent {
                id,
                task,
                sources: Vec::new(),
                start: Instant::now(),
                finish: None,
                outcome: Outcome::Running,
                expanded: false,
            });
            return;
        }
        let Some(agent) = self.agents.iter_mut().find(|a| a.id == id && a.finish.is_none()) else {
            return;
        };
        agent.outcome = match event {
            AgentEvent::Started(_) => unreachable!(),
            AgentEvent::Read(source) => {
                if !agent.sources.contains(&source) {
                    agent.sources.push(source);
                }
                return;
            }
            AgentEvent::Finished(Ok(report)) => Outcome::Report(reply_sections(&report)),
            AgentEvent::Finished(Err(error)) => Outcome::Failed(error),
            AgentEvent::Stopped => Outcome::Stopped,
        };
        agent.finish = Some(Instant::now());
    }

    pub(crate) fn stop(&mut self) {
        for agent in self.agents.iter_mut().filter(|a| a.finish.is_none()) {
            agent.finish = Some(Instant::now());
            agent.outcome = Outcome::Stopped;
        }
    }

    pub(super) fn running(&self) -> bool {
        self.agents.iter().any(|a| a.finish.is_none())
    }

    pub(super) fn view(
        &self,
        thread: i64,
        index: usize,
        kit: &Kit,
        md: &MarkdownView,
        detail_style: TextStyle,
    ) -> El {
        let now = Instant::now();
        let count = self.agents.len();
        let running = self.running();
        let failed = self.agents.iter().any(|a| matches!(a.outcome, Outcome::Failed(_)));
        let stopped = self.agents.iter().any(|a| matches!(a.outcome, Outcome::Stopped));
        let open = self.expanded.unwrap_or(running || failed || stopped);
        let noun = if count == 1 { "agent" } else { "agents" };
        let label = if running {
            format!("Researching · {count} {noun}")
        } else if failed || stopped {
            format!("{count} {noun} · {}", if failed { "Failed" } else { "Stopped" })
        } else {
            format!("{count} {noun}")
        };
        let elapsed = |start: Instant, end: Instant| {
            text(format!("{}s", (end - start).as_secs()))
                .font(detail_style)
                .color(kit.c.text_muted)
        };
        let end = self.agents.iter().map(|a| a.finish.unwrap_or(now)).max().unwrap();
        let mut group = Collapsible::new(label, open)
            .key("research")
            .ghost()
            .arrow_start()
            .arrow_always()
            .wrap()
            .control_size(ControlSize::Regular)
            .trailing(elapsed(self.agents[0].start, end))
            .on_toggle(move |s: &mut Workspace| {
                if let Some((chat, _)) = s.chat.conversation(thread)
                    && let Some(group) = chat.research.get_mut(&index)
                {
                    group.expanded = Some(!open);
                }
            });
        if running && !open {
            group = group.leading(spinner(kit));
        } else if !running && !failed && !stopped {
            group = group.leading(icon(&CHECK, 14.).color(kit.c.text_muted));
        }
        if !open {
            return group.build(kit);
        }
        let mut list = col().w_full().pl(12.).pt(4.).gap(8.);
        for (n, agent) in self.agents.iter().enumerate() {
            let indicator = match agent.outcome {
                Outcome::Running => spinner(kit).key("agent-spinner"),
                Outcome::Report(_) => icon(&CHECK, 14.).color(kit.c.text_muted),
                Outcome::Failed(_) => icon(&CIRCLE_X, 14.).color(kit.c.danger.icon),
                Outcome::Stopped => icon(&CLOSE, 14.).color(kit.c.text_muted),
            };
            let expanded = agent.expanded;
            let task = agent.task.split_whitespace().collect::<Vec<_>>().join(" ");
            let mut row = Collapsible::new(&task, agent.expanded)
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
                .trailing(elapsed(agent.start, agent.finish.unwrap_or(now)))
                .on_toggle(move |s: &mut Workspace| {
                    if let Some((chat, _)) = s.chat.conversation(thread)
                        && let Some(group) = chat.research.get_mut(&index)
                        && let Some(agent) = group.agents.get_mut(n)
                    {
                        agent.expanded = !agent.expanded;
                        group.expanded = Some(true);
                    }
                });
            if agent.expanded {
                let mut body = col().w_full().pl(20.).pt(8.);
                body = match &agent.outcome {
                    Outcome::Report(blocks) => {
                        body.child(md.render(col().w_full(), blocks, |md, _| {
                            md.missing_image(MissingImage::AltText)
                        }))
                    }
                    Outcome::Failed(error) => body.child(
                        text(error).font(kit.ty.ui).color(kit.c.danger.fg).w_full().wrap_anywhere(),
                    ),
                    Outcome::Stopped | Outcome::Running => body,
                };
                row = row.child(body);
            }
            let (header, report) = row.build_parts(kit);
            let mut entry = col().key(format!("agent-{n}")).role("group").w_full().child(header);
            let detail = match agent.outcome {
                Outcome::Failed(_) => Some("Failed".to_string()),
                Outcome::Stopped => Some("Stopped".to_string()),
                _ if !agent.sources.is_empty() => {
                    Some(format!("Read: {}", agent.sources.join(", ")))
                }
                _ => None,
            };
            if let Some(detail) = detail {
                entry = entry.child(
                    text(detail)
                        .font(detail_style)
                        .color(kit.c.text_muted)
                        .pl(46.)
                        .w_full()
                        .wrap(),
                );
            }
            if let Some(report) = report {
                entry = entry.child(report);
            }
            list = list.child(entry);
        }
        group.child(list).build(kit)
    }
}
