//! C-ABI bridge between the C++/WinRT UWP CoreWindow host and Horizon.

use core::ffi::c_void;
use core::ptr::NonNull;
use horizon_client::UwpHost;
use horizon_client::gfx::CustomRenderWindow;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicU32, AtomicU64, Ordering},
};
use horizon_client::mod_api::wgpu::rwh::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawDisplayHandle,
    RawWindowHandle, WinRtWindowHandle, WindowHandle, WindowsDisplayHandle,
};
use horizon_client::mod_api::winit::dpi::PhysicalSize;

/// UWP `CoreWindow` wrapper implementing `CustomRenderWindow` for `wgpu::Surface` creation.
#[derive(Debug)]
pub struct UwpWindow {
    core_window: NonNull<c_void>,
    width: AtomicU32,
    height: AtomicU32,
    scale_factor_bits: AtomicU64,
}

// SAFETY: `core_window` is a `CoreWindow` agile/COM pointer managed by the UWP host for the
// lifetime of the app; atomic dimensions and scale are safe to read/write across threads.
unsafe impl Send for UwpWindow {}
unsafe impl Sync for UwpWindow {}

impl UwpWindow {
    pub fn new(core_window: NonNull<c_void>, width: u32, height: u32, scale_factor: f64) -> Self {
        Self {
            core_window,
            width: AtomicU32::new(width.max(1)),
            height: AtomicU32::new(height.max(1)),
            scale_factor_bits: AtomicU64::new(if scale_factor > 0.0 {
                scale_factor.to_bits()
            } else {
                1.0_f64.to_bits()
            }),
        }
    }

    pub fn set_size(&self, width: u32, height: u32, scale_factor: f64) {
        self.width.store(width.max(1), Ordering::Relaxed);
        self.height.store(height.max(1), Ordering::Relaxed);
        if scale_factor > 0.0 {
            self.scale_factor_bits
                .store(scale_factor.to_bits(), Ordering::Relaxed);
        }
    }
}

impl HasWindowHandle for UwpWindow {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let handle = WinRtWindowHandle::new(self.core_window);
        // SAFETY: `core_window` outlives the `WindowHandle` borrow.
        Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::WinRt(handle)) })
    }
}

impl HasDisplayHandle for UwpWindow {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        let handle = WindowsDisplayHandle::new();
        // SAFETY: `WindowsDisplayHandle` carries no borrowed pointers.
        Ok(unsafe { DisplayHandle::borrow_raw(RawDisplayHandle::Windows(handle)) })
    }
}

impl CustomRenderWindow for UwpWindow {
    fn inner_size(&self) -> PhysicalSize<u32> {
        PhysicalSize::new(
            self.width.load(Ordering::Relaxed),
            self.height.load(Ordering::Relaxed),
        )
    }

    fn scale_factor(&self) -> f64 {
        f64::from_bits(self.scale_factor_bits.load(Ordering::Relaxed))
    }
}

/// Opaque application state owned by the UWP host.
pub struct HorizonApp {
    window: Arc<UwpWindow>,
    host: UwpHost,
}

/// Initialize the Horizon UWP bridge with the `CoreWindow` pointer, writable `LocalFolder`,
/// and optional package `InstalledLocation`.
///
/// # Safety
/// `core_window` must be a valid non-null `IUnknown*` to a UWP `CoreWindow`.
/// `local_folder_utf8` and `installed_location_utf8` must point to valid UTF-8 bytes for their
/// respective lengths when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn horizon_uwp_init_with_assets(
    core_window: *mut c_void,
    width: u32,
    height: u32,
    dpi_scale: f32,
    local_folder_utf8: *const u8,
    local_folder_len: usize,
    installed_location_utf8: *const u8,
    installed_location_len: usize,
) -> *mut HorizonApp {
    let Some(core_window) = NonNull::new(core_window) else {
        return core::ptr::null_mut();
    };
    let local_folder = if !local_folder_utf8.is_null() && local_folder_len > 0 {
        let bytes = unsafe { core::slice::from_raw_parts(local_folder_utf8, local_folder_len) };
        String::from_utf8_lossy(bytes).into_owned().into()
    } else {
        PathBuf::from(".")
    };
    let installed_location = if !installed_location_utf8.is_null() && installed_location_len > 0 {
        let bytes =
            unsafe { core::slice::from_raw_parts(installed_location_utf8, installed_location_len) };
        Some(PathBuf::from(String::from_utf8_lossy(bytes).into_owned()))
    } else {
        None
    };
    let scale = if dpi_scale > 0.0 {
        f64::from(dpi_scale)
    } else {
        1.0
    };
    let window = Arc::new(UwpWindow::new(core_window, width, height, scale));
    let Ok(host) = UwpHost::new(window.clone(), local_folder, installed_location) else {
        return core::ptr::null_mut();
    };
    Box::into_raw(Box::new(HorizonApp { window, host }))
}

