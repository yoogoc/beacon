//! A shell in a container, on screen.
//!
//! The bytes coming back from a container are not text. They are a terminal
//! protocol: cursor moves, colours, clears, scroll regions. Rendering them as
//! text produces garbage the moment anything interactive runs, so they go
//! through a real VT parser into a real grid, and the grid is what is drawn.
//!
//! The parser and grid are `alacritty_terminal`, which is the same one Zed and
//! Alacritty use. What is written here is the two ends: bytes in, and
//! keystrokes out.
//!
//! Key encoding is the fiddly half and it is pure: a keystroke and the
//! terminal's current application-cursor mode decide a byte sequence, with no
//! I/O involved. It is therefore all unit tested, which matters because it is
//! the half that cannot be checked by looking at a screenshot.

use crate::shortcuts::platform_key;
use std::{
    cell::{Cell as StdCell, RefCell},
    rc::Rc,
    sync::Arc,
};

use alacritty_terminal::{
    Term,
    event::{Event, EventListener, WindowSize},
    grid::Dimensions,
    index::{Column, Line, Point},
    term::{Config, TermMode, cell::Flags},
    vte::ansi::{Color as VtColor, NamedColor, Processor, Rgb},
};
use beacon_kube::{ClusterSession, Terminal as Session, TerminalEvent};
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Copy, Input, InputEvent, InputState, Paste};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::bridge::drain_entity;
use crate::theme::{BeaconTheme as _, Tone};

/// The grid's starting size. Corrected from the pane's real size on the first
/// layout; a shell that starts at 80x24 and is told the truth a frame later is
/// indistinguishable from one that started right.
const COLUMNS: usize = 100;
const ROWS: usize = 28;

/// How much scrollback the grid keeps.
const HISTORY: usize = 10_000;

mod input;
mod interaction;
mod kubectl_command;
mod render;
use interaction::{Metrics, SearchState};

gpui_kit::actions!(
    beacon_terminal,
    [
        Find,
        ZoomIn,
        ZoomOut,
        ResetZoom,
        HistoryUp,
        HistoryDown,
        HistoryBottom,
        F1,
        SendTab,
        SendBackTab
    ]
);

