//! Glue between [`App`] and `bmux_tui_runtime`.

use std::io::{Stdout, Write as _, stdout};
use std::time::Duration;

use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::terminal::Terminal;
use bmux_tui::terminal_io::{TerminalGuard, terminal_size};
use bmux_tui_runtime::{
    Program, Runtime, RuntimeConfig, RuntimeError, RuntimeEvent, TerminalInput, TerminalPresenter,
    Update,
};

use crate::msg::Msg;
use crate::output::Output;
use crate::state::App;
use crate::tasks::later;
use crate::view::render;

/// Ticks a second, while anything moves.
pub const TICKS: u64 = 8;
const TICK: Duration = Duration::from_millis(1000 / TICKS);
/// How often ages on screen are brought up to date.
const CLOCK: Duration = Duration::from_secs(30);

/// Errors from the TUI.
#[derive(Debug, thiserror::Error)]
pub enum TuiError {
    /// Terminal I/O failed.
    #[error("terminal I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// `[keys]` is invalid.
    #[error(transparent)]
    Keys(#[from] crate::keymap::KeymapError),
    /// `ui.window` is invalid.
    #[error("ui.window: {0:?} is not a span of at most 7d (try 24h)")]
    Window(String),
}

struct ModalProgram {
    app: App,
}

impl Program for ModalProgram {
    type Message = Msg;
    type Error = std::io::Error;

    fn update(&mut self, event: RuntimeEvent<Msg>) -> Result<Update<Msg>, std::io::Error> {
        let update = match event {
            RuntimeEvent::Terminal(event) => self.app.on_event(&event),
            RuntimeEvent::Message(Msg::InputError(error)) => return Err(error),
            RuntimeEvent::Message(msg) => self.app.on_message(msg),
            RuntimeEvent::Timer(_) => Update::none(),
        };
        // Time only passes while something on screen shows it.
        let update = if self.app.is_moving() {
            update.with_command(later("tick", TICK, || Msg::Tick))
        } else {
            update
        };
        Ok(if self.app.focused {
            update.with_command(later("clock", CLOCK, || Msg::Clock))
        } else {
            update
        })
    }
}

fn render_program(program: &mut ModalProgram, cx: &mut PaintCx<'_, '_>) {
    let app = &mut program.app;
    if !app.output.adapts(&app.theme) {
        render(app, cx);
        return;
    }
    // Paint aside, adapt the cells, then copy them in.
    let area = cx.clip();
    let mut buffer = bmux_tui::buffer::Buffer::empty(area);
    {
        let mut frame = bmux_tui::frame::Frame::new(&mut buffer);
        render(app, &mut PaintCx::new(&mut frame));
    }
    app.output.adapt(&mut buffer, &app.theme);
    for y in 0..area.height {
        cx.copy_cells(&buffer, y, 0..area.width);
    }
}

/// Run the TUI until the user quits. Takes over the terminal and always
/// restores it, including on errors.
///
/// # Errors
///
/// * [`TuiError::Io`] if the terminal cannot be initialized, drawn, or
///   restored
pub async fn run(app: App) -> Result<(), TuiError> {
    let mut guard = TerminalGuard::enter(stdout())?;
    // Focus reports let reloading pause while the window is in the background.
    let _ = stdout()
        .write_all(b"\x1b[?1004h")
        .and_then(|()| stdout().flush());
    let result = Box::pin(run_in_terminal(&mut guard, app)).await;
    let _ = stdout().write_all(b"\x1b[?1004l");
    let restored = guard.leave().map(|_: Stdout| ());
    result?;
    Ok(restored?)
}

async fn run_in_terminal(
    guard: &mut TerminalGuard<Stdout>,
    mut app: App,
) -> Result<(), std::io::Error> {
    let writer = guard
        .writer_mut()
        .ok_or_else(|| std::io::Error::other("terminal guard does not own stdout"))?;
    let size = terminal_size()?;
    let mut terminal = Terminal::new(writer, Rect::new(0, 0, size.width, size.height));
    app.output = Output::detect(&app.config.ui);
    terminal.set_color_depth(app.output.depth);
    let presenter = TerminalPresenter::new(terminal, render_program);
    let (runtime, handle) = Runtime::new(ModalProgram { app }, presenter, RuntimeConfig::default());

    let _ = handle.try_send(Msg::Start);

    let mut input = TerminalInput::start::<ModalProgram>(handle, Msg::InputError);
    let result = Box::pin(runtime.run()).await;
    input.shutdown().await;

    match result {
        Ok(_) => Ok(()),
        Err(
            RuntimeError::Program {
                error,
                cleanup_error,
                ..
            }
            | RuntimeError::Presenter {
                error,
                cleanup_error,
                ..
            },
        ) => Err(match cleanup_error {
            Some(cleanup) => {
                std::io::Error::other(format!("{error}; restoration also failed: {cleanup}"))
            }
            None => error,
        }),
    }
}
