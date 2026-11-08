//! A terminal in a pane, for running the `claude` CLI next to the graph (ADR-72).
//!
//! The child runs on a pseudo console (ConPTY on Windows) and alacritty_terminal does the
//! emulation; both come from the one crate. Its event-loop thread reads the PTY and feeds the
//! grid, so the UI thread only locks the grid briefly to copy what's on screen, paints it, and
//! queues keystrokes. Every process the child starts is put in a Windows job object that dies
//! with the pane (or with feedback, however it exits).

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use alacritty_terminal::event::{Event as TermEvent, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::tty;
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};
use gpui_kit::*;

const FONT_SIZE: f32 = 13.0;
const LINE_HEIGHT: f32 = 17.0;
const PAD: f32 = 6.0;
const FG: u32 = 0xd8dae0;
const BG: u32 = 0x111216;

/// What the PTY thread tells the UI.
enum UiEvent {
    /// New output to paint.
    Wake,
    Title(String),
    /// The program copied text (OSC 52).
    Copy(String),
    Exited,
}

#[derive(Clone)]
struct Listener {
    ui: flume::Sender<UiEvent>,
    /// Set once the event loop exists, before it reads anything.
    pty: Arc<OnceLock<EventLoopSender>>,
    size: Arc<Mutex<WindowSize>>,
    /// A wake is queued and not yet handled; output arrives in many small reads.
    woken: Arc<AtomicBool>,
}

impl Listener {
    fn reply(&self, text: String) {
        if let Some(pty) = self.pty.get() {
            let _ = pty.send(Msg::Input(Cow::Owned(text.into_bytes())));
        }
    }
}

impl EventListener for Listener {
    // Runs on the PTY thread with the grid locked: answer from our own state only.
    fn send_event(&self, event: TermEvent) {
        match event {
            TermEvent::Wakeup => {
                if !self.woken.swap(true, Ordering::AcqRel) {
                    let _ = self.ui.send(UiEvent::Wake);
                }
            }
            TermEvent::PtyWrite(text) => self.reply(text),
            // Programs ask for the background colour to choose a light or dark theme.
            TermEvent::ColorRequest(index, format) => self.reply(format(default_color(index))),
            TermEvent::TextAreaSizeRequest(format) => {
                let size = *self.size.lock().unwrap();
                self.reply(format(size));
            }
            TermEvent::Title(title) => {
                let _ = self.ui.send(UiEvent::Title(title));
            }
            TermEvent::ResetTitle => {
                let _ = self.ui.send(UiEvent::Title(String::new()));
            }
            TermEvent::ClipboardStore(_, text) => {
                let _ = self.ui.send(UiEvent::Copy(text));
            }
            TermEvent::ChildExit(_) | TermEvent::Exit => {
                let _ = self.ui.send(UiEvent::Exited);
            }
            _ => {}
        }
    }
}

/// A running child on a PTY. Dropping it ends the child and everything it started.
struct Session {
    term: Arc<FairMutex<Term<Listener>>>,
    pty: EventLoopSender,
    size: Arc<Mutex<WindowSize>>,
    #[cfg_attr(not(test), allow(dead_code))]
    pid: Option<u32>,
    #[cfg(windows)]
    _job: Option<job::Job>,
}

