//! The terminal screen. State is always shown as a symbol and a word, never by color alone.

use std::collections::VecDeque;

use chrono::{DateTime, Local, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Paragraph, Row, Sparkline, SparklineBar, Table, TableState, Wrap};
use ratatui::Frame;

use crate::events::duration;
use crate::monitor::{DeviceState, Event, Health, Monitor};
use crate::probe::advice;

/// Everything the screen needs, borrowed for one frame.
pub struct Screen<'a> {
    pub monitor: &'a Monitor,
    pub events: &'a VecDeque<Event>,
    pub notice: Option<&'a str>,
    pub demo: bool,
    pub now: DateTime<Utc>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    None,
    Quit,
    CheckSelected(usize),
    CheckAll,
}

pub struct View {
    pub color: bool,
    pub problems_only: bool,
    selected: Option<usize>,
    table: TableState,
}

impl View {
    pub fn new(color: bool) -> Self {
        Self {
            color,
            problems_only: false,
            selected: None,
            table: TableState::default(),
        }
    }

    /// Problems first, then the order of the config file.
    fn visible(&self, monitor: &Monitor) -> Vec<usize> {
        let mut rows: Vec<usize> = (0..monitor.states.len())
            .filter(|i| !self.problems_only || monitor.states[*i].health != Health::Up)
            .collect();
        rows.sort_by_key(|i| {
            let health = monitor.states[*i].health;
            (Health::ALL.iter().position(|h| *h == health), *i)
        });
        rows
    }

    /// The device the detail panel shows. Until someone picks one, that is the worst problem.
    fn current(&self, rows: &[usize]) -> Option<usize> {
        self.selected
            .filter(|i| rows.contains(i))
            .or_else(|| rows.first().copied())
    }

