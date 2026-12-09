//! A Ratatui example that shows the full range of RGB colors that can be displayed in the terminal.
//!
//! Requires a terminal that supports 24-bit color (true color) and unicode.
//!
//! This example also demonstrates how implementing the Widget trait on a mutable reference
//! allows the widget to update its state while it is being rendered. This allows the fps
//! widget to update the fps calculation and the colors widget to update a cached version of
//! the colors to render instead of recalculating them every frame.
//!
//! This is an alternative to using the `StatefulWidget` trait and a separate state struct. It
//! is useful when the state is only used by the widget and doesn't need to be shared with
//! other widgets.
//!
//! This example runs with the Ratatui library code in the branch that you are currently reading.
//! See the [`latest`] branch for the code which works with the most recent Ratatui release.
//!
//! [`latest`]: https://github.com/ratatui/ratatui/tree/latest

use std::cell::Cell;
use std::io::{self, Stdout, Write, stdout};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use color_eyre::Result;
use crossterm::event::{self, KeyCode, KeyModifiers};
use palette::convert::FromColorUnclamped;
use palette::{Okhsv, Srgb};
use ratatui::Terminal;
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::Color;
use ratatui::text::Text;
use ratatui::widgets::Widget;
use ratatui_crossterm::DIRECT_ENCODE;

fn main() -> Result<()> {
    color_eyre::install()?;
    // Use the normal setup (raw mode, alternate screen, panic hook), but draw through our own
    // writer.
    ratatui::init();
    let result = run();
    ratatui::restore();
    result
}

fn run() -> Result<()> {
    let app = App::default();
    let writer = FrameWriter {
        stdout: stdout(),
        frame: Vec::new(),
        buffering: Rc::clone(&app.buffering),
    };
    let mut terminal = Terminal::new(CrosstermBackend::new(writer))?;
    app.run(&mut terminal)
}

type AppTerminal = Terminal<CrosstermBackend<FrameWriter>>;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Buffering {
    /// Write straight to [`Stdout`], which passes output on in chunks of about 1 KiB
    #[default]
    Stdout,

    /// Collect the whole frame and write it when the backend is flushed
    Frame,
}

/// A writer that can switch between the two [`Buffering`] modes while the app is running.
struct FrameWriter {
    stdout: Stdout,
    frame: Vec<u8>,
    buffering: Rc<Cell<Buffering>>,
}

impl Write for FrameWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self.buffering.get() {
            Buffering::Stdout => self.stdout.write(bytes),
            Buffering::Frame => self.frame.write(bytes),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stdout.write_all(&self.frame)?;
        self.frame.clear();
        self.stdout.flush()
    }
}

#[derive(Debug, Default)]
struct App {
    /// The current state of the app (running or quit)
    state: AppState,

    /// A widget that displays the current frames per second
    fps_widget: FpsWidget,

    /// A widget that displays the full range of RGB colors that can be displayed in the terminal.
    colors_widget: ColorsWidget,

    /// Whether frames are diffed against the previous frame or written in full
    draw_mode: DrawMode,

    /// How long to wait for events between frames
    pacing: Pacing,

    /// Average time spent drawing a frame (excludes waiting for events)
    draw_time: AverageTime,

    /// Average time spent waiting for events
    wait_time: AverageTime,