impl Session {
    fn spawn(
        program: &Program,
        size: WindowSize,
        ui: flume::Sender<UiEvent>,
        woken: Arc<AtomicBool>,
    ) -> std::io::Result<Session> {
        let mut env = std::collections::HashMap::new();
        env.insert("TERM".to_string(), "xterm-256color".to_string());
        env.insert("COLORTERM".to_string(), "truecolor".to_string());
        let options = |shell: tty::Shell| tty::Options {
            shell: Some(shell),
            working_directory: Some(program.cwd.clone()),
            drain_on_exit: true,
            env: env.clone(),
            #[cfg(windows)]
            escape_args: true,
        };
        let direct = tty::new(&options(tty::Shell::new(program.command.clone(), program.args.clone())), size, 0);
        // An npm install puts a `claude.cmd` on PATH rather than an exe; cmd finds either.
        #[cfg(windows)]
        let direct = direct.or_else(|_| {
            let mut args = vec!["/d".to_string(), "/c".to_string(), program.command.clone()];
            args.extend(program.args.iter().cloned());
            tty::new(&options(tty::Shell::new("cmd.exe".to_string(), args)), size, 0)
        });
        let pty = direct?;

        #[cfg(windows)]
        let job = match job::Job::adopt(pty.child_watcher().raw_handle()) {
            Ok(job) => Some(job),
            Err(e) => {
                eprintln!("terminal: could not put the child in a job object ({e}); closing the pane still ends it");
                None
            }
        };

        #[cfg(windows)]
        let pid = pty.child_watcher().pid().map(|p| p.get());
        #[cfg(not(windows))]
        let pid = None;
        let size_cell = Arc::new(Mutex::new(size));
        let pty_cell = Arc::new(OnceLock::new());
        let listener = Listener { ui, pty: pty_cell.clone(), size: size_cell.clone(), woken };
        let dims = TermSize::new(size.num_cols as usize, size.num_lines as usize);
        let term = Arc::new(FairMutex::new(Term::new(Config::default(), &dims, listener.clone())));
        let event_loop = EventLoop::new(term.clone(), listener, pty, true, false)?;
        let sender = event_loop.channel();
        let _ = pty_cell.set(sender.clone());
        // The thread ends on Shutdown or when the child exits; it isn't joined.
        drop(event_loop.spawn());
        Ok(Session {
            term,
            pty: sender,
            size: size_cell,
            pid,
            #[cfg(windows)]
            _job: job,
        })
    }

    fn write(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        let _ = self.pty.send(Msg::Input(bytes.into()));
    }

    fn resize(&self, size: WindowSize) {
        *self.size.lock().unwrap() = size;
        self.term.lock().resize(TermSize::new(size.num_cols as usize, size.num_lines as usize));
        let _ = self.pty.send(Msg::Resize(size));
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Ends the PTY thread, which closes the pseudo console; the job (dropped next)
        // terminates the child's whole process tree.
        let _ = self.pty.send(Msg::Shutdown);
    }
}

#[cfg(windows)]
mod job {
    use std::ffi::c_void;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };

    /// A job that kills its processes when closed, including when feedback itself dies.
    pub struct Job(HANDLE);

    // The handle is only used to terminate and close.
    unsafe impl Send for Job {}

    impl Job {
        pub fn adopt(process: *mut c_void) -> windows::core::Result<Job> {
            unsafe {
                let job = Job(CreateJobObjectW(None, windows::core::PCWSTR::null())?);
                let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )?;
                AssignProcessToJobObject(job.0, HANDLE(process))?;
                Ok(job)
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            unsafe {
                let _ = TerminateJobObject(self.0, 1);
                let _ = CloseHandle(self.0);
            }
        }
    }
}

#[derive(Clone)]
pub struct Program {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
}

/// State the paint closures share with the view.
struct Shared {
    session: Option<Session>,
    /// Start the program at the next layout, when the pane's size is known.
    start: bool,
    error: Option<String>,
    exited: bool,
    size: Option<(u16, u16)>,
    focused: bool,
}

pub struct TerminalView {
    program: Program,
    shared: Rc<RefCell<Shared>>,
    focus: FocusHandle,
    font: Font,
    title: String,
    ui_tx: flume::Sender<UiEvent>,
    woken: Arc<AtomicBool>,
    /// Wheel movement not yet a whole line.
    scroll_rest: Rc<Cell<f32>>,
    _intercept: Subscription,
}