    pub fn on_key(&mut self, key: KeyEvent, monitor: &Monitor) -> Action {
        let rows = self.visible(monitor);
        let current = self.current(&rows);
        let position = current
            .and_then(|i| rows.iter().position(|row| *row == i))
            .unwrap_or(0);
        let last = rows.len().saturating_sub(1);
        let target = match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return Action::Quit
            }
            KeyCode::Char('q') => return Action::Quit,
            KeyCode::Char('r') => return current.map_or(Action::None, Action::CheckSelected),
            KeyCode::Char('R') => return Action::CheckAll,
            KeyCode::Char('f') => {
                self.problems_only = !self.problems_only;
                return Action::None;
            }
            KeyCode::Esc => {
                self.selected = None;
                return Action::None;
            }
            KeyCode::Down | KeyCode::Char('j') => (position + 1).min(last),
            KeyCode::Up | KeyCode::Char('k') => position.saturating_sub(1),
            KeyCode::PageDown => (position + 10).min(last),
            KeyCode::PageUp => position.saturating_sub(10),
            KeyCode::Home => 0,
            KeyCode::End => last,
            _ => return Action::None,
        };
        self.selected = rows.get(target).copied();
        Action::None
    }

    fn style(&self, health: Health) -> Style {
        if !self.color {
            return match health {
                Health::Down => Style::new().add_modifier(Modifier::BOLD),
                _ => Style::new(),
            };
        }
        match health {
            Health::Down => Style::new()
                .fg(Color::LightRed)
                .add_modifier(Modifier::BOLD),
            Health::Warning => Style::new().fg(Color::Yellow),
            Health::Behind => Style::new().fg(Color::Magenta),
            Health::Unknown => Style::new().fg(Color::DarkGray),
            Health::Up => Style::new().fg(Color::Green),
        }
    }

    fn quiet(&self) -> Style {
        if self.color {
            Style::new().fg(Color::Gray)
        } else {
            Style::new()
        }
    }

    fn panel(&self, title: String) -> Block<'static> {
        Block::bordered()
            .title(title)
            .border_style(if self.color {
                Style::new().fg(Color::DarkGray)
            } else {
                Style::new()
            })
            .title_style(Style::new().fg(Color::Reset).add_modifier(Modifier::BOLD))
    }

    pub fn draw(&mut self, frame: &mut Frame, screen: &Screen) {
        let area = frame.area();
        let [top, body, bottom] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .areas(area);
        self.header(frame, top, screen);
        self.footer(frame, bottom, screen);

        let rows = self.visible(screen.monitor);
        let current = self.current(&rows);
        if area.width >= 110 {
            let [upper, events] =
                Layout::vertical([Constraint::Min(12), Constraint::Percentage(32)]).areas(body);
            let [table, detail] =
                Layout::horizontal([Constraint::Percentage(60), Constraint::Fill(1)]).areas(upper);
            self.devices(frame, table, screen, &rows, current);
            self.detail(frame, detail, screen, current);
            self.log(frame, events, screen);
        } else {
            let [table, detail, events] = Layout::vertical([
                Constraint::Fill(3),
                Constraint::Length(9),
                Constraint::Fill(1),
            ])
            .areas(body);
            self.devices(frame, table, screen, &rows, current);
            self.detail(frame, detail, screen, current);
            self.log(frame, events, screen);
        }
    }

    fn header(&self, frame: &mut Frame, area: Rect, screen: &Screen) {
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let mut spans = vec![Span::styled(" FactoryOps ", bold)];
        if screen.demo {
            let badge = bold.add_modifier(Modifier::REVERSED);
            spans.push(Span::styled(" DEMO: pretend devices ", badge));
            spans.push(Span::raw(" "));
        }
        for health in Health::ALL {
            let count = screen.monitor.count(health);
            if count > 0 {
                let text = format!(" {} {count} {}", symbol(health), health.label());
                spans.push(Span::styled(text, self.style(health)));
                spans.push(Span::raw(" "));
            }
        }
        frame.render_widget(Line::from(spans), area);
        if area.width >= 90 {
            let clock = screen.now.with_timezone(&Local).format("%H:%M:%S ");
            frame.render_widget(
                Paragraph::new(clock.to_string()).alignment(Alignment::Right),
                area,
            );
        }
    }

    fn footer(&self, frame: &mut Frame, area: Rect, screen: &Screen) {
        let line = match screen.notice {
            Some(notice) => Line::styled(format!(" ! {notice}"), self.style(Health::Warning)),
            None => {
                let filter = if self.problems_only {
                    "f show all"
                } else {
                    "f problems only"
                };
                let keys = format!(
                    " ↑↓ select   {filter}   r check now   R check all   Esc worst   q quit"
                );
                Line::styled(keys, self.quiet())
            }
        };
        frame.render_widget(line, area);
    }

    fn devices(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        screen: &Screen,
        rows: &[usize],
        current: Option<usize>,
    ) {
        let title = if self.problems_only {
            " Problems "
        } else {
            " Devices "
        };
        let block = self.panel(title.into());
        if rows.is_empty() {
            let text = Paragraph::new("Everything is up. Press f to show all devices.");
            frame.render_widget(text.block(block), area);
            return;
        }
        let body = rows.iter().map(|i| {
            let (device, state) = (&screen.monitor.devices[*i], &screen.monitor.states[*i]);
            Row::new(vec![
                Line::styled(
                    format!("{} {}", symbol(state.health), state.health.label()),
                    self.style(state.health),
                ),
                Line::raw(device.name.clone()),
                Line::styled(device.group.clone(), self.quiet()),
                Line::raw(summary(state)),
                Line::raw(age(state, screen.now)).alignment(Alignment::Right),
            ])
        });
        let widths = [
            Constraint::Length(10),
            Constraint::Fill(3),
            Constraint::Length(10),
            Constraint::Fill(4),
            Constraint::Length(8),
        ];
        let header = Row::new(vec![
            Line::raw("State"),
            Line::raw("Device"),
            Line::raw("Group"),
            Line::raw("Reading"),
            Line::raw("For").alignment(Alignment::Right),
        ])
        .style(self.quiet());
        let table = Table::new(body, widths)
            .header(header)
            .row_highlight_style(
                Style::new()
                    .fg(Color::Reset)
                    .add_modifier(Modifier::REVERSED),
            )
            .block(block);
        self.table
            .select(current.and_then(|i| rows.iter().position(|r| *r == i)));
        frame.render_stateful_widget(table, area, &mut self.table);
    }

    fn detail(&self, frame: &mut Frame, area: Rect, screen: &Screen, current: Option<usize>) {
        let Some(index) = current else {
            frame.render_widget(self.panel(" Detail ".into()), area);
            return;
        };
        let (device, state) = (
            &screen.monitor.devices[index],
            &screen.monitor.states[index],
        );
        let block = self.panel(format!(" {} ", device.name));
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let quiet = self.quiet();
        let mut lines = vec![Line::from(vec![
            Span::styled(
                format!("{} {}", symbol(state.health), state.health.label()),
                self.style(state.health),
            ),
            Span::raw(format!("  {}", summary(state))),
        ])];
        lines.extend(
            guidance(screen.monitor, index)
                .into_iter()
                .map(|(label, text)| {
                    Line::from(vec![
                        Span::styled(format!("{label}: "), quiet),
                        Span::raw(text),
                    ])
                }),
        );
        if let Some(location) = &device.location {
            lines.push(Line::from(vec![
                Span::styled("Where: ", quiet),
                Span::raw(location.clone()),
            ]));
        }
        lines.push(Line::from(vec![
            Span::styled("Check: ", quiet),
            Span::raw(format!(
                "{} {} every {}s, {} ok, {} failed",
                device.probe.label(),
                device.address(),
                device.interval.as_secs(),
                state.checks_ok,
                state.checks_failed
            )),
        ]));

        let chart_height = if inner.height >= 14 { 5 } else { 0 };
        let [text_area, chart_area] =
            Layout::vertical([Constraint::Fill(1), Constraint::Length(chart_height)]).areas(inner);
        frame.render_widget(
            Paragraph::new(Text::from(lines)).wrap(Wrap { trim: true }),
            text_area,
        );
        if chart_height > 0 {
            self.chart(frame, chart_area, state);
        }
    }

    fn chart(&self, frame: &mut Frame, area: Rect, state: &DeviceState) {
        let width = area.width as usize;
        let shown: Vec<Option<u32>> = state
            .history
            .iter()
            .skip(state.history.len().saturating_sub(width))
            .copied()
            .collect();
        let peak = shown.iter().flatten().max().copied().unwrap_or(0);
        let [label, bars] =
            Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(area);
        frame.render_widget(
            Line::styled(
                format!("Response time, peak {peak} ms. x is a failed check."),
                self.quiet(),
            ),
            label,
        );
        let mut chart = Sparkline::default()
            // Zero would look like a gap, so the fastest checks still get a sliver.
            .data(
                shown
                    .iter()
                    .map(|v| SparklineBar::from(v.map(|ms| u64::from(ms.max(1)))))
                    .collect::<Vec<_>>(),
            )
            .max(u64::from(peak.max(8)))
            .absent_value_symbol("x")
            .absent_value_style(self.style(Health::Down));
        if self.color {
            chart = chart.style(Style::new().fg(Color::Cyan));
        }
        frame.render_widget(chart, bars);
    }

    fn log(&self, frame: &mut Frame, area: Rect, screen: &Screen) {
        let block = self.panel(" What changed ".into());
        let room = area.height.saturating_sub(2) as usize;
        let lines: Vec<Line> = screen
            .events
            .iter()
            .rev()
            // Devices coming up at startup are not news.
            .filter(|event| (event.from, event.to) != (Health::Unknown, Health::Up))
            .take(room)
            .map(|event| {
                let time = event
                    .at
                    .with_timezone(&Local)
                    .format("%H:%M:%S")
                    .to_string();
                let mut spans = vec![
                    Span::styled(format!("{time}  "), self.quiet()),
                    Span::styled(
                        format!("{} {:<9}", symbol(event.to), event.to.label()),
                        self.style(event.to),
                    ),
                    Span::raw(event.device.clone()),
                    Span::styled(format!("  {}", event.reason), self.quiet()),
                ];
                if let (Health::Down, Some(seconds)) = (event.from, event.previous_secs) {
                    let text = format!("  was down {}", duration(seconds));
                    spans.push(Span::styled(text, self.quiet()));
                }
                Line::from(spans)
            })
            .collect();
        frame.render_widget(Paragraph::new(lines).block(block), area);
    }
}

