//! Whether this machine draws OpenGL with a real graphics card (renderer choice, ADR-0003).

/// What the OpenGL probe found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenGl {
    /// `GL_RENDERER`, such as "Intel(R) HD Graphics 4000".
    pub renderer: String,
    /// `GL_VERSION`, such as "4.0.0 - Build 10.18.10.4252".
    pub version: String,
}

impl OpenGl {
    /// True when femtovg can use it: a driver from the graphics card (not Microsoft's
    /// software "GDI Generic" one) with OpenGL 3.0 or newer.
    #[must_use]
    pub fn usable(&self) -> bool {
        let major = self
            .version
            .split(|c: char| !c.is_ascii_digit())
            .next()
            .and_then(|m| m.parse::<u32>().ok())
            .unwrap_or(0);
        major >= 3 && !self.renderer.contains("GDI Generic") && !self.renderer.is_empty()
    }
}

/// True inside a Remote Desktop session, where OpenGL drawing goes through a slow virtual card.
#[cfg(windows)]
#[must_use]
pub fn remote_session() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION};
    // SAFETY: GetSystemMetrics only reads a system value.
    unsafe { GetSystemMetrics(SM_REMOTESESSION) != 0 }
}

/// Makes a throwaway OpenGL context on a hidden window and reads what drives it.
/// `None` when no context can be made at all.
#[cfg(windows)]
#[must_use]
pub fn probe_opengl() -> Option<OpenGl> {
    use windows::Win32::Graphics::Gdi::{GetDC, ReleaseDC};
    use windows::Win32::Graphics::OpenGL::{
        ChoosePixelFormat, GL_RENDERER, GL_VERSION, PFD_DOUBLEBUFFER, PFD_DRAW_TO_WINDOW, PFD_MAIN_PLANE,
        PFD_SUPPORT_OPENGL, PFD_TYPE_RGBA, PIXELFORMATDESCRIPTOR, SetPixelFormat, glGetString,
        wglCreateContext, wglDeleteContext, wglMakeCurrent,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP,
    };
    use windows::core::w;

    // SAFETY: the window, device context and GL context are created, used and released here
    // in order on this thread; the strings glGetString returns are copied while the context
    // is still current.
    unsafe {
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!(""),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            None,
            None,
        )
        .ok()?;
        let hdc = GetDC(Some(hwnd));
        let pfd = PIXELFORMATDESCRIPTOR {
            nSize: u16::try_from(size_of::<PIXELFORMATDESCRIPTOR>()).unwrap_or(40),
            nVersion: 1,
            dwFlags: PFD_DRAW_TO_WINDOW | PFD_SUPPORT_OPENGL | PFD_DOUBLEBUFFER,
            iPixelType: PFD_TYPE_RGBA,
            cColorBits: 32,
            cDepthBits: 24,
            cStencilBits: 8,
            iLayerType: PFD_MAIN_PLANE.0 as u8,
            ..Default::default()
        };
        let mut found = None;
        let format = ChoosePixelFormat(hdc, &pfd);
        if format != 0 && SetPixelFormat(hdc, format, &pfd).is_ok() {
            if let Ok(ctx) = wglCreateContext(hdc) {
                if wglMakeCurrent(hdc, ctx).is_ok() {
                    let read = |name| {
                        let p = glGetString(name);
                        if p.is_null() {
                            String::new()
                        } else {
                            std::ffi::CStr::from_ptr(p.cast()).to_string_lossy().into_owned()
                        }
                    };
                    found = Some(OpenGl {
                        renderer: read(GL_RENDERER),
                        version: read(GL_VERSION),
                    });
                    let _ = wglMakeCurrent(hdc, windows::Win32::Graphics::OpenGL::HGLRC::default());
                }
                let _ = wglDeleteContext(ctx);
            }
        }
        ReleaseDC(Some(hwnd), hdc);
        let _ = DestroyWindow(hwnd);
        found
    }
}

#[cfg(test)]
mod tests {
    use super::OpenGl;

    fn gl(renderer: &str, version: &str) -> OpenGl {
        OpenGl {
            renderer: renderer.into(),
            version: version.into(),
        }
    }

    #[test]
    fn a_graphics_card_driver_is_usable_and_the_software_one_is_not() {
        assert!(gl("Intel(R) HD Graphics 4000", "4.0.0 - Build 10.18.10.4252").usable());
        assert!(gl("NVIDIA GeForce GTX 1060/PCIe/SSE2", "4.6.0 NVIDIA 531.18").usable());
        assert!(!gl("GDI Generic", "1.1.0").usable());
        assert!(!gl("Some old card", "2.1.0").usable());
        assert!(!gl("", "").usable());
    }
}