impl TerminalView {
    pub fn new(program: Program, cx: &mut Context<Self>) -> Self {
        let (ui_tx, ui_rx) = flume::unbounded();
        cx.spawn(async move |this, cx| {
            while let Ok(first) = ui_rx.recv_async().await {
                let events: Vec<UiEvent> = std::iter::once(first).chain(ui_rx.try_iter()).collect();
                if this.update(cx, |this, cx| this.on_events(events, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        // Keys go to the terminal before keybindings, so Ctrl+S, Ctrl+Z, Esc and the rest
        // reach the program instead of the app while the pane has focus.
        let weak = cx.entity().downgrade();
        let intercept = cx.intercept_keystrokes(move |event, window, cx| {
            let Some(view) = weak.upgrade() else { return };
            if !view.read(cx).focus.is_focused(window) {
                return;
            }
            let keystroke = event.keystroke.clone();
            view.update(cx, |view, cx| view.key(&keystroke, cx));
            cx.stop_propagation();
        });

        let names = cx.text_system().all_font_names();
        let family = ["Cascadia Mono", "Consolas"]
            .into_iter()
            .find(|f| names.iter().any(|n| n == f))
            .unwrap_or("Consolas");

        Self {
            program,
            shared: Rc::new(RefCell::new(Shared {
                session: None,
                start: true,
                error: None,
                exited: false,
                size: None,
                focused: false,
            })),
            focus: cx.focus_handle(),
            font: font(family),
            title: String::new(),
            ui_tx,
            woken: Arc::new(AtomicBool::new(false)),
            scroll_rest: Rc::default(),
            _intercept: intercept,
        }
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    /// The title the program set (OSC 0/2), if any.
    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn exited(&self) -> bool {
        self.shared.borrow().exited
    }

    /// Ends the running program (if any) and starts it again.
    pub fn restart(&mut self, cx: &mut Context<Self>) {
        let mut shared = self.shared.borrow_mut();
        shared.session = None;
        shared.exited = false;
        shared.error = None;
        shared.start = true;
        self.title.clear();
        cx.notify();
    }

    fn on_events(&mut self, events: Vec<UiEvent>, cx: &mut Context<Self>) {
        for event in events {
            match event {
                UiEvent::Wake => self.woken.store(false, Ordering::Release),
                UiEvent::Title(title) => self.title = title,
                UiEvent::Copy(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
                UiEvent::Exited => self.shared.borrow_mut().exited = true,
            }
        }
        cx.notify();
    }

    fn key(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) {
        let shared = self.shared.borrow();
        if shared.exited || shared.error.is_some() {
            let enter = keystroke.key == "enter";
            drop(shared);
            if enter {
                self.restart(cx);
            }
            return;
        }
        let Some(session) = &shared.session else { return };
        let mode = *session.term.lock().mode();
        let m = &keystroke.modifiers;
        let paste = keystroke.key == "v" && m.control && !m.alt;
        let bytes = if paste {
            match cx.read_from_clipboard().and_then(|c| c.text()) {
                Some(text) => Some(paste_bytes(&text, mode.contains(TermMode::BRACKETED_PASTE))),
                // No text (an image, say): pass Ctrl+V on so the program can look itself.
                None => Some(vec![0x16]),
            }
        } else {
            key_bytes(keystroke, mode.contains(TermMode::APP_CURSOR))
        };
        if let Some(bytes) = bytes {
            session.term.lock().scroll_display(Scroll::Bottom);
            session.write(bytes);
            cx.notify();
        }
    }

    fn scroll(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let shared = self.shared.borrow();
        let Some(session) = &shared.session else { return };
        let lines = self.scroll_rest.get() + f32::from(event.delta.pixel_delta(px(LINE_HEIGHT)).y) / LINE_HEIGHT;
        let whole = lines.trunc();
        self.scroll_rest.set(lines - whole);
        let n = whole as i32;
        if n == 0 {
            return;
        }
        let mut term = session.term.lock();
        let mode = *term.mode();
        if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
            // Full-screen programs scroll themselves: send arrow keys.
            let key: &[u8] = match (n > 0, mode.contains(TermMode::APP_CURSOR)) {
                (true, false) => b"\x1b[A",
                (true, true) => b"\x1bOA",
                (false, false) => b"\x1b[B",
                (false, true) => b"\x1bOB",
            };
            drop(term);
            session.write(key.repeat(n.unsigned_abs() as usize));
        } else {
            term.scroll_display(Scroll::Delta(n));
        }
        cx.notify();
    }

    fn message(&self) -> Option<String> {
        let shared = self.shared.borrow();
        if let Some(e) = &shared.error {
            Some(format!("{e}\nPress Enter to try again."))
        } else if shared.exited {
            Some(format!("{} exited. Press Enter to start it again.", self.program.command))
        } else {
            None
        }
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TerminalView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shared = self.shared.clone();
        let focus = self.focus.clone();
        let font = self.font.clone();
        let font_paint = self.font.clone();
        let program = self.program.clone();
        let ui_tx = self.ui_tx.clone();
        let woken = self.woken.clone();
        let message = self.message();
        div()
            .id("terminal")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .bg(rgb(BG))
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    cx.stop_propagation();
                }),
            )
            .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| this.scroll(ev, cx)))
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let cell = cell_size(&font, window);
                        let cols = ((f32::from(bounds.size.width) - 2.0 * PAD) / f32::from(cell.width)).floor().max(2.0) as u16;
                        let rows = ((f32::from(bounds.size.height) - 2.0 * PAD) / LINE_HEIGHT).floor().max(2.0) as u16;
                        let size = WindowSize {
                            num_cols: cols,
                            num_lines: rows,
                            cell_width: f32::from(cell.width).round() as u16,
                            cell_height: LINE_HEIGHT as u16,
                        };
                        let mut guard = shared.borrow_mut();
                        let shared = &mut *guard;
                        let focused = focus.is_focused(window);
                        if shared.start {
                            shared.start = false;
                            match Session::spawn(&program, size, ui_tx.clone(), woken.clone()) {
                                Ok(session) => {
                                    shared.session = Some(session);
                                    shared.size = Some((cols, rows));
                                }
                                Err(e) => shared.error = Some(format!("could not start {}: {e}", program.command)),
                            }
                        }
                        let Some(session) = &shared.session else { return None };
                        if shared.size != Some((cols, rows)) {
                            session.resize(size);
                        }
                        let mode = *session.term.lock().mode();
                        if focused != shared.focused && mode.contains(TermMode::FOCUS_IN_OUT) {
                            session.write(if focused { &b"\x1b[I"[..] } else { &b"\x1b[O"[..] });
                        }
                        let snapshot = snapshot(&session.term.lock(), focused);
                        shared.size = Some((cols, rows));
                        shared.focused = focused;
                        let _ = cx;
                        Some((snapshot, cell.width))
                    },
                    move |bounds, frame, window, cx| {
                        if let Some((snapshot, cell_w)) = frame {
                            paint(&snapshot, &font_paint, cell_w, bounds, window, cx);
                        }
                    },
                )
                .absolute()
                .size_full(),
            )
            .children(message.map(|m| {
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .p_2()
                    .bg(rgb(0x1f2127))
                    .text_xs()
                    .text_color(rgb(0x8a8f9c))
                    .child(m)
            }))
    }
}

