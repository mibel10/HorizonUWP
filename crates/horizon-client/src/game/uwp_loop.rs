//! External frame-by-frame loop driver for UWP (`CoreWindow` on Xbox One Dev Mode).

use super::event_loop::EventLoopCtl;
use horizon_client::Result;
use horizon_client::gfx::RenderWindow;
use horizon_client::logging;
use std::cell::Cell;
use std::path::PathBuf;
use std::sync::Arc;
use winit::event_loop::ControlFlow;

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

/// Host state for running Horizon inside a UWP `CoreWindow`.
pub struct UwpHost {
    render_window: RenderWindow,
    local_folder: PathBuf,
    ctl: UwpLoopCtl,
}

impl UwpHost {
    /// Initialize the UWP host with a `CustomRenderWindow` (`CoreWindow`) and writable `LocalFolder`.
    pub fn new<W: horizon_client::gfx::CustomRenderWindow>(
        window: Arc<W>,
        local_folder: PathBuf,
    ) -> Result<Self> {
        logging::set_game_home(local_folder.clone());
        Ok(Self {
            render_window: RenderWindow::from(window),
            local_folder,
            ctl: UwpLoopCtl::new(),
        })
    }

    pub fn render_window(&self) -> &RenderWindow {
        &self.render_window
    }

    pub fn local_folder(&self) -> &PathBuf {
        &self.local_folder
    }

    /// Forward a Windows Virtual-Key press/release from `CoreWindow`.
    pub fn key_event(&mut self, _virtual_key: u32, _pressed: bool) {}

    /// Advance one frame; returns `false` when the host should exit.
    pub fn tick_and_render(&mut self) -> bool {
        !self.ctl.exit.get()
    }

    /// Request graceful shutdown and save state.
    pub fn shutdown(&mut self) {
        self.ctl.exit();
    }
}
