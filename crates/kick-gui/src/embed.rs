//! Lightweight native Win32 child window host for embedding `mpv --wid=<HWND>`
//! directly inside the left stage of our `iced` window with zero frame copies.

#[cfg(windows)]
mod win {
    use std::ptr;

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{BLACK_BRUSH, GetStockObject};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, GWL_STYLE, GetWindowLongPtrW, MoveWindow,
        RegisterClassW, SW_HIDE, SW_SHOW, SetWindowLongPtrW, ShowWindow, WNDCLASSW, WS_CHILD,
        WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_DISABLED,
    };

    pub struct EmbeddedVideoHost {
        child_hwnd: HWND,
    }

    impl EmbeddedVideoHost {
        pub fn create(parent_hwnd: isize) -> Option<Self> {
            unsafe {
                let parent = parent_hwnd as HWND;
                // Ensure iced/softbuffer doesn't overpaint our child video viewport.
                let style = GetWindowLongPtrW(parent, GWL_STYLE);
                SetWindowLongPtrW(parent, GWL_STYLE, style | (WS_CLIPCHILDREN as isize));

                let hinstance = GetModuleHandleW(ptr::null());
                let class_name: Vec<u16> = "KickLiteMpvHost\0".encode_utf16().collect();

                let wc = WNDCLASSW {
                    style: 0,
                    lpfnWndProc: Some(host_wnd_proc),
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: hinstance,
                    hIcon: 0,
                    hCursor: 0,
                    hbrBackground: GetStockObject(BLACK_BRUSH),
                    lpszMenuName: ptr::null(),
                    lpszClassName: class_name.as_ptr(),
                };
                RegisterClassW(&wc);

                let child_hwnd = CreateWindowExW(
                    0,
                    class_name.as_ptr(),
                    ptr::null(),
                    // WS_DISABLED routes mouse clicks/double-clicks to parent iced window
                    // while D3D11 hardware video rendering continues unaffected.
                    WS_CHILD | WS_CLIPSIBLINGS | WS_DISABLED,
                    0,
                    0,
                    1,
                    1,
                    parent,
                    0,
                    hinstance,
                    ptr::null(),
                );

                if child_hwnd == 0 {
                    return None;
                }

                ShowWindow(child_hwnd, SW_HIDE);
                Some(Self { child_hwnd })
            }
        }

        pub fn hwnd(&self) -> isize {
            self.child_hwnd as isize
        }

        pub fn set_bounds(&self, x: i32, y: i32, width: i32, height: i32) {
            unsafe {
                MoveWindow(
                    self.child_hwnd,
                    x.max(0),
                    y.max(0),
                    width.max(1),
                    height.max(1),
                    1,
                );
            }
        }

        pub fn set_visible(&self, visible: bool) {
            unsafe {
                ShowWindow(self.child_hwnd, if visible { SW_SHOW } else { SW_HIDE });
            }
        }
    }

    impl Drop for EmbeddedVideoHost {
        fn drop(&mut self) {
            unsafe {
                if self.child_hwnd != 0 {
                    DestroyWindow(self.child_hwnd);
                }
            }
        }
    }

    unsafe extern "system" fn host_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }
}

#[cfg(not(windows))]
mod win {
    pub struct EmbeddedVideoHost;

    impl EmbeddedVideoHost {
        pub fn create(_parent_hwnd: isize) -> Option<Self> {
            None
        }

        pub fn hwnd(&self) -> isize {
            0
        }

        pub fn set_bounds(&self, _x: i32, _y: i32, _width: i32, _height: i32) {}

        pub fn set_visible(&self, _visible: bool) {}
    }
}

pub use win::EmbeddedVideoHost;