fn cell_size(font: &Font, window: &mut Window) -> Size<Pixels> {
    let text = window.text_system();
    let id = text.resolve_font(font);
    let width = text.advance(id, px(FONT_SIZE), 'm').map(|s| s.width).unwrap_or(px(FONT_SIZE * 0.55));
    size(width, px(LINE_HEIGHT))
}

/// One row's worth of painting, copied out under the lock.
struct Row {
    /// Background spans: first column, column count, colour.
    backgrounds: Vec<(usize, usize, Rgb)>,
    runs: Vec<Run>,
}

struct Run {
    col: usize,
    text: String,
    fg: Rgb,
    flags: Flags,
    /// A double-width character, painted on its own.
    wide: bool,
}

struct Snapshot {
    rows: Vec<Row>,
    cursor: Option<(usize, usize, CursorShape, bool, Rgb)>,
}

fn snapshot<T: EventListener>(term: &Term<T>, focused: bool) -> Snapshot {
    let content = term.renderable_content();
    let colors = content.colors;
    let offset = content.display_offset as i32;
    let lines = term.screen_lines();
    let mut rows: Vec<Row> = (0..lines).map(|_| Row { backgrounds: Vec::new(), runs: Vec::new() }).collect();
    let default_bg = resolve(Color::Named(NamedColor::Background), colors);
    let mut cursor_cell = None;
    let cursor = content.cursor;
    let cursor_row = cursor.point.line.0 + offset;
    for indexed in content.display_iter {
        let row = indexed.point.line.0 + offset;
        if row < 0 || row as usize >= lines {
            continue;
        }
        let row_i = row as usize;
        let col = indexed.point.column.0;
        let cell = &indexed.cell;
        if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            continue;
        }
        let mut fg = resolve(cell.fg, colors);
        let mut bg = resolve(cell.bg, colors);
        if cell.flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        if cell.flags.contains(Flags::DIM) {
            fg = mix(fg, bg, 0.4);
        }
        if cell.flags.contains(Flags::HIDDEN) {
            fg = bg;
        }
        let wide = cell.flags.contains(Flags::WIDE_CHAR);
        let span = if wide { 2 } else { 1 };
        if row == cursor_row && col == cursor.point.column.0 {
            cursor_cell = Some((cell.c, fg, bg, wide));
        }
        let r = &mut rows[row_i];
        if bg != default_bg {
            match r.backgrounds.last_mut() {
                Some((start, n, c)) if *c == bg && *start + *n == col => *n += span,
                _ => r.backgrounds.push((col, span, bg)),
            }
        }
        if cell.c == ' ' && cell.zerowidth().is_none() && !cell.flags.intersects(Flags::ALL_UNDERLINES | Flags::STRIKEOUT) {
            continue;
        }
        let style = cell.flags & (Flags::BOLD | Flags::ITALIC | Flags::ALL_UNDERLINES | Flags::STRIKEOUT);
        let joins = !wide
            && matches!(r.runs.last(), Some(run) if !run.wide && run.fg == fg && run.flags == style
                && run.col + run.text.chars().filter(|c| !is_zero_width(*c)).count() == col);
        if !joins {
            r.runs.push(Run { col, text: String::new(), fg, flags: style, wide });
        }
        let run = r.runs.last_mut().unwrap();
        run.text.push(cell.c);
        if let Some(zw) = cell.zerowidth() {
            run.text.extend(zw.iter().filter(|c| is_zero_width(**c)));
        }
    }
    let cursor = (cursor.shape != CursorShape::Hidden && cursor_row >= 0 && (cursor_row as usize) < lines).then(|| {
        let cursor_color = colors[NamedColor::Cursor].unwrap_or(Rgb { r: 0xd8, g: 0xda, b: 0xe0 });
        let wide = cursor_cell.is_some_and(|c| c.3);
        let shape = if focused { cursor.shape } else { CursorShape::HollowBlock };
        (cursor_row as usize, cursor.point.column.0, shape, wide, cursor_color)
    });
    Snapshot { rows, cursor }
}