pub(crate) fn init(cx: &mut App) {
    // Ctrl-V belongs to the remote shell (quoted insert). Use the terminal
    // convention on Windows/Linux, leaving ordinary child inputs alone.
    const CONTEXT: &str = "BeaconTerminal && !Input && !PopupMenu";

    cx.bind_keys([
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-v", Paste, Some(CONTEXT)),
        KeyBinding::new("ctrl-shift-v", Paste, Some(CONTEXT)),
        KeyBinding::new("shift-insert", Paste, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-c", Copy, Some(CONTEXT)),
        KeyBinding::new("ctrl-shift-c", Copy, Some(CONTEXT)),
        KeyBinding::new("ctrl-insert", Copy, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-f", Find, Some(CONTEXT)),
        KeyBinding::new("ctrl-shift-f", Find, Some(CONTEXT)),
        KeyBinding::new("shift-pageup", HistoryUp, Some(CONTEXT)),
        KeyBinding::new("shift-pagedown", HistoryDown, Some(CONTEXT)),
        KeyBinding::new("shift-end", HistoryBottom, Some(CONTEXT)),
        KeyBinding::new("f1", F1, Some(CONTEXT)),
        // Root handles Tab as an action before ordinary key-down listeners.
        // Claim it here so completion reaches the shell instead of moving focus.
        KeyBinding::new("tab", SendTab, Some(CONTEXT)),
        KeyBinding::new("shift-tab", SendBackTab, Some(CONTEXT)),
        KeyBinding::new(platform_key("cmd-=", "ctrl-shift-="), ZoomIn, Some(CONTEXT)),
        KeyBinding::new(platform_key("cmd-+", "ctrl-shift-+"), ZoomIn, Some(CONTEXT)),
        KeyBinding::new(
            platform_key("cmd--", "ctrl-shift--"),
            ZoomOut,
            Some(CONTEXT),
        ),
        KeyBinding::new(
            platform_key("cmd-0", "ctrl-shift-0"),
            ResetZoom,
            Some(CONTEXT),
        ),
    ]);
}

/// What the pane is doing.
enum State {
    Idle,
    Connecting,
    Running,
    Ended,
    Exited(u32),
    Failed(String),
}

/// VT queries (notably DuckDB/readline's cursor-position query) need a reply
/// on stdin. Dropping these events can leave a connected terminal waiting
/// forever before it prints a prompt.
#[derive(Clone, Default)]
struct Replies(Rc<RefCell<Vec<Event>>>);

impl EventListener for Replies {
    fn send_event(&self, event: Event) {
        if matches!(
            event,
            Event::PtyWrite(_) | Event::ColorRequest(..) | Event::TextAreaSizeRequest(_)
        ) {
            self.0.borrow_mut().push(event);
        }
    }
}

pub(crate) const LOCAL_ENABLED: bool = !cfg!(feature = "app-store");

enum Target {
    Pod {
        session: Arc<ClusterSession>,
        pod: String,
        container: Option<String>,
    },
    Local {
        cluster: beacon_kube::ClusterId,
        origin: String,
    },
}

pub struct TerminalView {
    target: Target,
    namespace: String,
    visible: bool,
    term: Term<Replies>,
    replies: Replies,
    parser: Processor,

    /// `None` until a shell is opened. There is no such thing as a terminal
    /// with nothing attached, so it is absent rather than a placeholder.
    shell: Option<Session>,
    state: State,
    /// What to run. Empty means the fallback chain, which is what a container
    /// with only `sh` needs and what one with `bash` prefers. It is here
    /// because neither is always right: a distroless image has neither, a
    /// busybox one has `/bin/ash`, and sometimes the thing worth attaching to
    /// is not a shell at all.
    command: Entity<InputState>,
    interactive_shell: bool,
    launcher_options: bool,
    container_stopped: bool,
    focus: FocusHandle,
    /// The pane size measured during the last prepaint, applied at the start
    /// of the next render.
    ///
    /// Not applied in the prepaint itself: the entity is leased while its own
    /// element tree is being laid out, so an update from there is dropped on
    /// the floor -- silently, which is how the grid stayed at its starting
    /// width while looking like it should have resized.
    measured: Rc<StdCell<Option<(usize, usize)>>>,

    metrics: Metrics,
    grid_bounds: Rc<StdCell<Bounds<Pixels>>>,
    font_zoom: f32,
    composition: input::Composition,
    selecting: bool,
    scrollbar_drag: Option<(f32, usize)>,
    mouse_button: Option<u8>,
    last_mouse: Option<(u8, Point)>,
    wheel_remainder: f32,
    search: SearchState,
    search_input: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
    _output: Option<Task<()>>,
}

/// The size the grid was told to be, so a resize is only sent when it changed.
#[derive(Clone, Copy)]
struct Size {
    columns: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

impl TerminalView {
    pub(crate) fn set_shell(&mut self, command: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.interactive_shell = true;
        self.command
            .update(cx, |input, cx| input.set_value(command, window, cx));
    }
    pub(crate) fn is_active(&self) -> bool {
        matches!(self.state, State::Connecting | State::Running)
    }

    pub fn new(
        session: Arc<ClusterSession>,
        namespace: String,
        pod: String,
        container: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(
            Target::Pod {
                session,
                pod,
                container,
            },
            namespace,
            window,
            cx,
        )
    }

    pub(crate) fn local(
        cluster: beacon_kube::ClusterId,
        namespace: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self::build(
            Target::Local {
                cluster,
                origin: String::new(),
            },
            namespace,
            window,
            cx,
        );
        view.start(window, cx);
        view
    }

    fn build(
        target: Target,
        namespace: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let size = Size {
            columns: COLUMNS,
            rows: ROWS,
        };
        let config = Config {
            scrolling_history: HISTORY,
            ..Default::default()
        };
        let replies = Replies::default();

        let search_input = cx.new(|cx| crate::i18n::input("Find in terminal", window, cx));
        let search_subscription =
            cx.subscribe(&search_input, |view, input, event: &InputEvent, cx| {
                match event {
                    InputEvent::Change => {
                        view.search.query = input.read(cx).value().to_string();
                        view.search.current = None;
                        view.search.matches.clear();
                        view.search.dirty = true;
                    }
                    InputEvent::PressEnter { shift, .. } => view.find(*shift, cx),
                    _ => return,
                }
                cx.notify();
            });
        let focus = cx.focus_handle();
        let mut this = Self {
            target,
            namespace,
            visible: true,
            term: Term::new(config, &size, replies.clone()),
            replies,
            parser: Processor::new(),
            shell: None,
            state: State::Idle,
            command: cx.new(|cx| crate::i18n::input("bash, falling back to sh", window, cx)),
            interactive_shell: false,
            launcher_options: false,
            container_stopped: false,
            focus,
            measured: Rc::new(StdCell::new(None)),
            metrics: Metrics::default(),
            grid_bounds: Rc::new(StdCell::new(Bounds::default())),
            font_zoom: 0.,
            composition: Default::default(),
            selecting: false,
            scrollbar_drag: None,
            mouse_button: None,
            last_mouse: None,
            wheel_remainder: 0.,
            search: Default::default(),
            search_input,
            _subscriptions: vec![search_subscription],
            _output: None,
        };
        this.bind_window(window, cx);
        this.focus.focus(window, cx);
        this
    }

    pub(crate) fn bind_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._subscriptions.truncate(1);
        let focused = cx.on_focus(&self.focus, window, |view, _, _| {
            if view.term.mode().contains(TermMode::FOCUS_IN_OUT)
                && let Some(shell) = &view.shell
            {
                shell.send(b"\x1b[I".to_vec());
            }
        });
        let blurred = cx.on_blur(&self.focus, window, |view, _, cx| {
            view.selecting = false;
            view.scrollbar_drag = None;
            view.composition.clear();
            if view.term.mode().contains(TermMode::FOCUS_IN_OUT)
                && let Some(shell) = &view.shell
            {
                shell.send(b"\x1b[O".to_vec());
            }
            cx.notify();
        });
        self._subscriptions.extend([focused, blurred]);
    }

    pub(crate) fn local_label(&self) -> String {
        let Target::Local { cluster, origin } = &self.target else {
            return String::new();
        };
        format!(
            "{} / {} · {}",
            cluster.context_name(),
            self.namespace,
            origin
        )
    }

    pub(crate) fn namespace(&self) -> &str {
        &self.namespace
    }

    pub(crate) fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible != visible {
            self.visible = visible;
            if visible {
                cx.notify();
            }
        }
    }

    pub(crate) fn stop_local(&mut self, cx: &mut Context<Self>) {
        if matches!(self.target, Target::Local { .. }) && self.is_active() {
            self._output = None;
            self.finish(State::Ended);
            cx.notify();
        }
    }

    /// What to exec: whatever was typed, or the fallback chain.
    ///
    /// `exec` runs one command, so the fallback is done inside the command
    /// rather than by connecting three times and seeing which one survives.
    /// Anything typed is split the way a shell splits a command line --
    /// quoting only, no expansion -- because the argv goes to the container
    /// as it is.
    fn command(&self, cx: &App) -> Vec<String> {
        let typed = self.command.read(cx).value();
        let typed = typed.trim();
        if typed.is_empty() {
            return beacon_kube::terminal::shell_command(None);
        }
        if self.interactive_shell {
            return beacon_kube::terminal::shell_command(Some(typed));
        }

        let split = beacon_kube::exec::split(typed);
        // All quotes and no words. Falling back beats exec-ing nothing.
        match split.is_empty() {
            true => vec!["/bin/sh".to_string()],
            false => split,
        }
    }

    /// Opens a shell, or opens another one over the top of the last.
    ///
    /// Replacing `shell` drops the previous session, which closes its
    /// WebSocket -- so this doubles as "try a different shell", which is the
    /// whole reason the command is editable.
    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.container_stopped || matches!(self.target, Target::Local { .. }) && self.is_active()
        {
            return;
        }
        let size = Size {
            columns: self.term.columns(),
            rows: self.term.screen_lines(),
        };
        self._output = None;
        self.shell = None;
        self.replies.0.borrow_mut().clear();
        self.term = Term::new(
            Config {
                scrolling_history: HISTORY,
                ..Default::default()
            },
            &size,
            self.replies.clone(),
        );
        self.parser = Processor::new();
        self.composition.clear();
        self.selecting = false;
        self.scrollbar_drag = None;
        self.mouse_button = None;
        self.launcher_options = false;
        self.search.dirty = true;
        self.state = State::Connecting;

        match &mut self.target {
            Target::Pod {
                session,
                pod,
                container,
            } => {
                let session = session.clone();
                let pod = pod.clone();
                let container = container.clone();
                let (shell, output) =
                    session.terminal(self.namespace.clone(), pod, container, self.command(cx));
                self.attach(shell, output, cx);
            }
            Target::Local { cluster, origin } => {
                let Some(session) = cx
                    .global::<crate::connections::SharedConnections>()
                    .0
                    .read(cx)
                    .sessions
                    .get(cluster)
                    .cloned()
                    .filter(|_| LOCAL_ENABLED)
                else {
                    self.finish(State::Failed(
                        "Connect to this cluster before opening a local terminal.".into(),
                    ));
                    cx.notify();
                    return;
                };
                let source = crate::sources::store(cx)
                    .read(cx)
                    .labels
                    .get(cluster)
                    .cloned()
                    .unwrap_or_else(|| {
                        if cluster.as_str() == cluster.context_name() {
                            crate::i18n::text("System kubeconfig").to_string()
                        } else {
                            cluster.as_str().to_owned()
                        }
                    });
                let host = url::Url::parse(session.server())
                    .ok()
                    .map(|url| url[url::Position::BeforeHost..url::Position::AfterPort].to_owned())
                    .unwrap_or_default();
                *origin = format!("{source} · {host}");
                let store = crate::settings::store(cx);
                let settings = store.read(cx);
                let (shell, output) = session.local_terminal(
                    settings.preferences.local_terminal.command.clone(),
                    self.namespace.clone(),
                    settings.directory.join("local-terminals"),
                );
                self.attach(shell, output, cx);
            }
        }
        self.focus.focus(window, cx);

        cx.notify();
    }

    fn attach(
        &mut self,
        shell: Session,
        output: impl futures::Stream<Item = TerminalEvent> + 'static,
        cx: &mut Context<Self>,
    ) {
        shell.resize(self.term.columns() as u16, self.term.screen_lines() as u16);
        self.shell = Some(shell);
        self._output = Some(drain_entity(cx, output, |view, event, cx| {
            match event {
                TerminalEvent::Connected => view.state = State::Running,
                TerminalEvent::Output(bytes) => view.feed(&bytes, cx),
                TerminalEvent::Closed => view.finish(State::Ended),
                TerminalEvent::Exited(code) => view.finish(State::Exited(code)),
                TerminalEvent::Failed(error) => view.finish(State::Failed(error)),
            }
            if view.visible {
                cx.notify();
            }
        }));
    }

    /// Keep the transcript available, but stop presenting a live input target.
    fn finish(&mut self, state: State) {
        self.shell = None;
        self.state = state;
        self.composition.clear();
        self.selecting = false;
        self.scrollbar_drag = None;
        self.mouse_button = None;
        self.last_mouse = None;
        self.wheel_remainder = 0.;
    }

    pub(crate) fn debug_container_stopped(&mut self, cx: &mut Context<Self>) {
        self._output = None;
        self.finish(State::Ended);
        self.container_stopped = true;
        self.launcher_options = false;
        cx.notify();
    }

    /// Pushes container output through the VT parser and into the grid.
    pub fn feed(&mut self, bytes: &[u8], cx: &App) {
        self.parser.advance(&mut self.term, bytes);
        self.search.dirty = true;
        for event in self.replies.0.borrow_mut().drain(..) {
            let reply = match event {
                Event::PtyWrite(reply) => reply,
                Event::ColorRequest(index, format) => {
                    let color = self.term.colors()[index].unwrap_or_else(|| {
                        let color = match index {
                            0..16 => palette(index, cx),
                            16..256 => indexed_colour(index as u8),
                            n if n == NamedColor::Background as usize => cx.theme().background,
                            _ => cx.theme().foreground,
                        }
                        .to_rgb();
                        Rgb {
                            r: (color.r * 255.).round() as u8,
                            g: (color.g * 255.).round() as u8,
                            b: (color.b * 255.).round() as u8,
                        }
                    });
                    format(color)
                }
                Event::TextAreaSizeRequest(format) => format(WindowSize {
                    num_cols: self.term.columns() as u16,
                    num_lines: self.term.screen_lines() as u16,
                    cell_width: self.metrics.width.round() as u16,
                    cell_height: self.metrics.height.round() as u16,
                }),
                _ => continue,
            };
            if let Some(shell) = &self.shell {
                shell.send(reply.into_bytes());
            }
        }
    }

    /// Sends a keystroke, if it means anything to a terminal.
    fn key(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) {
        let application_cursors = self
            .term
            .mode()
            .contains(alacritty_terminal::term::TermMode::APP_CURSOR);

        if let Some(bytes) = encode(keystroke, application_cursors) {
            self.send_input(bytes, cx);
        }
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.state, State::Running) {
            return;
        }
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        let bytes = encode_paste(
            &text,
            self.term
                .mode()
                .contains(alacritty_terminal::term::TermMode::BRACKETED_PASTE),
        );
        self.composition.clear();
        self.send_input(bytes, cx);
    }

    /// Tells the grid and the container how big the pane is.
    ///
    /// Returns whether anything changed: this runs on every prepaint, and a
    /// notify per frame would be a repaint loop.
    fn fit(&mut self, columns: usize, rows: usize) -> bool {
        let columns = columns.max(2);
        let rows = rows.max(2);
        if self.term.columns() == columns && self.term.screen_lines() == rows {
            return false;
        }

        tracing::info!(columns, rows, "terminal resized");
        self.term.resize(Size { columns, rows });
        self.search.dirty = true;
        if let Some(shell) = &self.shell {
            shell.resize(columns as u16, rows as u16);
        }
        true
    }

    /// Runs retain their physical columns, even when fallback glyphs are wide.
    fn rows(&self, cx: &App) -> Vec<Vec<Run>> {
        let grid = self.term.grid();
        let offset = grid.display_offset();
        let content = self.term.renderable_content();
        (0..grid.screen_lines())
            .map(|row| {
                let line = Line(row as i32 - offset as i32);
                let mut runs: Vec<Run> = Vec::new();
                for column in 0..grid.columns() {
                    let point = Point::new(line, Column(column));
                    let cell = &grid[point];
                    if cell
                        .flags
                        .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                    {
                        continue;
                    }
                    let inverse = cell.flags.contains(Flags::INVERSE);
                    let (mut fg, mut bg) = if inverse {
                        (colour(cell.bg, cx, true), Some(colour(cell.fg, cx, false)))
                    } else {
                        (
                            colour(cell.fg, cx, false),
                            match cell.bg {
                                VtColor::Named(NamedColor::Background) => None,
                                other => Some(colour(other, cx, true)),
                            },
                        )
                    };
                    if self.search.open {
                        let index = self
                            .search
                            .matches
                            .partition_point(|item| *item.end() < point);
                        if let Some(found) = self
                            .search
                            .matches
                            .get(index)
                            .filter(|item| item.contains(&point))
                        {
                            let _ = found;
                            bg = Some(cx.theme().tone(Tone::Warning).opacity(
                                if self.search.current == Some(index) {
                                    0.4
                                } else {
                                    0.18
                                },
                            ));
                        }
                    }
                    if content.selection.is_some_and(|selection| {
                        selection.contains(point)
                            || (cell.flags.contains(Flags::WIDE_CHAR)
                                && selection.contains(Point::new(line, Column(column + 1))))
                    }) {
                        bg = Some(cx.theme().selection);
                    }
                    let cursor = matches!(self.state, State::Running)
                        && offset == 0
                        && content.cursor.point == point
                        && content.cursor.shape
                            == alacritty_terminal::vte::ansi::CursorShape::Block;
                    if cursor {
                        bg = Some(cx.theme().foreground);
                        fg = cx.theme().background;
                    }
                    let bold = cell.flags.contains(Flags::BOLD);
                    let wide = cell.flags.contains(Flags::WIDE_CHAR);
                    let cells = if wide { 2 } else { 1 };
                    let mut text = cell.c.to_string();
                    if let Some(extra) = cell.zerowidth() {
                        text.extend(extra);
                    }
                    match runs.last_mut() {
                        Some(last)
                            if !wide
                                && !last.wide
                                && last.fg == fg
                                && last.bg == bg
                                && last.bold == bold
                                && last.cursor == cursor =>
                        {
                            last.text.push_str(&text);
                            last.cells += cells;
                        }
                        _ => runs.push(Run {
                            text,
                            fg,
                            bg,
                            bold,
                            cursor,
                            column,
                            cells,
                            wide,
                        }),
                    }
                }
                runs
            })
            .collect()
    }
}

