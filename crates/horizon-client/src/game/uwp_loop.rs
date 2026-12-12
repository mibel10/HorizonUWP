//! External frame-by-frame loop driver for UWP (`CoreWindow` on Xbox One Dev Mode).

use super::event_loop::EventLoopCtl;
use super::loading_window::{loading_frame, loading_renderer};
use super::{App, Game, Loading, Options, Progress, Settings, mods, startup_menu};
use horizon_client::Result;
use horizon_client::gfx::{RenderWindow, Renderer};
use horizon_client::graphics::GraphicsApi;
use horizon_client::hud::{HudAtlas, HudBatch};
use horizon_client::logging;
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Once};
use std::time::Instant;
use winit::event::MouseButton;
use winit::event_loop::ControlFlow;
use winit::keyboard::KeyCode;

static INIT_LOGGING: Once = Once::new();

/// `EventLoopCtl` implementation driven by the UWP `CoreWindow` loop.
pub(super) struct UwpLoopCtl {
    exit: Cell<bool>,
    flow: Cell<ControlFlow>,
}

impl UwpLoopCtl {
    fn new() -> Self {
        Self {
            exit: Cell::new(false),
            flow: Cell::new(ControlFlow::Poll),
        }
    }
}

impl EventLoopCtl for UwpLoopCtl {
    fn exit(&self) {
        self.exit.set(true);
    }

    fn set_control_flow(&self, flow: ControlFlow) {
        self.flow.set(flow);
    }
}

/// Resolve the prepared Minecraft `26.3` resources directory in UWP priority order:
/// 1. `<LocalFolder>/horizon-26.3` (uploaded via Xbox Device Portal)
/// 2. `<InstalledLocation>/Assets/horizon-26.3` (bundled inside `.msix`/`.appx`)
/// 3. Fallback `<LocalFolder>/horizon-26.3`
pub fn resolve_resources_dir(local_folder: &Path, installed_location: Option<&Path>) -> PathBuf {
    let local_res = local_folder.join("horizon-26.3");
    if local_res.join("horizon-resources.json").is_file() {
        return local_res;
    }
    if let Some(installed) = installed_location {
        let bundled = installed.join("Assets").join("horizon-26.3");
        if bundled.join("horizon-resources.json").is_file() {
            return bundled;
        }
    }
    local_res
}

/// Translate a Windows Virtual-Key (`VK_*`) code from `CoreWindow::KeyDown/KeyUp` into a `winit::keyboard::KeyCode`.
pub fn vk_to_keycode(vk: u32) -> Option<KeyCode> {
    Some(match vk {
        0x08 => KeyCode::Backspace,
        0x09 => KeyCode::Tab,
        0x0D => KeyCode::Enter,
        0x10 | 0xA0 => KeyCode::ShiftLeft,
        0xA1 => KeyCode::ShiftRight,
        0x11 | 0xA2 => KeyCode::ControlLeft,
        0xA3 => KeyCode::ControlRight,
        0x12 | 0xA4 => KeyCode::AltLeft,
        0xA5 => KeyCode::AltRight,
        0x1B => KeyCode::Escape,
        0x20 => KeyCode::Space,
        0x25 => KeyCode::ArrowLeft,
        0x26 => KeyCode::ArrowUp,
        0x27 => KeyCode::ArrowRight,
        0x28 => KeyCode::ArrowDown,
        0x30 => KeyCode::Digit0,
        0x31 => KeyCode::Digit1,
        0x32 => KeyCode::Digit2,
        0x33 => KeyCode::Digit3,
        0x34 => KeyCode::Digit4,
        0x35 => KeyCode::Digit5,
        0x36 => KeyCode::Digit6,
        0x37 => KeyCode::Digit7,
        0x38 => KeyCode::Digit8,
        0x39 => KeyCode::Digit9,
        0x41 => KeyCode::KeyA,
        0x42 => KeyCode::KeyB,
        0x43 => KeyCode::KeyC,
        0x44 => KeyCode::KeyD,
        0x45 => KeyCode::KeyE,
        0x46 => KeyCode::KeyF,
        0x47 => KeyCode::KeyG,
        0x48 => KeyCode::KeyH,
        0x49 => KeyCode::KeyI,
        0x4A => KeyCode::KeyJ,
        0x4B => KeyCode::KeyK,
        0x4C => KeyCode::KeyL,
        0x4D => KeyCode::KeyM,
        0x4E => KeyCode::KeyN,
        0x4F => KeyCode::KeyO,
        0x50 => KeyCode::KeyP,
        0x51 => KeyCode::KeyQ,
        0x52 => KeyCode::KeyR,
        0x53 => KeyCode::KeyS,
        0x54 => KeyCode::KeyT,
        0x55 => KeyCode::KeyU,
        0x56 => KeyCode::KeyV,
        0x57 => KeyCode::KeyW,
        0x58 => KeyCode::KeyX,
        0x59 => KeyCode::KeyY,
        0x5A => KeyCode::KeyZ,
        0x70 => KeyCode::F1,
        0x71 => KeyCode::F2,
        0x72 => KeyCode::F3,
        0x73 => KeyCode::F4,
        0x74 => KeyCode::F5,
        0x75 => KeyCode::F6,
        0x76 => KeyCode::F7,
        0x77 => KeyCode::F8,
        0x78 => KeyCode::F9,
        0x79 => KeyCode::F10,
        0x7A => KeyCode::F11,
        0x7B => KeyCode::F12,
        _ => return None,
    })
}

