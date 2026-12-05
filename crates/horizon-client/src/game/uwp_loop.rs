//! External frame-by-frame loop driver for UWP (`CoreWindow` on Xbox One Dev Mode).

use super::event_loop::EventLoopCtl;
use super::loading_window::{loading_frame, loading_renderer};
use horizon_client::Result;
use horizon_client::gfx::{RenderWindow, Renderer};
use horizon_client::graphics::GraphicsApi;
use horizon_client::hud::{HudAtlas, HudBatch};
use horizon_client::logging;
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Once};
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
    if local_res.exists() {
        return local_res;
    }
    if let Some(installed) = installed_location {
        let bundled = installed.join("Assets").join("horizon-26.3");
        if bundled.exists() {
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
    boot: HudAtlas,
    renderer: Option<Renderer>,
    pending_keys: Vec<(KeyCode, bool)>,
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
        let resources_dir = resolve_resources_dir(&local_folder, installed_location.as_deref());

        INIT_LOGGING.call_once(|| {
            logging::set_game_home(local_folder.clone());
            logging::init(&local_folder, "Render thread");
            crate::crash::install(local_folder.clone(), "client");
            log::info!(
                "Horizon UWP initialized (home={}, resources={})",
                local_folder.display(),
                resources_dir.display()
            );
        });

        let render_window = RenderWindow::from(window);
        let boot = HudAtlas::boot();
        let renderer = match loading_renderer(
            render_window.clone(),
            false,
            Some(&boot),
            None,
            None,
            GraphicsApi::Dx12,
        ) {
            Ok(renderer) => Some(renderer),
            Err(error) => {
                log::error!("Horizon UWP: failed to initialize DX12 renderer: {error}");
                None
            }
        };

        Ok(Self {
            render_window,
            local_folder,
            resources_dir,
            saves_dir,
            boot,
            renderer,
            pending_keys: Vec::new(),
            ctl: UwpLoopCtl::new(),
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
        if let Some(renderer) = &mut self.renderer {
            renderer.resize(width.max(1), height.max(1));
        }
    }

    /// Forward a Windows Virtual-Key press/release from `CoreWindow`.
    pub fn key_event(&mut self, virtual_key: u32, pressed: bool) {
        if let Some(code) = vk_to_keycode(virtual_key) {
            self.pending_keys.push((code, pressed));
        }
    }

    /// Drain queued keyboard events translated for the current frame.
    pub fn take_pending_keys(&mut self) -> Vec<(KeyCode, bool)> {
        std::mem::take(&mut self.pending_keys)
    }

    /// Advance one frame and render. Returns `false` when the host should exit.
    pub fn tick_and_render(&mut self) -> bool {
        if let Some(renderer) = &mut self.renderer {
            let _ = &self.boot;
            let batch = HudBatch::new([renderer.config.width, renderer.config.height]);
            let frame = loading_frame(&batch);
            if let Err(error) = renderer.render(&frame) {
                log::warn!("Horizon UWP: render error: {error}");
            }
        }
        !self.ctl.exit.get()
    }

    /// Request graceful shutdown and save state.
    pub fn shutdown(&mut self) {
        self.ctl.exit();
    }
}