/// Zero-width characters are appended to a run but take no column of their own.
fn is_zero_width(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200f}' | '\u{fe00}'..='\u{fe0f}' | '\u{0300}'..='\u{036f}' | '\u{20d0}'..='\u{20ff}')
}

fn paint(snapshot: &Snapshot, font: &Font, cell_w: Pixels, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    let origin = bounds.origin + point(px(PAD), px(PAD));
    let at = |row: usize, col: usize| origin + point(cell_w * col as f32, px(LINE_HEIGHT * row as f32));
    let line_h = px(LINE_HEIGHT);
    for (row_i, row) in snapshot.rows.iter().enumerate() {
        for &(col, n, color) in &row.backgrounds {
            window.paint_quad(fill(Bounds::new(at(row_i, col), size(cell_w * n as f32, line_h)), hsla(color)));
        }
    }
    if let Some((row, col, shape, wide, color)) = snapshot.cursor {
        let w = if wide { cell_w * 2.0 } else { cell_w };
        let p = at(row, col);
        match shape {
            CursorShape::Block => window.paint_quad(fill(Bounds::new(p, size(w, line_h)), hsla(color))),
            CursorShape::Underline => {
                window.paint_quad(fill(Bounds::new(p + point(px(0.), line_h - px(2.)), size(w, px(2.))), hsla(color)))
            }
            CursorShape::Beam => window.paint_quad(fill(Bounds::new(p, size(px(2.), line_h)), hsla(color))),
            CursorShape::HollowBlock => window.paint_quad(
                outline(Bounds::new(p, size(w, line_h)), hsla(color), BorderStyle::Solid),
            ),
            CursorShape::Hidden => {}
        }
    }
    for (row_i, row) in snapshot.rows.iter().enumerate() {
        for run in &row.runs {
            let mut fg = run.fg;
            // Text under a block cursor takes the background colour.
            if let Some((r, c, CursorShape::Block, _, _)) = snapshot.cursor {
                if r == row_i && run.col == c && run.text.chars().count() == 1 {
                    fg = Rgb { r: 0x11, g: 0x12, b: 0x16 };
                }
            }
            let mut f = font.clone();
            if run.flags.contains(Flags::BOLD) {
                f.weight = FontWeight::BOLD;
            }
            if run.flags.contains(Flags::ITALIC) {
                f.style = FontStyle::Italic;
            }
            let color = hsla(fg);
            let text_run = TextRun {
                len: run.text.len(),
                font: f,
                color,
                background_color: None,
                underline: run.flags.intersects(Flags::ALL_UNDERLINES).then(|| UnderlineStyle {
                    thickness: px(1.),
                    color: Some(color),
                    wavy: run.flags.contains(Flags::UNDERCURL),
                }),
                strikethrough: run
                    .flags
                    .contains(Flags::STRIKEOUT)
                    .then(|| StrikethroughStyle { thickness: px(1.), color: Some(color) }),
            };
            let width = if run.wide { cell_w * 2.0 } else { cell_w };
            let shaped = window.text_system().shape_line(
                SharedString::from(run.text.clone()),
                px(FONT_SIZE),
                &[text_run],
                Some(width),
            );
            let _ = shaped.paint(at(row_i, run.col), line_h, TextAlign::Left, None, window, cx);
        }
    }
}