struct Run {
    text: String,
    fg: Hsla,
    bg: Option<Hsla>,
    bold: bool,
    cursor: bool,
    column: usize,
    cells: usize,
    wide: bool,
}

/// Maps a terminal colour onto the theme.
///
/// The sixteen named colours come from the theme so that a terminal in a light
/// window is readable; everything else is the exact colour the program asked
/// for, because a program that emits a 24-bit colour means it.
fn colour(color: VtColor, cx: &App, is_background: bool) -> Hsla {
    match color {
        VtColor::Spec(rgb) => rgb_to_hsla(rgb),
        // The first sixteen indices are the named colours, which come from
        // the theme; everything above is the fixed 256-colour palette.
        VtColor::Indexed(index) if index < 16 => {
            named_colour(named_from_index(index), cx, is_background)
        }
        VtColor::Indexed(index) => indexed_colour(index),
        VtColor::Named(named) => named_colour(named, cx, is_background),
    }
}

/// The sixteen ANSI colours on a dark background, in their standard order:
/// black, red, green, yellow, blue, magenta, cyan, white, then the bright
/// eight. These are One Dark's terminal palette, which is widely used for
/// exactly this and known to be legible.
const DARK_PALETTE: [u32; 16] = [
    0x3f4451, 0xe05561, 0x8cc265, 0xd18f52, 0x4aa5f0, 0xc162de, 0x42b3c2, 0xd7dae0, 0x4f5666,
    0xff616e, 0xa5e075, 0xf0a45d, 0x4dc4ff, 0xde73ff, 0x4cd1e0, 0xe6e6e6,
];

