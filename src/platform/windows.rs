// Win32 calls behind `platform`: DWM cloaking and backdrop, the saved
// placement, the icon and the taskbar.

use winit::window::{Window, WindowAttributes};

use crate::window_state::WindowState;

pub fn window_attributes(
    mut attrs: WindowAttributes,
    hidden: bool,
    opacity: f32,
) -> WindowAttributes {
    use winit::platform::windows::{IconExtWindows, WindowAttributesExtWindows};
    use winit::window::Icon;

    if hidden {
        attrs = attrs.with_skip_taskbar(true);
    }
    if opacity < 1.0 {
        attrs = attrs.with_no_redirection_bitmap(true);
    }
    match (Icon::from_resource(1, None), Icon::from_resource(1, None)) {
        (Ok(window_icon), Ok(taskbar_icon)) => attrs
            .with_window_icon(Some(window_icon))
            .with_taskbar_icon(Some(taskbar_icon)),
        (Err(err), _) | (_, Err(err)) => {
            log::warn!("icon not loaded: {err}");
            attrs
        }
    }
}

pub fn ctrl_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL};
    unsafe { GetAsyncKeyState(VK_CONTROL.0 as i32) < 0 }
}

pub fn normal_placement(window: &Window) -> Option<WindowState> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowPlacement, SW_SHOWMAXIMIZED, WINDOWPLACEMENT,
    };
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let RawWindowHandle::Win32(handle) = window.window_handle().ok()?.as_raw() else {
        return None;
    };
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    unsafe { GetWindowPlacement(HWND(handle.hwnd.get() as *mut _), &mut placement) }.ok()?;
    let r = placement.rcNormalPosition;
    let (outer, inner) = (window.outer_size(), window.inner_size());
    let frame_w = outer.width.saturating_sub(inner.width);
    let frame_h = outer.height.saturating_sub(inner.height);
    Some(WindowState {
        x: r.left,
        y: r.top,
        width: ((r.right - r.left) as u32).saturating_sub(frame_w),
        height: ((r.bottom - r.top) as u32).saturating_sub(frame_h),
        maximized: placement.showCmd == SW_SHOWMAXIMIZED.0 as u32,
    })
}

pub fn set_cloaked(window: &Window, cloaked: bool) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmFlush, DwmSetWindowAttribute};
    use windows::core::BOOL;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Some(RawWindowHandle::Win32(handle)) = window.window_handle().ok().map(|h| h.as_raw())
    else {
        return false;
    };
    if !cloaked {
        let _ = unsafe { DwmFlush() };
    }
    let value = BOOL::from(cloaked);
    let result = unsafe {
        DwmSetWindowAttribute(
            HWND(handle.hwnd.get() as *mut _),
            DWMWA_CLOAK,
            &value as *const BOOL as *const _,
            size_of::<BOOL>() as u32,
        )
    };
    result
        .inspect_err(|err| log::warn!("DWMWA_CLOAK {cloaked}: {err}"))
        .is_ok()
}

pub fn set_blur(window: &Window, on: bool) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{
        DWM_SYSTEMBACKDROP_TYPE, DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
        DWMWA_USE_IMMERSIVE_DARK_MODE, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
    };
    use windows::Win32::UI::Controls::MARGINS;
    use windows::core::BOOL;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Some(RawWindowHandle::Win32(handle)) = window.window_handle().ok().map(|h| h.as_raw())
    else {
        return;
    };
    let hwnd = HWND(handle.hwnd.get() as *mut _);
    let edge = if on { -1 } else { 0 };
    let margins = MARGINS {
        cxLeftWidth: edge,
        cxRightWidth: edge,
        cyTopHeight: edge,
        cyBottomHeight: edge,
    };
    let dark = BOOL::from(true);
    let backdrop: DWM_SYSTEMBACKDROP_TYPE = if on {
        DWMSBT_TRANSIENTWINDOW
    } else {
        DWMSBT_NONE
    };
    let result = unsafe {
        DwmExtendFrameIntoClientArea(hwnd, &margins).and_then(|()| {
            if on {
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_USE_IMMERSIVE_DARK_MODE,
                    &dark as *const BOOL as *const _,
                    size_of::<BOOL>() as u32,
                )?;
            }
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                &backdrop as *const DWM_SYSTEMBACKDROP_TYPE as *const _,
                size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32,
            )
        })
    };
    if let Err(err) = result {
        log::warn!("blur {on}: {err} (needs Windows 11 22H2)");
    }
}