fn hsla(c: Rgb) -> Hsla {
    Rgba { r: c.r as f32 / 255.0, g: c.g as f32 / 255.0, b: c.b as f32 / 255.0, a: 1.0 }.into()
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Rgb { r: m(a.r, b.r), g: m(a.g, b.g), b: m(a.b, b.b) }
}

fn hex(c: u32) -> Rgb {
    Rgb { r: (c >> 16) as u8, g: (c >> 8) as u8, b: c as u8 }
}

fn resolve(color: Color, colors: &Colors) -> Rgb {
    match color {
        Color::Spec(rgb) => rgb,
        Color::Named(n) => colors[n].unwrap_or_else(|| default_color(n as usize)),
        Color::Indexed(i) => colors[i as usize].unwrap_or_else(|| default_color(i as usize)),
    }
}

const ANSI: [u32; 16] = [
    0x2a2d35, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xabb2bf,
    0x5c6370, 0xff7b86, 0xb5e890, 0xffd68a, 0x7cc4ff, 0xde9bf0, 0x7fd3dc, 0xffffff,
];

/// The palette (indices as alacritty numbers them: 256 colours, then the named ones).
fn default_color(index: usize) -> Rgb {
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    match index {
        0..=15 => hex(ANSI[index]),
        16..=231 => {
            let i = index - 16;
            Rgb { r: LEVELS[i / 36], g: LEVELS[(i / 6) % 6], b: LEVELS[i % 6] }
        }
        232..=255 => {
            let v = 8 + 10 * (index - 232) as u8;
            Rgb { r: v, g: v, b: v }
        }
        i if i == NamedColor::Foreground as usize || i == NamedColor::Cursor as usize => hex(FG),
        i if i == NamedColor::Background as usize => hex(BG),
        i if i == NamedColor::BrightForeground as usize => hex(0xffffff),
        i if i == NamedColor::DimForeground as usize => mix(hex(FG), hex(BG), 0.4),
        // DimBlack ..= DimWhite
        i if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize).contains(&i) => {
            mix(hex(ANSI[i - NamedColor::DimBlack as usize]), hex(BG), 0.4)
        }
        _ => hex(FG),
    }
}

/// Text from the clipboard as the program should receive it.
fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if bracketed {
        // A paste can't end the bracket early.
        let text = text.replace("\x1b[201~", "");
        format!("\x1b[200~{text}\x1b[201~").into_bytes()
    } else {
        text.into_bytes()
    }
}