/// The same sixteen on a light background.
///
/// The first eight are One Light. The bright eight are *darker* rather than
/// lighter, which is the opposite of what "bright" means and the only thing
/// that works here: a lighter red on a white background is a red nobody can
/// read. White and bright white become greys for the same reason -- a
/// terminal that is accurate and illegible is worse than one that is legible
/// and says so.
const LIGHT_PALETTE: [u32; 16] = [
    0x383a42, 0xe45649, 0x50a14f, 0xc18401, 0x0184bc, 0xa626a4, 0x0997b3, 0xa0a1a7, 0x696c77,
    0xc62f23, 0x3c7a3b, 0x96670a, 0x01669a, 0x7f1d7e, 0x07748a, 0x6b6d75,
];

/// One of the sixteen, for whichever background the window has.
fn palette(index: usize, cx: &App) -> Hsla {
    let palette = match cx.theme().is_dark() {
        true => DARK_PALETTE,
        false => LIGHT_PALETTE,
    };
    gpui_kit::rgb(palette[index.min(15)]).into()
}

/// Maps the named colours.
///
/// The sixteen come from the palette above rather than from the theme's own
/// tokens. Tokens were the first attempt and they are the wrong shape: the
/// theme has one danger colour, so red and bright red came out identical,
/// and `ls` painting directories in bright blue looked the same as ordinary
/// blue. Sixteen distinct colours is what a program emitting them expects.
///
/// The three that are not colours -- background, foreground, cursor -- do
/// still come from the theme, so the pane matches the window around it.
fn named_colour(named: NamedColor, cx: &App, is_background: bool) -> Hsla {
    let theme = cx.theme();
    let index = match named {
        NamedColor::Background => return theme.background,
        NamedColor::Foreground | NamedColor::BrightForeground => return theme.foreground,
        NamedColor::Cursor => return theme.foreground,
        NamedColor::DimForeground => return theme.muted_foreground,

        // A black background is the one place the palette is wrong to use:
        // on a light window it would paint a black block behind the text.
        NamedColor::Black | NamedColor::BrightBlack if is_background => return theme.muted,

        NamedColor::Black => 0,
        NamedColor::Red | NamedColor::DimRed => 1,
        NamedColor::Green | NamedColor::DimGreen => 2,
        NamedColor::Yellow | NamedColor::DimYellow => 3,
        NamedColor::Blue | NamedColor::DimBlue => 4,
        NamedColor::Magenta | NamedColor::DimMagenta => 5,
        NamedColor::Cyan | NamedColor::DimCyan => 6,
        NamedColor::White | NamedColor::DimWhite => 7,
        NamedColor::BrightBlack => 8,
        NamedColor::BrightRed => 9,
        NamedColor::BrightGreen => 10,
        NamedColor::BrightYellow => 11,
        NamedColor::BrightBlue => 12,
        NamedColor::BrightMagenta => 13,
        NamedColor::BrightCyan => 14,
        NamedColor::BrightWhite => 15,
        _ => return theme.foreground,
    };

    palette(index, cx)
}