/// Host state for running Horizon inside a UWP `CoreWindow`.
pub struct UwpHost {
    render_window: RenderWindow,
    local_folder: PathBuf,
    resources_dir: PathBuf,
    saves_dir: PathBuf,
    app: Option<App>,
    fallback_renderer: Option<(Renderer, HudAtlas, String)>,
    pending_keys: Vec<(KeyCode, bool)>,
    /// CoreWindow pointer events queued from the C++ host between frames:
    /// (kind, x, y, buttons) in physical pixels; kind 3 is the wheel, whose
    /// `buttons` carry the delta as int32 bits (120 per notch).
    pending_pointer: Vec<(u32, f32, f32, u32)>,
    /// The last pointer button mask applied (bits 1/2/4 = left/right/middle),
    /// so moves and releases become press/release edges only once.
    pointer_buttons: u32,
    uwp_pad: Option<horizon_client::gamepad::PadState>,
    ctl: UwpLoopCtl,
}

impl UwpHost {
    /// Initialize the UWP host with a `CustomRenderWindow` (`CoreWindow`), writable `LocalFolder`,
    /// and optional app package `InstalledLocation`.
    pub fn new<W: horizon_client::gfx::CustomRenderWindow>(
        window: Arc<W>,
        local_folder: PathBuf,
        installed_location: Option<PathBuf>,
    ) -> Result<Self> {
        // Reserve 4 cores on Xbox One's 8-core Jaguar CPU for render, server, DX12, and audio.
        horizon_threads::jobs::configure(4);

        let saves_dir = local_folder.join("saves");
        let _ = std::fs::create_dir_all(&saves_dir);
        let resources_dir = resolve_resources_dir(&local_folder, installed_location.as_deref());

        INIT_LOGGING.call_once(|| {
            logging::set_game_home(local_folder.clone());
            logging::set_player_dir(local_folder.clone());
            let _ = std::env::set_current_dir(&local_folder);
            logging::init(&local_folder, "Render thread");
            crate::crash::install(local_folder.clone(), "client");
            log::info!(
                "Horizon UWP initialized (home={}, resources={})",
                local_folder.display(),
                resources_dir.display()
            );
        });

        logging::flush();
        super::install_native_hooks();
        horizon_threads::put_helpers_behind();
        horizon_threads::favour_current();

        let render_window = RenderWindow::from(window);
        let size = render_window.inner_size();
        let started = Instant::now();

        let loading = if resources_dir.join("horizon-resources.json").is_file() {
            Self::start_loading(&render_window, &resources_dir, [size.width, size.height], started)
                .map_err(|err| format!("Failed to start loader: {err}"))
        } else {
            Err(String::from(
                "Missing horizon-resources.json. Upload prepared files to LocalState/horizon-26.3.",
            ))
        };
        let (app, fallback_renderer) = match loading {
            Ok(loading) => (Some(App::Loading(Box::new(loading))), None),
            Err(message) => {
                log::error!("Horizon UWP: {message} Resources: {}", resources_dir.display());
                logging::flush();
                let boot = HudAtlas::boot();
                let renderer = loading_renderer(
                    render_window.clone(),
                    false,
                    Some(&boot),
                    None,
                    None,
                    GraphicsApi::Dx12,
                )
                .inspect_err(|err| {
                    log::error!("Horizon UWP: fallback renderer failed: {err}");
                    logging::flush();
                })?;
                (None, Some((renderer, boot, message)))
            }
        };

        logging::flush();
        Ok(Self {
            render_window,
            local_folder,
            resources_dir,
            saves_dir,
            app,
            fallback_renderer,
            pending_keys: Vec::new(),
            pending_pointer: Vec::new(),
            pointer_buttons: 0,
            uwp_pad: None,
            ctl: UwpLoopCtl::new(),
        })
    }