/// The bytes a key sends (xterm conventions). `None` for keys that send nothing.
fn key_bytes(keystroke: &Keystroke, app_cursor: bool) -> Option<Vec<u8>> {
    let m = &keystroke.modifiers;
    let key = keystroke.key.as_str();
    // xterm's modifier parameter: 1 + shift + 2·alt + 4·ctrl.
    let param = 1 + m.shift as u8 + 2 * m.alt as u8 + 4 * m.control as u8;
    let csi = |end: char| -> Vec<u8> {
        if param > 1 {
            format!("\x1b[1;{param}{end}").into_bytes()
        } else if app_cursor {
            format!("\x1bO{end}").into_bytes()
        } else {
            format!("\x1b[{end}").into_bytes()
        }
    };
    let tilde = |n: u8| -> Vec<u8> {
        if param > 1 { format!("\x1b[{n};{param}~").into_bytes() } else { format!("\x1b[{n}~").into_bytes() }
    };
    let alt = |bytes: &[u8]| -> Vec<u8> {
        if m.alt { [b"\x1b", bytes].concat() } else { bytes.to_vec() }
    };
    let bytes = match key {
        "shift" | "control" | "alt" | "platform" | "function" | "capslock" => return None,
        "enter" if m.shift => b"\x1b\r".to_vec(),
        "enter" => alt(b"\r"),
        "tab" if m.shift => b"\x1b[Z".to_vec(),
        "tab" => alt(b"\t"),
        "backspace" if m.control => alt(b"\x08"),
        "backspace" => alt(b"\x7f"),
        "escape" => alt(b"\x1b"),
        "space" if m.control => b"\0".to_vec(),
        "space" => alt(b" "),
        "up" => csi('A'),
        "down" => csi('B'),
        "right" => csi('C'),
        "left" => csi('D'),
        "home" => csi('H'),
        "end" => csi('F'),
        "insert" => tilde(2),
        "delete" => tilde(3),
        "pageup" => tilde(5),
        "pagedown" => tilde(6),
        "f1" | "f2" | "f3" | "f4" => {
            let end = (b'P' + key[1..].parse::<u8>().unwrap() - 1) as char;
            if param > 1 { format!("\x1b[1;{param}{end}").into_bytes() } else { format!("\x1bO{end}").into_bytes() }
        }
        "f5" => tilde(15),
        "f6" => tilde(17),
        "f7" => tilde(18),
        "f8" => tilde(19),
        "f9" => tilde(20),
        "f10" => tilde(21),
        "f11" => tilde(23),
        "f12" => tilde(24),
        _ => {
            let typed = keystroke.key_char.as_deref();
            // AltGr arrives as Ctrl+Alt with the character it makes (e.g. @ on German keyboards).
            if m.control && m.alt {
                if let Some(c) = typed.filter(|c| *c != key) {
                    return Some(c.as_bytes().to_vec());
                }
            }
            if m.control {
                let c = key.chars().next()?;
                if key.chars().count() != 1 {
                    return None;
                }
                let ctrl = match c.to_ascii_lowercase() {
                    c @ 'a'..='z' => c as u8 - b'a' + 1,
                    '@' | '2' => 0,
                    '[' | '3' => 0x1b,
                    '\\' | '4' => 0x1c,
                    ']' | '5' => 0x1d,
                    '^' | '6' => 0x1e,
                    '_' | '-' | '7' => 0x1f,
                    '/' => 0x1f,
                    '8' => 0x7f,
                    _ => return None,
                };
                return Some(alt(&[ctrl]));
            }
            let text = typed.map(str::to_string).or_else(|| (key.chars().count() == 1).then(|| key.to_string()))?;
            alt(text.as_bytes())
        }
    };
    Some(bytes)
}

#[cfg(test)]
mod tests {
    // Not a glob: gpui's `test` attribute would shadow the standard one.
    use super::{Program, Session, UiEvent, key_bytes, paste_bytes};
    use alacritty_terminal::event::WindowSize;
    use alacritty_terminal::grid::Dimensions;
    use gpui_kit::{Keystroke, Modifiers};
    use std::sync::Arc;

    fn ks(key: &str, char: Option<&str>, ctrl: bool, alt: bool, shift: bool) -> Keystroke {
        Keystroke {
            modifiers: Modifiers { control: ctrl, alt, shift, ..Default::default() },
            key: key.into(),
            key_char: char.map(Into::into),
        }
    }