/// The first sixteen palette entries, in their standard order.
fn named_from_index(index: u8) -> NamedColor {
    match index {
        0 => NamedColor::Black,
        1 => NamedColor::Red,
        2 => NamedColor::Green,
        3 => NamedColor::Yellow,
        4 => NamedColor::Blue,
        5 => NamedColor::Magenta,
        6 => NamedColor::Cyan,
        7 => NamedColor::White,
        8 => NamedColor::BrightBlack,
        9 => NamedColor::BrightRed,
        10 => NamedColor::BrightGreen,
        11 => NamedColor::BrightYellow,
        12 => NamedColor::BrightBlue,
        13 => NamedColor::BrightMagenta,
        14 => NamedColor::BrightCyan,
        _ => NamedColor::BrightWhite,
    }
}

/// The 256-colour cube and greyscale ramp, by the standard formula.
fn indexed_colour(index: u8) -> Hsla {
    const STEPS: [u8; 6] = [0, 95, 135, 175, 215, 255];

    if (16..232).contains(&index) {
        let index = index - 16;
        return rgb_to_hsla(Rgb {
            r: STEPS[(index / 36) as usize],
            g: STEPS[((index % 36) / 6) as usize],
            b: STEPS[(index % 6) as usize],
        });
    }

    if index >= 232 {
        let level = 8 + (index - 232) * 10;
        return rgb_to_hsla(Rgb {
            r: level,
            g: level,
            b: level,
        });
    }

    // The first sixteen are handled by the named path; this is unreachable in
    // practice and grey is a safe answer if it ever is not.
    rgb_to_hsla(Rgb {
        r: 128,
        g: 128,
        b: 128,
    })
}