    fn start_loading(
        render_window: &RenderWindow,
        resources_dir: &Path,
        window_size: [u32; 2],
        started: Instant,
    ) -> Result<Loading> {
        mods::register_components(resources_dir)?;
        mods::register_standalone_models();
        mods::register_layer_definitions();

        let options_path = Game::options_path();
        let first_launch = !options_path.exists();
        let mut settings = Settings::load(&options_path);
        super::unclean_start_recovery(&mut settings);
        if first_launch {
            // Performance-tuned 60 FPS preset for Xbox One S on first launch.
            settings.render_distance = 6;
            settings.simulation_distance = 5;
            settings.graphics_preset = "fast".into();
            settings.clouds = "fast".into();
            settings.particles = 1;
            settings.entity_distance = 0.75;
            settings.vsync = true;
        }
        settings.horizon.api = GraphicsApi::Dx12;
        settings.file.set(
            "startedCleanly",
            horizon_client::options_file::V::Bool(false),
        );
        settings.save(&options_path);

        let options = Options::for_uwp(resources_dir.to_path_buf(), window_size);
        let progress = Progress::new();
        let (receiver, loader) =
            startup_menu::spawn_loader(&options, &settings, resources_dir, started, &progress)?;
        let menu = startup_menu::StartupMenu::new(&options, None)?;
        let boot = HudAtlas::boot();
        log::info!("Horizon UWP: creating DX12 loading renderer");
        logging::flush();
        let renderer = loading_renderer(
            render_window.clone(),
            false,
            Some(&boot),
            None,
            None,
            GraphicsApi::Dx12,
        )?;
        horizon_client::hud::GUI_SCALE.store(
            settings.gui_scale,
            std::sync::atomic::Ordering::Relaxed,
        );

        Ok(Loading {
            window: None,
            render_window: Some(render_window.clone()),
            renderer: Some(renderer),
            boot,
            gui: None,
            settings,
            fullscreen: horizon_client::window::FullscreenState::new(true),
            video_modes: Default::default(),
            options: Some(options),
            vanilla_root: resources_dir.to_path_buf(),
            pack_error: None,
            started,
            panorama_rotation: Default::default(),
            progress,
            receiver,
            loaded: None,
            delivered: false,
            handle: Some(loader),
            shown: false,
            ui_at: None,
            title_drawn: false,
            menu,
            error: None,
        })
    }

    pub fn render_window(&self) -> &RenderWindow {
        &self.render_window
    }

    pub fn local_folder(&self) -> &PathBuf {
        &self.local_folder
    }

    pub fn resources_dir(&self) -> &PathBuf {
        &self.resources_dir
    }