/// Initialize the Horizon UWP bridge with the `CoreWindow` pointer and writable `LocalFolder`.
///
/// # Safety
/// `core_window` must be a valid non-null `IUnknown*` to a UWP `CoreWindow`, and
/// `local_folder_utf8` must point to `local_folder_len` valid UTF-8 bytes if non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn horizon_uwp_init(
    core_window: *mut c_void,
    width: u32,
    height: u32,
    dpi_scale: f32,
    local_folder_utf8: *const u8,
    local_folder_len: usize,
) -> *mut HorizonApp {
    unsafe {
        horizon_uwp_init_with_assets(
            core_window,
            width,
            height,
            dpi_scale,
            local_folder_utf8,
            local_folder_len,
            core::ptr::null(),
            0,
        )
    }
}

/// Pull mixed `f32` PCM samples for the UWP host's XAudio2 / WASAPI output callback.
///
/// # Safety
/// `out_f32` must point to a writable buffer of at least `sample_count` `f32` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn horizon_uwp_audio_render(
    out_f32: *mut f32,
    sample_count: usize,
    sample_rate: u32,
    channels: u32,
) {
    if out_f32.is_null() || sample_count == 0 {
        return;
    }
    let out = unsafe { core::slice::from_raw_parts_mut(out_f32, sample_count) };
    horizon_client::audio::mix_uwp_f32(out, sample_rate.max(1), channels.max(1) as usize);
}

/// Notify Horizon of a `CoreWindow` size or DPI scale change.
///
/// # Safety
/// `app` must be a valid pointer returned by `horizon_uwp_init`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn horizon_uwp_resize(
    app: *mut HorizonApp,
    width: u32,
    height: u32,
    dpi_scale: f32,
) {
    if app.is_null() {
        return;
    }
    let app = unsafe { &mut *app };
    app.window.set_size(width, height, f64::from(dpi_scale));
    app.host.resize(width, height);
}

/// Forward a keyboard event from `CoreWindow` using Windows Virtual-Key codes.
///
/// # Safety
/// `app` must be a valid pointer returned by `horizon_uwp_init`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn horizon_uwp_key_event(
    app: *mut HorizonApp,
    virtual_key: u32,
    pressed: bool,
) {
    if app.is_null() {
        return;
    }
    let app = unsafe { &mut *app };
    app.host.key_event(virtual_key, pressed);
}

/// Forward a CoreWindow pointer event (USB mouse/touch): kind 0 moved,
/// 1 pressed, 2 released, 3 wheel (buttons then carry the delta as int32 bits,
/// 120 per notch); `x`/`y` are physical pixels and `buttons` the held-button
/// mask (bits 1/2/4 = left/right/middle) for the other kinds.
///
/// # Safety
/// `app` must be a valid pointer returned by `horizon_uwp_init`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn horizon_uwp_pointer_event(
    app: *mut HorizonApp,
    kind: u32,
    x: f32,
    y: f32,
    buttons: u32,
) {
    if app.is_null() {
        return;
    }
    let app = unsafe { &mut *app };
    app.host.pointer_event(kind, x, y, buttons);
}

/// Forward the active Xbox/UWP gamepad state from `Windows.Gaming.Input.Gamepad`.
///
/// # Safety
/// `app` must be a valid pointer returned by `horizon_uwp_init`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn horizon_uwp_gamepad_state(
    app: *mut HorizonApp,
    connected: bool,
    buttons: u32,
    left_x: f32,
    left_y: f32,
    right_x: f32,
    right_y: f32,
    left_trigger: f32,
    right_trigger: f32,
) {
    if app.is_null() {
        return;
    }
    let app = unsafe { &mut *app };
    app.host.gamepad_state(
        connected,
        buttons,
        [left_x, left_y],
        [right_x, right_y],
        [left_trigger, right_trigger],
    );
}

/// Advance one frame and render. Returns `false` when the host should exit.
///
/// # Safety
/// `app` must be a valid pointer returned by `horizon_uwp_init`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn horizon_uwp_tick_and_render(app: *mut HorizonApp) -> bool {
    if app.is_null() {
        return false;
    }
    let app = unsafe { &mut *app };
    let running = app.host.tick_and_render();
    if !running {
        horizon_client::logging::flush();
    }
    running
}

/// Tear down and free the `HorizonApp` instance.
///
/// # Safety
/// `app` must be a valid pointer returned by `horizon_uwp_init`, and must not be used after.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn horizon_uwp_shutdown(app: *mut HorizonApp) {
    if !app.is_null() {
        unsafe {
            let mut boxed = Box::from_raw(app);
            boxed.host.shutdown();
        }
    }
}