fn rgb_to_hsla(rgb: Rgb) -> Hsla {
    gpui_kit::rgb(((rgb.r as u32) << 16) | ((rgb.g as u32) << 8) | rgb.b as u32).into()
}

/// Readline/vim opt in to bracketed paste so embedded newlines are inserted
/// as text. Older programs expect the same CR bytes as pressing Enter.
fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    if text.is_empty() {
        return Vec::new();
    }
    let text = text.replace("\r\n", "\n");
    if bracketed {
        // Clipboard content must not terminate the bracketed paste itself.
        let text = text.replace(['\x1b', '\x03'], "");
        if text.is_empty() {
            return Vec::new();
        }
        format!("\x1b[200~{text}\x1b[201~").into_bytes()
    } else {
        text.replace('\n', "\r").into_bytes()
    }
}

/// Turns a keystroke into the bytes a terminal expects.
///
/// `application_cursors` is the mode a full-screen program switches on, and it
/// changes what the arrow keys send -- `ESC O A` instead of `ESC [ A`. Getting
/// that wrong means arrow keys work in a shell and do nothing in `vim`, which
/// is the classic symptom of a hand-rolled terminal.
pub fn encode(keystroke: &Keystroke, application_cursors: bool) -> Option<Vec<u8>> {
    input::key_bytes(keystroke, application_cursors)
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TerminalView {
    /// The command box and the button that runs it.
    ///
    /// Empty means the fallback chain, so the common case stays one click and
    /// the placeholder says what that click will do.
    fn render_launcher(&self, label: &'static str, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .max_w_full()
            .flex_wrap()
            .justify_center()
            .gap_2()
            .items_center()
            .child(
                div()
                    .w(px(260.))
                    .max_w_full()
                    .child(Input::new(&self.command).small()),
            )
            .child(
                Button::new("start-shell")
                    .primary()
                    .small()
                    .label(crate::i18n::text(label))
                    .on_click(cx.listener(|view, _, window, cx| view.start(window, cx))),
            )
            .child(
                Button::new("copy-shell-command")
                    .small()
                    .outline()
                    .icon(gpui_kit::assets::IconName::Copy)
                    .label(crate::i18n::text("Copy command"))
                    .accessibility_label(crate::i18n::text("Copy kubectl exec command"))
                    .tooltip(crate::i18n::text(if cfg!(windows) {
                        "Copy kubectl exec command for PowerShell 7.3+ without opening a session"
                    } else {
                        "Copy kubectl exec command without opening a session"
                    }))
                    .on_click(
                        cx.listener(|view, _, window, cx| view.copy_kubectl_command(window, cx)),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{DARK_PALETTE, LIGHT_PALETTE, encode, encode_paste, indexed_colour};
    use gpui_kit::Keystroke;

    #[test]
    fn cursor_queries_produce_replies_for_interactive_programs() {
        use super::*;
        let replies = Replies::default();
        let mut term = Term::new(
            Config::default(),
            &Size {
                columns: 100,
                rows: 28,
            },
            replies.clone(),
        );
        let mut parser: Processor = Processor::new();
        // A split network frame must still be decoded as one query.
        parser.advance(&mut term, b"\x1b[2;5H\x1b[");
        parser.advance(&mut term, b"6n");
        assert!(
            matches!(replies.0.borrow().as_slice(), [Event::PtyWrite(reply)] if reply == "\x1b[2;5R")
        );
    }

    #[test]
    fn duckdb_background_color_queries_are_not_discarded() {
        use super::*;
        let replies = Replies::default();
        let mut term = Term::new(
            Config::default(),
            &Size {
                columns: 100,
                rows: 28,
            },
            replies.clone(),
        );
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, b"\x1b]11;?\x07");
        let events = replies.0.borrow();
        let [Event::ColorRequest(index, format)] = events.as_slice() else {
            panic!("no background color reply");
        };
        assert_eq!(*index, NamedColor::Background as usize);
        let reply = format(Rgb {
            r: 255,
            g: 255,
            b: 255,
        });
        assert!(reply.starts_with("\x1b]11;rgb:ffff/ffff/ffff"), "{reply:?}");
    }

    fn press(keystroke: &'static str) -> Option<Vec<u8>> {
        encode(&Keystroke::parse(keystroke).expect("a keystroke"), false)
    }

    fn press_in_app_mode(keystroke: &'static str) -> Option<Vec<u8>> {
        encode(&Keystroke::parse(keystroke).expect("a keystroke"), true)
    }

    #[test]
    fn ordinary_keys_are_their_own_bytes() {
        assert_eq!(press("a"), Some(b"a".to_vec()));
        assert_eq!(press("enter"), Some(b"\r".to_vec()));
        assert_eq!(press("tab"), Some(b"\t".to_vec()));
        assert_eq!(press("space"), Some(b" ".to_vec()));
    }

    #[test]
    fn paste_preserves_unicode_and_normalizes_multiline_input() {
        assert_eq!(
            encode_paste("printf '中文'\r\nnext\n", false),
            "printf '中文'\rnext\r".as_bytes()
        );
        assert_eq!(
            encode_paste("printf '中文'\r\nnext\n", true),
            "\x1b[200~printf '中文'\nnext\n\x1b[201~".as_bytes()
        );
        assert!(encode_paste("", false).is_empty());
        assert!(encode_paste("", true).is_empty());
    }

    #[test]
    fn clipboard_content_cannot_end_bracketed_paste() {
        assert_eq!(
            encode_paste("text\x1b[201~\x03more", true),
            b"\x1b[200~text[201~more\x1b[201~"
        );
    }

    /// A terminal's backspace is DEL, not BS. Sending 0x08 gives you a shell
    /// that moves the cursor left instead of deleting.
    #[test]
    fn backspace_is_del() {
        assert_eq!(press("backspace"), Some(vec![0x7f]));
    }

    /// The thing people press when something is stuck.
    #[test]
    fn control_letters_are_control_codes() {
        assert_eq!(press("ctrl-c"), Some(vec![0x03]));
        assert_eq!(press("ctrl-d"), Some(vec![0x04]));
        assert_eq!(press("ctrl-a"), Some(vec![0x01]));
        assert_eq!(press("ctrl-z"), Some(vec![0x1a]));
    }

    /// Arrows send a different sequence once a full-screen program turns on
    /// application cursor mode. Ignoring that gives arrow keys that work in a
    /// shell and do nothing in `vim`.
    #[test]
    fn arrows_follow_the_cursor_mode() {
        assert_eq!(press("up"), Some(b"\x1b[A".to_vec()));
        assert_eq!(press("down"), Some(b"\x1b[B".to_vec()));
        assert_eq!(press("right"), Some(b"\x1b[C".to_vec()));
        assert_eq!(press("left"), Some(b"\x1b[D".to_vec()));

        assert_eq!(press_in_app_mode("up"), Some(b"\x1bOA".to_vec()));
        assert_eq!(press_in_app_mode("left"), Some(b"\x1bOD".to_vec()));
    }

    #[test]
    fn navigation_keys_send_their_sequences() {
        assert_eq!(press("delete"), Some(b"\x1b[3~".to_vec()));
        assert_eq!(press("pageup"), Some(b"\x1b[5~".to_vec()));
        assert_eq!(press("pagedown"), Some(b"\x1b[6~".to_vec()));
        assert_eq!(press("escape"), Some(vec![0x1b]));
    }

    /// Alt is the meta prefix: `alt-b` is escape then `b`, which is how
    /// readline's word motions are reached.
    #[test]
    fn alt_prefixes_with_escape() {
        assert_eq!(press("alt-b"), Some(vec![0x1b, b'b']));
    }

    /// A modifier on its own is not a keystroke to send.
    #[test]
    fn keys_with_no_terminal_meaning_send_nothing() {
        assert_eq!(press("ctrl-1"), None);
        assert_eq!(press("f13"), None);
        assert_eq!(press("cmd-v"), None);
        assert_eq!(press("cmd-x"), None);
    }

    /// Red and bright red were the same colour when these came from the
    /// theme's tokens, and a terminal with eight colours where a program
    /// sent sixteen is what made this look nothing like a real one.
    #[test]
    fn the_bright_eight_are_not_the_ordinary_eight() {
        for index in 0..8 {
            assert_ne!(DARK_PALETTE[index], DARK_PALETTE[index + 8], "dark {index}");
            assert_ne!(
                LIGHT_PALETTE[index],
                LIGHT_PALETTE[index + 8],
                "light {index}"
            );
        }
    }

    /// On a white background "bright" cannot mean lighter, or it disappears.
    #[test]
    fn the_light_palette_stays_dark_enough_to_read() {
        for (index, colour) in LIGHT_PALETTE.iter().enumerate() {
            let (r, g, b) = (colour >> 16 & 0xff, colour >> 8 & 0xff, colour & 0xff);
            // Rec. 601 luma, the usual quick test for "is this readable on
            // white".
            let luma = (299 * r + 587 * g + 114 * b) / 1000;
            assert!(luma < 180, "{index} is too light to read: {luma}");
        }
    }

    /// The 256-colour cube and the greyscale ramp, at their known anchors.
    #[test]
    fn indexed_colours_follow_the_standard_cube() {
        // 16 is the bottom of the cube: pure black.
        let black = indexed_colour(16);
        assert!(black.l < 0.01, "{black:?}");

        // 231 is the top: pure white.
        let white = indexed_colour(231);
        assert!(white.l > 0.99, "{white:?}");

        // The greyscale ramp runs from near-black to near-white.
        assert!(indexed_colour(232).l < indexed_colour(255).l);
    }
}

#[cfg(all(test, feature = "ui-tests"))]
#[path = "terminal/dialog_tests.rs"]
mod dialog_tests;

#[cfg(all(test, feature = "ui-tests"))]
mod interaction_tests;