    pub fn saves_dir(&self) -> &PathBuf {
        &self.saves_dir
    }

    /// Resize the DX12 swapchain when `CoreWindow` changes size or DPI.
    pub fn resize(&mut self, width: u32, height: u32) {
        let w = width.max(1);
        let h = height.max(1);
        match &mut self.app {
            Some(App::Loading(loading)) => {
                if let Some(renderer) = &mut loading.renderer {
                    renderer.resize(w, h);
                }
            }
            Some(App::Ready(split)) => {
                if let Some(renderer) = &mut split.host.renderer {
                    renderer.resize(w, h);
                }
            }
            None => {
                if let Some((renderer, _, _)) = &mut self.fallback_renderer {
                    renderer.resize(w, h);
                }
            }
        }
    }

    /// Forward a Windows Virtual-Key press/release from `CoreWindow`.
    pub fn key_event(&mut self, virtual_key: u32, pressed: bool) {
        if let Some(code) = vk_to_keycode(virtual_key) {
            self.pending_keys.push((code, pressed));
        }
    }

    /// Forward a CoreWindow pointer event (USB mouse/touch on the console):
    /// kind 0 moved, 1 pressed, 2 released, 3 wheel; `x`/`y` are physical
    /// pixels and `buttons` the held-button mask (bits 1/2/4) or, for the
    /// wheel, the delta as int32 bits. Applied in the Ready state, where the
    /// desktop window's mouse path lives; ignored while loading.
    pub fn pointer_event(&mut self, kind: u32, x: f32, y: f32, buttons: u32) {
        self.pending_pointer.push((kind, x, y, buttons));
    }

    /// Update the active Xbox/UWP gamepad state from `Windows.Gaming.Input.Gamepad`.
    pub fn gamepad_state(
        &mut self,
        connected: bool,
        buttons: u32,
        left: [f32; 2],
        right: [f32; 2],
        triggers: [f32; 2],
    ) {
        self.uwp_pad = connected.then_some(horizon_client::gamepad::PadState {
            buttons,
            left: [left[0].clamp(-1.0, 1.0), left[1].clamp(-1.0, 1.0)],
            right: [right[0].clamp(-1.0, 1.0), right[1].clamp(-1.0, 1.0)],
            triggers: [triggers[0].clamp(0.0, 1.0), triggers[1].clamp(0.0, 1.0)],
        });
    }

    /// Drain queued keyboard events translated for the current frame.
    pub fn take_pending_keys(&mut self) -> Vec<(KeyCode, bool)> {
        std::mem::take(&mut self.pending_keys)
    }