    #[test]
    fn keys_encode_like_xterm() {
        let k = |key, ch, c, a, s| key_bytes(&ks(key, ch, c, a, s), false);
        assert_eq!(k("a", Some("a"), false, false, false), Some(b"a".to_vec()));
        assert_eq!(k("a", Some("A"), false, false, true), Some(b"A".to_vec()));
        assert_eq!(k("c", None, true, false, false), Some(vec![3]));
        assert_eq!(k("z", None, true, false, false), Some(vec![26]));
        assert_eq!(k("[", None, true, false, false), Some(vec![0x1b]));
        assert_eq!(k("enter", None, false, false, false), Some(b"\r".to_vec()));
        assert_eq!(k("enter", None, false, false, true), Some(b"\x1b\r".to_vec()));
        assert_eq!(k("tab", None, false, false, true), Some(b"\x1b[Z".to_vec()));
        assert_eq!(k("escape", None, false, false, false), Some(b"\x1b".to_vec()));
        assert_eq!(k("backspace", None, false, false, false), Some(b"\x7f".to_vec()));
        assert_eq!(k("up", None, false, false, false), Some(b"\x1b[A".to_vec()));
        assert_eq!(key_bytes(&ks("up", None, false, false, false), true), Some(b"\x1bOA".to_vec()));
        assert_eq!(k("left", None, true, false, false), Some(b"\x1b[1;5D".to_vec()));
        assert_eq!(k("delete", None, false, false, false), Some(b"\x1b[3~".to_vec()));
        assert_eq!(k("f1", None, false, false, false), Some(b"\x1bOP".to_vec()));
        assert_eq!(k("f5", None, false, false, false), Some(b"\x1b[15~".to_vec()));
        assert_eq!(k("b", Some("b"), false, true, false), Some(b"\x1bb".to_vec()));
        // AltGr+Q on a German layout.
        assert_eq!(k("q", Some("@"), true, true, false), Some(b"@".to_vec()));
        assert_eq!(k("shift", None, false, false, true), None);
        assert_eq!(k("é", Some("é"), false, false, false), Some("é".as_bytes().to_vec()));
    }

    #[test]
    fn paste_is_bracketed_and_uses_cr() {
        assert_eq!(paste_bytes("a\r\nb\nc", false), b"a\rb\rc".to_vec());
        assert_eq!(paste_bytes("x\x1b[201~y", true), b"\x1b[200~xy\x1b[201~".to_vec());
    }

    /// Starts a real child on a PTY, reads its output back through the emulator, and checks
    /// that dropping the session kills the child and what it started.
    #[cfg(windows)]
    #[test]
    fn runs_a_child_on_a_pty_and_kills_it() {
        use std::time::{Duration, Instant};
        let (tx, _rx) = flume::unbounded::<UiEvent>();
        let dir = std::env::temp_dir();
        let program = Program {
            command: "cmd.exe".into(),
            // A grandchild (ping) keeps running until it is killed.
            args: vec!["/d".into(), "/c".into(), "cd & echo hello-from-pty & ping -n 60 127.0.0.1 >nul".into()],
            cwd: dir.clone(),
        };
        let size = WindowSize { num_cols: 100, num_lines: 10, cell_width: 8, cell_height: 17 };
        let session = Session::spawn(&program, size, tx, Arc::default()).expect("spawn");
        let cwd = dir.to_string_lossy().trim_end_matches('\\').to_lowercase();
        let screen = || {
            let term = session.term.lock();
            (0..term.screen_lines())
                .map(|l| {
                    let row = &term.grid()[alacritty_terminal::index::Line(l as i32)];
                    (0..term.columns()).map(|c| row[alacritty_terminal::index::Column(c)].c).collect::<String>() + "\n"
                })
                .collect::<String>()
                .to_lowercase()
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && !(screen().contains("hello-from-pty") && screen().contains(&cwd)) {
            std::thread::sleep(Duration::from_millis(50));
        }
        let text = screen();
        assert!(text.contains("hello-from-pty") && text.contains(&cwd), "cwd {cwd} / greeting not in {text}");

        let pid = session.pid.expect("child pid");
        let running = |pid: u32| {
            let out = std::process::Command::new("tasklist")
                .args(["/FI", &format!("PID eq {pid}"), "/NH"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).contains(&pid.to_string())
        };
        assert!(running(pid));
        drop(session);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && running(pid) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!running(pid), "child {pid} still running after the session was dropped");
    }
}