    /// How output is buffered, shared with the [`FrameWriter`]
    buffering: Rc<Cell<Buffering>>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum DrawMode {
    /// Write only the cells that changed since the last frame
    #[default]
    Diff,

    /// Write every cell without comparing it to the last frame
    Full,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Pacing {
    /// Wait a full 1/60s after each draw, so the frame time is the draw time plus 16.7ms
    FixedWait,

    /// Wait for whatever is left of the 1/60s frame after drawing
    Fps60,

    /// Wait until the next 1/60s tick, so a late wake-up shortens the next wait
    #[default]
    Deadline,

    /// Check for events without waiting
    Uncapped,
}

impl Pacing {
    const FRAME: Duration = Duration::from_nanos(1_000_000_000 / 60);

    fn timeout(self, frame_start: Instant, next_frame: &mut Instant) -> Duration {
        match self {
            Self::FixedWait => Self::FRAME,
            Self::Fps60 => Self::FRAME.saturating_sub(frame_start.elapsed()),
            Self::Deadline => {
                let now = Instant::now();
                *next_frame += Self::FRAME;
                if *next_frame < now {
                    // Too far behind to catch up, so start again from here.
                    *next_frame = now;
                }
                *next_frame - now
            }
            Self::Uncapped => Duration::ZERO,
        }
    }

    const fn next(self) -> Self {
        match self {
            Self::FixedWait => Self::Fps60,
            Self::Fps60 => Self::Deadline,
            Self::Deadline => Self::Uncapped,
            Self::Uncapped => Self::FixedWait,
        }
    }
}

/// Averages a duration over roughly one second.
#[derive(Debug, Default)]
struct AverageTime {
    total: Duration,
    frames: u32,
    window_start: Option<Instant>,
    average: Duration,
}

#[derive(Debug, Default, PartialEq, Eq)]
enum AppState {
    /// The app is running
    #[default]
    Running,

    /// The user has requested the app to quit
    Quit,
}

/// A widget that displays the current frames per second
#[derive(Debug)]
struct FpsWidget {
    /// The number of elapsed frames that have passed - used to calculate the fps
    frame_count: usize,

    /// The last instant that the fps was calculated
    last_instant: Instant,

    /// The current frames per second
    fps: Option<f32>,
}

/// A widget that displays the full range of RGB colors that can be displayed in the terminal.
///
/// This widget is animated and will change colors over time.
#[derive(Debug, Default)]
struct ColorsWidget {
    /// The colors to render - should be double the height of the area as we render two rows of
    /// pixels for each row of the widget using the half block character. This is computed any time
    /// the size of the widget changes.
    colors: Vec<Vec<Color>>,

    /// the number of elapsed frames that have passed - used to animate the colors by shifting the
    /// x index by the frame number
    frame_count: usize,
}

impl App {
    /// Run the app
    ///
    /// This is the main event loop for the app.
    pub fn run(mut self, terminal: &mut AppTerminal) -> Result<()> {
        let mut next_frame = Instant::now();
        while self.is_running() {
            let start = Instant::now();
            match self.draw_mode {
                DrawMode::Diff => {
                    terminal.draw(|frame| frame.render_widget(&mut self, frame.area()))?;
                }
                DrawMode::Full => self.draw_full(terminal)?,
            }
            self.draw_time.record(start.elapsed());
            let wait_start = Instant::now();
            self.handle_events(start, &mut next_frame)?;
            self.wait_time.record(wait_start.elapsed());
        }
        Ok(())
    }

    /// Equivalent of [`Terminal::draw`](ratatui::Terminal::draw) that skips the diff.
    ///
    /// This assumes every cell is one column wide, which is true for this example.
    fn draw_full(&mut self, terminal: &mut AppTerminal) -> Result<()> {
        terminal.autoresize()?;
        let mut frame = terminal.get_frame();
        let area = frame.area();
        frame.render_widget(self, area);

        // Take the buffer so that it can be read while the backend is borrowed, without a copy.
        let buffer = std::mem::take(terminal.current_buffer_mut());
        let width = usize::from(area.width);
        let cells = buffer
            .content
            .chunks(width)
            .zip(area.top()..)
            .flat_map(|(row, y)| {
                row.iter()
                    .zip(area.left()..)
                    .map(move |(cell, x)| (x, y, cell))
            });
        terminal.backend_mut().draw(cells)?;
        *terminal.current_buffer_mut() = buffer;

        terminal.hide_cursor()?;
        terminal.swap_buffers();
        Backend::flush(terminal.backend_mut())?;
        Ok(())
    }

    const fn is_running(&self) -> bool {
        matches!(self.state, AppState::Running)
    }

    /// Handle any events that have occurred since the last time the app was rendered.
    fn handle_events(&mut self, frame_start: Instant, next_frame: &mut Instant) -> Result<()> {
        let timeout = self.pacing.timeout(frame_start, next_frame);
        if !event::poll(timeout)? {
            return Ok(());
        }
        if let Some(key) = event::read()?.as_key_press_event() {
            match key.code {
                KeyCode::Char('d' | 'D') => self.toggle_draw_mode(),
                KeyCode::Char('b' | 'B') => self.toggle_buffering(),
                KeyCode::Char('e' | 'E') => {
                    DIRECT_ENCODE.fetch_xor(true, Ordering::Relaxed);
                    self.reset_stats();
                }
                KeyCode::Char('p' | 'P') => self.next_pacing(),
                KeyCode::Char('q' | 'Q') | KeyCode::Esc => self.state = AppState::Quit,
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.state = AppState::Quit;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn toggle_draw_mode(&mut self) {
        self.draw_mode = match self.draw_mode {
            DrawMode::Diff => DrawMode::Full,
            DrawMode::Full => DrawMode::Diff,
        };
        self.reset_stats();
    }

    fn next_pacing(&mut self) {
        self.pacing = self.pacing.next();
        self.reset_stats();
    }

    fn toggle_buffering(&mut self) {
        self.buffering.set(match self.buffering.get() {
            Buffering::Stdout => Buffering::Frame,
            Buffering::Frame => Buffering::Stdout,
        });
        self.reset_stats();
    }

    fn reset_stats(&mut self) {
        self.wait_time = AverageTime::default();
        self.draw_time = AverageTime::default();
        self.fps_widget = FpsWidget::default();
    }
}

impl AverageTime {
    fn record(&mut self, elapsed: Duration) {
        let window_start = *self.window_start.get_or_insert_with(Instant::now);
        self.total += elapsed;
        self.frames += 1;
        if window_start.elapsed() > Duration::from_secs(1) {
            self.average = self.total / self.frames;
            self.total = Duration::ZERO;
            self.frames = 0;
            self.window_start = Some(Instant::now());
        }
    }
}

/// Implement the Widget trait for &mut App so that it can be rendered
///
/// This is implemented on a mutable reference so that the app can update its state while it is
/// being rendered. This allows the fps widget to update the fps calculation and the colors widget
/// to update the colors to render.
impl Widget for &mut App {
    fn render(self, area: Rect, buf: &mut Buffer) {
        use Constraint::{Length, Min};
        let [top, colors] = area.layout(&Layout::vertical([Length(1), Min(0)]));
        let [title, fps] = top.layout(&Layout::horizontal([Min(0), Length(10)]));
        let mode = self.draw_mode;
        let pacing = self.pacing;
        let buffering = self.buffering.get();
        let encoder = if DIRECT_ENCODE.load(Ordering::Relaxed) {
            "Direct"
        } else {
            "Crossterm"
        };
        let wait_ms = self.wait_time.average.as_secs_f64() * 1000.0;
        let draw_ms = self.draw_time.average.as_secs_f64() * 1000.0;
        Text::from(format!(
            "[p] {pacing:?} | [d] {mode:?} | [b] {buffering:?} | [e] {encoder} | draw {draw_ms:.2} ms | wait {wait_ms:.2} ms | [q] quit"
        ))
        .centered()
        .render(title, buf);
        self.fps_widget.render(fps, buf);
        self.colors_widget.render(colors, buf);
    }
}

/// Default impl for `FpsWidget`
///
/// Manual impl is required because we need to initialize the `last_instant` field to the current
/// instant.
impl Default for FpsWidget {
    fn default() -> Self {
        Self {
            frame_count: 0,
            last_instant: Instant::now(),
            fps: None,
        }
    }
}

/// Widget impl for `FpsWidget`
///
/// This is implemented on a mutable reference so that we can update the frame count and fps
/// calculation while rendering.
impl Widget for &mut FpsWidget {
    fn render(self, area: Rect, buf: &mut Buffer) {
        self.calculate_fps();
        if let Some(fps) = self.fps {
            let text = format!("{fps:.1} fps");
            Text::from(text).render(area, buf);
        }
    }
}

impl FpsWidget {
    /// Update the fps calculation.
    ///
    /// This updates the fps once a second, but only if the widget has rendered at least 2 frames
    /// since the last calculation. This avoids noise in the fps calculation when rendering on slow
    /// machines that can't render at least 2 frames per second.
    #[expect(clippy::cast_precision_loss)]
    fn calculate_fps(&mut self) {
        self.frame_count += 1;
        let elapsed = self.last_instant.elapsed();
        if elapsed > Duration::from_secs(1) && self.frame_count > 2 {
            self.fps = Some(self.frame_count as f32 / elapsed.as_secs_f32());
            self.frame_count = 0;
            self.last_instant = Instant::now();
        }
    }
}

/// Widget impl for `ColorsWidget`
///
/// This is implemented on a mutable reference so that we can update the frame count and store a
/// cached version of the colors to render instead of recalculating them every frame.
impl Widget for &mut ColorsWidget {
    /// Render the widget
    fn render(self, area: Rect, buf: &mut Buffer) {
        self.setup_colors(area);
        let colors = &self.colors;
        for (xi, x) in (area.left()..area.right()).enumerate() {
            // animate the colors by shifting the x index by the frame number
            let xi = (xi + self.frame_count) % (area.width as usize);
            for (yi, y) in (area.top()..area.bottom()).enumerate() {
                // render a half block character for each row of pixels with the foreground color
                // set to the color of the pixel and the background color set to the color of the
                // pixel below it
                let fg = colors[yi * 2][xi];
                let bg = colors[yi * 2 + 1][xi];
                buf[Position::new(x, y)].set_char('▀').set_fg(fg).set_bg(bg);
            }
        }
        self.frame_count += 1;
    }
}

impl ColorsWidget {
    /// Setup the colors to render.
    ///
    /// This is called once per frame to setup the colors to render. It caches the colors so that
    /// they don't need to be recalculated every frame.
    #[expect(clippy::cast_precision_loss)]
    fn setup_colors(&mut self, size: Rect) {
        let Rect { width, height, .. } = size;
        // double the height because each screen row has two rows of half block pixels
        let height = height as usize * 2;
        let width = width as usize;
        // only update the colors if the size has changed since the last time we rendered
        if self.colors.len() == height && self.colors[0].len() == width {
            return;
        }
        self.colors = Vec::with_capacity(height);
        for y in 0..height {
            let mut row = Vec::with_capacity(width);
            for x in 0..width {
                let hue = x as f32 * 360.0 / width as f32;
                let value = (height - y) as f32 / height as f32;
                let saturation = Okhsv::max_saturation();
                let color = Okhsv::new(hue, saturation, value);
                let color = Srgb::<f32>::from_color_unclamped(color);
                let color: Srgb<u8> = color.into_format();
                let color = Color::Rgb(color.red, color.green, color.blue);
                row.push(color);
            }
            self.colors.push(row);
        }
    }
}
