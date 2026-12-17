use gpui::prelude::FluentBuilder as _;
use gpui::*;

use well_gpui::{actions, diagnostics, settings_view, ssh_console, terminal};

use std::path::Path;

use actions::{
    filter_actions_with_bindings, footer_hints_for_context, key_context_for, runtime_binding,
    shortcut_for,
};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use settings_view::{CursorShape, SettingsSection, SettingsView, TerminalSettings};
use ssh_console::{
    detect_primary_lan_ip, discover_arp_neighbors, discover_known_hosts,
    discover_listening_sockets, discover_network_interfaces, resolve_dns_query, run_fast_port_scan,
    run_ping_probe, send_wol_magic_packet, start_http_key_server, ArpNeighborEntry,
    DiscoveredSshKey, KnownHostEntry, ListeningSocket, LocalNetworkInterface, PeerDraft,
    PeerDraftField, PingProbeResult, PortScanResult, PxeServerMode, ServerHubSubtab, SmbShareEntry,
    SshConsoleInputField, SshConsoleSection, SshHostEditorDraft, SshTunnelEntry, SshTunnelKind,
};

use well_shell::ssh::{SshEngine, SshHostConfig, SshTarget};
use well_shell::theia_ssh::TheiaSshProfile;

actions!(
    well,
    [
        OpenSettings,
        OpenCommandPalette,
        SplitHorizontal,
        SplitVertical,
        ClosePane,
        NewTab,
        Quit,
        FocusNextPane,
        OpenSshManager,
        OpenSnippetPicker,
        ToggleLineNumbers,
        ToggleCopilot,
        ToggleInlineEditor,
        ExpandOrNextSnippetPlaceholder,
        ForceExecuteUnsafeCommand
    ]
);

#[allow(dead_code)]
struct KittyImageOverlay {
    id: u32,
    placement_id: u32,
    image: std::sync::Arc<gpui::Image>,
    anchor_line: usize,
    cursor_col: u16,
    width: Option<u32>,
    height: Option<u32>,
    columns: Option<u32>,
    rows: Option<u32>,
}

#[derive(Clone)]
struct KittyImageSource {
    image: std::sync::Arc<gpui::Image>,
    width: Option<u32>,
    height: Option<u32>,
    columns: Option<u32>,
    rows: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PythiaMode {
    CommandSynthesis,
    ImageStudio,
    StderrDiagnosis,
}

#[derive(Clone)]
pub struct PythiaState {
    pub active: bool,
    pub mode: PythiaMode,
    pub query: String,
    pub status: Option<String>,
    pub is_generating: bool,
    pub cancel_token: Option<well_llm::CancellationToken>,
    pub last_command: Option<String>,
    pub last_explanation: Option<String>,
    pub last_confidence: f32,
    pub is_destructive: bool,
    pub provider_used: Option<String>,
    pub image_path: Option<String>,
    pub image_preview: Option<std::sync::Arc<gpui::Image>>,
    pub force_image_regeneration: bool,
    pub provider_override: Option<well_llm::LlmProvider>,
    pub image_history: Vec<well_llm::artifacts::ImageArtifact>,
    pub width: u32,
    pub height: u32,
}

impl Default for PythiaState {
    fn default() -> Self {
        Self {
            active: false,
            mode: PythiaMode::CommandSynthesis,
            query: String::new(),
            status: None,
            is_generating: false,
            cancel_token: None,
            last_command: None,
            last_explanation: None,
            last_confidence: 0.0,
            is_destructive: false,
            provider_used: None,
            image_path: None,
            image_preview: None,
            force_image_regeneration: false,
            provider_override: None,
            image_history: Vec::new(),
            width: 512,
            height: 512,
        }
    }
}

fn shared_metis_history() -> std::sync::Arc<std::sync::RwLock<well_shell::MetisHistory>> {
    use std::sync::OnceLock;
    static SHARED: OnceLock<std::sync::Arc<std::sync::RwLock<well_shell::MetisHistory>>> =
        OnceLock::new();
    SHARED
        .get_or_init(|| {
            let mut history = well_shell::MetisHistory::new();
            history.load_all_shell_histories();
            if let Ok(path) = well_shell::MetisHistory::default_path() {
                let recipes_path = path.with_file_name("recipes.json");
                let _ = history.load_recipes_from_file(&recipes_path);
            }
            std::sync::Arc::new(std::sync::RwLock::new(history))
        })
        .clone()
}

struct TerminalView {
    pty: std::sync::Arc<well_shell::pty::PtySession>,
    focus_handle: FocusHandle,
    settings: Entity<TerminalSettings>,
    last_size: std::rc::Rc<std::cell::Cell<Option<(u16, u16)>>>,
    viewport_bounds: std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    selection_anchor: Option<(u16, u16)>,
    selection_head: Option<(u16, u16)>,
    is_selecting: bool,
    kitty_images: Vec<KittyImageOverlay>,
    kitty_image_sources: std::collections::HashMap<u32, KittyImageSource>,
    mneme_editor: well_editor::MnemeEditor,
    mneme_active: bool,
    cwd: Option<String>,
    astraea: std::sync::Arc<well_prompt::AstraeaStateVector>,
    pub pythia: PythiaState,
    pub ssh_profile: Option<TheiaSshProfile>,
    metis: std::sync::Arc<std::sync::RwLock<well_shell::MetisHistory>>,
    input_buffer: String,
    ghost_suggestion: Option<String>,
    scroll_pixel_accumulator: f32,
    scroll_line_accumulator: f32,
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl TerminalView {
    fn kitty_anchor(&self) -> Result<(usize, u16), String> {
        let mut parser = self.pty.parser.lock().map_err(|e| e.to_string())?;
        let scrollback = parser.screen().scrollback();
        let max_scroll = if parser.screen().alternate_screen() {
            0
        } else {
            let screen = parser.screen_mut();
            screen.set_scrollback(usize::MAX);
            let max = screen.scrollback();
            screen.set_scrollback(scrollback);
            max
        };
        let (cursor_row, cursor_col) = parser.screen().cursor_position();
        let base_line = if parser.screen().alternate_screen() {
            0
        } else {
            max_scroll.saturating_sub(scrollback)
        };
        Ok((base_line + cursor_row as usize, cursor_col))
    }

    fn submit_mneme(&mut self, force: bool, cx: &mut Context<Self>) {
        let text = self.mneme_editor.get_text();
        if text.trim().is_empty() {
            return;
        }
        let warning = self.settings.read(cx).command_warning(&text);
        if force && warning.is_none() {
            self.mneme_editor.insert_text("\n");
            cx.notify();
            return;
        }
        if warning.is_some() && !force {
            return;
        }
        let mut bytes = text.into_bytes();
        if !bytes.ends_with(b"\r") {
            bytes.push(b'\r');
        }
        match self.pty.write_all(&bytes) {
            Ok(()) => {
                let _ = self.mneme_editor.take_execution_payload();
                self.mneme_active = false;
                self.input_buffer.clear();
                self.ghost_suggestion = None;
            }
            Err(e) => {
                eprintln!("[Mneme] Input was not submitted: {e}");
            }
        }
        cx.notify();
    }
    fn from_pty(
        cx: &mut Context<Self>,
        settings: Entity<TerminalSettings>,
        pty: std::sync::Arc<well_shell::pty::PtySession>,
        rx: futures::channel::mpsc::UnboundedReceiver<()>,
        astraea: std::sync::Arc<well_prompt::AstraeaStateVector>,
        cwd: Option<String>,
    ) -> Self {
        cx.observe(&settings, |_, _, cx| cx.notify()).detach();
        let mut rx = rx;

        cx.spawn(|this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let cx = cx.clone();
            async move {
                use futures::StreamExt;
                while rx.next().await.is_some() {
                    cx.update(|cx| {
                        if let Some(view) = this.upgrade() {
                            view.update(cx, |view, cx| {
                                view.update_text();
                                cx.notify();
                            });
                        }
                    })
                    .ok();
                }
            }
        })
        .detach();

        cx.spawn(|this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let cx = cx.clone();
            async move {
                loop {
                    let mut sleep_ms = 500u64;
                    let alive = cx.update(|cx| {
                        if let Some(view) = this.upgrade() {
                            view.update(cx, |view, cx| {
                                let s = view.settings.read(cx);
                                sleep_ms = s.cursor_blink_ms.clamp(200, 1200);
                                if !s.modal_open
                                    && (s.cursor_blink || view.mneme_active || view.pythia.active)
                                {
                                    cx.notify();
                                }
                            });
                            true
                        } else {
                            false
                        }
                    });
                    if !matches!(alive, Ok(true)) {
                        break;
                    }
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(sleep_ms))
                        .await;
                }
            }
        })
        .detach();

        let focus_handle = cx.focus_handle();

        let mut view = Self {
            pty,
            focus_handle,
            settings,
            last_size: std::rc::Rc::new(std::cell::Cell::new(None)),
            viewport_bounds: std::rc::Rc::new(std::cell::Cell::new(None)),
            selection_anchor: None,
            selection_head: None,
            is_selecting: false,
            kitty_images: Vec::new(),
            kitty_image_sources: std::collections::HashMap::new(),
            mneme_editor: well_editor::MnemeEditor::default(),
            mneme_active: false,
            cwd,
            astraea,
            pythia: PythiaState::default(),
            ssh_profile: None,
            metis: shared_metis_history(),
            input_buffer: String::new(),
            ghost_suggestion: None,
            scroll_pixel_accumulator: 0.0,
            scroll_line_accumulator: 0.0,
        };
        view.update_text();
        view
    }

    fn clear_selection(&mut self) {
        self.selection_anchor = None;
        self.selection_head = None;
        self.is_selecting = false;
    }

    fn normalized_selection(&self) -> Option<((u16, u16), (u16, u16))> {
        let a = self.selection_anchor?;
        let b = self.selection_head?;
        if a == b && self.is_selecting {
            return None;
        }
        if a <= b {
            Some((a, b))
        } else {
            Some((b, a))
        }
    }

    fn is_cell_selected(sel: Option<((u16, u16), (u16, u16))>, row: u16, col: u16) -> bool {
        if let Some((start, end)) = sel {
            (row, col) >= start && (row, col) <= end
        } else {
            false
        }
    }

    fn point_to_grid_cell(&self, pos: Point<Pixels>, cx: &App) -> (u16, u16) {
        let (font_family, font_size, show_line_numbers) = {
            let s = self.settings.read(cx);
            (s.font_family.clone(), s.font_size, s.show_line_numbers)
        };
        let (char_width, line_height) = terminal::cell_metrics_for_font(&font_family, font_size);
        let mut parser = self.pty.parser.lock().unwrap();
        let scrollback = parser.screen().scrollback();
        let max_scroll = {
            let screen_mut = parser.screen_mut();
            screen_mut.set_scrollback(usize::MAX);
            let max = screen_mut.scrollback();
            screen_mut.set_scrollback(scrollback);
            max
        };
        let is_alt_screen = parser.screen().alternate_screen();
        let size = parser.screen().size();
        drop(parser);

        let total_lines = if is_alt_screen {
            size.0 as usize
        } else {
            max_scroll + size.0 as usize
        };
        let gutter_digits = total_lines.max(1).to_string().len().max(3);
        let gutter_px = if show_line_numbers {
            (char_width * (gutter_digits + 3) as f32).ceil()
        } else {
            0.0
        };

        let (origin_x, origin_y) = self
            .viewport_bounds
            .get()
            .map(|b| (f32::from(b.origin.x), f32::from(b.origin.y)))
            .unwrap_or((0.0, 0.0));
        let rel_x = (f32::from(pos.x) - origin_x - 8.0 - gutter_px).max(0.0);
        let rel_y = (f32::from(pos.y) - origin_y - 8.0).max(0.0);
        let col = ((rel_x / char_width).floor() as u16).min(size.1.saturating_sub(1));
        let row = ((rel_y / line_height).floor() as u16).min(size.0.saturating_sub(1));
        (row, col)
    }

    fn selected_text(&self) -> Option<String> {
        let (start, end) = self.normalized_selection()?;
        let parser = self.pty.parser.lock().unwrap();
        let screen = parser.screen();
        let size = screen.size();
        if size.0 == 0 || size.1 == 0 {
            return None;
        }
        let mut lines = Vec::new();
        for r in start.0..=end.0.min(size.0.saturating_sub(1)) {
            let c_start = if r == start.0 { start.1 } else { 0 };
            let c_end = if r == end.0 {
                end.1.min(size.1.saturating_sub(1))
            } else {
                size.1.saturating_sub(1)
            };
            if c_start > c_end {
                continue;
            }
            let mut row_str = String::with_capacity((c_end - c_start + 1) as usize);
            for c in c_start..=c_end {
                if let Some(cell) = screen.cell(r, c) {
                    let s = cell.contents();
                    if s.is_empty() {
                        row_str.push(' ');
                    } else {
                        row_str.push_str(s);
                    }
                } else {
                    row_str.push(' ');
                }
            }
            let trimmed = row_str.trim_end_matches(' ').to_string();
            lines.push(trimmed);
        }
        let joined = lines.join("\n");
        if joined.is_empty() {
            None
        } else {
            Some(joined)
        }
    }

    fn is_word_char(ch: char) -> bool {
        ch.is_alphanumeric()
            || matches!(
                ch,
                '_' | '-' | '.' | '/' | '~' | ':' | '@' | '+' | '$' | '%' | '=' | '?' | '&'
            )
    }

    fn select_word_at(&mut self, row: u16, col: u16) {
        let parser = self.pty.parser.lock().unwrap();
        let screen = parser.screen();
        let size = screen.size();
        if row >= size.0 || col >= size.1 {
            return;
        }
        let cell_char = |c: u16| -> char {
            screen
                .cell(row, c)
                .and_then(|cell| cell.contents().chars().next())
                .unwrap_or(' ')
        };
        let target = cell_char(col);
        let target_is_word = Self::is_word_char(target);
        let mut left = col;
        while left > 0 {
            let prev = cell_char(left - 1);
            if Self::is_word_char(prev) == target_is_word && (target_is_word || prev == target) {
                left -= 1;
            } else {
                break;
            }
        }
        let mut right = col;
        while right + 1 < size.1 {
            let next = cell_char(right + 1);
            if Self::is_word_char(next) == target_is_word && (target_is_word || next == target) {
                right += 1;
            } else {
                break;
            }
        }
        drop(parser);
        self.selection_anchor = Some((row, left));
        self.selection_head = Some((row, right));
        self.is_selecting = false;
    }

    fn select_line_at(&mut self, row: u16) {
        let cols = self
            .pty
            .parser
            .lock()
            .map(|p| p.screen().size().1)
            .unwrap_or(80);
        self.selection_anchor = Some((row, 0));
        self.selection_head = Some((row, cols.saturating_sub(1)));
        self.is_selecting = false;
    }

    fn select_all(&mut self) {
        let (rows, cols) = self
            .pty
            .parser
            .lock()
            .map(|p| p.screen().size())
            .unwrap_or((24, 80));
        self.selection_anchor = Some((0, 0));
        self.selection_head = Some((rows.saturating_sub(1), cols.saturating_sub(1)));
        self.is_selecting = false;
    }

    fn with_ssh_profile(mut self, profile: Option<TheiaSshProfile>) -> Self {
        self.ssh_profile = profile;
        self
    }

    #[allow(clippy::arc_with_non_send_sync)]
    fn new(cx: &mut Context<Self>, settings: Entity<TerminalSettings>) -> Self {
        let (tx, rx) = futures::channel::mpsc::unbounded();
        let pty = std::sync::Arc::new(
            well_shell::pty::PtySession::spawn_with_stream(24, 80, None, move |_output| {
                let _ = tx.unbounded_send(());
            })
            .expect("failed to spawn pty"),
        );
        let astraea = std::sync::Arc::new(well_prompt::AstraeaStateVector::in_memory());
        Self::from_pty(cx, settings, pty, rx, astraea, None)
    }

    #[allow(clippy::arc_with_non_send_sync, clippy::type_complexity)]
    pub fn spawn_ssh_pty(
        target: &SshTarget,
    ) -> Result<
        (
            std::sync::Arc<well_shell::pty::PtySession>,
            futures::channel::mpsc::UnboundedReceiver<()>,
            std::sync::Arc<well_prompt::AstraeaStateVector>,
            Option<String>,
        ),
        Box<dyn std::error::Error + Send + Sync>,
    > {
        let (tx, rx) = futures::channel::mpsc::unbounded();
        let ssh_args = target.to_command_args();
        let env_vars = [
            ("SSH_CONNECTION", std::ffi::OsStr::new("1")),
            ("SSH_CLIENT", std::ffi::OsStr::new("1")),
            ("WELL_REMOTE", std::ffi::OsStr::new("1")),
        ];

        let pty = std::sync::Arc::new(well_shell::pty::PtySession::spawn_command_with_environment(
            24,
            80,
            [235, 219, 178], // Theia fg cream
            [29, 32, 33],    // Theia bg obsidian
            "/usr/bin/ssh",
            &ssh_args,
            &env_vars,
            move |_event| {
                let _ = tx.unbounded_send(());
            },
        )?);

        let astraea = std::sync::Arc::new(well_prompt::AstraeaStateVector::in_memory());
        {
            let mut snap = astraea.read_snapshot();
            snap.is_ssh = true;
            snap.git_branch = target.destination.clone();
            astraea.write_snapshot(&snap);
        }

        let cwd = Some(format!("ssh://{}", target.destination));
        Ok((pty, rx, astraea, cwd))
    }

    #[allow(dead_code)]
    fn new_ssh(
        cx: &mut Context<Self>,
        settings: Entity<TerminalSettings>,
        target: &SshTarget,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let (pty, rx, astraea, cwd) = Self::spawn_ssh_pty(target)?;
        Ok(Self::from_pty(cx, settings, pty, rx, astraea, cwd))
    }

    #[allow(clippy::too_many_arguments)]
    fn place_image(
        &mut self,
        bytes: Vec<u8>,
        format: u32,
        width: Option<u32>,
        height: Option<u32>,
        columns: Option<u32>,
        rows: Option<u32>,
        id: u32,
        placement_id: u32,
    ) -> Result<(), String> {
        if bytes.len() > 32 * 1024 * 1024 {
            return Err("Image payload exceeds 32 MiB".into());
        }
        let (image, w, h) = match format {
            100 => {
                let reader = image::ImageReader::new(std::io::Cursor::new(&bytes))
                    .with_guessed_format()
                    .map_err(|e| e.to_string())?;
                let (w, h) = reader.into_dimensions().map_err(|e| e.to_string())?;
                if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 16 * 1024 * 1024 {
                    return Err("Image pixel limit exceeded".into());
                }
                (
                    gpui::Image::from_bytes(terminal::image_format(&bytes)?, bytes),
                    w,
                    h,
                )
            }
            24 | 32 => {
                let w = width.ok_or("Raw Kitty image is missing width")?;
                let h = height.ok_or("Raw Kitty image is missing height")?;
                if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 16 * 1024 * 1024 {
                    return Err("Invalid raw image dimensions".into());
                }
                let decoded = if format == 32 {
                    image::DynamicImage::ImageRgba8(
                        image::RgbaImage::from_raw(w, h, bytes)
                            .ok_or("Invalid RGBA payload length")?,
                    )
                } else {
                    image::DynamicImage::ImageRgb8(
                        image::RgbImage::from_raw(w, h, bytes)
                            .ok_or("Invalid RGB payload length")?,
                    )
                };
                let mut png = std::io::Cursor::new(Vec::new());
                decoded
                    .write_to(&mut png, image::ImageFormat::Png)
                    .map_err(|e| e.to_string())?;
                (
                    gpui::Image::from_bytes(gpui::ImageFormat::Png, png.into_inner()),
                    w,
                    h,
                )
            }
            _ => return Err("Unsupported Kitty image format".into()),
        };
        let image = std::sync::Arc::new(image);
        if id != 0 {
            // Re-transmitting an identified image replaces its stored data
            // and all old placements; `a=p` is the path for adding another
            // placement without retransmitting pixels.
            self.kitty_images.retain(|image| image.id != id);
            while self.kitty_image_sources.len() >= 64
                && !self.kitty_image_sources.contains_key(&id)
            {
                if let Some(old_id) = self.kitty_image_sources.keys().next().copied() {
                    self.kitty_image_sources.remove(&old_id);
                }
            }
            self.kitty_image_sources.insert(
                id,
                KittyImageSource {
                    image: image.clone(),
                    width: Some(w),
                    height: Some(h),
                    columns,
                    rows,
                },
            );
        }
        let cost = u64::from(w) * u64::from(h) * 4;
        while !self.kitty_images.is_empty()
            && (self.kitty_images.len() >= 64
                || self
                    .kitty_images
                    .iter()
                    .map(|i| u64::from(i.width.unwrap_or(0)) * u64::from(i.height.unwrap_or(0)) * 4)
                    .sum::<u64>()
                    + cost
                    > 128 * 1024 * 1024)
        {
            self.kitty_images.remove(0);
        }
        let (anchor_line, cursor_col) = self.kitty_anchor()?;
        self.kitty_images.push(KittyImageOverlay {
            id,
            placement_id,
            image,
            anchor_line,
            cursor_col,
            width: Some(w),
            height: Some(h),
            columns,
            rows,
        });
        Ok(())
    }

    fn place_cached_image(
        &mut self,
        id: u32,
        placement_id: u32,
        columns: Option<u32>,
        rows: Option<u32>,
    ) -> Result<(), String> {
        let source = self
            .kitty_image_sources
            .get(&id)
            .cloned()
            .ok_or_else(|| format!("Kitty image {id} is not available"))?;
        if placement_id != 0 {
            self.kitty_images
                .retain(|image| image.id != id || image.placement_id != placement_id);
        }
        let (anchor_line, cursor_col) = self.kitty_anchor()?;
        self.kitty_images.push(KittyImageOverlay {
            id,
            placement_id,
            image: source.image,
            anchor_line,
            cursor_col,
            width: source.width,
            height: source.height,
            columns: columns.or(source.columns),
            rows: rows.or(source.rows),
        });
        Ok(())
    }

    fn update_text(&mut self) {
        let events: Vec<_> = self
            .pty
            .graphic_events_rx
            .lock()
            .map(|rx| rx.try_iter().take(256).collect())
            .unwrap_or_default();
        for event in events {
            match event {
                well_shell::GraphicEvent::WorkingDirUpdate(path) => {
                    self.cwd = Some(path.clone());
                    self.astraea
                        .write_snapshot(&well_prompt::AstraeaWatcher::scan_path(
                            std::path::Path::new(&path),
                            0,
                            0,
                        ));
                }
                well_shell::GraphicEvent::Hyperlink(_) => {}
                well_shell::GraphicEvent::KittyImage {
                    id,
                    placement_id,
                    format,
                    action,
                    delete_scope,
                    payload_base64,
                    is_complete,
                    width,
                    height,
                    columns,
                    rows,
                } => {
                    if action == 'd' {
                        match delete_scope.unwrap_or('a') {
                            'a' => self.kitty_images.clear(),
                            'A' => {
                                self.kitty_images.clear();
                                self.kitty_image_sources.clear();
                            }
                            'i' | 'I' => {
                                self.kitty_images.retain(|image| {
                                    if id == 0 || image.id != id {
                                        true
                                    } else if placement_id == 0 {
                                        false
                                    } else {
                                        image.placement_id != placement_id
                                    }
                                });
                                if delete_scope == Some('I')
                                    && !self.kitty_images.iter().any(|image| image.id == id)
                                {
                                    self.kitty_image_sources.remove(&id);
                                }
                            }
                            // Unsupported Kitty deletion scopes are ignored
                            // rather than being misinterpreted as "delete all".
                            _ => {}
                        }
                        continue;
                    }
                    if action == 'p' {
                        let _ = self.place_cached_image(id, placement_id, columns, rows);
                        continue;
                    }
                    if !is_complete || payload_base64.len() > 32 * 1024 * 1024 {
                        continue;
                    }
                    if let Ok(bytes) = BASE64.decode(payload_base64) {
                        let _ = self.place_image(
                            bytes,
                            format,
                            width,
                            height,
                            columns,
                            rows,
                            id,
                            placement_id,
                        );
                    }
                }
            }
        }
    }

    pub fn execute_pythia(&mut self, cx: &mut Context<Self>) {
        if self.pythia.is_generating {
            return;
        }
        let trimmed = self.pythia.query.trim().to_string();
        if trimmed.is_empty() {
            self.pythia.status = Some("Please enter a query or prompt first.".to_string());
            cx.notify();
            return;
        }

        self.pythia.is_generating = true;
        self.pythia.status = Some("Pythia synthesizing...".to_string());
        self.pythia.cancel_token = Some(well_llm::new_cancellation_token());
        cx.notify();

        let query = trimmed;
        let mode = self.pythia.mode;
        let cwd = self.cwd.clone().unwrap_or_else(|| ".".to_string());
        let width = self.pythia.width;
        let height = self.pythia.height;
        let cancel_token = self.pythia.cancel_token.clone();

        let provider = self
            .pythia
            .provider_override
            .take()
            .unwrap_or(well_llm::LlmProvider::Gemini);
        let force_regeneration = self.pythia.force_image_regeneration;
        self.pythia.force_image_regeneration = false;
        let prioritize_cache = self.settings.read(cx).metis_offline_cache_priority;
        cx.spawn(move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let cx = cx.clone();
            async move {
                let result = match mode {
                    PythiaMode::CommandSynthesis => {
                        let local_recipe = {
                            let history = shared_metis_history();
                            let guard = history.read().unwrap();
                            if prioritize_cache {
                                guard.search_recipes(&query, 1).into_iter().next()
                            } else {
                                None
                            }
                        };

                        if let Some(recipe) = local_recipe {
                            well_llm::TranslationResult {
                                is_destructive: well_core::ai::detect_destructive_command(
                                    &recipe.command,
                                ),
                                command: recipe.command,
                                explanation: format!(
                                    "Metis Recipe [cluster: {}]",
                                    recipe.cluster_id
                                ),
                                confidence: recipe.confidence,
                                provider_used: "Metis Local Cache".to_string(),
                                fell_back_to_offline: true,
                                generated_image_path: None,
                            }
                        } else {
                            let req = well_llm::TranslationRequest {
                                query: query.clone(),
                                shell: "zsh".to_string(),
                                cwd: cwd.clone(),
                                provider: provider.clone(),
                                gemini_api_key: None,
                                gemini_model: None,
                                ollama_url: None,
                                ollama_model: None,
                                hf_token: None,
                                hf_model: None,
                                image_prompt: None,
                                image_width: None,
                                image_height: None,
                                force_image_regeneration: false,
                                cancellation_token: cancel_token.clone(),
                            };
                            well_llm::PythiaTranslator::translate(&req)
                        }
                    }
                    PythiaMode::ImageStudio => {
                        let req = well_llm::TranslationRequest {
                            query: query.clone(),
                            shell: "zsh".to_string(),
                            cwd: cwd.clone(),
                            provider: provider.clone(),
                            gemini_api_key: None,
                            gemini_model: None,
                            ollama_url: None,
                            ollama_model: None,
                            hf_token: None,
                            hf_model: None,
                            image_prompt: Some(query.clone()),
                            image_width: Some(width),
                            image_height: Some(height),
                            force_image_regeneration: force_regeneration,
                            cancellation_token: cancel_token.clone(),
                        };
                        well_llm::PythiaTranslator::translate(&req)
                    }
                    PythiaMode::StderrDiagnosis => {
                        well_llm::PythiaTranslator::diagnose_with_cancel(
                            &query,
                            1,
                            &query,
                            None,
                            cancel_token.as_ref(),
                        )
                    }
                };

                cx.update(|cx| {
                    if let Some(view) = this.upgrade() {
                        view.update(cx, |view, cx| {
                            view.pythia.is_generating = false;
                            view.pythia.cancel_token = None;
                            if result.provider_used == "Cancelled" {
                                view.pythia.status = Some(result.explanation);
                            } else {
                                view.pythia.last_command = Some(result.command.clone());
                                view.pythia.last_explanation = Some(result.explanation.clone());
                                view.pythia.last_confidence = result.confidence;
                                view.pythia.is_destructive =
                                    well_core::ai::detect_destructive_command(&result.command);
                                view.pythia.provider_used = Some(result.provider_used.clone());

                                if let Some(ref path) = result.generated_image_path {
                                    view.pythia.image_path = Some(path.clone());
                                    if let Ok(bytes) = std::fs::read(path) {
                                        let gpui_img = gpui::Image::from_bytes(
                                            terminal::image_format(&bytes)
                                                .unwrap_or(gpui::ImageFormat::Png),
                                            bytes,
                                        );
                                        view.pythia.image_preview =
                                            Some(std::sync::Arc::new(gpui_img));
                                    }
                                    view.pythia.status = Some(format!(
                                        "✓ Image generated via {}",
                                        result.provider_used
                                    ));
                                    view.refresh_image_history(cx);
                                } else if mode == PythiaMode::ImageStudio {
                                    view.pythia.status = Some(format!(
                                        "Image generation failed: {}",
                                        result.explanation
                                    ));
                                } else {
                                    view.pythia.status = Some(format!(
                                        "✓ {} (confidence {:.0}%)",
                                        result.provider_used,
                                        result.confidence * 100.0
                                    ));
                                }
                            }
                            cx.notify();
                        });
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    fn refresh_image_history(&mut self, cx: &mut Context<Self>) {
        cx.spawn(|this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let cx = cx.clone();
            async move {
                let result = cx
                    .background_executor()
                    .spawn(async {
                        well_llm::artifacts::ImageStore::open_default().and_then(|s| s.list())
                    })
                    .await;
                let _ = this.update(&mut cx.clone(), |this, cx| {
                    match result {
                        Ok(items) => this.pythia.image_history = items,
                        Err(e) => this.pythia.status = Some(e),
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn render_pythia_modal(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = &self.settings.read(cx).theme;
        let font_family = self.settings.read(cx).font_family.clone();
        let mode = self.pythia.mode;
        let is_generating = self.pythia.is_generating;
        let query = self.pythia.query.clone();

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let cursor_visible = (now / 500).is_multiple_of(2);

        let mode_pills = div()
            .flex()
            .flex_row()
            .gap_2()
            .child(
                div()
                    .id("mode-shell")
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .text_xs()
                    .cursor(gpui::CursorStyle::PointingHand)
                    .bg(if mode == PythiaMode::CommandSynthesis {
                        theme.border_active
                    } else {
                        rgb(0x282828)
                    })
                    .border_1()
                    .border_color(if mode == PythiaMode::CommandSynthesis {
                        theme.border_active
                    } else {
                        rgb(0x3c3836)
                    })
                    .text_color(if mode == PythiaMode::CommandSynthesis {
                        theme.bg
                    } else {
                        theme.fg
                    })
                    .font_weight(if mode == PythiaMode::CommandSynthesis {
                        gpui::FontWeight::BOLD
                    } else {
                        gpui::FontWeight::NORMAL
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.pythia.mode = PythiaMode::CommandSynthesis;
                        cx.notify();
                    }))
                    .child("⚡ Command Synthesis"),
            )
            .child(
                div()
                    .id("mode-image")
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .text_xs()
                    .cursor(gpui::CursorStyle::PointingHand)
                    .bg(if mode == PythiaMode::ImageStudio {
                        rgb(0xd3869b)
                    } else {
                        rgb(0x282828)
                    })
                    .border_1()
                    .border_color(if mode == PythiaMode::ImageStudio {
                        rgb(0xd3869b)
                    } else {
                        rgb(0x3c3836)
                    })
                    .text_color(if mode == PythiaMode::ImageStudio {
                        rgb(0x1d2021)
                    } else {
                        theme.fg
                    })
                    .font_weight(if mode == PythiaMode::ImageStudio {
                        gpui::FontWeight::BOLD
                    } else {
                        gpui::FontWeight::NORMAL
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.pythia.mode = PythiaMode::ImageStudio;
                        cx.notify();
                    }))
                    .child("🖼 Image Studio"),
            )
            .child(
                div()
                    .id("mode-diag")
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .text_xs()
                    .cursor(gpui::CursorStyle::PointingHand)
                    .bg(if mode == PythiaMode::StderrDiagnosis {
                        rgb(0xfb4934)
                    } else {
                        rgb(0x282828)
                    })
                    .border_1()
                    .border_color(if mode == PythiaMode::StderrDiagnosis {
                        rgb(0xfb4934)
                    } else {
                        rgb(0x3c3836)
                    })
                    .text_color(if mode == PythiaMode::StderrDiagnosis {
                        rgb(0x1d2021)
                    } else {
                        theme.fg
                    })
                    .font_weight(if mode == PythiaMode::StderrDiagnosis {
                        gpui::FontWeight::BOLD
                    } else {
                        gpui::FontWeight::NORMAL
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.pythia.mode = PythiaMode::StderrDiagnosis;
                        cx.notify();
                    }))
                    .child("🩺 Stderr Diagnosis"),
            );

        let input_box = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .bg(rgb(0x282828))
            .border_1()
            .border_color(theme.border_active)
            .rounded_lg()
            .px_3()
            .py_2()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .font_family(font_family.clone())
                    .text_size(px(14.0))
                    .text_color(theme.fg)
                    .child(if query.is_empty() {
                        let placeholder = match mode {
                            PythiaMode::CommandSynthesis => {
                                "Describe command: e.g. find large log files and compress..."
                            }
                            PythiaMode::ImageStudio => {
                                "Image prompt: e.g. cyberpunk neon workstation raining..."
                            }
                            PythiaMode::StderrDiagnosis => {
                                "Paste error or stderr for instant diagnosis..."
                            }
                        };
                        div().text_color(rgb(0x928374)).child(placeholder)
                    } else {
                        div().text_color(theme.fg).child(query)
                    })
                    .child(div().w(px(2.0)).h(px(16.0)).ml_1().bg(if cursor_visible {
                        theme.border_active
                    } else {
                        gpui::rgba(0x00000000)
                    })),
            )
            .child(
                div()
                    .id("exec-btn")
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .bg(theme.border_active)
                    .text_color(theme.bg)
                    .text_xs()
                    .font_weight(gpui::FontWeight::BOLD)
                    .cursor(gpui::CursorStyle::PointingHand)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.execute_pythia(cx);
                    }))
                    .child(if is_generating {
                        "⏳ Synthesizing..."
                    } else {
                        "↵ Enter"
                    }),
            );

        let mut content = div().flex().flex_col().gap_3();

        if self.pythia.is_destructive {
            content = content.child(
                div()
                    .bg(rgb(0x3c1f1e))
                    .border_1()
                    .border_color(rgb(0xcc241d))
                    .rounded_md()
                    .p_2()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .text_color(rgb(0xfb4934))
                    .text_xs()
                    .font_weight(gpui::FontWeight::BOLD)
                    .child("⚠️ DESTRUCTIVE COMMAND DETECTED: This command can alter or remove system state."),
            );
        }

        content = content.child(input_box);
        if mode == PythiaMode::ImageStudio {
            let mut history = div()
                .id("saved-image-history")
                .flex()
                .flex_col()
                .gap_1()
                .max_h(px(160.0))
                .overflow_y_scroll()
                .child(
                    div()
                        .id("image-history-refresh")
                        .text_xs()
                        .text_color(theme.border_active)
                        .cursor(CursorStyle::PointingHand)
                        .child("Saved images · Refresh history")
                        .on_click(cx.listener(|this, _, _, cx| this.refresh_image_history(cx))),
                );
            for (index, artifact) in self.pythia.image_history.iter().take(50).enumerate() {
                let select = artifact.clone();
                let delete = artifact.path.clone();
                let regenerate = artifact.clone();
                let label = artifact
                    .metadata
                    .as_ref()
                    .map(|m| {
                        let dims = if m.width > 0 && m.height > 0 {
                            format!(" {}x{}", m.width, m.height)
                        } else {
                            String::new()
                        };
                        format!("{}{}", m.prompt.chars().take(60).collect::<String>(), dims)
                    })
                    .unwrap_or_else(|| {
                        artifact
                            .path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into()
                    });
                history=history.child(div().flex().flex_row().justify_between().gap_2().p_2().rounded_md().bg(theme.tab_active_bg)
                    .child(div().id(("image-select",index)).text_xs().cursor(CursorStyle::PointingHand).child(label).on_click(cx.listener(move |this,_,_,cx|{
                        match std::fs::read(&select.path).map_err(|e|e.to_string()).and_then(|bytes|terminal::image_format(&bytes).map(|format|(format,bytes)).map_err(|e|e.to_string())) {
                            Ok((format,bytes))=>{this.pythia.image_path=Some(select.path.to_string_lossy().into());this.pythia.image_preview=Some(std::sync::Arc::new(gpui::Image::from_bytes(format,bytes)));if let Some(m)=&select.metadata{this.pythia.query=m.prompt.clone();this.pythia.width=m.width;this.pythia.height=m.height;}},
                            Err(e)=>this.pythia.status=Some(e),
                        }cx.notify();
                    })))
                    .child(div().id(("image-regenerate",index)).text_xs().text_color(theme.border_active).cursor(CursorStyle::PointingHand).child("Regenerate").on_click(cx.listener(move |this,_,_,cx|{
                        if let Some(m)=&regenerate.metadata {this.pythia.query=m.prompt.clone();this.pythia.width=m.width;this.pythia.height=m.height;this.pythia.provider_override=Some(m.provider.clone());this.pythia.force_image_regeneration=true;this.execute_pythia(cx);}else{this.pythia.status=Some("This older image has no saved prompt; enter one to regenerate".into());cx.notify();}
                    })))
                    .child(div().id(("image-delete",index)).text_xs().text_color(rgb(0xfb4934)).cursor(CursorStyle::PointingHand).child("Delete").on_click(cx.listener(move |this,_,_,cx|{
                        match well_llm::artifacts::ImageStore::open_default().and_then(|s|s.remove(&delete)){Ok(())=>{if this.pythia.image_path.as_deref()==delete.to_str(){this.pythia.image_path=None;this.pythia.image_preview=None;}this.refresh_image_history(cx);},Err(e)=>{this.pythia.status=Some(e);cx.notify();}}
                    }))));
            }
            content = content.child(history);
        }

        if mode == PythiaMode::ImageStudio {
            let presets = div()
                .flex()
                .flex_row()
                .gap_2()
                .items_center()
                .child(div().text_xs().text_color(rgb(0x928374)).child("✨ Presets:"))
                .child(
                    div().id("preset-cyber").px_2().py_1().rounded_md().bg(rgb(0x282828)).border_1().border_color(rgb(0x3c3836)).text_xs().text_color(theme.fg).cursor(gpui::CursorStyle::PointingHand)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.pythia.query = "cyberpunk neon terminal workstation, raining megacity backdrop, holographic billboards, high detail".into();
                            this.execute_pythia(cx);
                        }))
                        .child("🌃 Cyberpunk")
                )
                .child(
                    div().id("preset-synth").px_2().py_1().rounded_md().bg(rgb(0x282828)).border_1().border_color(rgb(0x3c3836)).text_xs().text_color(theme.fg).cursor(gpui::CursorStyle::PointingHand)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.pythia.query = "synthwave wireframe digital grid horizon, giant glowing neon sun, vector mountains, retrowave aesthetic".into();
                            this.execute_pythia(cx);
                        }))
                        .child("🌅 Synthwave")
                )
                .child(
                    div().id("preset-crt").px_2().py_1().rounded_md().bg(rgb(0x282828)).border_1().border_color(rgb(0x3c3836)).text_xs().text_color(theme.fg).cursor(gpui::CursorStyle::PointingHand)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.pythia.query = "retro 80s computer terminal, glowing amber phosphor screen, scanlines, analog cassette deck".into();
                            this.execute_pythia(cx);
                        }))
                        .child("📼 Phosphor CRT")
                )
                .child(
                    div().id("preset-space").px_2().py_1().rounded_md().bg(rgb(0x282828)).border_1().border_color(rgb(0x3c3836)).text_xs().text_color(theme.fg).cursor(gpui::CursorStyle::PointingHand)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.pythia.query = "deep space orbital station orbiting a gas giant, swirling dust nebula, cinematic lighting, stars".into();
                            this.execute_pythia(cx);
                        }))
                        .child("🌌 Deep Space")
                );

            let res_selector = div()
                .flex()
                .flex_row()
                .gap_2()
                .items_center()
                .child(div().text_xs().text_color(rgb(0x928374)).child("📐 Size:"))
                .child(
                    div()
                        .id("size-256")
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .bg(if self.pythia.width == 256 {
                            theme.border_active
                        } else {
                            rgb(0x282828)
                        })
                        .border_1()
                        .border_color(if self.pythia.width == 256 {
                            theme.border_active
                        } else {
                            rgb(0x3c3836)
                        })
                        .text_color(if self.pythia.width == 256 {
                            theme.bg
                        } else {
                            theme.fg
                        })
                        .text_xs()
                        .cursor(gpui::CursorStyle::PointingHand)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.pythia.width = 256;
                            this.pythia.height = 256;
                            cx.notify();
                        }))
                        .child("256x256"),
                )
                .child(
                    div()
                        .id("size-512")
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .bg(if self.pythia.width == 512 {
                            theme.border_active
                        } else {
                            rgb(0x282828)
                        })
                        .border_1()
                        .border_color(if self.pythia.width == 512 {
                            theme.border_active
                        } else {
                            rgb(0x3c3836)
                        })
                        .text_color(if self.pythia.width == 512 {
                            theme.bg
                        } else {
                            theme.fg
                        })
                        .text_xs()
                        .cursor(gpui::CursorStyle::PointingHand)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.pythia.width = 512;
                            this.pythia.height = 512;
                            cx.notify();
                        }))
                        .child("512x512"),
                )
                .child(
                    div()
                        .id("size-1024")
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .bg(if self.pythia.width == 1024 {
                            theme.border_active
                        } else {
                            rgb(0x282828)
                        })
                        .border_1()
                        .border_color(if self.pythia.width == 1024 {
                            theme.border_active
                        } else {
                            rgb(0x3c3836)
                        })
                        .text_color(if self.pythia.width == 1024 {
                            theme.bg
                        } else {
                            theme.fg
                        })
                        .text_xs()
                        .cursor(gpui::CursorStyle::PointingHand)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.pythia.width = 1024;
                            this.pythia.height = 1024;
                            cx.notify();
                        }))
                        .child("1024x1024"),
                );

            content = content.child(
                div()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .items_center()
                    .child(presets)
                    .child(res_selector),
            );

            if let Some(ref img) = self.pythia.image_preview {
                let img_el = gpui::img(img.clone())
                    .w(px(160.0))
                    .h(px(160.0))
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border_active);
                let preview_card = div()
                    .flex()
                    .flex_row()
                    .gap_4()
                    .items_center()
                    .bg(rgb(0x282828))
                    .border_1()
                    .border_color(rgb(0x3c3836))
                    .rounded_lg()
                    .p_3()
                    .child(img_el)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(rgb(0xfe8019))
                                    .child("✨ Generated Image Artifact Ready"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(0xa89984))
                                    .child(self.pythia.image_path.clone().unwrap_or_default()),
                            )
                            .child(
                                div().text_xs().text_color(rgb(0x8ec07c)).child(
                                    self.pythia
                                        .image_history
                                        .iter()
                                        .find(|a| {
                                            a.path
                                                == Path::new(
                                                    self.pythia.image_path.as_deref().unwrap_or(""),
                                                )
                                        })
                                        .and_then(|a| a.metadata.as_ref())
                                        .map(|m| {
                                            format!("{}x{} · {}", m.width, m.height, m.provider)
                                        })
                                        .unwrap_or_default(),
                                ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_2()
                                    .mt_2()
                                    .child(
                                        div()
                                            .id("render-inline-btn")
                                            .px_3()
                                            .py_1()
                                            .rounded_md()
                                            .bg(rgb(0x8ec07c))
                                            .text_color(rgb(0x1d2021))
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if let Some(path) = this.pythia.image_path.clone() {
                                                    match std::fs::read(path)
                                                        .map_err(|e| e.to_string())
                                                        .and_then(|bytes| {
                                                            this.place_image(
                                                                bytes, 100, None, None, None, None,
                                                                0, 0,
                                                            )
                                                        }) {
                                                        Ok(()) => this.pythia.active = false,
                                                        Err(e) => this.pythia.status = Some(e),
                                                    }
                                                    cx.notify();
                                                }
                                            }))
                                            .child("🖼 Render Inline in Terminal"),
                                    )
                                    .child(
                                        div()
                                            .id("reveal-finder-btn")
                                            .px_3()
                                            .py_1()
                                            .rounded_md()
                                            .bg(rgb(0x3c3836))
                                            .border_1()
                                            .border_color(rgb(0x504945))
                                            .text_color(theme.fg)
                                            .text_xs()
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(|this, _, _, _| {
                                                if let Some(path) = &this.pythia.image_path {
                                                    let _ = std::process::Command::new("open")
                                                        .arg("-R")
                                                        .arg(path)
                                                        .spawn();
                                                }
                                            }))
                                            .child("📂 Reveal in Finder"),
                                    )
                                    .child(
                                        div()
                                            .id("copy-image-path-btn")
                                            .px_3()
                                            .py_1()
                                            .rounded_md()
                                            .bg(rgb(0x3c3836))
                                            .border_1()
                                            .border_color(rgb(0x504945))
                                            .text_color(theme.fg)
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if let Some(path) = &this.pythia.image_path {
                                                    cx.write_to_clipboard(
                                                        gpui::ClipboardItem::new_string(
                                                            path.clone(),
                                                        ),
                                                    );
                                                }
                                            }))
                                            .child("📋 Copy Path"),
                                    ),
                            ),
                    );
                content = content.child(preview_card);
            }
        }

        if let Some(ref cmd) = self.pythia.last_command {
            if mode != PythiaMode::ImageStudio {
                let cmd_clone = cmd.clone();
                let cmd_clone2 = cmd.clone();
                let cmd_clone3 = cmd.clone();
                let explanation = self.pythia.last_explanation.clone().unwrap_or_default();
                let result_card = div()
                    .bg(rgb(0x282828))
                    .border_1()
                    .border_color(rgb(0x3c3836))
                    .rounded_lg()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .font_family(font_family.clone())
                            .text_sm()
                            .text_color(rgb(0xfe8019))
                            .p_2()
                            .bg(rgb(0x1d2021))
                            .border_1()
                            .border_color(rgb(0x3c3836))
                            .rounded_md()
                            .child(cmd.clone()),
                    )
                    .child(div().text_xs().text_color(rgb(0xa89984)).child(explanation))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .mt_1()
                            .child(
                                div()
                                    .id("run-cmd-btn")
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .bg(theme.border_active)
                                    .text_color(theme.bg)
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .cursor(gpui::CursorStyle::PointingHand)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if well_core::ai::detect_destructive_command(&cmd_clone) {
                                            this.mneme_editor.set_text(&cmd_clone);
                                            this.mneme_active = true;
                                            this.pythia.active = false;
                                            cx.notify();
                                            return;
                                        }
                                        let mut bytes = cmd_clone.as_bytes().to_vec();
                                        bytes.push(b'\r');
                                        match this.pty.write_all(&bytes) {
                                            Ok(()) => this.pythia.active = false,
                                            Err(e) => {
                                                this.pythia.status =
                                                    Some(format!("Command was not submitted: {e}"))
                                            }
                                        }
                                        cx.notify();
                                    }))
                                    .child("▶ Run in Terminal"),
                            )
                            .child(
                                div()
                                    .id("edit-mneme-btn")
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .bg(rgb(0xd79921))
                                    .text_color(rgb(0x1d2021))
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .cursor(gpui::CursorStyle::PointingHand)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.mneme_editor.set_text(&cmd_clone2);
                                        this.mneme_active = true;
                                        this.pythia.active = false;
                                        cx.notify();
                                    }))
                                    .child("✏ Edit in Mneme"),
                            )
                            .child(
                                div()
                                    .id("copy-cmd-btn")
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .bg(rgb(0x3c3836))
                                    .border_1()
                                    .border_color(rgb(0x504945))
                                    .text_color(theme.fg)
                                    .text_xs()
                                    .cursor(gpui::CursorStyle::PointingHand)
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                            cmd_clone3.clone(),
                                        ));
                                    }))
                                    .child("📋 Copy"),
                            ),
                    );
                content = content.child(result_card);
            }
        }

        // Explicit failure state card for image generation errors.
        if mode == PythiaMode::ImageStudio
            && self.pythia.image_path.is_none()
            && self
                .pythia
                .status
                .as_deref()
                .is_some_and(|s| s.contains("failed"))
        {
            let failure_msg = self.pythia.status.clone().unwrap_or_default();
            let failure_card = div()
                .bg(rgb(0x3c1f1e))
                .border_1()
                .border_color(rgb(0xcc241d))
                .rounded_lg()
                .p_3()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(rgb(0xfb4934))
                        .child("✖ Image Generation Failed"),
                )
                .child(div().text_xs().text_color(rgb(0xa89984)).child(failure_msg))
                .child(
                    div()
                        .id("image-failure-retry")
                        .text_xs()
                        .text_color(rgb(0x8ec07c))
                        .cursor(gpui::CursorStyle::PointingHand)
                        .child("Try again · Select a different provider · Check credentials")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.pythia.status = None;
                            cx.notify();
                        })),
                );
            content = content.child(failure_card);
        }

        let status_text = self
            .pythia
            .status
            .clone()
            .unwrap_or_else(|| "Tab: Switch Mode · Enter: Execute · Esc: Close".to_string());
        let footer = div()
            .flex()
            .flex_row()
            .justify_between()
            .items_center()
            .text_xs()
            .text_color(rgb(0x928374))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .flex_1()
                    .child(status_text),
            )
            .child(div().child("Pythia 2.0 Engine"));

        let modal_card = div()
            .w(relative(0.68))
            .min_w(px(480.0))
            .max_w(px(1080.0))
            .bg(rgb(0x1d2021))
            .border_1()
            .border_color(theme.border_active)
            .rounded_xl()
            .shadow_2xl()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .text_color(theme.border_active)
                                    .text_base()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .child("⚡ PYTHIA AI"),
                            )
                            .child(mode_pills),
                    )
                    .child(
                        div()
                            .id("close-pythia")
                            .text_color(rgb(0x928374))
                            .text_sm()
                            .cursor(gpui::CursorStyle::PointingHand)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pythia.active = false;
                                cx.notify();
                            }))
                            .child("✕"),
                    ),
            )
            .child(content)
            .child(footer);

        div()
            .absolute()
            .inset_0()
            .bg(gpui::rgba(0x00000088))
            .flex()
            .items_start()
            .justify_center()
            .pt_12()
            .child(modal_card)
    }
}

impl Render for TerminalView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_focused = self.focus_handle.is_focused(_window);
        let images_enabled = self.settings.read(cx).kitty_graphics_enabled;
        let (
            theme,
            font_family,
            font_size,
            per_host_ssh_theme,
            cursor_shape,
            cursor_blink,
            cursor_blink_ms,
            cursor_use_accent,
            show_line_numbers,
        ) = {
            let settings = self.settings.read(cx);
            (
                settings.theme.clone(),
                settings.font_family.clone(),
                settings.font_size,
                settings.per_host_ssh_theme,
                settings.cursor_shape,
                settings.cursor_blink,
                settings.cursor_blink_ms,
                settings.cursor_use_accent,
                settings.show_line_numbers,
            )
        };

        let blink_period = cursor_blink_ms.clamp(200, 1200) as u128;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let blink_visible = if !cursor_blink {
            true
        } else {
            (now_ms / blink_period).is_multiple_of(2)
        };
        let cursor_color = if cursor_use_accent {
            theme.border_active
        } else {
            theme.fg
        };

        let mut parser = self.pty.parser.lock().unwrap();
        let scrollback = parser.screen().scrollback();
        let max_scroll = {
            let screen_mut = parser.screen_mut();
            screen_mut.set_scrollback(usize::MAX);
            let max = screen_mut.scrollback();
            screen_mut.set_scrollback(scrollback);
            max
        };
        let is_alt_screen = parser.screen().alternate_screen();
        let size = parser.screen().size();
        let (cursor_row, cursor_col) = parser.screen().cursor_position();
        let show_vt_cursor =
            !parser.screen().hide_cursor() && !self.mneme_active && scrollback == 0;
        let active_ghost = if scrollback == 0 && !self.mneme_active && !self.pythia.active {
            self.ghost_suggestion.as_deref()
        } else {
            None
        };
        let ghost_len = active_ghost.map(|g| g.chars().count() as u16).unwrap_or(0);

        let (char_width, line_height) = terminal::cell_metrics_for_font(&font_family, font_size);
        let pad_x = 8.0f32;
        let pad_y = 8.0f32;

        let base_line = if is_alt_screen {
            0
        } else {
            max_scroll.saturating_sub(scrollback)
        };
        let total_lines = if is_alt_screen {
            size.0 as usize
        } else {
            max_scroll + size.0 as usize
        };
        let gutter_digits = total_lines.max(1).to_string().len().max(3);
        let gutter_chars = if show_line_numbers {
            (gutter_digits + 3) as f32
        } else {
            0.0
        };
        let gutter_px = if show_line_numbers {
            (char_width * gutter_chars).ceil()
        } else {
            0.0
        };

        // Determine the last active/written row in the viewport so line numbers advance live
        // downward as commands execute, and increment upward once scrollback engages.
        let mut last_active_row = cursor_row;
        if !is_alt_screen && scrollback == 0 && max_scroll == 0 {
            for r in (0..size.0).rev() {
                let mut row_has_text = false;
                for c in 0..size.1 {
                    if let Some(cell) = parser.screen().cell(r, c) {
                        if !cell.contents().trim().is_empty() {
                            row_has_text = true;
                            break;
                        }
                    }
                }
                if row_has_text {
                    last_active_row = last_active_row.max(r);
                    break;
                }
            }
        } else {
            last_active_row = size.0.saturating_sub(1);
        }

        let cell_w = px(char_width);
        let cell_h = px(line_height);
        let active_selection = self.normalized_selection();

        let mut row_elements = Vec::with_capacity(size.0 as usize);
        for row in 0..size.0 {
            let mut col_elements = Vec::with_capacity(size.1 as usize + 1);
            if show_line_numbers {
                let line_no = base_line + row as usize + 1;
                let is_current_line = show_vt_cursor && row == cursor_row;
                let is_written_line =
                    is_alt_screen || scrollback > 0 || max_scroll > 0 || row <= last_active_row;
                let gutter_color = if is_current_line {
                    if is_focused {
                        theme.border_active
                    } else {
                        theme.fg
                    }
                } else if is_written_line {
                    theme.border_inactive
                } else {
                    gpui::rgba(0x64748b44)
                };
                let label = if is_written_line {
                    format!("{:>width$} │ ", line_no, width = gutter_digits)
                } else {
                    format!("{:>width$} │ ", "·", width = gutter_digits)
                };
                col_elements.push(
                    div()
                        .w(px(gutter_px))
                        .h(cell_h)
                        .line_height(cell_h)
                        .flex_shrink_0()
                        .overflow_hidden()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_end()
                        .pr_1()
                        .text_color(gutter_color)
                        .font_weight(if is_current_line {
                            gpui::FontWeight::BOLD
                        } else {
                            gpui::FontWeight::NORMAL
                        })
                        .child(label),
                );
            }
            for col in 0..size.1 {
                let is_cursor_cell = show_vt_cursor && row == cursor_row && col == cursor_col;
                let is_ghost_hint_cell = show_vt_cursor
                    && row == cursor_row
                    && ghost_len > 0
                    && col == cursor_col.saturating_add(ghost_len).saturating_add(1);

                if is_ghost_hint_cell {
                    col_elements.push(
                        div()
                            .h(cell_h)
                            .line_height(cell_h)
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .px_1p5()
                            .py_0()
                            .ml_1()
                            .rounded_sm()
                            .bg(gpui::rgba(0x1e293bee))
                            .border_1()
                            .border_color(gpui::rgba(0x38bdf866))
                            .text_color(gpui::rgba(0x38bdf8ee))
                            .text_xs()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child("⇥ Tab / Alt+→"),
                    );
                    continue;
                }

                if let Some(cell) = parser.screen().cell(row, col) {
                    let raw = cell.contents();
                    let mut text = if raw.is_empty() {
                        " ".to_string()
                    } else {
                        raw.to_string()
                    };
                    let fg_rgb = terminal::convert_color(cell.fgcolor(), theme.fg, &theme);
                    let bg_rgb = terminal::convert_color(cell.bgcolor(), rgba(0x00000000), &theme);
                    let mut fg = fg_rgb;
                    let mut bg = bg_rgb;

                    let mut is_ghost_char = false;
                    if show_vt_cursor
                        && row == cursor_row
                        && col > cursor_col
                        && raw.trim().is_empty()
                    {
                        if let Some(ghost) = active_ghost {
                            let ghost_char_idx = (col - cursor_col - 1) as usize;
                            if let Some(ghost_char) = ghost.chars().nth(ghost_char_idx) {
                                text = ghost_char.to_string();
                                fg = gpui::rgba(0x38bdf888);
                                is_ghost_char = true;
                            }
                        }
                    }

                    if cell.inverse() {
                        std::mem::swap(&mut fg, &mut bg);
                    }

                    let is_selected = Self::is_cell_selected(active_selection, row, col);
                    if is_selected {
                        bg = gpui::rgba(0x38bdf859);
                        fg = rgb(0xffffff);
                    } else if is_cursor_cell
                        && is_focused
                        && blink_visible
                        && cursor_shape == CursorShape::Block
                    {
                        if text == " " {
                            if let Some(ghost) = active_ghost {
                                if let Some(first_ch) = ghost.chars().next() {
                                    text = first_ch.to_string();
                                }
                            }
                        }
                        bg = cursor_color;
                        fg = theme.bg;
                    }

                    let mut el = div()
                        .w(cell_w)
                        .h(cell_h)
                        .line_height(cell_h)
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(bg)
                        .text_color(fg)
                        .child(text);

                    if is_ghost_char {
                        el = el.italic();
                    }

                    if is_cursor_cell {
                        if !is_focused {
                            el = el.border_1().border_color(cursor_color);
                        } else if blink_visible {
                            match cursor_shape {
                                CursorShape::Block => {}
                                CursorShape::Beam => {
                                    el = el.border_l_2().border_color(cursor_color);
                                }
                                CursorShape::Underline => {
                                    el = el.border_b_2().border_color(cursor_color);
                                }
                            }
                        }
                    }

                    if cell.bold() {
                        el = el.font_weight(gpui::FontWeight::BOLD);
                    }
                    if cell.italic() {
                        el = el.italic();
                    }
                    if cell.underline() {
                        el = el.underline();
                    }

                    col_elements.push(el);
                } else {
                    let is_selected = Self::is_cell_selected(active_selection, row, col);
                    col_elements.push(
                        div()
                            .w(cell_w)
                            .h(cell_h)
                            .line_height(cell_h)
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(if is_selected {
                                gpui::rgba(0x38bdf859)
                            } else {
                                rgba(0x00000000)
                            })
                            .text_color(rgba(0xffffffff))
                            .child(" "),
                    );
                }
            }
            let is_active_cursor_row = show_vt_cursor && row == cursor_row;
            row_elements.push(
                div()
                    .h(cell_h)
                    .line_height(cell_h)
                    .w_full()
                    .flex_shrink_0()
                    .overflow_hidden()
                    .flex()
                    .flex_row()
                    .items_center()
                    .bg(if is_active_cursor_row {
                        gpui::rgba(0x38bdf80c)
                    } else {
                        gpui::rgba(0x00000000)
                    })
                    .children(col_elements),
            );
        }

        drop(parser);

        let (pane_bg, pane_border) = if let Some(prof) = &self.ssh_profile {
            if per_host_ssh_theme {
                let (border_hex, bg_hex, _) = prof.tier.prism_palette();
                (
                    rgb(bg_hex),
                    if is_focused {
                        rgb(border_hex)
                    } else {
                        theme.border_inactive
                    },
                )
            } else {
                (
                    theme.bg,
                    if is_focused {
                        theme.border_active
                    } else {
                        theme.border_inactive
                    },
                )
            }
        } else {
            (
                theme.bg,
                if is_focused {
                    theme.border_active
                } else {
                    theme.border_inactive
                },
            )
        };

        let mut container =
            div()
                .key_context("TerminalPty")
                .relative()
                .bg(pane_bg)
                .border_2()
                .rounded_xl()
                .overflow_hidden()
                .shadow_sm()
                .border_color(pane_border)
                .size_full()
                .font_family(font_family.clone())
                .text_size(px(font_size))
                .line_height(cell_h)
                .cursor(gpui::CursorStyle::IBeam)
                .track_focus(&self.focus_handle)
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                        if this.settings.read(cx).modal_open || this.pythia.active {
                            return;
                        }
                        window.focus(&this.focus_handle);
                        let (row, col) = this.point_to_grid_cell(event.position, cx);
                        if event.click_count >= 3 {
                            this.select_line_at(row);
                            if let Some(text) = this.selected_text() {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                            }
                        } else if event.click_count == 2 {
                            this.select_word_at(row, col);
                            if let Some(text) = this.selected_text() {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                            }
                        } else if event.modifiers.shift && this.selection_anchor.is_some() {
                            this.selection_head = Some((row, col));
                            this.is_selecting = true;
                        } else {
                            this.selection_anchor = Some((row, col));
                            this.selection_head = Some((row, col));
                            this.is_selecting = true;
                        }
                        cx.notify();
                    }),
                )
                .on_mouse_move(
                    cx.listener(|this, event: &gpui::MouseMoveEvent, _window, cx| {
                        if !this.is_selecting {
                            return;
                        }
                        if event.pressed_button != Some(gpui::MouseButton::Left) {
                            this.is_selecting = false;
                            return;
                        }
                        let (row, col) = this.point_to_grid_cell(event.position, cx);
                        if this.selection_head != Some((row, col)) {
                            this.selection_head = Some((row, col));
                            cx.notify();
                        }
                    }),
                )
                .on_mouse_up(
                    gpui::MouseButton::Left,
                    cx.listener(|this, event: &gpui::MouseUpEvent, _window, cx| {
                        if this.is_selecting {
                            let (row, col) = this.point_to_grid_cell(event.position, cx);
                            this.selection_head = Some((row, col));
                            this.is_selecting = false;
                            if this.selection_anchor == this.selection_head {
                                this.clear_selection();
                            } else if let Some(text) = this.selected_text() {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                            }
                            cx.notify();
                        }
                    }),
                )
                .on_mouse_down(
                    gpui::MouseButton::Right,
                    cx.listener(|this, _event: &gpui::MouseDownEvent, window, cx| {
                        if this.settings.read(cx).modal_open || this.pythia.active {
                            return;
                        }
                        window.focus(&this.focus_handle);
                        if let Some(text) = this.selected_text() {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                            this.clear_selection();
                            cx.notify();
                        } else if let Some(item) = cx.read_from_clipboard() {
                            if let Some(text) = item.text() {
                                let mut writer = this.pty.writer.lock().unwrap();
                                use std::io::Write;
                                let _ = writer.write_all(text.as_bytes());
                                this.input_buffer.push_str(&text);
                                cx.notify();
                            }
                        }
                    }),
                )
                .on_scroll_wheel(cx.listener(
                    |this, event: &gpui::ScrollWheelEvent, _window, cx| {
                        if this.settings.read(cx).modal_open {
                            return;
                        }
                        let (font_family, font_size) = {
                            let s = this.settings.read(cx);
                            (s.font_family.clone(), s.font_size)
                        };
                        let (_, line_height) =
                            terminal::cell_metrics_for_font(&font_family, font_size);
                        let line_height = line_height.max(12.0);

                        let lines = match event.delta {
                            gpui::ScrollDelta::Lines(p) => {
                                this.scroll_line_accumulator += p.y * 3.0;
                                if this.scroll_line_accumulator.abs() >= 1.0 {
                                    let c = this.scroll_line_accumulator as i32;
                                    this.scroll_line_accumulator -= c as f32;
                                    c
                                } else if p.y != 0.0 {
                                    let c = if p.y > 0.0 { 1 } else { -1 };
                                    this.scroll_line_accumulator = 0.0;
                                    c
                                } else {
                                    0
                                }
                            }
                            gpui::ScrollDelta::Pixels(p) => {
                                let py = f32::from(p.y);
                                this.scroll_pixel_accumulator += py;
                                let step = (line_height / 2.0).clamp(6.0, 18.0);
                                let mut count = (this.scroll_pixel_accumulator / step) as i32;
                                if count != 0 {
                                    this.scroll_pixel_accumulator -= count as f32 * step;
                                } else if py.abs() >= 1.0
                                    && this.scroll_pixel_accumulator.abs() >= (step * 0.5)
                                {
                                    count = if this.scroll_pixel_accumulator > 0.0 {
                                        1
                                    } else {
                                        -1
                                    };
                                    this.scroll_pixel_accumulator = 0.0;
                                }
                                count
                            }
                        };

                        if lines != 0 {
                            let mut parser = this.pty.parser.lock().unwrap();
                            let mouse_mode = parser.screen().mouse_protocol_mode();
                            let mouse_encoding = parser.screen().mouse_protocol_encoding();
                            let is_alt_screen = parser.screen().alternate_screen();

                            if mouse_mode != vt100::MouseProtocolMode::None {
                                let btn = if lines > 0 { 64 } else { 65 };
                                let count = lines.abs();
                                let mut bytes = Vec::new();
                                let col = 1u16;
                                let row = 1u16;
                                for _ in 0..count {
                                    match mouse_encoding {
                                        vt100::MouseProtocolEncoding::Sgr => {
                                            let seq = format!("\x1b[<{};{};{}M", btn, col, row);
                                            bytes.extend_from_slice(seq.as_bytes());
                                        }
                                        vt100::MouseProtocolEncoding::Default
                                        | vt100::MouseProtocolEncoding::Utf8 => {
                                            let b = 32u8.saturating_add(btn);
                                            let c = 32u8.saturating_add(col.min(223) as u8);
                                            let r = 32u8.saturating_add(row.min(223) as u8);
                                            bytes.extend_from_slice(&[0x1b, b'[', b'M', b, c, r]);
                                        }
                                    }
                                }
                                drop(parser);
                                let mut writer = this.pty.writer.lock().unwrap();
                                use std::io::Write;
                                let _ = writer.write_all(&bytes);
                            } else if is_alt_screen {
                                let count = lines.abs();
                                let seq = if lines > 0 { b"\x1b[A" } else { b"\x1b[B" };
                                let mut bytes = Vec::with_capacity(count as usize * seq.len());
                                for _ in 0..count {
                                    bytes.extend_from_slice(seq);
                                }
                                drop(parser);
                                let mut writer = this.pty.writer.lock().unwrap();
                                use std::io::Write;
                                let _ = writer.write_all(&bytes);
                            } else {
                                let cur = parser.screen().scrollback();
                                if lines > 0 {
                                    parser
                                        .screen_mut()
                                        .set_scrollback(cur.saturating_add(lines as usize));
                                } else {
                                    parser
                                        .screen_mut()
                                        .set_scrollback(cur.saturating_sub((-lines) as usize));
                                }
                            }
                            cx.notify();
                        }
                    },
                ))
                .on_key_down(
                    cx.listener(move |this, event: &gpui::KeyDownEvent, window, cx| {
                        if this.settings.read(cx).modal_open {
                            return;
                        }
                        let capslock_on = window.capslock().on;
                        if this.pythia.active {
                            let key = event.keystroke.key.as_str();
                            match key {
                                "escape" => {
                                    if this.pythia.is_generating {
                                        if let Some(token) = &this.pythia.cancel_token {
                                            token.store(true, std::sync::atomic::Ordering::Relaxed);
                                            this.pythia.status =
                                                Some("Cancelling Pythia request...".to_string());
                                        }
                                    } else {
                                        this.pythia.active = false;
                                    }
                                }
                                "tab" => {
                                    this.pythia.mode = match this.pythia.mode {
                                        PythiaMode::CommandSynthesis => PythiaMode::ImageStudio,
                                        PythiaMode::ImageStudio => PythiaMode::StderrDiagnosis,
                                        PythiaMode::StderrDiagnosis => PythiaMode::CommandSynthesis,
                                    };
                                }
                                "backspace" => {
                                    this.pythia.query.pop();
                                }
                                "enter" => {
                                    this.execute_pythia(cx);
                                }
                                _ => {
                                    if let Some(c) =
                                        settings_view::extract_printable_char_with_capslock(
                                            &event.keystroke,
                                            capslock_on,
                                        )
                                    {
                                        this.pythia.query.push_str(&c);
                                    }
                                }
                            }
                            cx.notify();
                            return;
                        }

                        if event.keystroke.key == "escape" && this.mneme_active {
                            this.mneme_active = false;
                            cx.notify();
                            return;
                        }
                        if this.mneme_active {
                            let key = event.keystroke.key.as_str();
                            match key {
                                "tab" => {
                                    let snippets = this.settings.read(cx).snippets.clone();
                                    let is_ssh = this.ssh_profile.is_some();
                                    let _ = this
                                        .mneme_editor
                                        .expand_or_advance_snippet(&snippets, is_ssh);
                                    cx.stop_propagation();
                                }
                                "up" => this.mneme_editor.move_cursor_up(),
                                "down" => this.mneme_editor.move_cursor_down(),
                                "left" => {
                                    if event.keystroke.modifiers.alt {
                                        this.mneme_editor.move_word_left();
                                    } else {
                                        this.mneme_editor.move_cursor_left();
                                    }
                                }
                                "right" => {
                                    if event.keystroke.modifiers.alt {
                                        this.mneme_editor.move_word_right();
                                    } else {
                                        this.mneme_editor.move_cursor_right();
                                    }
                                }
                                "backspace" => this.mneme_editor.backspace(),
                                "delete" => this.mneme_editor.delete_next_char(),
                                "enter" => this.submit_mneme(event.keystroke.modifiers.shift, cx),
                                _ => {
                                    if let Some(c) =
                                        settings_view::extract_printable_char_with_capslock(
                                            &event.keystroke,
                                            capslock_on,
                                        )
                                    {
                                        this.mneme_editor.insert_text(&c);
                                    }
                                }
                            }
                            cx.notify();
                            return;
                        }

                        // Keyboard scrollback navigation
                        let key_str = event.keystroke.key.as_str();
                        let is_alt = event.keystroke.modifiers.alt;
                        let is_ctrl = event.keystroke.modifiers.control;
                        let is_shift = event.keystroke.modifiers.shift;
                        let is_platform = event.keystroke.modifiers.platform;

                        if key_str == "pageup" {
                            let mut parser = this.pty.parser.lock().unwrap();
                            if parser.screen().alternate_screen() {
                                let mut writer = this.pty.writer.lock().unwrap();
                                use std::io::Write;
                                let _ = writer.write_all(b"\x1b[5~");
                            } else {
                                let cur = parser.screen().scrollback();
                                let size = parser.screen().size();
                                let step = size.0.saturating_sub(2).max(1) as usize;
                                parser.screen_mut().set_scrollback(cur.saturating_add(step));
                                cx.notify();
                            }
                            return;
                        }
                        if key_str == "pagedown" {
                            let mut parser = this.pty.parser.lock().unwrap();
                            if parser.screen().alternate_screen() {
                                let mut writer = this.pty.writer.lock().unwrap();
                                use std::io::Write;
                                let _ = writer.write_all(b"\x1b[6~");
                            } else {
                                let cur = parser.screen().scrollback();
                                let size = parser.screen().size();
                                let step = size.0.saturating_sub(2).max(1) as usize;
                                parser.screen_mut().set_scrollback(cur.saturating_sub(step));
                                cx.notify();
                            }
                            return;
                        }
                        if key_str == "home" && (is_shift || is_platform) {
                            let mut parser = this.pty.parser.lock().unwrap();
                            if !parser.screen().alternate_screen() {
                                parser.screen_mut().set_scrollback(usize::MAX);
                                cx.notify();
                                return;
                            }
                        }
                        if key_str == "end" && (is_shift || is_platform) {
                            let mut parser = this.pty.parser.lock().unwrap();
                            if !parser.screen().alternate_screen() {
                                parser.screen_mut().set_scrollback(0);
                                cx.notify();
                                return;
                            }
                        }

                        // Reset scrollback on any regular command typing
                        {
                            let mut parser = this.pty.parser.lock().unwrap();
                            if parser.screen().scrollback() > 0 && key_str != "escape" {
                                parser.screen_mut().set_scrollback(0);
                            }
                        }

                        // Ghost predictive autocomplete handling
                        if this.ghost_suggestion.is_some() && !is_shift {
                            if key_str == "right" && is_alt {
                                let hist = this.metis.read().unwrap();
                                if let Some(next_word) =
                                    hist.next_word_suggestion(&this.input_buffer)
                                {
                                    let mut writer = this.pty.writer.lock().unwrap();
                                    use std::io::Write;
                                    let _ = writer.write_all(next_word.as_bytes());
                                    this.input_buffer.push_str(&next_word);
                                    this.ghost_suggestion =
                                        hist.remaining_suggestion(&this.input_buffer);
                                    cx.notify();
                                    return;
                                }
                            } else if key_str == "tab"
                                || (key_str == "right" && !is_alt)
                                || (is_ctrl && key_str == "f")
                            {
                                if let Some(rem) = this.ghost_suggestion.take() {
                                    let mut writer = this.pty.writer.lock().unwrap();
                                    use std::io::Write;
                                    let _ = writer.write_all(rem.as_bytes());
                                    this.input_buffer.push_str(&rem);
                                    this.ghost_suggestion = None;
                                    cx.notify();
                                    return;
                                }
                            }
                        }

                        let key = &event.keystroke.key;
                        let modifiers = &event.keystroke.modifiers;
                        if modifiers.control {
                            let chars: Vec<char> = key.chars().collect();
                            if chars.len() == 1 {
                                let c = chars[0].to_ascii_lowercase();
                                if c == 'c' && modifiers.shift {
                                    if let Some(selected) = this.selected_text() {
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                            selected,
                                        ));
                                    }
                                    return;
                                }
                                if c == 'v' && modifiers.shift {
                                    if let Some(item) = cx.read_from_clipboard() {
                                        if let Some(text) = item.text() {
                                            use std::io::Write;
                                            let _ = this
                                                .pty
                                                .writer
                                                .lock()
                                                .unwrap()
                                                .write_all(text.as_bytes());
                                            this.input_buffer.push_str(&text);
                                            this.clear_selection();
                                            cx.notify();
                                        }
                                    }
                                    return;
                                }
                                if c == 'c' || c == 'u' {
                                    this.input_buffer.clear();
                                    this.ghost_suggestion = None;
                                    this.clear_selection();
                                    cx.notify();
                                }
                                if c.is_ascii_lowercase() {
                                    use std::io::Write;
                                    let ctrl_c = c as u8 - b'a' + 1;
                                    let _ = this.pty.writer.lock().unwrap().write_all(&[ctrl_c]);
                                }
                            }
                            return;
                        }

                        match key.as_str() {
                            "enter" => {
                                let trimmed = this.input_buffer.trim().to_string();
                                if !trimmed.is_empty() {
                                    if let Ok(mut hist) = this.metis.write() {
                                        hist.learn_command(&trimmed);
                                        if let Ok(path) = well_shell::MetisHistory::default_path() {
                                            let _ = well_shell::MetisHistory::append_to_file(
                                                &path, &trimmed,
                                            );
                                        }
                                    }
                                }
                                this.input_buffer.clear();
                                this.ghost_suggestion = None;
                                this.clear_selection();
                            }
                            "backspace" => {
                                this.input_buffer.pop();
                                this.clear_selection();
                                let hist = this.metis.read().unwrap();
                                this.ghost_suggestion = if this.input_buffer.is_empty() {
                                    None
                                } else {
                                    hist.remaining_suggestion(&this.input_buffer)
                                };
                            }
                            "escape" => {
                                this.input_buffer.clear();
                                this.ghost_suggestion = None;
                                this.clear_selection();
                                let mut parser = this.pty.parser.lock().unwrap();
                                if parser.screen().scrollback() > 0 {
                                    parser.screen_mut().set_scrollback(0);
                                }
                            }
                            _ => {
                                if !modifiers.control && !modifiers.platform {
                                    if let Some(c) =
                                        settings_view::extract_printable_char_with_capslock(
                                            &event.keystroke,
                                            capslock_on,
                                        )
                                    {
                                        this.clear_selection();
                                        this.input_buffer.push_str(&c);
                                        let hist = this.metis.read().unwrap();
                                        this.ghost_suggestion =
                                            hist.remaining_suggestion(&this.input_buffer);
                                    }
                                }
                            }
                        }

                        if modifiers.platform {
                            if key.eq_ignore_ascii_case("c") {
                                if let Some(selected) = this.selected_text() {
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                        selected,
                                    ));
                                    cx.notify();
                                }
                            } else if key.eq_ignore_ascii_case("a") {
                                this.select_all();
                                if let Some(selected) = this.selected_text() {
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                        selected,
                                    ));
                                }
                                cx.notify();
                            } else if key.eq_ignore_ascii_case("v") {
                                if let Some(item) = cx.read_from_clipboard() {
                                    if let Some(text) = item.text() {
                                        use std::io::Write;
                                        let _ = this
                                            .pty
                                            .writer
                                            .lock()
                                            .unwrap()
                                            .write_all(text.as_bytes());
                                        this.input_buffer.push_str(&text);
                                        this.clear_selection();
                                        cx.notify();
                                    }
                                }
                            }
                            return;
                        }

                        let bytes =
                            settings_view::encode_terminal_key_bytes(&event.keystroke, capslock_on);
                        if !bytes.is_empty() {
                            use std::io::Write;
                            let _ = this.pty.writer.lock().unwrap().write_all(&bytes);
                        }
                        cx.notify();
                    }),
                )
                .child({
                    let pty = self.pty.clone();
                    let last_size = self.last_size.clone();
                    let viewport_bounds = self.viewport_bounds.clone();
                    let (font_family_for_canvas, font_size, show_line_numbers) = {
                        let s = self.settings.read(cx);
                        (s.font_family.clone(), s.font_size, s.show_line_numbers)
                    };
                    let gutter_px_captured = gutter_px;
                    canvas(
                        move |bounds, _window, _cx| {
                            viewport_bounds.set(Some(bounds));
                            let usable_width =
                                (f32::from(bounds.size.width) - pad_x * 2.0 - 6.0).max(char_width);
                            let usable_height =
                                (f32::from(bounds.size.height) - pad_y * 2.0 - 10.0)
                                    .max(line_height);
                            let effective_width = if show_line_numbers {
                                (usable_width - gutter_px_captured).max(char_width)
                            } else {
                                usable_width
                            };
                            let (cols, rows) = terminal::calculate_grid_dimensions_for_font(
                                effective_width,
                                usable_height,
                                &font_family_for_canvas,
                                font_size,
                            );

                            let current = Some((rows, cols));
                            if last_size.get() != current {
                                last_size.set(current);
                                pty.resize(rows, cols).ok();
                                true
                            } else {
                                false
                            }
                        },
                        |_bounds, resized, window, _cx| {
                            if resized {
                                window.refresh();
                            }
                        },
                    )
                    .absolute()
                    .inset_0()
                })
                .child(
                    div()
                        .absolute()
                        .top(px(pad_y))
                        .left(px(pad_x))
                        .right(px(pad_x))
                        .bottom(px(pad_y))
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .children(row_elements),
                )
                .children(
                    self.kitty_images
                        .iter()
                        .filter(|_| images_enabled)
                        .map(|img_overlay| {
                            let top = terminal::kitty_overlay_top(
                                img_overlay.anchor_line,
                                base_line,
                                line_height,
                                pad_y,
                            );
                            let left =
                                pad_x + img_overlay.cursor_col as f32 * char_width + gutter_px;
                            let mut el = gpui::img(img_overlay.image.clone());

                            // Set width and height if available, otherwise just use natural size
                            if let Some(w) = img_overlay.width {
                                el = el.w(px(w as f32));
                            } else if let Some(c) = img_overlay.columns {
                                el = el.w(px(c as f32 * char_width));
                            }

                            if let Some(h) = img_overlay.height {
                                el = el.h(px(h as f32));
                            } else if let Some(r) = img_overlay.rows {
                                el = el.h(px(r as f32 * line_height));
                            }

                            div().absolute().top(px(top)).left(px(left)).child(el)
                        }),
                );

        if scrollback > 0 {
            container = container.child(
                div()
                    .absolute()
                    .top_2()
                    .right_4()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .bg(gpui::rgba(0x0e1117ee))
                    .border_1()
                    .border_color(theme.border_active)
                    .shadow_md()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(theme.border_active)
                            .child(format!("⏱ SCROLLBACK: -{} lines", scrollback)),
                    )
                    .child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .bg(theme.border_active)
                            .text_color(theme.bg)
                            .text_xs()
                            .font_weight(gpui::FontWeight::BOLD)
                            .cursor(gpui::CursorStyle::PointingHand)
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    let mut parser = this.pty.parser.lock().unwrap();
                                    parser.screen_mut().set_scrollback(0);
                                    cx.notify();
                                }),
                            )
                            .child("Jump to Present ↵"),
                    ),
            );
        }

        if max_scroll > 0 {
            let total_lines = (max_scroll + size.0 as usize) as f32;
            let visible_ratio = (size.0 as f32 / total_lines).clamp(0.05, 0.95);
            let scroll_pos_ratio = (scrollback as f32 / max_scroll as f32).clamp(0.0, 1.0);
            let thumb_top_pct = (1.0 - scroll_pos_ratio) * (1.0 - visible_ratio) * 100.0;
            let thumb_h_pct = visible_ratio * 100.0;

            container = container.child(
                div()
                    .absolute()
                    .top_1()
                    .bottom_1()
                    .right_1()
                    .w_1p5()
                    .rounded_full()
                    .bg(gpui::rgba(0xffffff15))
                    .child(
                        div()
                            .absolute()
                            .top(gpui::relative(thumb_top_pct / 100.0))
                            .h(gpui::relative(thumb_h_pct / 100.0))
                            .w_full()
                            .rounded_full()
                            .bg(if scrollback > 0 {
                                theme.border_active
                            } else {
                                gpui::rgba(0x94a3b866)
                            }),
                    ),
            );
        }

        if self.mneme_active {
            let mneme_text = self.mneme_editor.get_text();
            let cwd_display = self.cwd.as_deref().unwrap_or("~");

            let mut prompt_elements: Vec<gpui::Div> = Vec::new();
            if let Some(prof) = &self.ssh_profile {
                let (_, _, badge_hex) = prof.tier.prism_palette();
                prompt_elements.push(
                    div()
                        .px_2()
                        .py_0p5()
                        .mr_2()
                        .rounded_sm()
                        .bg(rgb(badge_hex))
                        .text_color(rgb(0x1d2021))
                        .text_xs()
                        .font_weight(gpui::FontWeight::BOLD)
                        .child(prof.astraea_badge()),
                );
            }
            prompt_elements.push(
                div()
                    .text_color(theme.ansi_colors[2])
                    .child(cwd_display.to_string()),
            );
            let snap = self.astraea.read_snapshot();
            if !snap.git_branch.is_empty() {
                let dirty = if snap.is_dirty { "*" } else { "" };
                let op_name = snap.scm_op.as_str();
                let op_display = if op_name.is_empty() {
                    "".to_string()
                } else {
                    format!(" {op_name}")
                };
                prompt_elements.push(div().text_color(theme.ansi_colors[5]).ml_1().child("on"));
                prompt_elements.push(div().text_color(theme.ansi_colors[4]).ml_1().child(format!(
                    "\u{e0a0} {}{}{}",
                    snap.git_branch, dirty, op_display
                )));
            }
            prompt_elements.push(div().text_color(theme.fg).ml_1().child("❯"));

            let prompt_row = div()
                .flex()
                .flex_row()
                .items_center()
                .font_family(font_family.clone())
                .text_size(px(14.0))
                .children(prompt_elements);

            let mneme_overlay = div()
                .key_context("MnemeInlineEditor")
                .cursor(gpui::CursorStyle::IBeam)
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        window.focus(&this.focus_handle);
                        cx.stop_propagation();
                    }),
                )
                .absolute()
                .bottom_0()
                .left_0()
                .right_0()
                .bg(rgb(0x1d2021))
                .border_t_2()
                .border_color(theme.border_active)
                .p_3()
                .shadow_2xl()
                .child(
                    div().flex().flex_col()
                        .child(prompt_row)
                        .child({
                            let cursors = self.mneme_editor.cursors();
                            let cursor_pos = if cursors.is_empty() { 0 } else { cursors[0] };
                            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis();
                            let cursor_visible = (now / 500).is_multiple_of(2);

                            let lines: Vec<&str> = mneme_text.split('\n').collect();
                            let mut current_char_idx = 0;
                            let mut cursor_line = 0;
                            let mut cursor_char_idx_in_line = 0;

                            for (i, line) in lines.iter().enumerate() {
                                let line_len = line.chars().count();
                                if current_char_idx + line_len >= cursor_pos {
                                    cursor_line = i;
                                    cursor_char_idx_in_line = cursor_pos - current_char_idx;
                                    break;
                                }
                                current_char_idx += line_len + 1;
                            }

                            if lines.is_empty() {
                                cursor_line = 0;
                                cursor_char_idx_in_line = 0;
                            } else if cursor_line >= lines.len() {
                                cursor_line = lines.len().saturating_sub(1);
                                cursor_char_idx_in_line = lines[cursor_line].chars().count();
                            }

                            div().mt_2().flex().flex_col().text_color(theme.fg)
                                .font_family(font_family.clone())
                                .text_size(px(font_size))
                                .children(lines.iter().enumerate().map(|(i, line)| {
                                    let line_no = i + 1;
                                    let is_current_line = i == cursor_line;
                                    let gutter_color = if is_current_line {
                                        theme.border_active
                                    } else {
                                        theme.border_inactive
                                    };
                                    let gutter_el = if show_line_numbers {
                                        Some(
                                            div()
                                                .flex_shrink_0()
                                                .text_color(gutter_color)
                                                .font_weight(if is_current_line {
                                                    gpui::FontWeight::BOLD
                                                } else {
                                                    gpui::FontWeight::NORMAL
                                                })
                                                .child(format!("{:>3} │ ", line_no)),
                                        )
                                    } else {
                                        None
                                    };

                                    if i == cursor_line {
                                        let mut char_indices = line.char_indices();
                                        if let Some((byte_idx, c)) = char_indices.nth(cursor_char_idx_in_line) {
                                            let before = &line[..byte_idx];
                                            let after = &line[byte_idx + c.len_utf8()..];
                                            div().flex().flex_row().text_color(theme.fg)
                                                .children(gutter_el)
                                                .child(if before.is_empty() { gpui::SharedString::from("") } else { gpui::SharedString::from(before.to_string()) })
                                                .child(
                                                    div()
                                                        .bg(if cursor_visible { theme.fg } else { gpui::rgba(0x00000000) })
                                                        .text_color(if cursor_visible { theme.bg } else { theme.fg })
                                                        .child(if c == ' ' { "\u{00A0}".to_string() } else { c.to_string() })
                                                )
                                                .child(if after.is_empty() { gpui::SharedString::from("") } else { gpui::SharedString::from(after.to_string()) })
                                        } else {
                                            div().flex().flex_row().text_color(theme.fg)
                                                .children(gutter_el)
                                                .child(if line.is_empty() { gpui::SharedString::from("") } else { gpui::SharedString::from(line.to_string()) })
                                                .child(
                                                    div()
                                                        .bg(if cursor_visible { theme.fg } else { gpui::rgba(0x00000000) })
                                                        .text_color(if cursor_visible { theme.bg } else { theme.fg })
                                                        .child("\u{00A0}")
                                                )
                                        }
                                    } else {
                                        div()
                                            .flex()
                                            .flex_row()
                                            .text_color(theme.fg)
                                            .children(gutter_el)
                                            .child(if line.is_empty() { gpui::SharedString::from(" ") } else { gpui::SharedString::from(line.to_string()) })
                                    }
                                }))
                        })
                        .child(if let Some(warn) = self.mneme_editor.destructive_warning() {
                            div()
                                .mt_2()
                                .p_2()
                                .bg(rgb(0x2a1414))
                                .border_1()
                                .border_color(rgb(0xfb4934))
                                .rounded_md()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .text_color(rgb(0xfb4934))
                                        .child(format!("🛡️ {}", warn))
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(0xebdbb2))
                                        .child("⚠️ Destructive command gated. Press ⇧⏎ (Shift+Enter) to Force Override · Esc to Abort")
                                )
                        } else if let Some((stop_num, total_stops, _range)) = self.mneme_editor.active_snippet_stop() {
                            div()
                                .mt_2()
                                .px_2()
                                .py_1()
                                .bg(rgb(0x282828))
                                .border_1()
                                .border_color(rgb(0xfabd2f))
                                .rounded_md()
                                .text_xs()
                                .text_color(rgb(0xfabd2f))
                                .child(format!(
                                    "⚡ Snippet Tab-Stop {stop_num}/{total_stops} — Type replacement, then press Tab for next placeholder or Enter to execute"
                                ))
                        } else {
                            div()
                                .mt_2()
                                .text_color(rgb(0x928374))
                                .text_size(px(11.0))
                                .child("Tab: Expand Snippet (:klogs, :tfplan, :killport) · Ctrl+E: Close · Shift+Enter: Newline · Enter: Send to Terminal")
                        })
                );

            container = container.child(mneme_overlay);
        }

        if self.pythia.active {
            container = container.child(self.render_pythia_modal(cx));
        }

        container
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SplitDirection {
    Horizontal,
    Vertical,
}

#[derive(Clone)]
enum PaneTree {
    Leaf(Entity<TerminalView>),
    Split {
        direction: SplitDirection,
        first: Box<PaneTree>,
        second: Box<PaneTree>,
    },
}

impl PaneTree {
    fn render(&self, cx: &mut Context<WorkspaceView>) -> gpui::AnyElement {
        match self {
            PaneTree::Leaf(terminal) => {
                // To allow the terminal view to capture mouse down, we wrap it
                let term_clone = terminal.clone();
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .size_full()
                    .overflow_hidden()
                    .child(terminal.clone())
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |view, _event, window, cx| {
                            if !view.palette_open && !view.ssh_state.open {
                                view.tabs[view.active_tab].active_terminal = term_clone.clone();
                                window.focus(&term_clone.read(cx).focus_handle);
                            }
                        }),
                    )
                    .into_any_element()
            }
            PaneTree::Split {
                direction,
                first,
                second,
            } => {
                let mut container = div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .size_full()
                    .overflow_hidden()
                    .flex();
                if *direction == SplitDirection::Horizontal {
                    container = container.flex_row();
                } else {
                    container = container.flex_col();
                }

                let first_el = first.render(cx);
                let second_el = second.render(cx);

                let divider = div().bg(rgb(0xfe8019)); // Theia radiant amber divider
                let divider = if *direction == SplitDirection::Horizontal {
                    divider.w(px(2.0)).h_full()
                } else {
                    divider.h(px(2.0)).w_full()
                };

                container
                    .child(first_el)
                    .child(divider)
                    .child(second_el)
                    .into_any_element()
            }
        }
    }

    fn split(
        &mut self,
        target: &Entity<TerminalView>,
        new_leaf: Entity<TerminalView>,
        direction: SplitDirection,
    ) -> bool {
        match self {
            PaneTree::Leaf(term) => {
                if term == target {
                    let first = Box::new(PaneTree::Leaf(term.clone()));
                    let second = Box::new(PaneTree::Leaf(new_leaf));
                    *self = PaneTree::Split {
                        direction,
                        first,
                        second,
                    };
                    return true;
                }
                false
            }
            PaneTree::Split { first, second, .. } => {
                first.split(target, new_leaf.clone(), direction)
                    || second.split(target, new_leaf, direction)
            }
        }
    }

    fn close(&mut self, target: &Entity<TerminalView>) -> bool {
        match self {
            PaneTree::Leaf(term) => term == target,
            PaneTree::Split { first, second, .. } => {
                if first.close(target) {
                    *self = *second.clone();
                    return false;
                }
                if second.close(target) {
                    *self = *first.clone();
                    return false;
                }
                false
            }
        }
    }

    fn first_leaf(&self) -> Entity<TerminalView> {
        match self {
            PaneTree::Leaf(t) => t.clone(),
            PaneTree::Split { first, .. } => first.first_leaf(),
        }
    }

    fn all_leaves(&self) -> Vec<Entity<TerminalView>> {
        let mut leaves = Vec::new();
        self.collect_leaves(&mut leaves);
        leaves
    }

    fn collect_leaves(&self, leaves: &mut Vec<Entity<TerminalView>>) {
        match self {
            PaneTree::Leaf(t) => leaves.push(t.clone()),
            PaneTree::Split { first, second, .. } => {
                first.collect_leaves(leaves);
                second.collect_leaves(leaves);
            }
        }
    }
}

struct WorkspaceTab {
    tab_id: u64,
    root: PaneTree,
    active_terminal: Entity<TerminalView>,
    is_ssh: bool,
    title: String,
    #[allow(dead_code)]
    ssh_target: Option<SshTarget>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NetProbeKind {
    Ping,
    Dns,
    Refresh,
}

enum NetProbeOutcome {
    Ping(Option<PingProbeResult>),
    Dns(Vec<String>),
    Refresh(
        Vec<LocalNetworkInterface>,
        Vec<ListeningSocket>,
        Vec<ArpNeighborEntry>,
    ),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum KeyVaultSubtab {
    #[default]
    KeyPairs,
    Passkeys,
    KnownHosts,
}

struct TheiaSshState {
    open: bool,
    section: SshConsoleSection,
    server_subtab: ServerHubSubtab,
    key_vault_subtab: KeyVaultSubtab,
    active_input: SshConsoleInputField,
    search_filter: String,
    host_draft: SshHostEditorDraft,
    tunnel_draft_kind: SshTunnelKind,
    tunnel_draft_local: String,
    tunnel_draft_remote: String,
    tunnel_ssh_host: String,
    server_running: bool,
    server_host: Option<std::sync::Arc<well_ssh::server::SshHost>>,
    server_port: String,
    server_listen_addr: String,
    allow_pubkey_auth: bool,
    allow_password_auth: bool,
    agent_key_path: String,
    key_server_running: bool,
    key_server_port: String,
    key_server_stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    pxe_mode: PxeServerMode,
    pxe_server_ip: String,
    pxe_http_port: String,
    pxe_bootfile: String,
    boot_source: String,
    boot_lease_range: String,
    smb_shares: Vec<SmbShareEntry>,
    smb_draft_host: String,
    smb_draft_share: String,
    smb_draft_user: String,
    net_target_host: String,
    net_target_mac: String,
    net_port_scan: Vec<PortScanResult>,
    net_arp_entries: Vec<ArpNeighborEntry>,
    net_interfaces: Vec<LocalNetworkInterface>,
    net_listening_sockets: Vec<ListeningSocket>,
    net_ping_result: Option<PingProbeResult>,
    net_dns_results: Vec<String>,
    net_busy: bool,
    peer_candidates: Vec<well_ssh::peer::PeerCandidate>,
    peer_discovery_busy: bool,
    peer_draft: PeerDraft,
    peer_draft_field: PeerDraftField,
    peer_registry: well_config::peers::PeerRegistry,
    peer_registry_store: Option<well_config::peers::PeerRegistryStore>,
    peer_transfer_busy: bool,
    peer_transfer_progress: (u64, u64),
    peer_transfer_status: Option<String>,
    peer_tunnels: Vec<ActivePeerTunnel>,
    status_message: Option<String>,
    forward_caduceus_ipc: bool,
}

struct ActivePeerTunnel {
    peer_id: String,
    local_port: u16,
    peer_port: u16,
    handle: well_ssh::peer::ManagedTunnel,
}

fn expand_peer_path(value: &str) -> std::path::PathBuf {
    let path = std::path::Path::new(value);
    if value == "~" || value.starts_with("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            if value == "~" {
                return std::path::PathBuf::from(home);
            }
            return std::path::PathBuf::from(home).join(value.trim_start_matches("~/"));
        }
    }
    path.to_path_buf()
}

impl Default for TheiaSshState {
    fn default() -> Self {
        let lan_ip = detect_primary_lan_ip().to_string();
        let (peer_registry_store, peer_registry, peer_settings_error) =
            match well_config::peers::PeerRegistryStore::load_default() {
                Ok((store, registry)) => (Some(store), registry, None),
                Err(error) => (
                    None,
                    well_config::peers::PeerRegistry::default(),
                    Some(format!("Could not load trusted peers: {error}")),
                ),
            };
        Self {
            open: false,
            section: SshConsoleSection::HostEditor,
            server_subtab: ServerHubSubtab::ServerHosting,
            key_vault_subtab: KeyVaultSubtab::KeyPairs,
            active_input: SshConsoleInputField::SidebarSearch,
            search_filter: String::new(),
            host_draft: SshHostEditorDraft::default(),
            tunnel_draft_kind: SshTunnelKind::Local,
            tunnel_draft_local: "127.0.0.1:5433".into(),
            tunnel_draft_remote: "127.0.0.1:5432".into(),
            tunnel_ssh_host: String::new(),
            server_running: false,
            server_host: None,
            server_port: "2222".into(),
            server_listen_addr: "127.0.0.1".into(),
            allow_pubkey_auth: true,
            allow_password_auth: false,
            agent_key_path: "~/.ssh/id_ed25519".into(),
            key_server_running: false,
            key_server_port: "8787".into(),
            key_server_stop: None,
            pxe_mode: PxeServerMode::ProxyDhcp,
            pxe_server_ip: lan_ip,
            pxe_http_port: "8080".into(),
            pxe_bootfile: "BOOTX64.EFI".into(),
            boot_source: std::env::var("WELL_AGENTOS_SOURCE").unwrap_or_else(|_| {
                let candidate = std::path::Path::new("/Volumes/remove/agent-os");
                if candidate.join("microvm/build.zig").is_file() {
                    candidate.display().to_string()
                } else {
                    String::new()
                }
            }),
            boot_lease_range: String::new(),
            smb_shares: Vec::new(),
            smb_draft_host: String::new(),
            smb_draft_share: "pxeboot".into(),
            smb_draft_user: String::new(),
            net_target_host: "127.0.0.1".into(),
            net_target_mac: String::new(),
            net_port_scan: Vec::new(),
            net_arp_entries: discover_arp_neighbors(),
            net_interfaces: Vec::new(),
            net_listening_sockets: Vec::new(),
            net_ping_result: None,
            net_dns_results: Vec::new(),
            net_busy: false,
            peer_candidates: Vec::new(),
            peer_discovery_busy: false,
            peer_draft: PeerDraft::default(),
            peer_draft_field: PeerDraftField::Name,
            peer_registry,
            peer_registry_store,
            peer_transfer_busy: false,
            peer_transfer_progress: (0, 0),
            peer_transfer_status: None,
            peer_tunnels: Vec::new(),
            status_message: peer_settings_error,
            forward_caduceus_ipc: true,
        }
    }
}

impl TheiaSshState {
    pub fn active_input_value(&self) -> String {
        match self.active_input {
            SshConsoleInputField::SidebarSearch => self.search_filter.clone(),
            SshConsoleInputField::HostName => self.host_draft.name.clone(),
            SshConsoleInputField::HostHostname => self.host_draft.hostname.clone(),
            SshConsoleInputField::HostUser => self.host_draft.user.clone(),
            SshConsoleInputField::HostPort => self.host_draft.port.clone(),
            SshConsoleInputField::HostIdentityFile => self.host_draft.identity_file.clone(),
            SshConsoleInputField::HostProxyJump => self.host_draft.proxy_jump.clone(),
            SshConsoleInputField::TunnelLocalListen => self.tunnel_draft_local.clone(),
            SshConsoleInputField::TunnelRemoteTarget => self.tunnel_draft_remote.clone(),
            SshConsoleInputField::ServerPort => self.server_port.clone(),
            SshConsoleInputField::ServerListenAddr => self.server_listen_addr.clone(),
            SshConsoleInputField::AgentKeyPath => self.agent_key_path.clone(),
            SshConsoleInputField::TunnelSshHost => self.tunnel_ssh_host.clone(),
            SshConsoleInputField::KeyServerPort => self.key_server_port.clone(),
            SshConsoleInputField::PxeServerIp => self.pxe_server_ip.clone(),
            SshConsoleInputField::PxeHttpPort => self.pxe_http_port.clone(),
            SshConsoleInputField::PxeBootFile => self.pxe_bootfile.clone(),
            SshConsoleInputField::BootSource => self.boot_source.clone(),
            SshConsoleInputField::BootLeaseRange => self.boot_lease_range.clone(),
            SshConsoleInputField::SmbServerHost => self.smb_draft_host.clone(),
            SshConsoleInputField::SmbShareName => self.smb_draft_share.clone(),
            SshConsoleInputField::SmbUsername => self.smb_draft_user.clone(),
            SshConsoleInputField::NetTargetHost => self.net_target_host.clone(),
            SshConsoleInputField::NetTargetMac => self.net_target_mac.clone(),
            SshConsoleInputField::PeerDraft => self.peer_draft.value(self.peer_draft_field).into(),
        }
    }

    pub fn append_to_active_input(&mut self, text: &str) {
        match self.active_input {
            SshConsoleInputField::SidebarSearch => self.search_filter.push_str(text),
            SshConsoleInputField::HostName => self.host_draft.name.push_str(text),
            SshConsoleInputField::HostHostname => self.host_draft.hostname.push_str(text),
            SshConsoleInputField::HostUser => self.host_draft.user.push_str(text),
            SshConsoleInputField::HostPort => {
                let digits: String = text.chars().filter(|c| c.is_ascii_digit()).collect();
                self.host_draft.port.push_str(&digits);
            }
            SshConsoleInputField::HostIdentityFile => self.host_draft.identity_file.push_str(text),
            SshConsoleInputField::HostProxyJump => self.host_draft.proxy_jump.push_str(text),
            SshConsoleInputField::TunnelLocalListen => self.tunnel_draft_local.push_str(text),
            SshConsoleInputField::TunnelRemoteTarget => self.tunnel_draft_remote.push_str(text),
            SshConsoleInputField::ServerPort => {
                let digits: String = text.chars().filter(|c| c.is_ascii_digit()).collect();
                self.server_port.push_str(&digits);
            }
            SshConsoleInputField::ServerListenAddr => self.server_listen_addr.push_str(text),
            SshConsoleInputField::AgentKeyPath => self.agent_key_path.push_str(text),
            SshConsoleInputField::TunnelSshHost => self.tunnel_ssh_host.push_str(text),
            SshConsoleInputField::KeyServerPort => {
                let digits: String = text.chars().filter(|c| c.is_ascii_digit()).collect();
                self.key_server_port.push_str(&digits);
            }
            SshConsoleInputField::PxeServerIp => self.pxe_server_ip.push_str(text),
            SshConsoleInputField::PxeHttpPort => {
                let digits: String = text.chars().filter(|c| c.is_ascii_digit()).collect();
                self.pxe_http_port.push_str(&digits);
            }
            SshConsoleInputField::PxeBootFile => self.pxe_bootfile.push_str(text),
            SshConsoleInputField::BootSource => self.boot_source.push_str(text),
            SshConsoleInputField::BootLeaseRange => self.boot_lease_range.push_str(text),
            SshConsoleInputField::SmbServerHost => self.smb_draft_host.push_str(text),
            SshConsoleInputField::SmbShareName => self.smb_draft_share.push_str(text),
            SshConsoleInputField::SmbUsername => self.smb_draft_user.push_str(text),
            SshConsoleInputField::NetTargetHost => self.net_target_host.push_str(text),
            SshConsoleInputField::NetTargetMac => self.net_target_mac.push_str(text),
            SshConsoleInputField::PeerDraft => self.peer_draft.append(self.peer_draft_field, text),
        }
    }

    pub fn clear_active_input(&mut self) {
        match self.active_input {
            SshConsoleInputField::SidebarSearch => self.search_filter.clear(),
            SshConsoleInputField::HostName => self.host_draft.name.clear(),
            SshConsoleInputField::HostHostname => self.host_draft.hostname.clear(),
            SshConsoleInputField::HostUser => self.host_draft.user.clear(),
            SshConsoleInputField::HostPort => self.host_draft.port.clear(),
            SshConsoleInputField::HostIdentityFile => self.host_draft.identity_file.clear(),
            SshConsoleInputField::HostProxyJump => self.host_draft.proxy_jump.clear(),
            SshConsoleInputField::TunnelLocalListen => self.tunnel_draft_local.clear(),
            SshConsoleInputField::TunnelRemoteTarget => self.tunnel_draft_remote.clear(),
            SshConsoleInputField::ServerPort => self.server_port.clear(),
            SshConsoleInputField::ServerListenAddr => self.server_listen_addr.clear(),
            SshConsoleInputField::AgentKeyPath => self.agent_key_path.clear(),
            SshConsoleInputField::TunnelSshHost => self.tunnel_ssh_host.clear(),
            SshConsoleInputField::KeyServerPort => self.key_server_port.clear(),
            SshConsoleInputField::PxeServerIp => self.pxe_server_ip.clear(),
            SshConsoleInputField::PxeHttpPort => self.pxe_http_port.clear(),
            SshConsoleInputField::PxeBootFile => self.pxe_bootfile.clear(),
            SshConsoleInputField::BootSource => self.boot_source.clear(),
            SshConsoleInputField::BootLeaseRange => self.boot_lease_range.clear(),
            SshConsoleInputField::SmbServerHost => self.smb_draft_host.clear(),
            SshConsoleInputField::SmbShareName => self.smb_draft_share.clear(),
            SshConsoleInputField::SmbUsername => self.smb_draft_user.clear(),
            SshConsoleInputField::NetTargetHost => self.net_target_host.clear(),
            SshConsoleInputField::NetTargetMac => self.net_target_mac.clear(),
            SshConsoleInputField::PeerDraft => self.peer_draft.clear(self.peer_draft_field),
        }
    }
}

struct WorkspaceView {
    tabs: Vec<WorkspaceTab>,
    active_tab: usize,
    settings: Entity<TerminalSettings>,
    settings_view: Entity<SettingsView>,
    ssh_engine: SshEngine,
    ssh_state: TheiaSshState,
    ssh_focus_handle: FocusHandle,
    palette_open: bool,
    palette_query: String,
    palette_selected_idx: usize,
    palette_focus_handle: FocusHandle,
    next_tab_id: u64,
    tunnel_sessions: std::collections::HashMap<String, WeakEntity<TerminalView>>,
}

impl WorkspaceView {
    fn new(cx: &mut Context<Self>, settings: Entity<TerminalSettings>) -> Self {
        cx.spawn(|view: WeakEntity<Self>, cx: &mut AsyncApp| {
            let cx = cx.clone();
            async move {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(300))
                        .await;
                    if cx
                        .update(|cx| {
                            view.update(cx, |view, cx| {
                                if view.ssh_state.open {
                                    if let Some(host) = &view.ssh_state.server_host {
                                        view.ssh_state.server_running =
                                            host.running.load(std::sync::atomic::Ordering::Acquire);
                                        view.ssh_state.status_message =
                                            host.message.lock().ok().map(|m| m.clone());
                                    }
                                    cx.notify();
                                }
                            })
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }
        })
        .detach();
        cx.observe(&settings, |view: &mut Self, settings_ent, cx| {
            // Shortcut edits are persisted by SettingsView. Rebuild the app
            // keymap from the same authoritative catalog immediately so an
            // operator does not need to restart Well after rebinding.
            bind_runtime_keybindings(cx, &settings_ent);
            let req_snip = settings_ent.read(cx).requested_snippet_insert.clone();
            if let Some(trigger) = req_snip {
                settings_ent.update(cx, |s, _| {
                    s.requested_snippet_insert = None;
                    s.settings_open = false;
                    s.modal_open = false;
                });
                view.ssh_state.open = false;
                view.palette_open = false;
                view.sync_modal_open_flag(cx);
                let clean_trig = trigger.trim_start_matches(':').to_string();
                let active_term = view.tabs[view.active_tab].active_terminal.clone();
                active_term.update(cx, |term, cx| {
                    term.mneme_active = true;
                    let snippets = term.settings.read(cx).snippets.clone();
                    let is_ssh = term.ssh_profile.is_some();
                    if let Some(snippet) = snippets.iter().find(|s| {
                        s.trigger == trigger || s.trigger.trim_start_matches(':') == clean_trig
                    }) {
                        term.mneme_editor.set_text("");
                        term.mneme_editor.expand_snippet(snippet, None);
                    } else {
                        term.mneme_editor.set_text(&format!(":{clean_trig}"));
                        let _ = term
                            .mneme_editor
                            .expand_or_advance_snippet(&snippets, is_ssh);
                    }
                    cx.notify();
                });
            }
            let req = settings_ent.read(cx).requested_hub_switch;
            if let Some(target) = req {
                settings_ent.update(cx, |s, _| {
                    s.requested_hub_switch = None;
                });
                match target {
                    "ssh" => {
                        view.ssh_state.open = true;
                        view.palette_open = false;
                        view.sync_modal_open_flag(cx);
                    }
                    "palette" => {
                        view.palette_open = true;
                        view.ssh_state.open = false;
                        view.sync_modal_open_flag(cx);
                    }
                    "pythia" => {
                        view.ssh_state.open = false;
                        view.palette_open = false;
                        view.sync_modal_open_flag(cx);
                        let active_term = view.tabs[view.active_tab].active_terminal.clone();
                        active_term.update(cx, |term, cx| {
                            term.pythia.active = true;
                            cx.notify();
                        });
                    }
                    "close" => {
                        view.ssh_state.open = false;
                        view.palette_open = false;
                        view.sync_modal_open_flag(cx);
                    }
                    _ => {}
                }
            }
            cx.notify();
        })
        .detach();
        let first_term = cx.new(|cx| TerminalView::new(cx, settings.clone()));
        let settings_view = cx.new(|cx| SettingsView::new(cx, settings.clone()));
        let ssh_focus_handle = cx.focus_handle();
        let palette_focus_handle = cx.focus_handle();
        Self {
            tabs: vec![WorkspaceTab {
                tab_id: 1,
                root: PaneTree::Leaf(first_term.clone()),
                active_terminal: first_term,
                is_ssh: false,
                title: "well #1".into(),
                ssh_target: None,
            }],
            active_tab: 0,
            settings,
            settings_view,
            ssh_engine: SshEngine::new(),
            ssh_state: TheiaSshState::default(),
            ssh_focus_handle,
            palette_open: false,
            palette_query: String::new(),
            palette_selected_idx: 0,
            palette_focus_handle,
            next_tab_id: 2,
            tunnel_sessions: std::collections::HashMap::new(),
        }
    }

    fn sync_modal_open_flag(&self, cx: &mut Context<Self>) {
        let settings_open = self.settings.read(cx).settings_open;
        let is_open = self.palette_open || self.ssh_state.open || settings_open;
        self.settings.update(cx, |s, _| {
            s.modal_open = is_open;
        });
    }

    fn netboot_command(&self) -> Result<String, String> {
        let quote = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
        self.ssh_state
            .pxe_server_ip
            .parse::<std::net::Ipv4Addr>()
            .map_err(|_| "Choose a valid interface IPv4 address")?;
        let http_port = self
            .ssh_state
            .pxe_http_port
            .parse::<u16>()
            .map_err(|_| "Choose a valid HTTP port")?;
        let bootfile = self.ssh_state.pxe_bootfile.trim();
        if bootfile.is_empty()
            || bootfile.contains('/')
            || bootfile.contains('\\')
            || bootfile.contains("..")
            || bootfile.chars().any(|ch| ch.is_control())
        {
            return Err("Choose a safe PXE bootfile name".into());
        }
        let mode = if self.ssh_state.pxe_mode == PxeServerMode::ProxyDhcp {
            "proxy"
        } else {
            "standalone"
        };
        let range = if mode == "standalone" {
            format!(" --range {}", quote(&self.ssh_state.boot_lease_range))
        } else {
            String::new()
        };
        Ok(format!(
            "sudo {} serve --output {} --bind-ip {} --mode {mode}{range} --http-port {http_port} --bootfile {}",
            Self::boot_companion()?,
            quote(&Self::boot_output().to_string_lossy()),
            quote(&self.ssh_state.pxe_server_ip),
            quote(bootfile)
        ))
    }
    fn boot_output() -> std::path::PathBuf {
        well_ipc::runtime::socket_path()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("agentos")
    }

    fn boot_companion() -> Result<String, String> {
        fn quote(s: &str) -> String {
            format!("'{}'", s.replace('\'', "'\\''"))
        }
        let executable = std::env::current_exe().map_err(|e| e.to_string())?;
        let companion = executable
            .parent()
            .ok_or("Missing executable directory")?
            .join("well-boot");
        if companion.is_file() {
            return Ok(quote(&companion.to_string_lossy()));
        }
        if cfg!(debug_assertions) {
            let dev = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/debug/well-boot");
            if dev.is_file() {
                return Ok(quote(&dev.to_string_lossy()));
            }
        }

        Err("The well-boot companion is missing; rebuild the Well app bundle".into())
    }

    fn render_agentos_boot(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.settings.read(cx).theme.clone();
        let output = Self::boot_output();
        let artifact = output.join("manifest.json");
        let manifest = std::fs::read(&artifact)
            .ok()
            .and_then(|raw| serde_json::from_slice::<serde_json::Value>(&raw).ok());
        let mut panel = div().flex().flex_col().gap_3().p_4().bg(theme.bg).text_color(theme.fg)
            .child(div().text_lg().font_weight(FontWeight::BOLD).child("◈ AgentOS · Boot Engine"))
            .child(div().text_sm().child("Build a measured x86_64 EFI payload. Boot it locally, export it, or serve it to your network."));
        for (id, label, value, field) in [
            (
                "boot-source",
                "AgentOS source checkout",
                self.ssh_state.boot_source.clone(),
                SshConsoleInputField::BootSource,
            ),
            (
                "boot-ip",
                "Network interface IPv4",
                self.ssh_state.pxe_server_ip.clone(),
                SshConsoleInputField::PxeServerIp,
            ),
            (
                "boot-range",
                "Standalone lease range · START,END",
                self.ssh_state.boot_lease_range.clone(),
                SshConsoleInputField::BootLeaseRange,
            ),
        ] {
            panel = panel.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xs().child(label))
                    .child(
                        div()
                            .id(id)
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .border_1()
                            .border_color(if self.ssh_state.active_input == field {
                                theme.border_active
                            } else {
                                theme.border_inactive
                            })
                            .bg(theme.tab_active_bg)
                            .cursor(CursorStyle::IBeam)
                            .child(if value.is_empty() {
                                "Click to enter…".to_string()
                            } else {
                                value
                            })
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.ssh_state.active_input = field;
                                window.focus(&view.ssh_focus_handle);
                                cx.notify();
                            })),
                    ),
            );
        }
        panel = panel.child(
            div()
                .id("boot-mode")
                .px_3()
                .py_2()
                .rounded_md()
                .bg(theme.tab_active_bg)
                .cursor(CursorStyle::PointingHand)
                .child(format!(
                    "Mode: {}",
                    match self.ssh_state.pxe_mode {
                        PxeServerMode::ProxyDhcp => "ProxyDHCP · existing router",
                        PxeServerMode::StandaloneDhcp => "Standalone · isolated network",
                    }
                ))
                .on_click(cx.listener(|view, _, _, cx| {
                    view.ssh_state.pxe_mode = match view.ssh_state.pxe_mode {
                        PxeServerMode::ProxyDhcp => PxeServerMode::StandaloneDhcp,
                        PxeServerMode::StandaloneDhcp => PxeServerMode::ProxyDhcp,
                    };
                    cx.notify();
                })),
        );
        let mut buttons = div().flex().flex_wrap().gap_2();
        for (id, label, operation) in [
            ("agentos-build", "Build & Export", "build"),
            ("agentos-run", "Boot QEMU", "run"),
            ("agentos-pxe-test", "Test PXE in QEMU", "network"),
            ("agentos-serve", "Start Netboot…", "serve"),
            ("agentos-monitor", "AgentOS Monitor", "monitor"),
            ("agentos-attest", "PYTHIA Attest", "attest"),
            ("agentos-status", "Kernel Status", "status"),
        ] {
            buttons = buttons.child(
                div()
                    .id(id)
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(theme.tab_active_bg)
                    .border_1()
                    .border_color(theme.border_active)
                    .cursor(CursorStyle::PointingHand)
                    .child(label)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        let quote = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
                        if matches!(operation, "monitor" | "attest" | "status") {
                            let src = view.ssh_state.boot_source.trim();
                            if src.is_empty() {
                                view.ssh_state.status_message =
                                    Some("Choose the AgentOS source checkout first".into());
                                cx.notify();
                                return;
                            }
                            let manifest_path = std::path::Path::new(src).join("Cargo.toml");
                            let command = format!(
                                "cargo run --manifest-path {} -p trismegistus-cli -- {operation}",
                                quote(&manifest_path.to_string_lossy())
                            );
                            view.dispatch_command_to_split_pane(&command, window, cx);
                            return;
                        }
                        let companion = match Self::boot_companion() {
                            Ok(c) => c,
                            Err(e) => {
                                view.ssh_state.status_message = Some(e);
                                cx.notify();
                                return;
                            }
                        };
                        let output = quote(&Self::boot_output().to_string_lossy());
                        let args = match operation {
                            "build" => {
                                if view.ssh_state.boot_source.trim().is_empty() {
                                    view.ssh_state.status_message =
                                        Some("Choose the AgentOS source checkout first".into());
                                    cx.notify();
                                    return;
                                }
                                format!(
                                    "build --source {} --output {output}",
                                    quote(&view.ssh_state.boot_source)
                                )
                            }
                            "run" => format!("run --output {output}"),
                            "network" => format!("run --network --output {output}"),
                            _ => {
                                if view
                                    .ssh_state
                                    .pxe_server_ip
                                    .parse::<std::net::Ipv4Addr>()
                                    .is_err()
                                {
                                    view.ssh_state.status_message =
                                        Some("Enter a valid local interface IPv4 address".into());
                                    cx.notify();
                                    return;
                                }
                                let mode = match view.ssh_state.pxe_mode {
                                    PxeServerMode::ProxyDhcp => "proxy",
                                    PxeServerMode::StandaloneDhcp => "standalone",
                                };
                                let range = if mode == "standalone" {
                                    format!(" --range {}", quote(&view.ssh_state.boot_lease_range))
                                } else {
                                    String::new()
                                };
                                let http_port = match view.ssh_state.pxe_http_port.parse::<u16>() {
                                    Ok(port) => port,
                                    Err(_) => {
                                        view.ssh_state.status_message =
                                            Some("Enter a valid HTTP port".into());
                                        cx.notify();
                                        return;
                                    }
                                };
                                let bootfile = view.ssh_state.pxe_bootfile.trim();
                                if bootfile.is_empty()
                                    || bootfile.contains('/')
                                    || bootfile.contains('\\')
                                    || bootfile.contains("..")
                                    || bootfile.chars().any(|ch| ch.is_control())
                                {
                                    view.ssh_state.status_message =
                                        Some("Enter a safe PXE bootfile name".into());
                                    cx.notify();
                                    return;
                                }
                                format!(
                                    "serve --output {output} --bind-ip {} --mode {mode}{range} --http-port {http_port} --bootfile {}",
                                    quote(&view.ssh_state.pxe_server_ip),
                                    quote(bootfile)
                                )
                            }
                        };
                        let command = if operation == "serve" {
                            format!("sudo {companion} {args}")
                        } else {
                            format!("{companion} {args}")
                        };
                        view.dispatch_command_to_split_pane(&command, window, cx);
                    })),
            );
        }
        panel.child(buttons)
            .child(div().text_xs().child(format!("Artifacts: {}",output.display())))
            .child(div().text_sm().child(manifest.and_then(|m|m["kernel_sha384"].as_str().map(|h|format!("Last build · SHA-384 {h}"))).unwrap_or_else(||"No exported AgentOS build yet".into())))
            .child(div().text_xs().child("Builds and QEMU tests stay local. Netboot asks for sudo in the new pane; Ctrl+C stops it. QEMU PXE uses an isolated built-in DHCP/TFTP backend. ARM64 and hardware attestation are unverified."))
    }

    fn toggle_command_palette(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        self.palette_open = !self.palette_open;
        if self.palette_open {
            self.ssh_state.open = false;
            self.settings.update(cx, |s, _| {
                s.settings_open = false;
            });
            self.palette_selected_idx = 0;
            window.focus(&self.palette_focus_handle);
        } else {
            let focus = self.tabs[self.active_tab]
                .active_terminal
                .read(cx)
                .focus_handle
                .clone();
            window.focus(&focus);
        }
        self.sync_modal_open_flag(cx);
        cx.notify();
    }

    fn toggle_settings_modal(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let now_open = !self.settings.read(cx).settings_open;
        self.settings.update(cx, |s, _| {
            s.settings_open = now_open;
        });
        if now_open {
            self.ssh_state.open = false;
            self.palette_open = false;
            let focus = self.settings_view.read(cx).focus_handle.clone();
            window.focus(&focus);
        } else {
            let focus = self.tabs[self.active_tab]
                .active_terminal
                .read(cx)
                .focus_handle
                .clone();
            window.focus(&focus);
        }
        self.sync_modal_open_flag(cx);
        cx.notify();
    }

    fn execute_palette_action(
        &mut self,
        action_id: &str,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        self.palette_open = false;
        self.palette_query.clear();
        self.palette_selected_idx = 0;
        self.sync_modal_open_flag(cx);
        match action_id {
            "well::OpenSettings" | "settings::OpenSettings" => {
                self.toggle_settings_modal(window, cx);
            }
            "well::OpenCommandPalette" | "workspace::OpenCommandPalette" => {
                self.toggle_command_palette(window, cx);
            }
            "panes::SplitHorizontal" => {
                self.split_active_pane(SplitDirection::Horizontal, window, cx);
            }
            "panes::SplitVertical" => {
                self.split_active_pane(SplitDirection::Vertical, window, cx);
            }
            "panes::FocusNextPane" => {
                self.focus_next_pane(window, cx);
            }
            "panes::ClosePane" => {
                self.close_active_pane(window, cx);
            }
            "panes::NewTab" | "workspace::NewTab" => {
                self.add_tab(window, cx);
            }
            "theia::OpenSshManager" => {
                self.toggle_ssh_manager(window, cx);
            }
            "theia::OpenPortForwarding" => {
                self.ssh_state.section = SshConsoleSection::PortForwarding;
                self.ssh_state.open = true;
                window.focus(&self.ssh_focus_handle);
                self.sync_modal_open_flag(cx);
            }
            "theia::OpenKeyServerVault" => {
                self.ssh_state.section = SshConsoleSection::KeyVault;
                self.ssh_state.open = true;
                window.focus(&self.ssh_focus_handle);
                self.sync_modal_open_flag(cx);
            }
            "theia::OpenPxeBootloader" => {
                self.ssh_state.section = SshConsoleSection::PxeAndBootloader;
                self.ssh_state.open = true;
                window.focus(&self.ssh_focus_handle);
                self.sync_modal_open_flag(cx);
            }
            "theia::OpenSmbShares" => {
                self.ssh_state.section = SshConsoleSection::SmbShares;
                self.ssh_state.open = true;
                window.focus(&self.ssh_focus_handle);
                self.sync_modal_open_flag(cx);
            }
            "theia::OpenNetworkTools" => {
                self.ssh_state.section = SshConsoleSection::NetworkTools;
                self.ssh_state.open = true;
                self.spawn_net_probe(NetProbeKind::Refresh, cx);
                window.focus(&self.ssh_focus_handle);
                self.sync_modal_open_flag(cx);
            }
            "theia::SshSplitRight" => {
                let first_host = self.settings.read(cx).ssh_profiles.first().cloned();
                if let Some(mut p) = first_host {
                    p.forward_caduceus_ipc = self.ssh_state.forward_caduceus_ipc;
                    let lookup = if p.host.hostname.trim().is_empty() {
                        &p.host.name
                    } else {
                        &p.host.hostname
                    };
                    let base = self.ssh_engine.resolve_target(lookup);
                    let target = p.build_target(base);
                    self.connect_ssh_with_mode(
                        target,
                        Some(p),
                        Some(SplitDirection::Horizontal),
                        window,
                        cx,
                    );
                } else {
                    self.toggle_ssh_manager(window, cx);
                }
            }
            "pythia::ToggleCopilot" => {
                let active_term = self.tabs[self.active_tab].active_terminal.clone();
                active_term.update(cx, |term, cx| {
                    term.pythia.active = !term.pythia.active;
                    cx.notify();
                });
                window.focus(&active_term.read(cx).focus_handle);
            }
            "mneme::ToggleInlineEditor" => {
                let term = self.active_terminal(window, cx);
                term.update(cx, |term, cx| {
                    term.mneme_active = !term.mneme_active;
                    cx.notify();
                });
                window.focus(&term.read(cx).focus_handle);
            }
            "mneme::ExpandOrNextSnippetPlaceholder" | "mneme::ExpandSnippet" => {
                let term = self.active_terminal(window, cx);
                term.update(cx, |term, cx| {
                    term.mneme_active = true;
                    let snippets = term.settings.read(cx).snippets.clone();
                    let is_ssh = term.ssh_profile.is_some();
                    let _ = term
                        .mneme_editor
                        .expand_or_advance_snippet(&snippets, is_ssh);
                    cx.notify();
                });
                window.focus(&term.read(cx).focus_handle);
            }
            "mneme::OpenSnippetPicker" => {
                self.settings_view.update(cx, |view, cx| {
                    view.active_section = SettingsSection::SnippetsWorkflows;
                    cx.notify();
                });
                self.toggle_settings_modal(window, cx);
            }
            "mneme::ForceExecuteUnsafeCommand" | "mneme::ForceExecuteUnsafe" => {
                let active_term = self.active_terminal(window, cx);
                active_term.update(cx, |term, cx| term.submit_mneme(true, cx));
                window.focus(&active_term.read(cx).focus_handle);
            }
            "terminal::ToggleLineNumbers" | "well::ToggleLineNumbers" => {
                self.settings.update(cx, |s, cx| {
                    s.show_line_numbers = !s.show_line_numbers;
                    let _ = s.save_to_disk();
                    cx.notify();
                });
                let active_term = self.tabs[self.active_tab].active_terminal.clone();
                window.focus(&active_term.read(cx).focus_handle);
            }
            "well::Quit" | "workspace::Quit" => {
                cx.quit();
            }
            _ => {}
        }
        cx.notify();
    }

    fn toggle_ssh_manager(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        self.ssh_state.open = !self.ssh_state.open;
        if self.ssh_state.open {
            self.palette_open = false;
            self.settings.update(cx, |s, _| {
                s.settings_open = false;
            });
            window.focus(&self.ssh_focus_handle);
        } else {
            let focus = self.tabs[self.active_tab]
                .active_terminal
                .read(cx)
                .focus_handle
                .clone();
            window.focus(&focus);
        }
        self.sync_modal_open_flag(cx);
        cx.notify();
    }

    fn connect_ssh(
        &mut self,
        target: SshTarget,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let mut profile = TheiaSshProfile::from_host(SshHostConfig {
            name: target.destination.clone(),
            hostname: target.destination.clone(),
            user: target.user.clone(),
            port: target.port,
            identity_file: target.identity_file.clone(),
            proxy_jump: target.proxy_jump.clone(),
            forward_agent: false,
            options: std::collections::HashMap::new(),
        });
        profile.forward_caduceus_ipc = self.ssh_state.forward_caduceus_ipc;
        let hydrated_target = profile.build_target(target);
        self.connect_ssh_with_mode(hydrated_target, Some(profile), None, window, cx);
    }

    fn connect_ssh_with_mode(
        &mut self,
        target: SshTarget,
        profile: Option<TheiaSshProfile>,
        split_direction: Option<SplitDirection>,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let target_clone = target.clone();
        let settings = self.settings.clone();
        match TerminalView::spawn_ssh_pty(&target) {
            Ok((pty, rx, astraea, cwd)) => {
                let new_term = cx.new(|cx| {
                    TerminalView::from_pty(cx, settings, pty, rx, astraea, cwd)
                        .with_ssh_profile(profile)
                });

                if let Some(dir) = split_direction {
                    let target_leaf = self.active_terminal(window, cx);
                    let tab = &mut self.tabs[self.active_tab];
                    tab.root.split(&target_leaf, new_term.clone(), dir);
                    tab.active_terminal = new_term.clone();
                    tab.is_ssh = true;
                    self.ssh_engine.register_session(tab.tab_id, target_clone);
                } else {
                    let tab_id = self.next_tab_id;
                    self.next_tab_id += 1;

                    let title = match &target_clone.user {
                        Some(user) => format!("🌐 {}@{}", user, target_clone.destination),
                        None => format!("🌐 {}", target_clone.destination),
                    };

                    self.ssh_engine
                        .register_session(tab_id, target_clone.clone());

                    self.tabs.push(WorkspaceTab {
                        tab_id,
                        root: PaneTree::Leaf(new_term.clone()),
                        active_terminal: new_term.clone(),
                        is_ssh: true,
                        title,
                        ssh_target: Some(target_clone),
                    });

                    self.active_tab = self.tabs.len() - 1;
                }

                self.ssh_state.open = false;
                self.ssh_state.status_message = None;
                self.sync_modal_open_flag(cx);

                let focus = new_term.read(cx).focus_handle.clone();
                window.focus(&focus);
                cx.notify();
            }
            Err(err) => {
                self.ssh_state.status_message = Some(format!("SSH spawn failure: {err}"));
                cx.notify();
            }
        }
    }

    fn close_tab(&mut self, index: usize, window: &mut gpui::Window, cx: &mut Context<Self>) {
        if index < self.tabs.len() {
            let tab = self.tabs.remove(index);
            if tab.is_ssh {
                self.ssh_engine.remove_session(tab.tab_id);
            }
            if self.tabs.is_empty() {
                let new_term = cx.new(|cx| TerminalView::new(cx, self.settings.clone()));
                let tab_id = self.next_tab_id;
                self.next_tab_id += 1;
                self.tabs.push(WorkspaceTab {
                    tab_id,
                    root: PaneTree::Leaf(new_term.clone()),
                    active_terminal: new_term,
                    is_ssh: false,
                    title: format!("well #{tab_id}"),
                    ssh_target: None,
                });
                self.active_tab = 0;
            } else if self.active_tab >= self.tabs.len() {
                self.active_tab = self.tabs.len() - 1;
            }
            let focus = self.tabs[self.active_tab]
                .active_terminal
                .read(cx)
                .focus_handle
                .clone();
            window.focus(&focus);
            cx.notify();
        }
    }

    fn active_terminal(
        &self,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalView> {
        let tab = &self.tabs[self.active_tab];
        if let Some(focused) = Self::find_focused_terminal(&tab.root, window, cx) {
            focused
        } else {
            tab.active_terminal.clone()
        }
    }

    fn find_focused_terminal(
        tree: &PaneTree,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<TerminalView>> {
        match tree {
            PaneTree::Leaf(term) => {
                if term.read(cx).focus_handle.is_focused(window) {
                    Some(term.clone())
                } else {
                    None
                }
            }
            PaneTree::Split { first, second, .. } => Self::find_focused_terminal(first, window, cx)
                .or_else(|| Self::find_focused_terminal(second, window, cx)),
        }
    }

    fn split_active_pane(
        &mut self,
        direction: SplitDirection,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let new_term = cx.new(|cx| TerminalView::new(cx, self.settings.clone()));
        let target = self.active_terminal(window, cx);

        let tab = &mut self.tabs[self.active_tab];
        tab.root.split(&target, new_term.clone(), direction);
        tab.active_terminal = new_term.clone();

        let focus = new_term.read(cx).focus_handle.clone();
        window.focus(&focus);
        cx.notify();
    }

    fn start_tunnel(
        &mut self,
        tunnel: &SshTunnelEntry,
        destination: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if destination.trim().is_empty() {
            self.ssh_state.status_message = Some("Enter the SSH destination first".into());
            cx.notify();
            return;
        }
        let key = tunnel.build_ssh_command(destination);
        let forwarding = if tunnel.kind == SshTunnelKind::Dynamic {
            tunnel.local_listen.clone()
        } else {
            format!("{}:{}", tunnel.local_listen, tunnel.remote_target)
        };
        let target = SshTarget {
            destination: destination.trim().into(),
            extra_args: vec![
                "-N".into(),
                "-o".into(),
                "ExitOnForwardFailure=yes".into(),
                tunnel.kind.ssh_flag().into(),
                forwarding,
            ],
            ..Default::default()
        };
        match TerminalView::spawn_ssh_pty(&target) {
            Ok((pty, rx, astraea, cwd)) => {
                let term = cx.new(|cx| {
                    TerminalView::from_pty(cx, self.settings.clone(), pty, rx, astraea, cwd)
                });
                let active = self.active_terminal(window, cx);
                let tab = &mut self.tabs[self.active_tab];
                tab.root
                    .split(&active, term.clone(), SplitDirection::Horizontal);
                tab.active_terminal = term.clone();
                self.tunnel_sessions.insert(key, term.downgrade());
                self.ssh_state.open = false;
                self.sync_modal_open_flag(cx);
                window.focus(&term.read(cx).focus_handle);
                cx.notify();
            }
            Err(e) => {
                self.ssh_state.status_message = Some(format!("SSH tunnel failed to start: {e}"));
                cx.notify();
            }
        }
    }
    fn dispatch_command_to_split_pane(
        &mut self,
        cmd: &str,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        self.split_active_pane(SplitDirection::Horizontal, window, cx);
        self.ssh_state.open = false;
        self.sync_modal_open_flag(cx);
        let term = self.tabs[self.active_tab].active_terminal.clone();
        let payload = format!("{cmd}\r");
        let pty = term.read(cx).pty.clone();
        if let Ok(mut writer) = pty.writer.lock() {
            use std::io::Write;
            let _ = writer.write_all(payload.as_bytes());
        }
        cx.notify();
    }

    fn close_active_pane(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let target = self.active_terminal(window, cx);
        let tab = &mut self.tabs[self.active_tab];

        if matches!(&tab.root, PaneTree::Leaf(term) if term == &target) {
            self.close_tab(self.active_tab, window, cx);
        } else {
            tab.root.close(&target);
            tab.active_terminal = tab.root.first_leaf();
            let focus = self.tabs[self.active_tab]
                .active_terminal
                .read(cx)
                .focus_handle
                .clone();
            window.focus(&focus);
            cx.notify();
        }
    }

    fn add_tab(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let new_term = cx.new(|cx| TerminalView::new(cx, self.settings.clone()));
        let tab_id = self.next_tab_id;
        self.next_tab_id += 1;
        let count = self.tabs.len() + 1;
        self.tabs.push(WorkspaceTab {
            tab_id,
            root: PaneTree::Leaf(new_term.clone()),
            active_terminal: new_term.clone(),
            is_ssh: false,
            title: format!("well #{count}"),
            ssh_target: None,
        });
        self.active_tab = self.tabs.len() - 1;
        let focus = new_term.read(cx).focus_handle.clone();
        window.focus(&focus);
        cx.notify();
    }

    fn focus_next_pane(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let target = self.active_terminal(window, cx);
        let tab = &mut self.tabs[self.active_tab];
        let leaves = tab.root.all_leaves();
        if leaves.is_empty() {
            return;
        }
        let mut next_idx = 0;
        for (i, leaf) in leaves.iter().enumerate() {
            if leaf == &target {
                next_idx = (i + 1) % leaves.len();
                break;
            }
        }

        let next_term = &leaves[next_idx];
        tab.active_terminal = next_term.clone();
        window.focus(&next_term.read(cx).focus_handle);
        cx.notify();
    }

    fn save_current_ssh_draft(&mut self, cx: &mut Context<Self>) {
        match self.ssh_state.host_draft.to_profile() {
            Ok(profile) => {
                let saved_name = profile.host.name.clone();
                let editing_idx = self.ssh_state.host_draft.editing_index;
                self.settings.update(cx, |s, cx| {
                    if let Some(idx) = editing_idx {
                        if idx < s.ssh_profiles.len() {
                            s.ssh_profiles[idx] = profile;
                        } else {
                            s.ssh_profiles.push(profile);
                        }
                    } else if let Some(existing) = s
                        .ssh_profiles
                        .iter_mut()
                        .find(|p| p.host.name == profile.host.name)
                    {
                        *existing = profile;
                    } else {
                        s.ssh_profiles.push(profile);
                    }
                    let _ = s.save_to_disk();
                    cx.notify();
                });
                self.ssh_state.status_message = Some(format!(
                    "✓ Saved SSH host profile '{}' to ~/.config/well/operator_settings.toml",
                    saved_name
                ));
                cx.notify();
            }
            Err(err) => {
                self.ssh_state.status_message = Some(format!("⚠ {err}"));
                cx.notify();
            }
        }
    }

    fn render_ssh_modal(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.settings.read(cx).theme.clone();
        let saved_profiles = self.settings.read(cx).ssh_profiles.clone();
        let ssh_tunnels = self.settings.read(cx).ssh_tunnels.clone();
        let config_hosts = self.ssh_engine.list_hosts();
        let sessions = self.ssh_engine.sessions_snapshot();
        let active_count = sessions.len();

        let section = self.ssh_state.section;
        let server_subtab = self.ssh_state.server_subtab;
        let active_input = self.ssh_state.active_input;
        let search_filter = self.ssh_state.search_filter.clone();
        let filter_lower = search_filter.to_lowercase();
        let status_message = self.ssh_state.status_message.clone();
        let draft = self.ssh_state.host_draft.clone();

        let filtered_saved: Vec<(usize, TheiaSshProfile)> = saved_profiles
            .iter()
            .cloned()
            .enumerate()
            .filter(|(_, p)| {
                if filter_lower.is_empty() {
                    true
                } else {
                    p.host.name.to_lowercase().contains(&filter_lower)
                        || p.host.hostname.to_lowercase().contains(&filter_lower)
                        || p.host
                            .user
                            .as_deref()
                            .unwrap_or("")
                            .to_lowercase()
                            .contains(&filter_lower)
                }
            })
            .collect();

        let filtered_config: Vec<SshHostConfig> = config_hosts
            .into_iter()
            .filter(|h| {
                if filter_lower.is_empty() {
                    true
                } else {
                    h.name.to_lowercase().contains(&filter_lower)
                        || h.hostname.to_lowercase().contains(&filter_lower)
                        || h.user
                            .as_deref()
                            .unwrap_or("")
                            .to_lowercase()
                            .contains(&filter_lower)
                }
            })
            .take(15)
            .collect();

        let rail_sections = [
            (
                SshConsoleSection::HostEditor,
                ">_",
                "SSH Host Editor & Terminal",
            ),
            (
                SshConsoleSection::SmbShares,
                "📁",
                "SMB / CIFS Network Shares & Mounts",
            ),
            (
                SshConsoleSection::PortForwarding,
                "🖧",
                "Visual Port Forwarding & Tunnels",
            ),
            (
                SshConsoleSection::PxeAndBootloader,
                "</>",
                "PXE / ProxyDHCP & Custom UEFI Bootloader",
            ),
            (SshConsoleSection::KeyVault, "🔑", "Local SSH Key Vault"),
            (
                SshConsoleSection::ServerAndAgentHub,
                "⇄",
                "SSH Server Hosting & SSH Agent Hub",
            ),
            (
                SshConsoleSection::NetworkTools,
                "📡",
                "Networking Tools (Port Scan, ARP, WoL)",
            ),
            (
                SshConsoleSection::PeerSharing,
                "⇄",
                "LAN Peer Discovery & Sharing",
            ),
        ];

        let mut icon_rail = div()
            .w(px(50.0))
            .h_full()
            .bg(theme.tab_inactive_bg)
            .border_r_1()
            .border_color(theme.border_inactive)
            .py_3()
            .flex()
            .flex_col()
            .items_center()
            .justify_between();

        let mut rail_top = div().flex().flex_col().items_center().gap_2();
        for (sec, icon, _tip) in rail_sections {
            let is_active = section == sec;
            rail_top = rail_top.child(
                div()
                    .id(("ssh-rail", sec as usize))
                    .w(px(34.0))
                    .h(px(34.0))
                    .rounded_lg()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor(gpui::CursorStyle::PointingHand)
                    .bg(if is_active {
                        theme.tab_active_bg
                    } else {
                        gpui::rgba(0x00000000)
                    })
                    .border_1()
                    .border_color(if is_active {
                        theme.border_active
                    } else {
                        gpui::rgba(0x00000000)
                    })
                    .text_color(if is_active {
                        theme.border_active
                    } else {
                        theme.fg
                    })
                    .text_sm()
                    .font_weight(gpui::FontWeight::BOLD)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.ssh_state.section = sec;
                        if sec == SshConsoleSection::NetworkTools {
                            view.spawn_net_probe(NetProbeKind::Refresh, cx);
                        }
                        window.focus(&view.ssh_focus_handle);
                        cx.notify();
                    }))
                    .child(icon),
            );
        }
        icon_rail = icon_rail.child(rail_top).child(
            div()
                .id("ssh-rail-orb")
                .w(px(34.0))
                .h(px(34.0))
                .rounded_full()
                .bg(theme.tab_active_bg)
                .border_1()
                .border_color(theme.border_active)
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .text_color(rgb(0x38bdf8))
                .cursor(gpui::CursorStyle::PointingHand)
                .on_click(cx.listener(|view, _, window, cx| {
                    view.toggle_ssh_manager(window, cx);
                }))
                .child("❖"),
        );

        let search_focused = active_input == SshConsoleInputField::SidebarSearch;
        let mut hosts_sidebar = div()
            .w(relative(0.24))
            .min_w(px(250.0))
            .max_w(px(380.0))
            .h_full()
            .flex_shrink_0()
            .bg(theme.tab_inactive_bg)
            .border_r_1()
            .border_color(theme.border_inactive)
            .p_3()
            .flex()
            .flex_col()
            .gap_2p5()
            .overflow_hidden()
            .child(
                div()
                    .id("ssh-sidebar-search")
                    .px_2p5()
                    .py_1p5()
                    .rounded_md()
                    .bg(theme.bg)
                    .border_1()
                    .border_color(if search_focused {
                        theme.border_active
                    } else {
                        theme.border_inactive
                    })
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .cursor(gpui::CursorStyle::IBeam)
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.ssh_state.active_input = SshConsoleInputField::SidebarSearch;
                        window.focus(&view.ssh_focus_handle);
                        cx.notify();
                    }))
                    .child(div().text_xs().text_color(rgb(0x64748b)).child("🔍"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(if search_filter.is_empty() {
                                rgb(0x64748b)
                            } else {
                                theme.fg
                            })
                            .child(if search_filter.is_empty() {
                                if search_focused {
                                    "│".to_string()
                                } else {
                                    "Search hosts, IPs, tags...".to_string()
                                }
                            } else if search_focused {
                                format!("{search_filter}│")
                            } else {
                                search_filter.clone()
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .items_start()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(theme.fg)
                            .child("SERVERS & CLUSTERS"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .id("ssh-sidebar-reload")
                                    .px_2()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(theme.tab_active_bg)
                                    .border_1()
                                    .border_color(theme.border_inactive)
                                    .text_xs()
                                    .text_color(theme.fg)
                                    .cursor(gpui::CursorStyle::PointingHand)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.ssh_engine.reload();
                                        window.focus(&view.ssh_focus_handle);
                                        view.ssh_state.status_message =
                                            Some("🔄 Reloaded ~/.ssh/config & host profiles.".to_string());
                                        cx.notify();
                                    }))
                                    .child("⚙ Manage"),
                            )
                            .child(
                                div()
                                    .id("ssh-sidebar-add-btn")
                                    .px_2()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(theme.border_active)
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(theme.bg)
                                    .cursor(gpui::CursorStyle::PointingHand)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.ssh_state.section = SshConsoleSection::HostEditor;
                                        view.ssh_state.host_draft = SshHostEditorDraft::new_blank();
                                        view.ssh_state.active_input = SshConsoleInputField::HostName;
                                        window.focus(&view.ssh_focus_handle);
                                        view.ssh_state.status_message = Some(
                                            "Creating new SSH host profile — fill fields on the right and click Save Host.".to_string(),
                                        );
                                        cx.notify();
                                    }))
                                    .child("+ Add"),
                            ),
                    ),
            );

        let mut scroll_trees = div()
            .id("ssh-sidebar-scroll")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_2()
            .overflow_y_scroll();

        scroll_trees = scroll_trees.child(
            div()
                .flex()
                .flex_row()
                .justify_between()
                .items_center()
                .pt_1()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(theme.fg)
                        .child("⌄ Saved hosts"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(0x64748b))
                        .child(format!("{}", filtered_saved.len())),
                ),
        );

        let mut saved_list = div().flex().flex_col().gap_1p5();
        for (orig_idx, prof) in &filtered_saved {
            let idx_val = *orig_idx;
            let hname = prof.host.name.clone();
            let user_str = prof.host.user.clone().unwrap_or_else(|| "root".to_string());
            let subline = format!("{}@{}:{}", user_str, prof.host.hostname, prof.host.port);
            let is_editing = self.ssh_state.host_draft.editing_index == Some(idx_val)
                && section == SshConsoleSection::HostEditor;
            let prof_edit = prof.clone();
            let prof_card = prof.clone();
            let prof_connect = prof.clone();
            let prof_split = prof.clone();

            saved_list = saved_list.child(
                div()
                    .id(("saved-ssh-card", idx_val))
                    .w_full()
                    .min_w_0()
                    .flex_shrink_0()
                    .p_2()
                    .rounded_md()
                    .bg(if is_editing {
                        rgb(0x17253b)
                    } else {
                        rgb(0x131b2c)
                    })
                    .border_1()
                    .border_color(if is_editing {
                        theme.border_active
                    } else {
                        theme.border_inactive
                    })
                    .cursor(gpui::CursorStyle::PointingHand)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.ssh_state.section = SshConsoleSection::HostEditor;
                        view.ssh_state.host_draft =
                            SshHostEditorDraft::from_profile(Some(idx_val), &prof_card);
                        view.ssh_state.active_input = SshConsoleInputField::HostHostname;
                        window.focus(&view.ssh_focus_handle);
                        cx.notify();
                    }))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .items_start()
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(rgb(0xf1f5f9))
                                    .child(hname),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .id(("edit-saved-ssh", idx_val))
                                            .text_xs()
                                            .text_color(theme.fg)
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(move |view, _, window, cx| {
                                                view.ssh_state.section =
                                                    SshConsoleSection::HostEditor;
                                                view.ssh_state.host_draft =
                                                    SshHostEditorDraft::from_profile(
                                                        Some(idx_val),
                                                        &prof_edit,
                                                    );
                                                view.ssh_state.active_input =
                                                    SshConsoleInputField::HostHostname;
                                                window.focus(&view.ssh_focus_handle);
                                                cx.notify();
                                            }))
                                            .child("✏"),
                                    )
                                    .child(
                                        div()
                                            .id(("del-saved-ssh", idx_val))
                                            .text_xs()
                                            .text_color(rgb(0xf87171))
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.settings.update(cx, |s, cx| {
                                                    if idx_val < s.ssh_profiles.len() {
                                                        s.ssh_profiles.remove(idx_val);
                                                        let _ = s.save_to_disk();
                                                        cx.notify();
                                                    }
                                                });
                                                if view.ssh_state.host_draft.editing_index
                                                    == Some(idx_val)
                                                {
                                                    view.ssh_state.host_draft =
                                                        SshHostEditorDraft::new_blank();
                                                }
                                                cx.notify();
                                            }))
                                            .child("🗑"),
                                    )
                                    .child(
                                        div()
                                            .id(("split-saved-ssh", idx_val))
                                            .px_1p5()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(theme.border_inactive)
                                            .text_size(px(10.0))
                                            .text_color(rgb(0x38bdf8))
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(move |view, _, window, cx| {
                                                let p = prof_split.clone();
                                                let base = view
                                                    .ssh_engine
                                                    .resolve_target(&p.host.hostname);
                                                let target = p.build_target(base);
                                                view.connect_ssh_with_mode(
                                                    target,
                                                    Some(p),
                                                    Some(SplitDirection::Horizontal),
                                                    window,
                                                    cx,
                                                );
                                            }))
                                            .child("◫ Split"),
                                    )
                                    .child(
                                        div()
                                            .id(("conn-saved-ssh", idx_val))
                                            .px_1p5()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(gpui::rgba(0x06b6d422))
                                            .border_1()
                                            .border_color(theme.border_active)
                                            .text_size(px(10.0))
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .text_color(rgb(0x22d3ee))
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(move |view, _, window, cx| {
                                                let p = prof_connect.clone();
                                                let base = view
                                                    .ssh_engine
                                                    .resolve_target(&p.host.hostname);
                                                let target = p.build_target(base);
                                                view.connect_ssh_with_mode(
                                                    target,
                                                    Some(p),
                                                    None,
                                                    window,
                                                    cx,
                                                );
                                            }))
                                            .child("↗ Connect"),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_family("OpenDyslexic Nerd Font")
                            .text_color(rgb(0x64748b))
                            .child(subline),
                    ),
            );
        }
        scroll_trees = scroll_trees.child(saved_list);

        scroll_trees = scroll_trees.child(
            div()
                .flex()
                .flex_row()
                .justify_between()
                .items_center()
                .pt_2()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(rgb(0x22d3ee))
                        .child("⌄ 📁 OpenSSH Config"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(0x64748b))
                        .child(format!("{}", filtered_config.len())),
                ),
        );

        let mut cfg_list = div().flex().flex_col().gap_1p5();
        for (cidx, host_cfg) in filtered_config.iter().enumerate() {
            let prof = TheiaSshProfile::from_host(host_cfg.clone());
            let hname = prof.host.name.clone();
            let user_str = prof.host.user.clone().unwrap_or_else(|| "user".to_string());
            let subline = format!("{}@{}:{}", user_str, prof.host.hostname, prof.host.port);
            let prof_edit = prof.clone();
            let prof_card = prof.clone();
            let prof_conn = prof.clone();
            let prof_split = prof.clone();

            cfg_list = cfg_list.child(
                div()
                    .id(("cfg-ssh-card", cidx))
                    .w_full()
                    .min_w_0()
                    .flex_shrink_0()
                    .p_2()
                    .rounded_md()
                    .bg(rgb(0x131b2c))
                    .border_1()
                    .border_color(theme.border_inactive)
                    .cursor(gpui::CursorStyle::PointingHand)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.ssh_state.section = SshConsoleSection::HostEditor;
                        view.ssh_state.host_draft =
                            SshHostEditorDraft::from_profile(None, &prof_card);
                        view.ssh_state.active_input = SshConsoleInputField::HostHostname;
                        window.focus(&view.ssh_focus_handle);
                        cx.notify();
                    }))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .items_start()
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .text_color(rgb(0xf1f5f9))
                                            .child(hname),
                                    )
                                    .child(
                                        div()
                                            .px_1()
                                            .rounded_sm()
                                            .bg(theme.border_inactive)
                                            .text_color(theme.fg)
                                            .text_xs()
                                            .child("config"),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .id(("edit-cfg-ssh", cidx))
                                            .text_xs()
                                            .text_color(theme.fg)
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(move |view, _, window, cx| {
                                                view.ssh_state.section =
                                                    SshConsoleSection::HostEditor;
                                                view.ssh_state.host_draft =
                                                    SshHostEditorDraft::from_profile(
                                                        None, &prof_edit,
                                                    );
                                                view.ssh_state.active_input =
                                                    SshConsoleInputField::HostHostname;
                                                window.focus(&view.ssh_focus_handle);
                                                cx.notify();
                                            }))
                                            .child("✏"),
                                    )
                                    .child(
                                        div()
                                            .id(("split-cfg-ssh", cidx))
                                            .px_1p5()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(theme.border_inactive)
                                            .text_size(px(10.0))
                                            .text_color(rgb(0x38bdf8))
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(move |view, _, window, cx| {
                                                let p = prof_split.clone();
                                                let base =
                                                    view.ssh_engine.resolve_target(&p.host.name);
                                                let target = p.build_target(base);
                                                view.connect_ssh_with_mode(
                                                    target,
                                                    Some(p),
                                                    Some(SplitDirection::Horizontal),
                                                    window,
                                                    cx,
                                                );
                                            }))
                                            .child("◫ Split"),
                                    )
                                    .child(
                                        div()
                                            .id(("conn-cfg-ssh", cidx))
                                            .px_1p5()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(gpui::rgba(0x06b6d422))
                                            .border_1()
                                            .border_color(theme.border_active)
                                            .text_size(px(10.0))
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .text_color(rgb(0x22d3ee))
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(move |view, _, window, cx| {
                                                let p = prof_conn.clone();
                                                let base =
                                                    view.ssh_engine.resolve_target(&p.host.name);
                                                let target = p.build_target(base);
                                                view.connect_ssh_with_mode(
                                                    target,
                                                    Some(p),
                                                    None,
                                                    window,
                                                    cx,
                                                );
                                            }))
                                            .child("↗ Connect"),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_family("OpenDyslexic Nerd Font")
                            .text_color(rgb(0x64748b))
                            .child(subline),
                    ),
            );
        }
        scroll_trees = scroll_trees.child(cfg_list);
        hosts_sidebar = hosts_sidebar.child(scroll_trees);

        let right_content = match section {
            SshConsoleSection::HostEditor => {
                let make_input = |id_str: &'static str,
                                  label: &'static str,
                                  val: String,
                                  placeholder: &'static str,
                                  field: SshConsoleInputField,
                                  cx: &mut Context<Self>| {
                    let focused = active_input == field;
                    let display = if val.is_empty() {
                        if focused {
                            "│".to_string()
                        } else {
                            placeholder.to_string()
                        }
                    } else if focused {
                        format!("{val}│")
                    } else {
                        val.clone()
                    };
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(theme.fg)
                                .child(label),
                        )
                        .child(
                            div()
                                .id(id_str)
                                .px_3()
                                .py_2()
                                .rounded_md()
                                .bg(theme.bg)
                                .border_1()
                                .border_color(if focused {
                                    theme.border_active
                                } else {
                                    theme.border_inactive
                                })
                                .font_family("OpenDyslexic Nerd Font")
                                .text_xs()
                                .text_color(if val.is_empty() && !focused {
                                    rgb(0x475569)
                                } else {
                                    rgb(0xf1f5f9)
                                })
                                .cursor(gpui::CursorStyle::IBeam)
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.ssh_state.active_input = field;
                                    window.focus(&view.ssh_focus_handle);
                                    cx.notify();
                                }))
                                .child(display),
                        )
                };

                let tier_row = div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(
                        div()
                            .id("ssh-draft-agent-fwd")
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .bg(if draft.forward_agent {
                                gpui::rgba(0x06b6d428)
                            } else {
                                rgb(0x131b2c)
                            })
                            .border_1()
                            .border_color(if draft.forward_agent {
                                theme.border_active
                            } else {
                                theme.border_inactive
                            })
                            .text_xs()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(if draft.forward_agent {
                                rgb(0x22d3ee)
                            } else {
                                rgb(0x64748b)
                            })
                            .cursor(gpui::CursorStyle::PointingHand)
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.ssh_state.host_draft.forward_agent =
                                    !view.ssh_state.host_draft.forward_agent;
                                cx.notify();
                            }))
                            .child(if draft.forward_agent {
                                "☑ Agent Forwarding (-A)"
                            } else {
                                "☐ Agent Forwarding (-A)"
                            }),
                    )
                    .child(
                        div()
                            .id("ssh-draft-mux")
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .bg(if draft.use_control_master {
                                gpui::rgba(0x10b98128)
                            } else {
                                rgb(0x131b2c)
                            })
                            .border_1()
                            .border_color(if draft.use_control_master {
                                rgb(0x10b981)
                            } else {
                                theme.border_inactive
                            })
                            .text_xs()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(if draft.use_control_master {
                                rgb(0x34d399)
                            } else {
                                rgb(0x64748b)
                            })
                            .cursor(gpui::CursorStyle::PointingHand)
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.ssh_state.host_draft.use_control_master =
                                    !view.ssh_state.host_draft.use_control_master;
                                cx.notify();
                            }))
                            .child(if draft.use_control_master {
                                "☑ ControlMaster Multiplex"
                            } else {
                                "☐ ControlMaster Multiplex"
                            }),
                    );

                let mut active_sess_row = div().flex().flex_col().gap_1p5();
                if sessions.is_empty() {
                    active_sess_row = active_sess_row.child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x64748b))
                            .child("No active remote PTY sessions. Click 'Connect in Tab' or 'Split Right' below to launch."),
                    );
                } else {
                    for (sidx, sess) in sessions.iter().take(2).enumerate() {
                        let tab_id = sess.tab_id;
                        let dest = sess.destination.clone();
                        let port = sess.port;
                        let user = sess.user.clone().unwrap_or_else(|| "root".into());
                        active_sess_row = active_sess_row.child(
                            div()
                                .id(("active-ssh-banner", sidx))
                                .px_3()
                                .py_1p5()
                                .rounded_md()
                                .bg(rgb(0x0f1f2e))
                                .border_1()
                                .border_color(rgb(0x10b981))
                                .flex()
                                .flex_row()
                                .justify_between()
                                .items_center()
                                .child(div().text_xs().text_color(rgb(0xecfdf5)).child(format!(
                                    "🟢 Active PTY: {user}@{dest}:{port} (Tab #{tab_id})"
                                )))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .gap_2()
                                        .child(
                                            div()
                                                .id(("jump-active-ssh", sidx))
                                                .px_2()
                                                .py_0p5()
                                                .rounded_sm()
                                                .bg(rgb(0x10b981))
                                                .text_color(theme.bg)
                                                .text_xs()
                                                .font_weight(gpui::FontWeight::BOLD)
                                                .cursor(gpui::CursorStyle::PointingHand)
                                                .on_click(cx.listener(
                                                    move |view, _, window, cx| {
                                                        if let Some(pos) = view
                                                            .tabs
                                                            .iter()
                                                            .position(|t| t.tab_id == tab_id)
                                                        {
                                                            view.active_tab = pos;
                                                            let focus = view.tabs[pos]
                                                                .active_terminal
                                                                .read(cx)
                                                                .focus_handle
                                                                .clone();
                                                            window.focus(&focus);
                                                            view.ssh_state.open = false;
                                                            view.sync_modal_open_flag(cx);
                                                            cx.notify();
                                                        }
                                                    },
                                                ))
                                                .child("Jump to Tab"),
                                        )
                                        .child(
                                            div()
                                                .id(("disc-active-ssh", sidx))
                                                .px_2()
                                                .py_0p5()
                                                .rounded_sm()
                                                .bg(rgb(0xef4444))
                                                .text_color(rgb(0xffffff))
                                                .text_xs()
                                                .cursor(gpui::CursorStyle::PointingHand)
                                                .on_click(cx.listener(
                                                    move |view, _, window, cx| {
                                                        if let Some(pos) = view
                                                            .tabs
                                                            .iter()
                                                            .position(|t| t.tab_id == tab_id)
                                                        {
                                                            view.close_tab(pos, window, cx);
                                                        }
                                                    },
                                                ))
                                                .child("Disconnect"),
                                        ),
                                ),
                        );
                    }
                }

                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_3()
                                    .child(
                                        div()
                                            .w(px(36.0))
                                            .h(px(36.0))
                                            .rounded_lg()
                                            .bg(gpui::rgba(0x06b6d422))
                                            .border_1()
                                            .border_color(theme.border_active)
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_color(rgb(0x22d3ee))
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .child(">_"),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .child(
                                                div()
                                                    .text_base()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .text_color(theme.fg)
                                                    .child(if draft.editing_index.is_some() {
                                                        format!("Edit SSH Host Profile — {}", draft.name)
                                                    } else {
                                                        "SSH Host Profile Editor & Connection Launcher".to_string()
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.fg)
                                                    .child("Select any host on the left (✎) to edit, or configure and save a new SSH host profile."),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .px_2p5()
                                    .py_1()
                                    .rounded_md()
                                    .bg(gpui::rgba(0x10b98122))
                                    .border_1()
                                    .border_color(rgb(0x10b981))
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(rgb(0x34d399))
                                    .child(format!("● {} Active Sessions", active_count)),
                            ),
                    )
                    .child(
                        div()
                            .p_4()
                            .rounded_xl()
                            .bg(theme.tab_active_bg)
                            .border_1()
                            .border_color(theme.border_inactive)
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_3()
                                    .child(make_input(
                                        "ssh-ed-name",
                                        "Host Alias / Name",
                                        draft.name.clone(),
                                        "prod-bastion-01",
                                        SshConsoleInputField::HostName,
                                        cx,
                                    ))
                                    .child(make_input(
                                        "ssh-ed-hostname",
                                        "Hostname or IP Address",
                                        draft.hostname.clone(),
                                        "192.168.1.12 or bastion.example.com",
                                        SshConsoleInputField::HostHostname,
                                        cx,
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_3()
                                    .child(make_input(
                                        "ssh-ed-user",
                                        "SSH Username",
                                        draft.user.clone(),
                                        "root / ubuntu / yocan",
                                        SshConsoleInputField::HostUser,
                                        cx,
                                    ))
                                    .child(make_input(
                                        "ssh-ed-port",
                                        "SSH Port",
                                        draft.port.clone(),
                                        "22",
                                        SshConsoleInputField::HostPort,
                                        cx,
                                    ))
                                    .child(make_input(
                                        "ssh-ed-key",
                                        "Identity Key Path (-i)",
                                        draft.identity_file.clone(),
                                        "~/.ssh/id_ed25519",
                                        SshConsoleInputField::HostIdentityFile,
                                        cx,
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_3()
                                    .items_end()
                                    .child(make_input(
                                        "ssh-ed-jump",
                                        "ProxyJump Bastion (-J Optional)",
                                        draft.proxy_jump.clone(),
                                        "jump-user@bastion:22",
                                        SshConsoleInputField::HostProxyJump,
                                        cx,
                                    ))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .text_color(theme.fg)
                                                    .child("Caduceus IPC Tunnel (-R)"),
                                            )
                                            .child(
                                                div()
                                                    .id("ssh-ed-ipc-toggle")
                                                    .px_3()
                                                    .py_2()
                                                    .rounded_md()
                                                    .bg(if draft.forward_caduceus_ipc {
                                                        gpui::rgba(0x10b98128)
                                                    } else {
                                                        theme.bg
                                                    })
                                                    .border_1()
                                                    .border_color(if draft.forward_caduceus_ipc {
                                                        rgb(0x10b981)
                                                    } else {
                                                        theme.border_inactive
                                                    })
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .text_color(if draft.forward_caduceus_ipc {
                                                        rgb(0x34d399)
                                                    } else {
                                                        rgb(0x64748b)
                                                    })
                                                    .cursor(gpui::CursorStyle::PointingHand)
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        view.ssh_state.host_draft.forward_caduceus_ipc =
                                                            !view.ssh_state.host_draft.forward_caduceus_ipc;
                                                        cx.notify();
                                                    }))
                                                    .child(if draft.forward_caduceus_ipc {
                                                        "✓ Forward /tmp/well-caduceus.sock"
                                                    } else {
                                                        "Off (Click to Enable)"
                                                    }),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_2p5()
                                    .pt_1()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .justify_between()
                                            .items_center()
                                            .child(tier_row)
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(theme.fg)
                                                    .child("Persists to ~/.config/well/operator_settings.json"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .justify_end()
                                            .items_center()
                                            .gap_2p5()
                                            .child(
                                                div()
                                                    .id("ssh-ed-save-btn")
                                                    .px_4()
                                                    .py_1p5()
                                                    .rounded_md()
                                                    .bg(theme.border_active)
                                                    .text_color(theme.bg)
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .cursor(gpui::CursorStyle::PointingHand)
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        view.save_current_ssh_draft(cx);
                                                    }))
                                                    .child("💾 Save Host (⌘S)"),
                                            )
                                            .child(
                                                div()
                                                    .id("ssh-ed-conn-tab-btn")
                                                    .px_3p5()
                                                    .py_1p5()
                                                    .rounded_md()
                                                    .bg(rgb(0x10b981))
                                                    .text_color(theme.bg)
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .cursor(gpui::CursorStyle::PointingHand)
                                                    .on_click(cx.listener(|view, _, window, cx| {
                                                        if let Ok(p) = view.ssh_state.host_draft.to_profile() {
                                                            view.save_current_ssh_draft(cx);
                                                            let base = view
                                                                .ssh_engine
                                                                .resolve_target(&p.host.hostname);
                                                            let target = p.build_target(base);
                                                            view.connect_ssh_with_mode(
                                                                target,
                                                                Some(p),
                                                                None,
                                                                window,
                                                                cx,
                                                            );
                                                        }
                                                    }))
                                                    .child("⚡ Connect in Tab"),
                                            )
                                            .child(
                                                div()
                                                    .id("ssh-ed-split-btn")
                                                    .px_3p5()
                                                    .py_1p5()
                                                    .rounded_md()
                                                    .bg(theme.border_inactive)
                                                    .border_1()
                                                    .border_color(rgb(0x38bdf8))
                                                    .text_color(rgb(0x38bdf8))
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .cursor(gpui::CursorStyle::PointingHand)
                                                    .on_click(cx.listener(|view, _, window, cx| {
                                                        if let Ok(p) = view.ssh_state.host_draft.to_profile() {
                                                            view.save_current_ssh_draft(cx);
                                                            let base = view
                                                                .ssh_engine
                                                                .resolve_target(&p.host.hostname);
                                                            let target = p.build_target(base);
                                                            view.connect_ssh_with_mode(
                                                                target,
                                                                Some(p),
                                                                Some(SplitDirection::Horizontal),
                                                                window,
                                                                cx,
                                                            );
                                                        }
                                                    }))
                                                    .child("🪟 Split Right"),
                                            ),
                                    ),
                            ),
                    )
                    .child(active_sess_row)
                    .into_any_element()
            }
            SshConsoleSection::PortForwarding => {
                let t_kind = self.ssh_state.tunnel_draft_kind;
                let t_local = self.ssh_state.tunnel_draft_local.clone();
                let t_remote = self.ssh_state.tunnel_draft_remote.clone();
                let t_ssh_host = self.ssh_state.tunnel_ssh_host.clone();
                let local_focused = active_input == SshConsoleInputField::TunnelLocalListen;
                let remote_focused = active_input == SshConsoleInputField::TunnelRemoteTarget;
                let host_focused = active_input == SshConsoleInputField::TunnelSshHost;

                let mut grid_rows = div().flex().flex_col().gap_3();
                let mut pair_row = div().flex().flex_row().gap_3();
                for (tidx, tunnel) in ssh_tunnels.iter().enumerate() {
                    let (badge_bg, badge_fg) = tunnel.kind.badge_colors();
                    let kind_label = tunnel.kind.badge_label();
                    let title = tunnel.title.clone();
                    let l_addr = tunnel.local_listen.clone();
                    let r_addr = tunnel.remote_target.clone();
                    let is_active = self
                        .tunnel_sessions
                        .get(&tunnel.build_ssh_command(&t_ssh_host))
                        .and_then(|t| t.upgrade())
                        .is_some_and(|t| t.read(cx).pty.is_alive());
                    let ssh_cmd = tunnel.build_ssh_command(&t_ssh_host);
                    let tunnel_for_split = tunnel.clone();
                    let destination_for_split = t_ssh_host.clone();
                    let tunnel_for_toggle = tunnel.clone();
                    let destination_for_toggle = t_ssh_host.clone();
                    let key_for_toggle = ssh_cmd.clone();
                    let ssh_cmd_for_copy = ssh_cmd.clone();

                    let card = div()
                        .id(("ssh-tunnel-card", tidx))
                        .flex_1()
                        .p_3p5()
                        .rounded_xl()
                        .bg(theme.tab_active_bg)
                        .border_1()
                        .border_color(if is_active {
                            rgb(0x10b981)
                        } else {
                            theme.border_inactive
                        })
                        .flex()
                        .flex_col()
                        .gap_2p5()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .justify_between()
                                .items_center()
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .px_2()
                                                .py_0p5()
                                                .rounded_sm()
                                                .bg(rgb(badge_bg))
                                                .text_color(rgb(badge_fg))
                                                .text_xs()
                                                .font_weight(gpui::FontWeight::BOLD)
                                                .child(kind_label),
                                        )
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(gpui::FontWeight::BOLD)
                                                .text_color(theme.fg)
                                                .child(title),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(if is_active {
                                                    rgb(0x34d399)
                                                } else {
                                                    rgb(0x64748b)
                                                })
                                                .child(if is_active {
                                                    "● Listening"
                                                } else {
                                                    "● Stopped"
                                                }),
                                        )
                                        .child(
                                            div()
                                                .id(("del-tunnel-btn", tidx))
                                                .text_xs()
                                                .text_color(rgb(0x64748b))
                                                .cursor(gpui::CursorStyle::PointingHand)
                                                .on_click(cx.listener(move |view, _, _, cx| {
                                                    view.settings.update(cx, |s, cx| {
                                                        if tidx < s.ssh_tunnels.len() {
                                                            s.ssh_tunnels.remove(tidx);
                                                            let _ = s.save_to_disk();
                                                            cx.notify();
                                                        }
                                                    });
                                                    cx.notify();
                                                }))
                                                .child("🗑"),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .px_3()
                                .py_2()
                                .rounded_lg()
                                .bg(theme.bg)
                                .border_1()
                                .border_color(rgb(0x162032))
                                .flex()
                                .flex_row()
                                .justify_between()
                                .items_center()
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(rgb(0x64748b))
                                                .child("LOCAL LISTEN"),
                                        )
                                        .child(
                                            div()
                                                .font_family("OpenDyslexic Nerd Font")
                                                .text_xs()
                                                .font_weight(gpui::FontWeight::BOLD)
                                                .text_color(rgb(0x22d3ee))
                                                .child(l_addr),
                                        ),
                                )
                                .child(div().text_xs().text_color(rgb(0x64748b)).child("→"))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .items_end()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(rgb(0x64748b))
                                                .child("REMOTE TARGET"),
                                        )
                                        .child(
                                            div()
                                                .font_family("OpenDyslexic Nerd Font")
                                                .text_xs()
                                                .font_weight(gpui::FontWeight::BOLD)
                                                .text_color(rgb(0x34d399))
                                                .child(r_addr),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .justify_between()
                                .items_center()
                                .child(
                                    div()
                                        .id(("copy-tunnel-cmd", tidx))
                                        .text_xs()
                                        .font_family("OpenDyslexic Nerd Font")
                                        .text_color(theme.fg)
                                        .cursor(gpui::CursorStyle::PointingHand)
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                                ssh_cmd_for_copy.clone(),
                                            ));
                                            view.ssh_state.status_message = Some(format!(
                                                "📋 Copied tunnel command: {}",
                                                ssh_cmd_for_copy
                                            ));
                                            cx.notify();
                                        }))
                                        .child("📋 Copy SSH Cmd"),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .id(("split-tunnel-btn", tidx))
                                                .px_2p5()
                                                .py_1()
                                                .rounded_md()
                                                .bg(rgb(0x161f33))
                                                .border_1()
                                                .border_color(rgb(0x38bdf8))
                                                .text_xs()
                                                .font_weight(gpui::FontWeight::BOLD)
                                                .text_color(rgb(0x38bdf8))
                                                .cursor(gpui::CursorStyle::PointingHand)
                                                .on_click(cx.listener(
                                                    move |view, _, window, cx| {
                                                        view.start_tunnel(&tunnel_for_split,&destination_for_split,window,cx);
                                                    },
                                                ))
                                                .child("🪟 Split Tunnel"),
                                        )
                                        .child(
                                            div()
                                                .id(("toggle-tunnel-btn", tidx))
                                                .px_3()
                                                .py_1()
                                                .rounded_md()
                                                .bg(if is_active {
                                                    gpui::rgba(0xef444428)
                                                } else {
                                                    gpui::rgba(0x10b98122)
                                                })
                                                .border_1()
                                                .border_color(if is_active {
                                                    rgb(0xef4444)
                                                } else {
                                                    rgb(0x10b981)
                                                })
                                                .text_xs()
                                                .font_weight(gpui::FontWeight::BOLD)
                                                .text_color(if is_active {
                                                    rgb(0xf87171)
                                                } else {
                                                    rgb(0x34d399)
                                                })
                                                .cursor(gpui::CursorStyle::PointingHand)
                                                .on_click(cx.listener(move |view, _, window, cx| {
                                                    if let Some(term)=view.tunnel_sessions.get(&key_for_toggle).and_then(|t|t.upgrade()).filter(|t|t.read(cx).pty.is_alive()) {
                                                        view.ssh_state.status_message=Some(match term.read(cx).pty.terminate(){Ok(())=>"SSH tunnel process stopped".into(),Err(e)=>format!("Unable to stop tunnel: {e}")});cx.notify();
                                                    }else{view.start_tunnel(&tunnel_for_toggle,&destination_for_toggle,window,cx);}
                                                }))
                                                .child(if is_active {
                                                    "■ Stop Tunnel"
                                                } else {
                                                    "▷ Start Tunnel"
                                                }),
                                        ),
                                ),
                        );

                    pair_row = pair_row.child(card);
                    if tidx % 2 == 1 || tidx + 1 == ssh_tunnels.len() {
                        grid_rows = grid_rows.child(pair_row);
                        pair_row = div().flex().flex_row().gap_3();
                    }
                }

                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_base()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .text_color(theme.fg)
                                                    .child("⇄ Visual Port Forwarding & Tunnels"),
                                            )
                                            .child(
                                                div()
                                                    .px_2()
                                                    .py_0p5()
                                                    .rounded_full()
                                                    .bg(gpui::rgba(0x06b6d422))
                                                    .border_1()
                                                    .border_color(theme.border_active)
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .text_color(rgb(0x22d3ee))
                                                    .child("PORT FORWARDING"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.fg)
                                            .child("Route database connections, microservices, and SOCKS5 traffic through SSH tunnels."),
                                    ),
                            )
                            .child(
                                div()
                                    .id("new-tunnel-add-btn")
                                    .px_3p5()
                                    .py_1p5()
                                    .rounded_lg()
                                    .bg(rgb(0xf59e0b))
                                    .text_color(theme.bg)
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .cursor(gpui::CursorStyle::PointingHand)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        let kind = view.ssh_state.tunnel_draft_kind;
                                        let local = view.ssh_state.tunnel_draft_local.trim().to_string();
                                        let remote = view.ssh_state.tunnel_draft_remote.trim().to_string();
                                        let port_num = local.split(':').next_back().unwrap_or("8080");
                                        let title = format!("Port {port_num}");
                                        view.settings.update(cx, |s, cx| {
                                            s.ssh_tunnels.push(SshTunnelEntry {
                                                title,
                                                kind,
                                                local_listen: if local.is_empty() {
                                                    "127.0.0.1:9000".into()
                                                } else {
                                                    local
                                                },
                                                remote_target: if remote.is_empty() {
                                                    "127.0.0.1:9000".into()
                                                } else {
                                                    remote
                                                },
                                                active: false,
                                                traffic_bytes: 0,
                                            });
                                            let _ = s.save_to_disk();
                                            cx.notify();
                                        });
                                        cx.notify();
                                    }))
                                    .child("+ New Tunnel"),
                            ),
                    )
                    .child(
                        div()
                            .px_3()
                            .py_2()
                            .rounded_lg()
                            .bg(theme.tab_active_bg)
                            .border_1()
                            .border_color(theme.border_inactive)
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id("cycle-tunnel-kind")
                                    .px_2p5()
                                    .py_1()
                                    .rounded_md()
                                    .bg(theme.border_inactive)
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(rgb(0x22d3ee))
                                    .cursor(gpui::CursorStyle::PointingHand)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.ssh_state.tunnel_draft_kind =
                                            view.ssh_state.tunnel_draft_kind.next();
                                        cx.notify();
                                    }))
                                    .child(format!(
                                        "{} ({}) ▾",
                                        t_kind.badge_label(),
                                        t_kind.ssh_flag()
                                    )),
                            )
                            .child(
                                div()
                                    .id("tunnel-ssh-host-input")
                                    .px_2p5()
                                    .py_1()
                                    .rounded_md()
                                    .bg(theme.bg)
                                    .border_1()
                                    .border_color(if host_focused {
                                        theme.border_active
                                    } else {
                                        theme.border_inactive
                                    })
                                    .font_family("OpenDyslexic Nerd Font")
                                    .text_xs()
                                    .text_color(theme.fg)
                                    .cursor(gpui::CursorStyle::IBeam)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.ssh_state.active_input =
                                            SshConsoleInputField::TunnelSshHost;
                                        window.focus(&view.ssh_focus_handle);
                                        cx.notify();
                                    }))
                                    .child(if host_focused {
                                        format!("Via SSH: {t_ssh_host}│")
                                    } else {
                                        format!("Via SSH: {t_ssh_host}")
                                    }),
                            )
                            .child(
                                div()
                                    .id("tunnel-local-input")
                                    .flex_1()
                                    .px_2p5()
                                    .py_1()
                                    .rounded_md()
                                    .bg(theme.bg)
                                    .border_1()
                                    .border_color(if local_focused {
                                        theme.border_active
                                    } else {
                                        theme.border_inactive
                                    })
                                    .font_family("OpenDyslexic Nerd Font")
                                    .text_xs()
                                    .text_color(rgb(0x22d3ee))
                                    .cursor(gpui::CursorStyle::IBeam)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.ssh_state.active_input =
                                            SshConsoleInputField::TunnelLocalListen;
                                        window.focus(&view.ssh_focus_handle);
                                        cx.notify();
                                    }))
                                    .child(if local_focused {
                                        format!("Local: {t_local}│")
                                    } else {
                                        format!("Local: {t_local}")
                                    }),
                            )
                            .child(div().text_xs().text_color(rgb(0x64748b)).child("→"))
                            .child(
                                div()
                                    .id("tunnel-remote-input")
                                    .flex_1()
                                    .px_2p5()
                                    .py_1()
                                    .rounded_md()
                                    .bg(theme.bg)
                                    .border_1()
                                    .border_color(if remote_focused {
                                        theme.border_active
                                    } else {
                                        theme.border_inactive
                                    })
                                    .font_family("OpenDyslexic Nerd Font")
                                    .text_xs()
                                    .text_color(rgb(0x34d399))
                                    .cursor(gpui::CursorStyle::IBeam)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.ssh_state.active_input =
                                            SshConsoleInputField::TunnelRemoteTarget;
                                        window.focus(&view.ssh_focus_handle);
                                        cx.notify();
                                    }))
                                    .child(if remote_focused {
                                        format!("Target: {t_remote}│")
                                    } else {
                                        format!("Target: {t_remote}")
                                    }),
                            ),
                    )
                    .child(grid_rows)
                    .into_any_element()
            }
            SshConsoleSection::KeyVault => {
                let all_keys = DiscoveredSshKey::discover_local_keys();
                let passkeys: Vec<DiscoveredSshKey> =
                    all_keys.iter().filter(|k| k.is_passkey).cloned().collect();
                let keys: Vec<DiscoveredSshKey> =
                    all_keys.into_iter().filter(|k| !k.is_passkey).collect();
                let known_hosts_list: Vec<KnownHostEntry> = discover_known_hosts();
                let vault_tab = self.ssh_state.key_vault_subtab;
                let is_kp = vault_tab == KeyVaultSubtab::KeyPairs;
                let ks_running = self.ssh_state.key_server_running;
                let ks_port = self.ssh_state.key_server_port.clone();
                let lan_ip = self.ssh_state.pxe_server_ip.clone();
                let bootstrap_cmd = format!(
                    "mkdir -p ~/.ssh && curl -fsSL http://{lan_ip}:{ks_port}/authorized_keys >> ~/.ssh/authorized_keys && chmod 600 ~/.ssh/authorized_keys"
                );
                let bootstrap_for_copy = bootstrap_cmd.clone();
                let known_hosts_count = known_hosts_list.len();

                let mut key_cards = div().flex().flex_col().gap_2();
                for (kidx, key) in keys.iter().enumerate() {
                    let kname = key.name.clone();
                    let kalgo = key.algorithm.clone();
                    let kpath = key.path_display.clone();
                    let kpath_for_agent = kpath.clone();
                    let kpath_for_copy_id = kpath.clone();
                    let kfp = key.fingerprint.clone();
                    let kpub = key.public_key_line.clone();
                    let kpub_copy = kpub.clone();

                    key_cards = key_cards.child(
                        div()
                            .id(("ssh-vault-key", kidx))
                            .p_3()
                            .rounded_xl()
                            .bg(theme.tab_active_bg)
                            .border_1()
                            .border_color(theme.border_inactive)
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap_2p5()
                                            .child(
                                                div()
                                                    .w(px(30.0))
                                                    .h(px(30.0))
                                                    .rounded_lg()
                                                    .bg(rgb(0x0f1f2e))
                                                    .border_1()
                                                    .border_color(rgb(0x0284c7))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .text_xs()
                                                    .text_color(rgb(0x38bdf8))
                                                    .child("🔒"),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_col()
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .flex_row()
                                                            .items_center()
                                                            .gap_2()
                                                            .child(
                                                                div()
                                                                    .text_sm()
                                                                    .font_weight(gpui::FontWeight::BOLD)
                                                                    .text_color(theme.fg)
                                                                    .child(kname),
                                                            )
                                                            .child(
                                                                div()
                                                                    .px_1p5()
                                                                    .py_0p5()
                                                                    .rounded_sm()
                                                                    .bg(rgb(0x172554))
                                                                    .text_color(rgb(0x60a5fa))
                                                                    .text_xs()
                                                                    .font_weight(gpui::FontWeight::BOLD)
                                                                    .child(kalgo),
                                                            ),
                                                    )
                                                    .child(
                                                        div()
                                                            .font_family("OpenDyslexic Nerd Font")
                                                            .text_xs()
                                                            .text_color(rgb(0x64748b))
                                                            .child(kpath),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .id(("vault-add-agent", kidx))
                                                    .px_2p5()
                                                    .py_1()
                                                    .rounded_md()
                                                    .bg(rgb(0x161f33))
                                                    .border_1()
                                                    .border_color(rgb(0x26324d))
                                                    .text_xs()
                                                    .text_color(theme.fg)
                                                    .cursor(gpui::CursorStyle::PointingHand)
                                                    .on_click(cx.listener(move |view, _, _, cx| {
                                                        let _ = std::process::Command::new("ssh-add")
                                                            .arg(&kpath_for_agent)
                                                            .output();
                                                        view.ssh_state.agent_key_path =
                                                            kpath_for_agent.clone();
                                                        view.ssh_state.status_message = Some(format!(
                                                            "🛡 Added key '{}' to macOS ssh-agent ($SSH_AUTH_SOCK)",
                                                            kpath_for_agent
                                                        ));
                                                        cx.notify();
                                                    }))
                                                    .child("🛡 Add to Agent"),
                                            )
                                            .child(
                                                div()
                                                    .id(("vault-use-host", kidx))
                                                    .px_2p5()
                                                    .py_1()
                                                    .rounded_md()
                                                    .bg(rgb(0x161f33))
                                                    .border_1()
                                                    .border_color(rgb(0x26324d))
                                                    .text_xs()
                                                    .text_color(theme.fg)
                                                    .cursor(gpui::CursorStyle::PointingHand)
                                                    .on_click(cx.listener(move |view, _, window, cx| {
                                                        let target_host = view.ssh_state.tunnel_ssh_host.clone();
                                                        let cmd = format!("ssh-copy-id -i {} {}", kpath_for_copy_id, target_host);
                                                        view.dispatch_command_to_split_pane(&cmd, window, cx);
                                                    }))
                                                    .child(">_ ssh-copy-id"),
                                            )
                                            .child(
                                                div()
                                                    .id(("vault-copy-pub", kidx))
                                                    .px_2p5()
                                                    .py_1()
                                                    .rounded_md()
                                                    .bg(gpui::rgba(0x06b6d422))
                                                    .border_1()
                                                    .border_color(theme.border_active)
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .text_color(rgb(0x22d3ee))
                                                    .cursor(gpui::CursorStyle::PointingHand)
                                                    .on_click(cx.listener(move |view, _, _, cx| {
                                                        cx.write_to_clipboard(
                                                            gpui::ClipboardItem::new_string(
                                                                kpub_copy.clone(),
                                                            ),
                                                        );
                                                        view.ssh_state.status_message = Some(
                                                            "📋 Copied public key to macOS clipboard!"
                                                                .to_string(),
                                                        );
                                                        cx.notify();
                                                    }))
                                                    .child("📋 Copy Public Key"),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_family("OpenDyslexic Nerd Font")
                                    .text_color(theme.fg)
                                    .child(format!("Fingerprint:  {kfp}")),
                            )
                            .child(
                                div()
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .bg(theme.bg)
                                    .border_1()
                                    .border_color(rgb(0x162032))
                                    .font_family("OpenDyslexic Nerd Font")
                                    .text_xs()
                                    .text_color(theme.fg)
                                    .child(kpub),
                            ),
                    );
                }

                let vault_pill = |id: &'static str, label: String, active: bool| {
                    div()
                        .id(id)
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .bg(if active { rgb(0x10b981) } else { theme.bg })
                        .text_color(if active { theme.bg } else { theme.fg })
                        .text_xs()
                        .font_weight(gpui::FontWeight::BOLD)
                        .cursor(gpui::CursorStyle::PointingHand)
                        .hover(|st| st.text_color(theme.fg))
                        .child(label)
                };
                let vault_pill_kp = vault_pill(
                    "vault-tab-keypairs",
                    format!("🔑 SSH Key Pairs ({})", keys.len()),
                    vault_tab == KeyVaultSubtab::KeyPairs,
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    view.ssh_state.key_vault_subtab = KeyVaultSubtab::KeyPairs;
                    cx.notify();
                }));
                let vault_pill_pk = vault_pill(
                    "vault-tab-passkeys",
                    format!("🔐 Passkeys (YubiKey & Touch ID) ({})", passkeys.len()),
                    vault_tab == KeyVaultSubtab::Passkeys,
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    view.ssh_state.key_vault_subtab = KeyVaultSubtab::Passkeys;
                    cx.notify();
                }));
                let vault_pill_kh = vault_pill(
                    "vault-tab-knownhosts",
                    format!("🛡 Known Hosts & Security ({known_hosts_count})"),
                    vault_tab == KeyVaultSubtab::KnownHosts,
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    view.ssh_state.key_vault_subtab = KeyVaultSubtab::KnownHosts;
                    cx.notify();
                }));

                let vault_btn = |id: SharedString, label: &'static str, fg: u32, border: u32| {
                    div()
                        .id(id)
                        .px_2p5()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(0x161f33))
                        .border_1()
                        .border_color(rgb(border))
                        .text_xs()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(rgb(fg))
                        .cursor(gpui::CursorStyle::PointingHand)
                        .child(label)
                };

                let vault_extra_panel: Option<AnyElement> = match vault_tab {
                    KeyVaultSubtab::KeyPairs => None,
                    KeyVaultSubtab::Passkeys => {
                        let mut col = div().flex().flex_col().gap_2();
                        // Action bar: generate / probe hardware authenticators
                        col = col.child(
                            div()
                                .p_3()
                                .rounded_xl()
                                .bg(theme.tab_active_bg)
                                .border_1()
                                .border_color(rgb(0x7c3aed))
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .text_color(theme.fg)
                                        .child("🔐 FIDO2 Hardware Passkeys (sk-ssh-ed25519@openssh.com / sk-ecdsa-sha2-nistp256)"),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.fg)
                                        .child("Private key material never leaves the authenticator. Each SSH login requires a physical touch on the YubiKey (or Touch ID via a FIDO2 provider)."),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .flex_wrap()
                                        .gap_2()
                                        .child(
                                            vault_btn("pk-gen-ed25519".into(), "🔑 Generate ed25519-sk Passkey", 0xc4b5fd, 0x7c3aed)
                                                .on_click(cx.listener(|view, _, window, cx| {
                                                    view.dispatch_command_to_split_pane(
                                                        "ssh-keygen -t ed25519-sk -O resident -O verify-required -C \"well-passkey@$(hostname -s)\" -f ~/.ssh/id_ed25519_sk",
                                                        window,
                                                        cx,
                                                    );
                                                    view.ssh_state.status_message = Some(
                                                        "🔑 Touch your security key in the split pane to mint a resident ed25519-sk passkey".into(),
                                                    );
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            vault_btn("pk-gen-ecdsa".into(), "🔑 Generate ecdsa-sk Passkey", 0xc4b5fd, 0x7c3aed)
                                                .on_click(cx.listener(|view, _, window, cx| {
                                                    view.dispatch_command_to_split_pane(
                                                        "ssh-keygen -t ecdsa-sk -C \"well-passkey@$(hostname -s)\" -f ~/.ssh/id_ecdsa_sk",
                                                        window,
                                                        cx,
                                                    );
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            vault_btn("pk-import-resident".into(), "⤓ Import Resident Keys (-K)", 0x38bdf8, 0x0284c7)
                                                .on_click(cx.listener(|view, _, window, cx| {
                                                    view.dispatch_command_to_split_pane(
                                                        "cd ~/.ssh && ssh-keygen -K",
                                                        window,
                                                        cx,
                                                    );
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            vault_btn("pk-test-presence".into(), "⚡ Test Security Key Presence", 0x34d399, 0x10b981)
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    let ids = DiscoveredSshKey::query_loaded_agent_identities();
                                                    let sk_loaded = ids
                                                        .iter()
                                                        .filter(|l| l.contains("SK") || l.contains("sk-"))
                                                        .count();
                                                    let usb = std::process::Command::new("ioreg")
                                                        .args(["-p", "IOUSB", "-l", "-w", "0"])
                                                        .output()
                                                        .map(|o| {
                                                            let t = String::from_utf8_lossy(&o.stdout).to_lowercase();
                                                            t.contains("yubikey") || t.contains("fido") || t.contains("security key")
                                                        })
                                                        .unwrap_or(false);
                                                    view.ssh_state.status_message = Some(format!(
                                                        "{} USB FIDO2 authenticator {} · {} sk-key(s) loaded in ssh-agent",
                                                        if usb { "🟢" } else { "⚪" },
                                                        if usb { "detected" } else { "not detected" },
                                                        sk_loaded
                                                    ));
                                                    cx.notify();
                                                })),
                                        ),
                                ),
                        );

                        if passkeys.is_empty() {
                            col = col.child(
                                div()
                                    .p_3()
                                    .rounded_lg()
                                    .bg(theme.bg)
                                    .border_1()
                                    .border_color(theme.border_inactive)
                                    .text_xs()
                                    .text_color(rgb(0x64748b))
                                    .child("No *_sk passkeys found in ~/.ssh yet. Plug in a YubiKey and click “Generate ed25519-sk Passkey”, or “Import Resident Keys” to pull existing credentials off the device."),
                            );
                        }
                        for (pidx, pk) in passkeys.iter().enumerate() {
                            let pk_pub = pk.public_key_line.clone();
                            let pk_path = pk.path_display.clone();
                            let pk_path_use = pk_path.clone();
                            let pk_path_agent = pk_path.clone();
                            col = col.child(
                                div()
                                    .id(("passkey-card", pidx))
                                    .p_3()
                                    .rounded_xl()
                                    .bg(theme.tab_active_bg)
                                    .border_1()
                                    .border_color(rgb(0x4c1d95))
                                    .flex()
                                    .flex_col()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .justify_between()
                                            .items_center()
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .gap_2()
                                                    .items_center()
                                                    .child(div().text_sm().font_weight(gpui::FontWeight::BOLD).text_color(theme.fg).child(pk.name.clone()))
                                                    .child(
                                                        div()
                                                            .px_1p5()
                                                            .py_0p5()
                                                            .rounded_sm()
                                                            .bg(rgb(0x2e1065))
                                                            .text_color(rgb(0xc4b5fd))
                                                            .text_xs()
                                                            .font_weight(gpui::FontWeight::BOLD)
                                                            .child(pk.algorithm.clone()),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .gap_2()
                                                    .child(
                                                        vault_btn(format!("pk-agent-{pidx}").into(), "🛡 Add to Agent", 0xe2e8f0, 0x26324d)
                                                            .on_click(cx.listener(move |view, _, window, cx| {
                                                                view.dispatch_command_to_split_pane(
                                                                    &format!("ssh-add {pk_path_agent}"),
                                                                    window,
                                                                    cx,
                                                                );
                                                            })),
                                                    )
                                                    .child(
                                                        vault_btn(format!("pk-use-{pidx}").into(), "✎ Use in Host Editor", 0x38bdf8, 0x0284c7)
                                                            .on_click(cx.listener(move |view, _, window, cx| {
                                                                view.ssh_state.host_draft.identity_file = pk_path_use.clone();
                                                                view.ssh_state.section = SshConsoleSection::HostEditor;
                                                                view.ssh_state.active_input = SshConsoleInputField::HostIdentityFile;
                                                                window.focus(&view.ssh_focus_handle);
                                                                cx.notify();
                                                            })),
                                                    )
                                                    .child(
                                                        vault_btn(format!("pk-copy-{pidx}").into(), "📋 Copy Passkey", 0x22d3ee, 0x06b6d4)
                                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(pk_pub.clone()));
                                                                view.ssh_state.status_message =
                                                                    Some("📋 Copied passkey public key".into());
                                                                cx.notify();
                                                            })),
                                                    ),
                                            ),
                                    )
                                    .child(div().font_family("OpenDyslexic Nerd Font").text_xs().text_color(rgb(0x64748b)).child(pk_path))
                                    .child(div().font_family("OpenDyslexic Nerd Font").text_xs().text_color(theme.fg).child(format!("Fingerprint:  {}", pk.fingerprint))),
                            );
                        }
                        Some(col.into_any_element())
                    }
                    KeyVaultSubtab::KnownHosts => {
                        let mut col = div().flex().flex_col().gap_1p5();
                        col = col.child(
                            div()
                                .flex()
                                .flex_row()
                                .justify_between()
                                .items_center()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .text_color(theme.fg)
                                        .child(format!(
                                            "~/.ssh/known_hosts — {} trusted host keys",
                                            known_hosts_list.len()
                                        )),
                                )
                                .child(
                                    vault_btn(
                                        "kh-hash".into(),
                                        "# Hash Hostnames (-H)",
                                        0xfbbf24,
                                        0xf59e0b,
                                    )
                                    .on_click(cx.listener(
                                        |view, _, window, cx| {
                                            view.dispatch_command_to_split_pane(
                                                "ssh-keygen -H -f ~/.ssh/known_hosts",
                                                window,
                                                cx,
                                            );
                                        },
                                    )),
                                ),
                        );
                        if known_hosts_list.is_empty() {
                            col = col.child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(0x64748b))
                                    .child("No known_hosts entries yet."),
                            );
                        }
                        for (hidx, kh) in known_hosts_list.iter().enumerate() {
                            let raw = kh.raw_line.clone();
                            let host_first =
                                kh.host_pattern.split(',').next().unwrap_or("").to_string();
                            let host_forget = host_first.clone();
                            let host_scan = host_first.clone();
                            col = col.child(
                                div()
                                    .id(("known-host-row", hidx))
                                    .px_3()
                                    .py_1p5()
                                    .rounded_lg()
                                    .bg(theme.bg)
                                    .border_1()
                                    .border_color(rgb(0x162032))
                                    .flex()
                                    .flex_row()
                                    .justify_between()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .gap_3()
                                            .items_center()
                                            .min_w_0()
                                            .child(div().font_family("OpenDyslexic Nerd Font").text_xs().text_color(rgb(0x64748b)).child(format!("L{}", kh.line_number)))
                                            .child(
                                                div()
                                                    .font_family("OpenDyslexic Nerd Font")
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .text_color(rgb(0x22d3ee))
                                                    .child(if kh.host_pattern.starts_with("|1|") {
                                                        "‹hashed host›".to_string()
                                                    } else {
                                                        kh.host_pattern.chars().take(48).collect::<String>()
                                                    }),
                                            )
                                            .child(div().font_family("OpenDyslexic Nerd Font").text_xs().text_color(rgb(0xa855f7)).child(kh.key_type.clone()))
                                            .child(div().font_family("OpenDyslexic Nerd Font").text_xs().text_color(rgb(0x64748b)).child(kh.fingerprint.clone())),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .gap_2()
                                            .child(
                                                vault_btn(format!("kh-scan-{hidx}").into(), "↻ Re-scan", 0x38bdf8, 0x0284c7)
                                                    .on_click(cx.listener(move |view, _, window, cx| {
                                                        view.dispatch_command_to_split_pane(
                                                            &format!("ssh-keyscan -T 3 -- {} | ssh-keygen -lf -",well_shell::ssh::quote_argument(&host_scan)),
                                                            window,
                                                            cx,
                                                        );
                                                    })),
                                            )
                                            .child(
                                                vault_btn(format!("kh-copy-{hidx}").into(), "📋 Copy", 0x22d3ee, 0x06b6d4)
                                                    .on_click(cx.listener(move |view, _, _, cx| {
                                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(raw.clone()));
                                                        view.ssh_state.status_message = Some("📋 Copied known_hosts entry".into());
                                                        cx.notify();
                                                    })),
                                            )
                                            .child(
                                                vault_btn(format!("kh-forget-{hidx}").into(), "✕ Forget", 0xf87171, 0x7f1d1d)
                                                    .on_click(cx.listener(move |view, _, _, cx| {
                                                        let out = std::process::Command::new("ssh-keygen")
                                                            .args(["-R", &host_forget])
                                                            .output();
                                                        view.ssh_state.status_message = Some(match out {
                                                            Ok(o) if o.status.success() => {
                                                                format!("✕ Removed {host_forget} from known_hosts (backup: known_hosts.old)")
                                                            }
                                                            Ok(o) => format!("⚠ {}", String::from_utf8_lossy(&o.stderr).trim()),
                                                            Err(e) => format!("⚠ {e}"),
                                                        });
                                                        cx.notify();
                                                    })),
                                            ),
                                    ),
                            );
                        }
                        Some(col.into_any_element())
                    }
                };

                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_base()
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .text_color(theme.fg)
                                            .child("🔑 Local SSH Key Vault"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.fg)
                                            .child("Local OpenSSH keys and agent identities. Hardware passkeys require a compatible authenticator."),
                                    ),
                            )
                            .child(
                                div()
                                    .id("gen-ssh-keypair-btn")
                                    .px_3p5()
                                    .py_1p5()
                                    .rounded_lg()
                                    .bg(rgb(0x10b981))
                                    .text_color(theme.bg)
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .cursor(gpui::CursorStyle::PointingHand)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.dispatch_command_to_split_pane(
                                            "mkdir -p \"$HOME/.ssh\" && if [ -e \"$HOME/.ssh/id_ed25519_well\" ]; then printf '%s\\n' 'Key already exists; it was preserved.'; else ssh-keygen -t ed25519 -f \"$HOME/.ssh/id_ed25519_well\" -C well-netops; fi",window,cx);
                                    }))
                                    .child("+ Generate Key Pair"),
                            ),
                    )
                    .child(
                        div()
                            .p_1()
                            .rounded_lg()
                            .bg(theme.bg)
                            .border_1()
                            .border_color(theme.border_inactive)
                            .flex()
                            .flex_row()
                            .gap_1()
                            .child(vault_pill_kp)
                            .child(vault_pill_pk)
                            .child(vault_pill_kh),
                    )
                    .children(vault_extra_panel)
                    .when(is_kp, |d| d.child(
                        div()
                            .p_2p5()
                            .rounded_lg()
                            .bg(gpui::rgba(0x10b98118))
                            .border_1()
                            .border_color(rgb(0x059669))
                            .flex()
                            .flex_row()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(0x34d399))
                                    .child("✔ Local & Encrypted: Your private keys are stored securely in ~/.ssh and never leave your macOS device."),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(rgb(0x34d399))
                                    .child(format!("{} Keys Detected", keys.len())),
                            ),
                    ))
                    .when(is_kp, |d| d.child(key_cards))
                    .when(is_kp, |d| d.child(
                        div()
                            .p_3()
                            .rounded_xl()
                            .bg(theme.tab_active_bg)
                            .border_1()
                            .border_color(if ks_running {
                                rgb(0x10b981)
                            } else {
                                rgb(0x0284c7)
                            })
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .text_color(theme.fg)
                                                    .child("🌐 HTTP Authorized Key Server (/authorized_keys)"),
                                            )
                                            .child(
                                                div()
                                                    .id("keyserver-port-pill")
                                                    .px_2()
                                                    .py_0p5()
                                                    .rounded_sm()
                                                    .bg(if ks_running {
                                                        gpui::rgba(0x10b98128)
                                                    } else {
                                                        theme.border_inactive
                                                    })
                                                    .text_color(if ks_running {
                                                        rgb(0x34d399)
                                                    } else {
                                                        theme.fg
                                                    })
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .cursor(gpui::CursorStyle::IBeam)
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        view.ssh_state.active_input =
                                                            SshConsoleInputField::KeyServerPort;
                                                        cx.notify();
                                                    }))
                                                    .child(if ks_running {
                                                        format!("SERVING :{ks_port}")
                                                    } else {
                                                        format!("PORT :{ks_port}")
                                                    }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .id("copy-keyserver-bootstrap")
                                                    .px_2p5()
                                                    .py_1()
                                                    .rounded_md()
                                                    .bg(rgb(0x161f33))
                                                    .border_1()
                                                    .border_color(rgb(0x38bdf8))
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .text_color(rgb(0x38bdf8))
                                                    .cursor(gpui::CursorStyle::PointingHand)
                                                    .on_click(cx.listener(move |view, _, _, cx| {
                                                        cx.write_to_clipboard(
                                                            gpui::ClipboardItem::new_string(
                                                                bootstrap_for_copy.clone(),
                                                            ),
                                                        );
                                                        view.ssh_state.status_message = Some(
                                                            "📋 Copied curl authorized_keys bootstrap one-liner!"
                                                                .to_string(),
                                                        );
                                                        cx.notify();
                                                    }))
                                                    .child("📋 Copy curl Bootstrap"),
                                            )
                                            .child(
                                                div()
                                                    .id("toggle-keyserver-btn")
                                                    .px_3()
                                                    .py_1()
                                                    .rounded_md()
                                                    .bg(if ks_running {
                                                        rgb(0xef4444)
                                                    } else {
                                                        theme.border_active
                                                    })
                                                    .text_color(theme.bg)
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .cursor(gpui::CursorStyle::PointingHand)
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        if view.ssh_state.key_server_running {
                                                            if let Some(stop) =
                                                                view.ssh_state.key_server_stop.take()
                                                            {
                                                                stop.store(
                                                                    true,
                                                                    std::sync::atomic::Ordering::Relaxed,
                                                                );
                                                            }
                                                            view.ssh_state.key_server_running = false;
                                                            view.ssh_state.status_message = Some(
                                                                "■ Stopped HTTP Authorized Key Server."
                                                                    .to_string(),
                                                            );
                                                        } else {
                                                            let port = view
                                                                .ssh_state
                                                                .key_server_port
                                                                .parse::<u16>()
                                                                .unwrap_or(8787);
                                                            let stop = std::sync::Arc::new(
                                                                std::sync::atomic::AtomicBool::new(false),
                                                            );
                                                            match start_http_key_server(port, stop.clone())
                                                            {
                                                                Ok(addr) => {
                                                                    view.ssh_state.key_server_running =
                                                                        true;
                                                                    view.ssh_state.key_server_stop =
                                                                        Some(stop);
                                                                    view.ssh_state.status_message =
                                                                        Some(format!(
                                                                        "🟢 Key Server listening on http://{}/authorized_keys",
                                                                        addr
                                                                    ));
                                                                }
                                                                Err(e) => {
                                                                    view.ssh_state.status_message =
                                                                        Some(format!("⚠ {e}"));
                                                                }
                                                            }
                                                        }
                                                        cx.notify();
                                                    }))
                                                    .child(if ks_running {
                                                        "■ Stop Key Server"
                                                    } else {
                                                        "▶ Start Key Server (:8787)"
                                                    }),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .px_2p5()
                                    .py_1()
                                    .rounded_md()
                                    .bg(theme.bg)
                                    .border_1()
                                    .border_color(rgb(0x162032))
                                    .font_family("OpenDyslexic Nerd Font")
                                    .text_xs()
                                    .text_color(rgb(0x22d3ee))
                                    .child(bootstrap_cmd),
                            ),
                    ))
                    .into_any_element()
            }
            SshConsoleSection::ServerAndAgentHub => {
                let header = div()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(theme.fg)
                                    .child("🖧 SSH Server Hosting & SSH Agent Hub"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.fg)
                                    .child("Run an embedded macOS SSH server daemon and manage loaded credentials in $SSH_AUTH_SOCK"),
                            ),
                    )
                    .child(
                        div()
                            .p_1()
                            .rounded_lg()
                            .bg(theme.bg)
                            .border_1()
                            .border_color(theme.border_inactive)
                            .flex()
                            .flex_row()
                            .gap_1()
                            .child(
                                div()
                                    .id("subtab-server-hosting")
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .bg(if server_subtab == ServerHubSubtab::ServerHosting {
                                        theme.border_active
                                    } else {
                                        gpui::rgba(0x00000000)
                                    })
                                    .text_color(if server_subtab == ServerHubSubtab::ServerHosting {
                                        theme.bg
                                    } else {
                                        theme.fg
                                    })
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .cursor(gpui::CursorStyle::PointingHand)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.ssh_state.server_subtab =
                                            ServerHubSubtab::ServerHosting;
                                        cx.notify();
                                    }))
                                    .child("🖧 SSH Server Hosting"),
                            )
                            .child(
                                div()
                                    .id("subtab-agent-hub")
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .bg(if server_subtab == ServerHubSubtab::AgentHub {
                                        theme.border_active
                                    } else {
                                        gpui::rgba(0x00000000)
                                    })
                                    .text_color(if server_subtab == ServerHubSubtab::AgentHub {
                                        theme.bg
                                    } else {
                                        theme.fg
                                    })
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .cursor(gpui::CursorStyle::PointingHand)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.ssh_state.server_subtab = ServerHubSubtab::AgentHub;
                                        cx.notify();
                                    }))
                                    .child("🛡 SSH Agent Hub"),
                            )
                            .child(
                                div()
                                    .id("subtab-ops-agent")
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .bg(if server_subtab == ServerHubSubtab::OpsAgent {
                                        theme.border_active
                                    } else {
                                        gpui::rgba(0x00000000)
                                    })
                                    .text_color(if server_subtab == ServerHubSubtab::OpsAgent {
                                        theme.bg
                                    } else {
                                        theme.fg
                                    })
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .cursor(gpui::CursorStyle::PointingHand)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.ssh_state.server_subtab = ServerHubSubtab::OpsAgent;
                                        cx.notify();
                                    }))
                                    .child("🤖 NetOps Agent"),
                            ),
                    );

                let body = match server_subtab {
                    ServerHubSubtab::ServerHosting => {
                        let running = self.ssh_state.server_host.as_ref().is_some_and(|host| {
                            host.running.load(std::sync::atomic::Ordering::Acquire)
                        });
                        let s_port = self.ssh_state.server_port.clone();
                        let s_addr = self.ssh_state.server_listen_addr.clone();
                        let allow_pub = self.ssh_state.allow_pubkey_auth;
                        let allow_pw = self.ssh_state.allow_password_auth;
                        let port_focused = active_input == SshConsoleInputField::ServerPort;
                        let keys = DiscoveredSshKey::authorized();

                        div()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(
                                div()
                                    .p_3p5()
                                    .rounded_xl()
                                    .bg(theme.tab_active_bg)
                                    .border_1()
                                    .border_color(theme.border_inactive)
                                    .flex()
                                    .flex_row()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_0p5()
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap_2()
                                                    .child(
                                                        div()
                                                            .text_sm()
                                                            .font_weight(gpui::FontWeight::BOLD)
                                                            .text_color(theme.fg)
                                                            .child("Embedded SSH Server Daemon"),
                                                    )
                                                    .child(
                                                        div()
                                                            .px_2()
                                                            .py_0p5()
                                                            .rounded_sm()
                                                            .bg(if running {
                                                                gpui::rgba(0x10b98128)
                                                            } else {
                                                                theme.border_inactive
                                                            })
                                                            .text_color(if running {
                                                                rgb(0x34d399)
                                                            } else {
                                                                theme.fg
                                                            })
                                                            .text_xs()
                                                            .font_weight(gpui::FontWeight::BOLD)
                                                            .child(if running { "RUNNING" } else { "STOPPED" }),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.fg)
                                                    .child("Uses ~/.ssh/authorized_keys. WELL_SSH_SHARE_ROOT enables a transfer-only host. WELL_LAN_PEER_DISCOVERY=1 opts into IPv4 LAN discovery (bind SSH to a private address). Transfers require a pinned known_hosts entry and SSH key."),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .id("start-ssh-server-btn")
                                                    .px_4()
                                                    .py_2()
                                                    .rounded_lg()
                                                    .bg(if running {
                                                        rgb(0xef4444)
                                                    } else {
                                                        theme.border_active
                                                    })
                                                    .text_color(theme.bg)
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .cursor(gpui::CursorStyle::PointingHand)
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        if let Some(host)=view.ssh_state.server_host.take() {host.stop();view.ssh_state.server_running=false;}
                                                        else {
                                                            let address=format!("{}:{}",view.ssh_state.server_listen_addr,view.ssh_state.server_port).parse();
                                                            match address {
                                                                Ok(address)=>{view.ssh_state.server_host=Some(well_ssh::server::SshHost::start(well_ssh::server::HostConfig{address,public_key_auth:view.ssh_state.allow_pubkey_auth,password_auth:view.ssh_state.allow_password_auth,home:std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default(),user:std::env::var("USER").unwrap_or_default(),file_share_root:std::env::var_os("WELL_SSH_SHARE_ROOT").map(std::path::PathBuf::from),lan_discovery:matches!(std::env::var("WELL_LAN_PEER_DISCOVERY").as_deref(),Ok("1"))}));}
                                                                Err(e)=>{view.ssh_state.status_message=Some(format!("Invalid listen address: {e}"));}
                                                            }
                                                        }

                                                        cx.notify();
                                                    }))
                                                    .child(if running {
                                                        "■ Stop SSH Server"
                                                    } else {
                                                        "▶ Start SSH Server"
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .id("auto-cfg-ssh-server-btn")
                                                    .px_3()
                                                    .py_2()
                                                    .rounded_lg()
                                                    .bg(gpui::rgba(0x8b5cf628))
                                                    .border_1()
                                                    .border_color(rgb(0x8b5cf6))
                                                    .text_color(rgb(0xc4b5fd))
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .cursor(gpui::CursorStyle::PointingHand)
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        view.ssh_state.server_port = "2222".to_string();
                                                        view.ssh_state.server_listen_addr =
                                                            "127.0.0.1"
                                                                .to_string();
                                                        if view.ssh_state.server_host.is_some(){view.ssh_state.status_message=Some("Stop the SSH host before changing authentication".into());cx.notify();return;}
                                                        view.ssh_state.allow_pubkey_auth = true;
                                                        cx.notify();
                                                    }))
                                                    .child("⚡ 1-Click Auto-Configure"),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_3()
                                    .child(
                                        div()
                                            .flex_1()
                                            .p_3p5()
                                            .rounded_xl()
                                            .bg(theme.tab_active_bg)
                                            .border_1()
                                            .border_color(theme.border_inactive)
                                            .flex()
                                            .flex_col()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .text_color(theme.fg)
                                                    .child("Listener Configuration"),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.fg)
                                                    .child("Server Port (Unprivileged > 1024)"),
                                            )
                                            .child(
                                                div()
                                                    .id("server-port-input")
                                                    .px_3()
                                                    .py_1p5()
                                                    .rounded_md()
                                                    .bg(theme.bg)
                                                    .border_1()
                                                    .border_color(if port_focused {
                                                        theme.border_active
                                                    } else {
                                                        theme.border_inactive
                                                    })
                                                    .font_family("OpenDyslexic Nerd Font")
                                                    .text_xs()
                                                    .text_color(theme.fg)
                                                    .cursor(gpui::CursorStyle::IBeam)
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        view.ssh_state.active_input =
                                                            SshConsoleInputField::ServerPort;
                                                        cx.notify();
                                                    }))
                                                    .child(if port_focused {
                                                        format!("{s_port}│")
                                                    } else {
                                                        s_port
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.fg)
                                                    .child("Listen Interface Address"),
                                            )
                                            .child(
                                                div()
                                                    .id("server-listen-addr-input")
                                                    .px_3()
                                                    .py_1p5()
                                                    .rounded_md()
                                                    .bg(theme.bg)
                                                    .border_1()
                                                    .border_color(
                                                        if active_input
                                                            == SshConsoleInputField::ServerListenAddr
                                                        {
                                                            theme.border_active
                                                        } else {
                                                            theme.border_inactive
                                                        },
                                                    )
                                                    .font_family("OpenDyslexic Nerd Font")
                                                    .text_xs()
                                                    .text_color(theme.fg)
                                                    .cursor(gpui::CursorStyle::IBeam)
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        view.ssh_state.active_input =
                                                            SshConsoleInputField::ServerListenAddr;
                                                        cx.notify();
                                                    }))
                                                    .child(s_addr),
                                            )
                                            .child(
                                                div()
                                                    .id("toggle-srv-pubkey")
                                                    .text_xs()
                                                    .text_color(theme.fg)
                                                    .cursor(gpui::CursorStyle::PointingHand)
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        view.ssh_state.allow_pubkey_auth =
                                                            !view.ssh_state.allow_pubkey_auth;
                                                        cx.notify();
                                                    }))
                                                    .child(if allow_pub {
                                                        "☑ Allow Public Key Authentication (Recommended)"
                                                    } else {
                                                        "☐ Allow Public Key Authentication (Recommended)"
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .id("toggle-srv-pw")
                                                    .text_xs()
                                                    .text_color(theme.fg)
                                                    .cursor(gpui::CursorStyle::PointingHand)
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        if view.ssh_state.server_host.is_some(){view.ssh_state.status_message=Some("Stop the SSH host before changing authentication".into());cx.notify();return;}
                                                        view.ssh_state.allow_password_auth =
                                                            !view.ssh_state.allow_password_auth;
                                                        cx.notify();
                                                    }))
                                                    .child(if allow_pw {
                                                        "☑ Allow Password Authentication"
                                                    } else {
                                                        "☐ Allow Password Authentication"
                                                    }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .p_3p5()
                                            .rounded_xl()
                                            .bg(theme.tab_active_bg)
                                            .border_1()
                                            .border_color(theme.border_inactive)
                                            .flex()
                                            .flex_col()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .text_color(theme.fg)
                                                    .child("Host Key Security"),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.fg)
                                                    .child("Algorithm & Key Path"),
                                            )
                                            .child(
                                                div()
                                                    .font_family("OpenDyslexic Nerd Font")
                                                    .text_xs()
                                                    .text_color(rgb(0x38bdf8))
                                                    .child("ED25519 (~/.theia/ssh_server/ssh_host_ed25519_key)"),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.fg)
                                                    .child("Host Key Fingerprint"),
                                            )
                                            .child(
                                                div()
                                                    .px_3()
                                                    .py_1p5()
                                                    .rounded_md()
                                                    .bg(theme.bg)
                                                    .border_1()
                                                    .border_color(theme.border_inactive)
                                                    .font_family("OpenDyslexic Nerd Font")
                                                    .text_xs()
                                                    .text_color(theme.fg)
                                                    .child("Host fingerprint is shown after startup"),
                                            )
                                            .child(
                                                div()
                                                    .p_2p5()
                                                    .rounded_lg()
                                                    .bg(gpui::rgba(0x06b6d414))
                                                    .border_1()
                                                    .border_color(rgb(0x0e7490))
                                                    .text_xs()
                                                    .text_color(rgb(0x7dd3fc))
                                                    .child("ⓘ Dedicated SSH listener and host keys. Authenticated shells run as your local OS user."),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .p_3p5()
                                    .rounded_xl()
                                    .bg(theme.tab_active_bg)
                                    .border_1()
                                    .border_color(theme.border_inactive)
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .justify_between()
                                            .items_center()
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_col()
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .font_weight(gpui::FontWeight::BOLD)
                                                            .text_color(theme.fg)
                                                            .child(format!("Authorized Public Keys ({})", keys.len())),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(theme.fg)
                                                            .child("Clients whose public keys appear below can authenticate via SSH key"),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .id("add-pubkey-to-server-btn")
                                                    .px_2p5()
                                                    .py_1()
                                                    .rounded_md()
                                                    .bg(theme.border_active)
                                                    .text_color(theme.bg)
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .cursor(gpui::CursorStyle::PointingHand)
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        view.ssh_state.status_message=Some(match cx.read_from_clipboard().and_then(|item|item.text()) {
                                                            Some(line)=>match ssh_console::authorize_public_key(&line){Ok(())=>"Public key authorized. Restart the SSH host to apply.".into(),Err(e)=>e},
                                                            None=>"Copy an OpenSSH client public key first".into(),
                                                        });

                                                        cx.notify();
                                                    }))
                                                    .child("+ Add Public Key"),
                                            ),
                                    )
                                    .children(keys.into_iter().enumerate().map(|(ki, k)| {
                                        div()
                                            .id(("auth-key-row", ki))
                                            .px_3()
                                            .py_1p5()
                                            .rounded_md()
                                            .bg(theme.bg)
                                            .border_1()
                                            .border_color(rgb(0x162032))
                                            .flex()
                                            .flex_row()
                                            .justify_between()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .font_family("OpenDyslexic Nerd Font")
                                                    .text_xs()
                                                    .text_color(theme.fg)
                                                    .child(k.public_key_line),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgb(0x64748b))
                                                    .cursor(gpui::CursorStyle::PointingHand)
                                                    .child("🗑"),
                                            )
                                    })),
                            )
                            .child(
                                div()
                                    .px_3()
                                    .py_1p5()
                                    .rounded_lg()
                                    .bg(theme.bg)
                                    .border_1()
                                    .border_color(theme.border_inactive)
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .child(div().text_xs().text_color(theme.border_active).child("⚡"))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_family("OpenDyslexic Nerd Font")
                                            .text_color(rgb(0x64748b))
                                            .child("Recent SSH Daemon Logs (~/.theia/ssh_server/sshd.log)"),
                                    ),
                            )
                            .into_any_element()
                    }
                    ServerHubSubtab::AgentHub => {
                        let sock = std::env::var("SSH_AUTH_SOCK")
                            .unwrap_or_else(|_| "/var/run/com.apple.launchd.Listeners".to_string());
                        let a_key = self.ssh_state.agent_key_path.clone();
                        let a_focused = active_input == SshConsoleInputField::AgentKeyPath;
                        let loaded_ids = DiscoveredSshKey::query_loaded_agent_identities();

                        div()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(
                                div()
                                    .p_3p5()
                                    .rounded_xl()
                                    .bg(theme.tab_active_bg)
                                    .border_1()
                                    .border_color(rgb(0x0e7490))
                                    .flex()
                                    .flex_row()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_0p5()
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap_2()
                                                    .child(
                                                        div()
                                                            .text_sm()
                                                            .font_weight(gpui::FontWeight::BOLD)
                                                            .text_color(theme.fg)
                                                            .child("macOS SSH Authentication Agent ($SSH_AUTH_SOCK)"),
                                                    )
                                                    .child(
                                                        div()
                                                            .px_2()
                                                            .py_0p5()
                                                            .rounded_sm()
                                                            .bg(gpui::rgba(0x06b6d428))
                                                            .text_color(rgb(0x22d3ee))
                                                            .text_xs()
                                                            .font_weight(gpui::FontWeight::BOLD)
                                                            .child("CONNECTED"),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .font_family("OpenDyslexic Nerd Font")
                                                    .text_xs()
                                                    .text_color(rgb(0x64748b))
                                                    .child(sock),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("agent-load-all-btn")
                                            .px_3()
                                            .py_1p5()
                                            .rounded_lg()
                                            .bg(gpui::rgba(0x8b5cf628))
                                            .border_1()
                                            .border_color(rgb(0x8b5cf6))
                                            .text_color(rgb(0xc4b5fd))
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                let _ = std::process::Command::new("ssh-add").output();
                                                view.ssh_state.status_message = Some(
                                                    "⚡ Ran ssh-add to load default ~/.ssh identities into $SSH_AUTH_SOCK."
                                                        .to_string(),
                                                );
                                                cx.notify();
                                            }))
                                            .child("⚡ 1-Click Auto-Load Keys"),
                                    ),
                            )
                            .child(
                                div()
                                    .p_3p5()
                                    .rounded_xl()
                                    .bg(theme.tab_active_bg)
                                    .border_1()
                                    .border_color(theme.border_inactive)
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .text_color(theme.fg)
                                            .child("Add SSH Key to Agent (ssh-add)"),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .gap_2()
                                            .items_center()
                                            .child(
                                                div()
                                                    .id("agent-key-input")
                                                    .flex_1()
                                                    .px_3()
                                                    .py_2()
                                                    .rounded_md()
                                                    .bg(theme.bg)
                                                    .border_1()
                                                    .border_color(if a_focused {
                                                        theme.border_active
                                                    } else {
                                                        theme.border_inactive
                                                    })
                                                    .font_family("OpenDyslexic Nerd Font")
                                                    .text_xs()
                                                    .text_color(theme.fg)
                                                    .cursor(gpui::CursorStyle::IBeam)
                                                    .on_click(cx.listener(|view, _, window, cx| {
                                                        view.ssh_state.active_input =
                                                            SshConsoleInputField::AgentKeyPath;
                                                        window.focus(&view.ssh_focus_handle);
                                                        cx.notify();
                                                    }))
                                                    .child(if a_focused {
                                                        format!("{a_key}│")
                                                    } else {
                                                        a_key
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .id("agent-add-exec-btn")
                                                    .px_3p5()
                                                    .py_2()
                                                    .rounded_md()
                                                    .bg(theme.border_active)
                                                    .text_color(theme.bg)
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .cursor(gpui::CursorStyle::PointingHand)
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        let k = view.ssh_state.agent_key_path.clone();
                                                        let expanded = if let (Some(rest), Ok(home)) =
                                                            (k.strip_prefix("~/"), std::env::var("HOME"))
                                                        {
                                                            format!("{home}/{rest}")
                                                        } else {
                                                            k.clone()
                                                        };
                                                        let _ = std::process::Command::new("ssh-add")
                                                            .arg(&expanded)
                                                            .output();
                                                        view.ssh_state.status_message = Some(format!(
                                                            "🛡 Executed ssh-add '{}' into $SSH_AUTH_SOCK.",
                                                            k
                                                        ));
                                                        cx.notify();
                                                    }))
                                                    .child("+ Add to Agent"),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .p_3p5()
                                    .rounded_xl()
                                    .bg(theme.tab_active_bg)
                                    .border_1()
                                    .border_color(theme.border_inactive)
                                    .flex()
                                    .flex_col()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .justify_between()
                                            .items_center()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .text_color(theme.fg)
                                                    .child(format!(
                                                        "Loaded Key Identities in Memory ({})",
                                                        loaded_ids.len()
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_family("OpenDyslexic Nerd Font")
                                                    .text_color(rgb(0x64748b))
                                                    .child("Queried via ssh-add -l"),
                                            ),
                                    )
                                    .children(if loaded_ids.is_empty() {
                                        vec![div()
                                            .py_2()
                                            .text_xs()
                                            .text_color(rgb(0x64748b))
                                            .child("No identities currently loaded in ssh-agent. Click '⚡ 1-Click Auto-Load Keys' or '+ Add to Agent' above.")]
                                    } else {
                                        loaded_ids
                                            .into_iter()
                                            .map(|line| {
                                                div()
                                                    .px_3()
                                                    .py_1p5()
                                                    .rounded_md()
                                                    .bg(theme.bg)
                                                    .border_1()
                                                    .border_color(rgb(0x162032))
                                                    .font_family("OpenDyslexic Nerd Font")
                                                    .text_xs()
                                                    .text_color(rgb(0x34d399))
                                                    .child(line)
                                            })
                                            .collect()
                                    }),
                            )
                            .child(
                                div()
                                    .p_3()
                                    .rounded_lg()
                                    .bg(gpui::rgba(0x8b5cf614))
                                    .border_1()
                                    .border_color(rgb(0x8b5cf6))
                                    .text_xs()
                                    .text_color(rgb(0xc4b5fd))
                                    .child("ⓘ SSH Agent Forwarding (ssh -A): Keys loaded in Theia's SSH Agent Hub are automatically leveraged for public-key authentication. When you connect to remote bastion servers, agent forwarding allows the remote server to securely authenticate against internal git repositories or downstream servers without storing private keys remotely."),
                            )
                            .into_any_element()
                    }
                    ServerHubSubtab::OpsAgent => {
                        let lan_ip = self.ssh_state.pxe_server_ip.clone();
                        let target_host = self.ssh_state.net_target_host.clone();
                        div()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(
                                div()
                                    .p_3p5()
                                    .rounded_xl()
                                    .bg(theme.tab_active_bg)
                                    .border_1()
                                    .border_color(rgb(0x8b5cf6))
                                    .flex()
                                    .flex_row()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_0p5()
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap_2()
                                                    .child(
                                                        div()
                                                            .text_sm()
                                                            .font_weight(gpui::FontWeight::BOLD)
                                                            .text_color(theme.fg)
                                                            .child("🤖 Well Helper — NetOps & Bare-Metal Tools"),
                                                    )
                                                    .child(
                                                        div()
                                                            .px_2()
                                                            .py_0p5()
                                                            .rounded_sm()
                                                            .bg(gpui::rgba(0x10b98128))
                                                            .text_color(rgb(0x34d399))
                                                            .text_xs()
                                                            .font_weight(gpui::FontWeight::BOLD)
                                                            .child("READY"),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.fg)
                                                    .child("Orchestrates SSH tunnels, Key Server bootstrap, PXE Option 43 TLV verification, SMB mounts, and UEFI QEMU harnesses."),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_3()
                                    .child(
                                        div()
                                            .flex_1()
                                            .p_3p5()
                                            .rounded_xl()
                                            .bg(theme.tab_active_bg)
                                            .border_1()
                                            .border_color(theme.border_inactive)
                                            .flex()
                                            .flex_col()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .text_color(rgb(0x22d3ee))
                                                    .child("1. Key Server & AgentOS Netboot"),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.fg)
                                                    .child(format!(
                                                        "Starts the key server on {lan_ip}:8787 and opens the real netboot companion for sudo authorization."
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .id("agent-start-all-services")
                                                    .px_3()
                                                    .py_1p5()
                                                    .rounded_md()
                                                    .bg(theme.border_active)
                                                    .text_color(theme.bg)
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .cursor(gpui::CursorStyle::PointingHand)
                                                    .on_click(cx.listener(|view, _, window, cx| {
                                                        if !view.ssh_state.key_server_running {
                                                            let stop=std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                                                            match start_http_key_server(8787,stop.clone()) {
                                                                Ok(_)=>{view.ssh_state.key_server_running=true;view.ssh_state.key_server_stop=Some(stop);}
                                                                Err(e)=>{view.ssh_state.status_message=Some(e);cx.notify();return;}
                                                            }
                                                        }
                                                        match view.netboot_command() {
                                                            Ok(command)=>view.dispatch_command_to_split_pane(&command,window,cx),
                                                            Err(e)=>{view.ssh_state.status_message=Some(e);cx.notify();}
                                                        }
                                                    }))
                                                    .child("⚡ Activate Key Server + PXE Boot Server"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .p_3p5()
                                            .rounded_xl()
                                            .bg(theme.tab_active_bg)
                                            .border_1()
                                            .border_color(theme.border_inactive)
                                            .flex()
                                            .flex_col()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .text_color(rgb(0x34d399))
                                                    .child("2. Deep Host & Subnet Security Audit"),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.fg)
                                                    .child(format!(
                                                        "Scans {target_host} across 15 ports (SSH, DHCP, TFTP, SMB, ProxyDHCP 4011) and refreshes ARP neighbors."
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .id("agent-run-net-audit")
                                                    .px_3()
                                                    .py_1p5()
                                                    .rounded_md()
                                                    .bg(rgb(0x10b981))
                                                    .text_color(theme.bg)
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .cursor(gpui::CursorStyle::PointingHand)
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        let host = view.ssh_state.net_target_host.clone();
                                                        view.ssh_state.net_port_scan =
                                                            run_fast_port_scan(&host);
                                                        view.ssh_state.net_arp_entries =
                                                            discover_arp_neighbors();
                                                        view.ssh_state.section =
                                                            SshConsoleSection::NetworkTools;
                                                        view.ssh_state.status_message = Some(format!(
                                                            "🤖 NetOps Agent: Completed 15-port scan on {host} & refreshed ARP table."
                                                        ));
                                                        cx.notify();
                                                    }))
                                                    .child("🔍 Run Full Port & ARP Audit"),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .p_3p5()
                                    .rounded_xl()
                                    .bg(theme.tab_active_bg)
                                    .border_1()
                                    .border_color(theme.border_inactive)
                                    .flex()
                                    .flex_row()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_0p5()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .text_color(theme.fg)
                                                    .child("3. Interactive Pythia AI + Well Helper Terminal Session"),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.fg)
                                                    .child("Spawn a split terminal pane running live network interface, route, and SSH agent telemetry."),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("agent-spawn-diag-pane")
                                            .px_3p5()
                                            .py_1p5()
                                            .rounded_md()
                                            .bg(gpui::rgba(0x8b5cf628))
                                            .border_1()
                                            .border_color(rgb(0x8b5cf6))
                                            .text_color(rgb(0xc4b5fd))
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.dispatch_command_to_split_pane(
                                                    "ifconfig | grep -E '^[a-z0-9]+:|inet ' && arp -a && ssh-add -l",
                                                    window,
                                                    cx,
                                                );
                                            }))
                                            .child("🪟 Launch Telemetry Split Pane"),
                                    ),
                            )
                            .into_any_element()
                    }
                };

                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(header)
                    .child(body)
                    .into_any_element()
            }
            SshConsoleSection::PxeAndBootloader => self.render_agentos_boot(cx).into_any_element(),
            SshConsoleSection::SmbShares => {
                let shares = self.ssh_state.smb_shares.clone();
                let s_host = self.ssh_state.smb_draft_host.clone();
                let s_share = self.ssh_state.smb_draft_share.clone();
                let s_user = self.ssh_state.smb_draft_user.clone();
                let host_foc = active_input == SshConsoleInputField::SmbServerHost;
                let share_foc = active_input == SshConsoleInputField::SmbShareName;
                let user_foc = active_input == SshConsoleInputField::SmbUsername;

                let mut share_cards = div().flex().flex_col().gap_2p5();
                for (sidx, share) in shares.iter().take(3).enumerate() {
                    let stitle = share.title.clone();
                    let badge = share.purpose_badge.clone();
                    let url = share.smb_url();
                    let url_open = url.clone();
                    let url_copy = url.clone();
                    let mount_cmd = share.mount_smbfs_command();
                    let mount_pt = share.mount_point.clone();
                    let mounted = share.is_mounted();

                    share_cards = share_cards.child(
                        div()
                            .id(("smb-share-card", sidx))
                            .p_3()
                            .rounded_xl()
                            .bg(theme.tab_active_bg)
                            .border_1()
                            .border_color(if mounted {
                                rgb(0x10b981)
                            } else {
                                theme.border_inactive
                            })
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .px_2()
                                                    .py_0p5()
                                                    .rounded_sm()
                                                    .bg(rgb(0x0d2833))
                                                    .text_color(rgb(0x2ac3de))
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .child(badge),
                                            )
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .text_color(theme.fg)
                                                    .child(stitle),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(if mounted {
                                                rgb(0x34d399)
                                            } else {
                                                rgb(0x64748b)
                                            })
                                            .child(if mounted {
                                                format!("● Mounted ({mount_pt})")
                                            } else {
                                                format!("● Unmounted ({mount_pt})")
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .px_3()
                                            .py_1()
                                            .rounded_md()
                                            .bg(theme.bg)
                                            .border_1()
                                            .border_color(rgb(0x162032))
                                            .font_family("OpenDyslexic Nerd Font")
                                            .text_xs()
                                            .text_color(rgb(0x22d3ee))
                                            .child(url),
                                    )
                                    .child(
                                        div()
                                            .id(("smb-open-finder", sidx))
                                            .flex_shrink_0()
                                            .px_2p5()
                                            .py_1()
                                            .rounded_md()
                                            .bg(theme.border_active)
                                            .text_color(theme.bg)
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                let _ = std::process::Command::new("open")
                                                    .arg(&url_open)
                                                    .spawn();
                                                view.ssh_state.status_message = Some(format!(
                                                    "📂 Opened {} in macOS Finder SMB mounter.",
                                                    url_open
                                                ));
                                                cx.notify();
                                            }))
                                            .child("📂 Mount in Finder"),
                                    )
                                    .child(
                                        div()
                                            .id(("smb-mount-cli", sidx))
                                            .flex_shrink_0()
                                            .px_2p5()
                                            .py_1()
                                            .rounded_md()
                                            .bg(rgb(0x161f33))
                                            .border_1()
                                            .border_color(rgb(0x38bdf8))
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .text_color(rgb(0x38bdf8))
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(move |view, _, window, cx| {
                                                view.dispatch_command_to_split_pane(
                                                    &mount_cmd, window, cx,
                                                );
                                            }))
                                            .child("🪟 Mount in Split"),
                                    )
                                    .child(
                                        div()
                                            .id(("smb-copy-url", sidx))
                                            .flex_shrink_0()
                                            .px_2p5()
                                            .py_1()
                                            .rounded_md()
                                            .bg(rgb(0x161f33))
                                            .border_1()
                                            .border_color(rgb(0x26324d))
                                            .text_xs()
                                            .text_color(theme.fg)
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                cx.write_to_clipboard(
                                                    gpui::ClipboardItem::new_string(
                                                        url_copy.clone(),
                                                    ),
                                                );
                                                view.ssh_state.status_message = Some(format!(
                                                    "📋 Copied {} to clipboard",
                                                    url_copy
                                                ));
                                                cx.notify();
                                            }))
                                            .child("📋 Copy URL"),
                                    ),
                            ),
                    );
                }

                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_base()
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .text_color(theme.fg)
                                            .child("📁 SMB / CIFS Network Shares & Netboot Payload Mounts"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.fg)
                                            .child("Mount PXE boot shares (WinPE / Kickstart / ISOs) and remote SMB3 volumes directly into /Volumes"),
                                    ),
                            )
                            .child(
                                div()
                                    .id("add-smb-share-btn")
                                    .px_3p5()
                                    .py_1p5()
                                    .rounded_lg()
                                    .bg(rgb(0x10b981))
                                    .text_color(theme.bg)
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .cursor(gpui::CursorStyle::PointingHand)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        let host = view.ssh_state.smb_draft_host.trim().to_string();
                                        let share = view.ssh_state.smb_draft_share.trim().to_string();
                                        let user = view.ssh_state.smb_draft_user.trim().to_string();
                                        if !host.is_empty() && !share.is_empty() {
                                            view.ssh_state.smb_shares.insert(
                                                0,
                                                SmbShareEntry {
                                                    title: format!("{share} on {host}"),
                                                    server_host: host,
                                                    share_name: share.clone(),
                                                    username: user,
                                                    mount_point: format!("/Volumes/{share}"),
                                                    purpose_badge: "SMB3".into(),
                                                },
                                            );
                                            view.ssh_state.status_message = Some(format!(
                                                "✓ Added SMB share //{} to catalog.",
                                                share
                                            ));
                                            cx.notify();
                                        }
                                    }))
                                    .child("+ Add SMB Share"),
                            ),
                    )
                    .child(
                        div()
                            .px_3()
                            .py_2()
                            .rounded_lg()
                            .bg(theme.tab_active_bg)
                            .border_1()
                            .border_color(theme.border_inactive)
                            .flex()
                            .flex_row()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .id("smb-host-input")
                                    .flex_1()
                                    .px_2p5()
                                    .py_1()
                                    .rounded_md()
                                    .bg(theme.bg)
                                    .border_1()
                                    .border_color(if host_foc {
                                        theme.border_active
                                    } else {
                                        theme.border_inactive
                                    })
                                    .font_family("OpenDyslexic Nerd Font")
                                    .text_xs()
                                    .text_color(rgb(0x22d3ee))
                                    .cursor(gpui::CursorStyle::IBeam)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.ssh_state.active_input =
                                            SshConsoleInputField::SmbServerHost;
                                        cx.notify();
                                    }))
                                    .child(if host_foc {
                                        format!("Server: {s_host}│")
                                    } else {
                                        format!("Server: {s_host}")
                                    }),
                            )
                            .child(
                                div()
                                    .id("smb-share-input")
                                    .flex_1()
                                    .px_2p5()
                                    .py_1()
                                    .rounded_md()
                                    .bg(theme.bg)
                                    .border_1()
                                    .border_color(if share_foc {
                                        theme.border_active
                                    } else {
                                        theme.border_inactive
                                    })
                                    .font_family("OpenDyslexic Nerd Font")
                                    .text_xs()
                                    .text_color(rgb(0x34d399))
                                    .cursor(gpui::CursorStyle::IBeam)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.ssh_state.active_input =
                                            SshConsoleInputField::SmbShareName;
                                        cx.notify();
                                    }))
                                    .child(if share_foc {
                                        format!("Share: {s_share}│")
                                    } else {
                                        format!("Share: {s_share}")
                                    }),
                            )
                            .child(
                                div()
                                    .id("smb-user-input")
                                    .px_2p5()
                                    .py_1()
                                    .rounded_md()
                                    .bg(theme.bg)
                                    .border_1()
                                    .border_color(if user_foc {
                                        theme.border_active
                                    } else {
                                        theme.border_inactive
                                    })
                                    .font_family("OpenDyslexic Nerd Font")
                                    .text_xs()
                                    .text_color(theme.fg)
                                    .cursor(gpui::CursorStyle::IBeam)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.ssh_state.active_input =
                                            SshConsoleInputField::SmbUsername;
                                        cx.notify();
                                    }))
                                    .child(if user_foc {
                                        format!("User: {s_user}│")
                                    } else {
                                        format!("User: {s_user}")
                                    }),
                            ),
                    )
                    .child(share_cards)
                    .into_any_element()
            }
            SshConsoleSection::PeerSharing => {
                let candidates = self.ssh_state.peer_candidates.clone();
                let busy = self.ssh_state.peer_discovery_busy;
                let peers = self.ssh_state.peer_registry.peers.clone();
                let mut candidate_rows = div().flex().flex_col().gap_2();
                for (index, candidate) in candidates.iter().enumerate() {
                    let candidate_for_form = candidate.clone();
                    candidate_rows = candidate_rows.child(
                        div()
                            .id(("peer-candidate", index))
                            .p_3()
                            .rounded_lg()
                            .bg(theme.tab_active_bg)
                            .border_1()
                            .border_color(theme.border_inactive)
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(theme.fg)
                                    .child(candidate.display_name.clone()),
                            )
                            .child(div().text_xs().text_color(theme.fg).child(format!(
                                "{}:{} · UNTRUSTED CANDIDATE",
                                candidate.address, candidate.ssh_port
                            )))
                            .child(
                                div()
                                    .id(("use-peer-candidate", index))
                                    .px_2()
                                    .py_1()
                                    .rounded_md()
                                    .bg(theme.border_active)
                                    .text_xs()
                                    .text_color(theme.bg)
                                    .cursor(gpui::CursorStyle::PointingHand)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.ssh_state.peer_draft.name =
                                            candidate_for_form.display_name.clone();
                                        view.ssh_state.peer_draft.address =
                                            candidate_for_form.address.to_string();
                                        view.ssh_state.peer_draft.port =
                                            candidate_for_form.ssh_port.to_string();
                                        view.ssh_state.peer_draft_field = PeerDraftField::User;
                                        view.ssh_state.active_input =
                                            SshConsoleInputField::PeerDraft;
                                        cx.notify();
                                    }))
                                    .child("Use candidate details (still untrusted)"),
                            ),
                    );
                }
                if candidates.is_empty() {
                    candidate_rows = candidate_rows.child(
                        div()
                            .p_3()
                            .text_sm()
                            .text_color(theme.fg)
                            .child("No candidates discovered yet. Discovery never pairs or connects automatically."),
                    );
                }
                let peer_inputs = [
                    (
                        PeerDraftField::Name,
                        "Peer name",
                        self.ssh_state.peer_draft.name.clone(),
                    ),
                    (
                        PeerDraftField::Address,
                        "LAN IP address",
                        self.ssh_state.peer_draft.address.clone(),
                    ),
                    (
                        PeerDraftField::Port,
                        "SSH port",
                        self.ssh_state.peer_draft.port.clone(),
                    ),
                    (
                        PeerDraftField::User,
                        "SSH user",
                        self.ssh_state.peer_draft.user.clone(),
                    ),
                    (
                        PeerDraftField::IdentityFile,
                        "SSH identity file",
                        self.ssh_state.peer_draft.identity_file.clone(),
                    ),
                    (
                        PeerDraftField::Fingerprint,
                        "Verified host fingerprint (SHA256:…)",
                        self.ssh_state.peer_draft.fingerprint.clone(),
                    ),
                    (
                        PeerDraftField::LocalPath,
                        "Local source/destination path",
                        self.ssh_state.peer_draft.local_path.clone(),
                    ),
                    (
                        PeerDraftField::RemotePath,
                        "Remote relative path (within share)",
                        self.ssh_state.peer_draft.remote_path.clone(),
                    ),
                    (
                        PeerDraftField::TunnelLocalPort,
                        "Tunnel local loopback port",
                        self.ssh_state.peer_draft.tunnel_local_port.clone(),
                    ),
                    (
                        PeerDraftField::TunnelRemotePort,
                        "Tunnel peer port",
                        self.ssh_state.peer_draft.tunnel_remote_port.clone(),
                    ),
                ];
                let mut peer_form = div().flex().flex_col().gap_1();
                for (index, (field, label, value)) in peer_inputs.into_iter().enumerate() {
                    let selected = self.ssh_state.active_input == SshConsoleInputField::PeerDraft
                        && self.ssh_state.peer_draft_field == field;
                    peer_form = peer_form.child(
                        div()
                            .id(("peer-draft-field", index))
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(if selected {
                                theme.border_active
                            } else {
                                theme.bg
                            })
                            .text_xs()
                            .text_color(theme.fg)
                            .cursor(gpui::CursorStyle::IBeam)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.ssh_state.active_input = SshConsoleInputField::PeerDraft;
                                view.ssh_state.peer_draft_field = field;
                                cx.notify();
                            }))
                            .child(format!(
                                "{label}: {}{}",
                                if value.is_empty() { "<empty>" } else { &value },
                                if selected { " │" } else { "" }
                            )),
                    );
                }

                let mut peer_cards = div().flex().flex_col().gap_2();
                if peers.is_empty() {
                    peer_cards = peer_cards
                        .child(div().p_3().text_sm().text_color(theme.fg).child(
                        "No trusted peers yet. Verify a fingerprint out of band before pairing.",
                    ));
                }
                for (index, peer) in peers.iter().enumerate() {
                    let peer_id = peer.id.clone();
                    let peer_send = peer.clone();
                    let peer_receive = peer.clone();
                    let peer_start_tunnel = peer.clone();
                    let peer_remove = peer.clone();
                    let active_tunnel = self
                        .ssh_state
                        .peer_tunnels
                        .iter()
                        .find(|tunnel| tunnel.peer_id == peer.id);
                    let running = active_tunnel.is_some();
                    let tunnel_status = active_tunnel
                        .map(|tunnel| {
                            format!(
                                "Managed tunnel: 127.0.0.1:{} → peer:{}",
                                tunnel.local_port, tunnel.peer_port
                            )
                        })
                        .unwrap_or_else(|| "No managed tunnel".into());
                    let mut peer_card = div()
                        .id(("trusted-peer-card", index))
                        .p_3()
                        .rounded_lg()
                        .bg(theme.tab_active_bg)
                        .border_1()
                        .border_color(if running {
                            rgb(0x10b981)
                        } else {
                            theme.border_inactive
                        })
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(theme.fg)
                                .child(peer.name.clone()),
                        )
                        .child(div().text_xs().text_color(theme.fg).child(format!(
                            "{}:{} · {} · {}",
                            peer.address, peer.ssh_port, peer.ssh_user, peer.host_fingerprint
                        )))
                        .child(
                            div()
                                .text_xs()
                                .text_color(if running { rgb(0x34d399) } else { theme.fg })
                                .child(tunnel_status),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap_2()
                                .child(
                                    div()
                                        .id(("trusted-peer-send", index))
                                        .px_2()
                                        .py_1()
                                        .rounded_md()
                                        .bg(theme.border_active)
                                        .text_xs()
                                        .text_color(theme.bg)
                                        .cursor(if self.ssh_state.peer_transfer_busy {
                                            gpui::CursorStyle::Arrow
                                        } else {
                                            gpui::CursorStyle::PointingHand
                                        })
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.spawn_peer_transfer(peer_send.clone(), true, cx);
                                        }))
                                        .child("Send selected file"),
                                )
                                .child(
                                    div()
                                        .id(("trusted-peer-receive", index))
                                        .px_2()
                                        .py_1()
                                        .rounded_md()
                                        .bg(theme.border_active)
                                        .text_xs()
                                        .text_color(theme.bg)
                                        .cursor(if self.ssh_state.peer_transfer_busy {
                                            gpui::CursorStyle::Arrow
                                        } else {
                                            gpui::CursorStyle::PointingHand
                                        })
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.spawn_peer_transfer(
                                                peer_receive.clone(),
                                                false,
                                                cx,
                                            );
                                        }))
                                        .child("Receive selected file"),
                                )
                                .child(
                                    div()
                                        .id(("trusted-peer-tunnel", index))
                                        .px_2()
                                        .py_1()
                                        .rounded_md()
                                        .bg(if running {
                                            rgb(0x991b1b)
                                        } else {
                                            theme.border_active
                                        })
                                        .text_xs()
                                        .text_color(theme.bg)
                                        .cursor(gpui::CursorStyle::PointingHand)
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            if running {
                                                view.stop_peer_tunnel(&peer_id, cx);
                                            } else {
                                                view.start_peer_tunnel(
                                                    peer_start_tunnel.clone(),
                                                    cx,
                                                );
                                            }
                                        }))
                                        .child(if running {
                                            "Stop tunnel"
                                        } else {
                                            "Start loopback tunnel"
                                        }),
                                )
                                .child(
                                    div()
                                        .id(("trusted-peer-remove", index))
                                        .px_2()
                                        .py_1()
                                        .rounded_md()
                                        .bg(rgb(0x7f1d1d))
                                        .text_xs()
                                        .text_color(theme.fg)
                                        .cursor(gpui::CursorStyle::PointingHand)
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.remove_trusted_peer(&peer_remove, cx);
                                        }))
                                        .child("Remove trust"),
                                ),
                        );
                    if self.ssh_state.peer_transfer_busy {
                        peer_card =
                            peer_card.child(div().text_xs().text_color(theme.fg).child(format!(
                                "Transfer: {} / {} bytes",
                                self.ssh_state.peer_transfer_progress.0,
                                self.ssh_state.peer_transfer_progress.1
                            )));
                    }
                    if running {
                        let refresh_id = peer.id.clone();
                        peer_card = peer_card.child(
                            div()
                                .id(("trusted-peer-refresh-tunnel", index))
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .bg(theme.border_inactive)
                                .text_xs()
                                .text_color(theme.fg)
                                .cursor(gpui::CursorStyle::PointingHand)
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.refresh_peer_tunnel(&refresh_id, cx);
                                }))
                                .child("Refresh tunnel process status"),
                        );
                    }
                    peer_cards = peer_cards.child(peer_card);
                }
                let transfer_status = self.ssh_state.peer_transfer_status.clone();
                let global_status = self.ssh_state.status_message.clone();

                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .id("peer-sharing-scroll")
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        div()
                            .p_4()
                            .rounded_xl()
                            .bg(theme.tab_active_bg)
                            .border_1()
                            .border_color(theme.border_inactive)
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_lg()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(theme.fg)
                                    .child("LAN Peer Discovery"),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(theme.fg)
                                    .child("Discovery returns untrusted candidates only. Select a candidate, enter its SSH user/key and an independently verified SHA256 host fingerprint, then explicitly pair. Transfers remain encrypted and scoped to one relative file."),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.fg)
                                    .child("To advertise this host, opt in with WELL_LAN_PEER_DISCOVERY=1 and bind the SSH host to a private IPv4 address. A transfer-only host also requires WELL_SSH_SHARE_ROOT."),
                            )
                            .child(
                                div()
                                    .id("discover-lan-peers")
                                    .px_3()
                                    .py_2()
                                    .rounded_lg()
                                    .bg(theme.border_active)
                                    .text_color(theme.bg)
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .cursor(if busy {
                                        gpui::CursorStyle::Arrow
                                    } else {
                                        gpui::CursorStyle::PointingHand
                                    })
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.spawn_peer_discovery(cx);
                                    }))
                                    .child(if busy {
                                        "Searching LAN (up to 5s)…"
                                    } else {
                                        "Discover LAN peers"
                                    }),
                            ),
                    )
                    .child(candidate_rows)
                    .child(
                        div()
                            .p_3()
                            .rounded_lg()
                            .bg(theme.tab_active_bg)
                            .border_1()
                            .border_color(theme.border_inactive)
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(theme.fg)
                                    .child("Pair, transfer, and tunnel settings"),
                            )
                            .child(peer_form)
                            .child(
                                div()
                                    .id("pair-lan-peer")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(theme.border_active)
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(theme.bg)
                                    .cursor(gpui::CursorStyle::PointingHand)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.spawn_pair_peer(cx);
                                    }))
                                    .child("Verify fingerprint & trust this peer"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.fg)
                                    .child("Local path is the selected source or new destination; the remote path must be relative to the peer's configured share. Tunnel listeners bind only to 127.0.0.1."),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .child(
                                div()
                                    .id("peer-choose-source")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(theme.border_active)
                                    .text_xs()
                                    .text_color(theme.bg)
                                    .cursor(gpui::CursorStyle::PointingHand)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.choose_peer_local_path(false, cx);
                                    }))
                                    .child("Browse source file…"),
                            )
                            .child(
                                div()
                                    .id("peer-choose-destination")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(theme.border_active)
                                    .text_xs()
                                    .text_color(theme.bg)
                                    .cursor(gpui::CursorStyle::PointingHand)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.choose_peer_local_path(true, cx);
                                    }))
                                    .child("Choose download destination…"),
                            ),
                    )
                    .child(peer_cards)
                    .when_some(transfer_status, |el, status| {
                        el.child(div().text_xs().text_color(theme.fg).child(status))
                    })
                    .when_some(global_status, |el, status| {
                        el.child(div().text_xs().text_color(theme.fg).child(status))
                    })
                    .into_any_element()
            }
            SshConsoleSection::NetworkTools => {
                let n_host = self.ssh_state.net_target_host.clone();
                let n_mac = self.ssh_state.net_target_mac.clone();
                let host_foc = active_input == SshConsoleInputField::NetTargetHost;
                let mac_foc = active_input == SshConsoleInputField::NetTargetMac;
                let scan_results = self.ssh_state.net_port_scan.clone();
                let arp_list = self.ssh_state.net_arp_entries.clone();
                let busy = self.ssh_state.net_busy;
                let ifaces = self.ssh_state.net_interfaces.clone();
                let sockets = self.ssh_state.net_listening_sockets.clone();
                let ping = self.ssh_state.net_ping_result.clone();
                let dns = self.ssh_state.net_dns_results.clone();

                let net_btn = |id: &'static str, label: &'static str, fg: u32, border: u32| {
                    div()
                        .id(id)
                        .px_2p5()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(0x161f33))
                        .border_1()
                        .border_color(rgb(border))
                        .text_xs()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(rgb(fg))
                        .cursor(gpui::CursorStyle::PointingHand)
                        .hover(|st| st.bg(theme.border_inactive))
                        .child(label)
                };
                let card = || {
                    div()
                        .p_3()
                        .rounded_xl()
                        .bg(theme.tab_active_bg)
                        .border_1()
                        .border_color(theme.border_inactive)
                        .flex()
                        .flex_col()
                        .gap_2()
                };
                let stat = |label: &'static str, value: String, color: u32| {
                    div()
                        .px_3()
                        .py_1p5()
                        .rounded_lg()
                        .bg(theme.bg)
                        .border_1()
                        .border_color(rgb(0x162032))
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_size(px(10.0))
                                .text_color(rgb(0x64748b))
                                .child(label),
                        )
                        .child(
                            div()
                                .font_family("OpenDyslexic Nerd Font")
                                .text_sm()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(rgb(color))
                                .child(value),
                        )
                };

                // ── Latency / DNS diagnostics ────────────────────────────────
                let mut diag_stats = div().flex().flex_row().flex_wrap().gap_2();
                if let Some(p) = &ping {
                    let loss_color = if p.loss_percent <= 0.0 {
                        0x34d399
                    } else if p.loss_percent < 100.0 {
                        0xfbbf24
                    } else {
                        0xf87171
                    };
                    diag_stats = diag_stats
                        .child(stat(
                            "REPLIES",
                            format!("{}/{}", p.received, p.transmitted),
                            0x22d3ee,
                        ))
                        .child(stat("LOSS", format!("{:.0}%", p.loss_percent), loss_color))
                        .child(stat("MIN", format!("{:.2} ms", p.min_ms), 0x34d399))
                        .child(stat("AVG", format!("{:.2} ms", p.avg_ms), 0x38bdf8))
                        .child(stat("MAX", format!("{:.2} ms", p.max_ms), 0xa855f7))
                        .child(stat(
                            "JITTER",
                            format!("{:.2} ms", (p.max_ms - p.min_ms).max(0.0)),
                            0xfbbf24,
                        ));
                } else {
                    diag_stats = diag_stats.child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x64748b))
                            .child("Run '🏓 Probe Latency' to measure ICMP round-trip, loss and jitter to the target host."),
                    );
                }
                let mut dns_row = div().flex().flex_row().flex_wrap().gap_1p5();
                for (didx, addr) in dns.iter().enumerate() {
                    let a = addr.clone();
                    dns_row = dns_row.child(
                        div()
                            .id(("dns-addr", didx))
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .bg(gpui::rgba(0x06b6d41a))
                            .border_1()
                            .border_color(rgb(0x0e7490))
                            .font_family("OpenDyslexic Nerd Font")
                            .text_xs()
                            .text_color(rgb(0x67e8f9))
                            .cursor(gpui::CursorStyle::PointingHand)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.ssh_state.net_target_host = a.clone();
                                cx.notify();
                            }))
                            .child(addr.clone()),
                    );
                }
                let net_diag_panel = card()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(theme.fg)
                                    .child(format!(
                                        "Latency & DNS Diagnostics — {n_host}{}",
                                        if busy { "  ⏳" } else { "" }
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_2()
                                    .child(net_btn("net-ping-probe-btn", "🏓 Probe Latency", 0x34d399, 0x10b981).on_click(
                                        cx.listener(|view, _, _, cx| view.spawn_net_probe(NetProbeKind::Ping, cx)),
                                    ))
                                    .child(net_btn("net-dns-btn", "🔎 Resolve DNS", 0x38bdf8, 0x0284c7).on_click(
                                        cx.listener(|view, _, _, cx| view.spawn_net_probe(NetProbeKind::Dns, cx)),
                                    ))
                                    .child(net_btn("net-trace-btn", "🛰 Traceroute", 0xc084fc, 0xa855f7).on_click(
                                        cx.listener(|view, _, window, cx| {
                                            let h = view.ssh_state.net_target_host.clone();
                                            view.dispatch_command_to_split_pane(&format!("traceroute -w 2 -q 1 {h}"), window, cx);
                                        }),
                                    ))
                                    .child(net_btn("net-mtr-btn", "📈 Path MTU", 0xfbbf24, 0xf59e0b).on_click(
                                        cx.listener(|view, _, window, cx| {
                                            let h = view.ssh_state.net_target_host.clone();
                                            view.dispatch_command_to_split_pane(
                                                &format!("for s in 1472 1464 1400 1200; do ping -D -c1 -t2 -s $s {h} >/dev/null 2>&1 && echo \"MTU ok @ $((s+28)) bytes\" && break || echo \"frag @ $((s+28))\"; done"),
                                                window,
                                                cx,
                                            );
                                        }),
                                    )),
                            ),
                    )
                    .child(diag_stats)
                    .children((!dns.is_empty()).then_some(dns_row));

                // ── Local interfaces ─────────────────────────────────────────
                let mut iface_grid = div().flex().flex_row().flex_wrap().gap_2();
                if ifaces.is_empty() {
                    iface_grid = iface_grid.child(div().text_xs().text_color(rgb(0x64748b)).child(
                        if busy {
                            "Discovering interfaces…"
                        } else {
                            "Click '↻ Refresh All' to enumerate interfaces via ifconfig."
                        },
                    ));
                }
                for (iidx, ifc) in ifaces.iter().enumerate() {
                    let ip_copy = ifc.ip.clone();
                    let assigned = ifc.ip != "Unassigned";
                    iface_grid = iface_grid.child(
                        div()
                            .id(("net-iface", iidx))
                            .min_w(px(210.0))
                            .px_3()
                            .py_2()
                            .rounded_lg()
                            .bg(theme.bg)
                            .border_1()
                            .border_color(if ifc.is_up && assigned {
                                rgb(0x10b981)
                            } else {
                                theme.border_inactive
                            })
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .cursor(gpui::CursorStyle::PointingHand)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    ip_copy.clone(),
                                ));
                                view.ssh_state.status_message =
                                    Some(format!("📋 Copied {ip_copy}"));
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .font_family("OpenDyslexic Nerd Font")
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .text_color(theme.fg)
                                            .child(ifc.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.0))
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .text_color(if ifc.is_up {
                                                rgb(0x34d399)
                                            } else {
                                                rgb(0xf87171)
                                            })
                                            .child(if ifc.is_up { "● UP" } else { "○ DOWN" }),
                                    ),
                            )
                            .child(
                                div()
                                    .font_family("OpenDyslexic Nerd Font")
                                    .text_xs()
                                    .text_color(rgb(0x22d3ee))
                                    .child(format!("inet {}", ifc.ip)),
                            )
                            .child(
                                div()
                                    .font_family("OpenDyslexic Nerd Font")
                                    .text_xs()
                                    .text_color(rgb(0x64748b))
                                    .child(format!("mask {}", ifc.netmask)),
                            )
                            .child(
                                div()
                                    .font_family("OpenDyslexic Nerd Font")
                                    .text_xs()
                                    .text_color(rgb(0xa855f7))
                                    .child(format!("ether {}", ifc.mac)),
                            ),
                    );
                }
                let net_ifaces_panel = card()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(theme.fg)
                                    .child(format!("Local Network Interfaces ({}) — click to copy IP", ifaces.len())),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_2()
                                    .child(net_btn("net-routes-btn", "🧭 Routing Table", 0x38bdf8, 0x0284c7).on_click(
                                        cx.listener(|view, _, window, cx| {
                                            view.dispatch_command_to_split_pane("netstat -rn -f inet", window, cx);
                                        }),
                                    ))
                                    .child(net_btn("net-dnscfg-btn", "🌐 DNS Config", 0x38bdf8, 0x0284c7).on_click(
                                        cx.listener(|view, _, window, cx| {
                                            view.dispatch_command_to_split_pane("scutil --dns | grep -E 'nameserver|search domain' | sort -u", window, cx);
                                        }),
                                    ))
                                    .child(net_btn("net-refresh-all-btn", "↻ Refresh All", 0x94a3b8, 0x26324d).on_click(
                                        cx.listener(|view, _, _, cx| view.spawn_net_probe(NetProbeKind::Refresh, cx)),
                                    )),
                            ),
                    )
                    .child(iface_grid);

                // ── Listening sockets ────────────────────────────────────────
                let mut sock_rows = div().flex().flex_col().gap_1();
                if sockets.is_empty() {
                    sock_rows =
                        sock_rows.child(div().text_xs().text_color(rgb(0x64748b)).child(if busy {
                            "Querying lsof…"
                        } else {
                            "No listening TCP sockets discovered (or lsof unavailable)."
                        }));
                }
                for (sidx, sock) in sockets.iter().enumerate() {
                    let port = sock.port;
                    let pid = sock.pid.clone();
                    sock_rows = sock_rows.child(
                        div()
                            .id(("net-sock-row", sidx))
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .bg(theme.bg)
                            .border_1()
                            .border_color(rgb(0x162032))
                            .flex()
                            .flex_row()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_3()
                                    .items_center()
                                    .child(
                                        div()
                                            .w(px(64.0))
                                            .font_family("OpenDyslexic Nerd Font")
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .text_color(rgb(0x34d399))
                                            .child(format!(":{port}")),
                                    )
                                    .child(
                                        div()
                                            .w(px(40.0))
                                            .font_family("OpenDyslexic Nerd Font")
                                            .text_xs()
                                            .text_color(rgb(0x64748b))
                                            .child(sock.protocol.clone()),
                                    )
                                    .child(
                                        div()
                                            .font_family("OpenDyslexic Nerd Font")
                                            .text_xs()
                                            .text_color(theme.fg)
                                            .child(sock.process_name.clone()),
                                    )
                                    .child(
                                        div()
                                            .font_family("OpenDyslexic Nerd Font")
                                            .text_xs()
                                            .text_color(rgb(0x64748b))
                                            .child(format!("pid {}", sock.pid)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_2()
                                    .child(
                                        div()
                                            .id(("net-sock-open", sidx))
                                            .px_2()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(rgb(0x161f33))
                                            .text_xs()
                                            .text_color(rgb(0x38bdf8))
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                let _ = std::process::Command::new("open")
                                                    .arg(format!("http://127.0.0.1:{port}"))
                                                    .spawn();
                                                view.ssh_state.status_message = Some(format!(
                                                    "🌐 Opened http://127.0.0.1:{port}"
                                                ));
                                                cx.notify();
                                            }))
                                            .child("🌐 Open"),
                                    )
                                    .child(
                                        div()
                                            .id(("net-sock-inspect", sidx))
                                            .px_2()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(rgb(0x161f33))
                                            .text_xs()
                                            .text_color(rgb(0xc084fc))
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(move |view, _, window, cx| {
                                                view.dispatch_command_to_split_pane(
                                                    &format!("lsof -nP -p {pid} -a -i"),
                                                    window,
                                                    cx,
                                                );
                                            }))
                                            .child("🔍 Connections"),
                                    ),
                            ),
                    );
                }
                let net_sockets_panel = card()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(theme.fg)
                                    .child(format!(
                                        "Listening TCP Sockets on this Mac ({})",
                                        sockets.len()
                                    )),
                            )
                            .child(
                                net_btn(
                                    "net-established-btn",
                                    "⇄ Established Conns",
                                    0x38bdf8,
                                    0x0284c7,
                                )
                                .on_click(cx.listener(
                                    |view, _, window, cx| {
                                        view.dispatch_command_to_split_pane(
                                            "lsof -nP -iTCP -sTCP:ESTABLISHED",
                                            window,
                                            cx,
                                        );
                                    },
                                )),
                            ),
                    )
                    .child(sock_rows);

                let mut port_badges = div().flex().flex_row().flex_wrap().gap_1p5();
                if scan_results.is_empty() {
                    port_badges = port_badges.child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x64748b))
                            .child("Click '⚡ Scan 15 Ports' above to probe SSH (22), DHCP (67), TFTP (69), SMB (445), ProxyDHCP (4011), iPXE (8080) & KeySrv (8787)."),
                    );
                } else {
                    for res in scan_results {
                        port_badges = port_badges.child(
                            div()
                                .px_2p5()
                                .py_1()
                                .rounded_md()
                                .bg(if res.open {
                                    gpui::rgba(0x10b98128)
                                } else {
                                    theme.bg
                                })
                                .border_1()
                                .border_color(if res.open {
                                    rgb(0x10b981)
                                } else {
                                    theme.border_inactive
                                })
                                .font_family("OpenDyslexic Nerd Font")
                                .text_xs()
                                .text_color(if res.open {
                                    rgb(0x34d399)
                                } else {
                                    rgb(0x64748b)
                                })
                                .child(format!(
                                    "{} :{} ({})",
                                    if res.open { "●" } else { "○" },
                                    res.port,
                                    res.service
                                )),
                        );
                    }
                }

                let mut arp_rows = div().flex().flex_col().gap_1p5();
                for (aidx, neighbor) in arp_list.iter().enumerate() {
                    let nip = neighbor.ip.clone();
                    let nip_scan = nip.clone();
                    let nmac = neighbor.mac.clone();
                    let nmac_wol = nmac.clone();
                    let nhost = neighbor.hostname.clone();
                    let niface = neighbor.interface.clone();

                    arp_rows = arp_rows.child(
                        div()
                            .id(("arp-neighbor-row", aidx))
                            .px_3()
                            .py_1p5()
                            .rounded_lg()
                            .bg(theme.bg)
                            .border_1()
                            .border_color(rgb(0x162032))
                            .flex()
                            .flex_row()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_3()
                                    .child(
                                        div()
                                            .font_family("OpenDyslexic Nerd Font")
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .text_color(rgb(0x22d3ee))
                                            .child(nip),
                                    )
                                    .child(
                                        div()
                                            .font_family("OpenDyslexic Nerd Font")
                                            .text_xs()
                                            .text_color(rgb(0xa855f7))
                                            .child(nmac),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(0x64748b))
                                            .child(format!("{nhost} ({niface})")),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_2()
                                    .child(
                                        div()
                                            .id(("arp-scan-btn", aidx))
                                            .px_2()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(rgb(0x161f33))
                                            .border_1()
                                            .border_color(rgb(0x38bdf8))
                                            .text_xs()
                                            .text_color(rgb(0x38bdf8))
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.ssh_state.net_target_host = nip_scan.clone();
                                                view.ssh_state.net_port_scan =
                                                    run_fast_port_scan(&nip_scan);
                                                cx.notify();
                                            }))
                                            .child("⚡ Scan"),
                                    )
                                    .child(
                                        div()
                                            .id(("arp-wol-btn", aidx))
                                            .px_2()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(gpui::rgba(0xf59e0b28))
                                            .border_1()
                                            .border_color(rgb(0xf59e0b))
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .text_color(rgb(0xfbbf24))
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.ssh_state.net_target_mac = nmac_wol.clone();
                                                match send_wol_magic_packet(&nmac_wol) {
                                                    Ok(bytes) => {
                                                        view.ssh_state.status_message = Some(format!(
                                                            "🔔 Broadcast {bytes}-byte Wake-on-LAN Magic Packet to {nmac_wol} (255.255.255.255:9)"
                                                        ));
                                                    }
                                                    Err(e) => {
                                                        view.ssh_state.status_message =
                                                            Some(format!("⚠ {e}"));
                                                    }
                                                }
                                                cx.notify();
                                            }))
                                            .child("🔔 Wake (WoL)"),
                                    ),
                            ),
                    );
                }

                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_base()
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .text_color(theme.fg)
                                            .child("📡 Networking Tools: Interfaces, Latency, DNS, Sockets, Port Scan, ARP & WoL"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.fg)
                                            .child("Live L2–L4 diagnostics: ifconfig interfaces, ICMP latency/jitter, DNS resolution, lsof listening sockets, TCP port probes, full ARP table, WoL & PXE sniffing"),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_2()
                                    .child(
                                        div()
                                            .id("net-ping-split-btn")
                                            .px_2p5()
                                            .py_1p5()
                                            .rounded_md()
                                            .bg(rgb(0x161f33))
                                            .border_1()
                                            .border_color(rgb(0x38bdf8))
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .text_color(rgb(0x38bdf8))
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                let h = view.ssh_state.net_target_host.clone();
                                                view.dispatch_command_to_split_pane(
                                                    &format!("ping -c 5 {h}"),
                                                    window,
                                                    cx,
                                                );
                                            }))
                                            .child("🏓 Ping in Split"),
                                    )
                                    .child(
                                        div()
                                            .id("net-pxe-tcpdump-btn")
                                            .px_2p5()
                                            .py_1p5()
                                            .rounded_md()
                                            .bg(gpui::rgba(0xa855f728))
                                            .border_1()
                                            .border_color(rgb(0xa855f7))
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .text_color(rgb(0xc084fc))
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.dispatch_command_to_split_pane(
                                                    "sudo tcpdump -i any -n 'udp port 67 or udp port 68 or udp port 69 or udp port 4011'",
                                                    window,
                                                    cx,
                                                );
                                            }))
                                            .child("🦈 Sniff PXE/DHCP"),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .px_3()
                            .py_2()
                            .rounded_lg()
                            .bg(theme.tab_active_bg)
                            .border_1()
                            .border_color(theme.border_inactive)
                            .flex()
                            .flex_row()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .id("net-host-input")
                                    .flex_1()
                                    .px_2p5()
                                    .py_1()
                                    .rounded_md()
                                    .bg(theme.bg)
                                    .border_1()
                                    .border_color(if host_foc {
                                        theme.border_active
                                    } else {
                                        theme.border_inactive
                                    })
                                    .font_family("OpenDyslexic Nerd Font")
                                    .text_xs()
                                    .text_color(rgb(0x22d3ee))
                                    .cursor(gpui::CursorStyle::IBeam)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.ssh_state.active_input =
                                            SshConsoleInputField::NetTargetHost;
                                        cx.notify();
                                    }))
                                    .child(if host_foc {
                                        format!("Target Host/IP: {n_host}│")
                                    } else {
                                        format!("Target Host/IP: {n_host}")
                                    }),
                            )
                            .child(
                                div()
                                    .id("net-scan-ports-btn")
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .bg(theme.border_active)
                                    .text_color(theme.bg)
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .cursor(gpui::CursorStyle::PointingHand)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        let h = view.ssh_state.net_target_host.clone();
                                        let results = run_fast_port_scan(&h);
                                        let open_cnt = results.iter().filter(|r| r.open).count();
                                        view.ssh_state.net_port_scan = results;
                                        view.ssh_state.status_message = Some(format!(
                                            "⚡ Scanned 15 ports on {h} — {open_cnt} open."
                                        ));
                                        cx.notify();
                                    }))
                                    .child("⚡ Scan 15 Ports"),
                            )
                            .child(
                                div()
                                    .id("net-mac-input")
                                    .flex_1()
                                    .px_2p5()
                                    .py_1()
                                    .rounded_md()
                                    .bg(theme.bg)
                                    .border_1()
                                    .border_color(if mac_foc {
                                        theme.border_active
                                    } else {
                                        theme.border_inactive
                                    })
                                    .font_family("OpenDyslexic Nerd Font")
                                    .text_xs()
                                    .text_color(rgb(0xfbbf24))
                                    .cursor(gpui::CursorStyle::IBeam)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.ssh_state.active_input =
                                            SshConsoleInputField::NetTargetMac;
                                        cx.notify();
                                    }))
                                    .child(if mac_foc {
                                        format!("WoL MAC: {n_mac}│")
                                    } else {
                                        format!("WoL MAC: {n_mac}")
                                    }),
                            )
                            .child(
                                div()
                                    .id("net-send-wol-btn")
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .bg(rgb(0xf59e0b))
                                    .text_color(theme.bg)
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .cursor(gpui::CursorStyle::PointingHand)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        let mac = view.ssh_state.net_target_mac.clone();
                                        match send_wol_magic_packet(&mac) {
                                            Ok(bytes) => {
                                                view.ssh_state.status_message = Some(format!(
                                                    "🔔 Sent {bytes}-byte UDP Wake-on-LAN Magic Packet to {mac} (255.255.255.255:9)"
                                                ));
                                            }
                                            Err(e) => {
                                                view.ssh_state.status_message =
                                                    Some(format!("⚠ {e}"));
                                            }
                                        }
                                        cx.notify();
                                    }))
                                    .child("🔔 Send WoL Packet"),
                            ),
                    )
                    .child(
                        div()
                            .p_3()
                            .rounded_xl()
                            .bg(theme.tab_active_bg)
                            .border_1()
                            .border_color(theme.border_inactive)
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(theme.fg)
                                    .child(format!("TCP Port Probe Matrix — {n_host}")),
                            )
                            .child(port_badges),
                    )
                    .child(net_diag_panel)
                    .child(net_ifaces_panel)
                    .child(net_sockets_panel)
                    .child(
                        div()
                            .p_3()
                            .rounded_xl()
                            .bg(theme.tab_active_bg)
                            .border_1()
                            .border_color(theme.border_inactive)
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .text_color(theme.fg)
                                            .child(format!(
                                                "Live ARP / LAN Neighbor Table ({} entries)",
                                                arp_list.len()
                                            )),
                                    )
                                    .child(
                                        div()
                                            .id("refresh-arp-btn")
                                            .px_2p5()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(rgb(0x161f33))
                                            .border_1()
                                            .border_color(rgb(0x26324d))
                                            .text_xs()
                                            .text_color(theme.fg)
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.ssh_state.net_arp_entries =
                                                    discover_arp_neighbors();
                                                cx.notify();
                                            }))
                                            .child("↻ Refresh ARP"),
                                    ),
                            )
                            .child(arp_rows),
                    )
                    .into_any_element()
            }
        };

        div()
            .id("theia-ssh-backdrop")
            .absolute()
            .inset_0()
            .bg(gpui::rgba(0x0000004d))
            .flex()
            .items_center()
            .justify_center()
            .px_5()
            .py_3()
            .track_focus(&self.ssh_focus_handle)
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|view: &mut WorkspaceView, _, window, cx| {
                    window.focus(&view.ssh_focus_handle);
                    cx.stop_propagation();
                }),
            )
            .on_key_down(cx.listener(
                |view: &mut WorkspaceView, event: &gpui::KeyDownEvent, window, cx| {
                    view.handle_ssh_key_down(event, window, cx);
                    cx.stop_propagation();
                },
            ))
            .child(
                div()
                    .id("theia-ssh-modal-box")
                    .w(relative(0.96))
                    .h(relative(0.94))
                    .min_w_0()
                    .min_h(px(420.0))
                    .overflow_hidden()
                    .bg(theme.bg)
                    .border_2()
                    .border_color(theme.border_active)
                    .rounded_xl()
                    .flex()
                    .flex_col()
                    .child(
                        // Theia Top Bar Header
                        div()
                            .px_4()
                            .py_2()
                            .bg(theme.tab_inactive_bg)
                            .border_b_1()
                            .border_color(theme.border_inactive)
                            .flex()
                            .flex_row()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_2p5()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .text_base()
                                                    .text_color(rgb(0x22d3ee))
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .child("❖"),
                                            )
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .text_color(theme.fg)
                                                    .child("THEIA"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("modal-return-to-term")
                                            .px_2p5()
                                            .py_1()
                                            .rounded_md()
                                            .bg(rgb(0x121926))
                                            .border_1()
                                            .border_color(theme.border_inactive)
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap_1p5()
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.ssh_state.open = false;
                                                let focus = view.tabs[view.active_tab]
                                                    .active_terminal
                                                    .read(cx)
                                                    .focus_handle
                                                    .clone();
                                                window.focus(&focus);
                                                view.sync_modal_open_flag(cx);
                                                cx.notify();
                                            }))
                                            .child(
                                                div()
                                                    .size(px(6.0))
                                                    .rounded_full()
                                                    .bg(rgb(0x22c55e)),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .text_color(theme.fg)
                                                    .child("Local (zsh)"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("modal-new-term-tab")
                                            .px_2p5()
                                            .py_1()
                                            .rounded_md()
                                            .bg(rgb(0x121926))
                                            .border_1()
                                            .border_color(theme.border_inactive)
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap_1p5()
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.ssh_state.open = false;
                                                view.add_tab(window, cx);
                                            }))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .text_color(rgb(0x38bdf8))
                                                    .child("+ >_ Terminal"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("modal-host-tab-pill")
                                            .px_3()
                                            .py_1()
                                            .rounded_md()
                                            .bg(theme.border_active)
                                            .text_color(theme.bg)
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap_1p5()
                                            .child("🖧 Host"),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .id("ssh-to-palette-btn")
                                            .px_2p5()
                                            .py_1()
                                            .rounded_md()
                                            .bg(theme.tab_active_bg)
                                            .border_1()
                                            .border_color(theme.border_inactive)
                                            .text_color(theme.fg)
                                            .text_xs()
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.ssh_state.open = false;
                                                view.palette_open = true;
                                                window.focus(&view.palette_focus_handle);
                                                view.sync_modal_open_flag(cx);
                                                cx.notify();
                                            }))
                                            .child(
                                                shortcut_for(
                                                    "well::OpenCommandPalette",
                                                    &self.settings.read(cx).custom_bindings,
                                                )
                                                .to_owned(),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("ssh-hub-to-prism-btn")
                                            .px_3()
                                            .py_1()
                                            .rounded_md()
                                            .bg(theme.tab_active_bg)
                                            .border_1()
                                            .border_color(theme.border_inactive)
                                            .text_color(theme.fg)
                                            .text_xs()
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.settings_view.update(cx, |sv, cx| {
                                                    sv.set_section(
                                                        SettingsSection::AppearancePrism,
                                                        cx,
                                                    );
                                                });
                                                view.toggle_settings_modal(window, cx);
                                            }))
                                            .child("⚙ Prism"),
                                    )
                                    .child(
                                        div()
                                            .id("ssh-hub-close-btn")
                                            .px_3()
                                            .py_1()
                                            .rounded_md()
                                            .bg(theme.border_inactive)
                                            .border_1()
                                            .border_color(rgb(0x334155))
                                            .text_color(rgb(0xf1f5f9))
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.toggle_ssh_manager(window, cx);
                                            }))
                                            .child("✕ Close"),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .flex_row()
                            .overflow_hidden()
                            .child(icon_rail)
                            .child(hosts_sidebar)
                            .child(
                                div()
                                    .id("ssh-right-scroll-pane")
                                    .flex_1()
                                    .min_w_0()
                                    .min_h_0()
                                    .h_full()
                                    .p_4()
                                    .flex()
                                    .flex_col()
                                    .gap_3()
                                    .overflow_y_scroll()
                                    .children(status_message.map(|msg| {
                                        div()
                                            .px_3()
                                            .py_1p5()
                                            .rounded_md()
                                            .bg(gpui::rgba(0x06b6d422))
                                            .border_1()
                                            .border_color(theme.border_active)
                                            .text_color(rgb(0x22d3ee))
                                            .text_xs()
                                            .child(msg)
                                    }))
                                    .child(right_content),
                            ),
                    ),
            )
    }

    fn render_settings_modal(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.settings.read(cx).theme.clone();
        div()
            .id("theia-prism-modal-backdrop")
            .absolute()
            .inset_0()
            .bg(gpui::rgba(0x0000004d))
            .flex()
            .items_center()
            .justify_center()
            .px_5()
            .py_3()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|view: &mut WorkspaceView, _, window, cx| {
                    let focus = view.settings_view.read(cx).focus_handle.clone();
                    window.focus(&focus);
                    cx.stop_propagation();
                }),
            )
            .child(
                div()
                    .id("theia-prism-modal-box")
                    .w(relative(0.96))
                    .h(relative(0.94))
                    .min_w_0()
                    .min_h(px(420.0))
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .bg(theme.bg)
                    .border_2()
                    .border_color(theme.border_active)
                    .rounded_xl()
                    .child(self.settings_view.clone()),
            )
    }

    fn render_command_palette(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.settings.read(cx).theme.clone();
        let query = self.palette_query.clone();
        let filtered =
            filter_actions_with_bindings(&query, &self.settings.read(cx).custom_bindings);
        let total = filtered.len();
        let selected_idx = if total == 0 {
            0
        } else {
            self.palette_selected_idx.min(total - 1)
        };

        let page_size = 7usize;
        let page_start = if total <= page_size {
            0
        } else {
            let half = page_size / 2;
            selected_idx
                .saturating_sub(half)
                .min(total.saturating_sub(page_size))
        };
        let page_end = (page_start + page_size).min(total);

        let mut list_col = div().w_full().flex().flex_col().gap_1p5().overflow_hidden();
        if filtered.is_empty() {
            list_col = list_col.child(
                div()
                    .p_4()
                    .text_xs()
                    .text_color(rgb(0x928374))
                    .child("No matching actions found in WELL_ACTIONS registry."),
            );
        } else {
            for (idx, act) in filtered.iter().enumerate().skip(page_start).take(page_size) {
                let is_selected = idx == selected_idx;
                let act_id = act.id;
                let cat_label = act.category.as_str();
                let label = act.label;
                let desc = act.description;
                let kb = shortcut_for(act.id, &self.settings.read(cx).custom_bindings).to_owned();
                let ctx_scope = act.key_context;

                list_col = list_col.child(
                    div()
                        .id(("palette-item", idx))
                        .w_full()
                        .overflow_hidden()
                        .px_3()
                        .py_2()
                        .rounded_lg()
                        .bg(if is_selected {
                            theme.tab_active_bg
                        } else {
                            theme.tab_inactive_bg
                        })
                        .border_1()
                        .border_color(if is_selected {
                            theme.border_active
                        } else {
                            theme.border_inactive
                        })
                        .flex()
                        .flex_row()
                        .justify_between()
                        .items_center()
                        .gap_3()
                        .cursor(gpui::CursorStyle::PointingHand)
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.execute_palette_action(act_id, window, cx);
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .pr_2()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap_2()
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .px_2()
                                                .py_0p5()
                                                .rounded_sm()
                                                .bg(theme.border_inactive)
                                                .text_color(rgb(0x8ec07c))
                                                .text_xs()
                                                .font_weight(gpui::FontWeight::BOLD)
                                                .child(cat_label),
                                        )
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(gpui::FontWeight::BOLD)
                                                .text_color(theme.fg)
                                                .child(label),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(0xa89984))
                                        .overflow_hidden()
                                        .child(desc),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(theme.bg)
                                        .text_color(rgb(0x928374))
                                        .text_xs()
                                        .child(ctx_scope),
                                )
                                .child(
                                    div()
                                        .px_2p5()
                                        .py_1()
                                        .rounded_md()
                                        .bg(theme.bg)
                                        .border_1()
                                        .border_color(theme.border_active)
                                        .text_color(theme.border_active)
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .child(kb),
                                ),
                        ),
                );
            }
        }

        div()
            .id("command-palette-backdrop")
            .absolute()
            .inset_0()
            .bg(gpui::rgba(0x0000004d))
            .flex()
            .items_center()
            .justify_center()
            .track_focus(&self.palette_focus_handle)
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|view: &mut WorkspaceView, _, window, cx| {
                    window.focus(&view.palette_focus_handle);
                    cx.stop_propagation();
                }),
            )
            .on_key_down(cx.listener(move |view: &mut WorkspaceView, event: &gpui::KeyDownEvent, window, cx| {
                view.handle_palette_key_down(event, window, cx);
                cx.stop_propagation();
            }))
            .child(
                div()
                    .id("command-palette-box")
                    .w(relative(0.76))
                    .min_w(px(540.0))
                    .max_w(px(1360.0))
                    .overflow_hidden()
                    .bg(theme.bg)
                    .border_2()
                    .border_color(theme.border_active)
                    .rounded_xl()
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(theme.border_active)
                                    .child("Command Palette"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .id("pal-to-prism-btn")
                                            .px_2()
                                            .py_0p5()
                                            .rounded_md()
                                            .bg(theme.tab_active_bg)
                                            .border_1()
                                            .border_color(theme.border_inactive)
                                            .text_color(theme.fg)
                                            .text_xs()
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.toggle_settings_modal(window, cx);
                                            }))
                                            .child("🎨 Prism & Settings"),
                                    )
                                    .child(
                                        div()
                                            .id("pal-to-ssh-btn")
                                            .px_2()
                                            .py_0p5()
                                            .rounded_md()
                                            .bg(theme.tab_active_bg)
                                            .border_1()
                                            .border_color(theme.border_inactive)
                                            .text_color(theme.fg)
                                            .text_xs()
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.toggle_ssh_manager(window, cx);
                                            }))
                                            .child("🌐 Theia SSH"),
                                    )
                                    .child(
                                        div()
                                            .id("close-palette-x")
                                            .px_2()
                                            .py_0p5()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(theme.border_inactive)
                                            .text_color(theme.fg)
                                            .text_xs()
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.toggle_command_palette(window, cx);
                                            }))
                                            .child("✕ Esc"),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("palette-search-input")
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(theme.tab_active_bg)
                            .border_1()
                            .border_color(theme.border_active)
                            .flex()
                            .flex_row()
                            .justify_between()
                            .items_center()
                            .cursor(gpui::CursorStyle::IBeam)
                            .on_click(cx.listener(|view, _, window, cx| {
                                window.focus(&view.palette_focus_handle);
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(if query.is_empty() { rgb(0xa89984) } else { theme.fg })
                                    .child(if query.is_empty() {
                                        "🔍 Type to filter functions by category, label, description, or shortcut... ▏".to_string()
                                    } else {
                                        format!("🔍 {query}▏")
                                    }),
                            )
                            .children(if !query.is_empty() {
                                Some(
                                    div()
                                        .id("clear-palette-query-btn")
                                        .px_2()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(theme.border_inactive)
                                        .text_xs()
                                        .text_color(theme.fg)
                                        .cursor(gpui::CursorStyle::PointingHand)
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.palette_query.clear();
                                            view.palette_selected_idx = 0;
                                            window.focus(&view.palette_focus_handle);
                                            cx.notify();
                                        }))
                                        .child("✕ Clear"),
                                )
                            } else {
                                None
                            }),
                    )
                    .child(list_col)
                    .child(
                        div()
                            .pt_1()
                            .border_t_1()
                            .border_color(theme.border_inactive)
                            .flex()
                            .flex_row()
                            .justify_between()
                            .items_center()
                            .text_xs()
                            .text_color(rgb(0x928374))
                            .child(if total == 0 {
                                "0 matching actions".to_string()
                            } else {
                                format!(
                                    "Showing {}–{} of {} actions  ·  ↑/↓ or Tab to select  ·  ↵ to execute",
                                    page_start + 1,
                                    page_end,
                                    total
                                )
                            })
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_2()
                                    .child(
                                        div()
                                            .id("palette-prev-btn")
                                            .px_2()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(theme.tab_active_bg)
                                            .border_1()
                                            .border_color(theme.border_inactive)
                                            .text_color(theme.fg)
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                if total > 0 {
                                                    view.palette_selected_idx = view
                                                        .palette_selected_idx
                                                        .saturating_sub(page_size);
                                                    cx.notify();
                                                }
                                            }))
                                            .child("◀ Prev"),
                                    )
                                    .child(
                                        div()
                                            .id("palette-next-btn")
                                            .px_2()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(rgb(0x282828))
                                            .border_1()
                                            .border_color(rgb(0x504945))
                                            .text_color(rgb(0xebdbb2))
                                            .cursor(gpui::CursorStyle::PointingHand)
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                if total > 0 {
                                                    view.palette_selected_idx = (view
                                                        .palette_selected_idx
                                                        + page_size)
                                                        .min(total - 1);
                                                    cx.notify();
                                                }
                                            }))
                                            .child("Next ▶"),
                                    ),
                            ),
                    ),
            )
    }

    fn handle_palette_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let filtered = filter_actions_with_bindings(
            &self.palette_query,
            &self.settings.read(cx).custom_bindings,
        );
        let total = filtered.len();
        let selected_idx = if total == 0 {
            0
        } else {
            self.palette_selected_idx.min(total - 1)
        };
        let selected_action_id = filtered.get(selected_idx).map(|a| a.id);

        let key = event.keystroke.key.as_str();
        match key {
            "escape" => {
                self.toggle_command_palette(window, cx);
            }
            "up" => {
                if total > 0 {
                    self.palette_selected_idx = if self.palette_selected_idx == 0 {
                        total - 1
                    } else {
                        self.palette_selected_idx - 1
                    };
                    cx.notify();
                }
            }
            "down" | "tab" => {
                if total > 0 {
                    self.palette_selected_idx = (self.palette_selected_idx + 1) % total;
                    cx.notify();
                }
            }
            "enter" => {
                if let Some(id) = selected_action_id {
                    self.execute_palette_action(id, window, cx);
                }
            }
            "backspace" => {
                self.palette_query.pop();
                self.palette_selected_idx = 0;
                cx.notify();
            }
            _ => {
                if let Some(ch) = settings_view::extract_printable_char_with_capslock(
                    &event.keystroke,
                    window.capslock().on,
                ) {
                    self.palette_query.push_str(&ch);
                    self.palette_selected_idx = 0;
                    cx.notify();
                }
            }
        }
    }

    /// Run a blocking network diagnostic on the background executor and apply the
    /// result on the UI thread, so `ping`/`lsof`/`ifconfig`/DNS never stall a frame.
    fn spawn_net_probe(&mut self, kind: NetProbeKind, cx: &mut Context<Self>) {
        if self.ssh_state.net_busy {
            return;
        }
        self.ssh_state.net_busy = true;
        let host = self.ssh_state.net_target_host.trim().to_string();
        self.ssh_state.status_message = Some(match kind {
            NetProbeKind::Ping => format!("🏓 Pinging {host} (3 probes)…"),
            NetProbeKind::Dns => format!("🔎 Resolving {host}…"),
            NetProbeKind::Refresh => "↻ Refreshing interfaces, sockets & ARP…".to_string(),
        });
        cx.notify();

        cx.spawn(move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let cx = cx.clone();
            async move {
                let job_host = host.clone();
                let outcome = cx
                    .background_executor()
                    .spawn(async move {
                        match kind {
                            NetProbeKind::Ping => NetProbeOutcome::Ping(run_ping_probe(&job_host)),
                            NetProbeKind::Dns => NetProbeOutcome::Dns(resolve_dns_query(&job_host)),
                            NetProbeKind::Refresh => NetProbeOutcome::Refresh(
                                discover_network_interfaces(),
                                discover_listening_sockets(),
                                discover_arp_neighbors(),
                            ),
                        }
                    })
                    .await;
                let _ = cx.update(|cx| {
                    if let Some(view) = this.upgrade() {
                        view.update(cx, |view, cx| {
                            let st = &mut view.ssh_state;
                            st.net_busy = false;
                            match outcome {
                                NetProbeOutcome::Ping(Some(r)) => {
                                    st.status_message = Some(format!(
                                        "🏓 {}: {}/{} replies · {:.0}% loss · min/avg/max {:.2}/{:.2}/{:.2} ms",
                                        r.host, r.received, r.transmitted, r.loss_percent, r.min_ms, r.avg_ms, r.max_ms
                                    ));
                                    st.net_ping_result = Some(r);
                                }
                                NetProbeOutcome::Ping(None) => {
                                    st.status_message = Some(format!("⚠ Ping to '{host}' failed to run"));
                                    st.net_ping_result = None;
                                }
                                NetProbeOutcome::Dns(addrs) => {
                                    st.status_message = Some(if addrs.is_empty() {
                                        format!("⚠ DNS: no A/AAAA records for {host}")
                                    } else {
                                        format!("🔎 {host} → {}", addrs.join(", "))
                                    });
                                    st.net_dns_results = addrs;
                                }
                                NetProbeOutcome::Refresh(ifs, socks, arp) => {
                                    st.status_message = Some(format!(
                                        "↻ {} interfaces · {} listening sockets · {} ARP neighbors",
                                        ifs.len(),
                                        socks.len(),
                                        arp.len()
                                    ));
                                    st.net_interfaces = ifs;
                                    st.net_listening_sockets = socks;
                                    st.net_arp_entries = arp;
                                }
                            }
                            cx.notify();
                        });
                    }
                });
            }
        })
        .detach();
    }

    fn spawn_peer_discovery(&mut self, cx: &mut Context<Self>) {
        if self.ssh_state.peer_discovery_busy {
            return;
        }
        self.ssh_state.peer_discovery_busy = true;
        self.ssh_state.status_message = Some("Searching for untrusted LAN candidates…".into());
        cx.notify();

        cx.spawn(move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let cx = cx.clone();
            async move {
                let result = cx
                    .background_executor()
                    .spawn(async {
                        well_ssh::peer::discover_peers(std::time::Duration::from_secs(5))
                    })
                    .await;
                let _ = cx.update(|cx| {
                    if let Some(view) = this.upgrade() {
                        view.update(cx, |view, cx| {
                            view.ssh_state.peer_discovery_busy = false;
                            match result {
                                Ok(candidates) => {
                                    view.ssh_state.status_message = Some(format!(
                                        "{} untrusted LAN candidates found",
                                        candidates.len()
                                    ));
                                    view.ssh_state.peer_candidates = candidates;
                                }
                                Err(error) => {
                                    view.ssh_state.status_message =
                                        Some(format!("LAN discovery failed: {error}"));
                                }
                            }
                            cx.notify();
                        });
                    }
                });
            }
        })
        .detach();
    }

    fn spawn_pair_peer(&mut self, cx: &mut Context<Self>) {
        let draft = self.ssh_state.peer_draft.clone();
        let address = match draft.address.trim().parse::<std::net::IpAddr>() {
            Ok(address) => address,
            Err(_) => {
                self.ssh_state.status_message =
                    Some("Enter a literal private LAN IP address".into());
                cx.notify();
                return;
            }
        };
        let port = match draft.port.parse::<u16>() {
            Ok(port) if port != 0 => port,
            _ => {
                self.ssh_state.status_message = Some("Enter a valid peer SSH port".into());
                cx.notify();
                return;
            }
        };
        let identity_file = expand_peer_path(&draft.identity_file);
        if !identity_file.is_file() {
            self.ssh_state.status_message =
                Some("The selected SSH identity file does not exist".into());
            cx.notify();
            return;
        }
        let identity_file = match identity_file.canonicalize() {
            Ok(path) => path,
            Err(error) => {
                self.ssh_state.status_message =
                    Some(format!("Could not resolve SSH identity path: {error}"));
                cx.notify();
                return;
            }
        };
        let store_path = match self.ssh_state.peer_registry_store.as_ref() {
            Some(store) => store.path().to_path_buf(),
            None => {
                self.ssh_state.status_message =
                    Some("Trusted-peer settings are unavailable; check the settings path".into());
                cx.notify();
                return;
            }
        };
        let id = well_ssh::peer::trusted_peer_id(address, port, draft.user.trim());
        if self
            .ssh_state
            .peer_registry
            .peers
            .iter()
            .any(|peer| peer.id == id)
        {
            self.ssh_state.status_message =
                Some("This peer is already trusted; remove it before pairing again".into());
            cx.notify();
            return;
        }
        let known_hosts_file = store_path
            .parent()
            .unwrap_or(std::path::Path::new("."))
            .join("peer-host-keys")
            .join(&id);
        let peer = well_config::peers::TrustedPeer {
            id,
            name: draft.name.trim().to_string(),
            address: address.to_string(),
            ssh_port: port,
            ssh_user: draft.user.trim().to_string(),
            identity_file: identity_file.to_string_lossy().into_owned(),
            known_hosts_file: known_hosts_file.to_string_lossy().into_owned(),
            host_fingerprint: draft.fingerprint.trim().to_string(),
        };
        if let Err(error) = peer.validate() {
            self.ssh_state.status_message = Some(error);
            cx.notify();
            return;
        }
        let expected_fingerprint = peer.host_fingerprint.clone();
        self.ssh_state.status_message = Some(format!(
            "Checking {} against the fingerprint you verified…",
            peer.name
        ));
        cx.notify();

        cx.spawn(move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let cx = cx.clone();
            async move {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let (mut store, mut registry) =
                            well_config::peers::PeerRegistryStore::load(store_path)
                                .map_err(|error| error.to_string())?;
                        if registry.peers.iter().any(|known| known.id == peer.id) {
                            return Err(String::from(
                                "This peer was paired in another Well instance",
                            ));
                        }
                        well_ssh::peer::pin_peer_host_key(
                            address,
                            port,
                            &expected_fingerprint,
                            std::path::Path::new(&peer.known_hosts_file),
                        )?;
                        registry.peers.push(peer);
                        store.save(&registry).map_err(|error| error.to_string())?;
                        Ok((store, registry))
                    })
                    .await;
                let _ = cx.update(|cx| {
                    if let Some(view) = this.upgrade() {
                        view.update(cx, |view, cx| {
                            match result {
                                Ok((store, registry)) => {
                                    view.ssh_state.peer_registry_store = Some(store);
                                    view.ssh_state.peer_registry = registry;
                                    view.ssh_state.status_message =
                                        Some("Peer fingerprint verified and trusted".into());
                                }
                                Err(error) => {
                                    view.ssh_state.status_message =
                                        Some(format!("Could not trust peer: {error}"));
                                }
                            }
                            cx.notify();
                        });
                    }
                });
            }
        })
        .detach();
    }

    fn validate_trusted_peer(
        &self,
        peer: &well_config::peers::TrustedPeer,
    ) -> Result<std::net::IpAddr, String> {
        peer.validate()?;
        let address = peer
            .address
            .parse::<std::net::IpAddr>()
            .map_err(|error| format!("Trusted peer address is invalid: {error}"))?;
        let store = self
            .ssh_state
            .peer_registry_store
            .as_ref()
            .ok_or_else(|| "Trusted-peer settings are unavailable".to_string())?;
        let managed_key_path = store
            .path()
            .parent()
            .unwrap_or(std::path::Path::new("."))
            .join("peer-host-keys")
            .join(&peer.id);
        if std::path::Path::new(&peer.known_hosts_file) != managed_key_path {
            return Err("Trusted peer key is outside Well's managed key directory".into());
        }
        well_ssh::peer::verify_pinned_host_key_file(
            address,
            peer.ssh_port,
            &peer.host_fingerprint,
            &managed_key_path,
        )?;
        let identity_path = std::path::Path::new(&peer.identity_file);
        let identity_metadata = std::fs::symlink_metadata(identity_path)
            .map_err(|error| format!("Cannot inspect SSH identity file: {error}"))?;
        if identity_metadata.file_type().is_symlink() || !identity_metadata.is_file() {
            return Err("SSH identity must be a regular, non-symlink file".into());
        }
        Ok(address)
    }

    fn choose_peer_local_path(&mut self, save_destination: bool, cx: &mut Context<Self>) {
        self.ssh_state.active_input = SshConsoleInputField::PeerDraft;
        self.ssh_state.peer_draft_field = PeerDraftField::LocalPath;
        self.ssh_state.status_message = Some(if save_destination {
            "Choose a new local download destination…".into()
        } else {
            "Choose a local file to send…".into()
        });
        cx.notify();

        cx.spawn(move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let cx = cx.clone();
            async move {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        #[cfg(target_os = "macos")]
                        {
                            let script = if save_destination {
                                "POSIX path of (choose file name with prompt \"Choose download destination\")"
                            } else {
                                "POSIX path of (choose file with prompt \"Choose source file\")"
                            };
                            let output = std::process::Command::new("osascript")
                                .args(["-e", script])
                                .output()
                                .map_err(|error| error.to_string())?;
                            if !output.status.success() {
                                let message = String::from_utf8_lossy(&output.stderr)
                                    .trim()
                                    .to_string();
                                return Err(if message.is_empty() {
                                    "File selection was cancelled".into()
                                } else {
                                    message
                                });
                            }
                            let selected = String::from_utf8_lossy(&output.stdout);
                            let selected = selected.trim_end_matches(['\r', '\n']);
                            if selected.is_empty()
                                || selected.contains('\n')
                                || selected.contains('\r')
                                || !std::path::Path::new(selected).is_absolute()
                            {
                                return Err("File dialog returned an invalid local path".into());
                            }
                            Ok(selected.to_string())
                        }
                        #[cfg(not(target_os = "macos"))]
                        {
                            let _ = save_destination;
                            Err("Native path selection is currently available on macOS".into())
                        }
                    })
                    .await;
                let _ = cx.update(|cx| {
                    if let Some(view) = this.upgrade() {
                        view.update(cx, |view, cx| {
                            match result {
                                Ok(path) => {
                                    view.ssh_state.peer_draft.local_path = path;
                                    view.ssh_state.status_message =
                                        Some("Local path selected".into());
                                }
                                Err(error) => {
                                    view.ssh_state.status_message =
                                        Some(format!("Path selection: {error}"));
                                }
                            }
                            cx.notify();
                        });
                    }
                });
            }
        })
        .detach();
    }

    fn spawn_peer_transfer(
        &mut self,
        peer: well_config::peers::TrustedPeer,
        sending: bool,
        cx: &mut Context<Self>,
    ) {
        if self.ssh_state.peer_transfer_busy {
            return;
        }
        let local_path = expand_peer_path(&self.ssh_state.peer_draft.local_path);
        let remote_path = std::path::PathBuf::from(&self.ssh_state.peer_draft.remote_path);
        let address = match self.validate_trusted_peer(&peer) {
            Ok(address) => address,
            Err(error) => {
                self.ssh_state.peer_transfer_status =
                    Some(format!("Trusted peer validation failed: {error}"));
                cx.notify();
                return;
            }
        };
        let identity = std::path::PathBuf::from(&peer.identity_file);
        let known_hosts = std::path::PathBuf::from(&peer.known_hosts_file);
        let port = peer.ssh_port;
        let user = peer.ssh_user.clone();
        self.ssh_state.peer_transfer_busy = true;
        self.ssh_state.peer_transfer_progress = (0, 0);
        self.ssh_state.peer_transfer_status = Some(format!(
            "{} {}…",
            if sending {
                "Sending to"
            } else {
                "Receiving from"
            },
            peer.name
        ));
        cx.notify();

        cx.spawn(move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let cx = cx.clone();
            async move {
                use futures::StreamExt;
                let (progress_tx, mut progress_rx) = futures::channel::mpsc::unbounded();
                let transfer_task = cx.background_executor().spawn(async move {
                    let mut progress = |done, total| {
                        let _ = progress_tx.unbounded_send((done, total));
                    };
                    let connection = well_ssh::peer::PeerConnection {
                        address,
                        port,
                        user: &user,
                        identity: &identity,
                        known_hosts: &known_hosts,
                    };
                    if sending {
                        well_ssh::peer::send_file_with_progress(
                            &connection,
                            &local_path,
                            &remote_path,
                            &mut progress,
                        )
                    } else {
                        well_ssh::peer::receive_file_with_progress(
                            &connection,
                            &remote_path,
                            &local_path,
                            &mut progress,
                        )
                    }
                });
                while let Some((done, total)) = progress_rx.next().await {
                    let _ = cx.update(|cx| {
                        if let Some(view) = this.upgrade() {
                            view.update(cx, |view, cx| {
                                view.ssh_state.peer_transfer_progress = (done, total);
                                view.ssh_state.peer_transfer_status =
                                    Some(format!("Transfer progress: {done} / {total} bytes"));
                                cx.notify();
                            });
                        }
                    });
                }
                let result = transfer_task.await;
                let _ = cx.update(|cx| {
                    if let Some(view) = this.upgrade() {
                        view.update(cx, |view, cx| {
                            view.ssh_state.peer_transfer_busy = false;
                            view.ssh_state.peer_transfer_status = Some(match result {
                                Ok(()) => format!(
                                    "{} {}",
                                    if sending { "Sent to" } else { "Received from" },
                                    peer.name
                                ),
                                Err(error) => format!("Transfer failed: {error}"),
                            });
                            cx.notify();
                        });
                    }
                });
            }
        })
        .detach();
    }

    fn start_peer_tunnel(&mut self, peer: well_config::peers::TrustedPeer, cx: &mut Context<Self>) {
        let local_port = match self.ssh_state.peer_draft.tunnel_local_port.parse::<u16>() {
            Ok(port) if port != 0 => port,
            _ => {
                self.ssh_state.status_message = Some("Enter a valid local tunnel port".into());
                cx.notify();
                return;
            }
        };
        let peer_port = match self.ssh_state.peer_draft.tunnel_remote_port.parse::<u16>() {
            Ok(port) if port != 0 => port,
            _ => {
                self.ssh_state.status_message = Some("Enter a valid peer tunnel port".into());
                cx.notify();
                return;
            }
        };
        if self
            .ssh_state
            .peer_tunnels
            .iter()
            .any(|tunnel| tunnel.peer_id == peer.id || tunnel.local_port == local_port)
        {
            self.ssh_state.status_message =
                Some("This peer already has a managed tunnel or the local port is in use".into());
            cx.notify();
            return;
        }
        let address = match self.validate_trusted_peer(&peer) {
            Ok(address) => address,
            Err(error) => {
                self.ssh_state.status_message =
                    Some(format!("Trusted peer validation failed: {error}"));
                cx.notify();
                return;
            }
        };
        match well_ssh::peer::start_local_tunnel(
            address,
            peer.ssh_port,
            &peer.ssh_user,
            std::path::Path::new(&peer.identity_file),
            std::path::Path::new(&peer.known_hosts_file),
            local_port,
            peer_port,
        ) {
            Ok(mut handle) => match handle.is_running() {
                Ok(true) => {
                    self.ssh_state.peer_tunnels.push(ActivePeerTunnel {
                        peer_id: peer.id,
                        local_port,
                        peer_port,
                        handle,
                    });
                    self.ssh_state.status_message = Some(format!(
                        "Tunnel started on 127.0.0.1:{local_port} → peer:{peer_port}"
                    ));
                }
                Ok(false) => {
                    self.ssh_state.status_message =
                        Some("SSH tunnel process exited before becoming active".into());
                }
                Err(error) => {
                    self.ssh_state.status_message =
                        Some(format!("Could not check tunnel process: {error}"));
                }
            },
            Err(error) => {
                self.ssh_state.status_message = Some(format!("Could not start tunnel: {error}"));
            }
        }
        cx.notify();
    }

    fn stop_peer_tunnel(&mut self, peer_id: &str, cx: &mut Context<Self>) {
        if let Some(index) = self
            .ssh_state
            .peer_tunnels
            .iter()
            .position(|tunnel| tunnel.peer_id == peer_id)
        {
            let tunnel = self.ssh_state.peer_tunnels.remove(index);
            let local_port = tunnel.local_port;
            self.ssh_state.status_message = Some(match tunnel.handle.stop() {
                Ok(()) => format!("Stopped tunnel on 127.0.0.1:{local_port}"),
                Err(error) => {
                    format!("Tunnel stop returned an error on 127.0.0.1:{local_port}: {error}")
                }
            });
            cx.notify();
        }
    }

    fn refresh_peer_tunnel(&mut self, peer_id: &str, cx: &mut Context<Self>) {
        let status = self
            .ssh_state
            .peer_tunnels
            .iter_mut()
            .find(|tunnel| tunnel.peer_id == peer_id)
            .map(|tunnel| tunnel.handle.is_running());
        match status {
            Some(Ok(true)) => {
                self.ssh_state.status_message = Some("Managed tunnel process is running".into());
            }
            Some(Ok(false)) => {
                self.ssh_state
                    .peer_tunnels
                    .retain(|tunnel| tunnel.peer_id != peer_id);
                self.ssh_state.status_message =
                    Some("Managed tunnel exited; no active local listener remains".into());
            }
            Some(Err(error)) => {
                self.ssh_state.status_message =
                    Some(format!("Could not check tunnel process: {error}"));
            }
            None => {
                self.ssh_state.status_message = Some("No managed tunnel is active".into());
            }
        }
        cx.notify();
    }

    fn remove_trusted_peer(
        &mut self,
        peer: &well_config::peers::TrustedPeer,
        cx: &mut Context<Self>,
    ) {
        if self.ssh_state.peer_transfer_busy {
            self.ssh_state.status_message =
                Some("Wait for the active transfer to finish before removing trust".into());
            cx.notify();
            return;
        }
        let original = self.ssh_state.peer_registry.clone();
        self.ssh_state
            .peer_registry
            .peers
            .retain(|known| known.id != peer.id);
        let save_result = self
            .ssh_state
            .peer_registry_store
            .as_mut()
            .ok_or_else(|| "Trusted-peer settings are unavailable".to_string())
            .and_then(|store| {
                store
                    .save(&self.ssh_state.peer_registry)
                    .map_err(|error| error.to_string())
            });
        if let Err(error) = save_result {
            self.ssh_state.peer_registry = original;
            self.ssh_state.status_message = Some(format!("Could not remove peer trust: {error}"));
            cx.notify();
            return;
        }
        self.ssh_state
            .peer_tunnels
            .retain(|tunnel| tunnel.peer_id != peer.id);
        let expected_key_path = self
            .ssh_state
            .peer_registry_store
            .as_ref()
            .and_then(|store| store.path().parent())
            .unwrap_or(std::path::Path::new("."))
            .join("peer-host-keys")
            .join(&peer.id);
        let key_path = std::path::Path::new(&peer.known_hosts_file);
        if key_path != expected_key_path {
            self.ssh_state.status_message = Some(
                "Peer removed; pinned key file was outside the managed peer-key directory".into(),
            );
            cx.notify();
            return;
        }
        if let Ok(metadata) = std::fs::symlink_metadata(key_path) {
            if metadata.is_file() && !metadata.file_type().is_symlink() {
                let _ = std::fs::remove_file(key_path);
            }
        }
        self.ssh_state.status_message = Some(format!("Removed trust for {}", peer.name));
        cx.notify();
    }

    fn handle_ssh_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        if (mods.platform || mods.control) && key.eq_ignore_ascii_case("s") {
            self.save_current_ssh_draft(cx);
            return;
        }
        if (mods.platform || mods.control) && key.eq_ignore_ascii_case("v") {
            if let Some(item) = cx.read_from_clipboard() {
                if let Some(text) = item.text() {
                    self.ssh_state.append_to_active_input(&text);
                    cx.notify();
                }
            }
            return;
        }
        if (mods.platform || mods.control) && key.eq_ignore_ascii_case("c") {
            let val = self.ssh_state.active_input_value();
            if !val.is_empty() {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(val));
                self.ssh_state.status_message = Some("📋 Copied field to clipboard".into());
                cx.notify();
            }
            return;
        }
        if (mods.platform || mods.control) && key.eq_ignore_ascii_case("a") {
            self.ssh_state.clear_active_input();
            cx.notify();
            return;
        }
        match key {
            "escape" => {
                self.toggle_ssh_manager(window, cx);
            }
            "enter" => {
                if self.ssh_state.section == SshConsoleSection::HostEditor {
                    self.save_current_ssh_draft(cx);
                }
            }
            "tab" => {
                self.ssh_state.active_input = match self.ssh_state.active_input {
                    SshConsoleInputField::HostName => SshConsoleInputField::HostHostname,
                    SshConsoleInputField::HostHostname => SshConsoleInputField::HostUser,
                    SshConsoleInputField::HostUser => SshConsoleInputField::HostPort,
                    SshConsoleInputField::HostPort => SshConsoleInputField::HostIdentityFile,
                    SshConsoleInputField::HostIdentityFile => SshConsoleInputField::HostProxyJump,
                    SshConsoleInputField::HostProxyJump => SshConsoleInputField::SidebarSearch,
                    SshConsoleInputField::SidebarSearch => SshConsoleInputField::HostName,
                    SshConsoleInputField::TunnelLocalListen => {
                        SshConsoleInputField::TunnelRemoteTarget
                    }
                    SshConsoleInputField::TunnelRemoteTarget => {
                        SshConsoleInputField::TunnelLocalListen
                    }
                    other => other,
                };
                cx.notify();
            }
            "backspace" => {
                match self.ssh_state.active_input {
                    SshConsoleInputField::SidebarSearch => {
                        self.ssh_state.search_filter.pop();
                    }
                    SshConsoleInputField::HostName => {
                        self.ssh_state.host_draft.name.pop();
                    }
                    SshConsoleInputField::HostHostname => {
                        self.ssh_state.host_draft.hostname.pop();
                    }
                    SshConsoleInputField::HostUser => {
                        self.ssh_state.host_draft.user.pop();
                    }
                    SshConsoleInputField::HostPort => {
                        self.ssh_state.host_draft.port.pop();
                    }
                    SshConsoleInputField::HostIdentityFile => {
                        self.ssh_state.host_draft.identity_file.pop();
                    }
                    SshConsoleInputField::HostProxyJump => {
                        self.ssh_state.host_draft.proxy_jump.pop();
                    }
                    SshConsoleInputField::TunnelLocalListen => {
                        self.ssh_state.tunnel_draft_local.pop();
                    }
                    SshConsoleInputField::TunnelRemoteTarget => {
                        self.ssh_state.tunnel_draft_remote.pop();
                    }
                    SshConsoleInputField::ServerPort => {
                        self.ssh_state.server_port.pop();
                    }
                    SshConsoleInputField::ServerListenAddr => {
                        self.ssh_state.server_listen_addr.pop();
                    }
                    SshConsoleInputField::AgentKeyPath => {
                        self.ssh_state.agent_key_path.pop();
                    }
                    SshConsoleInputField::TunnelSshHost => {
                        self.ssh_state.tunnel_ssh_host.pop();
                    }
                    SshConsoleInputField::KeyServerPort => {
                        self.ssh_state.key_server_port.pop();
                    }
                    SshConsoleInputField::PxeServerIp => {
                        self.ssh_state.pxe_server_ip.pop();
                    }
                    SshConsoleInputField::PxeHttpPort => {
                        self.ssh_state.pxe_http_port.pop();
                    }
                    SshConsoleInputField::BootSource => {
                        self.ssh_state.boot_source.pop();
                    }
                    SshConsoleInputField::BootLeaseRange => {
                        self.ssh_state.boot_lease_range.pop();
                    }
                    SshConsoleInputField::PxeBootFile => {
                        self.ssh_state.pxe_bootfile.pop();
                    }
                    SshConsoleInputField::SmbServerHost => {
                        self.ssh_state.smb_draft_host.pop();
                    }
                    SshConsoleInputField::SmbShareName => {
                        self.ssh_state.smb_draft_share.pop();
                    }
                    SshConsoleInputField::SmbUsername => {
                        self.ssh_state.smb_draft_user.pop();
                    }
                    SshConsoleInputField::NetTargetHost => {
                        self.ssh_state.net_target_host.pop();
                    }
                    SshConsoleInputField::NetTargetMac => {
                        self.ssh_state.net_target_mac.pop();
                    }
                    SshConsoleInputField::PeerDraft => self
                        .ssh_state
                        .peer_draft
                        .backspace(self.ssh_state.peer_draft_field),
                }
                cx.notify();
            }
            _ => {
                if let Some(ch) = settings_view::extract_printable_char_with_capslock(
                    &event.keystroke,
                    window.capslock().on,
                ) {
                    match self.ssh_state.active_input {
                        SshConsoleInputField::SidebarSearch => {
                            self.ssh_state.search_filter.push_str(&ch);
                        }
                        SshConsoleInputField::HostName => {
                            self.ssh_state.host_draft.name.push_str(&ch);
                        }
                        SshConsoleInputField::HostHostname => {
                            self.ssh_state.host_draft.hostname.push_str(&ch);
                        }
                        SshConsoleInputField::HostUser => {
                            self.ssh_state.host_draft.user.push_str(&ch);
                        }
                        SshConsoleInputField::HostPort => {
                            if ch.chars().all(|c| c.is_ascii_digit()) {
                                self.ssh_state.host_draft.port.push_str(&ch);
                            }
                        }
                        SshConsoleInputField::HostIdentityFile => {
                            self.ssh_state.host_draft.identity_file.push_str(&ch);
                        }
                        SshConsoleInputField::HostProxyJump => {
                            self.ssh_state.host_draft.proxy_jump.push_str(&ch);
                        }
                        SshConsoleInputField::TunnelLocalListen => {
                            self.ssh_state.tunnel_draft_local.push_str(&ch);
                        }
                        SshConsoleInputField::TunnelRemoteTarget => {
                            self.ssh_state.tunnel_draft_remote.push_str(&ch);
                        }
                        SshConsoleInputField::ServerPort => {
                            if ch.chars().all(|c| c.is_ascii_digit()) {
                                self.ssh_state.server_port.push_str(&ch);
                            }
                        }
                        SshConsoleInputField::ServerListenAddr => {
                            self.ssh_state.server_listen_addr.push_str(&ch);
                        }
                        SshConsoleInputField::AgentKeyPath => {
                            self.ssh_state.agent_key_path.push_str(&ch);
                        }
                        SshConsoleInputField::TunnelSshHost => {
                            self.ssh_state.tunnel_ssh_host.push_str(&ch);
                        }
                        SshConsoleInputField::KeyServerPort => {
                            if ch.chars().all(|c| c.is_ascii_digit()) {
                                self.ssh_state.key_server_port.push_str(&ch);
                            }
                        }
                        SshConsoleInputField::PxeServerIp => {
                            self.ssh_state.pxe_server_ip.push_str(&ch);
                        }
                        SshConsoleInputField::PxeHttpPort => {
                            if ch.chars().all(|c| c.is_ascii_digit()) {
                                self.ssh_state.pxe_http_port.push_str(&ch);
                            }
                        }
                        SshConsoleInputField::BootSource => {
                            self.ssh_state.boot_source.push_str(&ch);
                        }
                        SshConsoleInputField::BootLeaseRange => {
                            self.ssh_state.boot_lease_range.push_str(&ch);
                        }
                        SshConsoleInputField::PxeBootFile => {
                            self.ssh_state.pxe_bootfile.push_str(&ch);
                        }
                        SshConsoleInputField::SmbServerHost => {
                            self.ssh_state.smb_draft_host.push_str(&ch);
                        }
                        SshConsoleInputField::SmbShareName => {
                            self.ssh_state.smb_draft_share.push_str(&ch);
                        }
                        SshConsoleInputField::SmbUsername => {
                            self.ssh_state.smb_draft_user.push_str(&ch);
                        }
                        SshConsoleInputField::NetTargetHost => {
                            self.ssh_state.net_target_host.push_str(&ch);
                        }
                        SshConsoleInputField::NetTargetMac => {
                            self.ssh_state.net_target_mac.push_str(&ch);
                        }
                        SshConsoleInputField::PeerDraft => self
                            .ssh_state
                            .peer_draft
                            .append(self.ssh_state.peer_draft_field, &ch),
                    }
                    cx.notify();
                }
            }
        }
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (theme, font_family, geometric_border, settings_open, show_line_numbers, bindings) = {
            let settings = self.settings.read(cx);
            (
                settings.theme.clone(),
                settings.font_family.clone(),
                settings.geometric_border,
                settings.settings_open,
                settings.show_line_numbers,
                settings.custom_bindings.clone(),
            )
        };
        // Select the owner first. An already-focused modal must never fall
        // through to the terminal: that alternated focus on every blink frame.
        let desired_focus = if self.palette_open {
            self.palette_focus_handle.clone()
        } else if self.ssh_state.open {
            self.ssh_focus_handle.clone()
        } else if settings_open {
            self.settings_view.read(cx).focus_handle.clone()
        } else {
            self.tabs[self.active_tab]
                .active_terminal
                .read(cx)
                .focus_handle
                .clone()
        };
        if !desired_focus.is_focused(window) {
            window.focus(&desired_focus);
        }

        let active_tab_idx = self.active_tab;
        let active_tab = &self.tabs[active_tab_idx];
        let is_active_ssh = active_tab.is_ssh;
        let (
            git_branch,
            is_dirty,
            rows,
            cols,
            active_line_no,
            active_col_no,
            mneme_active,
            pythia_active,
        ) = {
            let active_term = active_tab.active_terminal.read(cx);
            let snap = active_term.astraea.read_snapshot();
            let branch = if !snap.git_branch.is_empty() {
                snap.git_branch.clone()
            } else {
                "main".to_string()
            };
            let (r, c) = active_term.last_size.get().unwrap_or((24, 80));
            let (line_no, col_no) = {
                let mut parser = active_term.pty.parser.lock().unwrap();
                let scrollback = parser.screen().scrollback();
                let max_scroll = {
                    let screen_mut = parser.screen_mut();
                    screen_mut.set_scrollback(usize::MAX);
                    let max = screen_mut.scrollback();
                    screen_mut.set_scrollback(scrollback);
                    max
                };
                let is_alt = parser.screen().alternate_screen();
                let (crow, ccol) = parser.screen().cursor_position();
                let base = if is_alt {
                    0
                } else {
                    max_scroll.saturating_sub(scrollback)
                };
                (base + crow as usize + 1, ccol as usize + 1)
            };
            (
                branch,
                snap.is_dirty,
                r,
                c,
                line_no,
                col_no,
                active_term.mneme_active,
                active_term.pythia.active,
            )
        };
        let footer_hints = {
            let settings = self.settings.read(cx);
            footer_hints_for_context(
                mneme_active,
                pythia_active,
                is_active_ssh,
                &settings.custom_bindings,
            )
        };
        let tab_title = active_tab.title.clone();

        // Tier 1 Left: ❖ THEIA + [● Local (zsh)] + [+ >_ Terminal] + [🖧 Host]
        let header_left = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2p5()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .text_base()
                            .text_color(rgb(0x22d3ee))
                            .font_weight(gpui::FontWeight::BOLD)
                            .child("❖"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(theme.fg)
                            .child("THEIA"),
                    ),
            )
            .child(
                div()
                    .px_2p5()
                    .py_0p5()
                    .rounded_md()
                    .bg(rgb(0x121926))
                    .border_1()
                    .border_color(rgb(0x22d3ee))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .child(div().size(px(6.0)).rounded_full().bg(rgb(0x22c55e)))
                    .child(
                        div()
                            .text_size(px(10.5))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgb(0x22d3ee))
                            .child(if is_active_ssh {
                                format!("SSH: {tab_title}")
                            } else {
                                "Local (zsh)".into()
                            }),
                    ),
            )
            .child(
                div()
                    .id("header-new-term-btn")
                    .px_2p5()
                    .py_0p5()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(0x263248))
                    .bg(rgb(0x162030))
                    .text_color(rgb(0x38bdf8))
                    .text_xs()
                    .font_weight(gpui::FontWeight::BOLD)
                    .cursor(gpui::CursorStyle::PointingHand)
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|_, _, _, cx| {
                            cx.stop_propagation();
                        }),
                    )
                    .on_click(cx.listener(|view, _event, window, cx| {
                        if view.ssh_state.open {
                            view.ssh_state.open = false;
                        }
                        view.add_tab(window, cx);
                        cx.stop_propagation();
                    }))
                    .child("+ >_ Terminal"),
            )
            .child(
                div()
                    .id("header-host-btn")
                    .px_3()
                    .py_0p5()
                    .rounded_md()
                    .border_1()
                    .border_color(if self.ssh_state.open {
                        rgb(0x06b6d4)
                    } else {
                        rgb(0x263248)
                    })
                    .bg(if self.ssh_state.open {
                        rgb(0x06b6d4)
                    } else {
                        rgb(0x162030)
                    })
                    .text_color(if self.ssh_state.open {
                        rgb(0x090d16)
                    } else {
                        rgb(0xe2e8f0)
                    })
                    .text_xs()
                    .font_weight(gpui::FontWeight::BOLD)
                    .cursor(gpui::CursorStyle::PointingHand)
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|_, _, _, cx| {
                            cx.stop_propagation();
                        }),
                    )
                    .on_click(cx.listener(|view, _event, window, cx| {
                        view.toggle_ssh_manager(window, cx);
                        cx.stop_propagation();
                    }))
                    .child("🖧 Host"),
            );

        // Tier 1 Center: Window & Layout Control Capsule [ −  ·  ∏  ·  □  ·  ◈  ·  ✕ ]
        let header_center = div()
            .px_2p5()
            .py_0p5()
            .rounded_md()
            .bg(rgb(0x0f141e))
            .border_1()
            .border_color(rgb(0x222e44))
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|_, _, _, cx| {
                    cx.stop_propagation();
                }),
            )
            .child(
                div()
                    .id("capsule-window-minimize")
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .text_xs()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgb(0xc8d7e6))
                    .cursor(gpui::CursorStyle::PointingHand)
                    .on_click(cx.listener(|_, _, window, cx| {
                        window.minimize_window();
                        cx.stop_propagation();
                    }))
                    .child("−"),
            )
            .child(div().text_xs().text_color(rgb(0x2d3c55)).child("·"))
            .child(
                div()
                    .id("capsule-split-vert")
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .text_xs()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgb(0x38bdf8))
                    .cursor(gpui::CursorStyle::PointingHand)
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.split_active_pane(SplitDirection::Vertical, window, cx);
                        cx.stop_propagation();
                    }))
                    .child("∏"),
            )
            .child(div().text_xs().text_color(rgb(0x2d3c55)).child("·"))
            .child(
                div()
                    .id("capsule-window-maximize")
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .text_xs()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgb(0xc8d7e6))
                    .cursor(gpui::CursorStyle::PointingHand)
                    .on_click(cx.listener(|_, _, window, cx| {
                        window.zoom_window();
                        cx.stop_propagation();
                    }))
                    .child("□"),
            )
            .child(div().text_xs().text_color(rgb(0x2d3c55)).child("·"))
            .child(
                div()
                    .id("capsule-geom-toggle")
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .text_xs()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(if geometric_border {
                        rgb(0x22d3ee)
                    } else {
                        rgb(0x64748b)
                    })
                    .cursor(gpui::CursorStyle::PointingHand)
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.settings.update(cx, |s, cx| {
                            s.geometric_border = !s.geometric_border;
                            let _ = s.save_to_disk();
                            cx.notify();
                        });
                        cx.notify();
                        cx.stop_propagation();
                    }))
                    .child("◈"),
            )
            .child(div().text_xs().text_color(rgb(0x2d3c55)).child("·"))
            .child(
                div()
                    .id("capsule-window-close")
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .text_xs()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgb(0xf43f5e))
                    .cursor(gpui::CursorStyle::PointingHand)
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.quit();
                        cx.stop_propagation();
                    }))
                    .child("✕"),
            );

        // Tier 1 Right: Palette, HUD, Prism Settings
        let header_right = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(
                div()
                    .id("header-pal-trigger")
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .bg(rgb(0x131b2a))
                    .border_1()
                    .border_color(rgb(0x1e293b))
                    .text_xs()
                    .text_color(rgb(0x94a3b8))
                    .cursor(gpui::CursorStyle::PointingHand)
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|_, _, _, cx| {
                            cx.stop_propagation();
                        }),
                    )
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.toggle_command_palette(window, cx);
                        cx.stop_propagation();
                    }))
                    .child(shortcut_for("well::OpenCommandPalette", &bindings).to_string()),
            )
            .child(
                div()
                    .id("header-hud-trigger")
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .bg(rgb(0x131b2a))
                    .border_1()
                    .border_color(rgb(0x1e293b))
                    .text_xs()
                    .text_color(rgb(0x34d399))
                    .child("⚡ HUD"),
            )
            .child(
                div()
                    .id("header-settings-trigger")
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .bg(rgb(0x131b2a))
                    .border_1()
                    .border_color(rgb(0x1e293b))
                    .text_xs()
                    .text_color(rgb(0x94a3b8))
                    .cursor(gpui::CursorStyle::PointingHand)
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|_, _, _, cx| {
                            cx.stop_propagation();
                        }),
                    )
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.toggle_settings_modal(window, cx);
                        cx.stop_propagation();
                    }))
                    .child("⚙"),
            );

        // Tier 2: Shell Tab Strip (well #1, well #2, ..., well #8 ×)
        let mut tab_strip_items: Vec<gpui::AnyElement> = Vec::new();
        for (i, tab) in self.tabs.iter().enumerate() {
            let is_active = i == self.active_tab;
            let is_ssh = tab.is_ssh;
            let border_color = if is_active {
                if is_ssh {
                    rgb(0x8ec07c)
                } else {
                    rgb(0x22d3ee)
                }
            } else {
                rgb(0x1c2636)
            };
            let bg = if is_active {
                if is_ssh {
                    rgb(0x1c2e24)
                } else {
                    rgb(0x162030)
                }
            } else {
                rgb(0x0e121b)
            };
            let title = tab.title.clone();

            tab_strip_items.push(
                div()
                    .id(("tab-pill", i))
                    .bg(bg)
                    .px_2p5()
                    .py_1()
                    .rounded_t_md()
                    .border_1()
                    .border_color(border_color)
                    .flex()
                    .flex_row()
                    .gap_2()
                    .items_center()
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|_, _, _, cx| {
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        div()
                            .id(("select", i))
                            .cursor(gpui::CursorStyle::PointingHand)
                            .on_click(cx.listener(move |view, _event, window, cx| {
                                view.active_tab = i;
                                let focus =
                                    view.tabs[i].active_terminal.read(cx).focus_handle.clone();
                                window.focus(&focus);
                                cx.notify();
                            }))
                            .child(title)
                            .text_color(if is_active {
                                rgb(0xffffff)
                            } else {
                                rgb(0xa0afc3)
                            })
                            .font_weight(if is_active {
                                gpui::FontWeight::BOLD
                            } else {
                                gpui::FontWeight::NORMAL
                            })
                            .text_xs(),
                    )
                    .child(
                        div()
                            .id(("close", i))
                            .child("×")
                            .text_color(if is_active {
                                rgb(0xff788c)
                            } else {
                                rgb(0x64748b)
                            })
                            .text_xs()
                            .font_weight(gpui::FontWeight::BOLD)
                            .cursor(gpui::CursorStyle::PointingHand)
                            .on_click(cx.listener(move |view, _event, window, cx| {
                                view.close_tab(i, window, cx);
                            })),
                    )
                    .into_any_element(),
            );
        }

        div()
            .key_context("Workspace")
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.bg)
            .on_key_down(cx.listener(
                |view: &mut WorkspaceView, event: &gpui::KeyDownEvent, window, cx| {
                    if view.palette_open {
                        view.handle_palette_key_down(event, window, cx);
                        cx.stop_propagation();
                    } else if view.ssh_state.open {
                        view.handle_ssh_key_down(event, window, cx);
                        cx.stop_propagation();
                    }
                },
            ))
            .on_action(cx.listener(
                |view: &mut WorkspaceView, _: &OpenCommandPalette, window, cx| {
                    view.toggle_command_palette(window, cx);
                },
            ))
            .on_action(
                cx.listener(|view: &mut WorkspaceView, _: &NewTab, window, cx| {
                    view.add_tab(window, cx);
                }),
            )
            .on_action(cx.listener(
                |view: &mut WorkspaceView, _: &OpenSnippetPicker, window, cx| {
                    view.execute_palette_action("mneme::OpenSnippetPicker", window, cx);
                },
            ))
            .on_action(cx.listener(
                |view: &mut WorkspaceView, _: &SplitHorizontal, window, cx| {
                    view.split_active_pane(SplitDirection::Horizontal, window, cx);
                },
            ))
            .on_action(
                cx.listener(|view: &mut WorkspaceView, _: &SplitVertical, window, cx| {
                    view.split_active_pane(SplitDirection::Vertical, window, cx);
                }),
            )
            .on_action(
                cx.listener(|view: &mut WorkspaceView, _: &ClosePane, window, cx| {
                    view.close_active_pane(window, cx);
                }),
            )
            .on_action(
                cx.listener(|view: &mut WorkspaceView, _: &FocusNextPane, window, cx| {
                    view.focus_next_pane(window, cx);
                }),
            )
            .on_action(
                cx.listener(|view: &mut WorkspaceView, _: &OpenSshManager, window, cx| {
                    view.toggle_ssh_manager(window, cx);
                }),
            )
            .on_action(
                cx.listener(|view: &mut WorkspaceView, _: &OpenSettings, window, cx| {
                    view.toggle_settings_modal(window, cx);
                }),
            )
            .on_action(
                cx.listener(|view: &mut WorkspaceView, _: &ToggleCopilot, window, cx| {
                    view.execute_palette_action("pythia::ToggleCopilot", window, cx);
                }),
            )
            .on_action(cx.listener(
                |view: &mut WorkspaceView, _: &ToggleInlineEditor, window, cx| {
                    view.execute_palette_action("mneme::ToggleInlineEditor", window, cx);
                },
            ))
            .on_action(cx.listener(
                |view: &mut WorkspaceView, _: &ExpandOrNextSnippetPlaceholder, window, cx| {
                    view.execute_palette_action(
                        "mneme::ExpandOrNextSnippetPlaceholder",
                        window,
                        cx,
                    );
                },
            ))
            .on_action(cx.listener(
                |view: &mut WorkspaceView, _: &ForceExecuteUnsafeCommand, window, cx| {
                    view.execute_palette_action("mneme::ForceExecuteUnsafeCommand", window, cx);
                },
            ))
            .on_action(cx.listener(
                |view: &mut WorkspaceView, _: &ToggleLineNumbers, window, cx| {
                    view.execute_palette_action("terminal::ToggleLineNumbers", window, cx);
                },
            ))
            // Tier 1 Header Bar
            .child(
                div()
                    .id("app-titlebar-header")
                    .flex()
                    .flex_row()
                    .justify_between()
                    .items_center()
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .bg(theme.tab_inactive_bg)
                    .border_b_1()
                    .border_color(theme.border_inactive)
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|_view, event: &gpui::MouseDownEvent, window, _cx| {
                            if event.click_count == 2 {
                                window.zoom_window();
                            } else {
                                window.start_window_move();
                            }
                        }),
                    )
                    .child(header_left)
                    .child(header_center)
                    .child(header_right),
            )
            // Tier 2 Shell Tab Strip (well #1, well #2, ...)
            .child(
                div()
                    .id("app-shell-tab-strip")
                    .w_full()
                    .px_3()
                    .pt_1()
                    .pb_1()
                    .bg(theme.bg)
                    .border_b_1()
                    .border_color(rgb(0x1a2434))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|_view, event: &gpui::MouseDownEvent, window, _cx| {
                            if event.click_count == 2 {
                                window.zoom_window();
                            } else {
                                window.start_window_move();
                            }
                        }),
                    )
                    .children(tab_strip_items),
            )
            // Main Terminal Viewport + Optional ATLAS Geometric Lattice Border
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .w_full()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .px(if geometric_border { px(13.0) } else { px(0.0) })
                    .pb(if geometric_border { px(13.0) } else { px(0.0) })
                    .child(self.tabs[self.active_tab].root.render(cx))
                    .children(if geometric_border {
                        Some(
                            canvas(
                                move |_bounds, _window, _cx| {},
                                move |bounds, _prepaint, window, _cx| {
                                    let left = f32::from(bounds.origin.x) + 0.5;
                                    let top = f32::from(bounds.origin.y) + 1.0;
                                    let right =
                                        f32::from(bounds.origin.x + bounds.size.width) - 0.5;
                                    let bottom =
                                        f32::from(bounds.origin.y + bounds.size.height) - 0.5;
                                    let step = 20.0_f32;
                                    let band = 11.0_f32;
                                    if right - left <= band * 2.0 || bottom - top <= band * 2.0 {
                                        return;
                                    }

                                    let mut cyan_builder = gpui::PathBuilder::stroke(px(0.85));
                                    let mut violet_builder = gpui::PathBuilder::stroke(px(0.85));

                                    let mut i = 0usize;
                                    let mut y = top;
                                    while y < bottom - band {
                                        let end = (y + step).min(bottom - band);
                                        let mid_y = (y + end) * 0.5;
                                        let target = if i.is_multiple_of(2) {
                                            &mut cyan_builder
                                        } else {
                                            &mut violet_builder
                                        };
                                        target.add_polygon(
                                            &[
                                                gpui::point(px(left), px(y)),
                                                gpui::point(px(left + band), px(mid_y)),
                                                gpui::point(px(left), px(end)),
                                            ],
                                            true,
                                        );
                                        target.add_polygon(
                                            &[
                                                gpui::point(px(right), px(y)),
                                                gpui::point(px(right - band), px(mid_y)),
                                                gpui::point(px(right), px(end)),
                                            ],
                                            true,
                                        );
                                        y = end;
                                        i += 1;
                                    }

                                    let mut x = left;
                                    while x < right {
                                        let end = (x + step).min(right);
                                        let mid_x = (x + end) * 0.5;
                                        let target = if i.is_multiple_of(2) {
                                            &mut cyan_builder
                                        } else {
                                            &mut violet_builder
                                        };
                                        target.add_polygon(
                                            &[
                                                gpui::point(px(x), px(bottom - band)),
                                                gpui::point(px(mid_x), px(bottom)),
                                                gpui::point(px(end), px(bottom - band)),
                                            ],
                                            true,
                                        );
                                        x = end;
                                        i += 1;
                                    }

                                    let inner_left = left + band;
                                    let inner_right = right - band;
                                    let inner_bottom = bottom - band;
                                    cyan_builder.move_to(gpui::point(px(inner_left), px(top)));
                                    cyan_builder
                                        .line_to(gpui::point(px(inner_left), px(inner_bottom)));
                                    cyan_builder
                                        .line_to(gpui::point(px(inner_right), px(inner_bottom)));
                                    cyan_builder.line_to(gpui::point(px(inner_right), px(top)));

                                    if let Ok(path) = cyan_builder.build() {
                                        window.paint_path(path, rgb(0x22d3ee));
                                    }
                                    if let Ok(path) = violet_builder.build() {
                                        window.paint_path(path, rgb(0xa855f7));
                                    }
                                },
                            )
                            .absolute()
                            .inset_0(),
                        )
                    } else {
                        None
                    })
                    .children(if self.ssh_state.open {
                        Some(self.render_ssh_modal(cx))
                    } else {
                        None
                    })
                    .children(if self.palette_open {
                        Some(self.render_command_palette(cx))
                    } else {
                        None
                    })
                    .children(if settings_open {
                        Some(self.render_settings_modal(cx))
                    } else {
                        None
                    }),
            )
            .child(
                // Theia Bottom Status Bar with Interactive Context-Sensitive Help Bar
                div()
                    .w_full()
                    .h(px(24.0))
                    .px_3()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .bg(if is_active_ssh {
                        rgb(0x28332a)
                    } else {
                        theme.tab_inactive_bg
                    })
                    .border_t_1()
                    .border_color(if is_active_ssh {
                        rgb(0x8ec07c)
                    } else {
                        theme.border_inactive
                    })
                    .text_xs()
                    .font_family(font_family)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .id("status-remote-btn")
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_1()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_sm()
                                    .cursor(gpui::CursorStyle::PointingHand)
                                    .bg(if is_active_ssh {
                                        rgb(0x8ec07c)
                                    } else {
                                        theme.border_inactive
                                    })
                                    .text_color(if is_active_ssh { theme.bg } else { theme.fg })
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.toggle_ssh_manager(window, cx);
                                    }))
                                    .child("><")
                                    .child(if is_active_ssh {
                                        format!("SSH: {tab_title}")
                                    } else {
                                        format!(
                                            "Theia SSH ({})",
                                            shortcut_for("theia::OpenSshManager", &bindings)
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_1()
                                    .text_color(theme.fg)
                                    .child("")
                                    .child(git_branch)
                                    .children(if is_dirty {
                                        Some(
                                            div()
                                                .text_color(rgb(0xfabd2f))
                                                .font_weight(gpui::FontWeight::BOLD)
                                                .child("*"),
                                        )
                                    } else {
                                        None
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .text_color(rgb(0xa89984))
                            .children(footer_hints.into_iter().enumerate().map(
                                |(hidx, (kb, label))| {
                                    let label_str = label.to_string();
                                    div()
                                        .id(("footer-hint-pill", hidx))
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(theme.bg)
                                        .text_color(theme.fg)
                                        .cursor(gpui::CursorStyle::PointingHand)
                                        .on_click(cx.listener(move |view, _, window, cx| {
                                            if label_str.contains("Functions") {
                                                view.toggle_command_palette(window, cx);
                                            } else if label_str.contains("Pythia") {
                                                view.settings.update(cx, |s, _| {
                                                    s.settings_open = false;
                                                });
                                                view.ssh_state.open = false;
                                                view.palette_open = false;
                                                let active_term = view.tabs[view.active_tab]
                                                    .active_terminal
                                                    .clone();
                                                active_term.update(cx, |term, cx| {
                                                    term.pythia.active = !term.pythia.active;
                                                    cx.notify();
                                                });
                                                window.focus(&active_term.read(cx).focus_handle);
                                            } else if label_str.contains("Snippets") {
                                                view.execute_palette_action(
                                                    "mneme::ExpandSnippet",
                                                    window,
                                                    cx,
                                                );
                                            } else if label_str.contains("Split") {
                                                view.split_active_pane(
                                                    SplitDirection::Horizontal,
                                                    window,
                                                    cx,
                                                );
                                            }
                                        }))
                                        .child(format!("{kb} {label}"))
                                },
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_4()
                            .child(
                                div()
                                    .text_color(rgb(0xa89984))
                                    .child(format!("{} × {}", cols, rows)),
                            )
                            .child(
                                div()
                                    .id("footer-ln-toggle")
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .cursor(gpui::CursorStyle::PointingHand)
                                    .bg(if show_line_numbers {
                                        theme.tab_active_bg
                                    } else {
                                        theme.bg
                                    })
                                    .border_1()
                                    .border_color(if show_line_numbers {
                                        theme.border_active
                                    } else {
                                        theme.border_inactive
                                    })
                                    .text_color(if show_line_numbers {
                                        rgb(0x8ec07c)
                                    } else {
                                        rgb(0xa89984)
                                    })
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .child(if show_line_numbers {
                                        format!("Ln {active_line_no}:{active_col_no}│ln ON")
                                    } else {
                                        format!("Ln {active_line_no}:{active_col_no}│ln")
                                    })
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.execute_palette_action(
                                            "terminal::ToggleLineNumbers",
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                div()
                                    .id("status-prism-btn")
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_1()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_sm()
                                    .cursor(gpui::CursorStyle::PointingHand)
                                    .bg(if settings_open {
                                        theme.border_active
                                    } else {
                                        theme.bg
                                    })
                                    .text_color(if settings_open {
                                        theme.bg
                                    } else {
                                        theme.border_active
                                    })
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.toggle_settings_modal(window, cx);
                                    }))
                                    .child(format!(
                                        "🏛️ Theia's Prism ({})",
                                        shortcut_for("well::OpenSettings", &bindings)
                                    )),
                            ),
                    ),
            )
    }
}

fn bind_runtime_keybindings(cx: &mut App, settings: &Entity<TerminalSettings>) {
    let bindings = settings.read(cx).custom_bindings.clone();
    let mut key_bindings = Vec::new();

    macro_rules! bind_action {
        ($id:literal, $action:expr) => {
            if let Some(key) = runtime_binding(&bindings, $id) {
                key_bindings.push(KeyBinding::new(&key, $action, key_context_for($id)));
            }
        };
    }

    bind_action!("well::OpenSettings", OpenSettings);
    bind_action!("well::OpenCommandPalette", OpenCommandPalette);
    bind_action!("panes::NewTab", NewTab);
    bind_action!("mneme::OpenSnippetPicker", OpenSnippetPicker);
    bind_action!("panes::SplitHorizontal", SplitHorizontal);
    bind_action!("panes::SplitVertical", SplitVertical);
    bind_action!("panes::ClosePane", ClosePane);
    bind_action!("well::Quit", Quit);
    bind_action!("panes::FocusNextPane", FocusNextPane);
    bind_action!("theia::OpenSshManager", OpenSshManager);
    bind_action!("terminal::ToggleLineNumbers", ToggleLineNumbers);
    bind_action!("pythia::ToggleCopilot", ToggleCopilot);
    bind_action!("mneme::ToggleInlineEditor", ToggleInlineEditor);
    bind_action!(
        "mneme::ExpandOrNextSnippetPlaceholder",
        ExpandOrNextSnippetPlaceholder
    );
    bind_action!(
        "mneme::ForceExecuteUnsafeCommand",
        ForceExecuteUnsafeCommand
    );

    // The old fixed aliases (⌘⇧P and F12) bypassed persisted remappings and
    // could leave two actions active for one physical key. Rebuild the app
    // keymap from the authoritative operator catalog instead.
    cx.clear_key_bindings();
    cx.bind_keys(key_bindings);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match diagnostics::startup_command_output(&args) {
        Ok(Some(output)) => {
            println!("{output}");
            return;
        }
        Ok(None) => {}
        Err(err) => {
            eprintln!("[ERROR] {err}");
            std::process::exit(1);
        }
    }

    let (app_tx, mut app_rx) = tokio::sync::mpsc::channel(10);

    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let socket_path = well_ipc::runtime::socket_path();
            let server = well_ipc::HermesRpcServer::new(app_tx);
            match server.bind(&socket_path).await {
                Ok(bound) => {
                    let _ = bound.serve_until(std::future::pending()).await;
                }
                Err(error) => {
                    eprintln!(
                        "[well-gpui] Hermes IPC unavailable at {}: {error}",
                        socket_path.display()
                    );
                }
            }
        });
    });

    Application::new().run(move |cx: &mut App| {
        // Ensure OpenDyslexic OTF files exist in ~/Library/Fonts and register into GPUI text system
        well_render::ensure_opendyslexic_user_fonts_installed();
        if let Err(err) = cx.text_system().add_fonts(well_render::embedded_opendyslexic_fonts()) {
            eprintln!("[WARN] Failed to load embedded OpenDyslexic fonts into GPUI text system: {err}");
        }

        let settings_model = cx.new(|_| TerminalSettings::new());
        bind_runtime_keybindings(cx, &settings_model);

        cx.set_menus(vec![
            gpui::Menu {
                name: "Well".into(),
                items: vec![
                    gpui::MenuItem::action("Theia's Prism Control Center...", OpenSettings),
                    gpui::MenuItem::action("Toggle Line Numbers Gutter", ToggleLineNumbers),
                    gpui::MenuItem::separator(),
                    gpui::MenuItem::action("Quit", Quit),
                ],
            },
            gpui::Menu {
                name: "Window".into(),
                items: vec![
                    gpui::MenuItem::action("Theia SSH Manager...", OpenSshManager),
                    gpui::MenuItem::action("Theia's Prism...", OpenSettings),
                    gpui::MenuItem::separator(),
                    gpui::MenuItem::action("Close", ClosePane),
                ]
            }
        ]);

        cx.on_action(|_: &Quit, cx: &mut App| {
            cx.quit();
        });

        let settings_model_for_action = settings_model.clone();
        cx.on_action(move |_: &OpenSettings, cx: &mut App| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: Point::new(px(140.0), px(90.0)),
                    size: size(px(1140.0), px(740.0)),
                })),
                titlebar: Some(TitlebarOptions {
                    title: Some("🏛️ Theia's Prism — Operator Control Center".into()),
                    appears_transparent: true,
                    traffic_light_position: Some(Point::new(px(-9999.0), px(-9999.0))),
                }),
                is_movable: true,
                is_resizable: true,
                is_minimizable: true,
                ..Default::default()
            };

            let settings_model_clone = settings_model_for_action.clone();
            cx.open_window(options, move |window, cx| {
                let view = cx.new(|cx| SettingsView::new(cx, settings_model_clone.clone()));
                window.focus(&view.read(cx).focus_handle);
                view
            }).unwrap();
        });

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: Point::new(px(100.0), px(70.0)),
                size: size(px(1280.0), px(820.0)),
            })),
            titlebar: Some(TitlebarOptions {
                title: Some("Well — Theia's Prism Terminal".into()),
                appears_transparent: true,
                traffic_light_position: Some(Point::new(px(-9999.0), px(-9999.0))),
            }),
            is_movable: true,
            is_resizable: true,
            is_minimizable: true,
            ..Default::default()
        };

        cx.open_window(options, move |window, cx| {
            let view = cx.new(|cx| WorkspaceView::new(cx, settings_model.clone()));
            window.focus(&view.read(cx).tabs[0].active_terminal.read(cx).focus_handle);

            view.update(cx, |_, cx| {
                cx.spawn_in(window, move |weak_view: gpui::WeakEntity<WorkspaceView>, cx: &mut gpui::AsyncWindowContext| {
                    let mut cx = cx.clone();
                    async move {
                        while let Some(cmd) = app_rx.recv().await {
                            let _ = cx.update(|window, cx| {
                            if let Some(view) = weak_view.upgrade() {
                                view.update(cx, |view, cx| {
                                    match cmd {
                                        well_ipc::HermesAppCommand::SwitchTab { tab_index, respond_to } => {
                                            if tab_index < view.tabs.len() {
                                                view.active_tab = tab_index;
                                                let focus = view.tabs[view.active_tab].active_terminal.read(cx).focus_handle.clone();
                                                window.focus(&focus);
                                                cx.notify();
                                                let _ = respond_to.send(Ok(serde_json::json!({ "status": "success", "tab": tab_index })));
                                            } else {
                                                let _ = respond_to.send(Err(format!("Tab {} out of bounds", tab_index)));
                                            }
                                        }
                                        well_ipc::HermesAppCommand::SplitPane { horizontal, respond_to } => {
                                            let dir = if horizontal { SplitDirection::Horizontal } else { SplitDirection::Vertical };
                                            view.split_active_pane(dir, window, cx);
                                            let _ = respond_to.send(Ok(serde_json::json!({ "status": "success" })));
                                        }
                                        well_ipc::HermesAppCommand::SendShellInput { input_text, respond_to } => {
                                            let target = view.active_terminal(window, cx);
                                            let pty = target.read(cx).pty.clone();
                                            {
                                                let mut writer = pty.writer.lock().unwrap();
                                                match writer.write_all(input_text.as_bytes()) {
                                                    Ok(()) => {
                                                        let _ = respond_to.send(Ok(serde_json::json!({ "status": "success" })));
                                                    }
                                                    Err(e) => {
                                                        let _ = respond_to.send(Err(format!("PTY write failed: {e}")));
                                                    }
                                                }
                                            }
                                        }
                                        well_ipc::HermesAppCommand::InsertEditorText { text, respond_to } => {
                                            let target = view.active_terminal(window, cx);
                                            target.update(cx, |t, cx| {
                                                t.mneme_active = true;
                                                t.mneme_editor.set_text(&text);
                                                cx.notify();
                                            });
                                            let _ = respond_to.send(Ok(serde_json::json!({ "status": "success" })));
                                        }
                                        well_ipc::HermesAppCommand::PublishAgentLifecycle { event_name, payload, respond_to } => {
                                            eprintln!("[well-gpui] agent.lifecycle: event={event_name} payload={payload}");
                                            let _ = respond_to.send(Ok(serde_json::json!({
                                                "status": "acknowledged",
                                                "event": event_name
                                            })));
                                        }
                                        well_ipc::HermesAppCommand::ReadSurface { surface_id, respond_to } => {
                                            let terminal = match surface_id {
                                                Some(id) => view
                                                    .tabs
                                                    .iter()
                                                    .find(|t| t.tab_id == id)
                                                    .map(|t| t.active_terminal.clone()),
                                                None => Some(view.active_terminal(window, cx)),
                                            };
                                            match terminal {
                                                Some(target) => {
                                                    let screen_text = target.read(cx).pty.parser.lock()
                                                        .map(|p| {
                                                            let screen = p.screen();
                                                            let (rows, cols) = screen.size();
                                                            let mut lines = Vec::new();
                                                            for r in 0..rows as usize {
                                                                let mut line = String::new();
                                                                for c in 0..cols as usize {
                                                                    if let Some(cell) = screen.cell(r as u16, c as u16) {
                                                                        line.push_str(cell.contents());
                                                                    } else {
                                                                        line.push(' ');
                                                                    }
                                                                }
                                                                lines.push(line.trim_end().to_string());
                                                            }
                                                            lines.join("\n")
                                                        })
                                                        .unwrap_or_else(|e| format!("{e}"));
                                                    let _ = respond_to.send(Ok(serde_json::json!({
                                                        "status": "success",
                                                        "surface_text": screen_text,
                                                        "active_tab": view.active_tab,
                                                    })));
                                                }
                                                None => {
                                                    let _ = respond_to.send(Err(format!(
                                                        "surface not found: {}",
                                                        surface_id.unwrap_or_default()
                                                    )));
                                                }
                                            }
                                        }
                                        well_ipc::HermesAppCommand::WorkspaceState { respond_to } => {
                                            let _ = respond_to.send(Ok(serde_json::json!({
                                                "status": "success",
                                                "active_tab": view.active_tab,
                                                "total_tabs": view.tabs.len()
                                            })));
                                        }
                                        well_ipc::HermesAppCommand::NewTab { respond_to } => {
                                            view.add_tab(window, cx);
                                            let _ = respond_to.send(Ok(serde_json::json!({
                                                "status": "success",
                                                "tab": view.active_tab
                                            })));
                                        }
                                        well_ipc::HermesAppCommand::SendSurfaceInput { surface_id, input_text, respond_to } => {
                                            match view.tabs.iter().find(|t| t.tab_id == surface_id) {
                                                Some(tab) => {
                                                    let pty = tab.active_terminal.read(cx).pty.clone();
                                                    let mut writer = pty.writer.lock().unwrap();
                                                    match writer.write_all(input_text.as_bytes()) {
                                                        Ok(()) => {
                                                            let _ = respond_to.send(Ok(serde_json::json!({
                                                                "status": "success",
                                                                "surface_id": surface_id
                                                            })));
                                                        }
                                                        Err(e) => {
                                                            let _ = respond_to.send(Err(format!("PTY write failed: {e}")));
                                                        }
                                                    }
                                                }
                                                None => {
                                                    let _ = respond_to.send(Err(format!(
                                                        "surface not found: {surface_id}"
                                                    )));
                                                }
                                            }
                                        }
                                        well_ipc::HermesAppCommand::GetPrompt { transient: _, respond_to } => {
                                            let target = view.active_terminal(window, cx);
                                            let snap = target.read(cx).astraea.read_snapshot();
                                            let _ = respond_to.send(Ok(serde_json::json!({
                                                "status": "success",
                                                "cwd": snap.cwd,
                                                "branch": snap.git_branch,
                                                "dirty": snap.is_dirty
                                            })));
                                        }
                                        well_ipc::HermesAppCommand::GetAstraeaState { respond_to } => {
                                            let target = view.active_terminal(window, cx);
                                            let snap = target.read(cx).astraea.read_snapshot();
                                            let _ = respond_to.send(Ok(serde_json::json!({
                                                "status": "success",
                                                "cwd": snap.cwd,
                                                "branch": snap.git_branch,
                                                "dirty": snap.is_dirty,
                                                "op": snap.scm_op.as_str()
                                            })));
                                        }
                                        well_ipc::HermesAppCommand::ConnectSsh { target, respond_to } => {
                                            let dest = target.destination.clone();
                                            view.connect_ssh(target, window, cx);
                                            let _ = respond_to.send(Ok(serde_json::json!({
                                                "status": "connecting",
                                                "destination": dest,
                                                "tab": view.active_tab
                                            })));
                                        }
                                        well_ipc::HermesAppCommand::ListSshSessions { respond_to } => {
                                            let sessions = view.ssh_engine.sessions_snapshot();
                                            let _ = respond_to.send(Ok(serde_json::json!({
                                                "status": "success",
                                                "active_count": sessions.len(),
                                                "sessions": sessions
                                            })));
                                        }
                                        well_ipc::HermesAppCommand::ListSshHosts { respond_to } => {
                                            let hosts = view.ssh_engine.list_hosts();
                                            let _ = respond_to.send(Ok(serde_json::json!({
                                                "status": "success",
                                                "count": hosts.len(),
                                                "hosts": hosts
                                            })));
                                        }
                                        well_ipc::HermesAppCommand::SyncRecipes { recipes_json, respond_to } => {
                                            let history = shared_metis_history();
                                            let mut guard = history.write().unwrap();
                                            match guard.sync_recipes_json(&recipes_json) {
                                                Ok(count) => {
                                                    if let Ok(path) = well_shell::MetisHistory::default_path() {
                                                        let recipes_path = path.with_file_name("recipes.json");
                                                        let _ = guard.save_recipes_to_file(&recipes_path);
                                                    }
                                                    let _ = respond_to.send(Ok(serde_json::json!({
                                                        "status": "success",
                                                        "synced_count": count,
                                                        "total_recipes": guard.recipes().len()
                                                    })));
                                                }
                                                Err(e) => {
                                                    let _ = respond_to.send(Err(format!("JSON parsing error: {e}")));
                                                }
                                            }
                                        }
                                        well_ipc::HermesAppCommand::SearchRecipes { query, limit, respond_to } => {
                                            let history = shared_metis_history();
                                            let guard = history.read().unwrap();
                                            let results = guard.search_recipes(&query, limit);
                                            let _ = respond_to.send(Ok(serde_json::json!({
                                                "status": "success",
                                                "query": query,
                                                "count": results.len(),
                                                "recipes": results
                                            })));
                                        }
                                    }
                                });
                            }
                        });
                    }
                }
                }).detach();
            });

            view
        }).unwrap();
    });
}
