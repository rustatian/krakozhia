use std::io::{self, Write as _};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, MouseButton, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use krakozhia_tui::rex::{RexResumeToken, RexStatusReport, RexStatusState, format_osc_7501};
use krakozhia_tui::state::Route;
use tokio::sync::mpsc;

const INPUT_POLL_TIMEOUT: Duration = Duration::from_millis(50);
const INPUT_CHANNEL_CAPACITY: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExitReason {
    CleanQuit,
    SignalTerminate,
}

pub(super) struct TerminalGuard {
    active: bool,
}

impl TerminalGuard {
    pub(super) fn enter() -> Result<Self> {
        enable_raw_mode().context("failed to enable terminal raw mode")?;
        if let Err(err) = execute!(io::stdout(), EnterAlternateScreen, EnableMouseCapture) {
            restore_terminal();
            return Err(err).context("failed to enter alternate screen");
        }
        Ok(Self { active: true })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if self.active {
            restore_terminal();
            self.active = false;
        }
    }
}

pub(super) fn restore_terminal() {
    let _ = disable_raw_mode();
    let _ = execute!(
        io::stdout(),
        DisableMouseCapture,
        LeaveAlternateScreen,
        crossterm::cursor::Show
    );
}

pub(super) fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        previous(info);
    }));
}

pub(super) fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub(super) fn emit_raw_sequences(seqs: &[String]) {
    if seqs.is_empty() {
        return;
    }
    let mut out = io::stdout().lock();
    for seq in seqs {
        let _ = out.write_all(seq.as_bytes());
    }
    let _ = out.flush();
}

/// Builds terminal escape sequences emitted during shutdown.
pub(super) fn build_exit_sequences(
    reason: ExitReason,
    resume_token: Option<&RexResumeToken>,
    pid: u32,
    unix_secs: u64,
) -> Vec<String> {
    match reason {
        ExitReason::CleanQuit => {
            let mut seqs = Vec::with_capacity(2);
            if let Some(token) = resume_token {
                seqs.push(token.format_clear(pid, unix_secs));
            }
            seqs.push(format_osc_7501(&RexStatusReport {
                state: RexStatusState::Clear,
                app: None,
                title: None,
                msg: None,
            }));
            seqs
        }
        ExitReason::SignalTerminate => Vec::new(),
    }
}

pub(super) fn emit_route_resume_record(
    token: Option<&RexResumeToken>,
    route: &Route,
    pid: u32,
    unix_secs: u64,
) {
    let Some(token) = token else {
        return;
    };
    let cwd = std::env::current_dir()
        .ok()
        .and_then(|p| p.to_str().map(str::to_string));
    let seq = match route {
        Route::Inbox => token.format_osc_7577(pid, unix_secs, &["krakozhia-tui"], cwd.as_deref()),
        Route::Detail { review_id } => token.format_osc_7577(
            pid,
            unix_secs,
            &["krakozhia-tui", review_id.as_str()],
            cwd.as_deref(),
        ),
    };
    emit_raw_sequences(&[seq]);
}

fn should_forward_input_event(ev: &Event) -> bool {
    match ev {
        Event::Mouse(mouse) => matches!(
            mouse.kind,
            MouseEventKind::Down(MouseButton::Left)
                | MouseEventKind::ScrollUp
                | MouseEventKind::ScrollDown
        ),
        _ => true,
    }
}

pub(super) fn spawn_input_reader(stop: Arc<AtomicBool>) -> mpsc::Receiver<Event> {
    let (tx, rx) = mpsc::channel(INPUT_CHANNEL_CAPACITY);
    std::thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            match event::poll(INPUT_POLL_TIMEOUT) {
                Ok(true) => match event::read() {
                    Ok(ev) => {
                        if should_forward_input_event(&ev) && tx.blocking_send(ev).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                },
                Ok(false) => {}
                Err(_) => break,
            }
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_sequences_clear_on_clean_quit_and_preserve_on_signal() {
        let token = RexResumeToken::from_raw("tok-exit").expect("token");
        let clean = build_exit_sequences(ExitReason::CleanQuit, Some(&token), 42, 1_760_000_000);
        assert_eq!(clean.len(), 2);
        assert!(clean[0].starts_with("\x1b]7577;"));
        assert!(clean[0].contains("clear=1"));
        assert_eq!(clean[1], "\x1b]7501;state=clear\x1b\\");

        let clean_no_token = build_exit_sequences(ExitReason::CleanQuit, None, 42, 1_760_000_000);
        assert_eq!(
            clean_no_token,
            vec!["\x1b]7501;state=clear\x1b\\".to_string()]
        );

        let sig =
            build_exit_sequences(ExitReason::SignalTerminate, Some(&token), 42, 1_760_000_000);
        assert!(sig.is_empty());
    }

    #[test]
    fn should_forward_input_event_filters_noisy_mouse_events() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};

        let mouse = |kind| {
            Event::Mouse(MouseEvent {
                kind,
                column: 0,
                row: 0,
                modifiers: KeyModifiers::NONE,
            })
        };
        let cases = [
            (
                "left down",
                mouse(MouseEventKind::Down(MouseButton::Left)),
                true,
            ),
            ("scroll up", mouse(MouseEventKind::ScrollUp), true),
            ("scroll down", mouse(MouseEventKind::ScrollDown), true),
            ("moved", mouse(MouseEventKind::Moved), false),
            (
                "left drag",
                mouse(MouseEventKind::Drag(MouseButton::Left)),
                false,
            ),
            (
                "left up",
                mouse(MouseEventKind::Up(MouseButton::Left)),
                false,
            ),
            (
                "right down",
                mouse(MouseEventKind::Down(MouseButton::Right)),
                false,
            ),
            (
                "middle down",
                mouse(MouseEventKind::Down(MouseButton::Middle)),
                false,
            ),
            (
                "key event",
                Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)),
                true,
            ),
            ("resize event", Event::Resize(80, 24), true),
        ];
        for (name, ev, expected) in cases {
            assert_eq!(should_forward_input_event(&ev), expected, "case '{name}'");
        }
    }
}