pub fn symbol(health: Health) -> &'static str {
    match health {
        Health::Down => "✖",
        Health::Warning => "▲",
        Health::Behind => "◌",
        Health::Unknown => "·",
        Health::Up => "●",
    }
}

/// One line that says what the last check found.
pub fn summary(state: &DeviceState) -> String {
    if let Some(count) = state.unconfirmed_failures() {
        return format!("missed {count}, confirming");
    }
    match (state.health, state.latency_ms) {
        (Health::Up, Some(ms)) => match &state.detail {
            Some(detail) => format!("{detail}, {}", milliseconds(ms)),
            None => milliseconds(ms),
        },
        _ => state.reason.clone(),
    }
}

fn milliseconds(ms: u32) -> String {
    match ms {
        0 => "<1 ms".into(),
        _ => format!("{ms} ms"),
    }
}

fn age(state: &DeviceState, now: DateTime<Utc>) -> String {
    state
        .since
        .map(|since| duration((now - since).num_seconds()))
        .unwrap_or_default()
}

fn guidance(monitor: &Monitor, index: usize) -> Vec<(&'static str, String)> {
    let (device, state) = (&monitor.devices[index], &monitor.states[index]);
    match (state.health, state.failure, device.parent) {
        (Health::Behind, _, Some(parent)) => vec![(
            "Do first",
            format!(
                "Fix {}. This device cannot be reached until it is back.",
                monitor.devices[parent].name
            ),
        )],
        (Health::Down, Some(kind), _) => {
            let (meaning, first) = advice(kind);
            let mut lines = vec![("Likely", meaning.into()), ("Do first", first.into())];
            let behind = monitor.behind(index);
            if behind > 0 {
                let devices = if behind == 1 { "device" } else { "devices" };
                lines.push(("Affects", format!("{behind} {devices} behind it")));
            }
            lines
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Settings};
    use crate::probe::{Failure, FailureKind, Reading, Warning};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    use std::sync::Arc;
    use std::time::Duration;

    fn monitor() -> (Monitor, VecDeque<Event>) {
        let config = Config::parse(include_str!("../examples/devices.toml")).unwrap();
        let mut monitor = Monitor::new(Arc::new(config.devices), Settings::default().fail_after, 1);
        let mut events = VecDeque::new();
        let start = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        for second in 0..3 {
            let t = start + chrono::TimeDelta::seconds(second * 10);
            for i in 0..5 {
                let result = match i {
                    0..=2 => Err(Failure {
                        kind: FailureKind::NoAnswer,
                        message: "no answer in 2000 ms".into(),
                    }),
                    3 => Ok(Reading {
                        latency: Duration::from_millis(12),
                        detail: None,
                        warning: Some(Warning {
                            code: "HTTP 503".into(),
                            message: "HTTP 503".into(),
                        }),
                    }),
                    _ => Ok(Reading {
                        latency: Duration::from_millis(3),
                        detail: None,
                        warning: None,
                    }),
                };
                events.extend(monitor.apply(i, t, t, result).events);
            }
        }
        (monitor, events)
    }

    fn render(width: u16, height: u16, view: &mut View) -> String {
        let (monitor, events) = monitor();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let screen = Screen {
            monitor: &monitor,
            events: &events,
            notice: None,
            demo: false,
            now: DateTime::from_timestamp(1_700_000_095, 0).unwrap(),
        };
        terminal.draw(|frame| view.draw(frame, &screen)).unwrap();
        let buffer = terminal.backend().buffer();
        buffer
            .content
            .chunks(width as usize)
            .map(|row| row.iter().map(|c| c.symbol()).collect::<String>() + "\n")
            .collect()
    }

    #[test]
    fn shows_the_cause_and_first_step_on_a_basic_ssh_terminal() {
        for (width, height) in [(80, 24), (160, 45)] {
            let text = render(width, height, &mut View::new(true));
            for expected in [
                "✖ 1 down",
                "◌ 2 behind",
                "▲ 1 warning",
                "no answer in 2000 ms",
                "Check power",
                "Panel 3, top shelf",
                "2 devices behind it",
                "behind Line 1 switch",
                "HTTP 503",
                "q quit",
            ] {
                assert!(
                    text.contains(expected),
                    "{width}x{height} lacks {expected:?}\n{text}"
                );
            }
        }
    }

    #[test]
    fn never_panics_at_odd_sizes() {
        for width in [1, 5, 20, 79, 109, 110, 300] {
            for height in [1, 2, 3, 8, 15, 100] {
                render(width, height, &mut View::new(false));
            }
        }
    }

    #[test]
    fn worst_problem_is_selected_until_someone_picks_a_device() {
        let (monitor, _) = monitor();
        let mut view = View::new(true);
        let press = |view: &mut View, code| view.on_key(KeyEvent::from(code), &monitor);
        assert_eq!(
            press(&mut view, KeyCode::Char('r')),
            Action::CheckSelected(0)
        );
        press(&mut view, KeyCode::Down);
        assert_eq!(
            press(&mut view, KeyCode::Char('r')),
            Action::CheckSelected(3)
        );
        press(&mut view, KeyCode::Esc);
        assert_eq!(
            press(&mut view, KeyCode::Char('r')),
            Action::CheckSelected(0)
        );
        press(&mut view, KeyCode::Char('f'));
        press(&mut view, KeyCode::End);
        assert_eq!(
            press(&mut view, KeyCode::Char('r')),
            Action::CheckSelected(2)
        );
        assert_eq!(press(&mut view, KeyCode::Char('q')), Action::Quit);
    }
}