    /// Advance one frame and render. Returns `false` when the host should exit.
    pub fn tick_and_render(&mut self) -> bool {
        let keys = self.take_pending_keys();
        // Drained here: only the Ready state consumes pointer events (the
        // loading screens have no mouse path), the rest drop them.
        let pointer = std::mem::take(&mut self.pending_pointer);
        if let Some(app) = &mut self.app {
            match app {
                App::Loading(loading) => {
                    for (code, pressed) in keys {
                        if pressed && code == KeyCode::Escape {
                            self.ctl.exit();
                            return false;
                        }
                    }
                    if let Err(error) = loading.poll_menu_resources() {
                        log::error!("Horizon UWP: menu resource load failed: {error}");
                        self.ctl.exit();
                        return false;
                    }
                    loading.draw();
                    if loading.error.is_some() {
                        if let Some(err) = &loading.error {
                            log::error!("Horizon UWP: loading error: {err}");
                        }
                        self.ctl.exit();
                        return false;
                    }
                    if !loading.menu.reload_packs && loading.ready_for_handoff()
                        && let Some(loaded) = loading.loaded.take()
                    {
                        match loaded {
                            Err(err) => {
                                log::error!("Horizon UWP: loader failed: {err}");
                                self.ctl.exit();
                                return false;
                            }
                            Ok(loaded) => match loading.finish(loaded) {
                                Ok(Some(split)) => {
                                    *app = App::Ready(Box::new(split));
                                }
                                Ok(None) => {
                                    self.ctl.exit();
                                    return false;
                                }
                                Err(err) => {
                                    log::error!("Horizon UWP: handoff failed: {err}");
                                    self.ctl.exit();
                                    return false;
                                }
                            },
                        }
                    }
                }
                App::Ready(split) => {
                    for (code, pressed) in keys {
                        if pressed {
                            split.host.physical_keys.insert(code);
                        } else {
                            split.host.physical_keys.remove(&code);
                        }
                        let _ = split.host.mapped_key_event(code, pressed, false);
                    }
                    for (kind, x, y, buttons) in pointer {
                        let scale = split
                            .host
                            .renderer
                            .as_ref()
                            .map(|r| HudBatch::new([r.config.width, r.config.height]).scale)
                            .unwrap_or(1.0);
                        split.host.cursor = (x / scale, y / scale);
                        if kind == 3 {
                            // Wheel: the pad's bumpers cover hotbar steps on
                            // Xbox; a USB wheel still moves the cursor above.
                            continue;
                        }
                        let changed = self.pointer_buttons ^ buttons;
                        self.pointer_buttons = buttons;
                        for (bit, button) in [
                            (1u32, MouseButton::Left),
                            (2, MouseButton::Right),
                            (4, MouseButton::Middle),
                        ] {
                            if changed & bit == 0 {
                                continue;
                            }
                            let pressed = buttons & bit != 0;
                            if pressed {
                                split.host.physical_buttons.insert(button);
                            } else {
                                split.host.physical_buttons.remove(&button);
                            }
                            let _ = split.host.play_mouse(button, pressed);
                        }
                    }
                    split.host.pad.feed = self.uwp_pad;
                    if self.uwp_pad.is_some() {
                        split.host.pad.style = horizon_client::gamepad::GlyphStyle::Xbox;
                        if split.host.pad.device.is_none() {
                            split.host.pad.device = Some(horizon_client::controller_ui::Device {
                                name: "Xbox Controller".to_owned(),
                                vendor: Some(0x045E),
                                product: None,
                            });
                        }
                    }
                    split.host.idle(&self.ctl);
                }
            }
        } else if let Some((renderer, boot, message)) = &mut self.fallback_renderer {
            for (code, pressed) in keys {
                if pressed && code == KeyCode::Escape {
                    self.ctl.exit();
                }
            }
            let mut batch = HudBatch::new([renderer.config.width, renderer.config.height]);
            horizon_client::ui_theme::draw_boot(boot, &mut batch, std::slice::from_ref(message));
            let frame = loading_frame(&batch);
            if let Err(error) = renderer.render(&frame) {
                log::warn!("Horizon UWP: render error: {error}");
            }
        }
        !self.ctl.exit.get()
    }

    /// Request graceful shutdown and save state.
    pub fn shutdown(&mut self) {
        if let Some(App::Ready(split)) = &mut self.app {
            split.host.shut_down();
        }
        self.ctl.exit();
    }
}

#[cfg(test)]
mod resource_tests {
    use super::resolve_resources_dir;
    use std::fs;

    #[test]
    fn partial_portal_upload_does_not_hide_bundled_resources() {
        let root = std::env::temp_dir().join(format!("horizon-uwp-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let local = root.join("horizon-26.3");
        let bundled = root.join("Assets/horizon-26.3");
        fs::create_dir_all(&bundled).unwrap();
        fs::create_dir(&local).unwrap();
        assert_eq!(resolve_resources_dir(&root, None), local);
        fs::write(bundled.join("horizon-resources.json"), "{}").unwrap();
        assert_eq!(resolve_resources_dir(&root, Some(&root)), bundled);
        fs::write(local.join("horizon-resources.json"), "{}").unwrap();
        assert_eq!(resolve_resources_dir(&root, Some(&root)), local);
        fs::remove_dir_all(root).unwrap();
    }
}
