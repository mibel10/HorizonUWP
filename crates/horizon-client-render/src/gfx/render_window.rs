//! Window handle abstraction for `Renderer` and `wgpu::Surface` creation.
//!
//! Desktop builds wrap `Arc<winit::window::Window>`, while UWP builds (Xbox One Dev Mode)
//! wrap an external `CustomRenderWindow` provided by `horizon-uwp`.

use std::fmt;
use std::sync::Arc;
use wgpu::rwh::{DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle};
use winit::dpi::PhysicalSize;
#[cfg(not(target_vendor = "uwp"))]
use winit::window::Window;

/// External window target (such as a UWP `CoreWindow` wrapper in `horizon-uwp`).
pub trait CustomRenderWindow:
    HasWindowHandle + HasDisplayHandle + Send + Sync + fmt::Debug + 'static
{
    fn inner_size(&self) -> PhysicalSize<u32>;
    fn scale_factor(&self) -> f64;
    fn pre_present_notify(&self) {}
}

/// Window target passed to `wgpu` for surface creation and presentation.
#[derive(Debug, Clone)]
pub enum RenderWindow {
    #[cfg(not(target_vendor = "uwp"))]
    Desktop(Arc<Window>),
    Custom(Arc<dyn CustomRenderWindow>),
}

#[cfg(not(target_vendor = "uwp"))]
impl From<Arc<Window>> for RenderWindow {
    fn from(window: Arc<Window>) -> Self {
        Self::Desktop(window)
    }
}

impl<T: CustomRenderWindow> From<Arc<T>> for RenderWindow {
    fn from(window: Arc<T>) -> Self {
        Self::Custom(window)
    }
}

impl RenderWindow {
    /// Returns the inner desktop `winit::window::Window` if this is a desktop window.
    #[cfg(not(target_vendor = "uwp"))]
    pub fn as_winit(&self) -> Option<&Arc<Window>> {
        match self {
            Self::Desktop(w) => Some(w),
            Self::Custom(_) => None,
        }
    }

    pub fn inner_size(&self) -> PhysicalSize<u32> {
        match self {
            #[cfg(not(target_vendor = "uwp"))]
            Self::Desktop(w) => w.inner_size(),
            Self::Custom(w) => w.inner_size(),
        }
    }

    pub fn scale_factor(&self) -> f64 {
        match self {
            #[cfg(not(target_vendor = "uwp"))]
            Self::Desktop(w) => w.scale_factor(),
            Self::Custom(w) => w.scale_factor(),
        }
    }

    pub fn pre_present_notify(&self) {
        match self {
            #[cfg(not(target_vendor = "uwp"))]
            Self::Desktop(w) => w.pre_present_notify(),
            Self::Custom(w) => w.pre_present_notify(),
        }
    }
}

impl HasWindowHandle for RenderWindow {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        match self {
            #[cfg(not(target_vendor = "uwp"))]
            Self::Desktop(w) => w.window_handle(),
            Self::Custom(w) => w.window_handle(),
        }
    }
}

impl HasDisplayHandle for RenderWindow {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        match self {
            #[cfg(not(target_vendor = "uwp"))]
            Self::Desktop(w) => w.display_handle(),
            Self::Custom(w) => w.display_handle(),
        }
    }
}
